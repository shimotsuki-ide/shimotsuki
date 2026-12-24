//! Shimotsuki core: text buffer and faithful local file I/O.
//!
//! Rust core is the single owner of document state, commands and events;
//! frontends only display text and forward input.

pub mod buffer;
pub mod edit;
pub mod io;
pub mod perf;

pub use buffer::{
    open_file, Document, LineEnding, LineEndingMap, TextBuffer, TextEdit, UTF8_BOM,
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
pub use io::{
    check_unchanged, ensure_writable, write_atomic, AtomicFileWriter, CoreCommand, CoreEvent,
    ExternalChangeChoice, ExternalChangeDetector, FileFingerprint, FileIoError, IoErrorCode,
    IoStage, ReadOnlyReason,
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
