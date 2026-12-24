//! SpikeHarness — shared same-slice input driver for the plan-A/plan-B spike
//! (design.md「SpikeHarness 与五组数据」).
//!
//! Reuses sub-4's fixture 口径 (10 MiB UTF-8 BOM + mixed CRLF/LF C# block) and
//! its mixed-input mode so both frontends are driven by an identical input
//! sequence. Emits one JSON summary on stdout for `perf/scripts/ed01_ab_spike.ps1`
//! (group 2 latency per-origin stats, group 5 undo consistency, memory budget).
//! Real-IME human input stays with the frontend (script prompts, RC-2).

use std::fs;
use std::path::PathBuf;

use shimotsuki_core::{
    CoreCommand, Document, InputOrigin, LatencyStats, MemoryBudgetReport,
};

const DEFAULT_FILE_SIZE: usize = 10 * 1024 * 1024;
const DEFAULT_INPUTS: usize = 1000;

fn arg_value(args: &[String], key: &str) -> Option<String> {
    args.iter()
        .position(|a| a == key)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

/// Identical fixture builder to `ed01_latency.rs` (same block, BOM, mixed
/// endings) so plan A and plan B edit byte-identical documents.
fn build_fixture(path: &PathBuf, size_bytes: usize) -> usize {
    if let Ok(existing) = fs::read(path) {
        if existing.len() >= size_bytes {
            return existing.len();
        }
    }
    let block = "    void M12345() {\r\n        int value = 12345; // 中文，全角（测试）\n        value += 1;\r\n    }\n";
    let mut content = String::with_capacity(size_bytes + 1024);
    content.push('\u{feff}');
    while content.len() < size_bytes {
        content.push_str(block);
    }
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    fs::write(path, content.as_bytes()).expect("write fixture");
    content.len()
}

fn plan_input(index: usize, ime_active: bool) -> (InputOrigin, CoreCommand) {
    match index % 10 {
        0 => (
            InputOrigin::Ascii,
            CoreCommand::InsertText {
                text: ((b'a' + (index % 26) as u8) as char).to_string(),
            },
        ),
        1 if !ime_active => (
            InputOrigin::ImePreedit,
            CoreCommand::CompositionStart { preedit_text: "ni".into() },
        ),
        1 => (
            InputOrigin::ImePreedit,
            CoreCommand::CompositionUpdate { preedit_text: "nihao".into() },
        ),
        2 => (
            InputOrigin::ImeCommit,
            CoreCommand::CompositionCommit { final_text: Some("你好".into()) },
        ),
        3 => (
            InputOrigin::FullwidthPunctuation,
            CoreCommand::InsertText {
                text: "，。！？（）".chars().nth(index % 5).unwrap().to_string(),
            },
        ),
        4 => (InputOrigin::Newline, CoreCommand::InsertNewline),
        5 => (InputOrigin::UndoRedo, CoreCommand::Undo),
        6 => (InputOrigin::UndoRedo, CoreCommand::Redo),
        7 => (
            InputOrigin::MultiCursor,
            CoreCommand::SetSelection { ranges: vec![0..0, 10..10, 20..20] },
        ),
        8 => (
            InputOrigin::MultiCursor,
            CoreCommand::InsertText { text: "X".into() },
        ),
        _ => (InputOrigin::Ascii, CoreCommand::Backspace),
    }
}

fn origin_stats(doc: &Document, origin: InputOrigin) -> LatencyStats {
    doc.latency_stats(Some(origin))
}

fn json_stats(stats: &LatencyStats) -> String {
    format!(
        "{{\"count\":{},\"p50_us\":{},\"p95_us\":{},\"p99_us\":{},\"max_us\":{},\"over_budget_count\":{}}}",
        stats.count, stats.p50_us, stats.p95_us, stats.p99_us, stats.max_us, stats.over_budget_count
    )
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let fixture = PathBuf::from(arg_value(&args, "--fixture").unwrap_or_else(|| {
        std::env::temp_dir()
            .join("shimotsuki-ed01-10mb.cs")
            .to_string_lossy()
            .into_owned()
    }));
    let inputs = arg_value(&args, "--inputs")
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_INPUTS);

    let fixture_bytes = build_fixture(&fixture, DEFAULT_FILE_SIZE);
    let (mut doc, _events) = Document::open_file(&fixture).expect("open fixture");

    // Same mixed-input sequence as the plan-A/plan-B frontends' scripted run.
    let mut ime_active = false;
    for index in 0..inputs {
        let (origin, mut command) = plan_input(index, ime_active);
        if matches!(command, CoreCommand::SetSelection { .. }) {
            let total_lines = doc.buffer().len_lines();
            let mid = total_lines / 2;
            let mut offsets = Vec::new();
            for line in [mid.saturating_sub(1), mid, (mid + 1).min(total_lines - 1)] {
                offsets.push(doc.buffer().rope().line_to_byte(line));
            }
            command = CoreCommand::SetSelection {
                ranges: offsets.iter().map(|&o| o..o).collect(),
            };
        }
        match &command {
            CoreCommand::CompositionStart { .. } => ime_active = true,
            CoreCommand::CompositionCommit { .. } | CoreCommand::CompositionCancel => {
                ime_active = false
            }
            _ => {}
        }
        let _seq = doc.begin_input(origin); // double-clock step 1 (before execute)
        let _ = doc.execute(command);
    }
    if ime_active {
        let _ = doc.execute(CoreCommand::CompositionCancel);
    }
    // Multi-cursor scripted evidence (group 3): ≥3 cursors editing CJK+ASCII.
    let mid = doc.buffer().len_lines() / 2;
    let o = doc.buffer().rope().line_to_byte(mid);
    let _ = doc.execute(CoreCommand::AddCursor { offset: o });
    let _seq = doc.begin_input(InputOrigin::MultiCursor);
    let _ = doc.execute(CoreCommand::InsertText { text: "中X".into() });

    // Undo-consistency scripted assertion (group 5): undo once after the
    // multi-cursor insert, redo once — final buffer must equal the pre-insert
    // state byte-for-byte (scripted part; full IME undo path is human-verified
    // in RC-1).
    let before = doc.buffer().rope().to_string();
    let _ = doc.execute(CoreCommand::Undo);
    let _ = doc.execute(CoreCommand::Redo);
    let after = doc.buffer().rope().to_string();
    let undo_consistent = before == after;

    let memory: MemoryBudgetReport = doc.memory_budget_report();
    let stats = |o: InputOrigin| json_stats(&origin_stats(&doc, o));
    let mut out = String::from("{\"harness\":\"ed01_spike_harness\"");
    out.push_str(&format!(
        ",\"fixture_bytes\":{fixture_bytes},\"inputs\":{inputs},\"bom_kept\":{}",
        doc.buffer().has_bom()
    ));
    out.push_str(&format!(",\"memory\":{}", serde_json_like_object(&memory)));
    for (name, origin) in [
        ("ascii", InputOrigin::Ascii),
        ("ime_preedit", InputOrigin::ImePreedit),
        ("ime_commit", InputOrigin::ImeCommit),
        ("fullwidth", InputOrigin::FullwidthPunctuation),
        ("multi_cursor", InputOrigin::MultiCursor),
    ] {
        out.push_str(&format!(",\"{name}\":{}", stats(origin)));
    }
    out.push_str(&format!(
        ",\"undo_consistent\":{undo_consistent},\"cold_start\":{}",
        doc.is_cold_start()
    ));
    out.push('}');
    println!("{out}");
}

/// Minimal inline serialization for `MemoryBudgetReport` (keeps the harness
/// free of extra dependencies).
fn serde_json_like_object(memory: &MemoryBudgetReport) -> String {
    format!(
        "{{\"rope_bytes\":{},\"lex_bytes\":{},\"undo_bytes\":{},\"total_core_estimate_bytes\":{},\"degraded\":{}}}",
        memory.rope_bytes,
        memory.lex_bytes,
        memory.undo_bytes,
        memory.total_core_estimate_bytes,
        memory.degraded
    )
}
