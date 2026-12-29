//! Benchmark harness of the ED-02 highlight degradation (sub-3).
//!
//! The harness measures four things and emits one JSON line per sample on
//! stdout, so that `perf/scripts/ed02_highlight.ps1` can compute the
//! nearest-rank percentiles and write an exploratory report:
//!
//! 1. the resident memory of every one of the six languages (heap delta of a
//!    counting global allocator plus the number of tree nodes plus the parse
//!    duration),
//! 2. the three parse durations of a ten megabyte C# document (whole
//!    document, incremental, viewport),
//! 3. the typing latency of the highlight **on** against the highlight
//!    **off** (the `Disabled` tier) — two groups of samples and their
//!    difference,
//! 4. the combined memory of the core and of the highlight against the
//!    budget of §6.1.
//!
//! The harness lives outside of `crates/core/src/` on purpose: the counting
//! global allocator must not pollute the library.

use std::alloc::{GlobalAlloc, Layout, System};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use shimotsuki_core::{
    CoreCommand, Document, HighlightDegradeTier, HighlightLanguage, InputOrigin, TextBuffer,
    TextEdit, Highlighter,
};

/// The size of the synthetic C# document.
const DEFAULT_FILE_SIZE: usize = 10 * 1024 * 1024;
/// The size of the document the incremental parse is measured on.
///
/// The incremental path only exists in the normal tier, and the normal tier
/// only survives a full parse that stays inside the budget of the full parse.
/// A document of one megabyte is small enough for that.
const INCREMENTAL_FILE_SIZE: usize = 1024 * 1024;
/// The number of typing samples of every group.
const DEFAULT_INPUTS: usize = 200;
/// The number of languages the registry knows.
const LANGUAGE_COUNT: usize = 6;

/// The number of bytes the process has allocated at the moment.
static ALLOCATED: AtomicI64 = AtomicI64::new(0);
/// The number of live allocations of the process.
static LIVE_ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

/// A counting global allocator: it measures the heap of the process.
struct CountingAllocator;

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let pointer = System.alloc(layout);
        if !pointer.is_null() {
            ALLOCATED.fetch_add(layout.size() as i64, Ordering::Relaxed);
            LIVE_ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        ALLOCATED.fetch_sub(layout.size() as i64, Ordering::Relaxed);
        LIVE_ALLOCATIONS.fetch_sub(1, Ordering::Relaxed);
        System.dealloc(pointer, layout);
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let updated = System.realloc(pointer, layout, new_size);
        if !updated.is_null() {
            ALLOCATED.fetch_add(new_size as i64, Ordering::Relaxed);
            ALLOCATED.fetch_sub(layout.size() as i64, Ordering::Relaxed);
        }
        updated
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

/// The number of bytes the heap holds at the moment.
fn allocated_bytes() -> i64 {
    ALLOCATED.load(Ordering::Relaxed)
}

/// The value of a command line flag.
fn arg_value(args: &[String], key: &str) -> Option<String> {
    args.iter()
        .position(|a| a == key)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

/// The arguments of the harness.
struct Options {
    fixture: PathBuf,
    inputs: usize,
    json: bool,
}

fn parse_args() -> Options {
    let args: Vec<String> = std::env::args().collect();
    let fixture = PathBuf::from(arg_value(&args, "--fixture").unwrap_or_else(|| {
        std::env::temp_dir()
            .join("shimotsuki-ed02-10mb.cs")
            .to_string_lossy()
            .into_owned()
    }));
    let inputs = arg_value(&args, "--inputs")
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_INPUTS);
    let json = args.iter().any(|a| a == "--json");
    Options {
        fixture,
        inputs: inputs.max(1),
        json,
    }
}

/// Write the synthetic C# document if it does not exist yet.
fn build_fixture(path: &Path, size_bytes: usize) -> usize {
    if let Ok(existing) = fs::metadata(path) {
        if existing.len() >= size_bytes as u64 {
            return existing.len() as usize;
        }
    }
    let block = "    void M12345() {\r\n        int value = 12345; // \u{4e2d}\u{6587}\u{ff0c}\u{5168}\u{89d2}\u{ff08}\u{6d4b}\u{8bd5}\u{ff09}\n        value += 1;\r\n    }\n";
    let mut content = String::with_capacity(size_bytes + 1024);
    while content.len() < size_bytes {
        content.push_str(block);
    }
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    fs::write(path, content.as_bytes()).expect("write fixture");
    content.len()
}

/// The current time in nanoseconds.
fn now_ns() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
}

/// The name of a language.
fn language_name(language: HighlightLanguage) -> &'static str {
    language.id()
}

/// A synthetic document of the given language.
fn language_source(language: HighlightLanguage) -> String {
    match language {
        HighlightLanguage::CSharp => {
            "namespace Demo {\r\n    class Sample {\r\n        int value = 1; // note\r\n        void Run() { value += 1; }\r\n    }\r\n}\r\n".to_string()
        }
        HighlightLanguage::Lua => {
            "local M = {}\r\nfunction M.run()\r\n    local value = 1 -- note\r\n    return value\r\nend\r\nreturn M\r\n".to_string()
        }
        HighlightLanguage::Cpp => {
            "#include <string>\r\nnamespace demo {\r\nint run() { int value = 1; return value; } // note\r\n}\r\n".to_string()
        }
        HighlightLanguage::Json => {
            "{\r\n  \"name\": \"demo\",\r\n  \"value\": 1,\r\n  \"list\": [1, 2, 3]\r\n}\r\n".to_string()
        }
        HighlightLanguage::Xml => {
            "<root attr=\"value\">\r\n  <child>text</child>\r\n</root>\r\n".to_string()
        }
        HighlightLanguage::Markdown => {
            "# Title\r\n\r\nSome *emphasis* and a [link](target).\r\n\r\n- item one\r\n- item two\r\n".to_string()
        }
    }
}

/// The measurement of one language.
struct LanguageSample {
    language: HighlightLanguage,
    /// The heap delta of the parse, in bytes.
    heap_delta_bytes: i64,
    /// The number of tree nodes of the parsed tree.
    tree_nodes: usize,
    /// The duration of the parse, in microseconds.
    parse_micros: u64,
    /// The estimated bytes of the tree (nodes times the estimated constant).
    tree_bytes: usize,
    /// The estimated bytes of the spans.
    span_bytes: usize,
}

/// Measure the resident memory and the parse duration of one language.
///
/// The measurement isolates the language: every language is parsed in its own
/// highlighter, so the heap delta belongs to that language alone.
fn measure_language(language: HighlightLanguage) -> LanguageSample {
    let source = language_source(language);
    let buffer = TextBuffer::from_bytes("sample.txt", source.as_bytes())
        .expect("the sample must be valid UTF-8");
    let mut highlighter = Highlighter::new();
    highlighter.set_language(Some(language));
    // The parse itself is measured without the heap of the fixture.
    let before = allocated_bytes();
    let started = Instant::now();
    highlighter
        .reparse_all(&buffer)
        .expect("the sample must be parsed");
    let parse_micros = started.elapsed().as_micros().min(u64::MAX as u128) as u64;
    let heap_delta_bytes = allocated_bytes() - before;
    LanguageSample {
        language,
        heap_delta_bytes,
        tree_nodes: highlighter.tree().map(count_nodes).unwrap_or(0),
        parse_micros,
        tree_bytes: highlighter.tree_bytes(),
        span_bytes: highlighter.span_bytes(),
    }
}

/// The number of nodes of a tree.
fn count_nodes(tree: &tree_sitter::Tree) -> usize {
    let mut cursor = tree.walk();
    let mut count = 0usize;
    let mut descend = true;
    loop {
        if descend {
            count += 1;
            if cursor.goto_first_child() {
                continue;
            }
        }
        if cursor.goto_next_sibling() {
            descend = true;
            continue;
        }
        if !cursor.goto_parent() {
            break;
        }
        descend = false;
    }
    count
}

/// The three parse durations of a large document.
struct ParseDurations {
    /// The duration of the parse of the whole document.
    full_micros: u64,
    /// The duration of the incremental parse after an edit.
    incremental_micros: u64,
    /// The duration of the parse of the viewport window.
    viewport_micros: u64,
    /// The size of the document the incremental parse was measured on.
    incremental_document_bytes: usize,
    /// The tier the engine holds after the parse of the whole document.
    tier_after_full_parse: &'static str,
    /// How often the automatic tier was raised.
    escalations: u32,
}

/// Measure the three parse durations of the given document.
///
/// The whole document and the viewport parses are measured on the ten
/// megabyte document. The incremental parse is measured on a smaller
/// document, because the parse of a ten megabyte document takes longer than
/// the budget of the full parse allows: the engine raises the tier to the
/// viewport tier on purpose and the incremental path is not available
/// anymore. The size of the document of the incremental measurement is
/// reported next to the duration, so the number is never read without its
/// context.
fn measure_parse_durations(path: &Path, incremental_path: &Path) -> ParseDurations {
    let bytes = fs::read(path).expect("the fixture must be readable");
    let buffer = TextBuffer::from_bytes("large.cs", &bytes).expect("the fixture must be valid UTF-8");

    // The whole document parse.
    let mut highlighter = Highlighter::new();
    highlighter.set_language(Some(HighlightLanguage::CSharp));
    let started = Instant::now();
    highlighter
        .reparse_all(&buffer)
        .expect("the whole document must be parsed");
    let full_micros = started.elapsed().as_micros().min(u64::MAX as u128) as u64;
    let tier_after_full_parse = highlighter.effective_tier().as_str();
    let escalations = highlighter.escalations();

    // The incremental parse: an edit in the middle of the document and an
    // idle step that recomputes the affected lines only.
    let incremental_bytes = fs::read(incremental_path).expect("the fixture must be readable");
    let mut incremental_buffer = TextBuffer::from_bytes("incremental.cs", &incremental_bytes)
        .expect("the fixture must be valid UTF-8");
    let mut incremental = Highlighter::new();
    incremental.set_language(Some(HighlightLanguage::CSharp));
    incremental
        .reparse_all(&incremental_buffer)
        .expect("the document must be parsed");
    let middle = incremental_buffer.len_lines() / 2;
    let byte = incremental_buffer.rope().line_to_byte(middle);
    let inserted = "        // inserted by the benchmark\r\n";
    incremental_buffer
        .apply_edit(TextEdit {
            range: byte..byte,
            text: inserted.to_string(),
        })
        .expect("the edit must be applied");
    incremental.invalidate(
        std::slice::from_ref(&(byte..byte + inserted.len())),
        1,
    );
    let started = Instant::now();
    let recomputed = incremental.run_idle_step(&incremental_buffer);
    let incremental_micros = started.elapsed().as_micros().min(u64::MAX as u128) as u64;
    assert!(recomputed > 0, "the idle step must recompute the edited lines");

    // The viewport parse: the window of the editor is parsed on demand.
    let (mut doc, _) = Document::open_file(path).expect("open fixture");
    doc.execute(CoreCommand::SetViewport {
        first_visible_line: middle,
        visible_lines: 200,
    })
    .expect("the viewport must be set");
    let viewport_micros = doc.highlight_budget_report().last_viewport_parse_micros;

    ParseDurations {
        full_micros,
        incremental_micros,
        viewport_micros,
        incremental_document_bytes: incremental_bytes.len(),
        tier_after_full_parse,
        escalations,
    }
}

/// The group of the typing latency samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Arm {
    /// The highlight is on: the document stays in the automatic tier.
    HighlightOn,
    /// The highlight is off: the document is in the `Disabled` tier.
    HighlightOff,
}

impl Arm {
    fn name(self) -> &'static str {
        match self {
            Arm::HighlightOn => "highlight_on",
            Arm::HighlightOff => "highlight_off",
        }
    }
}

/// Type into the document and return the duration of every input.
///
/// The inputs are a mix of plain characters, Chinese IME composition and
/// full width punctuation, exactly like the ED-01 harness.
fn measure_typing(path: &Path, arm: Arm, inputs: usize, json: bool) -> Vec<u64> {
    let (mut doc, _) = Document::open_file(path).expect("open fixture");
    if arm == Arm::HighlightOff {
        // The control arm: the highlight is switched off by the user, so the
        // document is in the `Disabled` tier and nothing is parsed at all.
        let events = doc.set_highlight_tier(Some(HighlightDegradeTier::Disabled));
        assert!(
            !events.is_empty(),
            "the control arm must switch the highlight off"
        );
    }
    let mut durations = Vec::with_capacity(inputs);
    let mut ime_active = false;
    for index in 0..inputs {
        let step = index % 10;
        let command = match step {
            0 => CoreCommand::InsertText {
                text: ((b'a' + (index % 26) as u8) as char).to_string(),
            },
            1 if !ime_active => CoreCommand::CompositionStart {
                preedit_text: "ni".into(),
            },
            1 => CoreCommand::CompositionUpdate {
                preedit_text: "nihao".into(),
            },
            2 if ime_active => CoreCommand::CompositionCommit { final_text: None },
            2 => CoreCommand::CompositionStart {
                preedit_text: "\u{4f60}\u{597d}".into(),
            },
            3 => CoreCommand::InsertText {
                text: "\u{ff0c}\u{3002}\u{ff01}".chars().nth(index % 3).unwrap().to_string(),
            },
            4 => CoreCommand::InsertNewline,
            5 => CoreCommand::Backspace,
            _ => CoreCommand::InsertText {
                text: "x".to_string(),
            },
        };
        if matches!(command, CoreCommand::CompositionCommit { .. }) {
            ime_active = false;
        } else if matches!(command, CoreCommand::CompositionStart { .. }) {
            ime_active = true;
        }
        let origin = if ime_active {
            InputOrigin::ImePreedit
        } else {
            InputOrigin::Ascii
        };
        let _ = doc.begin_input(origin);
        let started = Instant::now();
        let _ = doc.execute(command);
        let duration_us = started.elapsed().as_micros().min(u64::MAX as u128) as u64;
        durations.push(duration_us);
        if json {
            println!(
                "{{\"arm\":\"{}\",\"seq\":{index},\"duration_us\":{duration_us},\"cold_start\":false,\"timestamp_ns\":{}}}",
                arm.name(),
                now_ns()
            );
        }
    }
    if ime_active {
        let _ = doc.execute(CoreCommand::CompositionCancel);
    }
    durations
}

/// The nearest-rank percentile of a sample list.
fn nearest_rank(samples: &[u64], percent: f64) -> u64 {
    if samples.is_empty() {
        return 0;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let rank = (percent / 100.0 * sorted.len() as f64).ceil() as usize;
    let index = rank.saturating_sub(1).min(sorted.len() - 1);
    sorted[index]
}

/// The statistics of a sample list.
fn stats(samples: &[u64]) -> (u64, u64, u64, u64) {
    (
        nearest_rank(samples, 50.0),
        nearest_rank(samples, 95.0),
        nearest_rank(samples, 99.0),
        samples.iter().copied().max().unwrap_or(0),
    )
}

fn main() {
    let options = parse_args();
    let size_bytes = build_fixture(&options.fixture, DEFAULT_FILE_SIZE);
    // The incremental path is measured on a smaller document: the parse of
    // the ten megabyte document takes longer than the budget of the full
    // parse allows, so the engine raises the tier on purpose and the
    // incremental path is not available any more.
    let incremental_fixture = options.fixture.with_extension("incremental.cs");
    build_fixture(&incremental_fixture, INCREMENTAL_FILE_SIZE);

    // The six languages, one after the other: the heap delta of a language is
    // the memory it holds resident.
    let mut languages = Vec::with_capacity(LANGUAGE_COUNT);
    for language in HighlightLanguage::ALL {
        let sample = measure_language(language);
        if options.json {
            println!(
                "{{\"kind\":\"language\",\"language\":\"{}\",\"heap_delta_bytes\":{},\"tree_nodes\":{},\"parse_micros\":{},\"tree_bytes\":{},\"span_bytes\":{}}}",
                language_name(sample.language),
                sample.heap_delta_bytes,
                sample.tree_nodes,
                sample.parse_micros,
                sample.tree_bytes,
                sample.span_bytes
            );
        }
        languages.push(sample);
    }

    // The three parse durations of the large document.
    let durations = measure_parse_durations(&options.fixture, &incremental_fixture);
    if options.json {
        println!(
            "{{\"kind\":\"parse_durations\",\"full_micros\":{},\"incremental_micros\":{},\"viewport_micros\":{},\"incremental_document_bytes\":{},\"tier_after_full_parse\":\"{}\",\"escalations\":{}}}",
            durations.full_micros,
            durations.incremental_micros,
            durations.viewport_micros,
            durations.incremental_document_bytes,
            durations.tier_after_full_parse,
            durations.escalations
        );
    }

    // The two arms of the typing latency.
    let on = measure_typing(&options.fixture, Arm::HighlightOn, options.inputs, options.json);
    let off = measure_typing(&options.fixture, Arm::HighlightOff, options.inputs, options.json);
    let (on_p50, on_p95, on_p99, on_max) = stats(&on);
    let (off_p50, off_p95, off_p99, off_max) = stats(&off);
    if options.json {
        println!(
            "{{\"kind\":\"typing\",\"highlight_on\":{{\"p50_us\":{on_p50},\"p95_us\":{on_p95},\"p99_us\":{on_p99},\"max_us\":{on_max},\"count\":{}}},\"highlight_off\":{{\"p50_us\":{off_p50},\"p95_us\":{off_p95},\"p99_us\":{off_p99},\"max_us\":{off_max},\"count\":{}}},\"p95_delta_us\":{}}}",
            on.len(),
            off.len(),
            on_p95 as i64 - off_p95 as i64
        );
    }

    // The combined memory of the core and of the highlight.
    let (doc, _) = Document::open_file(&options.fixture).expect("open fixture");
    let combined = doc.highlight_and_core_memory_report();
    let budget = doc.highlight_budget_report();
    if options.json {
        println!(
            "{{\"kind\":\"memory\",\"core_total_bytes\":{},\"highlight_total_bytes\":{},\"combined_total_bytes\":{},\"budget_bytes\":{},\"within_budget\":{},\"tier\":\"{}\"}}",
            combined.core_total_bytes,
            combined.highlight_total_bytes,
            combined.combined_total_bytes,
            combined.budget_bytes,
            combined.within_budget,
            budget.tier.as_str()
        );
    }

    eprintln!(
        "ed02_highlight: fixture={} bytes, languages={}, full={}us, incremental={}us, viewport={}us, on_p95={}us, off_p95={}us, delta={}us",
        size_bytes,
        languages.len(),
        durations.full_micros,
        durations.incremental_micros,
        durations.viewport_micros,
        on_p95,
        off_p95,
        on_p95 as i64 - off_p95 as i64
    );
}

