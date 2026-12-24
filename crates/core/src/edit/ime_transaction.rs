//! IME composition state machine: transient preedit writes never enter UndoStack.

use std::ops::Range;
use std::time::Instant;

use crate::buffer::{TextBuffer, TextEdit};
use crate::edit::command::{AtomicEdit, EditCommand, EditOrigin, EditPayload};
use crate::edit::multi_cursor::{validate_boundary, CursorRange, SelectionSet};
use crate::edit::undo_stack::UndoStack;
use crate::io::{FileIoError, IoErrorCode, IoStage};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImePhase {
    Idle,
    Composing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImeTransaction {
    pub base_range: Range<usize>,
    pub base_text: String,
    pub preedit_range: Range<usize>,
    pub preedit_text: String,
    pub selection_before: Vec<CursorRange>,
    pub selection_after: Vec<CursorRange>,
    pub dirty_before: bool,
}

/// Result of a composition transition; `EditController` turns this into events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImeOutcome {
    pub affected_range: Range<usize>,
    pub ended: Option<(bool, String)>,
    pub selection: Option<Vec<CursorRange>>,
    pub undo_state_changed: bool,
}

pub(crate) fn invalid_ime_state(buffer: &TextBuffer) -> FileIoError {
    FileIoError::new(
        buffer.path(),
        IoStage::Buffer,
        IoErrorCode::InvalidImeState,
        "IME composition command received outside an active transaction",
    )
}

impl ImeTransaction {
    /// Begin a composition at the primary cursor/selection; preedit is transient.
    pub fn begin(
        buffer: &mut TextBuffer,
        selection: &SelectionSet,
        preedit_text: &str,
    ) -> Result<Self, FileIoError> {
        let selection_before = selection.cursors().to_vec();
        let base_range = selection.primary().range();
        validate_boundary(buffer, base_range.start)?;
        validate_boundary(buffer, base_range.end)?;
        let base_text = buffer.slice_text(base_range.clone())?;
        let dirty_before = buffer.is_dirty();
        let preedit_range = base_range.start..(base_range.start + preedit_text.len());
        buffer.apply_edit(TextEdit {
            range: base_range.clone(),
            text: preedit_text.to_string(),
        })?;
        let caret = preedit_range.end;
        let selection_after = vec![CursorRange {
            anchor: caret,
            head: caret,
        }];
        Ok(Self {
            base_range,
            base_text,
            preedit_range,
            preedit_text: preedit_text.to_string(),
            selection_before,
            selection_after,
            dirty_before,
        })
    }

    /// Replace the current preedit with the full `preedit_text` reported by frontend.
    pub fn update(
        &mut self,
        buffer: &mut TextBuffer,
        preedit_text: &str,
    ) -> Result<Range<usize>, FileIoError> {
        validate_boundary(buffer, self.preedit_range.start)?;
        validate_boundary(buffer, self.preedit_range.end)?;
        buffer.apply_edit(TextEdit {
            range: self.preedit_range.clone(),
            text: preedit_text.to_string(),
        })?;
        self.preedit_range =
            self.preedit_range.start..(self.preedit_range.start + preedit_text.len());
        self.preedit_text = preedit_text.to_string();
        let caret = self.preedit_range.end;
        self.selection_after = vec![CursorRange {
            anchor: caret,
            head: caret,
        }];
        Ok(self.preedit_range.clone())
    }

    /// Finish composition with a single undoable `EditCommand::Single`.
    pub fn commit(
        self,
        buffer: &mut TextBuffer,
        undo: &mut UndoStack,
        seq: u64,
        final_text: Option<String>,
    ) -> Result<ImeOutcome, FileIoError> {
        let final_text = final_text.unwrap_or_else(|| self.preedit_text.clone());
        validate_boundary(buffer, self.preedit_range.start)?;
        validate_boundary(buffer, self.preedit_range.end)?;
        buffer.apply_edit(TextEdit {
            range: self.preedit_range.clone(),
            text: final_text.clone(),
        })?;
        let caret = self.base_range.start + final_text.len();
        let selection_after = vec![CursorRange {
            anchor: caret,
            head: caret,
        }];
        undo.push(EditCommand {
            payload: EditPayload::Single(AtomicEdit {
                range: self.base_range.clone(),
                deleted_text: self.base_text,
                inserted_text: final_text.clone(),
                line_ending: None,
            }),
            origin: EditOrigin::Composition,
            merge_key: None,
            seq,
            selection_before: self.selection_before,
            selection_after: selection_after.clone(),
            timestamp: Instant::now(),
        });
        Ok(ImeOutcome {
            affected_range: self.base_range.start..caret,
            ended: Some((true, final_text)),
            selection: Some(selection_after),
            undo_state_changed: true,
        })
    }

    /// Byte-exact rollback to `base_text`, leaving no undo residue.
    pub fn cancel(self, buffer: &mut TextBuffer) -> Result<ImeOutcome, FileIoError> {
        validate_boundary(buffer, self.preedit_range.start)?;
        validate_boundary(buffer, self.preedit_range.end)?;
        buffer.apply_edit(TextEdit {
            range: self.preedit_range.clone(),
            text: self.base_text.clone(),
        })?;
        buffer.set_dirty(self.dirty_before);
        Ok(ImeOutcome {
            affected_range: self.base_range.start..(self.base_range.start + self.base_text.len()),
            ended: Some((false, String::new())),
            selection: Some(self.selection_before),
            undo_state_changed: false,
        })
    }

    /// Flush before any other command: commit non-empty preedit, else cancel.
    pub fn flush(
        self,
        buffer: &mut TextBuffer,
        undo: &mut UndoStack,
        seq: u64,
    ) -> Result<ImeOutcome, FileIoError> {
        if self.preedit_text.is_empty() {
            self.cancel(buffer)
        } else {
            self.commit(buffer, undo, seq, None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::undo_stack::UndoStack;

    #[test]
    fn start_update_commit_undo_redo_is_one_undo_unit() {
        let mut buffer = TextBuffer::from_bytes("ime.txt", "你好，".as_bytes()).unwrap();
        let selection = SelectionSet::single(9);
        let mut undo = UndoStack::new();
        let mut tx = ImeTransaction::begin(&mut buffer, &selection, "ni").unwrap();
        assert_eq!(undo.undo_len(), 0);
        assert_eq!(buffer.slice_text(0..buffer.len_bytes()).unwrap(), "你好，ni");

        tx.update(&mut buffer, "nihao").unwrap();
        tx.update(&mut buffer, "你好，世界！").unwrap();
        assert_eq!(undo.undo_len(), 0);
        assert_eq!(buffer.slice_text(0..buffer.len_bytes()).unwrap(), "你好，你好，世界！");

        let seq = undo.peek_next_seq();
        let outcome = tx.commit(&mut buffer, &mut undo, seq, None).unwrap();
        assert_eq!(undo.undo_len(), 1);
        assert_eq!(outcome.ended, Some((true, "你好，世界！".into())));
        assert_eq!(undo.undo(&mut buffer).unwrap().unwrap().command.origin, EditOrigin::Composition);
        assert_eq!(buffer.slice_text(0..buffer.len_bytes()).unwrap(), "你好，");
        undo.redo(&mut buffer).unwrap();
        assert_eq!(buffer.slice_text(0..buffer.len_bytes()).unwrap(), "你好，你好，世界！");
    }

    #[test]
    fn cancel_rolls_back_exactly_and_flush_commits() {
        let mut buffer = TextBuffer::from_bytes("cancel.txt", "a中b".as_bytes()).unwrap();
        let selection = SelectionSet::single(4);
        let mut undo = UndoStack::new();
        let mut tx = ImeTransaction::begin(&mut buffer, &selection, "pinyin").unwrap();
        tx.update(&mut buffer, "中").unwrap();
        let outcome = tx.cancel(&mut buffer).unwrap();
        assert_eq!(outcome.ended, Some((false, String::new())));
        assert_eq!(buffer.slice_text(0..buffer.len_bytes()).unwrap(), "a中b");
        assert!(!buffer.is_dirty());
        assert_eq!(undo.undo_len(), 0);

        let tx = ImeTransaction::begin(&mut buffer, &selection, "。").unwrap();
        let seq = undo.peek_next_seq();
        let flushed = tx.flush(&mut buffer, &mut undo, seq).unwrap();
        assert_eq!(flushed.ended, Some((true, "。".into())));
        assert_eq!(buffer.slice_text(0..buffer.len_bytes()).unwrap(), "a中。b");
        assert_eq!(undo.undo_len(), 1);
        undo.undo(&mut buffer).unwrap();
        assert_eq!(buffer.slice_text(0..buffer.len_bytes()).unwrap(), "a中b");
    }
}
