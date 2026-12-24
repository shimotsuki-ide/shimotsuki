//! Bounded bidirectional bracket matching with string/comment skipping.

use std::ops::Range;

use crate::buffer::TextBuffer;
use crate::edit::lex::{BracketKind, LexToken, LexTokenKind, LineLexCache};
use crate::edit::multi_cursor::step_grapheme_backward;
use crate::io::FileIoError;

pub const DEFAULT_SCAN_LIMIT_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "protocol", derive(serde::Serialize, serde::Deserialize, ts_rs::TS))]
pub enum BracketMatchStatus {
    Matched,
    Unmatched,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "protocol", derive(serde::Serialize, serde::Deserialize, ts_rs::TS))]
pub struct BracketMatch {
    pub kind: BracketKind,
    pub open: Option<Range<usize>>,
    pub close: Option<Range<usize>>,
    pub status: BracketMatchStatus,
    pub truncated: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct BracketMatcher {
    pub scan_limit_bytes: usize,
}

impl Default for BracketMatcher {
    fn default() -> Self {
        Self::new()
    }
}

impl BracketMatcher {
    pub fn new() -> Self {
        Self {
            scan_limit_bytes: DEFAULT_SCAN_LIMIT_BYTES,
        }
    }

    /// Resolve the bracket token at `offset` or immediately before it, then match.
    pub fn match_at(
        &self,
        buffer: &TextBuffer,
        lex: &LineLexCache,
        offset: usize,
    ) -> Result<Option<BracketMatch>, FileIoError> {
        buffer.slice_text(offset..offset)?; // char-boundary validation
        let Some((start_line, token)) = self.find_candidate(buffer, lex, offset) else {
            return Ok(None);
        };
        let cand_abs = lex.absolute_offset(buffer, start_line, &token);
        let (kind, is_open) = match token.kind {
            LexTokenKind::Open(k) => (k, true),
            LexTokenKind::Close(k) => (k, false),
            _ => return Ok(None),
        };
        if is_open {
            self.scan_forward(buffer, lex, start_line, cand_abs, &token, kind)
        } else {
            self.scan_backward(buffer, lex, start_line, cand_abs, &token, kind)
        }
        .map(Some)
    }

    /// Leading whitespace of the line containing the matching opener.
    pub fn opener_indent(
        &self,
        buffer: &TextBuffer,
        lex: &LineLexCache,
        offset: usize,
    ) -> Result<Option<String>, FileIoError> {
        let Some(matched) = self.match_at(buffer, lex, offset)? else {
            return Ok(None);
        };
        let Some(open) = matched.open else {
            return Ok(None);
        };
        let line = buffer.rope().byte_to_line(open.start);
        let slice = buffer.rope().line(line);
        let term_len = buffer
            .line_ending_map()
            .get(line)
            .map(|e| e.as_str().len())
            .unwrap_or(0);
        let content_len = slice.len_bytes().saturating_sub(term_len);
        let mut indent = String::new();
        let mut cursor = 0usize;
        for chunk in slice.chunks() {
            if cursor >= content_len {
                break;
            }
            let take = (content_len - cursor).min(chunk.len());
            for ch in chunk[..take].chars() {
                if ch == ' ' || ch == '\t' {
                    indent.push(ch);
                } else {
                    return Ok(Some(indent));
                }
            }
            cursor += take;
        }
        Ok(Some(indent))
    }

    fn find_candidate(
        &self,
        buffer: &TextBuffer,
        lex: &LineLexCache,
        offset: usize,
    ) -> Option<(usize, LexToken)> {
        let line = buffer.rope().byte_to_line(offset.min(buffer.len_bytes()));
        if let Some(token) = find_bracket_at(buffer, lex, line, offset) {
            return Some((line, token));
        }
        if offset == 0 {
            return None;
        }
        let prev = step_grapheme_backward(buffer, offset);
        let prev_line = buffer.rope().byte_to_line(prev);
        find_bracket_at(buffer, lex, prev_line, prev).map(|token| (prev_line, token))
    }

    fn scan_forward(
        &self,
        buffer: &TextBuffer,
        lex: &LineLexCache,
        start_line: usize,
        cand_abs: usize,
        cand: &LexToken,
        kind: BracketKind,
    ) -> Result<BracketMatch, FileIoError> {
        let open_range = cand_abs..cand_abs + cand.byte_len;
        let mut stack = vec![kind];
        let limit_end = cand_abs.saturating_add(self.scan_limit_bytes);
        for line in start_line..buffer.len_lines() {
            if buffer.rope().line_to_byte(line) > limit_end {
                return Ok(BracketMatch {
                    kind,
                    open: Some(open_range),
                    close: None,
                    status: BracketMatchStatus::Unmatched,
                    truncated: true,
                });
            }
            for token in lex.tokens_for_line(line) {
                if !token.in_code {
                    continue;
                }
                let abs = lex.absolute_offset(buffer, line, token);
                if abs <= cand_abs {
                    continue;
                }
                if abs.saturating_sub(cand_abs) > self.scan_limit_bytes {
                    return Ok(BracketMatch {
                        kind,
                        open: Some(open_range),
                        close: None,
                        status: BracketMatchStatus::Unmatched,
                        truncated: true,
                    });
                }
                match token.kind {
                    LexTokenKind::Open(k) => stack.push(k),
                    LexTokenKind::Close(k) => {
                        if stack.last() == Some(&k) {
                            stack.pop();
                            if stack.is_empty() {
                                return Ok(BracketMatch {
                                    kind,
                                    open: Some(open_range),
                                    close: Some(abs..abs + token.byte_len),
                                    status: BracketMatchStatus::Matched,
                                    truncated: false,
                                });
                            }
                        } else {
                            return Ok(BracketMatch {
                                kind,
                                open: Some(open_range),
                                close: None,
                                status: BracketMatchStatus::Unmatched,
                                truncated: false,
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(BracketMatch {
            kind,
            open: Some(open_range),
            close: None,
            status: BracketMatchStatus::Unmatched,
            truncated: false,
        })
    }

    fn scan_backward(
        &self,
        buffer: &TextBuffer,
        lex: &LineLexCache,
        start_line: usize,
        cand_abs: usize,
        cand: &LexToken,
        kind: BracketKind,
    ) -> Result<BracketMatch, FileIoError> {
        let close_range = cand_abs..cand_abs + cand.byte_len;
        let mut stack = vec![kind];
        let limit_start = cand_abs.saturating_sub(self.scan_limit_bytes);
        for line in (0..=start_line).rev() {
            if line + 1 < buffer.len_lines()
                && buffer.rope().line_to_byte(line + 1) < limit_start
            {
                return Ok(BracketMatch {
                    kind,
                    open: None,
                    close: None,
                    status: BracketMatchStatus::Unmatched,
                    truncated: true,
                });
            }
            for token in lex.tokens_for_line(line).iter().rev() {
                if !token.in_code {
                    continue;
                }
                let abs = lex.absolute_offset(buffer, line, token);
                if abs >= cand_abs {
                    continue;
                }
                if cand_abs.saturating_sub(abs) > self.scan_limit_bytes {
                    return Ok(BracketMatch {
                        kind,
                        open: None,
                        close: None,
                        status: BracketMatchStatus::Unmatched,
                        truncated: true,
                    });
                }
                match token.kind {
                    LexTokenKind::Close(k) => stack.push(k),
                    LexTokenKind::Open(k) => {
                        if stack.last() == Some(&k) {
                            stack.pop();
                            if stack.is_empty() {
                                return Ok(BracketMatch {
                                    kind,
                                    open: Some(abs..abs + token.byte_len),
                                    close: Some(close_range),
                                    status: BracketMatchStatus::Matched,
                                    truncated: false,
                                });
                            }
                        } else {
                            return Ok(BracketMatch {
                                kind,
                                open: None,
                                close: None,
                                status: BracketMatchStatus::Unmatched,
                                truncated: false,
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(BracketMatch {
            kind,
            open: None,
            close: None,
            status: BracketMatchStatus::Unmatched,
            truncated: false,
        })
    }
}

fn find_bracket_at(
    buffer: &TextBuffer,
    lex: &LineLexCache,
    line: usize,
    offset: usize,
) -> Option<LexToken> {
    lex.tokens_for_line(line)
        .iter()
        .copied()
        .find(|t| t.in_code && lex.absolute_offset(buffer, line, t) == offset && is_bracket(t.kind))
}

fn is_bracket(kind: LexTokenKind) -> bool {
    matches!(kind, LexTokenKind::Open(_) | LexTokenKind::Close(_))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::Document;
    use crate::io::{CoreCommand, CoreEvent};
    use crate::test_support::TestDir;
    use std::fs;

    fn match_doc(text: &str) -> (TestDir, std::path::PathBuf, Document) {
        let dir = TestDir::new("bracket");
        let path = dir.file("sample.cs");
        fs::write(&path, text.as_bytes()).unwrap();
        let (doc, _) = Document::open_file(&path).unwrap();
        (dir, path, doc)
    }

    #[test]
    fn cursor_positions_and_string_comment_skipping() {
        let text = "a{ ( [ ] ) } // }\n\"{ ( \"\n";
        let (_dir, _path, doc) = match_doc(text);
        let open_brace = text.find('{').unwrap();
        let close_brace = text.find('}').unwrap();
        let open_paren = text.find('(').unwrap();
        let close_paren = text.find(')').unwrap();
        // Cursor right after opener.
        let m = doc.bracket_match_at(open_brace + 1).unwrap().unwrap();
        assert_eq!(m.status, BracketMatchStatus::Matched);
        assert_eq!(m.open, Some(open_brace..open_brace + 1));
        assert_eq!(m.close, Some(close_brace..close_brace + 1));
        // Cursor right before closer.
        let m = doc.bracket_match_at(close_brace).unwrap().unwrap();
        assert_eq!(m.status, BracketMatchStatus::Matched);
        assert_eq!(m.close, Some(close_brace..close_brace + 1));
        // Cursor inside nested pair.
        let m = doc.bracket_match_at(open_paren).unwrap().unwrap();
        assert_eq!(m.kind, BracketKind::Paren);
        assert_eq!(m.close, Some(close_paren..close_paren + 1));
        // Brackets in comment and string are ignored.
        assert!(doc.bracket_match_at(text.find("// }").unwrap() + 3).unwrap().is_none());
        assert!(doc.bracket_match_at(text.find("\"{ ( \"").unwrap() + 1).unwrap().is_none());
    }

    #[test]
    fn unmatched_cross_mismatch_and_scan_limit() {
        let text = "([)]\n{ open\n";
        let (_dir, _path, doc) = match_doc(text);
        let m = doc.bracket_match_at(0).unwrap().unwrap();
        assert_eq!(m.status, BracketMatchStatus::Unmatched);
        assert_eq!(m.close, None);
        let m = doc.bracket_match_at(text.find('{').unwrap()).unwrap().unwrap();
        assert_eq!(m.status, BracketMatchStatus::Unmatched);
        assert_eq!(m.close, None);
        assert!(!m.truncated);

        let mut bounded = BracketMatcher::new();
        bounded.scan_limit_bytes = 4;
        let buf = crate::buffer::TextBuffer::from_bytes("limit.cs", b"{\n...\n...\n}").unwrap();
        let mut lex = LineLexCache::new();
        lex.reset(&buf);
        let m = bounded.match_at(&buf, &lex, 0).unwrap().unwrap();
        assert_eq!(m.status, BracketMatchStatus::Unmatched);
        assert!(m.truncated);
        assert_eq!(m.close, None);
    }

    #[test]
    fn query_event_and_jump_to_matching_bracket() {
        let text = "if (x) { y; }\n";
        let (_dir, _path, mut doc) = match_doc(text);
        let open = text.find('(').unwrap();
        let close = text.find(')').unwrap();
        doc.execute(CoreCommand::SetSelection { ranges: vec![open + 1..open + 1] }).unwrap();
        let events = doc.execute(CoreCommand::QueryBracketMatch { offset: open + 1 }).unwrap();
        assert!(events.iter().any(|e| matches!(e,
            CoreEvent::BracketMatchResult { matched: Some(m), .. }
                if m.status == BracketMatchStatus::Matched && m.close == Some(close..close + 1))));
        let events = doc.execute(CoreCommand::JumpToMatchingBracket).unwrap();
        assert!(events.iter().any(|e| matches!(e, CoreEvent::SelectionChanged { cursors }
            if cursors.last().unwrap().head == close)));
        assert_eq!(doc.editor().selection().primary().head, close);
    }

    #[test]
    fn opener_indent_returns_opener_line_whitespace() {
        let text = "class C {\n    void M() {\n        int x;\n    }\n}\n";
        let buf = crate::buffer::TextBuffer::from_bytes("indent.cs", text.as_bytes()).unwrap();
        let mut lex = LineLexCache::new();
        lex.reset(&buf);
        let outer_close = text.rfind('}').unwrap();
        let indent = BracketMatcher::new().opener_indent(&buf, &lex, outer_close).unwrap().unwrap();
        assert_eq!(indent, "");
        let inner_close = text.find("    }").unwrap() + 4;
        let indent = BracketMatcher::new().opener_indent(&buf, &lex, inner_close).unwrap().unwrap();
        assert_eq!(indent, "    ");
    }
}
