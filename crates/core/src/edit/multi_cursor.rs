//! Multi-cursor selection set, grapheme-aware movement and batch edits.

use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

use crate::buffer::{LineEnding, TextBuffer, TextEdit};
use crate::edit::command::{AtomicEdit, EditCommand, EditOrigin, EditPayload};
use crate::edit::undo_stack::UndoStack;
use crate::io::{CoreEvent, FileIoError, IoErrorCode, IoStage};

/// Direction of a selection relative to its movement origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionDirection {
    Forward,
    Backward,
    Neutral,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "protocol", derive(serde::Serialize, serde::Deserialize, ts_rs::TS))]
pub struct CursorRange {
    pub anchor: usize,
    pub head: usize,
}

impl CursorRange {
    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }

    pub fn range(&self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }

    pub fn direction(&self) -> SelectionDirection {
        match self.head.cmp(&self.anchor) {
            std::cmp::Ordering::Greater => SelectionDirection::Forward,
            std::cmp::Ordering::Less => SelectionDirection::Backward,
            std::cmp::Ordering::Equal => SelectionDirection::Neutral,
        }
    }
}

/// Canonical cursor set: sorted by `head` ascending, deduplicated, last is primary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionSet {
    cursors: Vec<CursorRange>,
}

impl SelectionSet {
    pub fn single(offset: usize) -> Self {
        Self {
            cursors: vec![CursorRange {
                anchor: offset,
                head: offset,
            }],
        }
    }

    pub fn from_ranges(ranges: Vec<Range<usize>>) -> Result<Self, FileIoError> {
        if ranges.is_empty() {
            return Ok(Self::single(0));
        }
        let mut cursors = Vec::with_capacity(ranges.len());
        for range in ranges {
            if range.start > range.end {
                return Err(FileIoError::new(
                    "<selection>",
                    IoStage::Buffer,
                    IoErrorCode::InvalidRange,
                    format!("range start {} > end {}", range.start, range.end),
                ));
            }
            cursors.push(CursorRange {
                anchor: range.start,
                head: range.end,
            });
        }
        let mut set = Self { cursors };
        set.sort_dedup();
        Ok(set)
    }

    pub fn cursors(&self) -> &[CursorRange] {
        &self.cursors
    }

    pub fn primary(&self) -> CursorRange {
        *self.cursors.last().expect("selection always has a primary cursor")
    }

    pub fn add_cursor(&mut self, offset: usize) -> Result<(), FileIoError> {
        self.cursors.push(CursorRange {
            anchor: offset,
            head: offset,
        });
        self.sort_dedup();
        Ok(())
    }

    pub fn remove_cursor(&mut self, index: usize) -> bool {
        if self.cursors.len() > 1 && index < self.cursors.len() {
            self.cursors.remove(index);
            true
        } else {
            false
        }
    }

    pub fn clear_secondary(&mut self) {
        if !self.cursors.is_empty() {
            let primary = self.primary();
            self.cursors.truncate(1);
            self.cursors[0] = primary;
        }
    }

    pub fn clamp_to_buffer(&mut self, buffer: &TextBuffer) {
        for cursor in &mut self.cursors {
            cursor.anchor = snap_to_char_boundary(buffer, cursor.anchor);
            cursor.head = snap_to_char_boundary(buffer, cursor.head);
        }
        self.sort_dedup();
    }

    pub(crate) fn sort_dedup(&mut self) {
        self.cursors.sort_by_key(|c| c.head);
        self.cursors.dedup_by_key(|c| c.head);
        if self.cursors.is_empty() {
            self.cursors.push(CursorRange {
                anchor: 0,
                head: 0,
            });
        }
    }

    pub(crate) fn set_from_cursors(&mut self, cursors: Vec<CursorRange>, buffer: &TextBuffer) {
        self.cursors = cursors;
        self.clamp_to_buffer(buffer);
    }
}

pub(crate) fn validate_boundary(buffer: &TextBuffer, offset: usize) -> Result<(), FileIoError> {
    buffer.slice_text(offset..offset).map(|_| ())
}

pub(crate) fn snap_to_char_boundary(buffer: &TextBuffer, offset: usize) -> usize {
    let offset = offset.min(buffer.len_bytes());
    if buffer.rope().get_byte_slice(offset..offset).is_some() {
        return offset;
    }
    for delta in 1..=4usize {
        if let Some(before) = offset.checked_sub(delta) {
            if buffer.rope().get_byte_slice(before..before).is_some() {
                return before;
            }
        }
        let after = offset + delta;
        if after <= buffer.len_bytes() && buffer.rope().get_byte_slice(after..after).is_some() {
            return after;
        }
    }
    buffer.len_bytes()
}

fn line_content_end(buffer: &TextBuffer, line: usize) -> usize {
    let rope = buffer.rope();
    let line_start = rope.line_to_byte(line);
    let next_start = rope.line_to_byte(line + 1).min(buffer.len_bytes());
    let term_len = buffer
        .line_ending_map()
        .get(line)
        .map(|e| e.as_str().len())
        .unwrap_or(0);
    line_start + next_start.saturating_sub(line_start).saturating_sub(term_len)
}

impl SelectionSet {
    /// Align all secondary cursors to the primary cursor's UTF-16 column.
    pub fn align_cursors(&mut self, buffer: &TextBuffer) -> Result<(), FileIoError> {
        let primary = self.primary();
        let (_, col) = buffer.byte_offset_to_line_col(primary.head)?;
        let mut others = Vec::new();
        for cursor in &self.cursors {
            if *cursor == primary {
                continue;
            }
            let line = buffer.rope().byte_to_line(cursor.head);
            let target = buffer.line_col_to_byte_offset(line, col)?;
            let target = snap_to_char_boundary(buffer, target.min(line_content_end(buffer, line)));
            let shift = target as isize - cursor.head as isize;
            let anchor = if cursor.is_empty() {
                target
            } else {
                snap_to_char_boundary(buffer, (cursor.anchor as isize + shift).max(0) as usize)
            };
            others.push(CursorRange { anchor, head: target });
        }
        others.sort_by_key(|c| c.head);
        others.dedup_by_key(|c| c.head);
        others.retain(|c| c.head != primary.head);
        others.push(primary);
        self.cursors = others;
        Ok(())
    }

    /// Select the word (alphanumeric or `_`, including CJK ideographs) at `offset`.
    pub fn select_word(&mut self, buffer: &TextBuffer, offset: usize) -> Result<(), FileIoError> {
        validate_boundary(buffer, offset)?;
        let line = buffer.rope().byte_to_line(offset);
        let line_start = buffer.rope().line_to_byte(line);
        let line_text = buffer.rope().line(line).to_string();
        let rel = offset - line_start;
        let mut start = rel;
        let mut end = rel;
        for (idx, ch) in line_text.char_indices() {
            if idx < rel && idx + ch.len_utf8() > rel {
                start = idx;
                end = idx + ch.len_utf8();
                break;
            }
        }
        let is_word_char = |ch: char| ch.is_alphanumeric() || ch == '_';
        while start > 0 {
            let prev = line_text[..start].chars().next_back().expect("non-empty prefix");
            if !is_word_char(prev) {
                break;
            }
            start -= prev.len_utf8();
        }
        while end < line_text.len() {
            let next = line_text[end..].chars().next().expect("non-empty suffix");
            if !is_word_char(next) {
                break;
            }
            end += next.len_utf8();
        }
        let anchor = line_start + start;
        let head = line_start + end;
        self.cursors = vec![CursorRange { anchor, head }];
        Ok(())
    }

    /// Select the content of the line at `offset`, excluding its line ending.
    pub fn select_line(&mut self, buffer: &TextBuffer, offset: usize) -> Result<(), FileIoError> {
        validate_boundary(buffer, offset)?;
        let line = buffer.rope().byte_to_line(offset);
        let line_start = buffer.rope().line_to_byte(line);
        let end = line_content_end(buffer, line);
        self.cursors = vec![CursorRange {
            anchor: line_start,
            head: end,
        }];
        Ok(())
    }

    /// Step every cursor head by `delta` grapheme clusters (never splitting UTF-8 chars).
    pub fn move_by_grapheme(
        &mut self,
        buffer: &TextBuffer,
        delta: isize,
        extend: bool,
    ) -> Result<(), FileIoError> {
        for cursor in &mut self.cursors {
            let mut head = cursor.head;
            for _ in 0..delta.unsigned_abs() {
                head = if delta > 0 {
                    step_grapheme_forward(buffer, head)
                } else {
                    step_grapheme_backward(buffer, head)
                };
            }
            if extend {
                cursor.head = head;
            } else {
                cursor.anchor = head;
                cursor.head = head;
            }
        }
        self.clamp_to_buffer(buffer);
        Ok(())
    }

    /// Move every cursor head by `delta` physical lines, preserving UTF-16 column.
    pub fn move_by_line(
        &mut self,
        buffer: &TextBuffer,
        delta: isize,
        extend: bool,
    ) -> Result<(), FileIoError> {
        let len_lines = buffer.len_lines();
        for cursor in &mut self.cursors {
            let (line, col) = buffer.byte_offset_to_line_col(cursor.head)?;
            let target_line = (line as isize + delta).clamp(0, len_lines as isize - 1) as usize;
            let target = buffer.line_col_to_byte_offset(target_line, col)?;
            let target = snap_to_char_boundary(buffer, target.min(line_content_end(buffer, target_line)));
            if extend {
                cursor.head = target;
            } else {
                cursor.anchor = target;
                cursor.head = target;
            }
        }
        self.clamp_to_buffer(buffer);
        Ok(())
    }
}

/// Bounded lookahead/lookback for grapheme stepping: never clone a whole line
/// (a 10MB single line must stay O(1) per cursor step).
const GRAPHEME_WINDOW_BYTES: usize = 256;

fn is_char_boundary(rope: &ropey::Rope, offset: usize) -> bool {
    rope.get_byte_slice(offset..offset).is_some()
}

pub(crate) fn step_grapheme_forward(buffer: &TextBuffer, offset: usize) -> usize {
    let rope = buffer.rope();
    let line = rope.byte_to_line(offset);
    let line_end = rope.line_to_byte(line + 1).min(buffer.len_bytes());
    let mut end = offset.saturating_add(GRAPHEME_WINDOW_BYTES).min(line_end);
    while end > offset && !is_char_boundary(rope, end) {
        end -= 1;
    }
    if end > offset {
        let window = rope.byte_slice(offset..end).to_string();
        if let Some((idx, _)) = window.grapheme_indices(true).nth(1) {
            return offset + idx;
        }
    }
    if line + 1 < buffer.len_lines() {
        rope.line_to_byte(line + 1)
    } else {
        line_content_end(buffer, line)
    }
}

pub(crate) fn step_grapheme_backward(buffer: &TextBuffer, offset: usize) -> usize {
    let rope = buffer.rope();
    let line = rope.byte_to_line(offset);
    let line_start = rope.line_to_byte(line);
    let rel = offset - line_start;
    if rel == 0 {
        return if line > 0 {
            line_content_end(buffer, line - 1)
        } else {
            line_start
        };
    }
    let mut start = offset.saturating_sub(GRAPHEME_WINDOW_BYTES).max(line_start);
    while start < offset && !is_char_boundary(rope, start) {
        start += 1;
    }
    let window = rope.byte_slice(start..offset).to_string();
    let mut prev = 0;
    for (idx, _) in window.grapheme_indices(true) {
        if idx < window.len() {
            prev = idx;
        }
    }
    start + prev
}

/// Map a pre-edit byte offset into post-edit coordinates for descending `edits`.
pub fn map_offset_after_edits(offset: usize, edits: &[AtomicEdit], buffer: &TextBuffer) -> usize {
    let mut shift: isize = 0;
    for edit in edits.iter().rev() {
        if offset < edit.range.start {
            break;
        }
        if offset < edit.range.end {
            let mapped = edit.range.start as isize + shift + edit.inserted_text.len() as isize;
            return snap_to_char_boundary(buffer, mapped.max(0) as usize);
        }
        shift += edit.inserted_text.len() as isize - (edit.range.end - edit.range.start) as isize;
    }
    let mapped = (offset as isize + shift).max(0) as usize;
    snap_to_char_boundary(buffer, mapped)
}

/// Batch multi-cursor editing facade; every batch is one `EditCommand::Batch`.
#[derive(Debug)]
pub struct MultiCursorController {
    pub selection: SelectionSet,
    pub revision: u64,
}

impl MultiCursorController {
    pub fn new(selection: SelectionSet, revision: u64) -> Self {
        Self { selection, revision }
    }

    pub fn insert(
        &mut self,
        buffer: &mut TextBuffer,
        undo: &mut UndoStack,
        text: &str,
    ) -> Result<Vec<CoreEvent>, FileIoError> {
        let edits = self
            .selection
            .cursors()
            .iter()
            .map(|cursor| TextEdit {
                range: cursor.range(),
                text: text.to_string(),
            })
            .collect();
        self.apply_batch(buffer, undo, edits, EditOrigin::Batch)
    }

    pub fn delete_selection(
        &mut self,
        buffer: &mut TextBuffer,
        undo: &mut UndoStack,
    ) -> Result<Vec<CoreEvent>, FileIoError> {
        let edits: Vec<TextEdit> = self
            .selection
            .cursors()
            .iter()
            .filter(|cursor| !cursor.is_empty())
            .map(|cursor| TextEdit {
                range: cursor.range(),
                text: String::new(),
            })
            .collect();
        if edits.is_empty() {
            return Ok(Vec::new());
        }
        self.apply_batch(buffer, undo, edits, EditOrigin::Batch)
    }

    /// Apply descending non-overlapping `edits` as one undoable batch.
    pub fn apply_batch(
        &mut self,
        buffer: &mut TextBuffer,
        undo: &mut UndoStack,
        edits: Vec<TextEdit>,
        origin: EditOrigin,
    ) -> Result<Vec<CoreEvent>, FileIoError> {
        if edits.is_empty() {
            return Ok(Vec::new());
        }
        let mut edits = edits;
        edits.sort_by(|a, b| b.range.start.cmp(&a.range.start));
        for pair in edits.windows(2) {
            if pair[0].range.start < pair[1].range.end {
                return Err(FileIoError::new(
                    buffer.path(),
                    IoStage::Buffer,
                    IoErrorCode::OverlappingEdits,
                    "batch edits must be in descending order and non-overlapping",
                ));
            }
        }
        let mut atomics = Vec::with_capacity(edits.len());
        for edit in &edits {
            validate_boundary(buffer, edit.range.start)?;
            validate_boundary(buffer, edit.range.end)?;
            let deleted_text = buffer.slice_text(edit.range.clone())?;
            atomics.push(AtomicEdit {
                range: edit.range.clone(),
                deleted_text,
                inserted_text: edit.text.clone(),
                line_ending: if origin == EditOrigin::Newline {
                    if edit.text.starts_with("\r\n") {
                        Some(LineEnding::CrLf)
                    } else if edit.text.starts_with('\n') {
                        Some(LineEnding::Lf)
                    } else {
                        None
                    }
                } else {
                    None
                },
            });
        }
        let selection_before = self.selection.cursors().to_vec();
        let mut applied = Vec::with_capacity(edits.len());
        for atomic in &atomics {
            applied.push(TextEdit {
                range: atomic.range.clone(),
                text: atomic.inserted_text.clone(),
            });
        }
        buffer.apply_edits(applied)?;
        let selection_after: Vec<CursorRange> = self
            .selection
            .cursors()
            .iter()
            .map(|cursor| {
                let mapped = map_offset_after_edits(cursor.range().end, &atomics, buffer);
                CursorRange {
                    anchor: mapped,
                    head: mapped,
                }
            })
            .collect();
        let ranges = atomics
            .iter()
            .map(|a| a.range.start..(a.range.start + a.inserted_text.len()))
            .collect();
        let seq = undo.next_seq();
        undo.push(EditCommand {
            payload: EditPayload::Batch(atomics),
            origin,
            merge_key: None,
            seq,
            selection_before,
            selection_after: selection_after.clone(),
            timestamp: std::time::Instant::now(),
        });
        self.selection.set_from_cursors(selection_after.clone(), buffer);
        self.revision += 1;
        Ok(vec![
            CoreEvent::TextChanged {
                ranges,
                revision: self.revision,
            },
            CoreEvent::SelectionChanged {
                cursors: self.selection.cursors().to_vec(),
            },
            CoreEvent::UndoStateChanged {
                can_undo: undo.can_undo(),
                can_redo: undo.can_redo(),
            },
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::IoErrorCode;

    #[test]
    fn selection_operations_and_grapheme_stepping() {
        let buffer = TextBuffer::from_bytes(
            "sel.txt",
            "你😀好\r\nword_中文，句子\n".as_bytes(),
        )
        .unwrap();
        let mut set = SelectionSet::single(0);
        set.add_cursor(10).unwrap();
        assert_eq!(set.cursors().len(), 2);
        assert_eq!(set.primary().head, 10);
        assert!(set.remove_cursor(0));
        assert!(!set.remove_cursor(0));
        set.add_cursor(0).unwrap();
        set.add_cursor(10).unwrap();
        set.clear_secondary();
        assert_eq!(set.cursors().len(), 1);
        set = SelectionSet::single(0);

        // Grapheme stepping never lands inside a UTF-8 char or splits an emoji.
        set.move_by_grapheme(&buffer, 1, false).unwrap();
        assert_eq!(set.primary().head, "你".len());
        set.move_by_grapheme(&buffer, 1, true).unwrap();
        assert_eq!(set.primary().head, "你😀".len());
        assert_eq!(set.primary().direction(), SelectionDirection::Forward);
        set.move_by_grapheme(&buffer, -1, false).unwrap();
        assert_eq!(set.primary().head, "你".len());

        set.select_word(&buffer, "你😀好\r\n".len() + 5).unwrap();
        assert_eq!(&buffer.slice_text(set.primary().range()).unwrap(), "word_中文");
        set.select_line(&buffer, 0).unwrap();
        assert_eq!(&buffer.slice_text(set.primary().range()).unwrap(), "你😀好");

        let line1 = "你😀好\r\n".len();
        set.add_cursor(line1 + 1).unwrap();
        set.align_cursors(&buffer).unwrap();
        assert_eq!(set.cursors().len(), 2);
        assert_eq!(set.primary().head, line1 + 1);

        set.move_by_line(&buffer, 1, false).unwrap();
        assert!(buffer.rope().get_byte_slice(set.primary().head..set.primary().head).is_some());
    }

    #[test]
    fn multi_cursor_uneven_insert_roundtrip_and_selection_mapping() {
        let mut buffer = TextBuffer::from_bytes("mc.txt", "abc\ndef\nghi\n".as_bytes()).unwrap();
        let mut undo = UndoStack::new();
        let mut controller = MultiCursorController::new(SelectionSet::single(1), 0);
        controller.selection.add_cursor(8).unwrap();
        controller.selection.add_cursor(5).unwrap();
        let events = controller.insert(&mut buffer, &mut undo, "LONGINSERT").unwrap();
        assert!(events.iter().any(|e| matches!(e, CoreEvent::TextChanged { .. })));
        assert_eq!(undo.undo_len(), 1);
        let inserted = buffer.slice_text(0..buffer.len_bytes()).unwrap();
        assert_eq!(inserted.matches("LONGINSERT").count(), 3);

        let outcome = undo.undo(&mut buffer).unwrap().unwrap();
        assert_eq!(buffer.slice_text(0..buffer.len_bytes()).unwrap(), "abc\ndef\nghi\n");
        assert_eq!(outcome.selection.len(), 3);
        undo.redo(&mut buffer).unwrap();
        assert_eq!(buffer.slice_text(0..buffer.len_bytes()).unwrap(), inserted);
    }

    #[test]
    fn invalid_char_boundary_and_map_offset_after_edits() {
        let mut buffer = TextBuffer::from_bytes("cjk.txt", "你好，世界".as_bytes()).unwrap();
        let mut undo = UndoStack::new();
        let mut controller = MultiCursorController::new(SelectionSet::single(0), 0);
        controller.selection.add_cursor(1).unwrap();
        let err = controller.insert(&mut buffer, &mut undo, "x").unwrap_err();
        assert_eq!(err.code(), IoErrorCode::InvalidCharBoundary);

        let edits = vec![
            AtomicEdit {
                range: 9..12,
                deleted_text: "世".into(),
                inserted_text: "WORLD".into(),
                line_ending: None,
            },
            AtomicEdit {
                range: 0..3,
                deleted_text: "你".into(),
                inserted_text: "HI".into(),
                line_ending: None,
            },
        ];
        let post = TextBuffer::from_bytes("post.txt", "HI好，WORLD界".as_bytes()).unwrap();
        assert_eq!(map_offset_after_edits(0, &edits, &post), 2);
        assert_eq!(map_offset_after_edits(3, &edits, &post), 2);
        assert_eq!(map_offset_after_edits(9, &edits, &post), 13);
        assert_eq!(map_offset_after_edits(12, &edits, &post), 13);
    }
}
