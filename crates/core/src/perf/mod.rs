//! Performance diagnostics owned by Rust core (no frontend or runtime dependency).

pub mod latency;

pub use latency::{
    InputOrigin, LatencyRecorder, LatencySample, LatencyStage, LatencyStats, CORE_BUDGET_US,
    GATE_BUDGET_US,
};
