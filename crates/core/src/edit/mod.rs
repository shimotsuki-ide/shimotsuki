//! Core editing controller: the single owner of undo, selection and IME state.

pub mod bracket_match;
pub mod command;
pub mod find_replace;
pub mod folding;
pub mod ime_transaction;
pub mod indent;
pub mod large_file;
pub mod lex;
pub mod multi_cursor;
pub mod undo_stack;

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use crate::buffer::{TextBuffer, TextEdit};
use crate::io::{CoreEvent, FileIoError, IoErrorCode, IoStage};

pub use bracket_match::{BracketMatch, BracketMatchStatus, BracketMatcher, DEFAULT_SCAN_LIMIT_BYTES};
pub use command::{
    ApplyDirection, AtomicEdit, EditCommand, EditOrigin, EditPayload, MergeKey,
};
pub use find_replace::{FindMatch, FindOptions, FindReplaceEngine, FindResult, MAX_FIND_MATCHES};
pub use folding::{FoldKind, FoldRange, FoldingController};
pub use indent::{IndentConfig, IndentDirection, IndentEngine, IndentUnit};
pub use large_file::{
    MemoryBudgetReport, LargeFileMode, LargeFilePolicy, ViewportLine, ViewportSlice,
    LARGE_FILE_THRESHOLD_BYTES,
};
pub use lex::{
    detect_language, BracketKind, LexCheckpoint, LexLanguage, LexState, LexToken, LexTokenKind,
    LineLexCache,
};
pub use ime_transaction::{ImeOutcome, ImePhase, ImeTransaction};
pub use multi_cursor::{
    map_offset_after_edits, CursorRange, MultiCursorController, SelectionDirection, SelectionSet,
};
pub use undo_stack::{UndoOutcome, UndoStack};

use ime_transaction::invalid_ime_state;
use multi_cursor::validate_boundary;

/// Owns all mutable editing state; `Document` exposes only `editor()` for diagnostics.
#[derive(Debug)]
pub struct EditController {
    undo_stack: UndoStack,
    selection: SelectionSet,
    ime: Option<ImeTransaction>,
    revision: u64,
    lex: LineLexCache,
    folding: FoldingController,
    policy: LargeFilePolicy,
    lex_checkpoints: Vec<LexCheckpoint>,
    viewport: Range<usize>,
    degraded: bool,
    /// Lines whose checkpoint chain has been (re)verified against the current
    /// buffer; entries at/after an edit line are truncated until re-verified.
    checkpoints_scanned_to: usize,
}

impl Default for EditController {
    fn default() -> Self {
        Self::new()
    }
}

impl EditController {
    pub fn new() -> Self {
        Self {
            undo_stack: UndoStack::new(),
            selection: SelectionSet::single(0),
            ime: None,
            revision: 0,
            lex: LineLexCache::new(),
            folding: FoldingController::new(),
            policy: LargeFilePolicy::default(),
            lex_checkpoints: Vec::new(),
            viewport: 0..0,
            degraded: false,
            checkpoints_scanned_to: 0,
        }
    }

    pub fn lex(&self) -> &LineLexCache {
        &self.lex
    }

    pub fn folding(&self) -> &FoldingController {
        &self.folding
    }

    pub fn lex_checkpoints(&self) -> &[LexCheckpoint] {
        &self.lex_checkpoints
    }

    pub fn checkpoints_scanned_to(&self) -> usize {
        self.checkpoints_scanned_to
    }

    pub fn viewport(&self) -> Range<usize> {
        self.viewport.clone()
    }

    pub fn is_degraded(&self) -> bool {
        self.degraded
    }

    pub(crate) fn folding_mut(&mut self) -> &mut FoldingController {
        &mut self.folding
    }

    /// Refresh lexical and folding state after every buffer mutation.
    /// Emits a bounded `FoldingDelta` for small changes and a full
    /// `FoldingChanged` only for full synchronization.
    pub(crate) fn refresh_assists(
        &mut self,
        buffer: &TextBuffer,
        affected: Vec<Range<usize>>,
        atomics: &[AtomicEdit],
    ) -> Result<Vec<CoreEvent>, FileIoError> {
        let max_ranges = if self.degraded {
            self.policy.max_active_fold_ranges
        } else {
            usize::MAX
        };
        let max_delta = self.policy.max_fold_delta_ranges;
        let lex_changed = if self.degraded {
            // Content from the first affected line onward may have changed state or
            // shifted lines: checkpoint entries at/after it can no longer be trusted.
            let first_line = self.first_affected_line(buffer, &affected);
            LineLexCache::invalidate_checkpoints_from(
                &mut self.lex_checkpoints,
                &mut self.checkpoints_scanned_to,
                first_line,
            );
            let window = self.aligned_window(buffer, self.viewport.clone());
            self.lex.refresh_window(buffer, &affected, window, &self.lex_checkpoints)?
        } else {
            self.lex.refresh(buffer, &affected)?
        };
        self.folding.map_collapsed(atomics, buffer);
        let before = self.folding.ranges().to_vec();
        let changed = if self.degraded {
            let window = self.viewport.clone();
            self.folding.rebuild_window(
                buffer,
                &self.lex,
                &affected,
                window,
                self.policy.max_active_fold_ranges,
            )?
        } else {
            self.folding.rebuild(buffer, &self.lex, &affected)?
        };
        if changed || lex_changed || self.degraded {
            Ok(vec![Self::fold_delta(
                &before,
                self.folding.ranges(),
                max_ranges.min(max_delta),
            )])
        } else {
            Ok(Vec::new())
        }
    }

    fn first_affected_line(&self, buffer: &TextBuffer, affected: &[Range<usize>]) -> usize {
        let max_start = buffer.len_bytes();
        affected
            .iter()
            .map(|r| buffer.rope().byte_to_line(r.start.min(r.end).min(max_start)))
            .min()
            .unwrap_or(0)
    }

    /// Lexical cache window aligned to the checkpoint boundary before the view
    /// start, so the token scan can resume from an exact checkpoint state.
    fn aligned_window(&self, buffer: &TextBuffer, view: Range<usize>) -> Range<usize> {
        let total = buffer.len_lines();
        let target = view.start.min(total);
        let resume = self
            .lex_checkpoints
            .iter()
            .rev()
            .find(|cp| cp.line < target)
            .map_or(0, |cp| cp.line + 1);
        resume..view.end
    }

    fn fold_delta(old: &[FoldRange], new: &[FoldRange], max_ranges: usize) -> CoreEvent {
        let mut old_by_line: HashMap<usize, &FoldRange> = HashMap::with_capacity(old.len());
        for range in old {
            old_by_line.insert(range.start_line, range);
        }
        let mut new_lines: HashSet<usize> = HashSet::with_capacity(new.len());
        let mut changed = Vec::new();
        for range in new {
            new_lines.insert(range.start_line);
            if old_by_line.get(&range.start_line) != Some(&range) {
                changed.push(range.clone());
            }
        }
        let mut removed_start_lines: Vec<usize> = old
            .iter()
            .filter(|r| !new_lines.contains(&r.start_line))
            .map(|r| r.start_line)
            .collect();
        if changed.len() > max_ranges || removed_start_lines.len() > max_ranges {
            return CoreEvent::FoldingChanged {
                ranges: new.to_vec(),
            };
        }
        changed.truncate(max_ranges);
        removed_start_lines.truncate(max_ranges);
        CoreEvent::FoldingDelta {
            changed,
            removed_start_lines,
            full_sync: false,
        }
    }

    fn atomics_of(payload: &EditPayload) -> &[AtomicEdit] {
        match payload {
            EditPayload::Single(atomic) => std::slice::from_ref(atomic),
            EditPayload::Batch(atomics) => atomics.as_slice(),
        }
    }

    /// Build inverse edits mapping post-edit offsets back to pre-edit offsets.
    /// Used by `undo` to move folding `start_byte` anchors in reverse direction.
    fn inverse_atomics(atomics: &[AtomicEdit]) -> Vec<AtomicEdit> {
        atomics
            .iter()
            .map(|atomic| AtomicEdit {
                range: atomic.range.start..(atomic.range.start + atomic.inserted_text.len()),
                deleted_text: atomic.inserted_text.clone(),
                inserted_text: atomic.deleted_text.clone(),
                line_ending: atomic.line_ending,
            })
            .collect()
    }

    pub fn undo_stack(&self) -> &UndoStack {
        &self.undo_stack
    }

    pub fn selection(&self) -> &SelectionSet {
        &self.selection
    }

    pub fn ime_phase(&self) -> ImePhase {
        if self.ime.is_some() {
            ImePhase::Composing
        } else {
            ImePhase::Idle
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn undo_len(&self) -> usize {
        self.undo_stack.undo_len()
    }

    pub fn can_undo(&self) -> bool {
        self.undo_stack.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.undo_stack.can_redo()
    }

    fn undo_state_changed(&self) -> CoreEvent {
        CoreEvent::UndoStateChanged {
            can_undo: self.can_undo(),
            can_redo: self.can_redo(),
        }
    }

    fn selection_changed(&self) -> CoreEvent {
        CoreEvent::SelectionChanged {
            cursors: self.selection.cursors().to_vec(),
        }
    }

    fn text_changed(&self, ranges: Vec<Range<usize>>) -> CoreEvent {
        CoreEvent::TextChanged {
            ranges,
            revision: self.revision,
        }
    }

    /// Clear undo history, discard transient IME state and reset selection on reload.
    pub fn reset_for_reload(&mut self, buffer: &TextBuffer) -> Result<(), FileIoError> {
        self.reset_for_reload_with_policy(buffer, LargeFilePolicy::default(), buffer.len_bytes())
    }

    /// Reset all editing state with a large-file policy, creating only lexical
    /// checkpoints + initial viewport window in degraded mode.
    pub fn reset_for_reload_with_policy(
        &mut self,
        buffer: &TextBuffer,
        policy: LargeFilePolicy,
        raw_len_bytes: usize,
    ) -> Result<(), FileIoError> {
        let mode = policy.mode(raw_len_bytes);
        let (capacity, max_bytes, coalesce, max_cmd_bytes) = policy.undo_limits(mode);
        self.undo_stack = UndoStack::with_limits(capacity, max_bytes, max_cmd_bytes, coalesce);
        self.ime = None;
        self.selection = SelectionSet::single(buffer.len_bytes());
        self.policy = policy;
        self.degraded = mode == LargeFileMode::Degraded;
        self.lex_checkpoints.clear();
        self.folding.clear();
        if self.degraded {
            let view = self.policy.window(0, buffer.len_lines());
            self.viewport = view.clone();
            self.lex = LineLexCache::with_language(detect_language(buffer.path()));
            self.lex_checkpoints = self
                .lex
                .build_checkpoints(buffer, self.policy.checkpoint_stride);
            self.checkpoints_scanned_to = buffer.len_lines();
            let full = 0..buffer.len_bytes();
            self.lex
                .refresh_window(buffer, &[full], view.clone(), &self.lex_checkpoints)?;
            self.folding.rebuild_window(
                buffer,
                &self.lex,
                &[],
                view,
                self.policy.max_active_fold_ranges,
            )?;
        } else {
            self.viewport = 0..0;
            self.checkpoints_scanned_to = 0;
            self.lex.reset(buffer);
            // Populate fold ranges immediately on open/reload; no edit has occurred yet.
            self.folding.rebuild(buffer, &self.lex, &[])?;
        }
        Ok(())
    }

    /// Move the lexical/folding window to the visible area (O(window)).
    pub fn set_viewport(
        &mut self,
        buffer: &TextBuffer,
        first_visible_line: usize,
        visible_lines: usize,
    ) -> Result<(), FileIoError> {
        let _ = visible_lines;
        let view = self.policy.window(first_visible_line, buffer.len_lines());
        if self.degraded && view != self.viewport {
            // Catch up checkpoint entries into stale regions before the window moves,
            // so the token scan can resume from a checkpoint near the new view start.
            let target = view.start.min(buffer.len_lines());
            if target > self.checkpoints_scanned_to {
                LineLexCache::ensure_checkpoint_state(
                    buffer,
                    &mut self.lex_checkpoints,
                    &mut self.checkpoints_scanned_to,
                    self.policy.checkpoint_stride,
                    target,
                );
            }
            self.viewport = view.clone();
            let aligned = self.aligned_window(buffer, view.clone());
            let start = buffer.rope().line_to_byte(aligned.start.min(buffer.len_lines()));
            let end = buffer.rope().line_to_byte(aligned.end.min(buffer.len_lines()));
            let affected = vec![start..end];
            self.lex
                .refresh_window(buffer, &affected, aligned, &self.lex_checkpoints)?;
            self.folding.rebuild_window(
                buffer,
                &self.lex,
                &affected,
                view,
                self.policy.max_active_fold_ranges,
            )?;
        } else {
            self.viewport = view;
        }
        Ok(())
    }

    /// Bounded idle-frame work: advance checkpoint chain by at most `idle_chunk_lines`.
    pub fn run_idle_step(&mut self, buffer: &TextBuffer) -> usize {
        if !self.degraded {
            return 0;
        }
        LineLexCache::advance_checkpoints(
            buffer,
            &mut self.lex_checkpoints,
            &mut self.checkpoints_scanned_to,
            self.policy.checkpoint_stride,
            self.policy.idle_chunk_lines,
        )
    }

    /// Flush any active IME transaction before another command or save.
    pub fn flush_ime(&mut self, buffer: &mut TextBuffer) -> Result<Vec<CoreEvent>, FileIoError> {
        let Some(tx) = self.ime.take() else {
            return Ok(Vec::new());
        };
        let seq = self.undo_stack.peek_next_seq();
        let outcome = tx.flush(buffer, &mut self.undo_stack, seq)?;
        if let Some(selection) = outcome.selection {
            self.selection.set_from_cursors(selection, buffer);
        }
        self.revision += 1;
        let mut events = Vec::new();
        if let Some((committed, final_text)) = outcome.ended {
            events.push(CoreEvent::CompositionEnded {
                committed,
                final_text,
            });
        }
        events.push(self.text_changed(vec![outcome.affected_range.clone()]));
        events.push(self.selection_changed());
        if outcome.undo_state_changed {
            events.push(self.undo_state_changed());
        }
        let atomics = self
            .undo_stack
            .last_command()
            .map(|c| Self::atomics_of(&c.payload).to_vec())
            .unwrap_or_default();
        events.extend(self.refresh_assists(buffer, vec![outcome.affected_range], &atomics)?);
        Ok(events)
    }

    /// Apply one atomic replacement through `UndoStack`; returns emitted events.
    pub fn apply_single(
        &mut self,
        buffer: &mut TextBuffer,
        edit: TextEdit,
        origin: EditOrigin,
        merge_key: Option<MergeKey>,
    ) -> Result<Vec<CoreEvent>, FileIoError> {
        let flush_events = self.flush_ime(buffer)?;
        validate_boundary(buffer, edit.range.start)?;
        validate_boundary(buffer, edit.range.end)?;
        let deleted_text = buffer.slice_text(edit.range.clone())?;
        let atomic = AtomicEdit {
            range: edit.range,
            deleted_text,
            inserted_text: edit.text,
            line_ending: None,
        };
        let mut events = self.apply_atomic(buffer, atomic, origin, merge_key)?;
        let mut out = flush_events;
        out.append(&mut events);
        Ok(out)
    }

    pub(crate) fn apply_atomic(
        &mut self,
        buffer: &mut TextBuffer,
        atomic: AtomicEdit,
        origin: EditOrigin,
        merge_key: Option<MergeKey>,
    ) -> Result<Vec<CoreEvent>, FileIoError> {
        let mut events = self.flush_ime(buffer)?;
        let affected = atomic.range.start..(atomic.range.start + atomic.inserted_text.len());
        let atomics = vec![atomic.clone()];
        let selection_before = self.selection.cursors().to_vec();
        buffer.apply_edit(TextEdit {
            range: atomic.range.clone(),
            text: atomic.inserted_text.clone(),
        })?;
        let selection_after: Vec<CursorRange> = self
            .selection
            .cursors()
            .iter()
            .map(|cursor| {
                let mapped = map_offset_after_edits(cursor.head, std::slice::from_ref(&atomic), buffer);
                CursorRange {
                    anchor: mapped,
                    head: mapped,
                }
            })
            .collect();
        let seq = self.undo_stack.next_seq();
        self.undo_stack.push(EditCommand {
            payload: EditPayload::Single(atomic),
            origin,
            merge_key,
            seq,
            selection_before,
            selection_after: selection_after.clone(),
            timestamp: std::time::Instant::now(),
        });
        self.selection.set_from_cursors(selection_after, buffer);
        self.revision += 1;
        events.push(self.text_changed(vec![affected.clone()]));
        events.push(self.selection_changed());
        events.push(self.undo_state_changed());
        events.extend(self.refresh_assists(buffer, vec![affected], &atomics)?);
        Ok(events)
    }

    /// Apply descending non-overlapping edits as one `EditCommand::Batch`.
    pub fn apply_batch(
        &mut self,
        buffer: &mut TextBuffer,
        edits: Vec<TextEdit>,
        origin: EditOrigin,
    ) -> Result<Vec<CoreEvent>, FileIoError> {
        let flush_events = self.flush_ime(buffer)?;
        let affected: Vec<Range<usize>> = edits
            .iter()
            .map(|e| e.range.start..(e.range.start + e.text.len()))
            .collect();
        let mut controller = MultiCursorController::new(self.selection.clone(), self.revision);
        let mut events = controller.apply_batch(buffer, &mut self.undo_stack, edits, origin)?;
        self.selection = controller.selection;
        self.revision = controller.revision;
        let atomics = self
            .undo_stack
            .last_command()
            .map(|c| Self::atomics_of(&c.payload).to_vec())
            .unwrap_or_default();
        events.extend(self.refresh_assists(buffer, affected, &atomics)?);
        let mut out = flush_events;
        out.append(&mut events);
        Ok(out)
    }

    /// Insert the line ending of the line containing `offset`, preserving mixed endings.
    pub fn insert_newline(
        &mut self,
        buffer: &mut TextBuffer,
        offset: usize,
    ) -> Result<Vec<CoreEvent>, FileIoError> {
        let flush_events = self.flush_ime(buffer)?;
        validate_boundary(buffer, offset)?;
        let line = buffer.rope().byte_to_line(offset);
        let ending = buffer.line_ending_map().ending_for_new_line(line);
        let atomic = AtomicEdit {
            range: offset..offset,
            deleted_text: String::new(),
            inserted_text: ending.as_str().to_string(),
            line_ending: Some(ending),
        };
        let mut events = self.apply_atomic(buffer, atomic, EditOrigin::Newline, None)?;
        let mut out = flush_events;
        out.append(&mut events);
        Ok(out)
    }

    pub fn undo(&mut self, buffer: &mut TextBuffer) -> Result<Vec<CoreEvent>, FileIoError> {
        let mut events = self.flush_ime(buffer)?;
        let Some(outcome) = self.undo_stack.undo(buffer)? else {
            return Ok(events);
        };
        self.selection.set_from_cursors(outcome.selection, buffer);
        self.revision += 1;
        let atomics = Self::inverse_atomics(Self::atomics_of(&outcome.command.payload));
        events.push(self.text_changed(outcome.affected_ranges.clone()));
        events.push(self.selection_changed());
        events.push(self.undo_state_changed());
        events.extend(self.refresh_assists(buffer, outcome.affected_ranges, &atomics)?);
        Ok(events)
    }

    pub fn redo(&mut self, buffer: &mut TextBuffer) -> Result<Vec<CoreEvent>, FileIoError> {
        let mut events = self.flush_ime(buffer)?;
        let Some(outcome) = self.undo_stack.redo(buffer)? else {
            return Ok(events);
        };
        self.selection.set_from_cursors(outcome.selection, buffer);
        self.revision += 1;
        let atomics = Self::atomics_of(&outcome.command.payload).to_vec();
        events.push(self.text_changed(outcome.affected_ranges.clone()));
        events.push(self.selection_changed());
        events.push(self.undo_state_changed());
        events.extend(self.refresh_assists(buffer, outcome.affected_ranges, &atomics)?);
        Ok(events)
    }

    pub fn set_selection(
        &mut self,
        buffer: &TextBuffer,
        ranges: Vec<Range<usize>>,
    ) -> Result<Vec<CoreEvent>, FileIoError> {
        for range in &ranges {
            validate_boundary(buffer, range.start)?;
            validate_boundary(buffer, range.end)?;
            if range.start > range.end {
                return Err(FileIoError::new(
                    buffer.path(),
                    IoStage::Buffer,
                    IoErrorCode::InvalidRange,
                    "selection range start > end",
                ));
            }
        }
        self.selection = SelectionSet::from_ranges(ranges)?;
        self.selection.clamp_to_buffer(buffer);
        Ok(vec![self.selection_changed()])
    }

    pub fn add_cursor(
        &mut self,
        buffer: &mut TextBuffer,
        offset: usize,
    ) -> Result<Vec<CoreEvent>, FileIoError> {
        let mut events = self.flush_ime(buffer)?;
        validate_boundary(buffer, offset)?;
        self.selection.add_cursor(offset)?;
        self.selection.clamp_to_buffer(buffer);
        events.push(self.selection_changed());
        Ok(events)
    }

    pub fn remove_cursor(
        &mut self,
        buffer: &mut TextBuffer,
        index: usize,
    ) -> Result<Vec<CoreEvent>, FileIoError> {
        let mut events = self.flush_ime(buffer)?;
        if self.selection.remove_cursor(index) {
            events.push(self.selection_changed());
        }
        Ok(events)
    }

    pub fn clear_secondary(
        &mut self,
        buffer: &mut TextBuffer,
    ) -> Result<Vec<CoreEvent>, FileIoError> {
        let mut events = self.flush_ime(buffer)?;
        self.selection.clear_secondary();
        events.push(self.selection_changed());
        Ok(events)
    }

    pub fn align_cursors(
        &mut self,
        buffer: &mut TextBuffer,
    ) -> Result<Vec<CoreEvent>, FileIoError> {
        let mut events = self.flush_ime(buffer)?;
        self.selection.align_cursors(buffer)?;
        events.push(self.selection_changed());
        Ok(events)
    }

    pub fn select_word(
        &mut self,
        buffer: &mut TextBuffer,
        offset: usize,
    ) -> Result<Vec<CoreEvent>, FileIoError> {
        let mut events = self.flush_ime(buffer)?;
        self.selection.select_word(buffer, offset)?;
        events.push(self.selection_changed());
        Ok(events)
    }

    pub fn select_line(
        &mut self,
        buffer: &mut TextBuffer,
        offset: usize,
    ) -> Result<Vec<CoreEvent>, FileIoError> {
        let mut events = self.flush_ime(buffer)?;
        self.selection.select_line(buffer, offset)?;
        events.push(self.selection_changed());
        Ok(events)
    }

    pub fn move_by_grapheme(
        &mut self,
        buffer: &mut TextBuffer,
        delta: isize,
        extend: bool,
    ) -> Result<Vec<CoreEvent>, FileIoError> {
        let mut events = self.flush_ime(buffer)?;
        self.selection.move_by_grapheme(buffer, delta, extend)?;
        events.push(self.selection_changed());
        Ok(events)
    }

    pub fn move_by_line(
        &mut self,
        buffer: &mut TextBuffer,
        delta: isize,
        extend: bool,
    ) -> Result<Vec<CoreEvent>, FileIoError> {
        let mut events = self.flush_ime(buffer)?;
        self.selection.move_by_line(buffer, delta, extend)?;
        events.push(self.selection_changed());
        Ok(events)
    }

    pub fn composition_start(
        &mut self,
        buffer: &mut TextBuffer,
        preedit_text: String,
    ) -> Result<Vec<CoreEvent>, FileIoError> {
        let mut events = self.flush_ime(buffer)?;
        let tx = ImeTransaction::begin(buffer, &self.selection, &preedit_text)?;
        let preedit_range = tx.preedit_range.clone();
        let selection_after = tx.selection_after.clone();
        self.ime = Some(tx);
        self.selection.set_from_cursors(selection_after, buffer);
        self.revision += 1;
        events.push(CoreEvent::CompositionStarted {
            preedit_range: preedit_range.clone(),
            preedit_text,
        });
        events.push(self.text_changed(vec![preedit_range.clone()]));
        events.push(self.selection_changed());
        events.extend(self.refresh_assists(buffer, vec![preedit_range], &[])?);
        Ok(events)
    }

    pub fn composition_update(
        &mut self,
        buffer: &mut TextBuffer,
        preedit_text: String,
    ) -> Result<Vec<CoreEvent>, FileIoError> {
        let Some(tx) = self.ime.as_mut() else {
            return Err(invalid_ime_state(buffer));
        };
        let preedit_range = tx.update(buffer, &preedit_text)?;
        self.selection.set_from_cursors(tx.selection_after.clone(), buffer);
        self.revision += 1;
        let mut events = vec![
            CoreEvent::CompositionUpdated {
                preedit_range: preedit_range.clone(),
                preedit_text,
            },
            self.text_changed(vec![preedit_range.clone()]),
            self.selection_changed(),
        ];
        events.extend(self.refresh_assists(buffer, vec![preedit_range], &[])?);
        Ok(events)
    }

    pub fn composition_commit(
        &mut self,
        buffer: &mut TextBuffer,
        final_text: Option<String>,
    ) -> Result<Vec<CoreEvent>, FileIoError> {
        let Some(tx) = self.ime.take() else {
            return Err(invalid_ime_state(buffer));
        };
        let seq = self.undo_stack.peek_next_seq();
        let outcome = tx.commit(buffer, &mut self.undo_stack, seq, final_text)?;
        self.apply_ime_outcome(buffer, outcome)
    }

    pub fn composition_cancel(
        &mut self,
        buffer: &mut TextBuffer,
    ) -> Result<Vec<CoreEvent>, FileIoError> {
        let Some(tx) = self.ime.take() else {
            return Err(invalid_ime_state(buffer));
        };
        let outcome = tx.cancel(buffer)?;
        self.apply_ime_outcome(buffer, outcome)
    }

    fn apply_ime_outcome(
        &mut self,
        buffer: &TextBuffer,
        outcome: ImeOutcome,
    ) -> Result<Vec<CoreEvent>, FileIoError> {
        if let Some(selection) = outcome.selection {
            self.selection.set_from_cursors(selection, buffer);
        }
        self.revision += 1;
        let mut events = Vec::new();
        if let Some((committed, final_text)) = outcome.ended {
            events.push(CoreEvent::CompositionEnded {
                committed,
                final_text,
            });
        }
        events.push(self.text_changed(vec![outcome.affected_range.clone()]));
        events.push(self.selection_changed());
        if outcome.undo_state_changed {
            events.push(self.undo_state_changed());
        }
        let atomics = self
            .undo_stack
            .last_command()
            .map(|c| Self::atomics_of(&c.payload).to_vec())
            .unwrap_or_default();
        events.extend(self.refresh_assists(buffer, vec![outcome.affected_range], &atomics)?);
        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::{Document, LineEnding, UTF8_BOM};
    use crate::io::{CoreCommand, CoreEvent, ExternalChangeChoice, IoErrorCode};
    use crate::test_support::{set_readonly, TestDir};
    use std::fs;
    use std::sync::mpsc;

    fn document_with(text: &str) -> (TestDir, std::path::PathBuf, Document) {
        let dir = TestDir::new("edit-int");
        let path = dir.file("sample.cs");
        fs::write(&path, text.as_bytes()).unwrap();
        let (doc, _) = Document::open_file(&path).unwrap();
        (dir, path, doc)
    }

    fn text_of(doc: &Document) -> String {
        doc.buffer().slice_text(0..doc.buffer().len_bytes()).unwrap()
    }

    #[test]
    fn typing_merge_undo_redo_and_event_delivery() {
        let (_dir, _path, mut doc) = document_with("hello");
        let (tx, rx) = mpsc::channel();
        doc.set_event_sender(tx);
        for ch in ['a', 'b', 'c'] {
            doc.execute(CoreCommand::InsertText { text: ch.to_string() }).unwrap();
        }
        assert_eq!(doc.editor().undo_len(), 1, "adjacent typing must coalesce");
        assert_eq!(text_of(&doc), "helloabc");
        assert!(doc.editor().can_undo());

        doc.execute(CoreCommand::Undo).unwrap();
        assert_eq!(text_of(&doc), "hello");
        assert!(!doc.editor().can_undo());
        assert!(doc.editor().can_redo());
        doc.execute(CoreCommand::Redo).unwrap();
        assert_eq!(text_of(&doc), "helloabc");

        let events: Vec<CoreEvent> = rx.try_iter().collect();
        let revisions: Vec<u64> = events
            .iter()
            .filter_map(|e| match e {
                CoreEvent::TextChanged { revision, .. } => Some(*revision),
                _ => None,
            })
            .collect();
        assert!(revisions.windows(2).all(|w| w[0] < w[1]), "revision must be strictly increasing");
        assert!(events.iter().any(|e| matches!(e, CoreEvent::SelectionChanged { .. })));
        assert!(events.iter().any(|e| matches!(e, CoreEvent::UndoStateChanged { .. })));
    }

    #[test]
    fn cjk_fullwidth_direct_vs_ime_consistency() {
        let phrase = "你好，世界！（）？。";
        let (_d1, _p1, mut direct) = document_with("start: ");
        for ch in phrase.chars() {
            direct.execute(CoreCommand::InsertText { text: ch.to_string() }).unwrap();
        }
        let expected = text_of(&direct);
        direct.execute(CoreCommand::Undo).unwrap();
        assert_eq!(text_of(&direct), "start: ");
        direct.execute(CoreCommand::Redo).unwrap();
        assert_eq!(text_of(&direct), expected);

        let (_d2, _p2, mut ime) = document_with("start: ");
        let base_len = ime.editor().undo_len();
        ime.execute(CoreCommand::CompositionStart { preedit_text: "ni".into() }).unwrap();
        ime.execute(CoreCommand::CompositionUpdate { preedit_text: "nihao".into() }).unwrap();
        assert_eq!(ime.editor().undo_len(), base_len);
        ime.execute(CoreCommand::CompositionUpdate { preedit_text: phrase.into() }).unwrap();
        assert_eq!(ime.editor().undo_len(), base_len);
        ime.execute(CoreCommand::CompositionCommit { final_text: None }).unwrap();
        assert_eq!(ime.editor().undo_len(), base_len + 1);
        assert_eq!(text_of(&ime), expected, "IME and direct typing must agree byte-for-byte");
        ime.execute(CoreCommand::Undo).unwrap();
        assert_eq!(text_of(&ime), "start: ");
        ime.execute(CoreCommand::Redo).unwrap();
        assert_eq!(text_of(&ime), expected);
    }

    #[test]
    fn ime_invalid_sequences_and_flush_on_other_command() {
        let (_dir, _path, mut doc) = document_with("A中");
        let (tx, rx) = mpsc::channel();
        doc.set_event_sender(tx);
        let boundary = "A中".len();
        doc.execute(CoreCommand::SetSelection { ranges: vec![boundary..boundary] }).unwrap();

        for cmd in [
            CoreCommand::CompositionUpdate { preedit_text: "x".into() },
            CoreCommand::CompositionCommit { final_text: None },
            CoreCommand::CompositionCancel,
        ] {
            let err = doc.execute(cmd).unwrap_err();
            assert_eq!(err.code(), IoErrorCode::InvalidImeState);
            assert_eq!(err.events().len(), 1);
            assert!(matches!(err.events()[0], CoreEvent::IoError { code: IoErrorCode::InvalidImeState, .. }));
        }
        assert!(rx.try_iter().any(|e| matches!(e, CoreEvent::IoError { code: IoErrorCode::InvalidImeState, .. })));

        doc.execute(CoreCommand::CompositionStart { preedit_text: "pi".into() }).unwrap();
        assert_eq!(doc.editor().ime_phase(), ImePhase::Composing);
        doc.execute(CoreCommand::InsertText { text: "！".into() }).unwrap();
        assert_eq!(doc.editor().ime_phase(), ImePhase::Idle);
        assert_eq!(text_of(&doc), "A中pi！", "flush-commit then insert, no duplicate");
        assert_eq!(doc.editor().undo_len(), 2, "flush-commit + InsertText");
        doc.execute(CoreCommand::Undo).unwrap();
        assert_eq!(text_of(&doc), "A中pi");
    }

    #[test]
    fn bom_mixed_endings_and_line_ending_record_survive_undo_redo() {
        let original = b"\xEF\xBB\xBFline1\r\nline2\nline3\r\nline4";
        let dir = TestDir::new("edit-bom");
        let path = dir.file("mixed.cs");
        fs::write(&path, original).unwrap();
        let (mut doc, _) = Document::open_file(&path).unwrap();
        let original_text = text_of(&doc);
        doc.execute(CoreCommand::SetSelection { ranges: vec![0..0] }).unwrap();
        doc.execute(CoreCommand::InsertNewline).unwrap();
        assert_eq!(text_of(&doc), "\r\nline1\r\nline2\nline3\r\nline4");
        let command = doc.editor().undo_stack().last_command().unwrap();
        let EditPayload::Single(atomic) = &command.payload else {
            panic!("expected single newline command");
        };
        assert_eq!(atomic.line_ending, Some(LineEnding::CrLf));
        doc.execute(CoreCommand::Undo).unwrap();
        assert_eq!(text_of(&doc), original_text);
        doc.execute(CoreCommand::Redo).unwrap();
        assert_eq!(doc.buffer().line_ending_map().len(), doc.buffer().rope().len_lines());
        doc.save_file().unwrap();
        let saved = fs::read(&path).unwrap();
        assert_eq!(&saved[..3], UTF8_BOM);
        assert!(saved.windows(2).any(|w| w == b"\r\n"));
        assert!(saved.windows(2).any(|w| w == b"2\n"));
    }

    #[test]
    fn multi_cursor_and_assist_batch_are_single_undo_units() {
        let (_dir, _path, mut doc) = document_with("aa\nbb\ncc\n");
        doc.execute(CoreCommand::SetSelection {
            ranges: vec![0..0, 3..3, 6..6],
        })
        .unwrap();
        doc.execute(CoreCommand::InsertText { text: "X".into() }).unwrap();
        assert_eq!(text_of(&doc), "Xaa\nXbb\nXcc\n");
        assert_eq!(doc.editor().undo_len(), 1);
        doc.execute(CoreCommand::Undo).unwrap();
        assert_eq!(text_of(&doc), "aa\nbb\ncc\n");
        doc.execute(CoreCommand::Redo).unwrap();
        assert_eq!(text_of(&doc), "Xaa\nXbb\nXcc\n");

        let state = doc.editor().undo_stack().last_command().unwrap().clone();
        assert_eq!(state.origin, EditOrigin::Batch);

        // Downstream assist path (SC-8): EditOrigin::Assist batch is one undo unit.
        let mut buf = TextBuffer::from_bytes("assist.txt", b"abc").unwrap();
        let mut controller = EditController::new();
        let before = controller.undo_stack().undo_len();
        controller
            .apply_batch(
                &mut buf,
                vec![
                    TextEdit {
                        range: 2..3,
                        text: "！".into(),
                    },
                    TextEdit {
                        range: 0..1,
                        text: "你".into(),
                    },
                ],
                EditOrigin::Assist,
            )
            .unwrap();
        assert_eq!(controller.undo_stack().undo_len(), before + 1);
        controller.undo(&mut buf).unwrap();
        assert_eq!(buf.slice_text(0..buf.len_bytes()).unwrap(), "abc");
        controller.redo(&mut buf).unwrap();
        assert_eq!(buf.slice_text(0..buf.len_bytes()).unwrap(), "你b！");
    }

    #[test]
    fn reload_and_external_change_reset_editor_state() {
        let dir = TestDir::new("edit-reload");
        let path = dir.file("reload.cs");
        fs::write(&path, b"old\r\n").unwrap();
        let (mut doc, _) = Document::open_file(&path).unwrap();
        doc.execute(CoreCommand::InsertText { text: "MINE".into() }).unwrap();
        let boundary = doc.buffer().len_bytes();
        doc.execute(CoreCommand::SetSelection { ranges: vec![boundary..boundary] }).unwrap();
        doc.execute(CoreCommand::CompositionStart { preedit_text: "中".into() }).unwrap();
        assert_eq!(doc.editor().ime_phase(), ImePhase::Composing);

        doc.reload_file().unwrap();
        assert!(!doc.editor().can_undo());
        assert_eq!(doc.editor().ime_phase(), ImePhase::Idle);
        assert_eq!(doc.editor().selection().primary().head, doc.buffer().len_bytes());

        doc.execute(CoreCommand::InsertText { text: "A".into() }).unwrap();
        fs::write(&path, b"EXTERNAL\n").unwrap();
        let err = doc.save_file().unwrap_err();
        let id = err.events().iter().find_map(|e| match e {
            CoreEvent::ExternalChangeDetected { detection_id, .. } => Some(*detection_id),
            _ => None,
        }).unwrap();
        doc.resolve_external_change(id, ExternalChangeChoice::Reload).unwrap();
        assert!(!doc.editor().can_undo());
        assert_eq!(text_of(&doc), "EXTERNAL\n");
    }

    #[test]
    fn readonly_rejects_every_edit_command() {
        let dir = TestDir::new("edit-ro");
        let path = dir.file("ro.cs");
        fs::write(&path, b"protected").unwrap();
        set_readonly(&path, true);
        let (mut doc, _) = Document::open_file(&path).unwrap();
        let (tx, rx) = mpsc::channel();
        doc.set_event_sender(tx);
        for cmd in [
            CoreCommand::InsertText { text: "X".into() },
            CoreCommand::DeleteSelection,
            CoreCommand::Backspace,
            CoreCommand::DeleteForward,
            CoreCommand::InsertNewline,
            CoreCommand::Undo,
            CoreCommand::Redo,
            CoreCommand::CompositionStart { preedit_text: "a".into() },
        ] {
            let err = doc.execute(cmd).unwrap_err();
            assert_eq!(err.code(), IoErrorCode::ReadOnly);
            assert!(err.events().iter().any(|e| matches!(e, CoreEvent::ReadOnlyWriteRejected { .. })));
        }
        assert!(rx.try_iter().any(|e| matches!(e, CoreEvent::ReadOnlyWriteRejected { .. })));
        assert_eq!(fs::read(&path).unwrap(), b"protected");
        set_readonly(&path, false);
    }

    #[test]
    fn ten_mb_typing_undo_redo_smoke() {
        let dir = TestDir::new("edit-10mb");
        let path = dir.file("large.cs");
        let line = "int value = 12345; // 混合换行保真测试\r\n";
        let mut content = String::with_capacity(10 * 1024 * 1024 + 1024);
        content.push('\u{feff}');
        while content.len() < 10 * 1024 * 1024 {
            content.push_str(line);
            content.push_str("next_line();\n");
        }
        fs::write(&path, content.as_bytes()).unwrap();
        let (mut doc, _) = Document::open_file(&path).unwrap();
        let mut expected = content;
        expected.remove(0); // BOM stripped from rope offsets
        let mut offset = 5 * 1024 * 1024;
        while !expected.is_char_boundary(offset) {
            offset += 1;
        }
        doc.execute(CoreCommand::SetSelection { ranges: vec![offset..offset] }).unwrap();
        let t0 = std::time::Instant::now();
        for _ in 0..100 {
            doc.execute(CoreCommand::InsertText { text: "字".into() }).unwrap();
        }
        doc.execute(CoreCommand::Undo).unwrap();
        doc.execute(CoreCommand::Redo).unwrap();
        let elapsed_ms = t0.elapsed().as_millis();
        doc.save_file().unwrap();
        expected.insert_str(offset, &"字".repeat(100));
        expected.insert(0, '\u{feff}');
        assert_eq!(fs::read(&path).unwrap(), expected.as_bytes());
        assert!(doc.editor().undo_stack().memory_bytes() <= 32 * 1024 * 1024);
        assert!(doc.editor().undo_len() <= 1000);
        eprintln!("10MB edit smoke: 100 CJK inserts + undo/redo + save = {elapsed_ms}ms");
    }
}
