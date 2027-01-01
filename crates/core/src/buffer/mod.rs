//! Document-level orchestration of open/save/reload and external-change decisions.

pub mod line_ending;
pub mod rope;

use std::cell::{Cell, RefCell};
use std::fs;
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};

use std::ops::Range;

use crate::edit::multi_cursor::{step_grapheme_backward, step_grapheme_forward};
use crate::edit::{
    AtomicEdit, BracketKind, BracketMatch, BracketMatcher, EditController, EditOrigin, FindOptions,
    FindReplaceEngine, FindResult, FoldingController, IndentEngine, LargeFileMode, LargeFilePolicy,
    MergeKey, MemoryBudgetReport, ViewportSlice,
};
use crate::config::theme::{load_theme_mode, save_theme_mode, ThemeConfigError};
use crate::io::atomic_write::{ensure_writable, write_atomic};
use crate::io::external_change::{ExternalChangeChoice, ExternalChangeDetector, FileFingerprint};
use crate::io::{
    io_error_code, CoreCommand, CoreEvent, FileIoError, IoErrorCode, IoStage, ReadOnlyReason,
    SearchFileHit, SearchSymbolHit,
};
use crate::perf::{InputOrigin, LatencyRecorder, LatencyStats};

use crate::highlight::degrade::{
    HighlightBudgetReport, HighlightDegradePolicy, HighlightDegradeTier,
};
use crate::highlight::engine::Highlighter;
use crate::highlight::language::LanguageRegistry;
use crate::highlight::theme::{
    HighlightSpanWire, ThemeMode, ThemePalette, ThemePalettes, ThemeSlot,
};
use crate::highlight::token::{HighlightDelta, HighlightSnapshot, HighlightSpan};

pub use line_ending::{LineEnding, LineEndingMap};
pub use rope::{TextBuffer, TextEdit, UTF8_BOM};

/// §6.1: the memory budget of the Rust core (the core and the highlight
/// together).
pub const CORE_MEMORY_BUDGET_BYTES: usize = 300 * 1024 * 1024;

/// The memory of the core and of the highlight, in the §6.1 vocabulary.
///
/// The report is the **combined** view that the section asks for: the
/// existing core estimate (which does not know anything about the
/// highlight) and the highlight estimate side by side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HighlightMemoryReport {
    /// The existing core estimate (the memory budget report of the editing
    /// module, which does not contain the highlight).
    pub core_total_bytes: usize,
    /// The estimate of the highlight.
    pub highlight_total_bytes: usize,
    /// The sum of the two estimates: the real §6.1 figure of the Rust
    /// core.
    pub combined_total_bytes: usize,
    /// The budget of §6.1.
    pub budget_bytes: usize,
    /// Whether the combined estimate stays inside the budget.
    pub within_budget: bool,
    /// Whether the document is in the degraded mode.
    pub degraded: bool,
}

/// The `LargeFileModeChanged` event of a change of the highlight tier.
///
/// The event reuses the existing channel of the editing module: the reason
/// tells the two apart ("the editor degrades a large file" and "the
/// highlight degrades a large file").
fn highlight_tier_event(
    policy: LargeFilePolicy,
    tier: HighlightDegradeTier,
    reason: String,
) -> CoreEvent {
    CoreEvent::LargeFileModeChanged {
        mode: match tier {
            HighlightDegradeTier::Normal => LargeFileMode::Normal,
            HighlightDegradeTier::Viewport | HighlightDegradeTier::Disabled => {
                LargeFileMode::Degraded
            }
        },
        policy,
        reason,
    }
}

/// Search-everywhere runtime state, shared with background build threads.
/// Wrapped in Arc so the cache survives `*self = doc` rebuilds on OpenFile.
#[derive(Debug, Clone, Default)]
struct SearchRuntime {
    state: Arc<Mutex<SearchRuntimeState>>,
}

#[derive(Debug, Default)]
struct SearchRuntimeState {
    /// Root of the cached snapshot; a command with a different root rebuilds.
    root: Option<PathBuf>,
    index: Option<Arc<crate::search::SearchIndex>>,
}

/// Core-side document owning the buffer, disk baseline and watcher.
///
/// `write_lock` serializes concurrent saves targeting the same path.
#[derive(Debug)]
pub struct Document {
    buffer: TextBuffer,
    editor: EditController,
    detector: ExternalChangeDetector,
    policy: LargeFilePolicy,
    latency: RefCell<LatencyRecorder>,
    current_command: Cell<&'static str>,
    write_lock: Mutex<()>,
    event_tx: Option<mpsc::Sender<CoreEvent>>,
    highlighter: Highlighter,
    theme_mode: ThemeMode,
    palettes: ThemePalettes,
    search_runtime: SearchRuntime,
}

impl Document {
    /// Read from disk, build the buffer, detect read-only state and start watching.
    pub fn open_file(path: impl Into<PathBuf>) -> Result<(Self, Vec<CoreEvent>), FileIoError> {
        Self::open_file_with_theme(path, load_theme_mode())
    }

    /// Same construction path as [`Self::open_file`], with an injected startup
    /// theme mode (used by `#[cfg(test)]` helpers).
    fn open_file_with_theme(
        path: impl Into<PathBuf>,
        theme_mode: ThemeMode,
    ) -> Result<(Self, Vec<CoreEvent>), FileIoError> {
        let path = path.into();
        let metadata = fs::metadata(&path).map_err(|err| {
            FileIoError::from_io(
                &path,
                IoStage::Metadata,
                io_error_code(&err),
                "failed to read file metadata",
                err,
            )
        })?;
        let bytes = fs::read(&path).map_err(|err| {
            FileIoError::from_io(
                &path,
                IoStage::Read,
                io_error_code(&err),
                "failed to read file",
                err,
            )
        })?;
        let mut fingerprint = FileFingerprint::from_bytes(&bytes);
        fingerprint.modified = metadata.modified().ok();
        let mut buffer = TextBuffer::from_bytes(&path, &bytes)?;
        buffer.set_fingerprint(fingerprint.clone());
        let mut events = Vec::new();
        match ensure_writable(&path) {
            Ok(()) => {}
            Err(err)
                if err.code() == IoErrorCode::ReadOnly
                    || err.code() == IoErrorCode::FileLocked
                    || err.code() == IoErrorCode::PermissionDenied =>
            {
                buffer.set_readonly(true);
                events.push(err.to_event());
            }
            Err(err) => return Err(err),
        }
        let mut detector = ExternalChangeDetector::new(&path, fingerprint);
        let _ = detector.start_watching();
        events.push(CoreEvent::FileLoaded {
            path: path.clone(),
            has_bom: buffer.has_bom(),
            line_count: buffer.len_lines(),
            is_readonly: buffer.is_readonly(),
            dominant_line_ending: buffer.line_ending_map().dominant(),
        });
        let palettes = ThemePalettes::builtin_set();
        events.push(CoreEvent::ThemeChanged {
            theme: theme_mode,
            palette: palettes.for_mode(theme_mode),
        });
        let policy = LargeFilePolicy::default();
        if policy.mode(bytes.len()) == LargeFileMode::Degraded {
            events.push(CoreEvent::LargeFileModeChanged {
                mode: LargeFileMode::Degraded,
                policy,
                reason: format!(
                    "file size {} bytes >= threshold {} bytes",
                    bytes.len(),
                    policy.threshold_bytes
                ),
            });
        }
        let mut editor = EditController::new();
        editor.reset_for_reload_with_policy(&buffer, policy, bytes.len())?;
        // The highlight engine gets its language from the file type. An
        // unknown file type simply has no highlight at all.
        let mut highlighter = Highlighter::new();
        // The threshold of the highlight degradation is the threshold of the
        // existing large file policy: it is injected here, so that the
        // highlight module never holds a second threshold of its own.
        let highlight_policy = HighlightDegradePolicy::new(policy.threshold_bytes);
        highlighter.set_policy(highlight_policy);
        highlighter.set_language(LanguageRegistry::resolve(&path));
        // The tier of the highlight follows the size of the document: it is
        // the same decision the editor makes, with the same threshold and
        // the same number.
        let tier = highlight_policy.tier_for_size(bytes.len());
        let before = highlighter.effective_tier();
        highlighter.set_tier(tier);
        if highlighter.effective_tier() != before {
            events.push(highlight_tier_event(
                policy,
                highlighter.effective_tier(),
                format!(
                    "highlight degrade tier: {} (file size {} bytes >= threshold {} bytes)",
                    highlighter.effective_tier().as_str(),
                    bytes.len(),
                    policy.threshold_bytes
                ),
            ));
        }
        // A degraded document is never parsed as a whole: the full parse of a
        // 10MB file costs seconds and would block the opening path. The
        // viewport path answers the visible window instead.
        if highlighter.reparse_all(&buffer).is_err() {
            // The failure is stored inside the engine and is observable
            // through `Document::last_highlight_error()`; opening a document
            // never fails because its highlight could not be produced.
        }
        Ok((
            Self {
                buffer,
                editor,
                detector,
                policy,
                latency: RefCell::new(LatencyRecorder::new()),
                current_command: Cell::new("OpenFile"),
                write_lock: Mutex::new(()),
                event_tx: None,
                highlighter,
                theme_mode,
                palettes,
                search_runtime: SearchRuntime::default(),
            },
            events,
        ))
    }

    #[cfg(test)]
    pub(crate) fn open_file_with_initial_theme(
        path: impl Into<PathBuf>,
        theme: ThemeMode,
    ) -> Result<(Self, Vec<CoreEvent>), FileIoError> {
        Self::open_file_with_theme(path, theme)
    }

    /// Attach an optional event channel so error-path events also reach frontends.
    pub fn set_event_sender(&mut self, tx: mpsc::Sender<CoreEvent>) {
        self.event_tx = Some(tx);
    }

    pub fn with_event_sender(mut self, tx: mpsc::Sender<CoreEvent>) -> Self {
        self.event_tx = Some(tx);
        self
    }

    fn emit(&self, events: &[CoreEvent]) {
        if let Some(tx) = &self.event_tx {
            for event in events {
                let _ = tx.send(event.clone());
            }
        }
    }

    fn finish_ok(&self, events: Vec<CoreEvent>) -> Vec<CoreEvent> {
        let seq = self.latency.borrow().latest_pending_seq();
        if let Some(seq) = seq {
            let name = self.current_command.get();
            self.latency.borrow_mut().mark_command_completed(seq, name);
        }
        self.emit(&events);
        events
    }

    /// Guarantee error-path events reach both the returned error and the channel.
    fn finish_err(&self, err: FileIoError, events: Vec<CoreEvent>) -> FileIoError {
        let seq = self.latency.borrow().latest_pending_seq();
        if let Some(seq) = seq {
            self.latency.borrow_mut().mark_command_completed(seq, "Error");
        }
        if events.is_empty() {
            let event = err.to_event();
            self.emit(&[event.clone()]);
            err.with_events(vec![event])
        } else {
            self.emit(&events);
            err.with_events(events)
        }
    }

    /// Map a theme persistence failure onto the frozen `FileIoError` vocabulary
    /// (stage `Write`), so frontends observe `CoreEvent::IoError` without any
    /// protocol change. Sharing-violation errors mapping to `FileLocked` would
    /// otherwise produce `ReadOnlyWriteRejected` instead of `IoError`.
    fn theme_config_error_to_file_io(err: ThemeConfigError) -> FileIoError {
        let path = if err.path().as_os_str().is_empty() {
            crate::config::theme::config_path().unwrap_or_default()
        } else {
            err.path().to_path_buf()
        };
        match err {
            ThemeConfigError::Io { source, .. } => {
                let code = match io_error_code(&source) {
                    IoErrorCode::FileLocked => IoErrorCode::Io,
                    other => other,
                };
                FileIoError::from_io(
                    path,
                    IoStage::Write,
                    code,
                    "failed to persist theme preference",
                    source,
                )
            }
            other => FileIoError::new(
                path,
                IoStage::Write,
                IoErrorCode::PermissionDenied,
                format!("failed to persist theme preference: {other}"),
            ),
        }
    }

    pub fn buffer(&self) -> &TextBuffer {
        &self.buffer
    }

    #[allow(dead_code)]
    pub(crate) fn buffer_mut(&mut self) -> &mut TextBuffer {
        &mut self.buffer
    }

    pub fn editor(&self) -> &EditController {
        &self.editor
    }

    /// Read-only view of the current fold ranges.
    pub fn folding(&self) -> &FoldingController {
        self.editor.folding()
    }

    pub fn policy(&self) -> LargeFilePolicy {
        self.policy
    }

    /// The active theme mode (initialized from the persisted theme preference,
    /// falling back to `Light`).
    pub fn theme_mode(&self) -> ThemeMode {
        self.theme_mode
    }

    /// The light/dark palette pair used by this document.
    pub fn palettes(&self) -> &ThemePalettes {
        &self.palettes
    }

    /// The palette of the currently active theme mode.
    pub fn active_palette(&self) -> ThemePalette {
        self.palettes.for_mode(self.theme_mode)
    }

    pub fn large_file_mode(&self) -> LargeFileMode {
        self.policy.mode(self.buffer.len_bytes())
    }

    /// Start a latency measurement window before `execute(command)`.
    pub fn begin_input(&mut self, origin: InputOrigin) -> u64 {
        let seq = self.latency.borrow_mut().begin_input(origin);
        let degraded = self.large_file_mode() == LargeFileMode::Degraded;
        self.latency.borrow_mut().mark_degraded(seq, degraded);
        seq
    }

    pub fn latency_stats(&self, origin_filter: Option<InputOrigin>) -> LatencyStats {
        self.latency.borrow().stats(origin_filter)
    }

    pub fn is_cold_start(&self) -> bool {
        self.latency.borrow().is_cold_start()
    }

    #[cfg(test)]
    pub(crate) fn drain_latency_samples_for_test(
        &mut self,
    ) -> Vec<crate::perf::LatencySample> {
        self.latency.borrow_mut().drain_samples()
    }

    /// Bounded idle-frame work (never called from `execute` or `save_file`).
    ///
    /// The highlight engine is driven from the same idle step: the syntax
    /// tree is refreshed and the spans of the affected lines are recomputed
    /// here and **not** in the input path.
    pub fn run_idle_step(&mut self) -> Result<usize, FileIoError> {
        let editor_work = self.editor.run_idle_step(&self.buffer);
        let before = self.highlighter.effective_tier();
        let highlight_work = self.highlighter.run_idle_step(&self.buffer);
        let after = self.highlighter.effective_tier();
        if after != before {
            // The idle step does not return an event stream: the event goes
            // through the existing channel of the document, exactly like the
            // events of the error path.
            let event = highlight_tier_event(self.policy, after, self.highlight_escalation_reason());
            self.emit(&[event]);
        }
        Ok(editor_work + highlight_work)
    }

    /// The complete highlight snapshot of the document (`None` = no
    /// highlight: unknown file type or not parsed yet).
    pub fn highlight_snapshot(&self) -> Option<HighlightSnapshot> {
        self.highlighter.snapshot()
    }

    /// The highlight spans of a line window (for the viewport pull).
    pub fn highlight_spans_in_lines(&self, first_line: usize, line_count: usize) -> Vec<HighlightSpan> {
        self.highlighter.spans_in_lines(first_line, line_count)
    }

    /// Take the highlight changes accumulated since the last call.
    pub fn take_highlight_delta(&mut self) -> Option<HighlightDelta> {
        self.highlighter.take_delta()
    }

    /// Whether the highlight of the document is outdated.
    pub fn is_highlight_stale(&self) -> bool {
        self.highlighter.is_stale()
    }

    /// The **effective** tier of the highlight degradation.
    ///
    /// The value is the one the engine acts on: the more conservative of the
    /// automatic tier and of the user override.
    pub fn highlight_degrade_tier(&self) -> HighlightDegradeTier {
        self.highlighter.effective_tier()
    }

    /// The **automatic** tier of the highlight degradation.
    ///
    /// The value is driven by the budget and by the parse time; it only
    /// moves into the more conservative direction inside a session.
    pub fn highlight_auto_tier(&self) -> HighlightDegradeTier {
        self.highlighter.auto_tier()
    }

    /// The **user** override of the highlight degradation (`None` = not
    /// overridden).
    pub fn highlight_user_tier(&self) -> Option<HighlightDegradeTier> {
        self.highlighter.user_tier()
    }

    /// The memory and the duration of the highlight.
    pub fn highlight_budget_report(&self) -> HighlightBudgetReport {
        let observation = self.highlighter.budget_observation();
        let highlight_total_bytes = self.highlighter.highlight_total_bytes();
        let budget_bytes = self.highlighter.policy().budget_bytes;
        HighlightBudgetReport {
            tier: self.highlighter.effective_tier(),
            auto_tier: self.highlighter.auto_tier(),
            user_tier: self.highlighter.user_tier(),
            document_bytes: self.buffer.len_bytes(),
            threshold_bytes: self.highlighter.policy().threshold_bytes,
            budget_bytes,
            text_snapshot_bytes: self.highlighter.text_snapshot_bytes(),
            tree_bytes: self.highlighter.tree_bytes(),
            span_bytes: self.highlighter.span_bytes(),
            query_bytes: self.highlighter.query_bytes(),
            live_parsers: observation.live_parsers,
            highlight_total_bytes,
            within_budget: highlight_total_bytes <= budget_bytes,
            last_full_parse_micros: self.highlighter.last_full_parse_micros(),
            last_viewport_parse_micros: self.highlighter.last_viewport_parse_micros(),
            escalations: self.highlighter.escalations(),
            per_language: self.highlighter.per_language_memory(),
        }
    }

    /// The memory of the core and of the highlight together (§6.1).
    pub fn highlight_and_core_memory_report(&self) -> HighlightMemoryReport {
        let core_total_bytes = self.memory_budget_report().total_core_estimate_bytes;
        let highlight_total_bytes = self.highlighter.highlight_total_bytes();
        let combined_total_bytes = core_total_bytes + highlight_total_bytes;
        HighlightMemoryReport {
            core_total_bytes,
            highlight_total_bytes,
            combined_total_bytes,
            budget_bytes: CORE_MEMORY_BUDGET_BYTES,
            within_budget: combined_total_bytes <= CORE_MEMORY_BUDGET_BYTES,
            degraded: self.large_file_mode() == LargeFileMode::Degraded,
        }
    }

    /// The last error of the highlight.
    ///
    /// The error of a parse is never swallowed: it stays observable here
    /// until it is cleared or until the next successful parse.
    pub fn last_highlight_error(&self) -> Option<&crate::highlight::HighlightError> {
        self.highlighter.last_error()
    }

    /// Inject one controlled failure into the next highlight operation, for
    /// tests only. The failure travels through the real error path of the
    /// engine and lands in `last_highlight_error()`.
    #[cfg(test)]
    pub(crate) fn inject_next_highlight_error_for_test(
        &mut self,
        err: crate::highlight::HighlightError,
    ) {
        self.highlighter.inject_next_error(err);
    }

    /// Explicitly clear the error of the highlight, for tests only.
    #[cfg(test)]
    pub(crate) fn clear_highlight_error_for_test(&mut self) {
        self.highlighter.clear_error();
    }

    /// Set the **user** override of the highlight degradation.
    ///
    /// The effective tier is the more conservative of the automatic tier and
    /// of the override: the user can never pull the engine back into a more
    /// aggressive tier than the budget allows — an automatic tier of
    /// `viewport` clamps a request for `normal` to `viewport`. "Switch the
    /// highlight on again" is the same call with `None`: the effective tier
    /// returns to the automatic tier (which is **not** necessarily the
    /// normal tier).
    ///
    /// The returned value carries the events of an **actual** change of the
    /// effective tier; a request that was clamped and changed nothing
    /// returns an empty vector.
    pub fn set_highlight_tier(&mut self, tier: Option<HighlightDegradeTier>) -> Vec<CoreEvent> {
        let before = self.highlighter.effective_tier();
        self.highlighter.set_user_tier(tier);
        let after = self.highlighter.effective_tier();
        if before == after {
            return Vec::new();
        }
        let reason = format!("highlight user override: {}", after.as_str());
        let mut events = vec![highlight_tier_event(self.policy, after, reason)];
        // A tier switch is a user-visible action: the highlight of the
        // document must come back immediately, without waiting for the next
        // viewport command. The disabled tier produces no highlight at all
        // and therefore triggers no parse.
        let auto_before = self.highlighter.auto_tier();
        match after {
            HighlightDegradeTier::Viewport => self.refresh_highlight_viewport(None),
            HighlightDegradeTier::Normal => {
                if self.highlighter.reparse_all(&self.buffer).is_err() {
                    // The failure is stored inside the engine and is
                    // observable through `last_highlight_error()`; a user
                    // switch never fails because the highlight could not be
                    // produced.
                }
            }
            HighlightDegradeTier::Disabled => {}
        }
        if self.highlighter.auto_tier() != auto_before
            && self.highlighter.effective_tier() != after
        {
            // The re-parse raised the automatic tier: report the resulting
            // effective tier with the budget reason so that the frontend is
            // not left with a stale view of the tier.
            events.push(highlight_tier_event(
                self.policy,
                self.highlighter.effective_tier(),
                self.highlight_escalation_reason(),
            ));
        }
        events
    }

    /// Remove the user override of the highlight degradation.
    ///
    /// The call is the same as `set_highlight_tier(None)`: the effective
    /// tier returns to the automatic tier.
    pub fn clear_highlight_tier_override(&mut self) -> Vec<CoreEvent> {
        self.set_highlight_tier(None)
    }

    /// Build a bounded viewport slice without allocating a full-buffer String.
    pub fn viewport_slice(
        &self,
        first_visible_line: usize,
        visible_lines: usize,
    ) -> Result<ViewportSlice, FileIoError> {
        let window = self.policy.window(first_visible_line, self.buffer.len_lines());
        let _ = visible_lines;
        Ok(crate::edit::large_file::build_viewport_slice(
            self.buffer.rope(),
            self.buffer.line_ending_map(),
            self.editor.folding().ranges(),
            window,
            self.policy.viewport_max_bytes,
            self.policy.max_active_fold_ranges,
            self.large_file_mode() == LargeFileMode::Degraded,
        )?)
    }

    /// §6.1 memory budget observability for the Rust core.
    pub fn memory_budget_report(&self) -> MemoryBudgetReport {
        let rope_bytes = self.buffer.len_bytes();
        let line_ending_bytes = self.buffer.line_ending_map().estimate_bytes();
        let lex_bytes = self.editor.lex().estimate_bytes();
        let folding_bytes = self.editor.folding().estimate_bytes();
        let undo_bytes = self.editor.undo_stack().memory_bytes();
        let latency_bytes = self.latency.borrow().estimate_bytes();
        MemoryBudgetReport {
            rope_bytes,
            line_ending_bytes,
            lex_bytes,
            folding_bytes,
            undo_bytes,
            latency_bytes,
            total_core_estimate_bytes: rope_bytes
                + line_ending_bytes
                + lex_bytes
                + folding_bytes
                + undo_bytes
                + latency_bytes,
            degraded: self.large_file_mode() == LargeFileMode::Degraded,
        }
    }

    /// Read-only bracket match query at a byte offset.
    pub fn bracket_match_at(&self, offset: usize) -> Result<Option<BracketMatch>, FileIoError> {
        let scan_limit_bytes = if self.large_file_mode() == LargeFileMode::Degraded {
            self.policy.bracket_scan_limit_bytes
        } else {
            crate::edit::DEFAULT_SCAN_LIMIT_BYTES
        };
        BracketMatcher {
            scan_limit_bytes,
        }
        .match_at(&self.buffer, self.editor.lex(), offset)
    }

    /// Ensure the degraded lex/folding window covers the primary cursor line.
    fn ensure_viewport_at_cursor(&mut self) {
        if self.large_file_mode() != LargeFileMode::Degraded {
            return;
        }
        let head = self.editor.selection().primary().head;
        let line = self.buffer.rope().byte_to_line(head);
        let viewport = self.editor.viewport();
        if !viewport.contains(&line) {
            let _ = self
                .editor
                .set_viewport(&self.buffer, line, self.policy.viewport_lines);
        }
    }

    /// Read-only find query (also available on read-only documents).
    pub fn find_all(&self, options: &FindOptions) -> Result<FindResult, FileIoError> {
        FindReplaceEngine::find_all_in_range(&self.buffer, options, self.assist_domain(options))
    }

    fn assist_domain(&self, options: &FindOptions) -> Option<Range<usize>> {
        if options.selection_only {
            Some(self.editor.selection().primary().range())
        } else {
            None
        }
    }

    fn folding_changed(&self) -> Vec<CoreEvent> {
        vec![CoreEvent::FoldingChanged {
            ranges: self.editor.folding().ranges().to_vec(),
        }]
    }

    pub fn detector(&self) -> &ExternalChangeDetector {
        &self.detector
    }

    pub fn apply_edit(&mut self, edit: TextEdit) -> Result<Vec<CoreEvent>, FileIoError> {
        let result = match self
            .editor
            .apply_single(&mut self.buffer, edit, EditOrigin::Typing, None)
        {
            Ok(events) => Ok(self.finish_ok(events)),
            Err(err) => Err(self.finish_err(err, Vec::new())),
        };
        if let Ok(events) = &result {
            self.note_highlight_changes(events);
        }
        result
    }

    pub fn apply_edits(&mut self, edits: Vec<TextEdit>) -> Result<Vec<CoreEvent>, FileIoError> {
        let result = match self
            .editor
            .apply_batch(&mut self.buffer, edits, EditOrigin::Batch)
        {
            Ok(events) => Ok(self.finish_ok(events)),
            Err(err) => Err(self.finish_err(err, Vec::new())),
        };
        if let Ok(events) = &result {
            self.note_highlight_changes(events);
        }
        result
    }

    pub fn insert_newline(&mut self, offset: usize) -> Result<Vec<CoreEvent>, FileIoError> {
        let result = match self.editor.insert_newline(&mut self.buffer, offset) {
            Ok(events) => Ok(self.finish_ok(events)),
            Err(err) => Err(self.finish_err(err, Vec::new())),
        };
        if let Ok(events) = &result {
            self.note_highlight_changes(events);
        }
        result
    }

    /// Forward the changed ranges of an event stream to the highlight engine.
    ///
    /// The invalidation happens beside the event stream: no event is added,
    /// removed or reordered. The signal itself is the existing
    /// `TextChanged` event, which already carries the affected ranges and a
    /// monotonically increasing revision.
    fn note_highlight_changes(&mut self, events: &[CoreEvent]) {
        let mut ranges: Vec<Range<usize>> = Vec::new();
        let mut revision: Option<u64> = None;
        for event in events {
            if let CoreEvent::TextChanged {
                ranges: changed,
                revision: changed_revision,
            } = event
            {
                ranges.extend(changed.iter().cloned());
                revision = Some(*changed_revision);
            }
        }
        if let Some(changed_revision) = revision {
            self.highlighter.invalidate(&ranges, changed_revision);
        }
    }

    /// Parse the visible window of a degraded document.
    ///
    /// The call is the viewport path of the highlight: it is the only place
    /// where the highlight of a large document is produced. It runs **only**
    /// when the effective tier is the viewport tier and the language is
    /// known: in the normal tier the whole document tree already covers the
    /// window, and the range path would drop that tree and force a full
    /// rebuild on the next idle step.
    ///
    /// `window` is an explicit line window when the caller queries a slice
    /// that is different from the editor's viewport, and `None` when the
    /// editor's own viewport should be used.
    fn refresh_highlight_viewport(&mut self, window: Option<Range<usize>>) {
        if self.highlighter.effective_tier() != HighlightDegradeTier::Viewport {
            return;
        }
        if self.highlighter.language().is_none() {
            return;
        }
        let window = window.unwrap_or_else(|| self.editor.viewport());
        let total_lines = self.buffer.len_lines();
        if window.is_empty() || total_lines == 0 {
            return;
        }
        let start_line = window.start.min(total_lines);
        let end_line = window.end.min(total_lines);
        let start_byte = self.buffer.rope().line_to_byte(start_line);
        let end_byte = self.buffer.rope().line_to_byte(end_line);
        if end_byte <= start_byte {
            return;
        }
        if self
            .highlighter
            .reparse_range(&self.buffer, start_byte..end_byte)
            .is_err()
        {
            // The failure is stored inside the engine and is observable
            // through `Document::last_highlight_error()`.
        }
    }

    /// The reason of the last escalation of the automatic tier.
    ///
    /// The wording tells the two causes apart: the memory budget and the
    /// parse time. Both of them mention the highlight, so that the frontend
    /// can tell the degradation of the highlight from the degradation of the
    /// editor.
    fn highlight_escalation_reason(&self) -> String {
        let policy = self.highlighter.policy();
        match self.highlighter.last_escalation_observation() {
            Some(observation) if observation.highlight_bytes > policy.budget_bytes => format!(
                "highlight budget exceeded: {} bytes > {} bytes",
                observation.highlight_bytes, policy.budget_bytes
            ),
            Some(observation) => format!(
                "highlight parse budget exceeded: {} micros",
                observation.parse_micros
            ),
            None => "highlight degrade tier changed".to_string(),
        }
    }

    /// Poll parent-directory watcher; returns debounced external-change events.
    pub fn poll_external_changes(&mut self) -> Vec<CoreEvent> {
        let events = self.detector.poll_events();
        self.emit(&events);
        events
    }

    /// Atomic save with read-only and external-change verification.
    pub fn save_file(&mut self) -> Result<Vec<CoreEvent>, FileIoError> {
        let _guard = self.write_lock.lock().map_err(|_err| {
            self.finish_err(
                FileIoError::new(
                    self.buffer.path(),
                    IoStage::Write,
                    IoErrorCode::Io,
                    "save lock poisoned",
                ),
                Vec::new(),
            )
        })?;
        let mut events = self.detector.poll_events();
        match self.editor.flush_ime(&mut self.buffer) {
            Ok(flushed) => events.extend(flushed),
            Err(err) => return Err(self.finish_err(err, events)),
        }
        if self.buffer.is_readonly() {
            let err = FileIoError::read_only(
                self.buffer.path(),
                crate::io::ReadOnlyReason::BufferReadOnly,
            );
            events.push(err.to_event());
            return Err(self.finish_err(err, events));
        }
        if !self.buffer.is_dirty() {
            return Ok(self.finish_ok(events));
        }
        match write_atomic(self.buffer.path(), self.buffer.fingerprint(), |writer| {
            self.buffer.write_content_to(writer)
        }) {
            Ok(new_fingerprint) => {
                self.buffer.set_fingerprint(new_fingerprint.clone());
                self.buffer.set_dirty(false);
                self.detector.record_self_write(new_fingerprint.clone());
                events.push(CoreEvent::FileSaved {
                    path: self.buffer.path().to_path_buf(),
                    fingerprint: new_fingerprint,
                });
                Ok(self.finish_ok(events))
            }
            Err(err) if err.code() == IoErrorCode::ExternalChange => {
                let current = match FileFingerprint::from_file(self.buffer.path()) {
                    Ok(fp) => fp,
                    Err(read_err) => return Err(self.finish_err(read_err, events)),
                };
                let baseline = self.detector.baseline().clone();
                // Reuse an already-emitted watcher detection id so the id handed
                // to the frontend always matches `active_detection`.
                let detection_id = match self.detector.active_detection() {
                    Some(id) => id,
                    None => self.detector.raise_conflict(current.clone()),
                };
                if !events.iter().any(|e| {
                    matches!(
                        e,
                        CoreEvent::ExternalChangeDetected { detection_id: id, .. }
                            if *id == detection_id
                    )
                }) {
                    events.push(CoreEvent::ExternalChangeDetected {
                        path: self.buffer.path().to_path_buf(),
                        detection_id,
                        baseline,
                        current,
                    });
                }
                Err(self.finish_err(err, events))
            }
            Err(err) => {
                events.push(err.to_event());
                Err(self.finish_err(err, events))
            }
        }
    }

    /// Discard in-memory edits and reload BOM, endings and content from disk.
    pub fn reload_file(&mut self) -> Result<Vec<CoreEvent>, FileIoError> {
        let path = self.buffer.path().to_path_buf();
        let (fresh, mut events) = match Self::open_file(path.clone()) {
            Ok(pair) => pair,
            Err(err) => return Err(self.finish_err(err, Vec::new())),
        };
        self.buffer = fresh.buffer;
        self.policy = fresh.policy;
        let raw_len = fs::metadata(&path)
            .map(|m| m.len() as usize)
            .unwrap_or(self.buffer.len_bytes());
        // The reloaded content is a new document: the highlight engine is
        // rebuilt from scratch. A degraded document is never parsed as a
        // whole — the full parse of a 10MB file costs seconds and would
        // block the reloading path. The degrade state is derived from the
        // same raw length as the editor policy, so both tiers agree.
        //
        // The reload is a **new session**: both the automatic tier and the
        // user override are decided again from the new size of the file, so
        // a document that became small may return to the normal tier. A
        // clamped override from the previous file must not stick: without
        // clearing it, a file that shrank below the threshold would stay in
        // the viewport tier with no highlight and no event.
        self.highlighter
            .set_language(LanguageRegistry::resolve(&path));
        let highlight_policy = HighlightDegradePolicy::new(self.policy.threshold_bytes);
        self.highlighter.set_policy(highlight_policy);
        let tier = highlight_policy.tier_for_size(raw_len);
        let before = self.highlighter.effective_tier();
        self.highlighter.set_user_tier(None);
        self.highlighter.reset_auto_tier(tier);
        if self.highlighter.effective_tier() != before {
            events.push(highlight_tier_event(
                self.policy,
                self.highlighter.effective_tier(),
                format!(
                    "highlight degrade tier: {} (file size {} bytes >= threshold {} bytes)",
                    self.highlighter.effective_tier().as_str(),
                    raw_len,
                    self.policy.threshold_bytes
                ),
            ));
        }
        if self.highlighter.reparse_all(&self.buffer).is_err() {
            // The failure is stored inside the engine and is observable
            // through `Document::last_highlight_error()`; reloading a
            // document never fails because its highlight could not be
            // produced.
        }
        self.editor
            .reset_for_reload_with_policy(&self.buffer, self.policy, raw_len)?;
        self.latency.borrow_mut().reset_for_open();
        let baseline = fresh.detector.baseline().clone();
        self.detector.acknowledge_reload(baseline);
        events.push(CoreEvent::FileLoaded {
            path,
            has_bom: self.buffer.has_bom(),
            line_count: self.buffer.len_lines(),
            is_readonly: self.buffer.is_readonly(),
            dominant_line_ending: self.buffer.line_ending_map().dominant(),
        });
        events.push(CoreEvent::ThemeChanged {
            theme: self.theme_mode,
            palette: self.palettes.for_mode(self.theme_mode),
        });
        Ok(self.finish_ok(events))
    }

    /// Resolve a pending external-change conflict by its detection id.
    pub fn resolve_external_change(
        &mut self,
        detection_id: u64,
        choice: ExternalChangeChoice,
    ) -> Result<Vec<CoreEvent>, FileIoError> {
        match self.detector.active_detection() {
            Some(active) if active == detection_id => {}
            _ => {
                let err = FileIoError::new(
                    self.buffer.path(),
                    IoStage::ExternalChange,
                    IoErrorCode::ExternalChange,
                    format!("unknown or already resolved detection_id {detection_id}"),
                );
                return Err(self.finish_err(err, Vec::new()));
            }
        }
        match choice {
            ExternalChangeChoice::Reload => self.reload_file(),
            ExternalChangeChoice::KeepEditing => {
                let current = match self.detector.acknowledge_keep_editing() {
                    Ok(fp) => fp,
                    Err(err) => return Err(self.finish_err(err, Vec::new())),
                };
                self.buffer.set_fingerprint(current);
                Ok(Vec::new())
            }
        }
    }

    /// Execute a core command; the single entry point for all edits and selections.
    ///
    /// The returned events and their order are exactly the ones of the inner
    /// implementation; the highlight engine is notified **beside** the event
    /// stream.
    pub fn execute(&mut self, command: CoreCommand) -> Result<Vec<CoreEvent>, FileIoError> {
        let result = self.execute_inner(command);
        if let Ok(events) = &result {
            self.note_highlight_changes(events);
        }
        result
    }

    /// The implementation of [`Document::execute`].
    fn execute_inner(&mut self, command: CoreCommand) -> Result<Vec<CoreEvent>, FileIoError> {
        self.current_command.set(Self::command_name(&command));
        match command {
            // —— sub-1 ——
            CoreCommand::OpenFile { path } => {
                // `*self = doc` rebuilds the Document: carry the theme state
                // over so an earlier SetTheme is not silently reset to Light.
                let theme_mode = self.theme_mode;
                let palettes = self.palettes.clone();
                // The search snapshot cache survives the rebuild the same way
                // (Arc-shared); a command with a different root rebuilds, so
                // the carried cache can never serve stale content.
                let search_runtime = self.search_runtime.clone();
                let (mut doc, mut events) = match Self::open_file(path) {
                    Ok(pair) => pair,
                    Err(err) => return Err(self.finish_err(err, Vec::new())),
                };
                doc.theme_mode = theme_mode;
                doc.palettes = palettes;
                doc.search_runtime = search_runtime;
                // `open_file` emits a Light ThemeChanged; replace it with the
                // inherited theme right after FileLoaded.
                events.retain(|event| !matches!(event, CoreEvent::ThemeChanged { .. }));
                let after_loaded = events
                    .iter()
                    .position(|event| matches!(event, CoreEvent::FileLoaded { .. }))
                    .map(|pos| pos + 1)
                    .unwrap_or(events.len());
                events.insert(
                    after_loaded,
                    CoreEvent::ThemeChanged {
                        theme: doc.theme_mode,
                        palette: doc.palettes.for_mode(doc.theme_mode),
                    },
                );
                if let Some(tx) = self.event_tx.take() {
                    doc.set_event_sender(tx);
                }
                *self = doc;
                Ok(self.finish_ok(events))
            }
            CoreCommand::SaveFile => self.save_file(),
            CoreCommand::ReloadFile => self.reload_file(),
            CoreCommand::ResolveExternalChange {
                detection_id,
                choice,
            } => self.resolve_external_change(detection_id, choice),
            // —— sub-2: selection & multi-cursor ——
            CoreCommand::SetSelection { ranges } => {
                let mut events = match self.editor.flush_ime(&mut self.buffer) {
                    Ok(e) => e,
                    Err(err) => return Err(self.finish_err(err, Vec::new())),
                };
                match self.editor.set_selection(&self.buffer, ranges) {
                    Ok(mut e) => {
                        events.append(&mut e);
                        Ok(self.finish_ok(events))
                    }
                    Err(err) => Err(self.finish_err(err, events)),
                }
            }
            CoreCommand::AddCursor { offset } => {
                self.run_editor(|ed, buf| ed.add_cursor(buf, offset))
            }
            CoreCommand::RemoveCursor { index } => {
                self.run_editor(|ed, buf| ed.remove_cursor(buf, index))
            }
            CoreCommand::ClearSecondaryCursors => {
                self.run_editor(|ed, buf| ed.clear_secondary(buf))
            }
            CoreCommand::AlignCursors => self.run_editor(|ed, buf| ed.align_cursors(buf)),
            CoreCommand::SelectWord { offset } => {
                self.run_editor(|ed, buf| ed.select_word(buf, offset))
            }
            CoreCommand::SelectLine { offset } => {
                self.run_editor(|ed, buf| ed.select_line(buf, offset))
            }
            // —— sub-2: editing & undo ——
            CoreCommand::InsertText { text } => {
                if let Err(err) = self.check_editable() {
                    return Err(self.finish_err(err, Vec::new()));
                }
                self.ensure_viewport_at_cursor();
                let ranges = self
                    .editor
                    .selection()
                    .cursors()
                    .iter()
                    .map(|c| c.range())
                    .collect();
                self.apply_cursor_edits(ranges, text, EditOrigin::Typing, Some(MergeKey::Typing))
            }
            CoreCommand::DeleteSelection => {
                if let Err(err) = self.check_editable() {
                    return Err(self.finish_err(err, Vec::new()));
                }
                self.ensure_viewport_at_cursor();
                let ranges = self
                    .editor
                    .selection()
                    .cursors()
                    .iter()
                    .map(|c| c.range())
                    .collect();
                self.apply_cursor_edits(ranges, String::new(), EditOrigin::Typing, None)
            }
            CoreCommand::Backspace => {
                if let Err(err) = self.check_editable() {
                    return Err(self.finish_err(err, Vec::new()));
                }
                self.ensure_viewport_at_cursor();
                let ranges = self.grapheme_ranges(true);
                self.apply_cursor_edits(ranges, String::new(), EditOrigin::Typing, Some(MergeKey::Typing))
            }
            CoreCommand::DeleteForward => {
                if let Err(err) = self.check_editable() {
                    return Err(self.finish_err(err, Vec::new()));
                }
                self.ensure_viewport_at_cursor();
                let ranges = self.grapheme_ranges(false);
                self.apply_cursor_edits(ranges, String::new(), EditOrigin::Typing, Some(MergeKey::Typing))
            }
            CoreCommand::InsertNewline => {
                self.ensure_viewport_at_cursor();
                self.execute_insert_newline()
            }
            CoreCommand::Undo => {
                if let Err(err) = self.check_editable() {
                    return Err(self.finish_err(err, Vec::new()));
                }
                self.ensure_viewport_at_cursor();
                self.run_editor(|ed, buf| ed.undo(buf))
            }
            CoreCommand::Redo => {
                if let Err(err) = self.check_editable() {
                    return Err(self.finish_err(err, Vec::new()));
                }
                self.ensure_viewport_at_cursor();
                self.run_editor(|ed, buf| ed.redo(buf))
            }
            // —— sub-2: IME composition ——
            CoreCommand::CompositionStart { preedit_text } => {
                if let Err(err) = self.check_editable() {
                    return Err(self.finish_err(err, Vec::new()));
                }
                self.ensure_viewport_at_cursor();
                self.run_editor(|ed, buf| ed.composition_start(buf, preedit_text))
            }
            CoreCommand::CompositionUpdate { preedit_text } => {
                if let Err(err) = self.check_editable() {
                    return Err(self.finish_err(err, Vec::new()));
                }
                self.ensure_viewport_at_cursor();
                self.run_editor(|ed, buf| ed.composition_update(buf, preedit_text))
            }
            CoreCommand::CompositionCommit { final_text } => {
                if let Err(err) = self.check_editable() {
                    return Err(self.finish_err(err, Vec::new()));
                }
                self.ensure_viewport_at_cursor();
                self.run_editor(|ed, buf| ed.composition_commit(buf, final_text))
            }
            CoreCommand::CompositionCancel => {
                if let Err(err) = self.check_editable() {
                    return Err(self.finish_err(err, Vec::new()));
                }
                self.ensure_viewport_at_cursor();
                self.run_editor(|ed, buf| ed.composition_cancel(buf))
            }
            // —— sub-3: edit assists ——
            CoreCommand::ToggleFold { line } => {
                let changed = self.editor.folding_mut().toggle_at_line(line).is_some();
                Ok(self.finish_ok(if changed {
                    self.folding_changed()
                } else {
                    Vec::new()
                }))
            }
            CoreCommand::CollapseAllFolds => {
                self.editor.folding_mut().collapse_all();
                Ok(self.finish_ok(self.folding_changed()))
            }
            CoreCommand::ExpandAllFolds => {
                self.editor.folding_mut().expand_all();
                Ok(self.finish_ok(self.folding_changed()))
            }
            CoreCommand::Find { options } => match self.find_all(&options) {
                Ok(result) => Ok(self.finish_ok(vec![CoreEvent::FindResult {
                    options,
                    matches: result.matches,
                    total: result.total,
                    truncated: result.truncated,
                }])),
                Err(err) => Err(self.finish_err(err, Vec::new())),
            },
            CoreCommand::ReplaceNext {
                options,
                replacement,
                wrap_around,
            } => {
                if let Err(err) = self.check_editable() {
                    return Err(self.finish_err(err, Vec::new()));
                }
                self.ensure_viewport_at_cursor();
                let from_offset = self.editor.selection().primary().head;
                let edit = FindReplaceEngine::replace_next_edit_in_range(
                    &self.buffer,
                    &options,
                    &replacement,
                    from_offset,
                    wrap_around,
                    self.assist_domain(&options),
                );
                match edit {
                    Ok(Some(edit)) => self.run_editor(|ed, buf| {
                        ed.apply_single(buf, edit, EditOrigin::Assist, None)
                    }),
                    Ok(None) => Ok(Vec::new()),
                    Err(err) => Err(self.finish_err(err, Vec::new())),
                }
            }
            CoreCommand::ReplaceAll {
                options,
                replacement,
            } => {
                if let Err(err) = self.check_editable() {
                    return Err(self.finish_err(err, Vec::new()));
                }
                self.ensure_viewport_at_cursor();
                let edits = FindReplaceEngine::replace_all_edits_in_range(
                    &self.buffer,
                    &options,
                    &replacement,
                    self.assist_domain(&options),
                );
                match edits {
                    Ok(edits) if edits.is_empty() => Ok(Vec::new()),
                    Ok(edits) => {
                        self.run_editor(|ed, buf| ed.apply_batch(buf, edits, EditOrigin::Assist))
                    }
                    Err(err) => Err(self.finish_err(err, Vec::new())),
                }
            }
            CoreCommand::ClearFind => Ok(self.finish_ok(vec![CoreEvent::FindResult {
                options: FindOptions {
                    query: String::new(),
                    case_sensitive: false,
                    whole_word: false,
                    regex: false,
                    selection_only: false,
                },
                matches: Vec::new(),
                total: 0,
                truncated: false,
            }])),
            CoreCommand::IndentLines { direction } => {
                if let Err(err) = self.check_editable() {
                    return Err(self.finish_err(err, Vec::new()));
                }
                self.ensure_viewport_at_cursor();
                let sel = self.editor.selection().primary().range();
                let l0 = self.buffer.rope().byte_to_line(sel.start);
                let l1 = self
                    .buffer
                    .rope()
                    .byte_to_line(sel.end.saturating_sub(1).max(sel.start));
                let edits = IndentEngine::new().indent_lines_edits(
                    &self.buffer,
                    self.editor.lex(),
                    l0..l1 + 1,
                    direction,
                );
                match edits {
                    Ok(edits) if edits.is_empty() => Ok(Vec::new()),
                    Ok(edits) => {
                        self.run_editor(|ed, buf| ed.apply_batch(buf, edits, EditOrigin::Assist))
                    }
                    Err(err) => Err(self.finish_err(err, Vec::new())),
                }
            }
            CoreCommand::InsertClosingBracket { ch } => {
                self.ensure_viewport_at_cursor();
                self.execute_insert_closing_bracket(ch)
            }
            CoreCommand::QueryBracketMatch { offset } => {
                self.ensure_viewport_at_cursor();
                match self.bracket_match_at(offset) {
                    Ok(matched) => Ok(self.finish_ok(vec![CoreEvent::BracketMatchResult {
                        offset,
                        matched,
                    }])),
                    Err(err) => Err(self.finish_err(err, Vec::new())),
                }
            }
            CoreCommand::JumpToMatchingBracket => self.execute_jump_to_matching_bracket(),
            // —— sub-4: large-file viewport & latency diagnostics ——
            CoreCommand::SetViewport {
                first_visible_line,
                visible_lines,
            } => {
                if let Err(err) = self.editor.set_viewport(
                    &self.buffer,
                    first_visible_line,
                    visible_lines,
                ) {
                    return Err(self.finish_err(err, Vec::new()));
                }
                let mut events = Vec::new();
                let before = self.highlighter.effective_tier();
                self.refresh_highlight_viewport(None);
                let after = self.highlighter.effective_tier();
                if after != before {
                    events.push(highlight_tier_event(
                        self.policy,
                        after,
                        self.highlight_escalation_reason(),
                    ));
                }
                match self.viewport_slice(first_visible_line, visible_lines) {
                    Ok(slice) => {
                        events.push(CoreEvent::ViewportSliceReady {
                            first_line: slice.first_line,
                            last_line: slice.last_line,
                            folds: slice.folds,
                            truncated: slice.truncated,
                        });
                        Ok(self.finish_ok(events))
                    }
                    Err(err) => Err(self.finish_err(err, Vec::new())),
                }
            }
            CoreCommand::ReportRenderSubmitted {
                input_seq,
                timestamp_ns,
            } => {
                self.latency
                    .borrow_mut()
                    .mark_render_submitted(input_seq, timestamp_ns);
                Ok(Vec::new())
            }
            CoreCommand::QueryLatencyStats => {
                let cold_start = self.latency.borrow().is_cold_start();
                let stats = self.latency.borrow().stats(None);
                Ok(self.finish_ok(vec![CoreEvent::LatencyStatsReport {
                    stats,
                    cold_start,
                }]))
            }
            CoreCommand::QueryViewportSlice {
                first_visible_line,
                visible_lines,
            } => {
                let mut events = Vec::new();
                let before = self.highlighter.effective_tier();
                // The query carries its own line window: the highlight must
                // answer that window, not the editor's last viewport. The
                // editor's viewport itself is left untouched.
                let window = self
                    .policy
                    .window(first_visible_line, self.buffer.len_lines());
                self.refresh_highlight_viewport(Some(window));
                let after = self.highlighter.effective_tier();
                if after != before {
                    events.push(highlight_tier_event(
                        self.policy,
                        after,
                        self.highlight_escalation_reason(),
                    ));
                }
                match self.viewport_slice(first_visible_line, visible_lines) {
                    Ok(slice) => {
                        events.push(CoreEvent::ViewportSliceReady {
                            first_line: slice.first_line,
                            last_line: slice.last_line,
                            folds: slice.folds,
                            truncated: slice.truncated,
                        });
                        Ok(self.finish_ok(events))
                    }
                    Err(err) => Err(self.finish_err(err, Vec::new())),
                }
            }
            // —— sub-4a: theme slots and pull-based viewport highlight spans ——
            CoreCommand::QueryHighlightSpans {
                first_line,
                line_count,
            } => {
                let total_lines = self.buffer.len_lines();
                let first_line = first_line.min(total_lines);
                let requested_end_line = first_line.saturating_add(line_count).min(total_lines);
                let rope = self.buffer.rope();
                let start_byte = rope.line_to_byte(first_line);
                let max_end_byte = start_byte.saturating_add(self.policy.viewport_max_bytes);
                let mut last_line = first_line;
                let mut truncated = false;
                while last_line < requested_end_line {
                    let next_byte = rope.line_to_byte(last_line + 1);
                    if next_byte > max_end_byte {
                        truncated = true;
                        break;
                    }
                    last_line += 1;
                }
                let spans = self
                    .highlight_spans_in_lines(first_line, last_line - first_line)
                    .iter()
                    .map(|span| HighlightSpanWire {
                        start_byte: span.start_byte,
                        end_byte: span.end_byte,
                        slot: ThemeSlot::from_class(span.class),
                    })
                    .collect();
                Ok(self.finish_ok(vec![CoreEvent::HighlightSpansReady {
                    first_line,
                    last_line,
                    spans,
                    truncated,
                }]))
            }
            CoreCommand::SetTheme { theme } => {
                // Fail closed: persist first, only then switch the live mode and
                // emit ThemeChanged. Failures are observable via IoError.
                if let Err(err) = save_theme_mode(theme) {
                    return Err(self.finish_err(Self::theme_config_error_to_file_io(err), Vec::new()));
                }
                self.theme_mode = theme;
                Ok(self.finish_ok(vec![CoreEvent::ThemeChanged {
                    theme,
                    palette: self.palettes.for_mode(theme),
                }]))
            }
            CoreCommand::SetHighlightEnabled { enabled } => {
                let events = self.set_highlight_tier(if enabled {
                    None
                } else {
                    Some(HighlightDegradeTier::Disabled)
                });
                Ok(self.finish_ok(events))
            }
            // —— nav-01: Search Everywhere ——
            CoreCommand::SearchEverywhere { query, limit, root } => {
                Ok(self.execute_search_everywhere(query, limit, root))
            }
        }
    }

    fn command_name(command: &CoreCommand) -> &'static str {
        match command {
            CoreCommand::OpenFile { .. } => "OpenFile",
            CoreCommand::SaveFile => "SaveFile",
            CoreCommand::ReloadFile => "ReloadFile",
            CoreCommand::ResolveExternalChange { .. } => "ResolveExternalChange",
            CoreCommand::SetSelection { .. } => "SetSelection",
            CoreCommand::AddCursor { .. } => "AddCursor",
            CoreCommand::RemoveCursor { .. } => "RemoveCursor",
            CoreCommand::ClearSecondaryCursors => "ClearSecondaryCursors",
            CoreCommand::AlignCursors => "AlignCursors",
            CoreCommand::SelectWord { .. } => "SelectWord",
            CoreCommand::SelectLine { .. } => "SelectLine",
            CoreCommand::InsertText { .. } => "InsertText",
            CoreCommand::DeleteSelection => "DeleteSelection",
            CoreCommand::Backspace => "Backspace",
            CoreCommand::DeleteForward => "DeleteForward",
            CoreCommand::InsertNewline => "InsertNewline",
            CoreCommand::Undo => "Undo",
            CoreCommand::Redo => "Redo",
            CoreCommand::CompositionStart { .. } => "CompositionStart",
            CoreCommand::CompositionUpdate { .. } => "CompositionUpdate",
            CoreCommand::CompositionCommit { .. } => "CompositionCommit",
            CoreCommand::CompositionCancel => "CompositionCancel",
            CoreCommand::ToggleFold { .. } => "ToggleFold",
            CoreCommand::CollapseAllFolds => "CollapseAllFolds",
            CoreCommand::ExpandAllFolds => "ExpandAllFolds",
            CoreCommand::Find { .. } => "Find",
            CoreCommand::ReplaceNext { .. } => "ReplaceNext",
            CoreCommand::ReplaceAll { .. } => "ReplaceAll",
            CoreCommand::ClearFind => "ClearFind",
            CoreCommand::IndentLines { .. } => "IndentLines",
            CoreCommand::InsertClosingBracket { .. } => "InsertClosingBracket",
            CoreCommand::QueryBracketMatch { .. } => "QueryBracketMatch",
            CoreCommand::JumpToMatchingBracket => "JumpToMatchingBracket",
            CoreCommand::SetViewport { .. } => "SetViewport",
            CoreCommand::ReportRenderSubmitted { .. } => "ReportRenderSubmitted",
            CoreCommand::QueryLatencyStats => "QueryLatencyStats",
            CoreCommand::QueryViewportSlice { .. } => "QueryViewportSlice",
            CoreCommand::QueryHighlightSpans { .. } => "QueryHighlightSpans",
            CoreCommand::SetTheme { .. } => "SetTheme",
            CoreCommand::SetHighlightEnabled { .. } => "SetHighlightEnabled",
            CoreCommand::SearchEverywhere { .. } => "SearchEverywhere",
        }
    }

    /// Execute the NAV-01 Search Everywhere command.
    ///
    /// Thread semantics (design.md 定稿): the call always returns immediately.
    /// The root-less path (no workspace) answers synchronously with an empty
    /// result event — a deterministic path that never needs a thread. Every
    /// other path spawns one short-lived background thread for the blocking
    /// [`crate::search::SearchIndex::build`] and the pure in-memory query and
    /// delivers the results through the existing event channel, so neither the
    /// event loop nor typing is ever blocked. The snapshot cache is keyed by
    /// root (a command with a different root rebuilds; last write wins).
    ///
    /// The asynchronous path does not go through `finish_ok` (there is no
    /// pending seq to mark) — the same semantics as the existing
    /// `ReportRenderSubmitted` async delivery; the ED-01 latency vocabulary is
    /// untouched.
    fn execute_search_everywhere(
        &mut self,
        query: String,
        limit: u32,
        root: Option<PathBuf>,
    ) -> Vec<CoreEvent> {
        let Some(root) = root else {
            return self.finish_ok(vec![CoreEvent::SearchEverywhereResults {
                query,
                files: Vec::new(),
                symbols: Vec::new(),
                truncated: false,
            }]);
        };
        let event_tx = self.event_tx.clone();
        let runtime = self.search_runtime.state.clone();
        std::thread::spawn(move || {
            // Cache hit (same root) → query the existing snapshot; otherwise
            // build on this thread (blocking is fine here) and store it back
            // under the lock (last write wins).
            let cached = {
                let state = runtime.lock().expect("search runtime lock poisoned");
                match (&state.root, &state.index) {
                    (Some(cached_root), Some(index)) if cached_root == &root => {
                        Some(Arc::clone(index))
                    }
                    _ => None,
                }
            };
            let index = match cached {
                Some(index) => index,
                None => match crate::search::SearchIndex::build(&root) {
                    Ok(index) => {
                        let index = Arc::new(index);
                        let mut state = runtime.lock().expect("search runtime lock poisoned");
                        state.root = Some(root.clone());
                        state.index = Some(Arc::clone(&index));
                        index
                    }
                    // An invalid root is the only error surface of the search
                    // module: it yields an empty result event, never a panic
                    // or an `Err` return.
                    Err(_) => {
                        if let Some(tx) = &event_tx {
                            let _ = tx.send(CoreEvent::SearchEverywhereResults {
                                query,
                                files: Vec::new(),
                                symbols: Vec::new(),
                                truncated: false,
                            });
                        }
                        return;
                    }
                },
            };
            let results = index.query(&query, limit as usize);
            let event = CoreEvent::SearchEverywhereResults {
                query,
                files: results.files.iter().map(SearchFileHit::from).collect(),
                symbols: results.symbols.iter().map(SearchSymbolHit::from).collect(),
                truncated: results.truncated,
            };
            // No event channel attached → the results are naturally dropped.
            if let Some(tx) = &event_tx {
                let _ = tx.send(event);
            }
        });
        // Non-blocking: the command returns immediately; the results arrive
        // asynchronously through the event channel.
        Vec::new()
    }

    fn run_editor(
        &mut self,
        action: impl FnOnce(&mut EditController, &mut TextBuffer) -> Result<Vec<CoreEvent>, FileIoError>,
    ) -> Result<Vec<CoreEvent>, FileIoError> {
        match action(&mut self.editor, &mut self.buffer) {
            Ok(events) => Ok(self.finish_ok(events)),
            Err(err) => Err(self.finish_err(err, Vec::new())),
        }
    }

    fn check_editable(&self) -> Result<(), FileIoError> {
        if self.buffer.is_readonly() {
            return Err(FileIoError::read_only(
                self.buffer.path(),
                ReadOnlyReason::BufferReadOnly,
            ));
        }
        Ok(())
    }

    fn grapheme_ranges(&self, backward: bool) -> Vec<std::ops::Range<usize>> {
        self.editor
            .selection()
            .cursors()
            .iter()
            .map(|cursor| {
                if !cursor.is_empty() {
                    return cursor.range();
                }
                if backward {
                    step_grapheme_backward(&self.buffer, cursor.head)..cursor.head
                } else {
                    cursor.head..step_grapheme_forward(&self.buffer, cursor.head)
                }
            })
            .collect()
    }

    fn apply_cursor_edits(
        &mut self,
        ranges: Vec<std::ops::Range<usize>>,
        text: String,
        origin: EditOrigin,
        merge_key: Option<MergeKey>,
    ) -> Result<Vec<CoreEvent>, FileIoError> {
        let cursors = self.editor.selection().cursors().len();
        let mut edits: Vec<TextEdit> = ranges
            .into_iter()
            .map(|range| TextEdit {
                range,
                text: text.clone(),
            })
            .collect();
        edits.sort_by(|a, b| b.range.start.cmp(&a.range.start));
        if cursors > 1 {
            self.run_editor(|ed, buf| ed.apply_batch(buf, edits, EditOrigin::Batch))
        } else if let Some(edit) = edits.into_iter().next() {
            self.run_editor(|ed, buf| ed.apply_single(buf, edit, origin, merge_key))
        } else {
            Ok(Vec::new())
        }
    }

    fn execute_insert_closing_bracket(&mut self, ch: char) -> Result<Vec<CoreEvent>, FileIoError> {
        if let Err(err) = self.check_editable() {
            return Err(self.finish_err(err, Vec::new()));
        }
        let kind = match ch {
            ')' => Some(BracketKind::Paren),
            ']' => Some(BracketKind::Bracket),
            '}' => Some(BracketKind::Brace),
            _ => None,
        };
        let head = self.editor.selection().primary().head;
        let indent = match kind {
            Some(kind) => match IndentEngine::new().indent_for_closing_bracket(
                &self.buffer,
                self.editor.lex(),
                head,
                kind,
            ) {
                Ok(indent) => indent,
                Err(err) => return Err(self.finish_err(err, Vec::new())),
            },
            None => None,
        };
        if let Some(indent) = indent {
            let line = self.buffer.rope().byte_to_line(head);
            let line_start = self.buffer.rope().line_to_byte(line);
            let edit = TextEdit {
                range: line_start..head,
                text: format!("{indent}{ch}"),
            };
            self.run_editor(|ed, buf| ed.apply_single(buf, edit, EditOrigin::Assist, None))
        } else {
            let edit = TextEdit {
                range: head..head,
                text: ch.to_string(),
            };
            self.run_editor(|ed, buf| {
                ed.apply_single(buf, edit, EditOrigin::Typing, Some(MergeKey::Typing))
            })
        }
    }

    fn execute_jump_to_matching_bracket(&mut self) -> Result<Vec<CoreEvent>, FileIoError> {
        self.ensure_viewport_at_cursor();
        let head = self.editor.selection().primary().head;
        let matched = match self.bracket_match_at(head) {
            Ok(matched) => matched,
            Err(err) => return Err(self.finish_err(err, Vec::new())),
        };
        let Some(matched) = matched.filter(|m| m.status == crate::edit::BracketMatchStatus::Matched)
        else {
            return Ok(Vec::new());
        };
        let open_start = matched.open.map(|r| r.start);
        let close_start = matched.close.map(|r| r.start);
        let target = if head >= close_start.unwrap_or(usize::MAX) {
            open_start
        } else {
            close_start.or(open_start)
        };
        let Some(target) = target.filter(|t| *t != head) else {
            return Ok(Vec::new());
        };
        match self.editor.set_selection(&self.buffer, vec![target..target]) {
            Ok(events) => Ok(self.finish_ok(events)),
            Err(err) => Err(self.finish_err(err, Vec::new())),
        }
    }

    fn execute_insert_newline(&mut self) -> Result<Vec<CoreEvent>, FileIoError> {
        if let Err(err) = self.check_editable() {
            return Err(self.finish_err(err, Vec::new()));
        }
        let cursors = self.editor.selection().cursors().to_vec();
        let engine = IndentEngine::new();
        if cursors.len() > 1 {
            let mut edits = Vec::with_capacity(cursors.len());
            for cursor in &cursors {
                let line = self.buffer.rope().byte_to_line(cursor.range().start);
                let ending = self.buffer.line_ending_map().ending_for_new_line(line);
                let indent = match engine.indent_after_newline(
                    &self.buffer,
                    self.editor.lex(),
                    line,
                    cursor.range().start,
                ) {
                    Ok(indent) => indent,
                    Err(err) => return Err(self.finish_err(err, Vec::new())),
                };
                edits.push(TextEdit {
                    range: cursor.range(),
                    text: format!("{}{indent}", ending.as_str()),
                });
            }
            return self.run_editor(|ed, buf| ed.apply_batch(buf, edits, EditOrigin::Newline));
        }
        let range = cursors[0].range();
        let line = self.buffer.rope().byte_to_line(range.start);
        let ending = self.buffer.line_ending_map().ending_for_new_line(line);
        let indent = match engine.indent_after_newline(
            &self.buffer,
            self.editor.lex(),
            line,
            range.start,
        ) {
            Ok(indent) => indent,
            Err(err) => return Err(self.finish_err(err, Vec::new())),
        };
        let deleted_text = match self.buffer.slice_text(range.clone()) {
            Ok(text) => text,
            Err(err) => return Err(self.finish_err(err, Vec::new())),
        };
        let atomic = AtomicEdit {
            range,
            deleted_text,
            inserted_text: format!("{}{indent}", ending.as_str()),
            line_ending: Some(ending),
        };
        self.run_editor(|ed, buf| ed.apply_atomic(buf, atomic, EditOrigin::Newline, None))
    }
}

pub fn open_file(path: impl Into<PathBuf>) -> Result<(Document, Vec<CoreEvent>), FileIoError> {
    Document::open_file(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::ReadOnlyReason;
    use crate::test_support::{set_readonly, TestDir};
    use std::time::Instant;

    #[test]
    fn open_edit_save_preserves_bom_and_mixed_endings() {
        let dir = TestDir::new("doc-roundtrip");
        let path = dir.file("sample.cs");
        let original = b"\xEF\xBB\xBFline1\r\nline2\nline3\r\nline4";
        fs::write(&path, original).unwrap();

        let config_dir = TestDir::new("doc-theme-config-light");
        let (mut doc, events) = crate::config::theme::with_config_dir_override(
            config_dir.path.as_path(),
            || Document::open_file(&path).unwrap(),
        );
        let expected_theme = doc.theme_mode();
        assert_eq!(expected_theme, ThemeMode::Light);
        match &events[..] {
            [CoreEvent::FileLoaded {
                has_bom: true,
                is_readonly: false,
                ..
            }, CoreEvent::ThemeChanged { theme, .. }] => assert_eq!(*theme, expected_theme),
            _ => panic!("unexpected startup events: {events:?}"),
        }
        assert!(doc.buffer().has_bom());
        assert_eq!(doc.buffer().len_bytes(), "line1\r\nline2\nline3\r\nline4".len());

        doc.apply_edit(TextEdit {
            range: 7..12,
            text: "EDIT".into(),
        })
        .unwrap();
        let saved = doc.save_file().unwrap();
        assert!(saved.iter().any(|e| matches!(e, CoreEvent::FileSaved { .. })));

        let expected = b"\xEF\xBB\xBFline1\r\nEDIT\nline3\r\nline4";
        assert_eq!(fs::read(&path).unwrap(), expected);
        assert!(!doc.buffer().is_dirty());
        assert_eq!(dir.tmp_count(), 0);
    }

    #[test]
    fn readonly_file_blocks_edit_and_save() {
        let dir = TestDir::new("doc-ro");
        let path = dir.file("ro.cs");
        fs::write(&path, b"protected").unwrap();
        set_readonly(&path, true);

        let (mut doc, events) = Document::open_file(&path).unwrap();
        assert!(doc.buffer().is_readonly());
        assert!(events.iter().any(|e| matches!(
            e,
            CoreEvent::ReadOnlyWriteRejected {
                reason: ReadOnlyReason::Attribute,
                ..
            }
        )));
        let err = doc
            .apply_edit(TextEdit {
                range: 0..0,
                text: "x".into(),
            })
            .unwrap_err();
        assert_eq!(err.code(), IoErrorCode::ReadOnly);
        assert!(matches!(err.to_event(), CoreEvent::ReadOnlyWriteRejected { .. }));
        assert_eq!(doc.save_file().unwrap_err().code(), IoErrorCode::ReadOnly);
        assert_eq!(fs::read(&path).unwrap(), b"protected");
        assert_eq!(dir.tmp_count(), 0);
        set_readonly(&path, false);
    }

    #[test]
    fn dynamic_readonly_before_save_is_rejected() {
        let dir = TestDir::new("doc-ro-dynamic");
        let path = dir.file("dyn.cs");
        fs::write(&path, b"v1").unwrap();
        let (mut doc, _) = Document::open_file(&path).unwrap();
        doc.apply_edit(TextEdit {
            range: 1..1,
            text: "X".into(),
        })
        .unwrap();
        set_readonly(&path, true);
        let err = doc.save_file().unwrap_err();
        assert_eq!(err.code(), IoErrorCode::ReadOnly);
        assert!(matches!(err.to_event(), CoreEvent::ReadOnlyWriteRejected { .. }));
        assert_eq!(fs::read(&path).unwrap(), b"v1");
        assert_eq!(dir.tmp_count(), 0);
        set_readonly(&path, false);
    }

    #[test]
    fn external_change_keep_editing_and_reload() {
        let dir = TestDir::new("doc-conflict");
        let path = dir.file("conflict.cs");
        fs::write(&path, b"base\r\n").unwrap();
        let (mut doc, _) = Document::open_file(&path).unwrap();
        doc.apply_edit(TextEdit {
            range: 0..0,
            text: "MINE\n".into(),
        })
        .unwrap();

        fs::write(&path, b"EXTERNAL\r\n").unwrap();
        let err = doc.save_file().unwrap_err();
        assert_eq!(err.code(), IoErrorCode::ExternalChange);
        assert_eq!(fs::read(&path).unwrap(), b"EXTERNAL\r\n");
        let detection_id = err
            .events()
            .iter()
            .find_map(|e| match e {
                CoreEvent::ExternalChangeDetected { detection_id, .. } => Some(*detection_id),
                _ => None,
            })
            .expect("ExternalChangeDetected must be delivered with the error");
        assert_eq!(doc.detector().active_detection(), Some(detection_id));

        doc.resolve_external_change(detection_id, ExternalChangeChoice::KeepEditing)
            .unwrap();
        doc.save_file().unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"MINE\nbase\r\n");

        doc.apply_edit(TextEdit {
            range: 0..0,
            text: "LOCAL".into(),
        })
        .unwrap();
        fs::write(&path, b"\xEF\xBB\xBFEXTERNAL2\n").unwrap();
        let err2 = doc.save_file().unwrap_err();
        assert_eq!(err2.code(), IoErrorCode::ExternalChange);
        let detection_id2 = err2
            .events()
            .iter()
            .find_map(|e| match e {
                CoreEvent::ExternalChangeDetected { detection_id, .. } => Some(*detection_id),
                _ => None,
            })
            .expect("second conflict event must carry detection_id");
        assert_eq!(doc.detector().active_detection(), Some(detection_id2));
        doc.resolve_external_change(detection_id2, ExternalChangeChoice::Reload)
            .unwrap();
        assert!(doc.buffer().has_bom());
        assert_eq!(doc.buffer().slice_text(0..9).unwrap(), "EXTERNAL2");
        assert_eq!(doc.buffer().line_ending_map().get(0), Some(LineEnding::Lf));
        assert_eq!(dir.tmp_count(), 0);
    }

    #[test]
    fn ten_mb_mixed_endings_smoke() {
        let dir = TestDir::new("doc-10mb");
        let path = dir.file("large.cs");
        let line = "int value = 12345; // 混合换行保真测试\r\n";
        let mut content = String::with_capacity(10 * 1024 * 1024 + 1024);
        content.push('\u{feff}');
        while content.len() < 10 * 1024 * 1024 {
            content.push_str(line);
            content.push_str("next_line();\n");
        }
        fs::write(&path, content.as_bytes()).unwrap();

        let t0 = Instant::now();
        let (mut doc, _) = Document::open_file(&path).unwrap();
        let load_ms = t0.elapsed().as_millis();
        assert!(doc.buffer().has_bom());

        let offset = 5 * 1024 * 1024;
        let t1 = Instant::now();
        doc.apply_edit(TextEdit {
            range: offset..offset,
            text: "/*EDIT*/".into(),
        })
        .unwrap();
        let edit_ms = t1.elapsed().as_millis();

        let t2 = Instant::now();
        doc.save_file().unwrap();
        let save_ms = t2.elapsed().as_millis();
        eprintln!("10MB smoke: load={load_ms}ms edit={edit_ms}ms save={save_ms}ms");

        let mut expected = content.into_bytes();
        let disk_offset = offset + UTF8_BOM.len();
        expected.splice(disk_offset..disk_offset, b"/*EDIT*/".iter().copied());
        let actual = fs::read(&path).unwrap();
        assert_eq!(actual.len(), expected.len(), "10MB length mismatch");
        if actual != expected {
            let pos = actual
                .iter()
                .zip(expected.iter())
                .position(|(a, b)| a != b)
                .unwrap();
            panic!("10MB content mismatch at byte {pos}");
        }
        assert_eq!(dir.tmp_count(), 0);
    }

    #[test]
    fn conflict_event_reaches_channel_and_id_matches_active_detection() {
        let dir = TestDir::new("doc-conflict-tx");
        let path = dir.file("tx.cs");
        fs::write(&path, b"v1\r\n").unwrap();
        let (mut doc, _) = Document::open_file(&path).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        doc.set_event_sender(tx);
        doc.apply_edit(TextEdit {
            range: 0..0,
            text: "MINE\n".into(),
        })
        .unwrap();

        // Allow watcher to settle before external write, then wait for debounce.
        fs::write(&path, b"EXTERNAL\r\n").unwrap();
        let err = loop {
            let e = doc.save_file().unwrap_err();
            if e.code() == IoErrorCode::ExternalChange {
                break e;
            }
        };
        let err_id = err
            .events()
            .iter()
            .find_map(|e| match e {
                CoreEvent::ExternalChangeDetected { detection_id, .. } => Some(*detection_id),
                _ => None,
            })
            .expect("conflict event delivered via error");
        let channel_ids: Vec<u64> = rx
            .try_iter()
            .filter_map(|e| match e {
                CoreEvent::ExternalChangeDetected { detection_id, .. } => Some(detection_id),
                _ => None,
            })
            .collect();
        assert!(channel_ids.contains(&err_id), "channel must carry {err_id}");
        assert_eq!(doc.detector().active_detection(), Some(err_id));
        doc.resolve_external_change(err_id, ExternalChangeChoice::KeepEditing)
            .unwrap();
        doc.save_file().unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"MINE\nv1\r\n");
    }

    #[test]
    fn fingerprint_fast_path_hits_after_open() {
        let dir = TestDir::new("doc-fastpath");
        let path = dir.file("fast.cs");
        fs::write(&path, b"unchanged").unwrap();
        let (doc, _) = Document::open_file(&path).unwrap();
        assert!(doc.buffer().fingerprint().modified.is_some());
        assert!(doc.detector().check_unchanged().unwrap());
    }
}

#[cfg(test)]
mod assist_tests {
    use super::*;
    use crate::edit::{
        BracketMatchStatus, FindOptions, FoldKind, IndentDirection, LexTokenKind,
    };
    use crate::test_support::{set_readonly, TestDir};
    use std::sync::mpsc;
    use std::time::Instant;

    fn assist_doc(text: &str, tag: &str) -> (TestDir, std::path::PathBuf, Document) {
        let dir = TestDir::new(tag);
        let path = dir.file("assist.cs");
        fs::write(&path, text.as_bytes()).unwrap();
        let (doc, _) = Document::open_file(&path).unwrap();
        (dir, path, doc)
    }

    fn text_of(doc: &Document) -> String {
        doc.buffer().slice_text(0..doc.buffer().len_bytes()).unwrap()
    }

    fn find_opts(query: &str) -> FindOptions {
        FindOptions {
            query: query.into(),
            case_sensitive: true,
            whole_word: false,
            regex: false,
            selection_only: false,
        }
    }

    #[test]
    fn all_eleven_commands_and_error_event_double_delivery() {
        let text = "class C {\n  // #region R\n  int x = 1;\n  // #endregion\n}\n";
        let (_dir, _path, mut doc) = assist_doc(text, "assist-cmds");
        let (tx, rx) = mpsc::channel();
        doc.set_event_sender(tx);

        let open = text.find('{').unwrap();
        doc.execute(CoreCommand::QueryBracketMatch { offset: open + 1 }).unwrap();
        doc.execute(CoreCommand::JumpToMatchingBracket).unwrap();
        doc.execute(CoreCommand::ToggleFold { line: 0 }).unwrap();
        doc.execute(CoreCommand::CollapseAllFolds).unwrap();
        doc.execute(CoreCommand::ExpandAllFolds).unwrap();
        doc.execute(CoreCommand::Find { options: find_opts("int") }).unwrap();
        doc.execute(CoreCommand::ClearFind).unwrap();
        doc.execute(CoreCommand::ReplaceNext {
            options: find_opts("x"),
            replacement: "y".into(),
            wrap_around: true,
        }).unwrap();
        doc.execute(CoreCommand::ReplaceAll {
            options: find_opts("y"),
            replacement: "z".into(),
        }).unwrap();
        doc.execute(CoreCommand::IndentLines { direction: IndentDirection::In }).unwrap();
        doc.execute(CoreCommand::InsertClosingBracket { ch: '}' }).unwrap();

        let err = doc.execute(CoreCommand::Find {
            options: FindOptions {
                query: "[".into(),
                case_sensitive: true,
                whole_word: false,
                regex: true,
                selection_only: false,
            },
        }).unwrap_err();
        assert_eq!(err.code(), IoErrorCode::InvalidPattern);
        assert!(err.events().iter().any(|e| matches!(e, CoreEvent::IoError { code: IoErrorCode::InvalidPattern, .. })));
        let channel: Vec<CoreEvent> = rx.try_iter().collect();
        assert!(channel.iter().any(|e| matches!(e, CoreEvent::IoError { code: IoErrorCode::InvalidPattern, .. })));
        assert!(channel.iter().any(|e| matches!(e, CoreEvent::FoldingChanged { .. })));
        assert!(channel.iter().any(|e| matches!(e, CoreEvent::FindResult { .. })));
        assert!(channel.iter().any(|e| matches!(e, CoreEvent::BracketMatchResult { .. })));
        let revisions: Vec<u64> = channel.iter().filter_map(|e| match e {
            CoreEvent::TextChanged { revision, .. } => Some(*revision),
            _ => None,
        }).collect();
        assert!(revisions.windows(2).all(|w| w[0] < w[1]), "revision must be strictly increasing");
    }

    #[test]
    fn reload_and_external_change_clear_assist_state() {
        let text = "class C {\n  int x;\n}\n";
        let (dir, path, mut doc) = assist_doc(text, "assist-reload");
        doc.execute(CoreCommand::ToggleFold { line: 0 }).unwrap();
        assert!(!doc.folding().ranges().is_empty());
        assert!(!doc.folding().collapsed_anchors().is_empty());
        doc.execute(CoreCommand::CompositionStart { preedit_text: "中".into() }).unwrap();

        fs::write(&path, b"struct S {\n  int y;\n}\n").unwrap();
        doc.execute(CoreCommand::ReloadFile).unwrap();
        assert_eq!(doc.folding().ranges().len(), 1, "folding must match reloaded buffer");
        assert_eq!(doc.folding().ranges()[0].start_line, 0);
        assert_eq!(doc.folding().ranges()[0].end_line, 2);
        assert!(!doc.folding().ranges()[0].collapsed);
        assert!(doc.folding().collapsed_anchors().is_empty());
        assert_eq!(text_of(&doc), "struct S {\n  int y;\n}\n");
        assert!(doc.editor().lex().tokens_for_line(0).iter().any(|t| t.kind == LexTokenKind::Open(crate::edit::BracketKind::Brace)));

        doc.execute(CoreCommand::ToggleFold { line: 0 }).unwrap();
        doc.execute(CoreCommand::InsertText { text: "X".into() }).unwrap();
        fs::write(&path, b"enum E { A }\n").unwrap();
        let err = doc.save_file().unwrap_err();
        let id = err.events().iter().find_map(|e| match e {
            CoreEvent::ExternalChangeDetected { detection_id, .. } => Some(*detection_id),
            _ => None,
        }).unwrap();
        doc.execute(CoreCommand::ResolveExternalChange {
            detection_id: id,
            choice: ExternalChangeChoice::Reload,
        }).unwrap();
        assert!(doc.folding().ranges().is_empty());
        assert_eq!(text_of(&doc), "enum E { A }\n");
        assert_eq!(doc.editor().lex().language(), crate::edit::LexLanguage::CSharp);
        let _ = dir;
    }

    #[test]
    fn readonly_allows_view_assists_and_rejects_editing_assists() {
        let text = "class C {\n  int x;\n}\n";
        let (dir, path, _) = assist_doc(text, "assist-ro");
        set_readonly(&path, true);
        let (mut doc, _) = Document::open_file(&path).unwrap();
        let (tx, rx) = mpsc::channel();
        doc.set_event_sender(tx);
        doc.execute(CoreCommand::ToggleFold { line: 0 }).unwrap();
        doc.execute(CoreCommand::CollapseAllFolds).unwrap();
        doc.execute(CoreCommand::ExpandAllFolds).unwrap();
        doc.execute(CoreCommand::ClearFind).unwrap();
        doc.execute(CoreCommand::Find { options: find_opts("int") }).unwrap();
        let open = text.find('{').unwrap();
        doc.execute(CoreCommand::QueryBracketMatch { offset: open + 1 }).unwrap();
        assert!(matches!(doc.bracket_match_at(open + 1).unwrap().unwrap().status, BracketMatchStatus::Matched));
        doc.execute(CoreCommand::JumpToMatchingBracket).unwrap();

        for cmd in [
            CoreCommand::ReplaceAll { options: find_opts("int"), replacement: "long".into() },
            CoreCommand::ReplaceNext { options: find_opts("int"), replacement: "long".into(), wrap_around: true },
            CoreCommand::IndentLines { direction: IndentDirection::In },
            CoreCommand::InsertClosingBracket { ch: '}' },
        ] {
            let err = doc.execute(cmd).unwrap_err();
            assert_eq!(err.code(), IoErrorCode::ReadOnly);
            assert!(err.events().iter().any(|e| matches!(e, CoreEvent::ReadOnlyWriteRejected { .. })));
        }
        assert!(rx.try_iter().any(|e| matches!(e, CoreEvent::ReadOnlyWriteRejected { .. })));
        assert_eq!(fs::read(&path).unwrap(), text.as_bytes());
        set_readonly(&path, false);
        let _ = dir;
    }

    #[test]
    fn ten_mb_assists_smoke_bounded_and_byte_faithful() {
        let dir = TestDir::new("assist-10mb");
        let path = dir.file("large.cs");
        let block = "    void M12345() {\r\n        int value = 12345; // 中文，全角（测试）\n        value += 1;\r\n    }\n";
        let mut original = String::with_capacity(10 * 1024 * 1024 + 1024);
        original.push('\u{feff}');
        while original.len() < 10 * 1024 * 1024 {
            original.push_str(block);
        }
        let mut marked = original.clone();
        let mut pos = 0usize;
        for _ in 0..50 {
            pos = marked[pos..].find("value = 12345").map(|p| pos + p).unwrap();
            marked.replace_range(pos..pos + "value = 12345".len(), "value = SPECIAL50");
            pos += "value = SPECIAL50".len();
        }
        let expected_len = marked.len();
        fs::write(&path, marked.as_bytes()).unwrap();

        let t0 = Instant::now();
        let (mut doc, _) = Document::open_file(&path).unwrap();
        let open_ms = t0.elapsed().as_millis();
        assert!(doc.folding().ranges().iter().any(|r| r.kind == FoldKind::Brace));

        let t1 = Instant::now();
        let find_result = doc.execute(CoreCommand::Find {
            options: FindOptions {
                query: r"M\d+\(\)".into(),
                case_sensitive: true,
                whole_word: false,
                regex: true,
                selection_only: false,
            },
        }).unwrap();
        assert!(find_result.iter().any(|e| matches!(e, CoreEvent::FindResult { matches, total, .. }
            if matches.len() <= 10_000 && *total > 10_000)));
        let find_ms = t1.elapsed().as_millis();

        let t2 = Instant::now();
        let before_undo = doc.editor().undo_len();
        doc.execute(CoreCommand::ReplaceAll {
            options: FindOptions {
                query: "SPECIAL50".into(),
                case_sensitive: true,
                whole_word: true,
                regex: false,
                selection_only: false,
            },
            replacement: "67890".into(),
        }).unwrap();
        assert_eq!(doc.editor().undo_len(), before_undo + 1, "50 replacements = one undo unit");
        assert!(!text_of(&doc).contains("SPECIAL50"));
        doc.execute(CoreCommand::Undo).unwrap();
        assert_eq!(text_of(&doc), marked.strip_prefix('\u{feff}').unwrap());
        doc.execute(CoreCommand::Redo).unwrap();
        assert!(!text_of(&doc).contains("SPECIAL50"));
        doc.execute(CoreCommand::Undo).unwrap();
        doc.insert_newline(0).unwrap();
        doc.execute(CoreCommand::Undo).unwrap();
        let replace_ms = t2.elapsed().as_millis();

        doc.save_file().unwrap();
        assert_eq!(fs::read(&path).unwrap().len(), expected_len);
        assert_eq!(&fs::read(&path).unwrap()[..3], UTF8_BOM);
        assert_eq!(doc.buffer().line_ending_map().len(), doc.buffer().rope().len_lines());
        assert!(doc.editor().undo_stack().memory_bytes() <= 32 * 1024 * 1024);
        eprintln!(
            "10MB assists smoke: open={open_ms}ms find={find_ms}ms replace+undo+redo={replace_ms}ms lines={} folds={}",
            doc.buffer().len_lines(),
            doc.folding().ranges().len()
        );
    }

    #[test]
    fn document_startup_injected_dark_propagates_to_event_and_field() {
        let dir = TestDir::new("doc-theme-startup");
        let path = dir.file("sample.cs");
        fs::write(&path, "class C {}\n").unwrap();
        let (doc, events) = Document::open_file_with_initial_theme(&path, ThemeMode::Dark).unwrap();
        assert_eq!(doc.theme_mode(), ThemeMode::Dark);
        assert!(matches!(
            events
                .iter()
                .find(|e| matches!(e, CoreEvent::ThemeChanged { .. })),
            Some(CoreEvent::ThemeChanged {
                theme: ThemeMode::Dark,
                ..
            })
        ));
    }

    #[test]
    fn set_theme_persists_and_fails_closed() {
        use crate::config::theme::{
            load_theme_mode_from, with_config_dir_override, with_injected_failure, CONFIG_FILE_NAME,
        };
        let dir = TestDir::new("doc-set-theme");
        let source = dir.file("sample.cs");
        let config_dir = dir.file("config");
        fs::create_dir_all(&config_dir).unwrap();
        fs::write(&source, "class C {}\n").unwrap();
        let original = fs::read(&source).unwrap();

        with_config_dir_override(config_dir.as_path(), || {
            let (tx, rx) = mpsc::channel();
            let (mut doc, _) = Document::open_file(&source).unwrap();
            doc.set_event_sender(tx);
            assert_eq!(doc.theme_mode(), load_theme_mode_from(config_dir.as_path()));

            let events = doc
                .execute(CoreCommand::SetTheme {
                    theme: ThemeMode::Dark,
                })
                .unwrap();
            assert_eq!(doc.theme_mode(), ThemeMode::Dark);
            assert!(events.iter().any(|e| matches!(
                e,
                CoreEvent::ThemeChanged {
                    theme: ThemeMode::Dark,
                    ..
                }
            )));
            assert_eq!(load_theme_mode_from(config_dir.as_path()), ThemeMode::Dark);
            let config_file = config_dir.join(CONFIG_FILE_NAME);
            assert_eq!(
                fs::read(&config_file).unwrap(),
                b"{\"theme\":\"Dark\",\"version\":1}\n"
            );

            let before = fs::read(&config_file).unwrap();
            let _success_events: Vec<CoreEvent> = rx.try_iter().collect();
            with_injected_failure(Some("write"), || {
                let err = doc
                    .execute(CoreCommand::SetTheme {
                        theme: ThemeMode::Light,
                    })
                    .unwrap_err();
                assert_eq!(err.stage(), IoStage::Write);
                assert!(matches!(
                    err.events(),
                    [CoreEvent::IoError {
                        stage: IoStage::Write,
                        ..
                    }]
                ));
            });
            assert_eq!(doc.theme_mode(), ThemeMode::Dark);
            assert_eq!(fs::read(&config_file).unwrap(), before);
            let queued: Vec<CoreEvent> = rx.try_iter().collect();
            assert!(!queued
                .iter()
                .any(|e| matches!(e, CoreEvent::ThemeChanged { .. })));
            assert!(queued.iter().any(|e| matches!(
                e,
                CoreEvent::IoError {
                    stage: IoStage::Write,
                    ..
                }
            )));
            assert_eq!(fs::read(&source).unwrap(), original);
        });
    }
}

#[cfg(test)]
mod search_tests {
    use super::*;
    use crate::io::SearchSymbolKind;
    use crate::test_support::{write_file, TestDir};
    use std::time::Duration;

    /// Static fixture (test-infrastructure exception, same as the search
    /// module tests: the write happens in the test setup, never on the
    /// retrieval path).
    const NAV01_SAMPLE_CS: &str = "public class Alpha\n{\n    public void Run() { }\n}\n";

    fn nav01_workspace(tag: &str) -> TestDir {
        let dir = TestDir::new(tag);
        write_file(&dir.path.join("src/Alpha.cs"), NAV01_SAMPLE_CS);
        dir
    }

    fn expect_results(event: CoreEvent, tag: &str) -> CoreEvent {
        match event {
            CoreEvent::SearchEverywhereResults { .. } => event,
            other => panic!("{tag}: unexpected event: {other:?}"),
        }
    }

    /// SC-6 ①: no workspace (`root: None`) → the empty result event is
    /// answered synchronously (deterministic path, no thread).
    #[test]
    fn search_everywhere_without_root_answers_synchronously_with_empty_lanes() {
        let dir = TestDir::new("doc-nav01-noroot");
        let path = dir.file("doc.cs");
        fs::write(&path, b"class Doc {}").unwrap();
        let (tx, rx) = mpsc::channel();
        let mut doc = Document::open_file(&path).unwrap().0.with_event_sender(tx);

        let events = doc
            .execute(CoreCommand::SearchEverywhere {
                query: "Alpha".into(),
                limit: 10,
                root: None,
            })
            .unwrap();
        assert_eq!(events.len(), 1, "root-less path answers synchronously");
        match expect_results(events.into_iter().next().unwrap(), "root: None") {
            CoreEvent::SearchEverywhereResults {
                query,
                files,
                symbols,
                truncated,
            } => {
                assert_eq!(query, "Alpha");
                assert!(files.is_empty());
                assert!(symbols.is_empty());
                assert!(!truncated);
            }
            other => panic!("unexpected event: {other:?}"),
        }
        assert!(
            rx.try_recv().is_ok(),
            "the synchronous event must also reach the channel"
        );
    }

    /// SC-6 ②: a real workspace → `execute` returns immediately (empty list,
    /// non-blocking assertion) and the results arrive through the event
    /// channel with the query echoed and both lanes populated.
    #[test]
    fn search_everywhere_runs_in_background_and_replies_via_event_tx() {
        let dir = nav01_workspace("doc-nav01-bg");
        let doc_path = dir.file("doc.cs");
        fs::write(&doc_path, b"class Doc {}").unwrap();
        let (tx, rx) = mpsc::channel();
        let mut doc = Document::open_file(&doc_path).unwrap().0.with_event_sender(tx);

        let events = doc
            .execute(CoreCommand::SearchEverywhere {
                query: "Alpha".into(),
                limit: 10,
                root: Some(dir.path.clone()),
            })
            .unwrap();
        assert!(
            events.is_empty(),
            "execute must return immediately without blocking: {events:?}"
        );
        let event = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("results event within the timeout");
        match expect_results(event, "background") {
            CoreEvent::SearchEverywhereResults {
                query,
                files,
                symbols,
                truncated,
            } => {
                assert_eq!(query, "Alpha", "the query must be echoed verbatim");
                assert!(
                    files
                        .iter()
                        .any(|hit| hit.relative_path == "src/Alpha.cs"),
                    "the fixture file must be hit: {files:?}"
                );
                assert!(
                    symbols
                        .iter()
                        .any(|hit| hit.name == "Alpha"
                            && hit.kind == SearchSymbolKind::Class),
                    "the fixture symbol must be hit: {symbols:?}"
                );
                assert!(!truncated);
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }

    /// SC-6 ③: the second query on the same root reuses the cached snapshot
    /// (identical results); a different root rebuilds its own snapshot.
    #[test]
    fn search_everywhere_reuses_the_snapshot_per_root_and_rebuilds_on_change() {
        let dir = nav01_workspace("doc-nav01-cache");
        write_file(&dir.path.join("other/Beta.cs"), "public class Beta { }\n");
        let doc_path = dir.file("doc.cs");
        fs::write(&doc_path, b"class Doc {}").unwrap();
        let (tx, rx) = mpsc::channel();
        let mut doc = Document::open_file(&doc_path).unwrap().0.with_event_sender(tx);

        let run = |doc: &mut Document,
                   rx: &mpsc::Receiver<CoreEvent>,
                   query: &'static str,
                   root: PathBuf|
         -> CoreEvent {
            let events = doc
                .execute(CoreCommand::SearchEverywhere {
                    query: query.into(),
                    limit: 10,
                    root: Some(root),
                })
                .unwrap();
            assert!(events.is_empty(), "background path returns immediately");
            expect_results(
                rx.recv_timeout(Duration::from_secs(5))
                    .expect("results event"),
                "cached run",
            )
        };

        let first = run(
            &mut doc,
            &rx,
            "Alpha",
            dir.path.clone(),
        );
        let second = run(&mut doc, &rx, "Alpha", dir.path.clone());
        assert_eq!(
            first, second,
            "the cached snapshot must yield identical results"
        );

        // A different root must rebuild: root2 only knows its own file set.
        let dir2 = TestDir::new("doc-nav01-cache-root2");
        write_file(&dir2.path.join("Gamma.cs"), "public class Gamma { }\n");
        let event = run(&mut doc, &rx, "Gamma", dir2.path.clone());
        match event {
            CoreEvent::SearchEverywhereResults { files, symbols, .. } => {
                assert!(
                    symbols.iter().any(|hit| hit.name == "Gamma"),
                    "the rebuilt root2 snapshot must hit Gamma: {symbols:?}"
                );
                assert!(
                    !files.iter().any(|hit| hit.relative_path == "src/Alpha.cs"),
                    "root2 must not serve root1's files: {files:?}"
                );
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }

    /// SC-6 ④: an invalid root → an empty result event arrives (no panic,
    /// no `Err` return).
    #[test]
    fn search_everywhere_with_an_invalid_root_yields_empty_results() {
        let dir = TestDir::new("doc-nav01-invalid");
        let doc_path = dir.file("doc.cs");
        fs::write(&doc_path, b"class Doc {}").unwrap();
        let (tx, rx) = mpsc::channel();
        let mut doc = Document::open_file(&doc_path).unwrap().0.with_event_sender(tx);
        let missing = std::env::temp_dir().join("shimotsuki-doc-nav01-missing-root");

        let events = doc
            .execute(CoreCommand::SearchEverywhere {
                query: "Alpha".into(),
                limit: 10,
                root: Some(missing),
            })
            .unwrap();
        assert!(events.is_empty(), "background path returns immediately");
        let event = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("empty results event within the timeout");
        match expect_results(event, "invalid root") {
            CoreEvent::SearchEverywhereResults {
                query,
                files,
                symbols,
                truncated,
            } => {
                assert_eq!(query, "Alpha");
                assert!(files.is_empty());
                assert!(symbols.is_empty());
                assert!(!truncated);
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }
}
