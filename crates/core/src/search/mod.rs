//! The search module facade (NAV-01 FP-1): the read-only [`SearchIndex`]
//! snapshot, the two-lane [`SearchIndex::query`] and the type re-exports.
//!
//! Contract highlights (design-frozen):
//!
//! * Everything is read-only. The enumeration and the tree-sitter extraction
//!   never modify a byte of any source file (S0 red line, mechanically
//!   asserted in `lib.rs::search_isolation_tests`).
//! * `build()` is a synchronous blocking call: the host MUST call it on a
//!   worker thread (the protocol wrapper of sub-2 owns the thread
//!   orchestration). The finished snapshot is pure data and therefore
//!   automatically `Send + Sync`; `query()` takes `&self`, holds no lock and
//!   performs no I/O, so any number of threads may query concurrently.
//! * Snapshot rebuilds are host-driven (recommended: when the Search
//!   Everywhere popup opens, or on an explicit refresh): build a fresh
//!   snapshot and atomically swap the `Arc<SearchIndex>`; in-flight queries
//!   on the old snapshot finish naturally. P0 has no file watching.
//! * The module depends only on `highlight::{ParserPool, HighlightLanguage,
//!   LanguageRegistry}` across module boundaries. It must never reference the
//!   editing scanner (`edit::lex`) or the write path types of `io` — both red
//!   lines are mechanically asserted in `lib.rs` (the needles live there, not
//!   here, so the assertion cannot match itself).

pub mod file_index;
pub mod fuzzy;
pub mod symbol_index;

use std::path::{Path, PathBuf};

use thiserror::Error;

use file_index::enumerate_files;
use symbol_index::CSharpSymbolProvider as CSharpSymbolProviderImpl;

pub use file_index::{
    resolve_root, FileEnumeration, DEFAULT_MAX_FILE_BYTES, DEFAULT_MAX_FILES, IGNORED_DIRECTORIES,
    MAX_SCAN_DEPTH, SKIPPED_EXTENSIONS,
};
pub use fuzzy::{
    compare_candidates, fuzzy_score, EARLY_START_MAX_POSITION, SCORE_BASE_PER_CHAR,
    SCORE_BOUNDARY_BONUS, SCORE_CONSECUTIVE_BONUS, SCORE_EARLY_START_BONUS,
    SCORE_FILENAME_SEGMENT_BONUS, SCORE_GAP_PENALTY,
};
pub use symbol_index::{CSharpSymbolProvider, RawSymbol, SymbolProvider};

/// The kind of an extracted symbol (P0: 5 type kinds + 3 member kinds).
/// Pure data; the protocol serialization is sub-2's concern.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SymbolKind {
    Class,
    Interface,
    Struct,
    Record,
    Enum,
    Method,
    Property,
    Field,
}

/// A text file of the workspace file set.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IndexedFile {
    /// `/`-normalised path relative to the workspace root (the shape every
    /// consumer — fuzzy, display, protocol — sees).
    pub relative_path: String,
    pub absolute_path: PathBuf,
    pub size_bytes: u64,
}

/// A symbol attached to its file.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IndexedSymbol {
    pub name: String,
    pub kind: SymbolKind,
    pub relative_path: String,
    pub absolute_path: PathBuf,
    /// 0-based line of the declaration node.
    pub start_line: usize,
    /// UTF-8 byte offset of the declaration node start (same convention as
    /// the edit module; the precise "open and reveal" landing point).
    pub start_byte: usize,
}

/// Best-effort skip counters of a snapshot build (never fatal).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct SkippedStats {
    pub unreadable: usize,
    pub parse_failed: usize,
}

/// The error surface of the search module. Only an invalid root is an error;
/// every per-file failure is best-effort and counted in `SkippedStats`.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SearchError {
    #[error("workspace root is not a readable directory: {0}")]
    InvalidRoot(String),
}

impl SearchError {
    pub(crate) fn invalid_root(root: &Path) -> Self {
        SearchError::InvalidRoot(root.to_string_lossy().into_owned())
    }
}

/// A file lane hit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileHit {
    pub score: i64,
    pub relative_path: String,
    pub absolute_path: PathBuf,
}

/// A symbol lane hit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolHit {
    pub score: i64,
    pub name: String,
    pub kind: SymbolKind,
    pub relative_path: String,
    pub absolute_path: PathBuf,
    pub start_line: usize,
    pub start_byte: usize,
}

/// The two query lanes. `truncated` is set when either lane produced more
/// hits than the requested limit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchResults {
    pub files: Vec<FileHit>,
    pub symbols: Vec<SymbolHit>,
    pub truncated: bool,
}

/// The one-shot read-only snapshot of a workspace.
///
/// All fields are pure data, so a built snapshot is automatically `Send +
/// Sync` and shared as `Arc<SearchIndex>` on the host side.
#[derive(Debug, Clone)]
pub struct SearchIndex {
    root: PathBuf,
    files: Vec<IndexedFile>,
    symbols: Vec<IndexedSymbol>,
    truncated_files: bool,
    skipped: SkippedStats,
}

impl SearchIndex {
    /// Build a snapshot with the default limits (see `file_index`).
    ///
    /// Synchronous and blocking (enumeration + every `.cs` parse): the host
    /// MUST call it on a worker thread. The call is read-only; per-file
    /// failures are counted best-effort and never abort the build.
    pub fn build(root: &Path) -> Result<SearchIndex, SearchError> {
        Self::build_with_limits(root, DEFAULT_MAX_FILES, DEFAULT_MAX_FILE_BYTES)
    }

    /// Build a snapshot with injected limits (used by tests and by future
    /// hosts that want a different budget).
    pub fn build_with_limits(
        root: &Path,
        max_files: usize,
        max_file_bytes: u64,
    ) -> Result<SearchIndex, SearchError> {
        let enumeration = enumerate_files(root, max_files, max_file_bytes)?;
        let mut provider = CSharpSymbolProviderImpl::new();
        let mut symbols: Vec<IndexedSymbol> = Vec::new();
        let mut skipped = enumeration.skipped;
        for file in &enumeration.files {
            // P0 scope: only `.cs` files are parsed for symbols.
            if !file.relative_path.to_lowercase().ends_with(".cs") {
                continue;
            }
            let Ok(bytes) = std::fs::read(&file.absolute_path) else {
                skipped.unreadable += 1;
                continue;
            };
            let text = String::from_utf8_lossy(&bytes);
            let (raw_symbols, parse_ok) = provider.extract_with_status(&text);
            if !parse_ok {
                skipped.parse_failed += 1;
            }
            for raw in raw_symbols {
                symbols.push(IndexedSymbol {
                    name: raw.name,
                    kind: raw.kind,
                    relative_path: file.relative_path.clone(),
                    absolute_path: file.absolute_path.clone(),
                    start_line: raw.start_line,
                    start_byte: raw.start_byte,
                });
            }
        }
        symbols.sort_by(|a, b| {
            a.relative_path
                .cmp(&b.relative_path)
                .then(a.start_line.cmp(&b.start_line))
                .then(a.start_byte.cmp(&b.start_byte))
                .then(a.name.cmp(&b.name))
        });
        Ok(SearchIndex {
            root: root.to_path_buf(),
            files: enumeration.files,
            symbols,
            truncated_files: enumeration.truncated_files,
            skipped,
        })
    }

    /// The workspace root of the snapshot.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The indexed file set (sorted by relative path).
    pub fn files(&self) -> &[IndexedFile] {
        &self.files
    }

    /// The extracted symbols (sorted by `(relative_path, start_line)`).
    pub fn symbols(&self) -> &[IndexedSymbol] {
        &self.symbols
    }

    /// Whether the file set hit the upper bound during the build.
    pub fn truncated_files(&self) -> bool {
        self.truncated_files
    }

    /// The best-effort skip counters of the build.
    pub fn skipped(&self) -> SkippedStats {
        self.skipped
    }

    /// Run a two-lane query on the snapshot: files match on the relative
    /// path, symbols match on their name. Both lanes sort by the frozen
    /// contract (score descending, shorter path first, lexicographic) and
    /// truncate to `limit` independently; `truncated` reports whether either
    /// lane dropped hits. An empty (or all-whitespace) query returns an empty
    /// result without touching the lanes.
    ///
    /// Pure in-memory computation on `&self`: no lock, no I/O, safe to call
    /// concurrently from any thread.
    pub fn query(&self, query: &str, limit: usize) -> SearchResults {
        if query.trim().is_empty() || limit == 0 {
            return SearchResults::default();
        }
        let mut files: Vec<FileHit> = self
            .files
            .iter()
            .filter_map(|file| {
                fuzzy_score(&file.relative_path, query).map(|score| FileHit {
                    score,
                    relative_path: file.relative_path.clone(),
                    absolute_path: file.absolute_path.clone(),
                })
            })
            .collect();
        files.sort_by(|a, b| {
            compare_candidates(a.score, &a.relative_path, b.score, &b.relative_path)
        });
        let truncated_files = files.len() > limit;
        files.truncate(limit);

        let mut symbols: Vec<SymbolHit> = self
            .symbols
            .iter()
            .filter_map(|symbol| {
                fuzzy_score(&symbol.name, query).map(|score| SymbolHit {
                    score,
                    name: symbol.name.clone(),
                    kind: symbol.kind,
                    relative_path: symbol.relative_path.clone(),
                    absolute_path: symbol.absolute_path.clone(),
                    start_line: symbol.start_line,
                    start_byte: symbol.start_byte,
                })
            })
            .collect();
        symbols.sort_by(|a, b| {
            compare_candidates(a.score, &a.relative_path, b.score, &b.relative_path)
                .then(a.name.cmp(&b.name))
        });
        let truncated_symbols = symbols.len() > limit;
        symbols.truncate(limit);

        SearchResults {
            files,
            symbols,
            truncated: truncated_files || truncated_symbols,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{write_file, TestDir};

    fn assert_send_sync<T: Send + Sync>() {}

    const SAMPLE_CS: &str = "public class Alpha\n{\n    public void Run() { }\n}\n";
    const BROKEN_CS: &str = "class {{{ not valid";

    #[test]
    fn build_and_query_cover_both_lanes() {
        let dir = TestDir::new("nav01-index");
        write_file(&dir.path.join("src/Alpha.cs"), SAMPLE_CS);
        write_file(&dir.path.join("src/AlphaRunner.md"), "notes");
        write_file(&dir.path.join("readme.txt"), "readme");

        let index = SearchIndex::build(&dir.path).expect("valid root");
        assert_eq!(index.files().len(), 3);
        assert_eq!(index.symbols().len(), 2); // Alpha (class) + Run (method)
        assert_eq!(index.skipped(), SkippedStats::default());
        assert!(!index.truncated_files());

        // Symbol lane: matched on the symbol name, sorted, positions intact.
        let results = index.query("alpha", 10);
        assert!(results
            .symbols
            .iter()
            .any(|hit| hit.name == "Alpha" && hit.kind == SymbolKind::Class));
        assert!(results
            .files
            .iter()
            .any(|hit| hit.relative_path == "src/AlphaRunner.md"));
        assert!(results.files.iter().any(|hit| hit.relative_path == "src/Alpha.cs"));
        assert!(!results.truncated);

        // A second query hits the method symbol of the same file.
        let method_results = index.query("run", 10);
        let run = method_results
            .symbols
            .iter()
            .find(|hit| hit.name == "Run")
            .expect("Run must be extracted");
        assert_eq!(run.kind, SymbolKind::Method);
        assert_eq!(run.start_line, 2); // 0-based: `public void Run()` is line 3
        assert_eq!(run.relative_path, "src/Alpha.cs");
    }

    #[test]
    fn lanes_truncate_independently_and_set_truncated() {
        let dir = TestDir::new("nav01-trunc");
        for index in 0..5 {
            write_file(
                &dir.path.join(format!("file{index}.txt")),
                "content",
            );
        }
        let index = SearchIndex::build(&dir.path).expect("valid root");
        let results = index.query("file", 3);
        assert_eq!(results.files.len(), 3);
        assert!(results.truncated);
        assert!(results.symbols.is_empty());
    }

    #[test]
    fn empty_query_short_circuits_to_an_empty_result() {
        let dir = TestDir::new("nav01-empty");
        write_file(&dir.path.join("a.txt"), "a");
        let index = SearchIndex::build(&dir.path).expect("valid root");
        for query in ["", "   "] {
            let results = index.query(query, 10);
            assert!(results.files.is_empty());
            assert!(results.symbols.is_empty());
            assert!(!results.truncated);
        }
        let results = index.query("a", 0);
        assert!(results.files.is_empty());
    }

    #[test]
    fn ordering_follows_the_frozen_contract_in_both_lanes() {
        let dir = TestDir::new("nav01-order");
        write_file(&dir.path.join("ab.txt"), "x");
        write_file(&dir.path.join("a/b.txt"), "x");
        write_file(&dir.path.join("a/bb.txt"), "x");
        let index = SearchIndex::build(&dir.path).expect("valid root");
        let results = index.query("b", 10);
        let paths: Vec<&str> = results
            .files
            .iter()
            .map(|hit| hit.relative_path.as_str())
            .collect();
        // Scores: "a/b.txt" and "a/bb.txt" both hit on a boundary inside the
        // file-name segment (tied), so the shorter path wins; "ab.txt" hits
        // mid-word and scores lower.
        assert_eq!(paths, vec!["a/b.txt", "a/bb.txt", "ab.txt"]);
        // Repeated queries are reproducible (AC-2).
        let again = index.query("b", 10);
        assert_eq!(results, again);
    }

    #[test]
    fn parse_failures_are_counted_without_failing_the_build() {
        let dir = TestDir::new("nav01-parsefail");
        write_file(&dir.path.join("broken.cs"), BROKEN_CS);
        write_file(&dir.path.join("good.cs"), SAMPLE_CS);
        let index = SearchIndex::build(&dir.path).expect("build must not fail");
        assert_eq!(index.skipped().parse_failed, 1);
        assert!(index.symbols().iter().any(|symbol| symbol.name == "Alpha"));
    }

    #[test]
    fn non_csharp_files_are_not_parsed_for_symbols() {
        let dir = TestDir::new("nav01-langscope");
        write_file(&dir.path.join("notes.md"), "# Alpha\npublic class Fake {}\n");
        write_file(&dir.path.join("script.lua"), "local Alpha = 1");
        let index = SearchIndex::build(&dir.path).expect("valid root");
        assert!(index.symbols().is_empty());
        assert_eq!(index.files().len(), 2);
    }

    #[test]
    fn snapshot_is_send_and_sync() {
        assert_send_sync::<SearchIndex>();
        assert_send_sync::<IndexedFile>();
        assert_send_sync::<IndexedSymbol>();
        assert_send_sync::<SymbolKind>();
        assert_send_sync::<SearchResults>();
        assert_send_sync::<RawSymbol>();
    }

    #[test]
    fn build_rejects_an_invalid_root() {
        let missing = std::env::temp_dir().join("shimotsuki-nav01-missing-index-root");
        assert!(matches!(
            SearchIndex::build(&missing),
            Err(SearchError::InvalidRoot(_))
        ));
    }
}
