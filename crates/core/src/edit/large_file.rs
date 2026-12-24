//! Large-file degradation policy, lazy viewport slicing and memory budget report.

use std::ops::Range;
use std::time::Duration;

use crate::buffer::{LineEnding, LineEndingMap};
use crate::edit::undo_stack::{DEFAULT_COALESCE_WINDOW, DEFAULT_MAX_COMMAND_BYTES};
use crate::edit::FoldRange;
use crate::io::FileIoError;

/// §6.1: 10 MiB threshold for large-file degradation.
pub const LARGE_FILE_THRESHOLD_BYTES: usize = 10 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "protocol", derive(serde::Serialize, serde::Deserialize, ts_rs::TS))]
pub enum LargeFileMode {
    Normal,
    Degraded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "protocol", derive(serde::Serialize, serde::Deserialize, ts_rs::TS))]
pub struct LargeFilePolicy {
    pub threshold_bytes: usize,
    pub viewport_lines: usize,
    pub viewport_margin_lines: usize,
    pub viewport_max_bytes: usize,
    pub checkpoint_stride: usize,
    pub idle_chunk_lines: usize,
    pub max_active_fold_ranges: usize,
    pub max_fold_delta_ranges: usize,
    pub max_undo_bytes: usize,
    pub max_undo_commands: usize,
    pub bracket_scan_limit_bytes: usize,
}

impl Default for LargeFilePolicy {
    fn default() -> Self {
        Self {
            threshold_bytes: LARGE_FILE_THRESHOLD_BYTES,
            viewport_lines: 200,
            viewport_margin_lines: 100,
            viewport_max_bytes: 512 * 1024,
            checkpoint_stride: 1024,
            idle_chunk_lines: 2000,
            max_active_fold_ranges: 20_000,
            max_fold_delta_ranges: 256,
            max_undo_bytes: 16 * 1024 * 1024,
            max_undo_commands: 500,
            bracket_scan_limit_bytes: 256 * 1024,
        }
    }
}

impl LargeFilePolicy {
    pub fn mode(&self, len_bytes: usize) -> LargeFileMode {
        if len_bytes >= self.threshold_bytes {
            LargeFileMode::Degraded
        } else {
            LargeFileMode::Normal
        }
    }

    /// Construct a policy that forces `LargeFileMode::Degraded` for files of
    /// at least `len_bytes` bytes (used by tests and manual overrides).
    pub fn degraded_for(len_bytes: usize) -> Self {
        Self {
            threshold_bytes: len_bytes.saturating_sub(1),
            ..Self::default()
        }
    }

    /// Viewport window with `viewport_lines` visible lines plus margin above
    /// and below, clamped to `total_lines`. `first_visible_line` beyond the
    /// document clamps to the last page instead of returning an empty window.
    pub fn window(&self, first_visible_line: usize, total_lines: usize) -> Range<usize> {
        if total_lines == 0 {
            return 0..0;
        }
        let first = first_visible_line.min(total_lines - 1);
        let start = first
            .saturating_sub(self.viewport_margin_lines)
            .min(total_lines);
        let end = first
            .saturating_add(self.viewport_lines)
            .saturating_add(self.viewport_margin_lines)
            .min(total_lines);
        start..end.max(start)
    }

    /// `(capacity, max_bytes, coalesce_window, max_command_bytes)` for `UndoStack`.
    pub fn undo_limits(&self, mode: LargeFileMode) -> (usize, usize, Duration, usize) {
        match mode {
            LargeFileMode::Normal => (
                1000,
                32 * 1024 * 1024,
                DEFAULT_COALESCE_WINDOW,
                DEFAULT_MAX_COMMAND_BYTES,
            ),
            LargeFileMode::Degraded => (
                self.max_undo_commands,
                self.max_undo_bytes,
                DEFAULT_COALESCE_WINDOW,
                DEFAULT_MAX_COMMAND_BYTES,
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "protocol", derive(serde::Serialize, serde::Deserialize, ts_rs::TS))]
pub struct ViewportLine {
    pub line: usize,
    /// BOM-stripped absolute byte offset of the line start.
    pub start_byte: usize,
    /// BOM-stripped absolute byte offset of the line content end (excluding terminator).
    pub end_byte: usize,
    pub line_ending: LineEnding,
    /// Line content only, without `\r\n` or `\n`.
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "protocol", derive(serde::Serialize, serde::Deserialize, ts_rs::TS))]
pub struct ViewportSlice {
    pub first_line: usize,
    /// Inclusive last line.
    pub last_line: usize,
    pub start_byte: usize,
    pub end_byte: usize,
    pub lines: Vec<ViewportLine>,
    pub folds: Vec<FoldRange>,
    pub truncated: bool,
    pub degraded: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "protocol", derive(serde::Serialize, serde::Deserialize, ts_rs::TS))]
pub struct MemoryBudgetReport {
    pub rope_bytes: usize,
    pub line_ending_bytes: usize,
    pub lex_bytes: usize,
    pub folding_bytes: usize,
    pub undo_bytes: usize,
    pub latency_bytes: usize,
    pub total_core_estimate_bytes: usize,
    pub degraded: bool,
}

/// Build a bounded `ViewportSlice` from the rope without allocating a full-buffer String.
pub(crate) fn build_viewport_slice(
    rope: &ropey::Rope,
    endings: &LineEndingMap,
    folds: &[FoldRange],
    window: Range<usize>,
    max_bytes: usize,
    max_folds: usize,
    degraded: bool,
) -> Result<ViewportSlice, FileIoError> {
    let mut lines = Vec::new();
    let mut used = 0usize;
    let mut truncated = false;
    for line in window.clone() {
        if line >= rope.len_lines() {
            break;
        }
        let line_start = rope.line_to_byte(line);
        let next_start = rope.line_to_byte(line + 1);
        let ending = endings.get(line).unwrap_or(LineEnding::None);
        let term_len = ending.as_str().len();
        let content_end = next_start.saturating_sub(term_len).max(line_start);
        let slice = rope.line(line);
        let mut text = String::new();
        let mut cursor = 0usize;
        for chunk in slice.chunks() {
            if cursor >= content_end - line_start {
                break;
            }
            let take = (content_end - line_start - cursor).min(chunk.len());
            text.push_str(&chunk[..take]);
            cursor += take;
        }
        let mut end_byte = line_start + text.len();
        let remaining = max_bytes.saturating_sub(used);
        if text.len() > remaining {
            if lines.is_empty() {
                let mut cut = remaining;
                while cut > 0 && !text.is_char_boundary(cut) {
                    cut -= 1;
                }
                text.truncate(cut);
                end_byte = line_start + text.len();
                lines.push(ViewportLine {
                    line,
                    start_byte: line_start,
                    end_byte,
                    line_ending: ending,
                    text,
                });
            }
            truncated = true;
            break;
        }
        used = used.saturating_add(end_byte - line_start);
        lines.push(ViewportLine {
            line,
            start_byte: line_start,
            end_byte,
            line_ending: ending,
            text,
        });
    }
    let first_line = lines.first().map_or(window.start, |l| l.line);
    let last_line = lines.last().map_or(first_line, |l| l.line);
    let start_byte = lines.first().map_or(0, |l| l.start_byte);
    let end_byte = lines.last().map_or(start_byte, |l| l.end_byte);
    let mut slice_folds: Vec<FoldRange> = Vec::new();
    let mut intersecting = 0usize;
    for range in folds {
        if range.start_line <= last_line && range.end_line >= first_line {
            intersecting += 1;
            if slice_folds.len() < max_folds {
                slice_folds.push(range.clone());
            }
        }
    }
    if intersecting > max_folds {
        truncated = true;
    }
    Ok(ViewportSlice {
        first_line,
        last_line,
        start_byte,
        end_byte,
        lines,
        folds: slice_folds,
        truncated,
        degraded,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::{Document, LineEnding, UTF8_BOM};
    use crate::edit::{FindOptions, IndentDirection};
    use crate::io::{CoreCommand, CoreEvent};
    use crate::test_support::TestDir;
    use std::fs;

    fn fixture_text() -> String {
        let block = "    void M12345() {\r\n        int value = 12345; // \u{4e2d}\u{6587}\u{ff0c}\u{5168}\u{89d2}\u{ff08}\u{6d4b}\u{8bd5}\u{ff09}\n        value += 1;\r\n    }\n";
        let mut content = String::with_capacity(LARGE_FILE_THRESHOLD_BYTES + 1024);
        content.push('\u{feff}');
        while content.len() < LARGE_FILE_THRESHOLD_BYTES {
            content.push_str(block);
        }
        content
    }

    fn ten_mb_doc(tag: &str) -> (TestDir, std::path::PathBuf, Document) {
        let dir = TestDir::new(tag);
        let path = dir.file("large.cs");
        fs::write(&path, fixture_text().as_bytes()).unwrap();
        let (doc, _) = Document::open_file(&path).unwrap();
        (dir, path, doc)
    }

    #[test]
    fn policy_threshold_and_undo_limits() {
        let policy = LargeFilePolicy::default();
        assert_eq!(
            policy.mode(LARGE_FILE_THRESHOLD_BYTES - 1),
            LargeFileMode::Normal
        );
        assert_eq!(policy.mode(LARGE_FILE_THRESHOLD_BYTES), LargeFileMode::Degraded);
        assert_eq!(policy.mode(LARGE_FILE_THRESHOLD_BYTES + 1), LargeFileMode::Degraded);
        let normal = policy.undo_limits(LargeFileMode::Normal);
        assert_eq!((normal.0, normal.1), (1000, 32 * 1024 * 1024));
        let degraded = policy.undo_limits(LargeFileMode::Degraded);
        assert_eq!((degraded.0, degraded.1), (500, 16 * 1024 * 1024));
        assert_eq!(LargeFilePolicy::degraded_for(128).mode(128), LargeFileMode::Degraded);
        assert_eq!(policy.window(0, 1000), 0..300);
        assert_eq!(policy.window(500, 1000), 400..800);
        assert_eq!(
            policy.window(9999, 1000),
            899..1000,
            "beyond-EOF first line must clamp to the last page"
        );
    }

    #[test]
    fn viewport_slice_boundaries_and_byte_fidelity() {
        let dir = TestDir::new("viewport");
        let path = dir.file("mixed.cs");
        let original = "\u{feff}class C {\r\n  void M() {\n    int x;\r\n  }\n}\n";
        fs::write(&path, original.as_bytes()).unwrap();
        let (doc, _) = Document::open_file(&path).unwrap();
        let slice = doc.viewport_slice(0, 200).unwrap();
        assert_eq!(slice.first_line, 0);
        assert_eq!(slice.last_line, doc.buffer().len_lines() - 1);
        assert_eq!(slice.start_byte, 0, "BOM must not be counted in start_byte");
        assert!(!slice.degraded);
        assert!(!slice.truncated);
        for line in &slice.lines {
            assert!(!line.text.contains('\r') && !line.text.contains('\n'));
            assert_eq!(line.line_ending, doc.buffer().line_ending_map().get(line.line).unwrap());
            assert_eq!(line.end_byte - line.start_byte, line.text.len());
        }
        let expected = doc.buffer().slice_text(0..doc.buffer().len_bytes()).unwrap();
        let reconstructed: String = slice
            .lines
            .iter()
            .map(|l| format!("{}{}", l.text, l.line_ending.as_str()))
            .collect();
        assert_eq!(reconstructed, expected);
        assert!(slice.folds.iter().all(|r| r.start_line <= slice.last_line && r.end_line >= slice.first_line));

        let tail = doc.viewport_slice(doc.buffer().len_lines() - 1, 50).unwrap();
        assert!(!tail.lines.is_empty());
        assert_eq!(tail.lines.last().unwrap().line, doc.buffer().len_lines() - 1);
        let beyond = doc.viewport_slice(500, 50).unwrap();
        assert_eq!(
            beyond.lines.last().map(|l| l.line),
            Some(doc.buffer().len_lines() - 1),
            "beyond-EOF first line must clamp to the last page"
        );

        // Single oversized line triggers byte truncation without exceeding the cap.
        let huge = "x".repeat(1024);
        let rope = ropey::Rope::from_str(&huge);
        let endings = crate::buffer::LineEndingMap::from_rope(&rope);
        let bounded = build_viewport_slice(&rope, &endings, &[], 0..1, 256, 10, true).unwrap();
        assert!(bounded.truncated);
        assert_eq!(bounded.lines.len(), 1);
        assert_eq!(bounded.lines[0].text.len(), 256);
        assert!(bounded.degraded);
    }

    #[test]
    fn degraded_policy_event_and_capabilities() {
        let (_dir, _path, mut doc) = ten_mb_doc("degraded-caps");
        let (_, events) = Document::open_file(_path.clone()).unwrap();
        assert!(events.iter().any(|e| matches!(
            e,
            CoreEvent::LargeFileModeChanged { mode: LargeFileMode::Degraded, .. }
        )));
        assert!(doc.editor().is_degraded());
        assert_eq!(doc.editor().undo_stack().capacity(), 500);
        assert_eq!(doc.editor().undo_stack().max_bytes(), 16 * 1024 * 1024);

        let before = doc.buffer().slice_text(0..doc.buffer().len_bytes()).unwrap();
        doc.execute(CoreCommand::SetSelection { ranges: vec![0..0] }).unwrap();
        doc.execute(CoreCommand::InsertText { text: "字".into() }).unwrap();
        doc.execute(CoreCommand::CompositionStart { preedit_text: "ni".into() }).unwrap();
        doc.execute(CoreCommand::CompositionUpdate { preedit_text: "nihao".into() }).unwrap();
        doc.execute(CoreCommand::CompositionCommit { final_text: None }).unwrap();
        doc.execute(CoreCommand::InsertNewline).unwrap();
        doc.execute(CoreCommand::Undo).unwrap();
        doc.execute(CoreCommand::Redo).unwrap();
        doc.execute(CoreCommand::Find {
            options: FindOptions {
                query: "M12345".into(),
                case_sensitive: true,
                whole_word: false,
                regex: false,
                selection_only: false,
            },
        }).unwrap();
        doc.execute(CoreCommand::ReplaceAll {
            options: FindOptions {
                query: "\u{4f60}\u{597d}".into(),
                case_sensitive: true,
                whole_word: false,
                regex: false,
                selection_only: false,
            },
            replacement: "\u{4e16}\u{754c}".into(),
        }).unwrap();
        doc.execute(CoreCommand::IndentLines { direction: IndentDirection::In }).unwrap();
        doc.execute(CoreCommand::ToggleFold { line: 0 }).unwrap();
        doc.execute(CoreCommand::Undo).unwrap();
        doc.execute(CoreCommand::Undo).unwrap();
        doc.execute(CoreCommand::Undo).unwrap();
        doc.execute(CoreCommand::Undo).unwrap();
        doc.execute(CoreCommand::Undo).unwrap();
        doc.execute(CoreCommand::Undo).unwrap();
        doc.execute(CoreCommand::Undo).unwrap();
        doc.save_file().unwrap();
        let after = fs::read(_path).unwrap();
        assert_eq!(&after[..3], UTF8_BOM);
        assert_eq!(&after[3..], before.as_bytes());
        let saved = String::from_utf8(after[3..].to_vec()).unwrap();
        assert!(saved.contains("\r\n"));
        assert!(saved.split("\r\n").any(|part| part.contains('\n')));
    }

    #[test]
    fn ten_mb_single_insert_emits_bounded_folding_delta() {
        let (_dir, _path, mut doc) = ten_mb_doc("delta-10mb");
        let (tx, rx) = std::sync::mpsc::channel();
        doc.set_event_sender(tx);
        let _ = rx.try_iter().count();

        let mut offset = 5 * 1024 * 1024;
        let text = doc.buffer().slice_text(0..doc.buffer().len_bytes()).unwrap();
        while !text.is_char_boundary(offset) {
            offset += 1;
        }
        let edit_line = doc.buffer().rope().byte_to_line(offset);
        doc.execute(CoreCommand::SetSelection { ranges: vec![offset..offset] }).unwrap();
        doc.execute(CoreCommand::SetViewport {
            first_visible_line: edit_line,
            visible_lines: 200,
        }).unwrap();
        let _ = rx.try_iter().count();
        let events = doc.execute(CoreCommand::InsertText { text: "字".into() }).unwrap();

        assert!(
            !events.iter().any(|e| matches!(e, CoreEvent::FoldingChanged { .. })),
            "10MB single insert must not emit full FoldingChanged"
        );
        let deltas: Vec<&CoreEvent> = events
            .iter()
            .filter(|e| matches!(e, CoreEvent::FoldingDelta { .. }))
            .collect();
        assert!(!deltas.is_empty(), "expected a bounded FoldingDelta");
        assert!(deltas.iter().all(|e| matches!(
            e,
            CoreEvent::FoldingDelta { changed, removed_start_lines, full_sync: false }
                if changed.len() <= doc.policy().max_fold_delta_ranges
                    && removed_start_lines.len() <= doc.policy().max_fold_delta_ranges
        )));
        assert!(
            doc.editor().lex().last_refresh_scanned() <= 16,
            "10MB single insert must rescan <= 16 lines, got {}",
            doc.editor().lex().last_refresh_scanned()
        );
        assert!(
            doc.editor().lex().resident_lines()
                <= doc.policy().viewport_lines
                    + 2 * doc.policy().viewport_margin_lines
                    + doc.policy().checkpoint_stride,
            "lex must retain only window + checkpoint boundary lines"
        );
        assert!(
            doc.folding().ranges().len() <= doc.policy().max_active_fold_ranges
        );
        assert!(doc.editor().lex().window_base() <= doc.editor().viewport().start);
    }

    #[test]
    fn degraded_checkpoints_viewport_and_idle_step() {
        let dir = TestDir::new("checkpoints");
        let path = dir.file("block.cs");
        let mut content = String::from("\u{feff}/* start comment\n");
        let mut i = 0usize;
        while content.len() < LARGE_FILE_THRESHOLD_BYTES {
            content.push_str(&format!("  line {i} with {{ brace\n"));
            i += 1;
        }
        content.push_str("*/\nclass C {\n  void M() {}\n}\n");
        fs::write(&path, content.as_bytes()).unwrap();
        let (mut doc, _) = Document::open_file(&path).unwrap();
        assert!(doc.editor().is_degraded());
        assert!(!doc.editor().lex_checkpoints().is_empty());
        assert!(
            doc.editor().lex().resident_lines()
                <= doc.policy().viewport_lines
                    + 2 * doc.policy().viewport_margin_lines
                    + doc.policy().checkpoint_stride
        );
        assert_eq!(
            doc.run_idle_step().unwrap(),
            0,
            "checkpoints complete at open; idle step must be bounded"
        );

        // Jump deep into the unclosed block comment; window state must come from checkpoints.
        let target_line = 1500;
        let offset = doc.buffer().rope().line_to_byte(target_line);
        doc.execute(CoreCommand::SetSelection { ranges: vec![offset..offset] }).unwrap();
        let events = doc.execute(CoreCommand::SetViewport {
            first_visible_line: target_line,
            visible_lines: 200,
        }).unwrap();
        assert!(events.iter().any(|e| matches!(
            e,
            CoreEvent::ViewportSliceReady { first_line, last_line, .. }
                if *first_line <= target_line && *last_line >= target_line
        )));
        let mut full = crate::edit::LineLexCache::new();
        full.reset(doc.buffer());
        let window = doc.editor().viewport();
        for line in window.clone() {
            let actual = doc.editor().lex().tokens_for_line(line);
            let expected = full.tokens_for_line(line);
            assert_eq!(actual.len(), expected.len(), "checkpoint continuity at line {line}");
            for (a, b) in actual.iter().zip(expected) {
                assert_eq!(a.kind, b.kind);
                assert_eq!(
                    doc.editor().lex().absolute_offset(doc.buffer(), line, a),
                    full.absolute_offset(doc.buffer(), line, b)
                );
            }
            assert_eq!(doc.editor().lex().end_state(line), full.end_state(line));
        }
        let slice = doc.viewport_slice(target_line, 200).unwrap();
        assert!(slice.degraded);
        assert!(slice.lines.iter().all(|l| l.line_ending == LineEnding::Lf));
        assert!(doc.editor().lex().window_base() <= window.start);
        assert!(
            window.start - doc.editor().lex().window_base() <= doc.policy().checkpoint_stride
        );
    }

    #[test]
    fn document_latency_double_clock_and_reload_reset() {
        let (_dir, path, mut doc) = ten_mb_doc("latency-doc");
        let seq = doc.begin_input(crate::perf::InputOrigin::ImeCommit);
        doc.execute(CoreCommand::InsertText { text: "字".into() }).unwrap();
        let stats = doc.execute(CoreCommand::QueryLatencyStats).unwrap();
        assert!(stats.iter().any(|e| matches!(e, CoreEvent::LatencyStatsReport { cold_start: true, .. })));
        let t = crate::perf::latency::now_ns_for_test();
        doc.execute(CoreCommand::ReportRenderSubmitted {
            input_seq: seq,
            timestamp_ns: t + 5000,
        }).unwrap();
        let samples = doc.drain_latency_samples_for_test();
        assert!(samples.iter().any(|s| s.seq == seq && !s.core_only && s.cold_start));
        doc.execute(CoreCommand::ReloadFile).unwrap();
        assert!(doc.is_cold_start());
        let _ = path;
    }

    #[test]
    fn ten_mb_memory_budget_and_undo_limits() {
        let (_dir, _path, mut doc) = ten_mb_doc("memory-10mb");
        let report = doc.memory_budget_report();
        assert!(report.degraded);
        assert!(report.total_core_estimate_bytes < 300 * 1024 * 1024);
        assert_eq!(report.undo_bytes, 0);
        let offset = 5 * 1024 * 1024;
        doc.execute(CoreCommand::SetSelection { ranges: vec![offset..offset] }).unwrap();
        for _ in 0..100 {
            doc.execute(CoreCommand::InsertText { text: "字".into() }).unwrap();
        }
        assert!(doc.editor().undo_stack().memory_bytes() <= doc.policy().max_undo_bytes);
        assert!(doc.editor().undo_len() <= doc.policy().max_undo_commands);
        assert!(doc.memory_budget_report().total_core_estimate_bytes < 300 * 1024 * 1024);
    }

    #[test]
    fn degraded_unclosed_comment_edit_then_jump_matches_full_reset() {
        let (_dir, _path, mut doc) = ten_mb_doc("unclosed-jump");
        let mut offset = 5 * 1024 * 1024;
        let text = doc.buffer().slice_text(0..doc.buffer().len_bytes()).unwrap();
        while !text.is_char_boundary(offset) {
            offset += 1;
        }
        let edit_line = doc.buffer().rope().byte_to_line(offset);
        doc.execute(CoreCommand::SetSelection { ranges: vec![offset..offset] }).unwrap();
        doc.execute(CoreCommand::SetViewport {
            first_visible_line: edit_line,
            visible_lines: 200,
        }).unwrap();
        doc.execute(CoreCommand::InsertText { text: "/* unclosed\n".into() }).unwrap();

        // Jump to the file tail: the unclosed comment spans everything after the edit,
        // so the tail window must resume from rebuilt checkpoint state (BlockComment).
        let tail = doc.buffer().len_lines() - 1;
        let events = doc.execute(CoreCommand::SetViewport {
            first_visible_line: tail,
            visible_lines: 200,
        }).unwrap();
        assert!(events.iter().any(|e| matches!(
            e,
            CoreEvent::ViewportSliceReady { first_line, last_line, .. }
                if *first_line <= tail && *last_line >= tail
        )));

        let buffer = doc.buffer();
        let mut full = crate::edit::LineLexCache::new();
        full.reset(buffer);
        let mut full_folds = crate::edit::FoldingController::new();
        let view = doc.editor().viewport();
        full_folds
            .rebuild_window(buffer, &full, &[], view.clone(), doc.policy().max_active_fold_ranges)
            .unwrap();
        for line in view.clone() {
            let actual = doc.editor().lex().tokens_for_line(line);
            let expected = full.tokens_for_line(line);
            assert_eq!(actual.len(), expected.len(), "token continuity at line {line}");
            for (a, b) in actual.iter().zip(expected) {
                assert_eq!(a.kind, b.kind);
                assert_eq!(
                    doc.editor().lex().absolute_offset(buffer, line, a),
                    full.absolute_offset(buffer, line, b)
                );
            }
            assert_eq!(doc.editor().lex().end_state(line), full.end_state(line));
        }
        assert_eq!(doc.folding().ranges(), full_folds.ranges());
        for line in [tail.saturating_sub(1), tail] {
            assert_eq!(
                doc.editor().lex().end_state(line),
                crate::edit::LexState::BlockComment,
                "unclosed comment must dominate lexical state at line {line}"
            );
        }

        // Idle frames must finish the checkpoint catch-up in bounded chunks.
        let total = doc.buffer().len_lines();
        let mut steps = 0;
        loop {
            let scanned = doc.run_idle_step().unwrap();
            if scanned == 0 {
                break;
            }
            assert!(scanned <= doc.policy().idle_chunk_lines);
            steps += 1;
            assert!(steps < 1000, "checkpoint catch-up must terminate");
        }
        assert_eq!(doc.editor().checkpoints_scanned_to(), total);
    }

    #[test]
    fn out_of_window_edit_triggers_catchup_not_silent_drop() {
        let (_dir, _path, mut doc) = ten_mb_doc("deferred-edit");
        let mut far = 8 * 1024 * 1024;
        let text = doc.buffer().slice_text(0..doc.buffer().len_bytes()).unwrap();
        while !text.is_char_boundary(far) {
            far += 1;
        }
        let far_line = doc.buffer().rope().byte_to_line(far);

        // Direct-API edit far outside the head window: deferred, checkpoints invalidated.
        doc.apply_edit(crate::buffer::TextEdit {
            range: far..far,
            text: "/* tail marker".into(),
        }).unwrap();
        assert!(
            doc.editor().lex().is_deferred(),
            "edit outside the window must be marked deferred, not silently dropped"
        );
        assert!(doc.editor().checkpoints_scanned_to() <= far_line);

        // Next window move into the edited region must show the edit (catch-up).
        doc.execute(CoreCommand::SetViewport {
            first_visible_line: far_line,
            visible_lines: 200,
        }).unwrap();
        let mut full = crate::edit::LineLexCache::new();
        full.reset(doc.buffer());
        let view = doc.editor().viewport();
        for line in view.clone() {
            assert_eq!(doc.editor().lex().end_state(line), full.end_state(line));
        }
        assert!(matches!(
            doc.editor().lex().end_state(far_line),
            crate::edit::LexState::BlockComment
        ));

        // Execute-path typing at a cursor outside the window must move the window
        // instead of deferring (no silent drop on the InsertText hot path).
        let far2_line = far_line + 5_000;
        let far2 = doc.buffer().rope().line_to_byte(far2_line);
        doc.execute(CoreCommand::SetSelection { ranges: vec![far2..far2] }).unwrap();
        doc.execute(CoreCommand::InsertText { text: "{".into() }).unwrap();
        assert!(
            !doc.editor().lex().is_deferred(),
            "InsertText via execute must refresh the cursor window, not defer"
        );
        assert!(doc.editor().viewport().contains(&far2_line));
        let mut full2 = crate::edit::LineLexCache::new();
        full2.reset(doc.buffer());
        let view2 = doc.editor().viewport();
        for line in view2.clone() {
            assert_eq!(doc.editor().lex().end_state(line), full2.end_state(line));
        }
        assert_eq!(
            doc.editor().lex().end_state(far2_line),
            full2.end_state(far2_line)
        );
    }
}

