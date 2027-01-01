//! Golden corpus and one-way generation contract tests for the
//! EditorCommandProtocol (sub-5 / FP-5).
//!
//! Generation chain (one-way, enforced here):
//! Rust core types → ts-rs export → `bindings/ed01.d.ts` (committed, compared
//! byte-for-byte) → frontends import the `.d.ts` and must never hand-write
//! protocol types. `bindings/golden_corpus.json` carries one representative
//! JSON sample per `CoreCommand` / `CoreEvent` variant and is shared verbatim
//! by the plan-A TS contract test (vitest) and the plan-B Rust contract test.

/// Shared corpus (commands + events), embedded at compile time.
pub const GOLDEN_CORPUS_JSON: &str = include_str!("../bindings/golden_corpus.json");

/// The generated TS bindings, embedded to prove the committed file matches a
/// fresh regeneration byte-for-byte (hand edits break the build).
pub const COMMITTED_BINDINGS: &str = include_str!("../bindings/ed01.d.ts");

/// Set `SHIMOTSUKI_REGEN_BINDINGS=1` to overwrite `bindings/ed01.d.ts` with a
/// fresh generation (the only sanctioned way to update it).
pub const REGEN_ENV: &str = "SHIMOTSUKI_REGEN_BINDINGS";

/// All 41 `CoreCommand` variants (design.md background §已落地代码取证).
pub const COMMAND_VARIANTS: &[&str] = &[
    // sub-1
    "OpenFile",
    "SaveFile",
    "ReloadFile",
    "ResolveExternalChange",
    // sub-2: selection & multi-cursor
    "SetSelection",
    "AddCursor",
    "RemoveCursor",
    "ClearSecondaryCursors",
    "AlignCursors",
    "SelectWord",
    "SelectLine",
    // sub-2: editing & undo
    "InsertText",
    "DeleteSelection",
    "Backspace",
    "DeleteForward",
    "InsertNewline",
    "Undo",
    "Redo",
    // sub-2: IME composition
    "CompositionStart",
    "CompositionUpdate",
    "CompositionCommit",
    "CompositionCancel",
    // sub-3: edit assists
    "ToggleFold",
    "CollapseAllFolds",
    "ExpandAllFolds",
    "Find",
    "ReplaceNext",
    "ReplaceAll",
    "ClearFind",
    "IndentLines",
    "InsertClosingBracket",
    "QueryBracketMatch",
    "JumpToMatchingBracket",
    // sub-4: viewport & latency
    "SetViewport",
    "ReportRenderSubmitted",
    "QueryLatencyStats",
    "QueryViewportSlice",
    // sub-4a: theme slots and pull-based viewport highlight spans
    "QueryHighlightSpans",
    "SetTheme",
    "SetHighlightEnabled",
    // nav-01
    "SearchEverywhere",
];

/// All 21 `CoreEvent` variants.
pub const EVENT_VARIANTS: &[&str] = &[
    // sub-1
    "FileLoaded",
    "FileSaved",
    "ExternalChangeDetected",
    "ReadOnlyWriteRejected",
    "IoError",
    // sub-2
    "SelectionChanged",
    "TextChanged",
    "UndoStateChanged",
    "CompositionStarted",
    "CompositionUpdated",
    "CompositionEnded",
    // sub-3
    "FoldingChanged",
    // sub-4
    "LargeFileModeChanged",
    "ViewportSliceReady",
    "FoldingDelta",
    "LatencyStatsReport",
    "FindResult",
    "BracketMatchResult",
    // sub-4a: theme slots and pull-based viewport highlight spans
    "HighlightSpansReady",
    "ThemeChanged",
    // nav-01
    "SearchEverywhereResults",
];

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use shimotsuki_core::{
        CoreCommand, CoreEvent, HighlightSpanWire, InputOrigin, MemoryBudgetReport, RgbColor,
        ThemeMode, ThemePalette, ThemeSlot, ViewportSlice,
    };
    use shimotsuki_core::io::{SearchFileHit, SearchSymbolHit, SearchSymbolKind};
    use ts_rs::TS;

    fn parse_corpus() -> (Vec<Value>, Vec<Value>) {
        let root: Value =
            serde_json::from_str(GOLDEN_CORPUS_JSON).expect("golden corpus is valid JSON");
        let commands = root["commands"]
            .as_array()
            .expect("corpus has a commands array")
            .clone();
        let events = root["events"]
            .as_array()
            .expect("corpus has an events array")
            .clone();
        (commands, events)
    }

    /// Externally-tagged variant name of a corpus sample: a unit variant serializes
    /// as a bare string; a fielded variant as a single-key object.
    fn variant_name(sample: &Value) -> String {
        if let Some(name) = sample.as_str() {
            return name.to_string();
        }
        let obj = sample
            .as_object()
            .unwrap_or_else(|| panic!("corpus sample is neither string nor object: {sample}"));
        assert_eq!(
            obj.len(),
            1,
            "externally-tagged sample must have exactly one key: {sample}"
        );
        obj.keys().next().expect("non-empty object").clone()
    }

    #[test]
    fn corpus_counts_match_frozen_protocol() {
        let (commands, events) = parse_corpus();
        assert_eq!(commands.len(), 41, "41 command samples required");
        assert_eq!(events.len(), 21, "21 event samples required");
        assert_eq!(COMMAND_VARIANTS.len(), 41);
        assert_eq!(EVENT_VARIANTS.len(), 21);
    }

    #[test]
    fn corpus_covers_all_variants_exactly() {
        let (commands, events) = parse_corpus();
        let mut cmd_names: Vec<String> = commands.iter().map(variant_name).collect();
        let mut evt_names: Vec<String> = events.iter().map(variant_name).collect();
        cmd_names.sort();
        evt_names.sort();
        let mut expected_cmd: Vec<String> =
            COMMAND_VARIANTS.iter().map(|s| s.to_string()).collect();
        let mut expected_evt: Vec<String> = EVENT_VARIANTS.iter().map(|s| s.to_string()).collect();
        expected_cmd.sort();
        expected_evt.sort();
        assert_eq!(
            cmd_names, expected_cmd,
            "command corpus must cover exactly the 41 frozen variants"
        );
        assert_eq!(
            evt_names, expected_evt,
            "event corpus must cover exactly the 21 frozen variants"
        );
    }

    #[test]
    fn serde_roundtrip_commands_is_byte_identical() {
        let (commands, _) = parse_corpus();
        for sample in &commands {
            let raw = sample.to_string(); // compact canonical form
            let parsed: CoreCommand =
                serde_json::from_str(&raw).unwrap_or_else(|e| panic!("command {raw}: {e}"));
            let reserialized = serde_json::to_string(&parsed).expect("serialize command");
            assert_eq!(reserialized, raw, "command round-trip must be byte-identical");
        }
    }

    #[test]
    fn serde_roundtrip_events_is_byte_identical() {
        let (_, events) = parse_corpus();
        for sample in &events {
            let raw = sample.to_string();
            let parsed: CoreEvent =
                serde_json::from_str(&raw).unwrap_or_else(|e| panic!("event {raw}: {e}"));
            let reserialized = serde_json::to_string(&parsed).expect("serialize event");
            assert_eq!(reserialized, raw, "event round-trip must be byte-identical");
        }
    }

    /// `timestamp_ns: u128` is transported as a decimal string (see the
    /// `u128_decimal` serde helper in core); the full-range round trip must be
    /// lossless — this backs the spike report's核定结论 appendix.
    #[test]
    fn timestamp_ns_u128_roundtrip_is_lossless() {
        let raw = r#"{"ReportRenderSubmitted":{"input_seq":1,"timestamp_ns":"340282366920938463463374607431768211455"}}"#;
        let parsed: CoreCommand = serde_json::from_str(raw).expect("parse ReportRenderSubmitted");
        let CoreCommand::ReportRenderSubmitted { timestamp_ns, .. } = parsed else {
            panic!("expected ReportRenderSubmitted");
        };
        assert_eq!(
            timestamp_ns,
            u128::MAX,
            "u128 full range must survive the string transport"
        );
        assert_eq!(serde_json::to_string(&parsed).unwrap(), raw);
    }

    /// NAV-01: fieldless `SearchSymbolKind` variants serialize as plain
    /// strings (same style as `ThemeMode`). (This lives here instead of
    /// `io/mod.rs` because core has no `serde_json` and its Cargo.toml must
    /// stay untouched.)
    #[test]
    fn search_symbol_kind_serializes_as_a_bare_string() {
        assert_eq!(
            serde_json::to_string(&SearchSymbolKind::Class).unwrap(),
            "\"Class\""
        );
        assert_eq!(
            serde_json::to_string(&SearchSymbolKind::Property).unwrap(),
            "\"Property\""
        );
    }

    /// NAV-01: the result event round-trips byte-identically (the corpus
    /// round-trip tests cover it too; this pins the wire shape explicitly).
    #[test]
    fn search_everywhere_results_roundtrip_is_byte_identical() {
        let event = CoreEvent::SearchEverywhereResults {
            query: "Alpha".to_string(),
            files: vec![SearchFileHit {
                score: 130,
                relative_path: "src/Alpha.cs".to_string(),
                absolute_path: "C:/demo/src/Alpha.cs".into(),
            }],
            symbols: vec![SearchSymbolHit {
                score: 130,
                name: "Alpha".to_string(),
                kind: SearchSymbolKind::Class,
                relative_path: "src/Alpha.cs".to_string(),
                absolute_path: "C:/demo/src/Alpha.cs".into(),
                start_line: 0,
                start_byte: 0,
            }],
            truncated: false,
        };
        let json = serde_json::to_string(&event).unwrap();
        assert_eq!(
            json,
            "{\"SearchEverywhereResults\":{\"query\":\"Alpha\",\"files\":[{\"score\":130,\"relative_path\":\"src/Alpha.cs\",\"absolute_path\":\"C:/demo/src/Alpha.cs\"}],\"symbols\":[{\"score\":130,\"name\":\"Alpha\",\"kind\":\"Class\",\"relative_path\":\"src/Alpha.cs\",\"absolute_path\":\"C:/demo/src/Alpha.cs\",\"start_line\":0,\"start_byte\":0}],\"truncated\":false}}"
        );
        let parsed: CoreEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, event);
    }

    #[test]
    fn exported_bindings_match_committed_file() {
        let regenerated = regenerate_bindings_string().expect("regenerate TS bindings");
        if std::env::var(REGEN_ENV).as_deref() == Ok("1") {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("bindings/ed01.d.ts");
            std::fs::write(&path, &regenerated).expect("write committed bindings");
            eprintln!("bindings regenerated at {}", path.display());
            return;
        }
        assert_eq!(
            COMMITTED_BINDINGS, regenerated,
            "bindings/ed01.d.ts drifted from ts-rs regeneration; \
             never hand-edit: set SHIMOTSUKI_REGEN_BINDINGS=1 and run cargo test -p shimotsuki-protocol"
        );
    }

    /// Regenerate the full `ed01.d.ts` content deterministically: export
    /// `CoreCommand` + `CoreEvent` (and their transitive payload types) into a
    /// fresh temp directory, then concatenate the generated files sorted by name.
    fn regenerate_bindings_string() -> Result<String, Box<dyn std::error::Error>> {
        use std::path::PathBuf;

        let dir: PathBuf = std::env::temp_dir().join(format!(
            "shimotsuki-ed01-bindings-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default()
        ));
        if dir.exists() {
            std::fs::remove_dir_all(&dir)?;
        }
        std::fs::create_dir_all(&dir)?;
        // Protocol types proper…
        CoreCommand::export_all_to(&dir)?;
        CoreEvent::export_all_to(&dir)?;
        // …plus the plan-A host command surfaces that are not reachable from
        // CoreCommand/CoreEvent (design.md 方案 A 类型化命令).
        InputOrigin::export_all_to(&dir)?;
        ViewportSlice::export_all_to(&dir)?;
        MemoryBudgetReport::export_all_to(&dir)?;
        // sub-4a theme/span payload types (some are not direct enum fields,
        // e.g. ThemeSlot and RgbColor inside ThemePalette.slots).
        ThemeMode::export_all_to(&dir)?;
        ThemeSlot::export_all_to(&dir)?;
        RgbColor::export_all_to(&dir)?;
        ThemePalette::export_all_to(&dir)?;
        HighlightSpanWire::export_all_to(&dir)?;
        // nav-01 search payload types (wire projections of the sub-1 search
        // hit types; the explicit exports follow the sub-4a precedent —
        // re-exporting is harmless).
        SearchSymbolKind::export_all_to(&dir)?;
        SearchFileHit::export_all_to(&dir)?;
        SearchSymbolHit::export_all_to(&dir)?;

        let mut names: Vec<String> = std::fs::read_dir(&dir)?
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|x| x == "ts"))
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();

        let mut out = String::from(
            "/**\n * @generated — DO NOT EDIT (ts-rs from shimotsuki-core protocol types).\n",
        );
        out.push_str(" * Regenerate: cd shimotsuki && SHIMOTSUKI_REGEN_BINDINGS=1 cargo test -p shimotsuki-protocol\n");
        out.push_str(" * Wire-format notes: Range<T> = { start, end }; sha256 = 64-char hex string;\n");
        out.push_str(" * timestamp_ns = decimal string; FileFingerprint.modified = { secs_since_epoch, nanos_since_epoch }.\n");
        out.push_str(" */\n");
        for name in &names {
            let content = std::fs::read_to_string(dir.join(name))?;
            out.push_str(&format!("\n// ---- {name} ----\n"));
            out.push_str(&content);
            if !content.ends_with('\n') {
                out.push('\n');
            }
        }
        std::fs::remove_dir_all(&dir).ok();
        Ok(out)
    }
}
