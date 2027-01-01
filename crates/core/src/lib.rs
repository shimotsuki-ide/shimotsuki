//! Shimotsuki core: text buffer and faithful local file I/O.
//!
//! Rust core is the single owner of document state, commands and events;
//! frontends only display text and forward input.

pub mod buffer;
pub mod config;
pub mod edit;
pub mod highlight;
pub mod io;
pub mod perf;
pub mod search;

pub use config::theme::{load_theme_mode, save_theme_mode, ThemeConfig};

pub use buffer::{
    open_file, Document, HighlightMemoryReport, LineEnding, LineEndingMap, TextBuffer, TextEdit,
    UTF8_BOM, CORE_MEMORY_BUDGET_BYTES,
};
pub use edit::{
    ApplyDirection, AtomicEdit, BracketKind, BracketMatch, BracketMatchStatus, BracketMatcher,
    CursorRange, EditCommand, EditController, EditOrigin, EditPayload, FindMatch, FindOptions,
    FindReplaceEngine, FindResult, FoldKind, FoldRange, FoldingController, ImePhase, ImeTransaction,
    IndentConfig, IndentDirection, IndentEngine, IndentUnit, LargeFileMode, LargeFilePolicy,
    LexCheckpoint, LexLanguage, LexState, LexToken, LexTokenKind, LineLexCache, MemoryBudgetReport,
    MergeKey, MultiCursorController, SelectionDirection, SelectionSet, UndoOutcome, UndoStack,
    ViewportLine, ViewportSlice, MAX_FIND_MATCHES, LARGE_FILE_THRESHOLD_BYTES,
};
pub use highlight::{
    HighlightBudgetObservation, HighlightBudgetReport, HighlightDegradePolicy,
    HighlightDegradeTier, HighlightDelta, HighlightError, HighlightLanguage,
    HighlightLanguageMemory, HighlightSnapshot, HighlightSpan, HighlightSpanWire,
    HighlightTokenClass, Highlighter, InjectionSite, LanguageRegistry, ParseMode, ParserPool,
    RgbColor, ThemeMode, ThemePalette, ThemePalettes, ThemeSlot, HIGHLIGHT_CAPTURE_VOCABULARY,
};
pub use io::{
    check_unchanged, ensure_writable, write_atomic, AtomicFileWriter, CoreCommand, CoreEvent,
    ExternalChangeChoice, ExternalChangeDetector, FileFingerprint, FileIoError, IoErrorCode,
    IoStage, ReadOnlyReason,
};
pub use search::{
    resolve_root, CSharpSymbolProvider, FileHit, IndexedFile, IndexedSymbol, RawSymbol,
    SearchError, SearchIndex, SearchResults, SkippedStats, SymbolHit, SymbolKind, SymbolProvider,
};
pub use perf::{
    InputOrigin, LatencyRecorder, LatencySample, LatencyStage, LatencyStats, CORE_BUDGET_US,
    GATE_BUDGET_US,
};

#[cfg(test)]
pub(crate) mod test_support {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static DIR_SEQ: AtomicU64 = AtomicU64::new(0);

    pub struct TestDir {
        pub path: PathBuf,
    }

    impl TestDir {
        pub fn new(tag: &str) -> Self {
            let seq = DIR_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "shimotsuki-test-{tag}-{}-{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create test dir");
            Self { path }
        }

        pub fn file(&self, name: &str) -> PathBuf {
            self.path.join(name)
        }

        pub fn tmp_count(&self) -> usize {
            fs::read_dir(&self.path)
                .expect("read test dir")
                .filter_map(|e| e.ok())
                .filter(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .contains(".shimotsuki-")
                        && e.file_name().to_string_lossy().ends_with(".tmp")
                })
                .count()
        }
    }

    /// Write a fixture file below the test workspace (including any missing
    /// parent directories). Test infrastructure lives here — outside
    /// `src/search/` — so the zero-write mechanical assertion over the
    /// search module keeps 0 hits while tests can still build workspaces.
    pub fn write_file(path: &Path, contents: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create fixture parent dirs");
        }
        fs::write(path, contents).expect("write fixture file");
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    pub fn set_readonly(path: &Path, value: bool) {
        let mut perms = fs::metadata(path).expect("metadata").permissions();
        perms.set_readonly(value);
        fs::set_permissions(path, perms).expect("set_permissions");
    }
}

/// Static isolation red line between the two independent language detection
/// mechanisms of the kernel.
///
/// The editing assistance scanner and the syntax highlighting registry are two
/// separate systems: they must never call each other and never share an
/// enumeration. The assertion lives here (and not inside either module) so
/// that the search needles themselves do not show up in the scanned
/// directories.
#[cfg(test)]
mod isolation_tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    /// Count the non-overlapping occurrences of a byte needle.
    fn count_occurrences(haystack: &[u8], needle: &[u8]) -> usize {
        if needle.is_empty() || haystack.len() < needle.len() {
            return 0;
        }
        let mut count = 0;
        let mut index = 0;
        while let Some(found) = haystack[index..]
            .windows(needle.len())
            .position(|window| window == needle)
        {
            count += 1;
            index += found + needle.len();
        }
        count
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

    /// Search a directory tree for the given needles (case sensitive).
    fn search(dir: &Path, needles: &[&str]) -> Vec<String> {
        let mut files = Vec::new();
        collect_files(dir, &mut files);
        files.sort();
        let mut hits = Vec::new();
        for file in files {
            let Ok(bytes) = fs::read(&file) else {
                continue;
            };
            for needle in needles {
                let count = count_occurrences(&bytes, needle.as_bytes());
                if count > 0 {
                    hits.push(format!("{} [{needle}] x{count}", file.display()));
                }
            }
        }
        hits
    }

    #[test]
    fn highlight_module_does_not_use_the_editing_scanner() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let hits = search(
            &root.join("highlight"),
            &["LexLanguage", "detect_language", "LineLexCache"],
        );
        assert!(
            hits.is_empty(),
            "the highlight module must not reference the editing scanner: {hits:?}"
        );
    }

    #[test]
    fn editing_module_does_not_use_the_highlight_registry() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let hits = search(
            &root.join("edit"),
            &["HighlightLanguage", "LanguageRegistry", "ParserPool"],
        );
        assert!(
            hits.is_empty(),
            "the editing module must not reference the highlight registry: {hits:?}"
        );
    }
}

/// Mechanical isolation red lines of the search module (NAV-01 FP-1).
///
/// Same grep-style paradigm as `isolation_tests` above, and for the same
/// reason the needles live here and not inside `src/search/`: the assertion
/// scans that directory, so its own needles must not appear there (this also
/// forbids spelling the needles inside the scanned files' comments).
///
/// Locked by `sub/sub-1-search-core/contract.md` SC-6 (zero writes) and
/// SC-7 (module isolation).
#[cfg(test)]
mod search_isolation_tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    /// Count the non-overlapping occurrences of a byte needle.
    fn count_occurrences(haystack: &[u8], needle: &[u8]) -> usize {
        if needle.is_empty() || haystack.len() < needle.len() {
            return 0;
        }
        let mut count = 0;
        let mut index = 0;
        while let Some(found) = haystack[index..]
            .windows(needle.len())
            .position(|window| window == needle)
        {
            count += 1;
            index += found + needle.len();
        }
        count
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

    /// Search a directory tree for the given needles (case sensitive).
    fn search(dir: &Path, needles: &[&str]) -> Vec<String> {
        let mut files = Vec::new();
        collect_files(dir, &mut files);
        files.sort();
        let mut hits = Vec::new();
        for file in files {
            let Ok(bytes) = fs::read(&file) else {
                continue;
            };
            for needle in needles {
                let count = count_occurrences(&bytes, needle.as_bytes());
                if count > 0 {
                    hits.push(format!("{} [{needle}] x{count}", file.display()));
                }
            }
        }
        hits
    }

    /// `src/search/` must not write anything (S0 red line). `File::open`
    /// (read-only) is the approved read call and is deliberately not a
    /// needle.
    #[test]
    fn search_module_performs_zero_write_operations() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join("search");
        let hits = search(
            &root,
            &["fs::write", "File::create", "OpenOptions", "create_dir", "write_all"],
        );
        assert!(
            hits.is_empty(),
            "the search module must be strictly read-only: {hits:?}"
        );
    }

    /// `src/search/` must not reference the editing scanner (the ED-02 dual
    /// language detection isolation) nor the write path types of `io`; the
    /// only approved cross-module dependency is the highlight foundation.
    #[test]
    fn search_module_does_not_cross_the_isolation_red_lines() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join("search");
        let hits = search(
            &root,
            &["LexLanguage", "detect_language", "LineLexCache", "AtomicFileWriter", "write_atomic"],
        );
        assert!(
            hits.is_empty(),
            "the search module must not reference edit::lex or the io write path: {hits:?}"
        );
    }

    /// The highlight foundation is the only approved cross-module dependency.
    #[test]
    fn search_module_uses_only_the_highlight_foundation() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join("search");
        let hits = search(&root, &["crate::edit", "crate::io"]);
        assert!(
            hits.is_empty(),
            "the search module may only depend on crate::highlight: {hits:?}"
        );
    }

    // Parse isolation (R2): the raw parser call must stay inside the
    // highlight module (the ED-02 mechanical red line). This duty is NOT
    // re-asserted here with its own needle: the two existing highlight
    // isolation tests (`degrade_tests` / `engine_tests`) already scan the
    // whole core source tree for it, and spelling their needle in this file
    // (outside the highlight whitelist) would trip those very assertions.
    // `search/` parses through `highlight/engine.rs::parse_readonly` only.
}
