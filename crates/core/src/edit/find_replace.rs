//! Case/word/regex/selection-aware find & replace producing descending `TextEdit`s.

use std::collections::HashSet;
use std::ops::Range;

use regex::{Regex, RegexBuilder};

use crate::buffer::{TextBuffer, TextEdit};
use crate::io::{FileIoError, IoErrorCode, IoStage};

pub const MAX_FIND_MATCHES: usize = 10_000;
/// Above this domain size we scan rope chunks with a carry window instead of
/// materializing a full-buffer String (important on 10MB files).
const CHUNKED_DOMAIN_THRESHOLD: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "protocol", derive(serde::Serialize, serde::Deserialize, ts_rs::TS))]
pub struct FindOptions {
    pub query: String,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
    /// Restrict search to the primary cursor's selection.
    pub selection_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindMatch {
    pub range: Range<usize>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindResult {
    pub matches: Vec<Range<usize>>,
    pub total: usize,
    pub truncated: bool,
}

pub struct FindReplaceEngine;

fn invalid_pattern(buffer: &TextBuffer, message: impl Into<String>) -> FileIoError {
    FileIoError::new(
        buffer.path(),
        IoStage::Buffer,
        IoErrorCode::InvalidPattern,
        message,
    )
}

fn compile(buffer: &TextBuffer, options: &FindOptions) -> Result<Regex, FileIoError> {
    if options.query.is_empty() {
        return Err(invalid_pattern(buffer, "find query must not be empty"));
    }
    let pattern = if options.regex {
        options.query.clone()
    } else {
        regex::escape(&options.query)
    };
    RegexBuilder::new(&pattern)
        .case_insensitive(!options.case_sensitive)
        .unicode(true)
        .build()
        .map_err(|err| invalid_pattern(buffer, format!("invalid search pattern: {err}")))
}

pub fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

/// Check whole-word boundaries by stepping exactly one UTF-8 char on each side
/// via bounded rope slicing, matching sub-2 `SelectionSet::select_word`
/// semantics (`is_alphanumeric() || '_'`). O(1) on arbitrarily long lines.
fn whole_word_ok(
    buffer: &TextBuffer,
    domain: Range<usize>,
    start: usize,
    end: usize,
) -> Result<bool, FileIoError> {
    let left = if start > domain.start {
        let prev = char_before_start(buffer, start, domain.start);
        if prev >= domain.start && prev < start {
            buffer.slice_text(prev..start)?.chars().next_back()
        } else {
            None
        }
    } else {
        None
    };
    let right = if end < domain.end {
        let next = char_after_end(buffer, end, domain.end);
        if next > end {
            buffer.slice_text(end..next)?.chars().next()
        } else {
            None
        }
    } else {
        None
    };
    Ok(!left.is_some_and(is_word_char) && !right.is_some_and(is_word_char))
}

/// End offset of the first UTF-8 char at `offset`, bounded by `limit`.
fn char_after_end(buffer: &TextBuffer, offset: usize, limit: usize) -> usize {
    if offset >= limit {
        return offset;
    }
    match buffer.rope().byte_slice(offset..limit).chars().next() {
        Some(ch) => offset + ch.len_utf8(),
        None => offset,
    }
}

/// Start offset of the last UTF-8 char before `offset`, bounded below by
/// `limit` (a real domain boundary). O(log N) rope index lookup, no line clone.
fn char_before_start(buffer: &TextBuffer, offset: usize, limit: usize) -> usize {
    let rope = buffer.rope();
    let chars = rope.byte_to_char(offset);
    if chars == 0 {
        return limit;
    }
    rope.char_to_byte(chars - 1).max(limit)
}

/// Detect unescaped `^` / `$` anchors outside character classes so chunked
/// scanning can reject anchor matches at artificial chunk boundaries.
fn anchor_flags(pattern: &str) -> (bool, bool) {
    let mut caret = false;
    let mut dollar = false;
    let mut escaped = false;
    let mut in_class = false;
    for ch in pattern.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '[' => in_class = true,
            ']' => in_class = false,
            '^' if !in_class => caret = true,
            '$' if !in_class => dollar = true,
            _ => {}
        }
    }
    (caret, dollar)
}

impl FindReplaceEngine {
    pub fn find_all(buffer: &TextBuffer, options: &FindOptions) -> Result<FindResult, FileIoError> {
        Self::find_all_in_range(buffer, options, None)
    }

    /// Find with an explicit search domain (used when `selection_only == true`).
    pub fn find_all_in_range(
        buffer: &TextBuffer,
        options: &FindOptions,
        explicit_domain: Option<Range<usize>>,
    ) -> Result<FindResult, FileIoError> {
        let re = compile(buffer, options)?;
        let domain = resolve_domain(buffer, options, explicit_domain)?;
        let mut matches = Vec::new();
        let mut total = 0usize;
        let anchors = if options.regex {
            anchor_flags(&options.query)
        } else {
            (false, false) // literal query is regex-escaped: no anchors
        };
        if domain.end - domain.start <= CHUNKED_DOMAIN_THRESHOLD {
            let text = buffer.slice_text(domain.clone())?;
            let mut seen_starts = HashSet::new();
            scan_segment(
                buffer, &re, options, &domain, domain.start, &text, anchors,
                &mut seen_starts, &mut matches, &mut total,
            )?;
        } else {
            let mut carry = String::new();
            let mut seen_starts = HashSet::new();
            let window = (options.query.len() * 8 + 256).clamp(256, 8192);
            let rope_slice = buffer.rope().byte_slice(domain.clone());
            let mut cursor = domain.start;
            for chunk in rope_slice.chunks() {
                let chunk_start = cursor;
                let chunk_end = chunk_start + chunk.len();
                let mut base = String::with_capacity(carry.len() + chunk.len());
                base.push_str(&carry);
                base.push_str(chunk);
                let carry_start = chunk_start.saturating_sub(carry.len());

                // Keep >=1 char of context outside artificial carry/chunk edges
                // (truncating only at real domain boundaries) so `^` / `$` can
                // never match at an artificial boundary while non-anchor
                // alternation branches still complete across the boundary.
                let pre_start = if carry_start > domain.start {
                    char_before_start(buffer, carry_start, domain.start)
                } else {
                    carry_start
                };
                let post_end = if chunk_end < domain.end {
                    char_after_end(buffer, chunk_end, domain.end)
                } else {
                    chunk_end
                };
                let mut hay = String::with_capacity(
                    (carry_start - pre_start) + base.len() + (post_end - chunk_end),
                );
                if pre_start < carry_start {
                    hay.push_str(&buffer.slice_text(pre_start..carry_start)?);
                }
                hay.push_str(&base);
                if post_end > chunk_end {
                    hay.push_str(&buffer.slice_text(chunk_end..post_end)?);
                }
                // `pre_start` is monotonic across chunks, so starts older than
                // this window can never recur in a later segment.
                seen_starts.retain(|&s| s >= pre_start);
                scan_segment(
                    buffer, &re, options, &domain, pre_start, &hay, anchors,
                    &mut seen_starts, &mut matches, &mut total,
                )?;
                let keep = base.len().min(window);
                let mut tail = base.len() - keep;
                while tail < base.len() && !base.is_char_boundary(tail) {
                    tail += 1;
                }
                carry = base[tail..].to_string();
                cursor = chunk_end;
            }
        }
        Ok(FindResult {
            truncated: total > matches.len(),
            total,
            matches,
        })
    }

    pub fn replace_all_edits(
        buffer: &TextBuffer,
        options: &FindOptions,
        replacement: &str,
    ) -> Result<Vec<TextEdit>, FileIoError> {
        Self::replace_all_edits_in_range(buffer, options, replacement, None)
    }

    pub fn replace_all_edits_in_range(
        buffer: &TextBuffer,
        options: &FindOptions,
        replacement: &str,
        explicit_domain: Option<Range<usize>>,
    ) -> Result<Vec<TextEdit>, FileIoError> {
        let re = compile(buffer, options)?;
        let result = Self::find_all_in_range(buffer, options, explicit_domain)?;
        let mut edits = Vec::with_capacity(result.matches.len());
        for range in result.matches {
            let text = expand_replacement(buffer, &re, options, &range, replacement)?;
            edits.push(TextEdit { range, text });
        }
        edits.sort_by(|a, b| b.range.start.cmp(&a.range.start));
        Ok(edits)
    }

    pub fn replace_next_edit(
        buffer: &TextBuffer,
        options: &FindOptions,
        replacement: &str,
        from_offset: usize,
        wrap_around: bool,
    ) -> Result<Option<TextEdit>, FileIoError> {
        Self::replace_next_edit_in_range(
            buffer,
            options,
            replacement,
            from_offset,
            wrap_around,
            None,
        )
    }

    pub fn replace_next_edit_in_range(
        buffer: &TextBuffer,
        options: &FindOptions,
        replacement: &str,
        from_offset: usize,
        wrap_around: bool,
        explicit_domain: Option<Range<usize>>,
    ) -> Result<Option<TextEdit>, FileIoError> {
        let re = compile(buffer, options)?;
        let result = Self::find_all_in_range(buffer, options, explicit_domain)?;
        let target = result
            .matches
            .iter()
            .find(|r| r.start >= from_offset)
            .or_else(|| if wrap_around { result.matches.first() } else { None })
            .cloned();
        let Some(range) = target else {
            return Ok(None);
        };
        let text = expand_replacement(buffer, &re, options, &range, replacement)?;
        Ok(Some(TextEdit { range, text }))
    }

    /// Convenience constructor for `FindMatch` view data.
    pub fn describe(buffer: &TextBuffer, range: Range<usize>) -> Result<FindMatch, FileIoError> {
        Ok(FindMatch {
            text: buffer.slice_text(range.clone())?,
            range,
        })
    }
}

fn resolve_domain(
    buffer: &TextBuffer,
    options: &FindOptions,
    explicit_domain: Option<Range<usize>>,
) -> Result<Range<usize>, FileIoError> {
    let domain = if options.selection_only {
        explicit_domain.unwrap_or(0..buffer.len_bytes())
    } else {
        0..buffer.len_bytes()
    };
    buffer.slice_text(domain.start..domain.start)?;
    buffer.slice_text(domain.end..domain.end)?;
    if domain.start > domain.end {
        return Err(FileIoError::new(
            buffer.path(),
            IoStage::Buffer,
            IoErrorCode::InvalidRange,
            "find domain start > end",
        ));
    }
    Ok(domain)
}

#[allow(clippy::too_many_arguments)]
fn scan_segment(
    buffer: &TextBuffer,
    re: &Regex,
    options: &FindOptions,
    domain: &Range<usize>,
    hay_start: usize,
    hay: &str,
    (has_caret, has_dollar): (bool, bool),
    seen_starts: &mut HashSet<usize>,
    matches: &mut Vec<Range<usize>>,
    total: &mut usize,
) -> Result<(), FileIoError> {
    for m in re.find_iter(hay) {
        if m.start() == m.end() {
            return Err(invalid_pattern(buffer, "zero-width matches are not allowed"));
        }
        let start = hay_start + m.start();
        let end = hay_start + m.end();
        if start < domain.start || end > domain.end {
            continue;
        }
        // `^` / `$` must only anchor at the real domain boundaries, never at
        // an artificial carry/chunk edge.
        if has_caret && m.start() == 0 && start != domain.start {
            continue;
        }
        if has_dollar && m.end() == hay.len() && end != domain.end {
            continue;
        }
        // Adjacent segments overlap by carry + 1 context char on each side;
        // deduplicate by absolute match start instead of dropping edge hits.
        if seen_starts.contains(&start) {
            continue;
        }
        if options.whole_word && !whole_word_ok(buffer, domain.clone(), start, end)? {
            continue;
        }
        seen_starts.insert(start);
        *total += 1;
        if matches.len() < MAX_FIND_MATCHES {
            matches.push(start..end);
        }
    }
    Ok(())
}

fn expand_replacement(
    buffer: &TextBuffer,
    re: &Regex,
    options: &FindOptions,
    range: &Range<usize>,
    replacement: &str,
) -> Result<String, FileIoError> {
    if !options.regex {
        return Ok(replacement.to_string());
    }
    let matched = buffer.slice_text(range.clone())?;
    let Some(caps) = re.captures(&matched) else {
        return Ok(replacement.to_string());
    };
    let mut out = String::new();
    caps.expand(replacement, &mut out);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::Document;
    use crate::io::{CoreCommand, CoreEvent, IoErrorCode};
    use crate::test_support::{set_readonly, TestDir};
    use std::fs;
    use std::sync::mpsc;

    fn opts(query: &str, case_sensitive: bool, whole_word: bool, regex: bool, selection_only: bool) -> FindOptions {
        FindOptions {
            query: query.into(),
            case_sensitive,
            whole_word,
            regex,
            selection_only,
        }
    }

    fn find_doc(text: &str) -> (TestDir, std::path::PathBuf, Document) {
        let dir = TestDir::new("find");
        let path = dir.file("sample.cs");
        fs::write(&path, text.as_bytes()).unwrap();
        let (doc, _) = Document::open_file(&path).unwrap();
        (dir, path, doc)
    }

    fn text_of(doc: &Document) -> String {
        doc.buffer().slice_text(0..doc.buffer().len_bytes()).unwrap()
    }

    #[test]
    fn four_switches_orthogonal_and_unicode_boundaries() {
        let text = "Foo foo FOO 中文，全角（Foo） foo_bar";
        let (_, _, mut doc) = find_doc(text);

        let insensitive = doc.find_all(&opts("foo", false, false, false, false)).unwrap();
        assert_eq!(insensitive.total, 5);
        assert_eq!(insensitive.matches.len(), 5);
        let sensitive = doc.find_all(&opts("foo", true, false, false, false)).unwrap();
        assert_eq!(sensitive.total, 2);
        let word = doc.find_all(&opts("foo", false, true, false, false)).unwrap();
        assert_eq!(word.total, 4, "foo_bar excluded by whole word");
        let regex = doc.find_all(&opts("F[o]+", true, false, true, false)).unwrap();
        assert_eq!(regex.total, 2, "Foo and FOO");

        // CJK / fullwidth query must land on UTF-8 char boundaries.
        let cjk = doc.find_all(&opts("文，全", true, false, false, false)).unwrap();
        assert_eq!(cjk.total, 1);
        let r = cjk.matches[0].clone();
        assert_eq!(doc.buffer().slice_text(r).unwrap(), "文，全");

        // selection_only restricts every hit to the primary selection.
        let start = text.find("中文").unwrap();
        let end = text.find("foo_bar").unwrap();
        doc.execute(CoreCommand::SetSelection { ranges: vec![start..end] }).unwrap();
        let in_sel = doc.find_all(&opts("foo", false, false, false, true)).unwrap();
        assert_eq!(in_sel.total, 1);
        assert!(in_sel.matches.iter().all(|r| r.start >= start && r.end <= end));
    }

    #[test]
    fn regex_captures_and_literal_dollar_one() {
        let text = "a=1, b=22, 中文=3";
        let buf = crate::buffer::TextBuffer::from_bytes("r.cs", text.as_bytes()).unwrap();
        let re_opts = opts(r"(\w+)=(\d+)", true, false, true, false);
        let edits = FindReplaceEngine::replace_all_edits(&buf, &re_opts, "${2}:$1").unwrap();
        let mut clone = buf.clone();
        clone.apply_edits(edits).unwrap();
        assert_eq!(clone.slice_text(0..clone.len_bytes()).unwrap(), "1:a, 22:b, 3:中文");

        let literal_opts = opts("a=1", true, false, false, false);
        let edits = FindReplaceEngine::replace_all_edits(&buf, &literal_opts, "$1").unwrap();
        let mut clone = buf.clone();
        clone.apply_edits(edits).unwrap();
        assert_eq!(clone.slice_text(0..clone.len_bytes()).unwrap(), "$1, b=22, 中文=3");
    }

    #[test]
    fn replace_all_is_one_undo_unit_and_readonly_split() {
        let text = "你好，世界！Foo，Foo";
        let (_dir, path, mut doc) = find_doc(text);
        let (tx, _rx) = mpsc::channel();
        doc.set_event_sender(tx);
        let base_undo = doc.editor().undo_len();
        let options = opts("Foo", false, false, false, false);
        let events = doc.execute(CoreCommand::ReplaceAll {
            options: options.clone(),
            replacement: "全角（替）".into(),
        }).unwrap();
        assert!(events.iter().any(|e| matches!(e, CoreEvent::TextChanged { .. })));
        assert_eq!(doc.editor().undo_len(), base_undo + 1);
        assert_eq!(text_of(&doc), "你好，世界！全角（替），全角（替）");
        doc.execute(CoreCommand::Undo).unwrap();
        assert_eq!(text_of(&doc), text);
        doc.execute(CoreCommand::Redo).unwrap();
        assert_eq!(text_of(&doc), "你好，世界！全角（替），全角（替）");

        // ReplaceNext also goes through UndoStack.
        let before = doc.editor().undo_len();
        doc.execute(CoreCommand::ReplaceNext {
            options: opts("全角（替）", true, false, false, false),
            replacement: "X".into(),
            wrap_around: true,
        }).unwrap();
        assert_eq!(doc.editor().undo_len(), before + 1);

        doc.save_file().unwrap();
        set_readonly(&path, true);
        let (mut ro, _) = Document::open_file(&path).unwrap();
        let (tx, rx) = mpsc::channel();
        ro.set_event_sender(tx);
        assert!(ro.execute(CoreCommand::Find { options: opts("全角（替）", true, false, false, false) }).unwrap().iter()
            .any(|e| matches!(e, CoreEvent::FindResult { total: 1, .. })));
        for cmd in [
            CoreCommand::ReplaceAll { options: opts("X", true, false, false, false), replacement: "Y".into() },
            CoreCommand::ReplaceNext { options: opts("X", true, false, false, false), replacement: "Y".into(), wrap_around: false },
        ] {
            let err = ro.execute(cmd).unwrap_err();
            assert_eq!(err.code(), IoErrorCode::ReadOnly);
            assert!(err.events().iter().any(|e| matches!(e, CoreEvent::ReadOnlyWriteRejected { .. })));
        }
        assert!(rx.try_iter().any(|e| matches!(e, CoreEvent::ReadOnlyWriteRejected { .. })));
        set_readonly(&path, false);
    }

    #[test]
    fn invalid_patterns_and_max_matches_truncation() {
        let text = "a".repeat(10_005);
        let (_, _, mut doc) = find_doc(&text);
        let (tx, rx) = mpsc::channel();
        doc.set_event_sender(tx);
        for bad in [
            opts("", false, false, false, false),
            opts("[", true, false, true, false),
            opts("^", true, false, true, false),
        ] {
            let err = doc.execute(CoreCommand::Find { options: bad }).unwrap_err();
            assert_eq!(err.code(), IoErrorCode::InvalidPattern);
            assert!(err.events().iter().any(|e| matches!(e, CoreEvent::IoError { code: IoErrorCode::InvalidPattern, .. })));
        }
        assert!(rx.try_iter().any(|e| matches!(e, CoreEvent::IoError { code: IoErrorCode::InvalidPattern, .. })));
        assert_eq!(text_of(&doc), text);

        let result = doc.find_all(&opts("a", true, false, false, false)).unwrap();
        assert_eq!(result.matches.len(), MAX_FIND_MATCHES);
        assert_eq!(result.total, 10_005);
        assert!(result.truncated);
    }

    #[test]
    fn whole_word_cjk_adjacency_rejects_word_matches() {
        // '文' is 3 bytes and is_alphanumeric() == true; a fixed 4-byte window
        // would cut it mid-char and silently drop the boundary check.
        let text = "中文foo 中文 bar";
        let buf = crate::buffer::TextBuffer::from_bytes("cjk-word.cs", text.as_bytes()).unwrap();
        let word_foo = opts("foo", true, true, false, false);
        assert_eq!(FindReplaceEngine::find_all(&buf, &word_foo).unwrap().total, 0);
        let foo_at = text.find("foo").unwrap();
        assert_eq!(FindReplaceEngine::find_all(&buf, &opts("foo", true, false, false, false)).unwrap().matches,
            vec![foo_at..foo_at + 3]);
        let bar_at = text.find("bar").unwrap();
        assert_eq!(FindReplaceEngine::find_all(&buf, &opts("bar", true, true, false, false)).unwrap().matches,
            vec![bar_at..bar_at + 3]);

        let text2 = "中文，foo，中文";
        let buf2 = crate::buffer::TextBuffer::from_bytes("cjk-punct.cs", text2.as_bytes()).unwrap();
        let at = text2.find("foo").unwrap();
        assert_eq!(FindReplaceEngine::find_all(&buf2, &word_foo).unwrap().matches,
            vec![at..at + 3], "fullwidth punctuation is not a word char");
    }

    #[test]
    fn chunked_search_cross_chunk_matches_and_domain_anchors() {
        let needle = "ZZNEEDLEZZ";
        let mut text = "a".repeat(1_200_000);
        let boundaries = {
            let rope = ropey::Rope::from_str(&text);
            let mut v = Vec::new();
            let mut cur = 0usize;
            for chunk in rope.chunks() {
                cur += chunk.len();
                v.push(cur);
            }
            v
        };
        let pos = boundaries
            .iter()
            .copied()
            .map(|b| b - 4)
            .find(|&p| {
                text.replace_range(p..p + needle.len(), needle);
                let rope = ropey::Rope::from_str(&text);
                let mut cur = 0usize;
                let crosses = rope.chunks().any(|chunk| {
                    cur += chunk.len();
                    cur > p && cur < p + needle.len()
                });
                text.replace_range(p..p + needle.len(), &"a".repeat(needle.len()));
                crosses
            })
            .expect("a rope chunk boundary must cross the needle");
        text.replace_range(pos..pos + needle.len(), needle);

        let buf = crate::buffer::TextBuffer::from_bytes("chunk.cs", text.as_bytes()).unwrap();
        let literal = opts(needle, true, false, false, false);
        let result = FindReplaceEngine::find_all(&buf, &literal).unwrap();
        assert_eq!(result.total, 1, "cross-chunk literal must be found");
        assert_eq!(result.matches, vec![pos..pos + needle.len()]);
        // 'a' on both sides is a word char, so whole_word must reject the hit.
        assert_eq!(FindReplaceEngine::find_all(&buf, &opts(needle, true, true, false, false)).unwrap().total, 0);
        let edits = FindReplaceEngine::replace_all_edits(&buf, &literal, "QQQQ").unwrap();
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].range, pos..pos + needle.len());

        let plain = "a".repeat(1_200_000);
        let anchor_buf = crate::buffer::TextBuffer::from_bytes("anchor.cs", plain.as_bytes()).unwrap();
        let dollar = FindOptions {
            query: "a$".into(),
            case_sensitive: true,
            whole_word: false,
            regex: true,
            selection_only: false,
        };
        let result = FindReplaceEngine::find_all(&anchor_buf, &dollar).unwrap();
        assert_eq!(result.total, 1, "$ must only anchor at real domain end");
        assert_eq!(result.matches, vec![1_199_999..1_200_000]);
        let caret = FindOptions {
            query: "^a".into(),
            ..dollar
        };
        let result = FindReplaceEngine::find_all(&anchor_buf, &caret).unwrap();
        assert_eq!(result.total, 1, "^ must only anchor at real domain start");
        assert_eq!(result.matches, vec![0..1]);
    }

    fn first_chunk_boundary(text: &str) -> usize {
        let rope = ropey::Rope::from_str(text);
        let mut cur = 0usize;
        for chunk in rope.chunks() {
            cur += chunk.len();
            if cur > 1024 {
                return cur;
            }
        }
        panic!("text too short for chunk boundary");
    }

    #[test]
    fn chunked_hybrid_anchor_regex_preserves_non_anchor_branches() {
        // Repro 1: `$` at artificial chunk end must not reject `ZZ` just before it.
        let mut text = "a".repeat(1_200_000);
        let boundary = first_chunk_boundary(&text);
        let zz_at = boundary - 2;
        text.replace_range(zz_at..boundary, "ZZ");
        let buf = crate::buffer::TextBuffer::from_bytes("hybrid-dollar.cs", text.as_bytes()).unwrap();
        let options = opts("a$|ZZ", true, false, true, false);
        let result = FindReplaceEngine::find_all(&buf, &options).unwrap();
        assert_eq!(result.total, 2, "both real `$` hit and non-anchor `ZZ` branch must survive");
        assert_eq!(result.matches, vec![zz_at..boundary, 1_199_999..1_200_000]);

        // Repro 2: `^` at artificial carry start must not reject `Z{400}` starting there.
        let mut text = "a".repeat(1_200_000);
        let boundary = first_chunk_boundary(&text);
        let carry = (9 * 8 + 256).clamp(256, 8192); // query "^a|Z{400}".len() == 9
        let z_start = boundary - carry;
        let z_end = z_start + 400;
        text.replace_range(z_start..z_end, &"Z".repeat(400));
        let buf = crate::buffer::TextBuffer::from_bytes("hybrid-caret.cs", text.as_bytes()).unwrap();
        let options = opts("^a|Z{400}", true, false, true, false);
        let result = FindReplaceEngine::find_all(&buf, &options).unwrap();
        assert_eq!(result.total, 2, "both real `^` hit and non-anchor `Z{{400}}` branch must survive");
        assert_eq!(result.matches, vec![0..1, z_start..z_end]);
    }

    #[test]
    fn chunked_selection_domain_anchors_and_long_query() {
        let text = "a".repeat(1_200_000);
        let buf = crate::buffer::TextBuffer::from_bytes("domain.cs", text.as_bytes()).unwrap();
        let domain = 100..1_199_900;
        let caret = opts("^a", true, false, true, true);
        let result = FindReplaceEngine::find_all_in_range(&buf, &caret, Some(domain.clone())).unwrap();
        assert_eq!(result.matches, vec![100..101], "domain `^` only at domain.start");
        let dollar = opts("a$", true, false, true, true);
        let result = FindReplaceEngine::find_all_in_range(&buf, &dollar, Some(domain.clone())).unwrap();
        assert_eq!(result.matches, vec![1_199_899..1_199_900], "domain `$` only at domain.end");

        // 301-byte query straddling a rope chunk boundary with carry window >= 2664.
        let mut text = "a".repeat(1_200_000);
        let boundary = first_chunk_boundary(&text);
        let needle = "Q".repeat(301);
        let at = boundary - 150;
        text.replace_range(at..at + needle.len(), &needle);
        let buf = crate::buffer::TextBuffer::from_bytes("long-query.cs", text.as_bytes()).unwrap();
        let result = FindReplaceEngine::find_all(&buf, &opts(&needle, true, false, false, false)).unwrap();
        assert_eq!(result.total, 1);
        assert_eq!(result.matches, vec![at..at + needle.len()]);
    }

    #[test]
    fn ten_mb_single_line_find_is_bounded() {
        use std::time::Instant;
        let query = opts("ZZUNIQUEZZ", true, false, false, false);
        let text = "a".repeat(10 * 1024 * 1024);
        let buf = crate::buffer::TextBuffer::from_bytes("single-line-10mb.cs", text.as_bytes()).unwrap();
        let started = Instant::now();
        let result = FindReplaceEngine::find_all(&buf, &query).unwrap();
        let elapsed = started.elapsed();
        assert_eq!(result.total, 0);
        assert!(
            elapsed.as_millis() < 500,
            "10MB single-line miss took {}ms (O(N^2) regression)",
            elapsed.as_millis()
        );

        let mut text = text;
        let at = text.len() - 64;
        text.replace_range(at..at + 10, "ZZUNIQUEZZ");
        let buf = crate::buffer::TextBuffer::from_bytes("single-line-10mb-hit.cs", text.as_bytes()).unwrap();
        let started = Instant::now();
        let result = FindReplaceEngine::find_all(&buf, &query).unwrap();
        let elapsed = started.elapsed();
        assert_eq!(result.matches, vec![at..at + 10]);
        assert!(
            elapsed.as_millis() < 500,
            "10MB single-line hit took {}ms (O(N^2) regression)",
            elapsed.as_millis()
        );
    }
}
