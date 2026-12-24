//! Bounded undo/redo stack with typing coalescing and two-phase command replay.

use std::collections::VecDeque;
use std::ops::Range;
use std::time::Duration;

use crate::buffer::TextBuffer;
use crate::edit::command::{ApplyDirection, EditCommand, EditOrigin, MergeKey};
use crate::edit::multi_cursor::CursorRange;
use crate::io::FileIoError;

pub const DEFAULT_CAPACITY: usize = 1000;
pub const DEFAULT_MAX_BYTES: usize = 32 * 1024 * 1024;
pub const DEFAULT_MAX_COMMAND_BYTES: usize = 64 * 1024;
pub const DEFAULT_COALESCE_WINDOW: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoOutcome {
    pub command: EditCommand,
    pub selection: Vec<CursorRange>,
    pub affected_ranges: Vec<Range<usize>>,
}

#[derive(Debug)]
pub struct UndoStack {
    undo: VecDeque<EditCommand>,
    redo: Vec<EditCommand>,
    capacity: usize,
    max_bytes: usize,
    max_command_bytes: usize,
    coalesce_window: Duration,
    used_bytes: usize,
    last_seq: u64,
}

impl Default for UndoStack {
    fn default() -> Self {
        Self::new()
    }
}

impl UndoStack {
    pub fn new() -> Self {
        Self {
            undo: VecDeque::new(),
            redo: Vec::new(),
            capacity: DEFAULT_CAPACITY,
            max_bytes: DEFAULT_MAX_BYTES,
            max_command_bytes: DEFAULT_MAX_COMMAND_BYTES,
            coalesce_window: DEFAULT_COALESCE_WINDOW,
            used_bytes: 0,
            last_seq: 0,
        }
    }

    pub fn with_limits(
        capacity: usize,
        max_bytes: usize,
        max_command_bytes: usize,
        coalesce_window: Duration,
    ) -> Self {
        Self {
            undo: VecDeque::new(),
            redo: Vec::new(),
            capacity: capacity.max(1),
            max_bytes,
            max_command_bytes,
            coalesce_window,
            used_bytes: 0,
            last_seq: 0,
        }
    }

    pub fn next_seq(&mut self) -> u64 {
        self.last_seq += 1;
        self.last_seq
    }

    /// Sequence number to attach to a command that may or may not be pushed.
    pub fn peek_next_seq(&self) -> u64 {
        self.last_seq + 1
    }

    pub fn push(&mut self, cmd: EditCommand) {
        self.redo.clear();
        let can_coalesce = self
            .undo
            .back()
            .is_some_and(|top| top.can_merge_with(&cmd, self.coalesce_window))
            && (top_size(&self.undo) + cmd.byte_size() <= self.max_command_bytes);
        if can_coalesce {
            let top = self.undo.pop_back().expect("checked back");
            self.used_bytes -= top.byte_size();
            let merged = top.merge_with(cmd);
            self.used_bytes += merged.byte_size();
            self.undo.push_back(merged);
        } else {
            self.used_bytes += cmd.byte_size();
            self.undo.push_back(cmd);
        }
        while self.undo.len() > self.capacity
            || (self.used_bytes > self.max_bytes && self.undo.len() > 1)
        {
            if let Some(old) = self.undo.pop_front() {
                self.used_bytes = self.used_bytes.saturating_sub(old.byte_size());
            } else {
                break;
            }
        }
        self.last_seq = self.last_seq.max(self.undo.back().map_or(0, |c| c.seq));
    }

    pub fn undo(&mut self, buffer: &mut TextBuffer) -> Result<Option<UndoOutcome>, FileIoError> {
        let Some(cmd) = self.undo.pop_back() else {
            return Ok(None);
        };
        match cmd.apply_to(buffer, ApplyDirection::Undo) {
            Ok(affected_ranges) => {
                let selection = cmd.selection_before.clone();
                self.redo.push(cmd.clone());
                Ok(Some(UndoOutcome {
                    command: cmd,
                    selection,
                    affected_ranges,
                }))
            }
            Err(err) => {
                self.undo.push_back(cmd);
                Err(err)
            }
        }
    }

    pub fn redo(&mut self, buffer: &mut TextBuffer) -> Result<Option<UndoOutcome>, FileIoError> {
        let Some(cmd) = self.redo.pop() else {
            return Ok(None);
        };
        match cmd.apply_to(buffer, ApplyDirection::Redo) {
            Ok(affected_ranges) => {
                let selection = cmd.selection_after.clone();
                self.undo.push_back(cmd.clone());
                self.last_seq = self.last_seq.max(cmd.seq);
                Ok(Some(UndoOutcome {
                    command: cmd,
                    selection,
                    affected_ranges,
                }))
            }
            Err(err) => {
                self.redo.push(cmd);
                Err(err)
            }
        }
    }

    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
        self.used_bytes = 0;
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo_len(&self) -> usize {
        self.undo.len()
    }

    pub fn redo_len(&self) -> usize {
        self.redo.len()
    }

    pub fn last_command(&self) -> Option<&EditCommand> {
        self.undo.back()
    }

    pub fn memory_bytes(&self) -> usize {
        self.used_bytes
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    pub fn is_typing_command(cmd: &EditCommand) -> bool {
        cmd.origin == EditOrigin::Typing && cmd.merge_key == Some(MergeKey::Typing)
    }
}

fn top_size(undo: &VecDeque<EditCommand>) -> usize {
    undo.back().map_or(0, EditCommand::byte_size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use crate::edit::command::{AtomicEdit, EditPayload};
    use crate::io::IoErrorCode;

    fn typing(seq: u64, range: Range<usize>, deleted: &str, inserted: &str) -> EditCommand {
        EditCommand {
            payload: EditPayload::Single(AtomicEdit {
                range,
                deleted_text: deleted.into(),
                inserted_text: inserted.into(),
                line_ending: None,
            }),
            origin: EditOrigin::Typing,
            merge_key: Some(MergeKey::Typing),
            seq,
            selection_before: Vec::new(),
            selection_after: Vec::new(),
            timestamp: Instant::now(),
        }
    }

    #[test]
    fn typing_coalesces_within_window_and_respects_boundaries() {
        let mut stack = UndoStack::new();
        stack.push(typing(1, 0..0, "", "a"));
        stack.push(typing(2, 1..1, "", "b"));
        stack.push(typing(3, 2..2, "", "c"));
        assert_eq!(stack.undo_len(), 1);
        assert_eq!(stack.undo.back().unwrap().seq, 3);

        let mut expired = typing(4, 3..3, "", "d");
        expired.timestamp = Instant::now() - Duration::from_millis(600);
        stack.push(expired);
        assert_eq!(stack.undo_len(), 2);

        let mut newline = typing(5, 4..4, "", "\n");
        newline.origin = EditOrigin::Newline;
        newline.merge_key = None;
        stack.push(newline);
        assert_eq!(stack.undo_len(), 3);
    }

    #[test]
    fn backspace_coalescing_and_capacity_eviction() {
        let mut stack = UndoStack::with_limits(2, usize::MAX, 64 * 1024, Duration::from_millis(500));
        stack.push(typing(1, 2..3, "c", ""));
        stack.push(typing(2, 1..2, "b", ""));
        assert_eq!(stack.undo_len(), 1);
        stack.push(typing(3, 0..1, "a", ""));
        let mut assist = typing(4, 0..0, "", "Z");
        assist.origin = EditOrigin::Assist;
        assist.merge_key = None;
        stack.push(assist);
        assert_eq!(stack.undo_len(), 2);
        let mut assist2 = typing(5, 3..3, "", "Y");
        assist2.origin = EditOrigin::Assist;
        assist2.merge_key = None;
        stack.push(assist2);
        assert_eq!(stack.undo_len(), 2, "capacity 2 must evict the oldest command");

        let mut buffer = TextBuffer::from_bytes("cap.txt", b"abcY").unwrap();
        let first = stack.undo(&mut buffer).unwrap().unwrap();
        assert_eq!(first.command.seq, 5);
    }

    #[test]
    fn memory_limit_keeps_latest_command() {
        let mut stack = UndoStack::with_limits(1000, 256, 64 * 1024, Duration::from_millis(500));
        for seq in 1..=10 {
            stack.push(typing(seq, 0..0, "", "some-long-inserted-text-0123456789"));
        }
        assert!(stack.undo_len() < 10);
        assert!(stack.can_undo());
        assert!(stack.memory_bytes() <= 256 || stack.undo_len() == 1);
    }

    #[test]
    fn undo_rejects_baseline_mismatch_without_mutating_stack() {
        let mut stack = UndoStack::new();
        stack.push(typing(1, 0..0, "", "hi"));
        let mut buffer = TextBuffer::from_bytes("bad.txt", b"XX").unwrap();
        let err = stack.undo(&mut buffer).unwrap_err();
        assert_eq!(err.code(), IoErrorCode::Buffer);
        assert_eq!(stack.undo_len(), 1);
        assert_eq!(buffer.slice_text(0..2).unwrap(), "XX");
    }
}
