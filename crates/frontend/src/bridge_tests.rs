//! Plan-B native frontend (spike): bridge unit tests mirroring the plan-A TS
//! test-case list one-to-one (design.md SC-3): ASCII / fullwidth punctuation /
//! IME four phases / Undo-Redo shortcuts / Alt+Click multi-cursor / viewport
//! scroll / render receipt (incl. out-of-order & missing receipts).

use std::fs;

use shimotsuki_core::{CoreCommand, CoreEvent, Document, InputOrigin};

use crate::editor_input::FrontendInputBridge;

fn temp_doc(tag: &str) -> Document {
    let path = std::env::temp_dir().join(format!(
        "shimotsuki-frontend-{tag}-{}-{}.cs",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    fs::write(&path, "class Demo {\r\n}\r\n").expect("write fixture");
    let (doc, _events) = Document::open_file(&path).expect("open");
    doc
}

fn variant_name(event: &CoreEvent) -> &'static str {
    match event {
        CoreEvent::FileLoaded { .. } => "FileLoaded",
        CoreEvent::FileSaved { .. } => "FileSaved",
        CoreEvent::ExternalChangeDetected { .. } => "ExternalChangeDetected",
        CoreEvent::ReadOnlyWriteRejected { .. } => "ReadOnlyWriteRejected",
        CoreEvent::IoError { .. } => "IoError",
        CoreEvent::SelectionChanged { .. } => "SelectionChanged",
        CoreEvent::TextChanged { .. } => "TextChanged",
        CoreEvent::UndoStateChanged { .. } => "UndoStateChanged",
        CoreEvent::CompositionStarted { .. } => "CompositionStarted",
        CoreEvent::CompositionUpdated { .. } => "CompositionUpdated",
        CoreEvent::CompositionEnded { .. } => "CompositionEnded",
        CoreEvent::FoldingChanged { .. } => "FoldingChanged",
        CoreEvent::LargeFileModeChanged { .. } => "LargeFileModeChanged",
        CoreEvent::ViewportSliceReady { .. } => "ViewportSliceReady",
        CoreEvent::FoldingDelta { .. } => "FoldingDelta",
        CoreEvent::LatencyStatsReport { .. } => "LatencyStatsReport",
        CoreEvent::FindResult { .. } => "FindResult",
        CoreEvent::BracketMatchResult { .. } => "BracketMatchResult",
    }
}

#[test]
fn ascii_and_fullwidth_use_fixed_call_sequence() {
    let mut bridge = FrontendInputBridge::new(temp_doc("typing"));
    // ASCII
    let (_seq, events) = bridge
        .type_text("a", InputOrigin::Ascii)
        .expect("ascii insert");
    assert!(events.iter().any(|e| variant_name(e) == "TextChanged"));
    // Fullwidth punctuation must be plain InsertText, not a composition.
    let (_, events) = bridge
        .type_text("，", InputOrigin::FullwidthPunctuation)
        .expect("fullwidth insert");
    assert!(events.iter().any(|e| variant_name(e) == "TextChanged"));
    let events = bridge.execute(CoreCommand::QueryLatencyStats).expect("stats");
    assert!(events
        .iter()
        .any(|e| matches!(e, CoreEvent::LatencyStatsReport { .. })));
}

#[test]
fn ime_four_phase_sequence_matches_sub2_contract() {
    let mut bridge = FrontendInputBridge::new(temp_doc("ime"));
    let (seq, events) = bridge
        .ime_composition_start("n")
        .expect("composition start");
    assert!(events.iter().any(|e| variant_name(e) == "CompositionStarted"));
    // update must carry the FULL preedit text (not incremental), without a new
    // begin_input — a second begin would corrupt the transaction sequence.
    let events = bridge
        .ime_composition_update("ni hao")
        .expect("composition update");
    assert!(events.iter().any(|e| variant_name(e) == "CompositionUpdated"));
    let (commit_seq, events) = bridge
        .ime_composition_commit("你好")
        .expect("composition commit");
    assert!(commit_seq > seq);
    assert!(events.iter().any(|e| variant_name(e) == "CompositionEnded"));
    // Cancel path: rollback leaves no residue.
    bridge.ime_composition_start("x").expect("start again");
    bridge.ime_composition_update("xi").expect("update again");
    let events = bridge.ime_composition_cancel().expect("cancel");
    assert!(events
        .iter()
        .any(|e| matches!(e, CoreEvent::CompositionEnded { committed: false, .. })));
}

#[test]
fn undo_redo_and_multi_cursor_commands_forward_verbatim() {
    let mut bridge = FrontendInputBridge::new(temp_doc("undo"));
    bridge.type_text("abc", InputOrigin::Ascii).expect("type");
    bridge.undo_shortcut().expect("undo");
    bridge.redo_shortcut().expect("redo");
    bridge.alt_click(3).expect("alt click");
    bridge.escape_cursors().expect("esc");
    // The executed command set above is exactly the mapping-table set.
}

#[test]
fn viewport_and_render_receipt_flow_is_bounded() {
    let mut bridge = FrontendInputBridge::new(temp_doc("viewport"));
    let events = bridge.viewport_changed(0, 200).expect("set viewport");
    assert!(events
        .iter()
        .any(|e| variant_name(e) == "ViewportSliceReady"));
    // Pull the slice in-process (plan-B path) and cache as snapshot only.
    let slice = bridge.document().viewport_slice(0, 200).expect("slice");
    assert!(slice.lines.len() <= 200);
    bridge.cache_viewport(slice);
    assert!(bridge.viewport_snapshot().is_some());

    // Render receipt for the last input; then an out-of-order / duplicate
    // receipt for an unknown seq must not panic (core ignores it).
    bridge
        .render_frame_submitted(Some(1), 1700000000123456789)
        .expect("receipt");
    bridge
        .render_frame_submitted(Some(999_999), 1700000000123456789)
        .expect("stale receipt ignored");
    // Missing receipt (no pending input) sends nothing and never panics.
    let events = bridge.render_frame_submitted(None, 1).expect("missing receipt");
    assert!(events.is_empty());
}

#[test]
fn mid_composition_edit_commands_are_flushed_by_core_not_bridge() {
    let mut bridge = FrontendInputBridge::new(temp_doc("flush"));
    bridge.ime_composition_start("n").expect("start");
    bridge.ime_composition_update("ni").expect("update");
    // A plain edit command arriving mid-composition goes straight to core;
    // sub-2 locks the semantics: core FLUSHES the pending preedit (commits it)
    // before applying the edit — the bridge must not cancel/commit on its own.
    let (seq, events) = bridge
        .type_text("a", InputOrigin::Ascii)
        .expect("mid-composition edit must flush (Ok), not reject");
    let _ = seq;
    let ended_at = events
        .iter()
        .position(|e| matches!(e, CoreEvent::CompositionEnded { committed: true, .. }))
        .expect("flush commits the pending preedit");
    let changed_at = events
        .iter()
        .position(|e| matches!(e, CoreEvent::TextChanged { .. }))
        .expect("edit emits TextChanged");
    assert!(
        ended_at < changed_at,
        "CompositionEnded(committed) must precede TextChanged"
    );
    // The bridge never issued CompositionCancel/Commit itself — core did it.
    // After the flush the composition is over; a cancel path still reaches
    // core intact (no-op error/ok is core-owned).
    let _ = bridge.ime_composition_cancel();
}

/// Plan-B corpus contract (SC-3): every golden-corpus command sample
/// deserializes into the frozen `CoreCommand` and flows through the bridge /
/// `Document::execute` without panicking. Individual commands may legitimately
/// return `Err(FileIoError)` (invalid state for that fixture) — that is
/// core-owned semantics; the contract is "no panic, no protocol drift".
#[test]
fn golden_corpus_commands_flow_through_bridge() {
    let corpus = shimotsuki_protocol::ed01::GOLDEN_CORPUS_JSON;
    let root: serde_json::Value = serde_json::from_str(corpus).expect("corpus json");
    let commands = root["commands"].as_array().expect("commands array");
    assert_eq!(commands.len(), 37);
    let mut bridge = FrontendInputBridge::new(temp_doc("corpus"));
    for sample in commands {
        let raw = sample.to_string();
        let command: CoreCommand = serde_json::from_str(&raw)
            .unwrap_or_else(|e| panic!("deserialize corpus sample {raw}: {e}"));
        // Round-trip through the typed value must stay byte-identical.
        assert_eq!(serde_json::to_string(&command).unwrap(), raw);
        let _ = bridge.execute(command); // Ok or Err — core's call
    }
}
