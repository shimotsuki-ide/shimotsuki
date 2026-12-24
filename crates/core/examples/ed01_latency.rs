//! Deterministic 10MB mixed-input latency harness for ED-01 (SC-7 / SC-8).
//!
//! Emits one JSON line per input event on stdout so `perf/scripts/ed01_latency.ps1`
//! can compute nearest-rank p50/p95/p99 and write a baseline/exploratory report.

use std::fs;
use std::path::PathBuf;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use shimotsuki_core::{
    CoreCommand, CoreEvent, Document, InputOrigin, LargeFileMode, UTF8_BOM,
};

const DEFAULT_FILE_SIZE: usize = 10 * 1024 * 1024;
const DEFAULT_INPUTS: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InputMode {
    Ascii,
    Ime,
    Fullwidth,
    Mixed,
}

fn arg_value(args: &[String], key: &str) -> Option<String> {
    args.iter()
        .position(|a| a == key)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn parse_args() -> (PathBuf, usize, usize, InputMode, bool) {
    let args: Vec<String> = std::env::args().collect();
    let fixture = PathBuf::from(arg_value(&args, "--fixture").unwrap_or_else(|| {
        std::env::temp_dir()
            .join("shimotsuki-ed01-10mb.cs")
            .to_string_lossy()
            .into_owned()
    }));
    let runs = arg_value(&args, "--runs")
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);
    let warmup = arg_value(&args, "--warmup")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mode = match arg_value(&args, "--input-mode").as_deref() {
        Some("ascii") => InputMode::Ascii,
        Some("ime") => InputMode::Ime,
        Some("fullwidth") => InputMode::Fullwidth,
        _ => InputMode::Mixed,
    };
    let json = args.iter().any(|a| a == "--json");
    (fixture, runs.max(1), warmup, mode, json)
}

fn build_fixture(path: &PathBuf, size_bytes: usize) -> Vec<u8> {
    if let Ok(existing) = fs::read(path) {
        if existing.len() >= size_bytes {
            return existing;
        }
    }
    let block = "    void M12345() {\r\n        int value = 12345; // \u{4e2d}\u{6587}\u{ff0c}\u{5168}\u{89d2}\u{ff08}\u{6d4b}\u{8bd5}\u{ff09}\n        value += 1;\r\n    }\n";
    let mut content = String::with_capacity(size_bytes + 1024);
    content.push('\u{feff}');
    while content.len() < size_bytes {
        content.push_str(block);
    }
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    fs::write(path, content.as_bytes()).expect("write fixture");
    content.into_bytes()
}

fn now_ns() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
}

fn origin_name(origin: InputOrigin) -> &'static str {
    match origin {
        InputOrigin::Ascii => "Ascii",
        InputOrigin::ImePreedit => "ImePreedit",
        InputOrigin::ImeCommit => "ImeCommit",
        InputOrigin::FullwidthPunctuation => "FullwidthPunctuation",
        InputOrigin::MultiCursor => "MultiCursor",
        InputOrigin::Newline => "Newline",
        InputOrigin::UndoRedo => "UndoRedo",
    }
}

fn plan_input(index: usize, mode: InputMode, ime_active: bool) -> (InputOrigin, &'static str, CoreCommand) {
    let step = match mode {
        InputMode::Ascii => 0,
        InputMode::Ime => 1,
        InputMode::Fullwidth => 3,
        InputMode::Mixed => index % 10,
    };
    match step {
        0 => (
            InputOrigin::Ascii,
            "InsertText",
            CoreCommand::InsertText {
                text: ((b'a' + (index % 26) as u8) as char).to_string(),
            },
        ),
        1 if !ime_active => (
            InputOrigin::ImePreedit,
            "CompositionStart",
            CoreCommand::CompositionStart {
                preedit_text: "ni".into(),
            },
        ),
        1 => (
            InputOrigin::ImePreedit,
            "CompositionUpdate",
            CoreCommand::CompositionUpdate {
                preedit_text: "nihao".into(),
            },
        ),
        2 if ime_active => (
            InputOrigin::ImeCommit,
            "CompositionCommit",
            CoreCommand::CompositionCommit { final_text: None },
        ),
        2 => (
            InputOrigin::ImeCommit,
            "CompositionStart",
            CoreCommand::CompositionStart {
                preedit_text: "\u{4f60}\u{597d}".into(),
            },
        ),
        3 => (
            InputOrigin::FullwidthPunctuation,
            "InsertText",
            CoreCommand::InsertText {
                text: "\u{ff0c}\u{3002}\u{ff01}\u{ff08}\u{ff09}"
                    .chars()
                    .nth(index % 5)
                    .unwrap()
                    .to_string(),
            },
        ),
        4 => (
            InputOrigin::Newline,
            "InsertNewline",
            CoreCommand::InsertNewline,
        ),
        5 => (
            InputOrigin::UndoRedo,
            "Undo",
            CoreCommand::Undo,
        ),
        6 => (
            InputOrigin::UndoRedo,
            "Redo",
            CoreCommand::Redo,
        ),
        7 => (
            InputOrigin::MultiCursor,
            "SetSelection",
            CoreCommand::SetSelection {
                ranges: vec![0..0, 10..10, 20..20],
            },
        ),
        8 => (
            InputOrigin::MultiCursor,
            "InsertText",
            CoreCommand::InsertText { text: "X".into() },
        ),
        _ => (
            InputOrigin::Ascii,
            "Backspace",
            CoreCommand::Backspace,
        ),
    }
}

fn run_once(
    doc: &mut Document,
    inputs: usize,
    mode: InputMode,
    warmup: bool,
    echo_json: bool,
) -> (usize, usize) {
    let mut ime_active = false;
    let mut emitted = 0usize;
    let mut over_budget = 0usize;
    for index in 0..inputs {
        let (origin, command_name, mut command) = plan_input(index, mode, ime_active);
        // Exercise mid-file editing: multi-cursor selections cluster around the
        // mid-file line so viewport catch-up stays bounded while still editing
        // away from the document head.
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
        if matches!(command, CoreCommand::CompositionCommit { .. }) {
            ime_active = false;
        } else if matches!(command, CoreCommand::CompositionStart { .. }) {
            ime_active = true;
        }
        let seq = doc.begin_input(origin);
        // Match the recorder's cold_start pin: sampled before the command completes.
        let cold_start = doc.is_cold_start();
        let t0 = Instant::now();
        let result = doc.execute(command);
        let duration_us = t0.elapsed().as_micros().min(u64::MAX as u128) as u64;
        if result.is_err() && ime_active {
            // Cancel any stray IME state (e.g. Undo flushes preedit) without losing samples.
            ime_active = false;
        }
        let budget = shimotsuki_core::GATE_BUDGET_US;
        if duration_us > budget {
            over_budget += 1;
        }
        if echo_json && !warmup {
            let memory = doc.memory_budget_report();
            println!(
                "{{\"seq\":{seq},\"origin\":\"{}\",\"command\":\"{command_name}\",\"duration_us\":{duration_us},\"cold_start\":{cold_start},\"core_only\":true,\"degraded\":{},\"total_core_estimate_bytes\":{},\"timestamp_ns\":{}}}",
                origin_name(origin),
                memory.degraded,
                memory.total_core_estimate_bytes,
                now_ns()
            );
            emitted += 1;
        }
    }
    if ime_active {
        let _ = doc.execute(CoreCommand::CompositionCancel);
    }
    (emitted, over_budget)
}

fn main() {
    let (fixture, runs, warmup, mode, json) = parse_args();
    let raw = build_fixture(&fixture, DEFAULT_FILE_SIZE);
    let initial_bom = raw.starts_with(UTF8_BOM);

    for run in 0..warmup {
        let (doc, _) = Document::open_file(&fixture).expect("open fixture");
        let mut doc = doc;
        run_once(&mut doc, DEFAULT_INPUTS, mode, true, false);
        if run == 0 && initial_bom && !doc.buffer().has_bom() {
            panic!("BOM lost on open");
        }
    }
    let mut total_over_budget = 0usize;
    let mut total_emitted = 0usize;
    for _ in 0..runs {
        let (mut doc, events) = Document::open_file(&fixture).expect("open fixture");
        assert!(
            events.iter().any(|e| matches!(e, CoreEvent::LargeFileModeChanged { mode: LargeFileMode::Degraded, .. })),
            "10MB fixture must enter degraded mode"
        );
        let (emitted, over_budget) = run_once(&mut doc, DEFAULT_INPUTS, mode, false, json);
        total_emitted += emitted;
        total_over_budget += over_budget;
        let memory = doc.memory_budget_report();
        assert!(
            memory.total_core_estimate_bytes < 300 * 1024 * 1024,
            "core memory budget exceeded: {}",
            memory.total_core_estimate_bytes
        );
        assert!(
            doc.editor().undo_stack().memory_bytes() <= doc.policy().max_undo_bytes,
            "undo memory budget exceeded"
        );
        if json {
            eprintln!(
                "ed01_latency: fixture={} bytes, inputs={emitted}, over_budget={over_budget}, core_estimate={} bytes, degraded={}",
                raw.len(),
                memory.total_core_estimate_bytes,
                memory.degraded
            );
        }
    }
    let _ = total_emitted;
    let _ = total_over_budget;
}
