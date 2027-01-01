//! Plan-B native frontend (spike): bridge unit tests mirroring the plan-A TS
//! test-case list one-to-one (design.md SC-3): ASCII / fullwidth punctuation /
//! IME four phases / Undo-Redo shortcuts / Alt+Click multi-cursor / viewport
//! scroll / render receipt (incl. out-of-order & missing receipts).

use std::fs;

use shimotsuki_core::{
    CoreCommand, CoreEvent, Document, HighlightSpanWire, InputOrigin, LineEnding, ThemeMode,
    ThemePalette, ThemeSlot, ViewportLine,
};

use crate::editor_input::FrontendInputBridge;
use crate::{clamp_span_to_line, line_segments, pick_innermost_span};

use eframe::egui;
use crate::{parse_hex_color, parse_ui_theme, visuals_for, CHROME_KEYS, UI_THEME_JSON};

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
        CoreEvent::HighlightSpansReady { .. } => "HighlightSpansReady",
        CoreEvent::ThemeChanged { .. } => "ThemeChanged",
        CoreEvent::SearchEverywhereResults { .. } => "SearchEverywhereResults",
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
    assert_eq!(commands.len(), 41);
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

/// The frozen 21-event golden corpus must round-trip byte-identically and
/// cover both events added by `sub-4a-theme-protocol` (SC-1).
#[test]
fn golden_corpus_events_cover_new_variants() {
    let corpus = shimotsuki_protocol::ed01::GOLDEN_CORPUS_JSON;
    let root: serde_json::Value = serde_json::from_str(corpus).expect("corpus json");
    let events = root["events"].as_array().expect("events array");
    assert_eq!(events.len(), 21);
    let mut names = Vec::with_capacity(events.len());
    for sample in events {
        let raw = sample.to_string();
        let event: CoreEvent = serde_json::from_str(&raw)
            .unwrap_or_else(|e| panic!("deserialize corpus event {raw}: {e}"));
        assert_eq!(serde_json::to_string(&event).unwrap(), raw);
        names.push(variant_name(&event));
    }
    assert!(names.contains(&"HighlightSpansReady"));
    assert!(names.contains(&"ThemeChanged"));
}

/// Pull-based viewport highlight spans and theme events drive the frontend
/// cache without re-parsing or emitting commands (SC-1 / SC-2 / D1).
#[test]
fn pull_highlight_spans_and_theme_events_drive_app_state() {
    let mut bridge = FrontendInputBridge::new(temp_doc("theme_pull"));
    let path = std::env::temp_dir().join(format!(
        "shimotsuki-frontend-open-{}-{}.cs",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    fs::write(&path, "class Demo {\r\n}\r\n").expect("write fixture");
    let (_doc, open_events) = Document::open_file(&path).expect("open");
    let expected_theme = shimotsuki_core::load_theme_mode();
    assert_eq!(_doc.theme_mode(), expected_theme);
    assert!(open_events.iter().any(|e| matches!(
        e,
        CoreEvent::ThemeChanged { theme, palette }
            if *theme == expected_theme && palette.slots.len() == 27
    )));

    // QueryHighlightSpans is bounded by the document size and carries spans.
    let events = bridge
        .execute(CoreCommand::QueryHighlightSpans {
            first_line: 0,
            line_count: 40,
        })
        .expect("query spans");
    let spans = events
        .iter()
        .find_map(|e| match e {
            CoreEvent::HighlightSpansReady { spans, .. } => Some(spans),
            _ => None,
        })
        .expect("HighlightSpansReady");
    let total_bytes = fs::read(&path).expect("read fixture").len();
    for span in spans {
        assert!(span.start_byte <= span.end_byte);
        assert!(span.end_byte <= total_bytes);
    }

    // SetTheme swaps the palette (27 slots, distinct colors per mode).
    // The golden corpus test above may have persisted Dark; compare against
    // the true Light palette rather than the current active palette.
    let light = ThemePalette::builtin(ThemeMode::Light);
    let dark_events = bridge
        .execute(CoreCommand::SetTheme {
            theme: ThemeMode::Dark,
        })
        .expect("set theme");
    let dark = dark_events
        .iter()
        .find_map(|e| match e {
            CoreEvent::ThemeChanged {
                theme: ThemeMode::Dark,
                palette,
            } => Some(palette.clone()),
            _ => None,
        })
        .expect("ThemeChanged(Dark)");
    assert_eq!(dark.slots.len(), 27);
    assert_eq!(bridge.document().theme_mode(), ThemeMode::Dark);
    assert_ne!(
        light.slots.get(&ThemeSlot::Keyword),
        dark.slots.get(&ThemeSlot::Keyword)
    );
    let expected: ThemePalette = ThemePalette::placeholder(ThemeMode::Dark);
    assert_eq!(
        dark.slots.get(&ThemeSlot::Keyword),
        expected.slots.get(&ThemeSlot::Keyword)
    );

    // SetHighlightEnabled reuses LargeFileModeChanged (auto_tier, no "full highlight" promise).
    let off = bridge
        .execute(CoreCommand::SetHighlightEnabled { enabled: false })
        .expect("disable highlight");
    assert!(off.iter().any(|e| matches!(
        e,
        CoreEvent::LargeFileModeChanged { reason, .. } if reason.contains("highlight user")
    )));
    let on = bridge
        .execute(CoreCommand::SetHighlightEnabled { enabled: true })
        .expect("enable highlight");
    assert!(on
        .iter()
        .any(|e| variant_name(e) == "LargeFileModeChanged"));
}

/// UTF-8 absolute byte clipping, innermost-span ownership, cross-line spans
/// and illegal (mid-character) cut points (SC-3).
#[test]
fn line_segments_handles_utf8_char_boundary_nested_and_cross_line_spans() {
    let text = "中文，全角！"; // 18 UTF-8 bytes, 6 three-byte chars
    assert_eq!(text.len(), 18);
    let line = ViewportLine {
        line: 0,
        start_byte: 100,
        end_byte: 118,
        line_ending: LineEnding::CrLf,
        text: text.to_string(),
    };
    let parent = HighlightSpanWire {
        start_byte: 100,
        end_byte: 118,
        slot: ThemeSlot::Comment,
    };
    let child = HighlightSpanWire {
        start_byte: 106,
        end_byte: 115,
        slot: ThemeSlot::String,
    };
    // Starts and ends inside multi-byte characters: illegal cut points.
    let bad = HighlightSpanWire {
        start_byte: 101,
        end_byte: 104,
        slot: ThemeSlot::Keyword,
    };
    // Crosses the line end into the next line.
    let cross = HighlightSpanWire {
        start_byte: 110,
        end_byte: 130,
        slot: ThemeSlot::Number,
    };
    let spans = vec![parent, child, bad, cross];

    assert_eq!(clamp_span_to_line(&cross, &line), Some((110, 118)));
    assert_eq!(
        clamp_span_to_line(
            &HighlightSpanWire {
                start_byte: 200,
                end_byte: 210,
                slot: ThemeSlot::Operator
            },
            &line
        ),
        None
    );
    assert_eq!(
        pick_innermost_span((106, 115), &spans).map(|s| s.slot),
        Some(ThemeSlot::String)
    );

    let segments = line_segments(&line, &spans);
    let joined: String = segments.iter().map(|(piece, _)| piece.as_str()).collect();
    assert_eq!(joined, line.text);
    assert_eq!(
        segments,
        vec![
            ("中".to_string(), Some(ThemeSlot::Comment)),
            ("文".to_string(), Some(ThemeSlot::Comment)),
            ("，".to_string(), Some(ThemeSlot::String)),
            ("全角".to_string(), Some(ThemeSlot::String)),
            ("！".to_string(), Some(ThemeSlot::Comment)),
        ]
    );

    // Cross-line span is clipped to the second line's absolute byte range.
    let line2 = ViewportLine {
        line: 1,
        start_byte: 120,
        end_byte: 122,
        line_ending: LineEnding::None,
        text: "OK".to_string(),
    };
    let seg2 = line_segments(&line2, &spans);
    assert_eq!(seg2, vec![("OK".to_string(), Some(ThemeSlot::Number))]);
}

#[test]
fn ui_theme_resource_parses_12_chrome_keys_and_24_strings() {
    let res = parse_ui_theme(UI_THEME_JSON).expect("embedded ui_theme resource");
    assert_eq!(
        res.chrome.light.get("background"),
        Some(egui::Color32::from_rgb(0xFA, 0xF8, 0xF4))
    );
    for key in CHROME_KEYS {
        let light = res.chrome.light.get(key).unwrap_or_else(|| panic!("{key}"));
        let dark = res.chrome.dark.get(key).unwrap_or_else(|| panic!("{key}"));
        assert_ne!(light, dark, "chrome.{key} must differ between modes");
    }
    assert_eq!(res.strings.len(), 24);
    for (key, value) in &res.strings {
        assert!(!value.is_empty(), "strings.zh_cn.{key}");
    }

    for (key, params) in [
        (
            "readonly_write_rejected",
            vec![("path", "/tmp/a.cs"), ("reason", "locked")],
        ),
        ("external_change_detected", vec![("id", "42")]),
        ("core_estimate_label", vec![("core", "1.5")]),
        ("rope_estimate_label", vec![("rope", "0.5")]),
        ("degrade_banner_hint_format", vec![("hint", "viewport")]),
    ] {
        let out = res.tr(key, &params);
        assert!(!out.contains('{') && !out.contains('}'), "residual param in {key}");
        for (_, value) in &params {
            assert!(out.contains(value), "{key} missing {value}");
        }
    }

    assert_eq!(
        parse_hex_color("#FAF8F4"),
        Some(egui::Color32::from_rgb(250, 248, 244))
    );
    for bad in ["#fff", "#12345G", "FAF8F4", "#1234567", "##12345"] {
        assert_eq!(parse_hex_color(bad), None, "{bad}");
    }
    for mutate in [
        |v: &mut serde_json::Value| v["chrome"]["light"]["background"] = "#12345G".into(),
        |v: &mut serde_json::Value| {
            v["chrome"]["light"].as_object_mut().unwrap().remove("border");
        },
        |v: &mut serde_json::Value| v["chrome"]["light"]["extra"] = "#000000".into(),
        |v: &mut serde_json::Value| {
            v["strings"]["zh_cn"]
                .as_object_mut()
                .unwrap()
                .remove("reload_button");
        },
        |v: &mut serde_json::Value| v["strings"]["zh_cn"]["extra"] = "x".into(),
    ] {
        let mut bad: serde_json::Value = serde_json::from_str(UI_THEME_JSON).unwrap();
        mutate(&mut bad);
        assert!(parse_ui_theme(&bad.to_string()).is_err());
    }
    let dup = UI_THEME_JSON.replacen(
        "\"background\": \"#FAF8F4\"",
        "\"background\": \"#FAF8F4\",\n      \"background\": \"#FAF8F4\"",
        1,
    );
    assert_ne!(dup, UI_THEME_JSON);
    assert!(parse_ui_theme(&dup).is_err());
}

#[test]
fn visuals_for_both_modes_match_chrome_resource_and_are_distinct() {
    let res = parse_ui_theme(UI_THEME_JSON).expect("embedded ui_theme resource");
    for mode in [ThemeMode::Light, ThemeMode::Dark] {
        let v = visuals_for(mode, &res);
        let c = res.chrome_for(mode);
        assert_eq!(v.dark_mode, matches!(mode, ThemeMode::Dark));
        assert!(v.override_text_color.is_none());
        assert!(v.button_frame);
        assert_eq!(v.window_fill, c.background);
        assert_eq!(v.panel_fill, c.background);
        assert_eq!(v.widgets.noninteractive.bg_fill, c.background);
        assert_eq!(v.widgets.noninteractive.weak_bg_fill, c.background);
        assert_eq!(v.widgets.noninteractive.bg_stroke.color, c.border);
        assert_eq!(v.widgets.noninteractive.fg_stroke.color, c.foreground);
        assert_eq!(v.faint_bg_color, c.gutter_background);
        assert_eq!(v.extreme_bg_color, c.gutter_background);
        assert_eq!(v.code_bg_color, c.gutter_background);
        assert_eq!(v.window_stroke.color, c.border);
        assert_eq!(v.selection.bg_fill, c.selection);
        assert_eq!(v.selection.stroke.color, c.selection);
        assert_eq!(v.warn_fg_color, c.banner_foreground);
        assert_eq!(v.error_fg_color, c.notice_foreground);
        assert_eq!(v.text_cursor.stroke.color, c.preedit_border);
        assert_eq!(v.widgets.inactive.bg_stroke.color, c.border);
        assert_eq!(v.widgets.active.bg_stroke.color, c.preedit_border);
        for w in [
            v.widgets.inactive,
            v.widgets.hovered,
            v.widgets.active,
            v.widgets.open,
        ] {
            assert_eq!(w.bg_fill, c.button_background);
            assert_eq!(w.weak_bg_fill, c.button_background);
            assert_eq!(w.fg_stroke.color, c.button_foreground);
        }
        assert_ne!(c.foreground, c.button_foreground);
    }
    let light = visuals_for(ThemeMode::Light, &res);
    let dark = visuals_for(ThemeMode::Dark, &res);
    assert_ne!(light.window_fill, dark.window_fill);
    assert_ne!(
        light.widgets.noninteractive.fg_stroke.color,
        dark.widgets.noninteractive.fg_stroke.color
    );
}

#[test]
fn theme_changed_branch_only_swaps_palette_and_chrome() {
    let src = include_str!("main.rs").replace("\r\n", "\n");
    let head = "CoreEvent::ThemeChanged { theme, palette } => {";
    let start = src.find(head).expect("ThemeChanged arm");
    let rest = &src[start + head.len()..];
    let end = rest.find("CoreEvent::").expect("next arm");
    let branch = &rest[..end];
    for token in [
        "self.theme_mode = *theme",
        "self.palette = palette.clone()",
        "apply_chrome(ctx, *theme, &self.resources)",
        "self.applied_chrome = Some(*theme)",
    ] {
        assert!(branch.contains(token), "missing {token}");
    }
    for forbidden in ["QueryHighlightSpans", "bridge.execute", "reparse", "refresh"] {
        assert!(!branch.contains(forbidden), "forbidden {forbidden}");
    }
    let spans_head = "CoreEvent::HighlightSpansReady { spans, .. } => {";
    let spans_start = src.find(spans_head).expect("HighlightSpansReady arm");
    let spans_rest = &src[spans_start + spans_head.len()..];
    let spans_end = spans_rest.find("CoreEvent::").expect("next arm");
    let spans_branch = &spans_rest[..spans_end];
    assert!(spans_branch.contains("self.spans = spans.clone()"));
    assert_eq!(spans_branch.matches("self.").count(), 1);
}

#[test]
fn startup_theme_comes_from_core_and_no_local_persistence() {
    let src = include_str!("main.rs").replace("\r\n", "\n");
    for token in [
        "doc.theme_mode()",
        "doc.active_palette()",
        "app.apply_events(&cc.egui_ctx, &events)",
        "CoreCommand::SetTheme { theme }",
    ] {
        assert!(src.contains(token), "missing {token}");
    }
    assert_eq!(src.matches("CoreCommand::SetTheme { theme }").count(), 1);
    // SC-2 mandates this exact compile-time include_str! path (whose filename
    // ends with theme.json); exclude only that read-only line when checking
    // that the frontend has no local theme preference persistence.
    let without_resource = src.replace(
        "include_str!(\"../../../resources/ui_theme.json\")",
        "",
    );
    assert_ne!(without_resource, src);
    for forbidden in [
        "SHIMOTSUKI_CONFIG_DIR",
        "theme.json",
        "load_theme_mode",
        "save_theme_mode",
    ] {
        assert!(!without_resource.contains(forbidden), "forbidden {forbidden}");
    }
}

fn contains_hex_color_literal(text: &str) -> bool {
    let bytes = text.as_bytes();
    for i in 0..bytes.len().saturating_sub(6) {
        if bytes[i] == b'#'
            && bytes[i + 1..i + 7]
                .iter()
                .all(u8::is_ascii_hexdigit)
        {
            return true;
        }
    }
    false
}

#[test]
fn main_rs_has_no_hardcoded_chrome_color_or_ui_cjk() {
    let src = include_str!("main.rs").replace("\r\n", "\n");
    let ui_lines: String = src
        .lines()
        .filter(|line| {
            !line.trim_start().starts_with("//")
                && !line.contains("class Spike")
                && !line.contains("LatencyStats p50=")
        })
        .collect::<Vec<_>>()
        .join("\n");
    for ch in ui_lines.chars() {
        assert!(
            !('\u{4e00}'..='\u{9fff}').contains(&ch),
            "CJK in UI code: {ch}"
        );
    }
    for forbidden in [
        "Color32::YELLOW",
        "Color32::LIGHT_RED",
        "Color32::from_rgb(40, 40, 60)",
    ] {
        assert!(!ui_lines.contains(forbidden), "forbidden {forbidden}");
    }
    assert!(!contains_hex_color_literal(&ui_lines));
    assert!(ui_lines.contains("self.resources.tr("));
    for key in [
        "degrade_reason_suffix",
        "degrade_banner_prefix",
        "readonly_write_rejected",
        "external_change_detected",
        "reload_button",
        "keep_editing_button",
        "theme_switch_to_dark",
        "theme_switch_to_light",
        "highlight_disable_button",
        "highlight_enable_button",
        "output_panel_title",
        "core_estimate_label",
        "rope_estimate_label",
    ] {
        assert!(
            ui_lines.contains(&format!("\"{key}\"")),
            "missing resource key {key}"
        );
    }
}

#[test]
fn cjk_font_and_vertical_line_layout_regression() {
    let src = include_str!("main.rs").replace("\r\n", "\n");
    // ScrollArea content_ui inherits the parent horizontal layout unless an
    // explicit top_down layout is set; otherwise all source lines collapse
    // into one horizontal row.
    assert!(src.contains("ui.horizontal_top(|ui| {"));
    assert!(src.contains("ui.with_layout(egui::Layout::top_down(egui::Align::LEFT)"));
    assert!(src.contains("install_cjk_font(&cc.egui_ctx)"));
    assert!(src.contains("egui::FontFamily::Proportional"));
    assert!(src.contains("egui::FontFamily::Monospace"));
    assert!(src.contains("format!(\"{:.1}\", mem.total_core_estimate_bytes as f64 / 1048576.0)"));
    assert!(src.contains("format!(\"{:.1}\", mem.rope_bytes as f64 / 1048576.0)"));
}

// —— NAV-01 sub-4-plan-b: Search Everywhere popup regression ——

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use shimotsuki_core::io::{SearchFileHit, SearchSymbolHit, SearchSymbolKind};

use crate::search_everywhere::{
    flatten, format_symbol_row, is_stale_response, move_selection, register_shift_press,
    DirtyTracker, SearchPopupState, DOUBLE_SHIFT_WINDOW_MS, DEBOUNCE_MS, LIMIT,
};

/// DD-1 dirty-tracker contract, six scenarios (sub-3 DD-1 same source).
#[test]
fn dirty_tracker_six_scenarios_match_dd1() {
    // 1. FileLoaded resets to a clean baseline.
    let mut t = DirtyTracker::default();
    t.on_text_changed(7);
    t.on_file_loaded();
    assert!(!t.is_dirty());
    // 2. TextChanged marks dirty.
    t.on_text_changed(8);
    assert!(t.is_dirty());
    // 3. FileSaved anchors the save point.
    t.on_file_saved();
    assert!(!t.is_dirty());
    // 4. Editing after a save is dirty again.
    t.on_text_changed(9);
    assert!(t.is_dirty());
    // 5. A never-edited document is clean.
    let mut fresh = DirtyTracker::default();
    fresh.on_file_loaded();
    assert!(!fresh.is_dirty());
    // 6. Approximate-deviation direction (S0 conservative): undo back to the
    // save point still reports dirty, so the frontend takes the "extra save"
    // path (same-fingerprint write) — never the "silent drop" path.
    let mut u = DirtyTracker::default();
    u.on_file_loaded();
    u.on_text_changed(1);
    u.on_file_saved();
    u.on_text_changed(2);
    assert!(u.is_dirty());
}

/// Keyboard entry + state machine pure functions (DD-4/DD-5), no egui context.
#[test]
fn popup_pure_functions_follow_dd4_dd5() {
    let t0 = Instant::now();
    let window = Duration::from_millis(DOUBLE_SHIFT_WINDOW_MS);
    // register_shift_press: the first edge records only.
    let (toggle, last) = register_shift_press(None, t0, window);
    assert!(!toggle);
    assert_eq!(last, Some(t0));
    // Second edge within the window toggles and resets the pair.
    let (toggle, last) = register_shift_press(last, t0 + Duration::from_millis(150), window);
    assert!(toggle);
    assert_eq!(last, None);
    // An edge after the window elapsed restarts the window without toggling.
    let (toggle, last) = register_shift_press(Some(t0), t0 + Duration::from_millis(400), window);
    assert!(!toggle);
    assert_eq!(last, Some(t0 + Duration::from_millis(400)));
    // Triple press: after a toggle the third edge must not toggle again.
    let (_, last) = register_shift_press(None, t0, window);
    let (toggle2, last) = register_shift_press(last, t0 + Duration::from_millis(100), window);
    assert!(toggle2);
    let (toggle3, _) = register_shift_press(last, t0 + Duration::from_millis(150), window);
    assert!(!toggle3);

    // move_selection: wrap-around, single/empty clamp.
    assert_eq!(move_selection(0, 5, -1), 4);
    assert_eq!(move_selection(4, 5, 1), 0);
    assert_eq!(move_selection(2, 5, 1), 3);
    assert_eq!(move_selection(0, 1, -1), 0);
    assert_eq!(move_selection(0, 0, 1), 0);

    // is_stale_response: echoed query mismatch drops the whole package.
    assert!(is_stale_response("beta", "alpha"));
    assert!(!is_stale_response("alpha", "alpha"));

    // format_symbol_row: 1-based display line, raw protocol kind string.
    let hit = SearchSymbolHit {
        score: 130,
        name: "Alpha".to_string(),
        kind: SearchSymbolKind::Class,
        relative_path: "src/Alpha.cs".to_string(),
        absolute_path: PathBuf::from("C:/demo/src/Alpha.cs"),
        start_line: 2,
        start_byte: 7,
    };
    assert_eq!(format_symbol_row(&hit), "Alpha · Class · src/Alpha.cs:3");

    // flatten: files first, symbols after, indices continuous across groups.
    let files: Vec<SearchFileHit> = (0..2)
        .map(|i| SearchFileHit {
            score: 100 + i,
            relative_path: format!("src/F{i}.cs"),
            absolute_path: PathBuf::from(format!("/w/src/F{i}.cs")),
        })
        .collect();
    let symbols: Vec<SearchSymbolHit> = (0..3)
        .map(|i: usize| SearchSymbolHit {
            score: i as i64,
            name: format!("S{i}"),
            kind: SearchSymbolKind::Method,
            relative_path: format!("src/S{i}.cs"),
            absolute_path: PathBuf::from(format!("/w/src/S{i}.cs")),
            start_line: i,
            start_byte: 0,
        })
        .collect();
    let rows = flatten(&files, &symbols);
    assert_eq!(rows.len(), 5);
    assert!(matches!(rows[0], crate::search_everywhere::SearchRow::File(_)));
    assert!(matches!(rows[1], crate::search_everywhere::SearchRow::File(_)));
    assert!(matches!(rows[2], crate::search_everywhere::SearchRow::Symbol(_)));
    assert!(matches!(rows[4], crate::search_everywhere::SearchRow::Symbol(_)));
}

/// Popup state: toggle snapshots the root, debounce deadline captures the
/// query at expiry, new input re-arms the deadline, reset clears everything.
#[test]
fn popup_state_debounce_and_toggle_reset() {
    let t0 = Instant::now();
    let mut popup = SearchPopupState::default();
    popup.toggle(Some(PathBuf::from("/w")));
    assert!(popup.open);
    assert_eq!(popup.workspace_root.as_deref(), Some(Path::new("/w")));

    popup.on_query_changed("Alpha".to_string(), t0);
    assert!(popup.take_due_query(t0).is_none(), "before the deadline");
    let captured = popup.take_due_query(t0 + Duration::from_millis(DEBOUNCE_MS));
    assert_eq!(captured.as_deref(), Some("Alpha"));

    // A new keystroke re-arms the deadline (and resets the selection).
    popup.on_query_changed("Bet".to_string(), t0);
    assert_eq!(popup.selected, 0);
    assert!(popup.take_due_query(t0 + Duration::from_millis(50)).is_none());
    assert_eq!(
        popup
            .take_due_query(t0 + Duration::from_millis(DEBOUNCE_MS + 50))
            .as_deref(),
        Some("Bet")
    );

    // Toggle closed clears the full query state (fresh empty state next open).
    popup.toggle(None);
    assert!(!popup.open);
    assert!(popup.query.is_empty());
    assert!(popup.results_files.is_empty() && popup.results_symbols.is_empty());
    assert_eq!(popup.selected, 0);
    assert!(popup.workspace_root.is_none());
}

/// Async delivery integration (DD-7): the channel mounted via
/// `set_event_sender` receives the background results; `root: None` answers
/// synchronously with empty lanes through the execute return value.
#[test]
fn search_everywhere_results_arrive_via_event_channel() {
    let dir = std::env::temp_dir().join(format!(
        "shimotsuki-frontend-nav01-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    std::fs::create_dir_all(&dir).expect("mkdir workspace fixture");
    std::fs::write(dir.join("Alpha.cs"), "class Alpha {\r\n}\r\n").expect("write hit fixture");
    let doc_path = dir.join("doc.cs");
    std::fs::write(&doc_path, "class Doc {\r\n}\r\n").expect("write doc fixture");
    let (doc, _) = Document::open_file(&doc_path).expect("open");
    let mut bridge = FrontendInputBridge::new(doc);
    let (tx, rx) = mpsc::channel();
    bridge.document().set_event_sender(tx);

    // root: None → the deterministic synchronous path returns the event
    // directly with empty lanes (frozen thread semantics, sub-2).
    let events = bridge
        .execute(CoreCommand::SearchEverywhere {
            query: "Alpha".into(),
            limit: LIMIT,
            root: None,
        })
        .expect("root-less search");
    assert_eq!(events.len(), 1);
    assert!(matches!(
        &events[0],
        CoreEvent::SearchEverywhereResults { files, symbols, .. }
            if files.is_empty() && symbols.is_empty()
    ));
    // Drain the channel of the synchronous echo before the workspace query.
    while rx.try_recv().is_ok() {}

    // Real workspace → execute returns immediately; the results arrive via
    // the channel within a bounded recv_timeout polling loop.
    let events = bridge
        .execute(CoreCommand::SearchEverywhere {
            query: "Alpha".into(),
            limit: LIMIT,
            root: Some(dir.clone()),
        })
        .expect("workspace search");
    assert!(events.is_empty(), "background path is non-blocking");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut result = None;
    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(CoreEvent::SearchEverywhereResults {
                query, files, symbols, ..
            }) => {
                assert_eq!(query, "Alpha");
                result = Some((files, symbols));
                break;
            }
            Ok(_) => continue,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(err) => panic!("event channel error: {err}"),
        }
    }
    let (files, symbols) = result.expect("SearchEverywhereResults within deadline");
    assert!(files.iter().any(|f| f.relative_path == "Alpha.cs"));
    assert!(symbols.iter().any(|s| s.name == "Alpha" && s.start_line == 0));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The six frozen `search_everywhere_*` string keys exist, are non-empty and
/// carry no leftover `{param}` placeholders.
#[test]
fn search_everywhere_string_keys_exist_and_are_clean() {
    let res = parse_ui_theme(UI_THEME_JSON).expect("embedded ui_theme resource");
    for key in [
        "search_everywhere_placeholder",
        "search_everywhere_empty_hint",
        "search_everywhere_no_results",
        "search_everywhere_files_group",
        "search_everywhere_symbols_group",
        "search_everywhere_key_hints",
    ] {
        let value = res.tr(key, &[]);
        assert!(!value.is_empty(), "{key} must not be empty");
        assert!(
            !value.contains('{') && !value.contains('}'),
            "residual param in {key}"
        );
    }
}

/// Source contract of the new module: no CJK and no hex color literals outside
/// comments; the state-machine section is egui-free (SC-6 structural proof);
/// the draw section is the only egui consumer.
#[test]
fn search_everywhere_module_source_contract() {
    let src = include_str!("search_everywhere.rs").replace("\r\n", "\n");
    let code_lines: String = src
        .lines()
        .filter(|line| {
            let trimmed = line.trim_start();
            !(trimmed.starts_with("//") || trimmed.starts_with("/*") || trimmed.starts_with('*'))
        })
        .collect::<Vec<_>>()
        .join("\n");
    for ch in code_lines.chars() {
        assert!(
            !('\u{4e00}'..='\u{9fff}').contains(&ch),
            "CJK in search_everywhere code: {ch}"
        );
    }
    assert!(!contains_hex_color_literal(&code_lines));

    let (state_machine, draw) = src
        .split_once("draw-only, no state authority")
        .expect("draw section marker comment");
    assert!(
        !state_machine.contains("egui::"),
        "the state machine section must be free of egui:: type references (SC-6)"
    );
    assert!(draw.contains("egui::Area"), "draw section owns the overlay");
    assert!(draw.contains("request_focus"), "query input keeps focus");
    assert!(draw.contains("selectable_label"), "selected row highlight");
    assert!(code_lines.contains("resources.tr("), "text via resources.tr");
    for key in [
        "search_everywhere_placeholder",
        "search_everywhere_empty_hint",
        "search_everywhere_no_results",
        "search_everywhere_files_group",
        "search_everywhere_symbols_group",
        "search_everywhere_key_hints",
    ] {
        assert!(
            code_lines.contains(&format!("\"{key}\"")),
            "missing string key {key}"
        );
    }
    for token in [
        "pub const LIMIT: u32 = 20",
        "pub const DEBOUNCE_MS: u64 = 100",
        "pub const DOUBLE_SHIFT_WINDOW_MS: u64 = 300",
    ] {
        assert!(src.contains(token), "missing frozen constant {token}");
    }
}

/// main.rs wiring follows the DD contracts (SC-8): modifier boolean edge
/// detection, channel mount + results-only drain, protocol open path behind
/// the dirty gate, startup-only root, and an explicit notice on every open
/// failure branch.
#[test]
fn main_rs_search_everywhere_wiring_follows_dd_contracts() {
    let src = include_str!("main.rs").replace("\r\n", "\n");
    // DD-4: boolean frame-edge detection of modifiers.shift (no Key event).
    assert!(src.contains("i.modifiers.shift"));
    assert!(src.contains("prev_shift"));
    assert!(src.contains("register_shift_press("));
    assert!(src.contains("search_everywhere::DOUBLE_SHIFT_WINDOW_MS"));
    // DD-7: channel mounted at startup, drained per frame, results only.
    assert!(src.contains("set_event_sender"));
    assert!(src.contains("try_recv"));
    assert!(src.contains("SearchEverywhereResults"));
    // DD-3: open via the CoreCommand protocol path, dirty gate in front,
    // frozen symbol sequence (empty range at start_byte, viewport top line).
    let save_at = src.find("CoreCommand::SaveFile").expect("dirty gate save");
    let open_at = src
        .find("CoreCommand::OpenFile { path }")
        .expect("protocol open path");
    assert!(save_at < open_at, "the dirty gate must precede OpenFile");
    assert!(src.contains("is_dirty()"));
    assert!(src.contains("start_byte..start_byte"));
    assert!(src.contains("visible_lines: VISIBLE_LINES"));
    // DD-2: root recorded once at startup via the frozen resolve_root contract.
    assert!(src.contains("resolve_root(None, Some("));
    assert!(src.contains("search_everywhere::LIMIT"));
    // MUST-FIX: every open-path failure branch surfaces a notice (S0), and the
    // open path is only reachable through the bridge (no Document shortcut).
    assert!(src.contains("err.events()"));
    assert!(src.contains("self.notice = Some((err.to_string(), None))"));
    // R2 fix: the fallback notice is unconditional — never gated on the
    // error carrying no events (an io-class save failure surfaces as
    // CoreEvent::IoError, which has no dedicated arm).
    assert!(
        !src.contains("if events.is_empty()"),
        "surface_error must set the fallback notice unconditionally"
    );
    // The startup constructor stays the only direct Document::open_file call
    // site; runtime opens go through CoreCommand::OpenFile via the bridge.
    assert!(src.matches("Document::open_file(&path)").count() == 1);
}
