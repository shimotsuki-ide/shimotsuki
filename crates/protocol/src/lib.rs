//! EditorCommandProtocol (sub-5).
//!
//! Rust core is the single source of truth for the command/event protocol;
//! this crate re-exports the protocol types for both frontends and guards
//! the one-way generation chain with contract tests:
//!
//! 1. golden corpus (`bindings/golden_corpus.json`): one representative JSON
//!    sample per `CoreCommand` (41) / `CoreEvent` (21) variant;
//! 2. serde round-trip: every sample deserializes into the core type and
//!    re-serializes byte-identically (compact canonical form);
//! 3. ts-rs export: `bindings/ed01.d.ts` is regenerated from Rust types and
//!    compared byte-for-byte against the committed file (hand edits fail).
//!
//! Frontends import the generated `.d.ts`; they must never hand-write
//! protocol types or mirror-edit the corpus.

pub mod ed01;

pub use shimotsuki_core::{
    CoreCommand, CoreEvent, ExternalChangeChoice, FileFingerprint, InputOrigin, IoErrorCode,
    IoStage, LargeFileMode, LargeFilePolicy, LatencyStats, LineEnding, ReadOnlyReason,
    ViewportSlice,
};

// Payload types referenced by protocol commands/events and host command
// signatures; re-exported so frontends resolve the full `.d.ts` surface.
pub use shimotsuki_core::{
    BracketMatch, BracketMatchStatus, BracketKind, CursorRange, FindOptions, FoldKind, FoldRange,
    HighlightSpanWire, IndentDirection, MemoryBudgetReport, RgbColor, ThemeMode, ThemePalette,
    ThemePalettes, ThemeSlot, ViewportLine,
};

// nav-01 search payload types (wire projections of the sub-1 search hit
// types). Re-exported from the `io` module path: `shimotsuki_core::lib.rs` is
// outside this sub's allowed change set, and `io` is a public module, so the
// public surface of this crate is identical.
pub use shimotsuki_core::io::{SearchFileHit, SearchSymbolHit, SearchSymbolKind};
