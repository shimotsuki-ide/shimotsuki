//! Auto-indent engine: style detection, newline/closing-bracket indent and block indent.

use std::ops::Range;

use crate::buffer::{LineEnding, TextBuffer, TextEdit};
use crate::edit::lex::{BracketKind, LexTokenKind, LineLexCache};
use crate::io::FileIoError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "protocol", derive(serde::Serialize, serde::Deserialize, ts_rs::TS))]
pub enum IndentDirection {
    In,
    Out,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndentUnit {
    Tabs,
    Spaces(usize),
}

impl IndentUnit {
    pub fn as_str(self) -> String {
        match self {
            Self::Tabs => "\t".to_string(),
            Self::Spaces(n) => " ".repeat(n),
        }
    }

    pub fn repeat(self, level: i32) -> String {
        let unit = self.as_str();
        unit.repeat(level.max(0) as usize)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndentConfig {
    pub default_unit: IndentUnit,
}

impl Default for IndentConfig {
    fn default() -> Self {
        Self {
            default_unit: IndentUnit::Spaces(4),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct IndentEngine {
    pub config: IndentConfig,
}

impl IndentEngine {
    pub fn new() -> Self {
        Self::default()
    }

    /// Detect indentation style from the leading whitespace of `line`.
    pub fn detect_unit(&self, buffer: &TextBuffer, line: usize) -> IndentUnit {
        let rope = buffer.rope();
        let line = line.min(rope.len_lines().saturating_sub(1));
        let slice = rope.line(line);
        let term_len = buffer
            .line_ending_map()
            .get(line)
            .map(|e| e.as_str().len())
            .unwrap_or(0);
        let content_len = slice.len_bytes().saturating_sub(term_len);
        let mut spaces = 0usize;
        let mut has_tab = false;
        let mut cursor = 0usize;
        for chunk in slice.chunks() {
            if cursor >= content_len {
                break;
            }
            let take = (content_len - cursor).min(chunk.len());
            for ch in chunk[..take].chars() {
                match ch {
                    '\t' => has_tab = true,
                    ' ' => spaces += 1,
                    _ => {
                        return if has_tab {
                            IndentUnit::Tabs
                        } else if spaces > 0 {
                            IndentUnit::Spaces(spaces)
                        } else {
                            self.config.default_unit
                        };
                    }
                }
            }
            cursor += take;
        }
        if has_tab {
            IndentUnit::Tabs
        } else if spaces > 0 {
            IndentUnit::Spaces(spaces)
        } else {
            self.config.default_unit
        }
    }

    /// Indentation string to insert after a newline at `caret_offset` on `line`.
    pub fn indent_after_newline(
        &self,
        buffer: &TextBuffer,
        lex: &LineLexCache,
        line: usize,
        caret_offset: usize,
    ) -> Result<String, FileIoError> {
        buffer.slice_text(caret_offset..caret_offset)?;
        let mut net = 0i32;
        let mut next_is_close = false;
        for token in lex.tokens_for_line(line) {
            let (kind, delta) = match token.kind {
                LexTokenKind::Open(k) if token.in_code => (Some(k), 1),
                LexTokenKind::Close(k) if token.in_code => (Some(k), -1),
                _ => (None, 0),
            };
            let Some(_kind) = kind else { continue };
            if lex.absolute_offset(buffer, line, token) < caret_offset {
                net += delta;
            } else if !next_is_close {
                next_is_close = delta < 0;
            }
        }
        let mut level = (lex.start_depth(line) + net).max(0);
        if next_is_close {
            level = level.saturating_sub(1);
        }
        Ok(self.detect_unit(buffer, line).repeat(level))
    }

    /// Leading whitespace of the line containing the opener paired with the
    /// closing bracket about to be typed at `caret_offset`.
    pub fn indent_for_closing_bracket(
        &self,
        buffer: &TextBuffer,
        lex: &LineLexCache,
        caret_offset: usize,
        closing: BracketKind,
    ) -> Result<Option<String>, FileIoError> {
        buffer.slice_text(caret_offset..caret_offset)?;
        let line = buffer.rope().byte_to_line(caret_offset);
        let line_start = buffer.rope().line_to_byte(line);
        let before = buffer.slice_text(line_start..caret_offset)?;
        if !before.chars().all(|ch| ch == ' ' || ch == '\t') {
            return Ok(None);
        }
        let mut expected_closers: Vec<BracketKind> = Vec::new();
        for l in (0..=line).rev() {
            for token in lex.tokens_for_line(l).iter().rev() {
                if !token.in_code || lex.absolute_offset(buffer, l, token) >= caret_offset {
                    continue;
                }
                match token.kind {
                    LexTokenKind::Close(k) => expected_closers.push(k),
                    LexTokenKind::Open(k) => {
                        if expected_closers.last() == Some(&k) {
                            expected_closers.pop();
                        } else if k == closing && expected_closers.is_empty() {
                            return Ok(Some(line_leading_whitespace(buffer, l)));
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(None)
    }

    /// Generate descending non-overlapping edits for explicit indent / outdent.
    pub fn indent_lines_edits(
        &self,
        buffer: &TextBuffer,
        lex: &LineLexCache,
        lines: Range<usize>,
        direction: IndentDirection,
    ) -> Result<Vec<TextEdit>, FileIoError> {
        let _ = lex;
        let line_count = buffer.len_lines();
        let last_content = if line_count > 1
            && buffer.line_ending_map().get(line_count - 1) == Some(LineEnding::None)
            && buffer.rope().line(line_count - 1).len_bytes() == 0
        {
            line_count - 1
        } else {
            line_count
        };
        let start = lines.start.min(last_content);
        let end = lines.end.min(last_content);
        let unit = self.detect_unit(buffer, start);
        let mut edits = Vec::new();
        for line in start..end {
            let line_start = buffer.rope().line_to_byte(line);
            let slice = buffer.rope().line(line);
            let term_len = buffer
                .line_ending_map()
                .get(line)
                .map(|e| e.as_str().len())
                .unwrap_or(0);
            let content_len = slice.len_bytes().saturating_sub(term_len);
            let mut prefix_len = 0usize;
            let mut cursor = 0usize;
            'outer: for chunk in slice.chunks() {
                if cursor >= content_len {
                    break;
                }
                let take = (content_len - cursor).min(chunk.len());
                for ch in chunk[..take].chars() {
                    if ch == ' ' || ch == '\t' {
                        prefix_len += ch.len_utf8();
                    } else {
                        break 'outer;
                    }
                }
                cursor += take;
            }
            let prefix = buffer.slice_text(line_start..line_start + prefix_len)?;
            let text = match direction {
                IndentDirection::In => format!("{prefix}{}", unit.as_str()),
                IndentDirection::Out => outdent_prefix(&prefix, unit),
            };
            edits.push(TextEdit {
                range: line_start..line_start + prefix_len,
                text,
            });
        }
        edits.sort_by(|a, b| b.range.start.cmp(&a.range.start));
        Ok(edits)
    }
}

fn outdent_prefix(prefix: &str, unit: IndentUnit) -> String {
    match unit {
        IndentUnit::Tabs => {
            if let Some(rest) = prefix.strip_prefix('\t') {
                rest.to_string()
            } else {
                let take = prefix.bytes().take_while(|b| *b == b' ').count().min(4);
                prefix[take..].to_string()
            }
        }
        IndentUnit::Spaces(n) => {
            let take = prefix.bytes().take_while(|b| *b == b' ').count().min(n.max(1));
            prefix[take..].to_string()
        }
    }
}

fn line_leading_whitespace(buffer: &TextBuffer, line: usize) -> String {
    let slice = buffer.rope().line(line);
    let term_len = buffer
        .line_ending_map()
        .get(line)
        .map(|e| e.as_str().len())
        .unwrap_or(0);
    let content_len = slice.len_bytes().saturating_sub(term_len);
    let mut out = String::new();
    let mut cursor = 0usize;
    for chunk in slice.chunks() {
        if cursor >= content_len {
            break;
        }
        let take = (content_len - cursor).min(chunk.len());
        for ch in chunk[..take].chars() {
            if ch == ' ' || ch == '\t' {
                out.push(ch);
            } else {
                return out;
            }
        }
        cursor += take;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::{Document, UTF8_BOM};
    use crate::io::CoreCommand;
    use crate::test_support::TestDir;
    use std::fs;

    fn indent_doc(text: &str, name: &str) -> (TestDir, std::path::PathBuf, Document) {
        let dir = TestDir::new("indent");
        let path = dir.file(name);
        fs::write(&path, text.as_bytes()).unwrap();
        let (doc, _) = Document::open_file(&path).unwrap();
        (dir, path, doc)
    }

    fn text_of(doc: &Document) -> String {
        doc.buffer().slice_text(0..doc.buffer().len_bytes()).unwrap()
    }

    #[test]
    fn newline_indent_follows_brace_level_and_outdents_before_close() {
        let text = "class C {\n  void M() {\n    int x;\n  }\n}\n";
        let (_dir, _path, mut doc) = indent_doc(text, "a.cs");
        // After line 0's `{` (offset 9), pressing Enter should insert "\n    ".
        doc.execute(CoreCommand::SetSelection { ranges: vec![9..9] }).unwrap();
        doc.execute(CoreCommand::InsertNewline).unwrap();
        assert_eq!(text_of(&doc), "class C {\n    \n  void M() {\n    int x;\n  }\n}\n");

        // Before `}` on line 3 (now shifted by 1), expecting dedent by one level.
        let shifted = text_of(&doc);
        let close_line = shifted.find("  }\n").unwrap();
        doc.execute(CoreCommand::SetSelection { ranges: vec![close_line..close_line] }).unwrap();
        doc.execute(CoreCommand::InsertNewline).unwrap();
        assert!(text_of(&doc).contains("\n\n    }\n"), "caret before '}}' outdents to column 0: {:?}", text_of(&doc));
    }

    #[test]
    fn lua_and_cpp_indent_and_style_detection() {
        let lua = "function f()\n\tlocal x = {\n\t\t1,\n\t}\nend\n";
        let buf = crate::buffer::TextBuffer::from_bytes("a.lua", lua.as_bytes()).unwrap();
        let engine = IndentEngine::new();
        assert_eq!(engine.detect_unit(&buf, 1), IndentUnit::Tabs);
        assert_eq!(engine.detect_unit(&buf, 0), IndentUnit::Spaces(4));
        let mut lex = LineLexCache::new();
        lex.reset(&buf);
        let after_open = lua.find("{\n").unwrap() + 1;
        assert_eq!(engine.indent_after_newline(&buf, &lex, 1, after_open).unwrap(), "\t");

        let cpp = "void f() {\n    if (x) {\n        y();\n    }\n}\n";
        let buf = crate::buffer::TextBuffer::from_bytes("a.cpp", cpp.as_bytes()).unwrap();
        let mut lex = LineLexCache::new();
        lex.reset(&buf);
        assert_eq!(engine.detect_unit(&buf, 1), IndentUnit::Spaces(4));
        assert_eq!(engine.indent_after_newline(&buf, &lex, 0, 10).unwrap(), "    ");
    }

    #[test]
    fn closing_bracket_alignment_and_explicit_indent_undo() {
        let text = "class C {\n    void M() {\n        \n    }\n}\n";
        let (_dir, _path, mut doc) = indent_doc(text, "b.cs");
        let caret = text.find("        \n").unwrap() + 8;
        doc.execute(CoreCommand::SetSelection { ranges: vec![caret..caret] }).unwrap();
        doc.execute(CoreCommand::InsertClosingBracket { ch: '}' }).unwrap();
        assert_eq!(text_of(&doc), "class C {\n    void M() {\n    }\n    }\n}\n");

        let before = doc.editor().undo_len();
        doc.execute(CoreCommand::SetSelection { ranges: vec![0..text_of(&doc).len()] }).unwrap();
        doc.execute(CoreCommand::IndentLines { direction: IndentDirection::In }).unwrap();
        assert_eq!(doc.editor().undo_len(), before + 1);
        let indented = text_of(&doc);
        assert!(indented.starts_with("    class C {\n"));
        doc.execute(CoreCommand::Undo).unwrap();
        assert_eq!(text_of(&doc), "class C {\n    void M() {\n    }\n    }\n}\n");
    }

    #[test]
    fn bom_mixed_endings_utf8_fidelity_through_assist_edits() {
        let mut original = String::from("\u{feff}");
        original.push_str("class C {\r\n  void M() {\n    string s = \"你好，世界\";\r\n  }\n}\n");
        let original = original.as_bytes();
        let dir = TestDir::new("indent-bom");
        let path = dir.file("bom.cs");
        fs::write(&path, original).unwrap();
        let (mut doc, _) = Document::open_file(&path).unwrap();
        let no_bom = doc.buffer().slice_text(0..doc.buffer().len_bytes()).unwrap();
        let before = doc.editor().undo_len();
        doc.execute(CoreCommand::SetSelection { ranges: vec![0..0] }).unwrap();
        doc.execute(CoreCommand::InsertText { text: "// 中文\n".into() }).unwrap();
        doc.execute(CoreCommand::ReplaceAll {
            options: crate::edit::FindOptions {
                query: "你好".into(),
                case_sensitive: true,
                whole_word: false,
                regex: false,
                selection_only: false,
            },
            replacement: "世界".into(),
        }).unwrap();
        assert_eq!(doc.editor().undo_len(), before + 2);
        doc.execute(CoreCommand::Undo).unwrap();
        doc.execute(CoreCommand::Undo).unwrap();
        assert_eq!(doc.buffer().slice_text(0..doc.buffer().len_bytes()).unwrap(), no_bom);
        doc.save_file().unwrap();
        let saved = fs::read(&path).unwrap();
        assert_eq!(&saved[..3], UTF8_BOM);
        assert_eq!(&saved[3..], &original[3..]);
        assert_eq!(doc.buffer().line_ending_map().len(), doc.buffer().rope().len_lines());
    }

    #[test]
    fn multi_cursor_newline_records_line_ending() {
        let text = "a\r\nb\nc\r\n";
        let (_dir, _path, mut doc) = indent_doc(text, "mc.cs");
        doc.execute(CoreCommand::SetSelection { ranges: vec![0..0, 5..5] }).unwrap();
        doc.execute(CoreCommand::InsertNewline).unwrap();
        let cmd = doc.editor().undo_stack().last_command().unwrap();
        let crate::edit::EditPayload::Batch(atomics) = &cmd.payload else { panic!("batch expected") };
        assert_eq!(atomics.len(), 2);
        assert!(atomics.iter().all(|a| a.line_ending == Some(LineEnding::CrLf)));
    }
}
