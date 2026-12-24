//! Input-to-render latency sampling with double clock and cold-start exclusion.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// 60Hz frame budget (§5.2 / AC-1).
pub const GATE_BUDGET_US: u64 = 16_700;
/// Core-internal target, leaving ~8.7ms for frontend rendering.
pub const CORE_BUDGET_US: u64 = 8_000;
pub const MAX_SAMPLES: usize = 4096;
pub const COLD_START_WINDOW: Duration = Duration::from_secs(5);
pub const COLD_START_SAMPLES: usize = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "protocol", derive(serde::Serialize, serde::Deserialize, ts_rs::TS))]
pub enum InputOrigin {
    Ascii,
    ImePreedit,
    ImeCommit,
    FullwidthPunctuation,
    MultiCursor,
    Newline,
    UndoRedo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LatencyStage {
    InputReceived,
    CommandCompleted,
    RenderSubmitted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatencySample {
    pub seq: u64,
    pub origin: InputOrigin,
    pub command: &'static str,
    pub stage: LatencyStage,
    pub duration_us: u64,
    pub cold_start: bool,
    pub core_only: bool,
    pub degraded: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "protocol", derive(serde::Serialize, serde::Deserialize, ts_rs::TS))]
pub struct LatencyStats {
    pub count: usize,
    pub p50_us: u64,
    pub p95_us: u64,
    pub p99_us: u64,
    pub max_us: u64,
    pub over_budget_count: usize,
}

impl Default for LatencyStats {
    fn default() -> Self {
        Self {
            count: 0,
            p50_us: 0,
            p95_us: 0,
            p99_us: 0,
            max_us: 0,
            over_budget_count: 0,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct PendingInput {
    origin: InputOrigin,
    timestamp_ns: u128,
    cold_start: bool,
    degraded: bool,
    completed: Option<(u64, &'static str)>,
}

#[derive(Debug)]
pub struct LatencyRecorder {
    next_seq: u64,
    pending: HashMap<u64, PendingInput>,
    samples: VecDeque<LatencySample>,
    opened_at: Instant,
    completed_since_open: usize,
}

impl Default for LatencyRecorder {
    fn default() -> Self {
        Self::new()
    }
}

impl LatencyRecorder {
    pub fn new() -> Self {
        Self {
            next_seq: 0,
            pending: HashMap::new(),
            samples: VecDeque::new(),
            opened_at: Instant::now(),
            completed_since_open: 0,
        }
    }

    /// O(1) input start mark; returns a monotonic `input_seq`.
    pub fn begin_input(&mut self, origin: InputOrigin) -> u64 {
        self.flush_pending();
        let seq = self.next_seq;
        self.next_seq += 1;
        self.pending.insert(
            seq,
            PendingInput {
                origin,
                timestamp_ns: now_ns(),
                cold_start: self.in_cold_start(),
                degraded: false,
                completed: None,
            },
        );
        seq
    }

    /// Set the degradation flag on a pending input (called by `Document`).
    pub fn mark_degraded(&mut self, seq: u64, degraded: bool) {
        if let Some(pending) = self.pending.get_mut(&seq) {
            pending.degraded = degraded;
        }
    }

    pub fn mark_command_completed(&mut self, seq: u64, command: &'static str) {
        if let Some(pending) = self.pending.get_mut(&seq) {
            let duration_us = (now_ns().saturating_sub(pending.timestamp_ns) / 1000)
                .min(u64::MAX as u128) as u64;
            pending.completed = Some((duration_us, command));
            self.completed_since_open += 1;
        }
    }

    pub fn mark_render_submitted(&mut self, seq: u64, timestamp_ns: u128) {
        if let Some(pending) = self.pending.remove(&seq) {
            let duration_us = (timestamp_ns.saturating_sub(pending.timestamp_ns) / 1000)
                .min(u64::MAX as u128) as u64;
            self.push_sample(LatencySample {
                seq,
                origin: pending.origin,
                command: pending.completed.map_or("Pending", |(_, name)| name),
                stage: LatencyStage::RenderSubmitted,
                duration_us,
                cold_start: pending.cold_start,
                core_only: false,
                degraded: pending.degraded,
            });
        }
    }

    /// Finalize any command-completed samples that never received a render receipt.
    pub fn flush_pending(&mut self) {
        let seqs: Vec<u64> = self
            .pending
            .iter()
            .filter(|(_, p)| p.completed.is_some())
            .map(|(&seq, _)| seq)
            .collect();
        for seq in seqs {
            if let Some(pending) = self.pending.remove(&seq) {
                if let Some((duration_us, command)) = pending.completed {
                    self.push_sample(LatencySample {
                        seq,
                        origin: pending.origin,
                        command,
                        stage: LatencyStage::CommandCompleted,
                        duration_us,
                        cold_start: pending.cold_start,
                        core_only: true,
                        degraded: pending.degraded,
                    });
                }
            }
        }
        // Bound pending entries even if frontend never completes a command.
        if self.pending.len() > MAX_SAMPLES {
            let excess = self.pending.len() - MAX_SAMPLES;
            let oldest: Vec<u64> = self.pending.keys().take(excess).copied().collect();
            for seq in oldest {
                self.pending.remove(&seq);
            }
        }
    }

    /// Statistics over non-cold-start samples; nearest-rank quantiles.
    pub fn stats(&self, origin_filter: Option<InputOrigin>) -> LatencyStats {
        let mut durations: Vec<u64> = self
            .samples
            .iter()
            .filter(|s| !s.cold_start && origin_filter.is_none_or(|o| s.origin == o))
            .map(|s| s.duration_us)
            .collect();
        if durations.is_empty() {
            return LatencyStats::default();
        }
        durations.sort_unstable();
        let n = durations.len();
        let over_budget_count = durations.iter().filter(|&&d| d > GATE_BUDGET_US).count();
        LatencyStats {
            count: n,
            p50_us: quantile(&durations, 50),
            p95_us: quantile(&durations, 95),
            p99_us: quantile(&durations, 99),
            max_us: durations[n - 1],
            over_budget_count,
        }
    }

    pub fn drain_samples(&mut self) -> Vec<LatencySample> {
        self.flush_pending();
        self.samples.drain(..).collect()
    }

    pub fn is_cold_start(&self) -> bool {
        self.in_cold_start()
    }

    pub fn latest_pending_seq(&self) -> Option<u64> {
        self.pending.keys().max().copied()
    }

    pub fn reset_for_open(&mut self) {
        self.pending.clear();
        self.samples.clear();
        self.opened_at = Instant::now();
        self.completed_since_open = 0;
    }

    pub(crate) fn estimate_bytes(&self) -> usize {
        self.samples.capacity() * std::mem::size_of::<LatencySample>()
            + self.pending.capacity() * (std::mem::size_of::<u64>() + std::mem::size_of::<PendingInput>())
    }

    /// Cold-start window ends at whichever comes first: 5 seconds or 120 inputs.
    fn in_cold_start(&self) -> bool {
        self.opened_at.elapsed() < COLD_START_WINDOW
            && self.completed_since_open < COLD_START_SAMPLES
    }

    fn push_sample(&mut self, sample: LatencySample) {
        if self.samples.len() >= MAX_SAMPLES {
            self.samples.pop_front();
        }
        self.samples.push_back(sample);
    }
}

fn quantile(sorted: &[u64], pct: usize) -> u64 {
    let n = sorted.len();
    if n == 0 {
        return 0;
    }
    let rank = (pct * n + 99) / 100;
    sorted[rank.saturating_sub(1).min(n - 1)]
}

fn now_ns() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
}

#[cfg(test)]
pub(crate) fn now_ns_for_test() -> u128 {
    now_ns()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_clock_and_cold_start_exclusion() {
        let mut rec = LatencyRecorder::new();
        let s1 = rec.begin_input(InputOrigin::Ascii);
        rec.mark_command_completed(s1, "InsertText");
        rec.flush_pending();
        assert_eq!(rec.samples.len(), 1);
        assert!(rec.samples[0].cold_start);
        assert!(rec.samples[0].core_only);
        assert_eq!(rec.samples[0].stage, LatencyStage::CommandCompleted);
        assert_eq!(rec.stats(None).count, 0, "cold-start samples excluded");

        let s2 = rec.begin_input(InputOrigin::ImeCommit);
        rec.mark_command_completed(s2, "CompositionCommit");
        let t0 = now_ns();
        rec.mark_render_submitted(s2, t0 + 10_000);
        let sample = rec.samples.back().unwrap();
        assert_eq!(sample.stage, LatencyStage::RenderSubmitted);
        assert!(!sample.core_only);
        assert!(sample.cold_start);
        assert_eq!(rec.stats(None).count, 0);
    }

    #[test]
    fn nearest_rank_quantiles_and_over_budget_count() {
        let mut rec = LatencyRecorder::new();
        for us in 1..=100u64 {
            rec.push_sample(LatencySample {
                seq: us,
                origin: InputOrigin::Ascii,
                command: "InsertText",
                stage: LatencyStage::RenderSubmitted,
                duration_us: us,
                cold_start: false,
                core_only: false,
                degraded: false,
            });
        }
        let stats = rec.stats(None);
        assert_eq!(stats.count, 100);
        assert_eq!(stats.p50_us, 50);
        assert_eq!(stats.p95_us, 95);
        assert_eq!(stats.p99_us, 99);
        assert_eq!(stats.max_us, 100);
        assert_eq!(stats.over_budget_count, 0);
        assert_eq!(rec.stats(Some(InputOrigin::ImeCommit)).count, 0);
        assert_eq!(rec.stats(Some(InputOrigin::Ascii)).count, 100);
        rec.push_sample(LatencySample {
            seq: 101,
            origin: InputOrigin::Ascii,
            command: "InsertText",
            stage: LatencyStage::RenderSubmitted,
            duration_us: GATE_BUDGET_US + 1,
            cold_start: false,
            core_only: false,
            degraded: true,
        });
        assert_eq!(rec.stats(None).over_budget_count, 1);
        for seq in 0..(MAX_SAMPLES + 10) {
            rec.push_sample(LatencySample {
                seq: seq as u64,
                origin: InputOrigin::Ascii,
                command: "InsertText",
                stage: LatencyStage::CommandCompleted,
                duration_us: 1,
                cold_start: false,
                core_only: true,
                degraded: false,
            });
        }
        assert_eq!(rec.samples.len(), MAX_SAMPLES);
        rec.reset_for_open();
        assert!(rec.samples.is_empty());
        assert!(rec.pending.is_empty());
        assert!(rec.is_cold_start());
    }
}
