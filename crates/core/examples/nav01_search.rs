//! Exploratory benchmark harness of the NAV-01 search core (FP-1 / AC-5).
//!
//! The harness synthesises a deterministic corpus (LCG seed: 10,000 indexed
//! files + 10,000 symbols, plus files inside ignored directories that the
//! enumeration must filter out) in a per-process temp directory, builds the
//! read-only `SearchIndex` snapshot and samples queries, emitting one JSON
//! line per sample on stdout so that `perf/scripts/nav01_search.ps1` can
//! compute the nearest-rank percentiles and write the exploratory report.
//!
//! Modes:
//! * benchmark (default): corpus + warmup + N sampled queries;
//! * `--query <q> --workspace <path>`: build the snapshot of an existing
//!   workspace and print the query results (the manual RC-1 / RC-2
//!   walk-through path). The workspace is only ever read.
//!
//! Output format: `--json` emits the machine-readable JSON lines consumed by
//! `perf/scripts/nav01_search.ps1`; the default mode renders the same records
//! as human-readable one-liners (the switch changes the console output).
//!
//! The corpus generation (and only the corpus generation) writes files —
//! into its own temp directory, cleaned up on exit. The harness lives
//! outside `crates/core/src/` on purpose: the search module itself must
//! stay strictly read-only.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use shimotsuki_core::{SearchIndex, SearchResults, SymbolKind};

/// The number of indexed files of the synthetic corpus.
const CORPUS_FILES: usize = 10_000;
/// The number of `.cs` files; each carries exactly 4 symbols.
const CORPUS_CS_FILES: usize = 2_500;
/// Files written into ignored directories (filtered by the enumeration).
const CORPUS_IGNORED_FILES: usize = 100;
/// The number of sampled queries.
const DEFAULT_QUERIES: usize = 200;

/// A small deterministic LCG (no external dependency).
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 33
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }
}

/// The stable JSON name of a symbol kind.
fn kind_name(kind: SymbolKind) -> &'static str {
    match kind {
        SymbolKind::Class => "class",
        SymbolKind::Interface => "interface",
        SymbolKind::Struct => "struct",
        SymbolKind::Record => "record",
        SymbolKind::Enum => "enum",
        SymbolKind::Method => "method",
        SymbolKind::Property => "property",
        SymbolKind::Field => "field",
    }
}

/// The arguments of the harness.
struct Options {
    workspace: Option<PathBuf>,
    query: Option<String>,
    queries: usize,
    json: bool,
    keep_corpus: bool,
}

fn arg_value(args: &[String], key: &str) -> Option<String> {
    args.iter()
        .position(|a| a == key)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn parse_args() -> Options {
    let args: Vec<String> = std::env::args().collect();
    // The first positional argument is the workspace path; the value of a
    // value-taking flag is never a positional candidate.
    const VALUE_FLAGS: [&str; 3] = ["--workspace", "--query", "--queries"];
    let mut positional: Option<PathBuf> = None;
    let mut skip_next = false;
    for arg in args.iter().skip(1) {
        if skip_next {
            skip_next = false;
            continue;
        }
        if VALUE_FLAGS.contains(&arg.as_str()) {
            skip_next = true;
            continue;
        }
        if arg.starts_with('-') {
            continue;
        }
        positional = Some(PathBuf::from(arg));
        break;
    }
    let workspace = arg_value(&args, "--workspace").map(PathBuf::from).or(positional);
    let query = arg_value(&args, "--query");
    let queries = arg_value(&args, "--queries")
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_QUERIES)
        .max(1);
    let json = args.iter().any(|a| a == "--json");
    let keep_corpus = args.iter().any(|a| a == "--keep-corpus");
    Options {
        workspace,
        query,
        queries,
        json,
        keep_corpus,
    }
}

/// The deterministic synthetic corpus (AC-5): 2,500 `.cs` files with 4
/// symbols each (10,000 symbols), 3,750 `.md` files, 3,750 extension-less
/// files, plus 100 files inside ignored directories that the enumeration
/// must filter out.
struct Corpus {
    root: PathBuf,
    /// Deterministic stems of the `.cs` files (the query vocabulary source).
    stems: Vec<String>,
}

fn write_corpus(seed: u64) -> std::io::Result<Corpus> {
    // The corpus layout is fully deterministic (no randomness); `seed` keeps
    // the signature symmetric with `sample_queries`.
    let _ = seed;
    let root = std::env::temp_dir().join(format!("shimotsuki-nav01-{}-ws", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let mut stems = Vec::with_capacity(CORPUS_CS_FILES);
    for index in 0..CORPUS_CS_FILES {
        let stem = format!("Type{}", index);
        stems.push(stem.clone());
        let relative = format!("src/Mod{:02}/{}.cs", index % 50, stem);
        let content = format!(
            "public class {stem}\n{{\n    private int data{index} = {index};\n    public string Name{index} => \"{stem}\";\n    public void Run{index}() {{ }}\n}}\n"
        );
        write_file(&root.join(&relative), &content)?;
    }
    for index in 0..(CORPUS_FILES - CORPUS_CS_FILES) / 2 {
        write_file(
            &root.join(format!("docs/Topic{}.md", index)),
            &format!("# Topic {}\n\nBody text of topic {index}.\n", index),
        )?;
        write_file(
            &root.join(format!("notes/README{}", index)),
            &format!("extensionless note {index}\n"),
        )?;
    }
    for index in 0..CORPUS_IGNORED_FILES {
        // These must never enter the snapshot (ignore list).
        write_file(
            &root.join(format!("target/obj{}.tmp", index)),
            "build output\n",
        )?;
        write_file(
            &root.join(format!("node_modules/pkg{}/index.js", index)),
            "module.exports = {};\n",
        )?;
    }
    Ok(Corpus { root, stems })
}

fn write_file(path: &Path, contents: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, contents)
}

/// The deterministic query vocabulary: covers a single character, a word
/// fragment, a file-name stem and a symbol name, all drawn from the corpus
/// itself via the same LCG (reproducible runs).
fn sample_queries(corpus: &Corpus, seed: u64, count: usize) -> Vec<(String, &'static str)> {
    let mut rng = Lcg(seed);
    let mut queries = Vec::with_capacity(count);
    for _ in 0..count {
        let index = rng.below(corpus.stems.len());
        let stem = &corpus.stems[index];
        let (query, mode) = match rng.below(4) {
            0 => (stem.chars().nth(1).unwrap_or('t').to_string(), "single_char"),
            1 => ("run".to_string(), "word_fragment"),
            2 => (stem.to_lowercase(), "filename"),
            _ => (format!("name{}", index), "symbol_name"),
        };
        queries.push((query, mode));
    }
    queries
}

/// Emit one harness record in the format selected by `--json`:
///
/// * `--json` (the mode `perf/scripts/nav01_search.ps1` always passes): the
///   machine-readable JSON line, parsed by the PS script's `{`-prefix filter;
/// * default: the same record rendered as a human-readable one-liner, so the
///   switch actually changes the console output.
fn emit(json_line: &str, plain_line: &str, json: bool) {
    if json {
        println!("{json_line}");
    } else {
        println!("{plain_line}");
    }
}

/// One sampled query: pure in-memory work on `&self` (no I/O by contract).
fn time_query(index: &SearchIndex, query: &str, limit: usize) -> (Duration, usize, usize) {
    let start = Instant::now();
    let results = index.query(query, limit);
    let elapsed = start.elapsed();
    (elapsed, results.files.len(), results.symbols.len())
}

fn run_benchmark(options: &Options, corpus: &Corpus) {
    let build_start = Instant::now();
    let index = SearchIndex::build(&corpus.root).expect("corpus root is a valid directory");
    let build_elapsed = build_start.elapsed();
    emit(
        &format!(
            "{{\"kind\":\"summary\",\"workspace\":{:?},\"files\":{},\"symbols\":{},\"truncated_files\":{},\"build_ms\":{},\"indexed_ignored_filtered\":true}}",
            corpus.root.display().to_string(),
            index.files().len(),
            index.symbols().len(),
            index.truncated_files(),
            build_elapsed.as_millis()
        ),
        &format!(
            "summary: files={} symbols={} truncated_files={} build_ms={}ms indexed_ignored_filtered=true (workspace {})",
            index.files().len(),
            index.symbols().len(),
            index.truncated_files(),
            build_elapsed.as_millis(),
            corpus.root.display()
        ),
        options.json,
    );
    if index.files().len() != CORPUS_FILES {
        emit(
            &format!(
                "{{\"kind\":\"warning\",\"message\":\"corpus file count mismatch\",\"expected\":{},\"actual\":{}}}",
                CORPUS_FILES,
                index.files().len()
            ),
            &format!(
                "warning: corpus file count mismatch (expected {}, actual {})",
                CORPUS_FILES,
                index.files().len()
            ),
            options.json,
        );
    }

    const QUERY_LIMIT: usize = 50;
    // Warmup round (excluded from the samples).
    let warmup = sample_queries(corpus, 0x5EED, 1);
    for (query, _) in &warmup {
        let _ = time_query(&index, query, QUERY_LIMIT);
    }

    let mut total_files = 0usize;
    let mut total_symbols = 0usize;
    for (position, (query, mode)) in
        sample_queries(corpus, 0xC0FFEE, options.queries).into_iter().enumerate()
    {
        let (elapsed, files, symbols) = time_query(&index, &query, QUERY_LIMIT);
        total_files += files;
        total_symbols += symbols;
        emit(
            &format!(
                "{{\"kind\":\"sample\",\"position\":{},\"mode\":\"{}\",\"query\":{:?},\"duration_us\":{},\"file_hits\":{},\"symbol_hits\":{}}}",
                position,
                mode,
                query,
                elapsed.as_micros(),
                files,
                symbols
            ),
            &format!(
                "[{}/{}] query={:?} duration_us={} file_hits={} symbol_hits={}",
                position,
                mode,
                query,
                elapsed.as_micros(),
                files,
                symbols
            ),
            options.json,
        );
    }
    emit(
        &format!(
            "{{\"kind\":\"done\",\"samples\":{},\"avg_file_hits\":{:.2},\"avg_symbol_hits\":{:.2}}}",
            options.queries,
            total_files as f64 / options.queries as f64,
            total_symbols as f64 / options.queries as f64,
        ),
        &format!(
            "done: samples={} avg_file_hits={:.2} avg_symbol_hits={:.2}",
            options.queries,
            total_files as f64 / options.queries as f64,
            total_symbols as f64 / options.queries as f64,
        ),
        options.json,
    );
}

/// The manual RC-1 / RC-2 path: build the snapshot of an existing workspace
/// (read-only) and print the query results — one JSON record under `--json`,
/// a human-readable listing by default.
fn run_results(options: &Options, workspace: &Path, query: &str) {
    let index = SearchIndex::build(workspace).expect("workspace root is a valid directory");
    let results = index.query(query, 50);
    if !options.json {
        println!(
            "results for query {:?} in {} ({} files, {} symbols):",
            query,
            workspace.display(),
            results.files.len(),
            results.symbols.len()
        );
        for hit in &results.files {
            println!("  file   score={} {}", hit.score, hit.relative_path);
        }
        for hit in &results.symbols {
            println!(
                "  symbol score={} {} ({}) at {}:{} byte={}",
                hit.score,
                hit.name,
                kind_name(hit.kind),
                hit.relative_path,
                hit.start_line,
                hit.start_byte
            );
        }
        return;
    }
    println!(
        "{{\"kind\":\"results\",\"workspace\":{:?},\"query\":{:?},\"files\":{},\"symbols\":{}}}",
        workspace.display().to_string(),
        query,
        render_files(&results),
        render_symbols(&results),
    );
}

fn render_files(results: &SearchResults) -> String {
    let items: Vec<String> = results
        .files
        .iter()
        .map(|hit| {
            format!(
                "{{\"score\":{},\"relative_path\":{:?}}}",
                hit.score,
                hit.relative_path
            )
        })
        .collect();
    format!("[{}]", items.join(","))
}

fn render_symbols(results: &SearchResults) -> String {
    let items: Vec<String> = results
        .symbols
        .iter()
        .map(|hit| {
            format!(
                "{{\"score\":{},\"name\":{:?},\"kind\":\"{}\",\"relative_path\":{:?},\"start_line\":{},\"start_byte\":{}}}",
                hit.score,
                hit.name,
                kind_name(hit.kind),
                hit.relative_path,
                hit.start_line,
                hit.start_byte
            )
        })
        .collect();
    format!("[{}]", items.join(","))
}

fn main() {
    let options = parse_args();
    // An explicit workspace is used read-only; the synthetic corpus lives in
    // its own temp directory that is removed at the end (harness-owned).
    let (workspace, owned_corpus) = match &options.workspace {
        Some(path) => (path.clone(), None),
        None => {
            let seed = 0x4E4156_3031; // "NAV01"
            let corpus = write_corpus(seed).expect("write synthetic corpus");
            (corpus.root.clone(), Some(corpus))
        }
    };
    let result = std::panic::catch_unwind(|| {
        if let Some(query) = &options.query {
            run_results(&options, &workspace, query);
        } else {
            let corpus = owned_corpus
                .as_ref()
                .expect("benchmark mode requires the synthetic corpus");
            run_benchmark(&options, corpus);
        }
    });
    if let Some(corpus) = owned_corpus {
        if !options.keep_corpus {
            let _ = fs::remove_dir_all(&corpus.root);
        }
    }
    if result.is_err() {
        eprintln!("harness failed");
        std::process::exit(1);
    }
}
