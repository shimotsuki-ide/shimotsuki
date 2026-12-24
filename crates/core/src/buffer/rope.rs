//! Rope-backed text buffer with BOM and line-ending metadata.

use std::io::Write;
use std::ops::Range;
use std::path::{Path, PathBuf};

use ropey::Rope;

use crate::buffer::LineEndingMap;
use crate::io::external_change::FileFingerprint;
use crate::io::{CoreEvent, FileIoError, IoErrorCode, IoStage, ReadOnlyReason};

pub const UTF8_BOM: &[u8; 3] = &[0xEF, 0xBB, 0xBF];

/// Single edit expressed as a byte range over BOM-stripped text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextEdit {
    pub range: Range<usize>,
    pub text: String,
}

/// Rust-core-owned text state. Never holds frontend references.
#[derive(Debug, Clone)]
pub struct TextBuffer {
    path: PathBuf,
    rope: Rope,
    line_endings: LineEndingMap,
    has_bom: bool,
    read_only: bool,
    fingerprint: FileFingerprint,
    dirty: bool,
}

impl TextBuffer {
    /// Strictly validate UTF-8, strip UTF-8 BOM and construct the rope.
    pub fn from_bytes(path: impl Into<PathBuf>, bytes: &[u8]) -> Result<Self, FileIoError> {
        let path = path.into();
        let text = std::str::from_utf8(bytes)
            .map_err(|err| FileIoError::invalid_utf8(path.clone(), err.valid_up_to()))?;
        let (has_bom, content) = match text.strip_prefix('\u{feff}') {
            Some(rest) => (true, rest),
            None => (false, text),
        };
        let rope = Rope::from_str(content);
        let line_endings = LineEndingMap::from_rope(&rope);
        debug_assert_eq!(line_endings.len(), rope.len_lines());
        Ok(Self {
            path,
            rope,
            line_endings,
            has_bom,
            read_only: false,
            fingerprint: FileFingerprint::from_bytes(bytes),
            dirty: false,
        })
    }

    pub fn apply_edit(&mut self, edit: TextEdit) -> Result<Vec<CoreEvent>, FileIoError> {
        self.apply_one_edit(&edit)
    }

    /// Apply edits given in descending `range.start` order, non-overlapping.
    pub fn apply_edits(&mut self, edits: Vec<TextEdit>) -> Result<Vec<CoreEvent>, FileIoError> {
        self.check_writable()?;
        for pair in edits.windows(2) {
            if pair[0].range.start < pair[1].range.end {
                return Err(FileIoError::new(
                    self.path.clone(),
                    IoStage::Buffer,
                    IoErrorCode::OverlappingEdits,
                    "batch edits must be in descending order and non-overlapping",
                ));
            }
        }
        for edit in &edits {
            self.validate_range(&edit.range)?;
        }
        for edit in &edits {
            self.apply_unchecked_edit(edit);
        }
        Ok(Vec::new())
    }

    /// Insert the line ending of the line containing `offset`.
    pub fn insert_newline(&mut self, offset: usize) -> Result<Vec<CoreEvent>, FileIoError> {
        let ending = {
            self.check_writable()?;
            self.validate_char_boundary(offset)?;
            let line = self.rope.byte_to_line(offset);
            self.line_endings.ending_for_new_line(line)
        };
        self.apply_one_edit(&TextEdit {
            range: offset..offset,
            text: ending.as_str().to_string(),
        })
    }

    pub fn slice_text(&self, range: Range<usize>) -> Result<String, FileIoError> {
        self.validate_range(&range)?;
        Ok(self.rope.byte_slice(range).to_string())
    }

    pub fn len_bytes(&self) -> usize {
        self.rope.len_bytes()
    }

    pub fn len_lines(&self) -> usize {
        self.rope.len_lines()
    }

    pub fn has_bom(&self) -> bool {
        self.has_bom
    }

    pub fn is_readonly(&self) -> bool {
        self.read_only
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn line_ending_map(&self) -> &LineEndingMap {
        &self.line_endings
    }

    pub fn rope(&self) -> &Rope {
        &self.rope
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn fingerprint(&self) -> &FileFingerprint {
        &self.fingerprint
    }

    pub(crate) fn set_readonly(&mut self, value: bool) {
        self.read_only = value;
    }

    pub(crate) fn set_fingerprint(&mut self, fingerprint: FileFingerprint) {
        self.fingerprint = fingerprint;
    }

    pub(crate) fn set_dirty(&mut self, value: bool) {
        self.dirty = value;
    }

    /// Write BOM (if present) + rope chunks without allocating a full string.
    pub fn write_content_to(&self, writer: &mut (impl Write + ?Sized)) -> std::io::Result<()> {
        if self.has_bom {
            writer.write_all(UTF8_BOM)?;
        }
        self.rope.write_to(writer)
    }

    /// 0-based line and UTF-16 code-unit column for a byte offset.
    pub fn byte_offset_to_line_col(&self, offset: usize) -> Result<(usize, usize), FileIoError> {
        self.validate_char_boundary(offset)?;
        let line = self.rope.byte_to_line(offset);
        let line_start = self.rope.line_to_byte(line);
        let prefix = self.rope.byte_slice(line_start..offset).to_string();
        Ok((line, prefix.encode_utf16().count()))
    }

    /// Byte offset for a 0-based line and UTF-16 code-unit column.
    pub fn line_col_to_byte_offset(
        &self,
        line: usize,
        col_utf16: usize,
    ) -> Result<usize, FileIoError> {
        if line >= self.rope.len_lines() {
            return Err(FileIoError::new(
                self.path.clone(),
                IoStage::Buffer,
                IoErrorCode::InvalidRange,
                format!("line {line} out of range (len_lines = {})", self.rope.len_lines()),
            ));
        }
        let line_start = self.rope.line_to_byte(line);
        let line_text = self.rope.line(line).to_string();
        let terminator_len = self
            .line_endings
            .get(line)
            .map(|e| e.as_str().len())
            .unwrap_or(0);
        let content_len = line_text.len().saturating_sub(terminator_len);
        let mut utf16 = 0usize;
        let mut byte = 0usize;
        for ch in line_text[..content_len].chars() {
            if utf16 >= col_utf16 {
                break;
            }
            let width = ch.len_utf16();
            if utf16 + width > col_utf16 {
                break;
            }
            utf16 += width;
            byte += ch.len_utf8();
        }
        Ok(line_start + byte)
    }

    fn check_writable(&self) -> Result<(), FileIoError> {
        if self.read_only {
            return Err(FileIoError::read_only(
                self.path.clone(),
                ReadOnlyReason::BufferReadOnly,
            ));
        }
        Ok(())
    }

    fn validate_char_boundary(&self, offset: usize) -> Result<(), FileIoError> {
        if offset > self.rope.len_bytes() {
            return Err(FileIoError::new(
                self.path.clone(),
                IoStage::Buffer,
                IoErrorCode::InvalidRange,
                format!("byte offset {offset} exceeds length {}", self.rope.len_bytes()),
            ));
        }
        if self.rope.get_byte_slice(offset..offset).is_none() {
            return Err(FileIoError::new(
                self.path.clone(),
                IoStage::Buffer,
                IoErrorCode::InvalidCharBoundary,
                format!("byte offset {offset} is not a UTF-8 char boundary"),
            ));
        }
        Ok(())
    }

    fn validate_range(&self, range: &Range<usize>) -> Result<(), FileIoError> {
        if range.start > range.end {
            return Err(FileIoError::new(
                self.path.clone(),
                IoStage::Buffer,
                IoErrorCode::InvalidRange,
                format!("range start {} > end {}", range.start, range.end),
            ));
        }
        self.validate_char_boundary(range.start)?;
        self.validate_char_boundary(range.end)?;
        Ok(())
    }

    fn apply_one_edit(&mut self, edit: &TextEdit) -> Result<Vec<CoreEvent>, FileIoError> {
        self.check_writable()?;
        self.validate_range(&edit.range)?;
        self.apply_unchecked_edit(edit);
        Ok(Vec::new())
    }

    fn apply_unchecked_edit(&mut self, edit: &TextEdit) {
        let start_line = self.rope.byte_to_line(edit.range.start);
        let end_line = self.rope.byte_to_line(edit.range.end);
        let old_line_count = self.rope.len_lines();
        let c_start = self.rope.byte_to_char(edit.range.start);
        let c_end = self.rope.byte_to_char(edit.range.end);
        self.rope.remove(c_start..c_end);
        self.rope.insert(c_start, &edit.text);
        let new_end_byte = edit.range.start + edit.text.len();
        debug_assert!(new_end_byte <= self.rope.len_bytes());
        let new_end_line = self.rope.byte_to_line(new_end_byte);
        self.line_endings
            .rebuild_range_in_rope(&self.rope, start_line, new_end_line, old_line_count);
        self.dirty = true;
        debug_assert!(end_line < old_line_count);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::IoErrorCode;

    fn serialize(buffer: &TextBuffer) -> Vec<u8> {
        let mut out = Vec::new();
        buffer.write_content_to(&mut out).expect("serialize");
        out
    }

    #[test]
    fn bom_preserved_and_excluded_from_offsets() {
        let original = b"\xEF\xBB\xBFa\r\nb\n";
        let mut buffer = TextBuffer::from_bytes("bom.txt", original).unwrap();
        assert!(buffer.has_bom());
        assert_eq!(buffer.len_bytes(), "a\r\nb\n".len());
        assert_eq!(serialize(&buffer), original);

        buffer
            .apply_edit(TextEdit {
                range: 0..0,
                text: "X".into(),
            })
            .unwrap();
        assert!(buffer.has_bom());
        assert_eq!(
            serialize(&buffer),
            b"\xEF\xBB\xBFXa\r\nb\n"
        );
        assert_eq!(buffer.slice_text(1..2).unwrap(), "a");
    }

    #[test]
    fn no_bom_not_added() {
        let original = b"a\r\nb";
        let buffer = TextBuffer::from_bytes("no-bom.txt", original).unwrap();
        assert!(!buffer.has_bom());
        assert_eq!(serialize(&buffer), original);
        assert_ne!(&serialize(&buffer)[..3], UTF8_BOM);
    }

    #[test]
    fn invalid_utf8_is_rejected_with_offset() {
        let bytes = b"a\xFFb";
        let err = TextBuffer::from_bytes("bad.txt", bytes).unwrap_err();
        assert_eq!(err.code(), IoErrorCode::InvalidUtf8);
        assert!(err.to_string().contains("offset 1"));
    }

    #[test]
    fn mixed_line_endings_roundtrip_and_local_edit() {
        let original = "a\r\nb\nc\r\nd无行尾";
        let mut buffer = TextBuffer::from_bytes("mixed.txt", original.as_bytes()).unwrap();
        assert_eq!(serialize(&buffer), original.as_bytes());
        assert_eq!(buffer.line_ending_map().len(), buffer.rope().len_lines());

        buffer
            .apply_edit(TextEdit {
                range: 3..4,
                text: "XYZ".into(),
            })
            .unwrap();
        let expected = "a\r\nXYZ\nc\r\nd无行尾";
        assert_eq!(serialize(&buffer), expected.as_bytes());
        assert_eq!(
            buffer.line_ending_map().get(0),
            Some(crate::buffer::LineEnding::CrLf)
        );
        assert_eq!(
            buffer.line_ending_map().get(1),
            Some(crate::buffer::LineEnding::Lf)
        );
        assert_eq!(
            buffer.line_ending_map().get(2),
            Some(crate::buffer::LineEnding::CrLf)
        );
        assert_eq!(buffer.line_ending_map().len(), buffer.rope().len_lines());

        buffer.insert_newline(0).unwrap();
        assert!(serialize(&buffer).starts_with(b"\r\na\r\n"));
    }

    #[test]
    fn batch_edits_descending_and_validation() {
        let mut buffer = TextBuffer::from_bytes("batch.txt", b"0123456789").unwrap();
        buffer
            .apply_edits(vec![
                TextEdit {
                    range: 7..8,
                    text: "D".into(),
                },
                TextEdit {
                    range: 2..3,
                    text: "B".into(),
                },
            ])
            .unwrap();
        assert_eq!(buffer.slice_text(0..10).unwrap(), "01B3456D89");

        assert_eq!(
            buffer
                .apply_edits(vec![
                    TextEdit {
                        range: 2..3,
                        text: "x".into(),
                    },
                    TextEdit {
                        range: 1..4,
                        text: "y".into(),
                    },
                ])
                .unwrap_err()
                .code(),
            IoErrorCode::OverlappingEdits
        );
        let mut cjk = TextBuffer::from_bytes("cjk.txt", "你好".as_bytes()).unwrap();
        assert_eq!(
            cjk.apply_edit(TextEdit {
                range: 1..2,
                text: "z".into()
            })
            .unwrap_err()
            .code(),
            IoErrorCode::InvalidCharBoundary
        );
        assert_eq!(
            buffer
                .apply_edit(TextEdit {
                    range: 0..999,
                    text: "z".into()
                })
                .unwrap_err()
                .code(),
            IoErrorCode::InvalidRange
        );
    }

    #[test]
    fn utf16_line_col_roundtrip() {
        let buffer = TextBuffer::from_bytes("col.txt", "你a\r\n😀b".as_bytes()).unwrap();
        assert_eq!(buffer.byte_offset_to_line_col(0).unwrap(), (0, 0));
        assert_eq!(buffer.byte_offset_to_line_col(3).unwrap(), (0, 1));
        assert_eq!(buffer.line_col_to_byte_offset(0, 1).unwrap(), 3);
        assert_eq!(buffer.line_col_to_byte_offset(1, 2).unwrap(), "你a\r\n😀".len());
    }
}

#[cfg(test)]
mod cjk_line_ending_tests {
    use super::*;
    use crate::buffer::LineEnding;

    fn assert_endings_match_rope(buffer: &TextBuffer) {
        assert_eq!(buffer.line_ending_map().len(), buffer.rope().len_lines());
        for i in 0..buffer.rope().len_lines() {
            let line = buffer.rope().line(i).to_string();
            let expected = if line.ends_with("\r\n") {
                LineEnding::CrLf
            } else if line.ends_with('\n') {
                LineEnding::Lf
            } else {
                LineEnding::None
            };
            assert_eq!(
                buffer.line_ending_map().get(i),
                Some(expected),
                "line {i} ({line:?})"
            );
        }
    }

    #[test]
    fn cjk_prefix_and_ascii_multiline_insertion() {
        let mut buffer = TextBuffer::from_bytes("cjk-prefix.txt", "你好\r\nb\nc\r\nd".as_bytes()).unwrap();
        assert_endings_match_rope(&buffer);
        buffer
            .apply_edit(TextEdit {
                range: 8..8,
                text: "X\nY\n".into(),
            })
            .unwrap();
        assert_eq!(
            buffer.slice_text(0..buffer.len_bytes()).unwrap(),
            "你好\r\nX\nY\nb\nc\r\nd"
        );
        assert_eq!(buffer.line_ending_map().get(2), Some(LineEnding::Lf));
        assert_endings_match_rope(&buffer);
    }

    #[test]
    fn ascii_prefix_and_cjk_multiline_insertion() {
        let mut buffer = TextBuffer::from_bytes("cjk-insert.txt", "a\r\nb\nc\r\nd".as_bytes()).unwrap();
        assert_endings_match_rope(&buffer);
        buffer
            .apply_edit(TextEdit {
                range: 3..3,
                text: "中文\r\n新行\n".into(),
            })
            .unwrap();
        assert_eq!(
            buffer.slice_text(0..buffer.len_bytes()).unwrap(),
            "a\r\n中文\r\n新行\nb\nc\r\nd"
        );
        assert_eq!(buffer.line_ending_map().get(2), Some(LineEnding::Lf));
        assert_endings_match_rope(&buffer);
    }
}
