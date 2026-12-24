//! Per-line line-ending index for mixed CRLF/LF preservation.

use ropey::{Rope, RopeSlice};

/// Line ending of a single physical line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "protocol", derive(serde::Serialize, serde::Deserialize, ts_rs::TS))]
pub enum LineEnding {
    CrLf,
    Lf,
    None,
}

impl LineEnding {
    /// Byte sequence to append for a new line with this ending.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CrLf => "\r\n",
            Self::Lf => "\n",
            Self::None => "",
        }
    }
}

/// Index of line endings, `len() == rope.len_lines()`.
///
/// Ropey counts a trailing line break as producing one more (empty) line and
/// counts an empty rope as one empty line; the map mirrors that indexing so
/// line indices are interchangeable with `Rope::line` / `Rope::byte_to_line`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineEndingMap {
    endings: Vec<LineEnding>,
}

impl Default for LineEndingMap {
    fn default() -> Self {
        Self {
            endings: vec![LineEnding::None],
        }
    }
}

fn scan_line(line: &str) -> LineEnding {
    if let Some(without_lf) = line.strip_suffix('\n') {
        if without_lf.ends_with('\r') {
            LineEnding::CrLf
        } else {
            LineEnding::Lf
        }
    } else {
        LineEnding::None
    }
}

/// Scan a single rope line via its chunks, avoiding a per-line String allocation.
fn scan_rope_line(line: RopeSlice<'_>) -> LineEnding {
    let chunks: Vec<&str> = line.chunks().collect();
    let mut rev = chunks.iter().rev().copied();
    let Some(last) = rev.next() else {
        return LineEnding::None;
    };
    if !last.ends_with('\n') {
        return LineEnding::None;
    }
    let bytes = last.as_bytes();
    if bytes.len() >= 2 && bytes[bytes.len() - 2] == b'\r' {
        LineEnding::CrLf
    } else if last == "\n" && rev.next().is_some_and(|prev| prev.ends_with('\r')) {
        LineEnding::CrLf
    } else {
        LineEnding::Lf
    }
}

impl LineEndingMap {
    /// Build the map by scanning a `&str` line by line.
    pub fn from_text(text: &str) -> Self {
        let mut endings: Vec<LineEnding> = text.split_inclusive('\n').map(scan_line).collect();
        if endings.is_empty() || text.ends_with('\n') {
            endings.push(LineEnding::None);
        }
        Self { endings }
    }

    /// Build the map from a rope by scanning each rope line without allocating
    /// a full-text `String` (important for 10MB files).
    pub fn from_rope(rope: &Rope) -> Self {
        let mut endings = Vec::with_capacity(rope.len_lines());
        for i in 0..rope.len_lines() {
            endings.push(scan_rope_line(rope.line(i)));
        }
        Self { endings }
    }

    pub fn get(&self, line: usize) -> Option<LineEnding> {
        self.endings.get(line).copied()
    }

    pub fn len(&self) -> usize {
        self.endings.len()
    }

    pub fn is_empty(&self) -> bool {
        self.endings.is_empty()
    }

    pub(crate) fn estimate_bytes(&self) -> usize {
        self.endings.capacity() * std::mem::size_of::<LineEnding>()
    }

    /// Dominant concrete ending (`CrLf` / `Lf`); all-`None` returns the
    /// platform default (`CrLf` on Windows, `Lf` elsewhere).
    pub fn dominant(&self) -> LineEnding {
        let mut crlf = 0usize;
        let mut lf = 0usize;
        for ending in &self.endings {
            match ending {
                LineEnding::CrLf => crlf += 1,
                LineEnding::Lf => lf += 1,
                LineEnding::None => {}
            }
        }
        if crlf == 0 && lf == 0 {
            return if cfg!(windows) {
                LineEnding::CrLf
            } else {
                LineEnding::Lf
            };
        }
        if crlf >= lf {
            LineEnding::CrLf
        } else {
            LineEnding::Lf
        }
    }

    /// Ending to use when opening a new line after `line`: keep that line's
    /// ending if concrete, otherwise use `dominant()`.
    pub fn ending_for_new_line(&self, line: usize) -> LineEnding {
        match self.get(line) {
            Some(LineEnding::CrLf | LineEnding::Lf) => self.get(line).unwrap(),
            _ => self.dominant(),
        }
    }

    /// Recompute the index for lines `start_line..end_line` of `text`, keeping
    /// unaffected prefix/suffix entries and adjusting for line-count changes.
    pub fn rebuild_range(&mut self, text: &str, start_line: usize, end_line: usize) {
        let fresh = Self::from_text(text);
        let old_len = self.endings.len();
        let start = start_line.min(old_len).min(fresh.len());
        let end = end_line.max(start).min(old_len);
        let mut out = Vec::with_capacity(fresh.len());
        out.extend_from_slice(&self.endings[..start]);
        let fresh_start = start.min(fresh.len());
        let fresh_end = (end + fresh.len().saturating_sub(old_len)).min(fresh.len());
        if fresh_end > fresh_start {
            out.extend_from_slice(&fresh.endings[fresh_start..fresh_end]);
        }
        if end < old_len {
            out.extend_from_slice(&self.endings[end..]);
        }
        while out.len() < fresh.len() {
            out.push(LineEnding::None);
        }
        out.truncate(fresh.len());
        self.endings = out;
    }

    /// Local O(affected lines) rebuild from a rope after an edit.
    ///
    /// `start_line` is the first affected old/new line and `end_line` is the
    /// line in the *new* rope containing the end of the inserted text; every
    /// line after `end_line` is a shifted copy of the old suffix.
    pub(crate) fn rebuild_range_in_rope(
        &mut self,
        rope: &Rope,
        start_line: usize,
        new_end_line: usize,
        old_line_count: usize,
    ) {
        let new_count = rope.len_lines();
        let delta = new_count as isize - old_line_count as isize;
        let old_tail_from = ((new_end_line + 1) as isize - delta).clamp(0, old_line_count as isize)
            as usize;
        let start = start_line.min(old_line_count);
        let mut out = Vec::with_capacity(new_count);
        out.extend_from_slice(&self.endings[..start]);
        let last = new_end_line.min(new_count.saturating_sub(1));
        for i in start..=last {
            out.push(scan_rope_line(rope.line(i)));
        }
        if old_tail_from < old_line_count {
            out.extend_from_slice(&self.endings[old_tail_from..]);
        }
        while out.len() < new_count {
            out.push(LineEnding::None);
        }
        out.truncate(new_count);
        self.endings = out;
        debug_assert_eq!(self.endings.len(), rope.len_lines());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_matches_rope(text: &str) {
        let rope = Rope::from_str(text);
        let map = LineEndingMap::from_text(text);
        assert_eq!(map.len(), rope.len_lines(), "text = {text:?}");
        assert_eq!(map, LineEndingMap::from_rope(&rope), "text = {text:?}");
        for i in 0..rope.len_lines() {
            let line = rope.line(i).to_string();
            let expected = if line.ends_with("\r\n") {
                LineEnding::CrLf
            } else if line.ends_with('\n') {
                LineEnding::Lf
            } else {
                LineEnding::None
            };
            assert_eq!(map.get(i), Some(expected), "line {i} of {text:?}");
        }
    }

    #[test]
    fn line_endings_match_ropey_for_all_shapes() {
        for text in [
            "",
            "\n",
            "\r\n",
            "a",
            "a\n",
            "a\r\n",
            "a\r\nb\nc\r\nd",
            "\r\n\n\r\n",
            "中文\r\nline\nend",
        ] {
            assert_matches_rope(text);
        }
    }

    #[test]
    fn dominant_and_ending_for_new_line() {
        assert_eq!(LineEndingMap::from_text("a\r\nb\nc\r\n").dominant(), LineEnding::CrLf);
        assert_eq!(LineEndingMap::from_text("a\nb\r\nc\n").dominant(), LineEnding::Lf);
        assert_eq!(
            LineEndingMap::from_text("abc").dominant(),
            if cfg!(windows) { LineEnding::CrLf } else { LineEnding::Lf }
        );
        let map = LineEndingMap::from_text("a\r\nb\n");
        assert_eq!(map.ending_for_new_line(0), LineEnding::CrLf);
        assert_eq!(map.ending_for_new_line(1), LineEnding::Lf);
        assert_eq!(map.ending_for_new_line(2), LineEnding::CrLf);
    }

    #[test]
    fn rebuild_range_updates_only_affected_range() {
        let mut map = LineEndingMap::from_text("a\r\nb\nc\r\n");
        map.rebuild_range("a\nX\nc\r\n", 0, 2);
        assert_eq!(map.len(), LineEndingMap::from_text("a\nX\nc\r\n").len());
        assert_eq!(map.get(0), Some(LineEnding::Lf));
        assert_eq!(map.get(1), Some(LineEnding::Lf));
        assert_eq!(map.get(2), Some(LineEnding::CrLf));
        assert_eq!(map.get(3), Some(LineEnding::None));
    }
}
