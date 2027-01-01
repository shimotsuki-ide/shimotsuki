//! Core command/event protocol and diagnostic error types.
//!
//! All file state, commands and events live in Rust core. No frontend/WebView
//! reference is held here; frontends only serialize/consume these enums.

pub mod atomic_write;
pub mod external_change;

use std::ops::Range;
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::buffer::LineEnding;
use crate::highlight::theme::{HighlightSpanWire, ThemeMode, ThemePalette};
use crate::edit::{
    BracketMatch, CursorRange, FindOptions, FoldRange, IndentDirection, LargeFileMode,
    LargeFilePolicy,
};
use crate::perf::LatencyStats;

pub use atomic_write::{ensure_writable, write_atomic, AtomicFileWriter, ReadOnlyReason};
pub use external_change::{
    check_unchanged, ExternalChangeChoice, ExternalChangeDetector, FileFingerprint,
};

/// Stage in which an I/O or buffer operation failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "protocol", derive(serde::Serialize, serde::Deserialize, ts_rs::TS))]
pub enum IoStage {
    Read,
    Metadata,
    OpenWriteProbe,
    CreateTemp,
    Write,
    Sync,
    SetPermissions,
    Rename,
    Cleanup,
    ExternalChange,
    ReadOnly,
    InvalidUtf8,
    Buffer,
}

impl std::fmt::Display for IoStage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match self {
            Self::Read => "read",
            Self::Metadata => "metadata",
            Self::OpenWriteProbe => "open_write_probe",
            Self::CreateTemp => "create_temp",
            Self::Write => "write",
            Self::Sync => "sync",
            Self::SetPermissions => "set_permissions",
            Self::Rename => "rename",
            Self::Cleanup => "cleanup",
            Self::ExternalChange => "external_change",
            Self::ReadOnly => "read_only",
            Self::InvalidUtf8 => "invalid_utf8",
            Self::Buffer => "buffer",
        };
        f.write_str(name)
    }
}

/// Machine-readable error category for frontend display and handling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "protocol", derive(serde::Serialize, serde::Deserialize, ts_rs::TS))]
pub enum IoErrorCode {
    NotFound,
    PermissionDenied,
    ReadOnly,
    FileLocked,
    ExternalChange,
    InvalidUtf8,
    InvalidCharBoundary,
    InvalidRange,
    OverlappingEdits,
    InvalidImeState,
    InvalidPattern,
    Io,
    Buffer,
}

/// Diagnostic error carrying path + stage + code + reason.
#[derive(Debug, Error)]
pub enum FileIoError {
    #[error("{stage} failed for '{path}' [{code:?}]: {message}")]
    Operation {
        path: PathBuf,
        stage: IoStage,
        code: IoErrorCode,
        message: String,
        read_only_reason: Option<ReadOnlyReason>,
        events: Vec<CoreEvent>,
        #[source]
        source: Option<std::io::Error>,
    },
    #[error("invalid UTF-8 in '{path}' at byte offset {offset} [{stage:?}]: {message}")]
    InvalidUtf8 {
        path: PathBuf,
        offset: usize,
        stage: IoStage,
        code: IoErrorCode,
        message: String,
    },
}

impl FileIoError {
    pub fn new(
        path: impl Into<PathBuf>,
        stage: IoStage,
        code: IoErrorCode,
        message: impl Into<String>,
    ) -> Self {
        Self::Operation {
            path: path.into(),
            stage,
            code,
            message: message.into(),
            read_only_reason: None,
            events: Vec::new(),
            source: None,
        }
    }

    pub fn from_io(
        path: impl Into<PathBuf>,
        stage: IoStage,
        code: IoErrorCode,
        message: impl Into<String>,
        source: std::io::Error,
    ) -> Self {
        Self::Operation {
            path: path.into(),
            stage,
            code,
            message: message.into(),
            read_only_reason: None,
            events: Vec::new(),
            source: Some(source),
        }
    }

    pub fn read_only(path: impl Into<PathBuf>, reason: ReadOnlyReason) -> Self {
        Self::Operation {
            path: path.into(),
            stage: IoStage::ReadOnly,
            code: IoErrorCode::ReadOnly,
            message: format!("file is read-only ({reason})"),
            read_only_reason: Some(reason),
            events: Vec::new(),
            source: None,
        }
    }

    /// Attach events generated before the failure so they are not discarded
    /// together with the `Result::Err` return value.
    pub fn with_events(mut self, events: Vec<CoreEvent>) -> Self {
        if let Self::Operation {
            events: slot, ..
        } = &mut self
        {
            *slot = events;
        }
        self
    }

    /// Events emitted along with this failure (e.g. `ExternalChangeDetected`).
    pub fn events(&self) -> &[CoreEvent] {
        match self {
            Self::Operation { events, .. } => events,
            Self::InvalidUtf8 { .. } => &[],
        }
    }

    pub fn invalid_utf8(path: impl Into<PathBuf>, offset: usize) -> Self {
        Self::InvalidUtf8 {
            path: path.into(),
            offset,
            stage: IoStage::InvalidUtf8,
            code: IoErrorCode::InvalidUtf8,
            message: format!("byte at offset {offset} is not valid UTF-8"),
        }
    }

    pub fn path(&self) -> &Path {
        match self {
            Self::Operation { path, .. } | Self::InvalidUtf8 { path, .. } => path,
        }
    }

    pub fn stage(&self) -> IoStage {
        match self {
            Self::Operation { stage, .. } | Self::InvalidUtf8 { stage, .. } => *stage,
        }
    }

    pub fn code(&self) -> IoErrorCode {
        match self {
            Self::Operation { code, .. } | Self::InvalidUtf8 { code, .. } => *code,
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Operation { message, .. } | Self::InvalidUtf8 { message, .. } => message,
        }
    }

    /// Convert this error into the event reported to frontends.
    pub fn to_event(&self) -> CoreEvent {
        if self.code() == IoErrorCode::ReadOnly || self.code() == IoErrorCode::FileLocked {
            let reason = match self {
                Self::Operation {
                    read_only_reason: Some(reason),
                    ..
                } => *reason,
                _ if self.code() == IoErrorCode::FileLocked => ReadOnlyReason::FileLocked,
                _ => ReadOnlyReason::AclOrLock,
            };
            return CoreEvent::ReadOnlyWriteRejected {
                path: self.path().to_path_buf(),
                reason,
            };
        }
        CoreEvent::IoError {
            path: self.path().to_path_buf(),
            stage: self.stage(),
            code: self.code(),
            message: self.to_string(),
        }
    }
}

/// Commands accepted by Rust core (extended by sub-2 / sub-5).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "protocol", derive(serde::Serialize, serde::Deserialize, ts_rs::TS))]
pub enum CoreCommand {
    // —— sub-1 ——
    OpenFile { path: PathBuf },
    SaveFile,
    ReloadFile,
    ResolveExternalChange {
        detection_id: u64,
        choice: ExternalChangeChoice,
    },
    // —— sub-2: selection & multi-cursor ——
    SetSelection { ranges: Vec<Range<usize>> },
    AddCursor { offset: usize },
    RemoveCursor { index: usize },
    ClearSecondaryCursors,
    AlignCursors,
    SelectWord { offset: usize },
    SelectLine { offset: usize },
    // —— sub-2: editing & undo ——
    InsertText { text: String },
    DeleteSelection,
    Backspace,
    DeleteForward,
    InsertNewline,
    Undo,
    Redo,
    // —— sub-2: IME composition ——
    CompositionStart { preedit_text: String },
    CompositionUpdate { preedit_text: String },
    CompositionCommit { final_text: Option<String> },
    CompositionCancel,
    // —— sub-3: edit assists ——
    ToggleFold { line: usize },
    CollapseAllFolds,
    ExpandAllFolds,
    Find { options: FindOptions },
    ReplaceNext { options: FindOptions, replacement: String, wrap_around: bool },
    ReplaceAll { options: FindOptions, replacement: String },
    ClearFind,
    IndentLines { direction: IndentDirection },
    InsertClosingBracket { ch: char },
    QueryBracketMatch { offset: usize },
    JumpToMatchingBracket,
    // —— sub-4: large-file viewport & latency diagnostics ——
    SetViewport {
        first_visible_line: usize,
        visible_lines: usize,
    },
    ReportRenderSubmitted {
        input_seq: u64,
        /// Wire format: decimal string (matches the TS binding; u128 exceeds
        /// JS `Number` safe range), parsed back to u128 losslessly by the host.
        #[cfg_attr(feature = "protocol", serde(with = "crate::io::external_change::protocol_serde::u128_decimal"), ts(type = "string"))]
        timestamp_ns: u128,
    },
    QueryLatencyStats,
    QueryViewportSlice {
        first_visible_line: usize,
        visible_lines: usize,
    },
    // —— sub-4a: theme slots and pull-based viewport highlight spans ——
    QueryHighlightSpans {
        first_line: usize,
        line_count: usize,
    },
    SetTheme {
        theme: ThemeMode,
    },
    SetHighlightEnabled {
        enabled: bool,
    },
    // —— nav-01: Search Everywhere ——
    /// Search the workspace files and C# symbols (NAV-01). The workspace root is
    /// supplied by the caller (core never discovers roots on its own); `None`
    /// yields an empty result event. Execution runs on a background thread: this
    /// command returns immediately without blocking the caller (see「线程语义」).
    SearchEverywhere {
        query: String,
        /// Maximum hits per lane (files / symbols each truncate independently).
        limit: u32,
        /// Workspace root resolved by the caller (e.g. via `search::resolve_root`).
        /// `None` means "no workspace" and yields empty lanes.
        root: Option<PathBuf>,
    },
}

/// Events emitted by Rust core to any frontend implementation.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "protocol", derive(serde::Serialize, serde::Deserialize, ts_rs::TS))]
pub enum CoreEvent {
    // —— sub-1 ——
    FileLoaded {
        path: PathBuf,
        has_bom: bool,
        line_count: usize,
        is_readonly: bool,
        dominant_line_ending: LineEnding,
    },
    FileSaved {
        path: PathBuf,
        fingerprint: FileFingerprint,
    },
    ExternalChangeDetected {
        path: PathBuf,
        detection_id: u64,
        baseline: FileFingerprint,
        current: FileFingerprint,
    },
    ReadOnlyWriteRejected {
        path: PathBuf,
        reason: ReadOnlyReason,
    },
    IoError {
        path: PathBuf,
        stage: IoStage,
        code: IoErrorCode,
        message: String,
    },
    // —— sub-2 ——
    SelectionChanged { cursors: Vec<CursorRange> },
    TextChanged { ranges: Vec<Range<usize>>, revision: u64 },
    UndoStateChanged { can_undo: bool, can_redo: bool },
    CompositionStarted {
        preedit_range: Range<usize>,
        preedit_text: String,
    },
    CompositionUpdated {
        preedit_range: Range<usize>,
        preedit_text: String,
    },
    CompositionEnded { committed: bool, final_text: String },
    // —— sub-3: edit assists ——
    FoldingChanged { ranges: Vec<FoldRange> },
    // —— sub-4: large-file degradation, viewport & latency ——
    LargeFileModeChanged {
        mode: LargeFileMode,
        policy: LargeFilePolicy,
        reason: String,
    },
    ViewportSliceReady {
        first_line: usize,
        last_line: usize,
        folds: Vec<FoldRange>,
        truncated: bool,
    },
    FoldingDelta {
        changed: Vec<FoldRange>,
        removed_start_lines: Vec<usize>,
        full_sync: bool,
    },
    LatencyStatsReport {
        stats: LatencyStats,
        cold_start: bool,
    },
    FindResult { options: FindOptions, matches: Vec<Range<usize>>, total: usize, truncated: bool },
    BracketMatchResult { offset: usize, matched: Option<BracketMatch> },
    // —— sub-4a: theme slots and pull-based viewport highlight spans ——
    HighlightSpansReady {
        first_line: usize,
        last_line: usize,
        spans: Vec<HighlightSpanWire>,
        truncated: bool,
    },
    ThemeChanged {
        theme: ThemeMode,
        palette: ThemePalette,
    },
    // —— nav-01: Search Everywhere ——
    /// Result of a `SearchEverywhere` command, emitted from the background search
    /// thread. `query` echoes the requested query so the frontend can drop stale
    /// responses that arrive out of order (background execution).
    SearchEverywhereResults {
        query: String,
        files: Vec<SearchFileHit>,
        symbols: Vec<SearchSymbolHit>,
        truncated: bool,
    },
}

// —— nav-01: Search Everywhere —— wire payload types.
//
// Wire projections of the sub-1 `crate::search` hit types. The search module
// stays protocol-free by design (sub-1 froze its types without serde/ts-rs
// derives); the serialization boundary is here, in the same file as the
// protocol enums (Q2 ruling), with the same derive combination as
// `IoStage`/`IoErrorCode`.

/// Wire projection of `crate::search::SymbolKind` (P0: 5 type kinds + 3 member
/// kinds). Fieldless variants serialize as plain strings (same style as
/// `ThemeMode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "protocol", derive(serde::Serialize, serde::Deserialize, ts_rs::TS))]
pub enum SearchSymbolKind {
    Class,
    Interface,
    Struct,
    Record,
    Enum,
    Method,
    Property,
    Field,
}

impl From<crate::search::SymbolKind> for SearchSymbolKind {
    fn from(kind: crate::search::SymbolKind) -> Self {
        match kind {
            crate::search::SymbolKind::Class => Self::Class,
            crate::search::SymbolKind::Interface => Self::Interface,
            crate::search::SymbolKind::Struct => Self::Struct,
            crate::search::SymbolKind::Record => Self::Record,
            crate::search::SymbolKind::Enum => Self::Enum,
            crate::search::SymbolKind::Method => Self::Method,
            crate::search::SymbolKind::Property => Self::Property,
            crate::search::SymbolKind::Field => Self::Field,
        }
    }
}

/// Wire projection of `crate::search::FileHit`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "protocol", derive(serde::Serialize, serde::Deserialize, ts_rs::TS))]
pub struct SearchFileHit {
    pub score: i64,
    pub relative_path: String,
    pub absolute_path: PathBuf,
}

impl From<&crate::search::FileHit> for SearchFileHit {
    fn from(hit: &crate::search::FileHit) -> Self {
        Self {
            score: hit.score,
            relative_path: hit.relative_path.clone(),
            absolute_path: hit.absolute_path.clone(),
        }
    }
}

/// Wire projection of `crate::search::SymbolHit`. `start_line` is 0-based and
/// `start_byte` is a UTF-8 byte offset (same convention as the edit module).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "protocol", derive(serde::Serialize, serde::Deserialize, ts_rs::TS))]
pub struct SearchSymbolHit {
    pub score: i64,
    pub name: String,
    pub kind: SearchSymbolKind,
    pub relative_path: String,
    pub absolute_path: PathBuf,
    pub start_line: usize,
    pub start_byte: usize,
}

impl From<&crate::search::SymbolHit> for SearchSymbolHit {
    fn from(hit: &crate::search::SymbolHit) -> Self {
        Self {
            score: hit.score,
            name: hit.name.clone(),
            kind: SearchSymbolKind::from(hit.kind),
            relative_path: hit.relative_path.clone(),
            absolute_path: hit.absolute_path.clone(),
            start_line: hit.start_line,
            start_byte: hit.start_byte,
        }
    }
}

pub(crate) fn io_error_code(err: &std::io::Error) -> IoErrorCode {
    match err.kind() {
        std::io::ErrorKind::NotFound => IoErrorCode::NotFound,
        std::io::ErrorKind::PermissionDenied => IoErrorCode::PermissionDenied,
        _ => {
            if is_sharing_violation(err) {
                IoErrorCode::FileLocked
            } else {
                IoErrorCode::Io
            }
        }
    }
}

/// Windows ERROR_SHARING_VIOLATION (32) only; ERROR_ACCESS_DENIED (5) is ACL
/// denial and must remain `PermissionDenied`, not `FileLocked`.
pub(crate) fn is_sharing_violation(err: &std::io::Error) -> bool {
    err.raw_os_error() == Some(32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sharing_violation_excludes_access_denied() {
        assert!(is_sharing_violation(&std::io::Error::from_raw_os_error(32)));
        let denied = std::io::Error::from_raw_os_error(5);
        assert!(!is_sharing_violation(&denied));
    }

    // —— nav-01: Search Everywhere —— wire projection tests.
    //
    // (The serde shape assertions — `SearchSymbolKind` bare strings and the
    // `SearchEverywhereResults` round trip — live in the protocol crate's
    // contract tests, the only place with `serde_json` available: core's
    // Cargo.toml must stay untouched.)

    fn sample_file_hit() -> crate::search::FileHit {
        crate::search::FileHit {
            score: 130,
            relative_path: "src/Alpha.cs".to_string(),
            absolute_path: PathBuf::from("C:/demo/src/Alpha.cs"),
        }
    }

    fn sample_symbol_hit() -> crate::search::SymbolHit {
        crate::search::SymbolHit {
            score: 130,
            name: "Alpha".to_string(),
            kind: crate::search::SymbolKind::Class,
            relative_path: "src/Alpha.cs".to_string(),
            absolute_path: PathBuf::from("C:/demo/src/Alpha.cs"),
            start_line: 0,
            start_byte: 7,
        }
    }

    #[test]
    fn wire_file_hit_projection_maps_every_field() {
        let wire = SearchFileHit::from(&sample_file_hit());
        assert_eq!(wire.score, 130);
        assert_eq!(wire.relative_path, "src/Alpha.cs");
        assert_eq!(wire.absolute_path, PathBuf::from("C:/demo/src/Alpha.cs"));
    }

    #[test]
    fn wire_symbol_hit_projection_maps_every_field() {
        let wire = SearchSymbolHit::from(&sample_symbol_hit());
        assert_eq!(wire.score, 130);
        assert_eq!(wire.name, "Alpha");
        assert_eq!(wire.kind, SearchSymbolKind::Class);
        assert_eq!(wire.relative_path, "src/Alpha.cs");
        assert_eq!(wire.absolute_path, PathBuf::from("C:/demo/src/Alpha.cs"));
        assert_eq!(wire.start_line, 0);
        assert_eq!(wire.start_byte, 7);
    }

    #[test]
    fn wire_symbol_kind_maps_all_eight_variants() {
        let pairs = [
            (crate::search::SymbolKind::Class, SearchSymbolKind::Class),
            (
                crate::search::SymbolKind::Interface,
                SearchSymbolKind::Interface,
            ),
            (crate::search::SymbolKind::Struct, SearchSymbolKind::Struct),
            (crate::search::SymbolKind::Record, SearchSymbolKind::Record),
            (crate::search::SymbolKind::Enum, SearchSymbolKind::Enum),
            (crate::search::SymbolKind::Method, SearchSymbolKind::Method),
            (
                crate::search::SymbolKind::Property,
                SearchSymbolKind::Property,
            ),
            (crate::search::SymbolKind::Field, SearchSymbolKind::Field),
        ];
        for (core_kind, wire_kind) in pairs {
            assert_eq!(SearchSymbolKind::from(core_kind), wire_kind);
        }
    }
}
