//! White-box unit tests of the large file degradation of the highlight.
//!
//! The tests cover the threshold of the degradation, the three tiers, the
//! escalation of the automatic tier, the two layer tier model (the manual
//! switch of the user), the viewport path of the scrolling, the snapshot
//! cache, the windowed diff, the budget report, the life cycle of the
//! parsers and the observability of the errors.

use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::Instant;

use sha2::{Digest, Sha256};

use super::degrade::{HighlightBudgetObservation, HighlightDegradePolicy, HighlightDegradeTier};
use super::engine::{Highlighter, ParseMode, DEFAULT_IDLE_STEPS_BEFORE_PARSER_RELEASE};
use super::language::HighlightLanguage;
use super::parser_pool::ParserPool;

use crate::buffer::{Document, TextBuffer, TextEdit};
use crate::io::{CoreCommand, CoreEvent};
use crate::test_support::TestDir;
// The large file policy is reached through the public surface of the crate:
// the highlight module must not depend on the editing module, not even in
// its tests.
use crate::{LargeFileMode, LargeFilePolicy, LARGE_FILE_THRESHOLD_BYTES};

/// The path of a sample file of the repository.
fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("highlight")
        .join(name)
}

/// The content of a sample file of the repository.
fn read_sample(name: &str) -> String {
    let path = fixture_path(name);
    let content = std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("the sample {} must exist: {err}", path.display()));
    assert!(
        !content.is_empty(),
        "the sample must not be empty: {}",
        path.display()
    );
    content
}

/// A buffer that holds the content of a sample.
fn sample_buffer(lang: HighlightLanguage, source: &str) -> TextBuffer {
    let name = format!("sample.{}", lang.id());
    TextBuffer::from_bytes(name, source.as_bytes()).expect("the sample must be valid UTF-8")
}

/// The first byte of a line of a text.
fn line_start(source: &str, line: usize) -> usize {
    let mut offset = 0usize;
    for (index, current) in source.split_inclusive('\n').enumerate() {
        if index == line {
            return offset;
        }
        offset += current.len();
    }
    source.len()
}

/// Collect every regular file of a directory tree.
fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, out);
        } else if path.is_file() {
            out.push(path);
        }
    }
}

/// The lines of the highlight module that hold a needle outside of a
/// comment.
fn count_needles_in_highlight_module(needles: &[&str]) -> Vec<String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join("highlight");
    let mut files = Vec::new();
    collect_files(&root, &mut files);
    files.sort();
    let mut hits = Vec::new();
    for file in files {
        let Ok(content) = fs::read_to_string(&file) else {
            continue;
        };
        for (number, line) in content.lines().enumerate() {
            if line.trim_start().starts_with("//") {
                // A comment line may mention the needle; it is not a
                // constant of the code.
                continue;
            }
            for needle in needles {
                if line.contains(needle) {
                    hits.push(format!("{}:{} [{needle}]", file.display(), number + 1));
                }
            }
        }
    }
    hits
}

/// The sha256 of a file.
fn sha256_of(path: &Path) -> String {
    let bytes = fs::read(path).expect("the file must exist");
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    format!("{:x}", hasher.finalize())
}

#[test]
fn the_threshold_of_the_degradation_comes_from_the_large_file_policy() {
    assert_eq!(
        LargeFilePolicy::default().threshold_bytes,
        LARGE_FILE_THRESHOLD_BYTES,
        "the large file policy must keep its own threshold"
    );
    let policy = HighlightDegradePolicy::new(LargeFilePolicy::default().threshold_bytes);
    assert_eq!(
        policy.threshold_bytes, LARGE_FILE_THRESHOLD_BYTES,
        "the highlight must use the threshold of the large file policy"
    );
}

#[test]
fn the_highlight_module_holds_no_parallel_threshold_constant() {
    // The needles are assembled at runtime: the source of the test must not
    // contain the patterns it searches for.
    let ten_mib = format!("10 * {} * {}", 1024, 1024);
    let ten_mib_digits = format!("{}", 10_u64 * 1024 * 1024);
    let hits = count_needles_in_highlight_module(&[ten_mib.as_str(), ten_mib_digits.as_str()]);
    assert!(
        hits.is_empty(),
        "the highlight module must not declare a threshold of its own: {hits:?}"
    );
}

#[test]
fn the_highlight_module_never_depends_on_the_editing_module() {
    let import = format!("use crate::{}", "edit");
    let path = format!("crate::{}::", "edit");
    let hits = count_needles_in_highlight_module(&[import.as_str(), path.as_str()]);
    assert!(
        hits.is_empty(),
        "the highlight module must not depend on the editing module: {hits:?}"
    );
}

#[test]
fn the_tier_of_a_size_is_decided_by_the_threshold() {
    let policy = HighlightDegradePolicy::new(LARGE_FILE_THRESHOLD_BYTES);
    assert_eq!(
        policy.tier_for_size(LARGE_FILE_THRESHOLD_BYTES - 1),
        HighlightDegradeTier::Normal
    );
    assert_eq!(
        policy.tier_for_size(LARGE_FILE_THRESHOLD_BYTES),
        HighlightDegradeTier::Viewport
    );
    assert_eq!(
        policy.tier_for_size(LARGE_FILE_THRESHOLD_BYTES + 1),
        HighlightDegradeTier::Viewport
    );
}

#[test]
fn the_tier_names_and_the_highlight_flag_are_stable() {
    assert_eq!(HighlightDegradeTier::Normal.as_str(), "normal");
    assert_eq!(HighlightDegradeTier::Viewport.as_str(), "viewport");
    assert_eq!(HighlightDegradeTier::Disabled.as_str(), "disabled");
    assert!(HighlightDegradeTier::Normal.produces_highlight());
    assert!(HighlightDegradeTier::Viewport.produces_highlight());
    assert!(!HighlightDegradeTier::Disabled.produces_highlight());
}

#[test]
fn the_escalation_moves_one_tier_at_a_time() {
    let policy = HighlightDegradePolicy::new(LARGE_FILE_THRESHOLD_BYTES);
    let over_memory = HighlightBudgetObservation {
        highlight_bytes: policy.budget_bytes + 1,
        parse_micros: 0,
        live_parsers: 1,
    };
    let over_time = HighlightBudgetObservation {
        highlight_bytes: 0,
        parse_micros: policy.max_full_parse_micros + 1,
        live_parsers: 1,
    };
    // Nothing exceeds its budget: the tier stays. Every tier compares the
    // parse time against its own budget, so the observation depends on the
    // tier that is observed.
    let within_normal = HighlightBudgetObservation {
        highlight_bytes: policy.budget_bytes,
        parse_micros: policy.max_full_parse_micros,
        live_parsers: 1,
    };
    let within_viewport = HighlightBudgetObservation {
        highlight_bytes: policy.budget_bytes,
        parse_micros: policy.max_viewport_parse_micros,
        live_parsers: 1,
    };

    // The memory budget is checked first and moves one tier at a time.
    assert_eq!(
        policy.escalated_tier(HighlightDegradeTier::Normal, &over_memory),
        HighlightDegradeTier::Viewport,
        "an exhausted memory budget drops the normal tier to the viewport tier"
    );
    assert_eq!(
        policy.escalated_tier(HighlightDegradeTier::Viewport, &over_memory),
        HighlightDegradeTier::Disabled,
        "an exhausted memory budget stops the highlight in the viewport tier"
    );
    assert_eq!(
        policy.escalated_tier(HighlightDegradeTier::Disabled, &over_memory),
        HighlightDegradeTier::Disabled,
        "the disabled tier stays disabled"
    );
    // The parse time moves the tier of the parse that was too slow.
    assert_eq!(
        policy.escalated_tier(HighlightDegradeTier::Normal, &over_time),
        HighlightDegradeTier::Viewport
    );
    assert_eq!(
        policy.escalated_tier(
            HighlightDegradeTier::Viewport,
            &HighlightBudgetObservation {
                highlight_bytes: 0,
                parse_micros: policy.max_viewport_parse_micros + 1,
                live_parsers: 1,
            }
        ),
        HighlightDegradeTier::Disabled
    );
    // Nothing exceeds its budget: the tier stays.
    assert_eq!(
        policy.escalated_tier(HighlightDegradeTier::Normal, &within_normal),
        HighlightDegradeTier::Normal
    );
    assert_eq!(
        policy.escalated_tier(HighlightDegradeTier::Viewport, &within_viewport),
        HighlightDegradeTier::Viewport
    );
}

#[test]
fn the_escalation_never_returns_to_the_normal_tier() {
    let policy = HighlightDegradePolicy::new(LARGE_FILE_THRESHOLD_BYTES);
    let over = HighlightBudgetObservation {
        highlight_bytes: policy.budget_bytes + 1,
        parse_micros: u64::MAX,
        live_parsers: 1,
    };
    for start in [
        HighlightDegradeTier::Normal,
        HighlightDegradeTier::Viewport,
        HighlightDegradeTier::Disabled,
    ] {
        let escalated = policy.escalated_tier(start, &over);
        assert!(
            !matches!(escalated, HighlightDegradeTier::Normal),
            "the escalation of {start:?} must never produce the normal tier"
        );
    }
}

#[test]
fn the_confirmed_budget_defaults_are_the_asserted_ones() {
    let policy = HighlightDegradePolicy::default();
    assert_eq!(policy.max_live_parsers, 2);
    assert_eq!(policy.budget_bytes, 128 * 1024 * 1024);
    assert_eq!(policy.max_full_parse_micros, 500_000);
    assert_eq!(policy.max_viewport_parse_micros, 50_000);
}

/// A C# document of at least the given size.
fn large_csharp_document(dir: &TestDir, size_bytes: usize) -> PathBuf {
    csharp_document(dir, "large.cs", size_bytes)
}

/// A C# document of at least the given size under the given name.
fn csharp_document(dir: &TestDir, name: &str, size_bytes: usize) -> PathBuf {
    let path = dir.file(name);
    std::fs::write(&path, build_csharp_text(size_bytes).as_bytes())
        .expect("the fixture must be written");
    path
}

/// Synthetic C# text of at least the given size.
fn build_csharp_text(size_bytes: usize) -> String {
    let block =
        "    void M12345() {\r\n        int value = 12345; // a comment\r\n        value += 1;\r\n    }\n";
    let mut content = String::with_capacity(size_bytes + 1024);
    while content.len() < size_bytes {
        content.push_str(block);
    }
    content
}

#[test]
fn the_viewport_tier_never_builds_a_whole_document_tree() {
    let source = read_sample("sample.cs");
    let buffer = sample_buffer(HighlightLanguage::CSharp, &source);
    let mut highlighter = Highlighter::new();
    highlighter.set_language(Some(HighlightLanguage::CSharp));
    highlighter.set_tier(HighlightDegradeTier::Viewport);
    assert!(highlighter.is_degraded());
    assert_eq!(highlighter.effective_tier(), HighlightDegradeTier::Viewport);

    highlighter
        .reparse_all(&buffer)
        .expect("the degraded parse must not fail");
    assert!(
        highlighter.tree().is_none(),
        "the viewport tier must not hold a whole document tree"
    );
    assert!(highlighter.snapshot().is_none());
    assert!(!highlighter.is_stale());
    assert!(highlighter.pending_line_ranges().is_empty());

    // The idle step of the viewport tier does not rebuild the document.
    highlighter.invalidate(&[0..10], 7);
    assert_eq!(highlighter.run_idle_step(&buffer), 0);
    assert!(highlighter.tree().is_none());
    assert!(highlighter.pending_line_ranges().is_empty());
}

#[test]
fn the_viewport_tier_answers_the_viewport_path() {
    let source = read_sample("sample.cs");
    let buffer = sample_buffer(HighlightLanguage::CSharp, &source);
    let mut highlighter = Highlighter::new();
    highlighter.set_language(Some(HighlightLanguage::CSharp));
    highlighter.set_tier(HighlightDegradeTier::Viewport);

    let first = line_start(&source, 5);
    let last = line_start(&source, 8);
    highlighter
        .reparse_range(&buffer, first..last)
        .expect("the viewport range must be parsed");
    assert_eq!(highlighter.parse_mode(), ParseMode::Range);
    let spans = highlighter.snapshot().expect("a snapshot").spans;
    assert!(!spans.is_empty(), "the viewport range must be highlighted");
    for span in &spans {
        assert!(
            span.start_byte >= first && span.end_byte <= last,
            "the span {span:?} must stay inside the requested range"
        );
    }
}

#[test]
fn the_viewport_tier_holds_no_whole_document_tree() {
    // The document must be larger than the policy window: otherwise the
    // window covers the whole document and the bound is meaningless.
    let mut source = String::new();
    for index in 0..1200 {
        source.push_str(&format!("    int value{index} = {index};\n"));
    }
    let buffer = sample_buffer(HighlightLanguage::CSharp, &source);
    let mut highlighter = Highlighter::new();
    highlighter.set_language(Some(HighlightLanguage::CSharp));
    highlighter.set_tier(HighlightDegradeTier::Viewport);

    let total_lines = buffer.len_lines();
    let line_window = LargeFilePolicy::default().window(0, total_lines);
    let first = line_start(&source, line_window.start);
    let last = line_start(&source, line_window.end);
    let window_bytes = last - first;
    assert!(
        window_bytes < source.len(),
        "the policy window must be smaller than the document: {window_bytes} vs {}",
        source.len()
    );
    highlighter
        .reparse_range(&buffer, first..last)
        .expect("the viewport range must be parsed");
    let tree = highlighter
        .tree()
        .expect("the viewport tier still answers the viewport path");
    let root = tree.root_node();
    let covered = root.end_byte().saturating_sub(root.start_byte());
    // The factor two is a fixed constant: it leaves room for the root node
    // that tree-sitter extends to the neighbouring token at the border of
    // the range.
    assert!(
        covered <= window_bytes * 2,
        "the tree of the viewport tier must not cover the whole document: {covered} bytes for a window of {window_bytes} bytes"
    );
}

#[test]
fn the_viewport_parse_is_bounded_by_the_window_and_not_by_the_document() {
    // The same window is parsed in a document of one megabyte and in a
    // document of ten megabytes. The cost of the viewport path must not
    // depend on the size of the document: the ratio of the two parse times
    // stays below a generous factor of ten. The criterion is deliberately
    // loose, because a wall clock assertion would be brittle.
    let dir = TestDir::new("highlight-viewport-bound");
    let small_path = csharp_document(&dir, "small.cs", LARGE_FILE_THRESHOLD_BYTES / 10);
    let large_path = csharp_document(&dir, "large.cs", LARGE_FILE_THRESHOLD_BYTES);

    let window = 64 * 1024..96 * 1024;
    let small = viewport_parse_micros(&small_path, window.clone());
    let large = viewport_parse_micros(&large_path, window);
    // The smaller measurement is the reference: a ratio is only meaningful
    // when the reference is not zero.
    let reference = if small == 0 { 1 } else { small };
    let ratio = large as f64 / reference as f64;
    assert!(
        ratio < 10.0,
        "the viewport parse must not depend on the size of the document: {small}us for 1MB against {large}us for 10MB"
    );
}

/// The time that the viewport path needs for the given byte window of the
/// given document.
fn viewport_parse_micros(path: &Path, window: Range<usize>) -> u64 {
    let bytes = fs::read(path).expect("the fixture must be readable");
    let buffer = TextBuffer::from_bytes("large.cs", &bytes).expect("the fixture must be valid UTF-8");
    let mut highlighter = Highlighter::new();
    highlighter.set_language(Some(HighlightLanguage::CSharp));
    highlighter.set_tier(HighlightDegradeTier::Viewport);
    // The first parse pays for the warm up of the parser, the following
    // ones measure the steady state of the viewport path.
    let mut best = u64::MAX;
    for _ in 0..3 {
        highlighter
            .reparse_range(&buffer, window.clone())
            .expect("the viewport range must be parsed");
        best = best.min(highlighter.last_viewport_parse_micros());
    }
    best
}

#[test]
fn the_disabled_tier_stops_the_highlight_completely() {
    let source = read_sample("sample.cs");
    let buffer = sample_buffer(HighlightLanguage::CSharp, &source);
    let mut highlighter = Highlighter::new();
    highlighter.set_language(Some(HighlightLanguage::CSharp));
    highlighter.set_tier(HighlightDegradeTier::Disabled);
    assert_eq!(highlighter.effective_tier(), HighlightDegradeTier::Disabled);

    highlighter
        .reparse_all(&buffer)
        .expect("the disabled parse must not fail");
    let first = line_start(&source, 5);
    let last = line_start(&source, 8);
    highlighter
        .reparse_range(&buffer, first..last)
        .expect("the disabled range parse must not fail");
    highlighter.invalidate(&[0..10], 7);
    assert_eq!(highlighter.run_idle_step(&buffer), 0);

    assert!(highlighter.tree().is_none());
    assert!(highlighter.snapshot().is_none());
    assert!(highlighter.spans_in_lines(0, 32).is_empty());
    assert!(!highlighter.is_stale());
    assert!(highlighter.pending_line_ranges().is_empty());
}

#[test]
fn the_tier_change_resets_the_incremental_state() {
    let source = read_sample("sample.cs");
    let buffer = sample_buffer(HighlightLanguage::CSharp, &source);
    let mut highlighter = Highlighter::new();
    highlighter.set_language(Some(HighlightLanguage::CSharp));
    highlighter
        .reparse_all(&buffer)
        .expect("the document must be parsed");
    highlighter.invalidate(&[0..10], 3);
    // The invalidation is observable as an outdated highlight: the dirty
    // byte range is recorded, the dirty line range is computed by the
    // following synchronization step.
    assert!(highlighter.is_stale());
    assert!(
        highlighter.has_pending_dirty_bytes(),
        "the invalidation must leave a dirty byte range"
    );

    highlighter.set_tier(HighlightDegradeTier::Viewport);
    assert!(
        !highlighter.has_pending_dirty_bytes(),
        "the tier change must clear the dirty byte ranges"
    );
    assert!(
        !highlighter.has_pending_delta(),
        "the tier change must clear any pending delta"
    );
    assert!(highlighter.pending_line_ranges().is_empty());
    assert!(highlighter.tree().is_none());
    assert!(highlighter.snapshot().is_none());
    assert_eq!(highlighter.parse_mode(), ParseMode::Incremental);
    assert!(!highlighter.is_stale());
}

#[test]
fn leaving_the_degraded_mode_rebuilds_the_document() {
    let source = read_sample("sample.cs");
    let buffer = sample_buffer(HighlightLanguage::CSharp, &source);
    let mut highlighter = Highlighter::new();
    highlighter.set_language(Some(HighlightLanguage::CSharp));
    highlighter.set_degraded(true);
    assert!(highlighter.is_degraded());
    highlighter
        .reparse_all(&buffer)
        .expect("the degraded parse must not fail");
    assert!(highlighter.tree().is_none());

    highlighter.set_degraded(false);
    assert!(!highlighter.is_degraded());
    highlighter
        .reparse_all(&buffer)
        .expect("the document must be parsed");
    let spans = highlighter.snapshot().expect("a snapshot").spans;
    assert!(
        !spans.is_empty(),
        "the document must be highlighted after the degraded mode is left"
    );
}

#[test]
fn the_user_override_follows_the_two_layer_model() {
    // Without an override the effective tier is the automatic tier.
    let mut highlighter = Highlighter::new();
    highlighter.set_language(Some(HighlightLanguage::CSharp));
    highlighter.set_tier(HighlightDegradeTier::Viewport);
    assert_eq!(highlighter.user_tier(), None);
    assert_eq!(highlighter.effective_tier(), HighlightDegradeTier::Viewport);

    // The user selects the viewport tier: the effective tier is the more
    // conservative of the automatic tier and of the override.
    for (auto, expected) in [
        (HighlightDegradeTier::Normal, HighlightDegradeTier::Viewport),
        (HighlightDegradeTier::Viewport, HighlightDegradeTier::Viewport),
        (HighlightDegradeTier::Disabled, HighlightDegradeTier::Disabled),
    ] {
        let mut highlighter = Highlighter::new();
        highlighter.set_language(Some(HighlightLanguage::CSharp));
        highlighter.set_tier(auto);
        highlighter.set_user_tier(Some(HighlightDegradeTier::Viewport));
        assert_eq!(
            highlighter.effective_tier(),
            expected,
            "the automatic tier {auto:?} must produce the effective tier {expected:?}"
        );
    }

    // The user switches the highlight off: the effective tier is disabled,
    // whatever the automatic tier is.
    for auto in HighlightDegradeTier::ALL {
        let mut highlighter = Highlighter::new();
        highlighter.set_language(Some(HighlightLanguage::CSharp));
        highlighter.set_tier(auto);
        highlighter.set_user_tier(Some(HighlightDegradeTier::Disabled));
        assert_eq!(
            highlighter.effective_tier(),
            HighlightDegradeTier::Disabled,
            "the automatic tier {auto:?} must not keep the highlight alive"
        );
    }
}

#[test]
fn the_user_cannot_pull_the_engine_back_into_the_normal_tier() {
    let mut highlighter = Highlighter::new();
    highlighter.set_language(Some(HighlightLanguage::CSharp));
    highlighter.set_tier(HighlightDegradeTier::Viewport);
    highlighter.set_user_tier(Some(HighlightDegradeTier::Normal));
    assert_ne!(
        highlighter.effective_tier(),
        HighlightDegradeTier::Normal,
        "the budget must not be bypassable by a manual override"
    );
    assert_eq!(
        highlighter.effective_tier(),
        HighlightDegradeTier::Viewport,
        "the request for the normal tier must be clamped to the viewport tier"
    );

    // Clearing the override returns the effective tier to the automatic
    // tier — which is the viewport tier and **not** the normal tier.
    highlighter.set_user_tier(None);
    assert_eq!(highlighter.user_tier(), None);
    assert_eq!(
        highlighter.effective_tier(),
        HighlightDegradeTier::Viewport,
        "the effective tier must return to the automatic tier"
    );
}

#[test]
fn the_automatic_tier_never_moves_back() {
    let mut highlighter = Highlighter::new();
    highlighter.set_language(Some(HighlightLanguage::CSharp));
    highlighter.set_tier(HighlightDegradeTier::Viewport);
    highlighter.set_tier(HighlightDegradeTier::Normal);
    assert_eq!(
        highlighter.auto_tier(),
        HighlightDegradeTier::Viewport,
        "the automatic tier must not move back into the normal tier"
    );
    assert_eq!(highlighter.effective_tier(), HighlightDegradeTier::Viewport);

    // The re-determination of a new session is the only way back.
    highlighter.reset_auto_tier(HighlightDegradeTier::Normal);
    assert_eq!(highlighter.auto_tier(), HighlightDegradeTier::Normal);
    assert_eq!(highlighter.effective_tier(), HighlightDegradeTier::Normal);
}

#[test]
fn the_user_switch_of_the_document_emits_the_highlight_event() {
    let dir = TestDir::new("highlight-user-switch");
    let path = dir.file("sample.cs");
    let source = read_sample("sample.cs");
    std::fs::write(&path, source.as_bytes()).expect("the fixture must be written");
    let (mut doc, _) = Document::open_file(&path).expect("the document must open");

    let events = doc.set_highlight_tier(Some(HighlightDegradeTier::Disabled));
    assert_eq!(doc.highlight_user_tier(), Some(HighlightDegradeTier::Disabled));
    assert_eq!(doc.highlight_degrade_tier(), HighlightDegradeTier::Disabled);
    assert_eq!(events.len(), 1, "the switch must produce exactly one event");
    match &events[0] {
        CoreEvent::LargeFileModeChanged { mode, reason, .. } => {
            assert_eq!(*mode, LargeFileMode::Degraded);
            assert!(
                reason.contains("highlight user"),
                "the reason must name the source of the change: {reason}"
            );
        }
        other => panic!("the switch must use the existing event: {other:?}"),
    }

    // Switching the highlight on again returns the effective tier to the
    // automatic tier.
    let events = doc.clear_highlight_tier_override();
    assert_eq!(doc.highlight_user_tier(), None);
    assert_eq!(doc.highlight_degrade_tier(), HighlightDegradeTier::Normal);
    assert_eq!(events.len(), 1);
}

#[test]
fn the_viewport_parse_is_wired_to_the_scrolling_path() {
    let dir = TestDir::new("highlight-viewport-scroll");
    let path = large_csharp_document(&dir, LARGE_FILE_THRESHOLD_BYTES + 4096);
    let (mut doc, events) = Document::open_file(&path).expect("the document must open");
    assert_eq!(
        doc.highlight_degrade_tier(),
        HighlightDegradeTier::Viewport,
        "a document above the threshold must be in the viewport tier"
    );
    assert!(
        events.iter().any(|event| matches!(
            event,
            CoreEvent::LargeFileModeChanged { reason, .. } if reason.contains("highlight")
        )),
        "the opening must report the tier of the highlight"
    );

    doc.execute(CoreCommand::SetViewport {
        first_visible_line: 120,
        visible_lines: 200,
    })
    .expect("the viewport must be set");
    let window = doc.editor().viewport().clone();
    let start_byte = doc.buffer().rope().line_to_byte(window.start);
    let end_byte = doc.buffer().rope().line_to_byte(window.end);
    let spans = doc.highlight_spans_in_lines(window.start, window.end - window.start);
    for span in &spans {
        assert!(
            span.start_byte >= start_byte && span.end_byte <= end_byte,
            "the span {span:?} must stay inside the window of the viewport"
        );
    }

    // The scroll to another window produces the spans of the new window; the
    // spans of the old window are not kept.
    doc.execute(CoreCommand::SetViewport {
        first_visible_line: 900,
        visible_lines: 200,
    })
    .expect("the viewport must be set");
    let window = doc.editor().viewport().clone();
    let start_byte = doc.buffer().rope().line_to_byte(window.start);
    let end_byte = doc.buffer().rope().line_to_byte(window.end);
    let spans = doc.highlight_spans_in_lines(window.start, window.end - window.start);
    for span in &spans {
        assert!(
            span.start_byte >= start_byte && span.end_byte <= end_byte,
            "the span {span:?} must stay inside the new window of the viewport"
        );
    }
}

#[test]
fn the_normal_tier_does_not_parse_a_range_while_scrolling() {
    let dir = TestDir::new("highlight-normal-scroll");
    let path = dir.file("sample.cs");
    let source = read_sample("sample.cs");
    std::fs::write(&path, source.as_bytes()).expect("the fixture must be written");
    let (mut doc, _) = Document::open_file(&path).expect("the document must open");
    assert_eq!(doc.highlight_degrade_tier(), HighlightDegradeTier::Normal);

    let total_lines = doc.buffer().len_lines();
    let before = doc.highlight_spans_in_lines(0, total_lines);
    assert!(!before.is_empty(), "the document must be highlighted");

    doc.execute(CoreCommand::SetViewport {
        first_visible_line: 0,
        visible_lines: 5,
    })
    .expect("the viewport must be set");
    let after = doc.highlight_spans_in_lines(0, total_lines);
    assert_eq!(
        after.len(),
        before.len(),
        "the whole document tree must survive a scroll in the normal tier"
    );
}

#[test]
fn the_large_file_mode_and_the_highlight_tier_agree() {
    let dir = TestDir::new("highlight-mode-source");
    let path = large_csharp_document(&dir, LARGE_FILE_THRESHOLD_BYTES + 4096);
    let (doc, _) = Document::open_file(&path).expect("the document must open");
    assert_eq!(doc.large_file_mode(), LargeFileMode::Degraded);
    assert!(matches!(
        doc.highlight_degrade_tier(),
        HighlightDegradeTier::Viewport | HighlightDegradeTier::Disabled
    ));

    let dir = TestDir::new("highlight-mode-source-small");
    let path = dir.file("sample.cs");
    let source = read_sample("sample.cs");
    std::fs::write(&path, source.as_bytes()).expect("the fixture must be written");
    let (doc, _) = Document::open_file(&path).expect("the document must open");
    assert_eq!(doc.large_file_mode(), LargeFileMode::Normal);
    assert_eq!(doc.highlight_degrade_tier(), HighlightDegradeTier::Normal);
}

#[test]
fn the_snapshot_cache_serves_two_viewport_parses() {
    let source = read_sample("sample.cs");
    let buffer = sample_buffer(HighlightLanguage::CSharp, &source);
    let mut highlighter = Highlighter::new();
    highlighter.set_language(Some(HighlightLanguage::CSharp));
    highlighter.set_tier(HighlightDegradeTier::Viewport);

    let first = line_start(&source, 0);
    let last = line_start(&source, 8);
    highlighter
        .reparse_range(&buffer, first..last)
        .expect("the viewport range must be parsed");
    assert!(
        !highlighter.snapshot_dirty(),
        "the cache must be warm after the first parse"
    );
    let length = highlighter.snapshot_len();
    assert!(length > 0, "the snapshot must hold the document");

    highlighter
        .reparse_range(&buffer, first..last)
        .expect("the viewport range must be parsed");
    assert!(
        !highlighter.snapshot_dirty(),
        "the second parse must reuse the cached snapshot"
    );
    assert_eq!(
        highlighter.snapshot_len(),
        length,
        "the cached snapshot must not change"
    );
}

#[test]
fn an_edit_invalidates_the_snapshot_cache() {
    let source = read_sample("sample.cs");
    let buffer = sample_buffer(HighlightLanguage::CSharp, &source);
    let mut highlighter = Highlighter::new();
    highlighter.set_language(Some(HighlightLanguage::CSharp));
    highlighter.set_tier(HighlightDegradeTier::Viewport);

    let first = line_start(&source, 0);
    let last = line_start(&source, 8);
    highlighter
        .reparse_range(&buffer, first..last)
        .expect("the viewport range must be parsed");
    assert!(!highlighter.snapshot_dirty());

    highlighter.invalidate(&[0..10], 3);
    assert!(
        highlighter.snapshot_dirty(),
        "an edit must invalidate the cached snapshot"
    );
}

/// The structure of the tree of an engine: the kind and the range of every
/// node.
fn tree_signature(highlighter: &Highlighter) -> Vec<(String, usize, usize)> {
    let Some(tree) = highlighter.tree() else {
        return Vec::new();
    };
    let mut nodes = Vec::new();
    let mut cursor = tree.root_node().walk();
    let mut visited = false;
    loop {
        if !visited {
            let node = cursor.node();
            nodes.push((node.kind().to_string(), node.start_byte(), node.end_byte()));
            if cursor.goto_first_child() {
                continue;
            }
        }
        if cursor.goto_next_sibling() {
            visited = false;
            continue;
        }
        if !cursor.goto_parent() {
            break;
        }
        visited = true;
    }
    nodes
}

#[test]
fn a_wrong_diff_hint_falls_back_to_the_full_scan() {
    let mut source = String::new();
    for index in 0..600 {
        source.push_str(&format!("    int value{index} = {index};\n"));
    }
    let buffer = sample_buffer(HighlightLanguage::CSharp, &source);
    let mut edited = buffer.clone();
    let edit_at = line_start(&source, 2);
    edited
        .apply_edit(TextEdit {
            range: edit_at..edit_at,
            text: "// changed\n".to_string(),
        })
        .expect("the edit must be applied");

    // The invalidation reports a range that is far behind the change: the
    // hint is wrong and the diff has to fall back to the full scan.
    let mut wrong = Highlighter::new();
    wrong.set_language(Some(HighlightLanguage::CSharp));
    wrong
        .reparse_all(&buffer)
        .expect("the document must be parsed");
    wrong.invalidate(&[(edit_at + 8192)..(edit_at + 8200)], 7);
    wrong.run_idle_step(&edited);

    // The same edit with a hint that matches.
    let mut right = Highlighter::new();
    right.set_language(Some(HighlightLanguage::CSharp));
    right
        .reparse_all(&buffer)
        .expect("the document must be parsed");
    right.invalidate(&[edit_at..(edit_at + 10)], 7);
    right.run_idle_step(&edited);

    assert_eq!(
        tree_signature(&wrong),
        tree_signature(&right),
        "a wrong hint must not change the result of the diff"
    );
}

#[test]
fn the_budget_report_exposes_every_field() {
    let dir = TestDir::new("highlight-budget-report");
    let path = dir.file("sample.cs");
    let source = read_sample("sample.cs");
    std::fs::write(&path, source.as_bytes()).expect("the fixture must be written");
    let (doc, _) = Document::open_file(&path).expect("the document must open");

    let report = doc.highlight_budget_report();
    assert_eq!(report.tier, HighlightDegradeTier::Normal);
    assert_eq!(report.auto_tier, HighlightDegradeTier::Normal);
    assert_eq!(report.user_tier, None);
    assert_eq!(report.document_bytes, source.len());
    assert_eq!(report.threshold_bytes, LARGE_FILE_THRESHOLD_BYTES);
    assert_eq!(report.budget_bytes, 128 * 1024 * 1024);
    assert!(
        report.text_snapshot_bytes > 0,
        "the text snapshot must be booked honestly"
    );
    assert!(report.tree_bytes > 0, "the tree must be booked");
    assert!(report.span_bytes > 0, "the spans must be booked");
    assert_eq!(report.live_parsers, 1);
    assert!(report.highlight_total_bytes > 0);
    assert!(report.within_budget);
    assert_eq!(report.escalations, 0);
    assert!(
        report.last_full_parse_micros > 0,
        "the normal tier must book the duration of the full parse"
    );
    assert_eq!(
        report.last_viewport_parse_micros, 0,
        "the normal tier does not run a viewport parse"
    );
    assert_eq!(report.per_language.len(), 1);
    assert_eq!(
        report.per_language[0].language,
        HighlightLanguage::CSharp,
        "the report must name the language of the document"
    );

    // In the viewport tier the two durations swap: the viewport parse is
    // booked and the full parse duration stays at zero.
    let dir = TestDir::new("highlight-budget-report-viewport");
    let path = large_csharp_document(&dir, LARGE_FILE_THRESHOLD_BYTES + 4096);
    let (mut large, _) = Document::open_file(&path).expect("the document must open");
    large
        .execute(CoreCommand::SetViewport {
            first_visible_line: 100,
            visible_lines: 200,
        })
        .expect("the viewport must be set");
    let large_report = large.highlight_budget_report();
    assert_eq!(large_report.tier, HighlightDegradeTier::Viewport);
    assert_eq!(
        large_report.last_full_parse_micros, 0,
        "the viewport tier must never run a full parse"
    );
    assert!(
        large_report.last_viewport_parse_micros > 0,
        "the viewport tier must book the duration of the viewport parse"
    );
}

#[test]
fn the_combined_memory_report_adds_the_two_estimates() {
    let dir = TestDir::new("highlight-combined-memory");
    let path = large_csharp_document(&dir, LARGE_FILE_THRESHOLD_BYTES + 4096);
    let (doc, _) = Document::open_file(&path).expect("the document must open");

    let combined = doc.highlight_and_core_memory_report();
    assert_eq!(
        combined.combined_total_bytes,
        combined.core_total_bytes + combined.highlight_total_bytes
    );
    assert_eq!(combined.budget_bytes, 300 * 1024 * 1024);
    assert_eq!(
        combined.within_budget,
        combined.combined_total_bytes <= combined.budget_bytes
    );
    assert!(
        combined.combined_total_bytes < 300 * 1024 * 1024,
        "a 10MB document must stay inside the budget of §6.1: {} bytes",
        combined.combined_total_bytes
    );
    assert!(
        combined.highlight_total_bytes > 0,
        "the highlight must be part of the combined budget"
    );
}

#[test]
fn the_parser_pool_bounds_the_number_of_live_instances() {
    let mut pool = ParserPool::new();
    pool.set_max_live(2);
    for language in HighlightLanguage::ALL {
        pool.parser(language).expect("the parser must be created");
    }
    pool.evict_lru(None);
    assert!(
        pool.live_count() <= 2,
        "the pool must not hold more instances than its bound: {}",
        pool.live_count()
    );
}

#[test]
fn the_parser_pool_evicts_the_least_recently_used_instance() {
    let mut pool = ParserPool::new();
    pool.set_max_live(2);
    pool.parser(HighlightLanguage::CSharp)
        .expect("the parser must be created");
    pool.parser(HighlightLanguage::Lua)
        .expect("the parser must be created");
    // The C# parser is the least recently used one now.
    pool.parser(HighlightLanguage::Json)
        .expect("the parser must be created");
    pool.evict_lru(None);
    assert!(pool.live_count() <= 2);
    assert!(
        !pool.live_languages().contains(&HighlightLanguage::CSharp),
        "the least recently used instance must be evicted"
    );
    assert!(pool.live_languages().contains(&HighlightLanguage::Json));
}

#[test]
fn the_parser_pool_never_evicts_the_kept_instance() {
    let mut pool = ParserPool::new();
    pool.set_max_live(1);
    pool.parser(HighlightLanguage::CSharp)
        .expect("the parser must be created");
    pool.parser(HighlightLanguage::Lua)
        .expect("the parser must be created");
    pool.evict_lru(Some(HighlightLanguage::Lua));
    assert!(pool.live_languages().contains(&HighlightLanguage::Lua));
}

#[test]
fn the_parser_pool_releases_every_instance_but_one() {
    let mut pool = ParserPool::new();
    pool.parser(HighlightLanguage::CSharp)
        .expect("the parser must be created");
    pool.parser(HighlightLanguage::Lua)
        .expect("the parser must be created");
    pool.release_all_but(Some(HighlightLanguage::CSharp));
    assert_eq!(pool.live_count(), 1);
    assert_eq!(pool.live_languages(), vec![HighlightLanguage::CSharp]);
}

#[test]
fn the_engine_releases_the_parsers_of_the_other_languages_when_it_is_idle() {
    let source = read_sample("sample.cs");
    let buffer = sample_buffer(HighlightLanguage::CSharp, &source);
    let mut highlighter = Highlighter::new();
    highlighter.set_language(Some(HighlightLanguage::CSharp));
    highlighter
        .reparse_all(&buffer)
        .expect("the document must be parsed");
    assert_eq!(highlighter.live_parsers(), 1);

    // Prewarm a second language so the release logic has something to
    // release: without this the engine holds a single parser from the
    // beginning and removing the release logic would not fail the test.
    highlighter.prewarm_parser_for_test(HighlightLanguage::Lua);
    assert_eq!(highlighter.live_parsers(), 2);
    assert!(
        highlighter.live_languages_for_test().contains(&HighlightLanguage::Lua),
        "the prewarmed language must be alive before the idle run"
    );

    for _ in 0..DEFAULT_IDLE_STEPS_BEFORE_PARSER_RELEASE {
        highlighter.run_idle_step(&buffer);
    }
    assert_eq!(
        highlighter.live_parsers(),
        1,
        "only the parser of the open language must stay alive"
    );
    assert!(
        !highlighter.live_languages_for_test().contains(&HighlightLanguage::Lua),
        "the parser of the other language must be released when idle"
    );
}

#[test]
fn the_error_of_the_highlight_is_observable_and_clearable() {
    let dir = TestDir::new("highlight-error-observable");
    let path = large_csharp_document(&dir, LARGE_FILE_THRESHOLD_BYTES + 4096);
    let (mut doc, _) = Document::open_file(&path).expect("the document must open");
    doc.execute(CoreCommand::SetViewport {
        first_visible_line: 100,
        visible_lines: 200,
    })
    .expect("the viewport must be set");
    assert!(
        doc.last_highlight_error().is_none(),
        "a successful viewport parse leaves no error behind"
    );

    // The viewport path normalises pathological byte ranges, so a failure
    // cannot be produced through a bad range on the public API. A controlled
    // failure injection travels through the real error path of the engine
    // and lands in `last_error` through the wrapper.
    let injected = crate::highlight::HighlightError::IncludedRange {
        language: "csharp",
        message: "injected failure for the observability test".to_string(),
    };
    doc.inject_next_highlight_error_for_test(injected.clone());
    let events = doc
        .execute(CoreCommand::SetViewport {
            first_visible_line: 110,
            visible_lines: 200,
        })
        .expect("a highlight failure must not fail the viewport command");
    assert!(
        !events.is_empty(),
        "the viewport command must keep producing its viewport slice"
    );
    assert_eq!(
        doc.last_highlight_error(),
        Some(&injected),
        "the document must transparently report the error of the engine"
    );

    // The next successful parse clears the error, without an explicit
    // `clear_error()` call.
    doc.execute(CoreCommand::SetViewport {
        first_visible_line: 120,
        visible_lines: 200,
    })
    .expect("the following viewport must be set");
    assert!(
        doc.last_highlight_error().is_none(),
        "a successful parse must clear the previous error"
    );

    // Explicit clearing is also supported.
    doc.inject_next_highlight_error_for_test(injected.clone());
    doc.execute(CoreCommand::SetViewport {
        first_visible_line: 130,
        visible_lines: 200,
    })
    .expect("the viewport must be set");
    assert_eq!(doc.last_highlight_error(), Some(&injected));
    doc.clear_highlight_error_for_test();
    assert!(doc.last_highlight_error().is_none());
}

#[test]
fn the_engine_records_an_injected_failure_of_the_viewport_path() {
    let source = read_sample("sample.cs");
    let buffer = sample_buffer(HighlightLanguage::CSharp, &source);
    let mut highlighter = Highlighter::new();
    highlighter.set_language(Some(HighlightLanguage::CSharp));
    highlighter.set_tier(HighlightDegradeTier::Viewport);
    let injected = crate::highlight::HighlightError::IncludedRange {
        language: "csharp",
        message: "injected failure of the viewport path".to_string(),
    };
    highlighter.inject_next_error(injected.clone());
    assert_eq!(
        highlighter
            .reparse_range(&buffer, 0..64)
            .expect_err("the injected failure must be returned by the real path"),
        injected
    );
    assert_eq!(highlighter.last_error(), Some(&injected));
    highlighter
        .reparse_range(&buffer, 0..64)
        .expect("the next successful parse must succeed");
    assert!(
        highlighter.last_error().is_none(),
        "a successful viewport parse must clear the error"
    );
}

#[test]
fn reopening_the_highlight_restores_the_visible_spans_without_another_viewport() {
    let dir = TestDir::new("highlight-reopen-spans");
    let path = large_csharp_document(&dir, LARGE_FILE_THRESHOLD_BYTES + 4096);
    let (mut doc, _) = Document::open_file(&path).expect("the document must open");
    doc.execute(CoreCommand::SetViewport {
        first_visible_line: 100,
        visible_lines: 200,
    })
    .expect("the viewport must be set");
    assert!(
        !doc.highlight_spans_in_lines(100, 200).is_empty(),
        "the viewport tier must produce spans before the highlight is switched off"
    );

    let events = doc.set_highlight_tier(Some(HighlightDegradeTier::Disabled));
    assert_eq!(doc.highlight_degrade_tier(), HighlightDegradeTier::Disabled);
    assert!(
        doc.highlight_spans_in_lines(100, 200).is_empty(),
        "the disabled tier must drop every span"
    );
    assert!(
        events.iter().any(|event| matches!(
            event,
            CoreEvent::LargeFileModeChanged { reason, .. } if reason.contains("highlight user")
        )),
        "the switch must report the user source"
    );

    let events = doc.clear_highlight_tier_override();
    assert_eq!(doc.highlight_degrade_tier(), HighlightDegradeTier::Viewport);
    assert!(
        events.iter().any(|event| matches!(
            event,
            CoreEvent::LargeFileModeChanged { reason, .. } if reason.contains("highlight user")
        )),
        "reopening must report the user source"
    );
    assert!(
        !doc.highlight_spans_in_lines(100, 200).is_empty(),
        "the visible spans must come back immediately, without another SetViewport"
    );
}

#[test]
fn querying_a_slice_highlights_the_queried_window_not_the_last_viewport() {
    let dir = TestDir::new("highlight-query-window");
    let path = large_csharp_document(&dir, LARGE_FILE_THRESHOLD_BYTES + 4096);
    let (mut doc, _) = Document::open_file(&path).expect("the document must open");
    doc.execute(CoreCommand::SetViewport {
        first_visible_line: 100,
        visible_lines: 200,
    })
    .expect("the viewport must be set");
    let old_window = LargeFilePolicy::default().window(100, doc.buffer().len_lines());
    let old_start = doc.buffer().rope().line_to_byte(old_window.start);
    let old_end = doc.buffer().rope().line_to_byte(old_window.end);

    let queried = 5000usize;
    let events = doc
        .execute(CoreCommand::QueryViewportSlice {
            first_visible_line: queried,
            visible_lines: 200,
        })
        .expect("the query must succeed");
    assert!(
        events
            .iter()
            .any(|event| matches!(event, CoreEvent::ViewportSliceReady { .. })),
        "the query must keep its viewport slice semantics"
    );
    let window = LargeFilePolicy::default().window(queried, doc.buffer().len_lines());
    let start = doc.buffer().rope().line_to_byte(window.start);
    let end = doc.buffer().rope().line_to_byte(window.end);
    let spans = doc.highlight_spans_in_lines(window.start, window.end - window.start);
    assert!(
        !spans.is_empty(),
        "the queried window must be highlighted"
    );
    for span in &spans {
        assert!(
            span.start_byte >= start && span.end_byte <= end,
            "every span must fall inside the queried window: {}..{} not in {}..{}",
            span.start_byte,
            span.end_byte,
            start,
            end
        );
        assert!(
            span.start_byte < old_start || span.end_byte > old_end,
            "the highlighted window must not be the old viewport"
        );
    }
}

#[test]
fn reloading_a_smaller_file_clears_the_sticky_user_override() {
    let dir = TestDir::new("highlight-reload-override");
    let path = dir.file("reloaded.cs");
    let large = build_csharp_text(LARGE_FILE_THRESHOLD_BYTES + 4096);
    std::fs::write(&path, large.as_bytes()).expect("the fixture must be written");
    let (mut doc, _) = Document::open_file(&path).expect("the document must open");
    assert_eq!(doc.highlight_degrade_tier(), HighlightDegradeTier::Viewport);

    // On the large document the user's request for the normal tier is
    // clamped to viewport by the automatic tier.
    let events = doc.set_highlight_tier(Some(HighlightDegradeTier::Normal));
    assert!(events.is_empty(), "the clamped request changes nothing");
    assert_eq!(doc.highlight_user_tier(), Some(HighlightDegradeTier::Viewport));
    assert_eq!(doc.highlight_degrade_tier(), HighlightDegradeTier::Viewport);

    // Shrink the file and reload: the sticky override must not keep the
    // small document in the viewport tier with no highlight and no event.
    let source = read_sample("sample.cs");
    std::fs::write(&path, source.as_bytes()).expect("the fixture must be written");
    let events = doc.reload_file().expect("the reload must succeed");
    assert_eq!(doc.highlight_user_tier(), None);
    assert_eq!(doc.highlight_auto_tier(), HighlightDegradeTier::Normal);
    assert_eq!(doc.highlight_degrade_tier(), HighlightDegradeTier::Normal);
    assert!(
        !doc.highlight_spans_in_lines(0, 32).is_empty(),
        "the small document must recover its full highlight after reload"
    );
    assert!(
        events.iter().any(|event| matches!(
            event,
            CoreEvent::LargeFileModeChanged { .. }
        )),
        "the reload must report the tier change so the frontend can see it"
    );
}

/// The lines of the core that hold a needle.
fn count_needles_in_core(needle: &str) -> Vec<String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_files(&root, &mut files);
    files.sort();
    let mut hits = Vec::new();
    for file in files {
        let Ok(content) = fs::read_to_string(&file) else {
            continue;
        };
        for (number, line) in content.lines().enumerate() {
            if line.contains(needle) {
                hits.push(format!("{}:{}", file.display(), number + 1));
            }
        }
    }
    hits
}

#[test]
fn the_buffer_never_swallows_the_error_of_a_parse() {
    // The needle is assembled at runtime: the source of the test must not
    // contain the pattern it searches for, because the contract counts the
    // hits under the whole source tree without any exemption for the
    // tests.
    let needle = ["let _ =", "highlighter"].join(" ");
    let hits = count_needles_in_core(&needle);
    assert!(
        hits.is_empty(),
        "the error of a parse must never be swallowed: {hits:?}"
    );
}

#[test]
fn the_parse_calls_stay_inside_the_highlight_module() {
    // The needle is assembled at runtime: the source of the test must not
    // contain the pattern it searches for.
    let needle = format!(".{}(", "parse");
    let hits = count_needles_in_core(&needle);
    for hit in &hits {
        assert!(
            hit.contains("highlight"),
            "the parse must not leave the highlight module: {hit}"
        );
        let is_test = hit.contains("tests.rs");
        let is_engine = hit.contains("engine.rs");
        assert!(
            is_test || is_engine,
            "only the engine and the test files of the module may parse: {hit}"
        );
    }
}

#[test]
fn the_highlight_path_does_not_change_the_file() {
    let dir = TestDir::new("highlight-read-only");
    let path = large_csharp_document(&dir, LARGE_FILE_THRESHOLD_BYTES + 4096);
    let before = sha256_of(&path);

    let (mut doc, _) = Document::open_file(&path).expect("the document must open");
    doc.execute(CoreCommand::SetViewport {
        first_visible_line: 100,
        visible_lines: 200,
    })
    .expect("the viewport must be set");
    doc.run_idle_step().expect("the idle step must run");
    doc.set_highlight_tier(Some(HighlightDegradeTier::Disabled));
    doc.execute(CoreCommand::SetViewport {
        first_visible_line: 300,
        visible_lines: 200,
    })
    .expect("the viewport must be set");

    assert_eq!(
        sha256_of(&path),
        before,
        "the highlight path must not write a single byte of the file"
    );
}

#[test]
fn the_idle_step_of_the_viewport_tier_does_nothing() {
    let source = read_sample("sample.cs");
    let buffer = sample_buffer(HighlightLanguage::CSharp, &source);
    let mut highlighter = Highlighter::new();
    highlighter.set_language(Some(HighlightLanguage::CSharp));
    highlighter.set_tier(HighlightDegradeTier::Viewport);
    highlighter
        .reparse_range(&buffer, 0..16)
        .expect("the viewport range must be parsed");

    highlighter.invalidate(&[0..10], 7);
    let started = Instant::now();
    assert_eq!(highlighter.run_idle_step(&buffer), 0);
    assert!(
        started.elapsed().as_millis() < 500,
        "the idle step of the viewport tier must not do any work"
    );
    assert!(highlighter.tree().is_none() || highlighter.parse_mode() == ParseMode::Range);
}



