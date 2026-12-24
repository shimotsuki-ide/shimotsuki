//! Bracket and region folding ranges with byte-anchored collapsed state.

use std::collections::HashSet;
use std::ops::Range;

use crate::buffer::{LineEnding, TextBuffer};
use crate::edit::lex::{BracketKind, LineLexCache, LexTokenKind};
use crate::edit::multi_cursor::map_offset_after_edits;
use crate::edit::AtomicEdit;
use crate::io::FileIoError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "protocol", derive(serde::Serialize, serde::Deserialize, ts_rs::TS))]
pub enum FoldKind {
    Brace,
    Bracket,
    Parenthesis,
    Region,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "protocol", derive(serde::Serialize, serde::Deserialize, ts_rs::TS))]
pub struct FoldRange {
    pub kind: FoldKind,
    /// 0-based line of the opening bracket / `#region` marker.
    pub start_line: usize,
    /// 0-based line of the closing bracket / `#endregion` marker (inclusive).
    pub end_line: usize,
    /// Stable anchor of the collapsed state (byte offset of the opening token).
    pub start_byte: usize,
    pub end_byte: usize,
    pub collapsed: bool,
}

#[derive(Debug, Clone, Copy)]
struct BracketEntry {
    kind: BracketKind,
    start_line: usize,
    start_byte: usize,
}

#[derive(Debug, Clone, Copy)]
struct RegionEntry {
    start_line: usize,
    start_byte: usize,
}

#[derive(Debug, Clone, Default)]
pub struct FoldingController {
    ranges: Vec<FoldRange>,
    /// Collapsed anchors, mapped through `map_offset_after_edits` on every edit.
    collapsed_anchors: HashSet<usize>,
    last_gen: Option<u64>,
    last_lines: usize,
    last_window: Range<usize>,
    last_max_ranges: usize,
}

impl FoldingController {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn ranges(&self) -> &[FoldRange] {
        &self.ranges
    }

    pub fn window(&self) -> Range<usize> {
        self.last_window.clone()
    }

    pub(crate) fn estimate_bytes(&self) -> usize {
        self.ranges.capacity() * std::mem::size_of::<FoldRange>()
            + self.collapsed_anchors.capacity() * std::mem::size_of::<usize>()
    }

    /// Fold range containing `line` (including its start/end lines).
    pub fn range_at_line(&self, line: usize) -> Option<&FoldRange> {
        self.ranges
            .iter()
            .find(|r| r.start_line <= line && line <= r.end_line)
    }

    /// Map persisted collapsed anchors into post-edit coordinates.
    pub fn map_collapsed(&mut self, atomics: &[AtomicEdit], buffer: &TextBuffer) {
        if atomics.is_empty() || self.collapsed_anchors.is_empty() {
            return;
        }
        self.collapsed_anchors = self
            .collapsed_anchors
            .iter()
            .map(|&anchor| map_offset_after_edits(anchor, atomics, buffer))
            .collect();
    }

    /// Rebuild fold ranges from the current `LineLexCache` over the whole buffer.
    /// Returns `true` if the topology or collapsed state changed.
    pub fn rebuild(
        &mut self,
        buffer: &TextBuffer,
        lex: &LineLexCache,
        changed: &[Range<usize>],
    ) -> Result<bool, FileIoError> {
        let line_count = buffer.len_lines();
        self.rebuild_window(buffer, lex, changed, 0..line_count, usize::MAX)
    }

    /// Rebuild fold ranges only over `window` lines, bounded by `max_ranges`.
    /// Complexity is O(window + max_ranges), never O(total_lines).
    pub fn rebuild_window(
        &mut self,
        buffer: &TextBuffer,
        lex: &LineLexCache,
        changed: &[Range<usize>],
        window: Range<usize>,
        max_ranges: usize,
    ) -> Result<bool, FileIoError> {
        let _ = changed;
        let line_count = buffer.len_lines();
        if self.last_gen == Some(lex.generation())
            && self.last_lines == line_count
            && self.last_window == window
            && self.last_max_ranges == max_ranges
        {
            return Ok(false);
        }
        let last_content_line = if line_count > 1
            && buffer.line_ending_map().get(line_count - 1) == Some(LineEnding::None)
            && buffer.rope().line(line_count - 1).len_bytes() == 0
        {
            line_count - 1
        } else {
            line_count
        };
        let scan_end = window.end.min(last_content_line);
        let scan_start = window.start.min(scan_end);
        let mut bracket_stack: Vec<BracketEntry> = Vec::new();
        let mut region_stack: Vec<RegionEntry> = Vec::new();
        let mut candidates: Vec<FoldRange> = Vec::new();

        for line in scan_start..scan_end {
            for token in lex.tokens_for_line(line) {
                let abs = lex.absolute_offset(buffer, line, token);
                match token.kind {
                    LexTokenKind::Open(kind) => {
                        bracket_stack.push(BracketEntry {
                            kind,
                            start_line: line,
                            start_byte: abs,
                        });
                    }
                    LexTokenKind::Close(kind) => {
                        if bracket_stack.last().is_some_and(|e| e.kind == kind) {
                            let open = bracket_stack.pop().expect("checked last");
                            candidates.push(FoldRange {
                                kind: fold_kind_of(kind),
                                start_line: open.start_line,
                                end_line: line,
                                start_byte: open.start_byte,
                                end_byte: abs,
                                collapsed: false,
                            });
                        }
                    }
                    LexTokenKind::RegionStart => {
                        region_stack.push(RegionEntry {
                            start_line: line,
                            start_byte: abs,
                        });
                    }
                    LexTokenKind::RegionEnd => {
                        if let Some(open) = region_stack.pop() {
                            candidates.push(FoldRange {
                                kind: FoldKind::Region,
                                start_line: open.start_line,
                                end_line: line,
                                start_byte: open.start_byte,
                                end_byte: abs,
                                collapsed: false,
                            });
                        }
                    }
                }
            }
        }
        // Unclosed regions / brackets extend to the last content line of the window.
        for open in region_stack {
            candidates.push(FoldRange {
                kind: FoldKind::Region,
                start_line: open.start_line,
                end_line: scan_end.saturating_sub(1),
                start_byte: open.start_byte,
                end_byte: buffer.len_bytes().saturating_sub(1),
                collapsed: false,
            });
        }
        for open in bracket_stack {
            candidates.push(FoldRange {
                kind: fold_kind_of(open.kind),
                start_line: open.start_line,
                end_line: scan_end.saturating_sub(1),
                start_byte: open.start_byte,
                end_byte: buffer.len_bytes().saturating_sub(1),
                collapsed: false,
            });
        }

        candidates.retain(|r| r.start_line < r.end_line);
        candidates.sort_by(|a, b| {
            a.start_line
                .cmp(&b.start_line)
                .then_with(|| b.end_line.cmp(&a.end_line))
                .then_with(|| {
                    let a_region = a.kind == FoldKind::Region;
                    let b_region = b.kind == FoldKind::Region;
                    b_region.cmp(&a_region)
                })
        });
        // Outer first + at most one fold per start line, while strictly nested
        // regions/blocks on distinct start lines remain available in the gutter.
        let mut selected: Vec<FoldRange> = Vec::new();
        for cand in candidates {
            if selected.last().is_some_and(|last| cand.start_line == last.start_line) {
                continue;
            }
            if selected.len() >= max_ranges {
                break;
            }
            selected.push(cand);
        }
        for range in &mut selected {
            range.collapsed = self.collapsed_anchors.contains(&range.start_byte);
        }
        let active: HashSet<usize> = selected.iter().map(|r| r.start_byte).collect();
        self.collapsed_anchors.retain(|anchor| active.contains(anchor));
        let topology_changed = selected != self.ranges;
        self.ranges = selected;
        self.last_gen = Some(lex.generation());
        self.last_lines = line_count;
        self.last_window = window;
        self.last_max_ranges = max_ranges;
        Ok(topology_changed)
    }

    pub fn toggle_at_line(&mut self, line: usize) -> Option<FoldRange> {
        let idx = self
            .ranges
            .iter()
            .position(|r| r.start_line == line)
            .or_else(|| self.ranges.iter().position(|r| r.start_line <= line && line <= r.end_line))?;
        let range = &mut self.ranges[idx];
        range.collapsed = !range.collapsed;
        if range.collapsed {
            self.collapsed_anchors.insert(range.start_byte);
        } else {
            self.collapsed_anchors.remove(&range.start_byte);
        }
        Some(range.clone())
    }

    pub fn collapse_all(&mut self) {
        self.collapsed_anchors.clear();
        for range in &mut self.ranges {
            range.collapsed = true;
            self.collapsed_anchors.insert(range.start_byte);
        }
    }

    pub fn expand_all(&mut self) {
        for range in &mut self.ranges {
            range.collapsed = false;
        }
        self.collapsed_anchors.clear();
    }

    /// Clear all state on reload / reopen.
    pub fn clear(&mut self) {
        self.ranges.clear();
        self.collapsed_anchors.clear();
        self.last_gen = None;
        self.last_lines = 0;
        self.last_window = 0..0;
        self.last_max_ranges = 0;
    }

    pub fn is_topology_equal(&self, other: &[FoldRange]) -> bool {
        self.ranges.len() == other.len()
            && self.ranges.iter().zip(other).all(|(a, b)| {
                a.kind == b.kind
                    && a.start_line == b.start_line
                    && a.end_line == b.end_line
                    && a.start_byte == b.start_byte
                    && a.end_byte == b.end_byte
            })
    }

    /// Compare collapsed state only (used by tests).
    pub fn collapsed_anchors(&self) -> Vec<usize> {
        let mut anchors: Vec<usize> = self.collapsed_anchors.iter().copied().collect();
        anchors.sort_unstable();
        anchors
    }
}

fn fold_kind_of(kind: BracketKind) -> FoldKind {
    match kind {
        BracketKind::Brace => FoldKind::Brace,
        BracketKind::Bracket => FoldKind::Bracket,
        BracketKind::Paren => FoldKind::Parenthesis,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::Document;
    use crate::io::{CoreCommand, CoreEvent};
    use crate::test_support::TestDir;
    use std::fs;

    fn fold_doc(text: &str) -> (TestDir, std::path::PathBuf, Document) {
        let dir = TestDir::new("fold");
        let path = dir.file("folding.cs");
        fs::write(&path, text.as_bytes()).unwrap();
        let (doc, _) = Document::open_file(&path).unwrap();
        (dir, path, doc)
    }

    #[test]
    fn brace_and_region_ranges_skip_single_line_and_overlaps() {
        let text = concat!(
            "class C {\n",          // 0
            "  void M() {\n",       // 1
            "    int x = (1);\n",   // 2 (single-line paren: filtered)
            "    #region Logic\n",  // 3
            "    if (x > 0) {\n",   // 4
            "      x++;\n",         // 5
            "    }\n",              // 6
            "    // #region More\n",// 7
            "    x--;\n",           // 8
            "    // #endregion\n",  // 9
            "    #endregion\n",     // 10
            "  }\n",                // 11
            "}\n",                  // 12
        );
        let (_dir, _path, doc) = fold_doc(text);
        let ranges = doc.folding().ranges();
        assert!(ranges.iter().all(|r| r.start_line < r.end_line));
        assert!(ranges.iter().any(|r| r.kind == FoldKind::Brace && r.start_line == 0 && r.end_line == 12));
        assert!(ranges.iter().any(|r| r.kind == FoldKind::Region && r.start_line == 3 && r.end_line == 10));
        assert!(ranges.iter().any(|r| r.kind == FoldKind::Region && r.start_line == 7 && r.end_line == 9));
        assert!(!ranges.iter().any(|r| r.kind == FoldKind::Parenthesis));
        // No overlapping ranges, at most one fold per line.
        for pair in ranges.windows(2) {
            assert!(pair[0].start_line < pair[1].start_line, "at most one fold per start line: {pair:?}");
        }
    }

    #[test]
    fn toggle_collapse_all_expand_all_emit_folding_changed() {
        let text = "class C {\n  void M() {\n    int x;\n  }\n}\n";
        let (_dir, _path, mut doc) = fold_doc(text);
        let events = doc.execute(CoreCommand::ToggleFold { line: 0 }).unwrap();
        assert!(events.iter().any(|e| matches!(e, CoreEvent::FoldingChanged { ranges } if ranges.iter().any(|r| r.start_line == 0 && r.collapsed))));
        assert!(doc.folding().ranges()[0].collapsed);
        doc.execute(CoreCommand::CollapseAllFolds).unwrap();
        assert!(doc.folding().ranges().iter().all(|r| r.collapsed));
        doc.execute(CoreCommand::ExpandAllFolds).unwrap();
        assert!(doc.folding().ranges().iter().all(|r| !r.collapsed));
        assert!(doc.folding().collapsed_anchors().is_empty());
    }

    #[test]
    fn collapsed_state_survives_line_insertion_above() {
        let text = "class C {\n  void M() {\n    int x;\n  }\n}\n";
        let (_dir, _path, mut doc) = fold_doc(text);
        let anchor = doc.folding().ranges()[0].start_byte;
        doc.execute(CoreCommand::ToggleFold { line: 0 }).unwrap();
        doc.execute(CoreCommand::SetSelection { ranges: vec![0..0] }).unwrap();
        doc.execute(CoreCommand::InsertText { text: "// inserted\n".into() }).unwrap();
        let ranges = doc.folding().ranges();
        let moved = ranges.iter().find(|r| r.kind == FoldKind::Brace && r.start_line == 1).unwrap();
        assert_eq!(moved.end_line, 5);
        assert!(moved.collapsed, "collapsed anchor must follow inserted lines");
        assert_eq!(moved.start_byte, anchor + "// inserted\n".len());
        assert_eq!(doc.folding().collapsed_anchors(), &[moved.start_byte]);
    }

    #[test]
    fn collapsed_state_survives_undo_redo_roundtrip() {
        let text = "class C {\n  int x;\n}\n";
        let (_dir, _path, mut doc) = fold_doc(text);
        let anchor = doc.folding().ranges()[0].start_byte;
        doc.execute(CoreCommand::ToggleFold { line: 0 }).unwrap();
        assert_eq!(doc.folding().ranges()[0].start_byte, anchor);
        assert!(doc.folding().ranges()[0].collapsed);

        doc.execute(CoreCommand::SetSelection { ranges: vec![0..0] }).unwrap();
        doc.execute(CoreCommand::InsertText { text: "// inserted\n".into() }).unwrap();
        let moved = doc.folding().ranges()[0].clone();
        assert_eq!(moved.start_byte, anchor + "// inserted\n".len());
        assert!(moved.collapsed);

        doc.execute(CoreCommand::Undo).unwrap();
        assert_eq!(doc.folding().ranges()[0].start_byte, anchor);
        assert!(doc.folding().ranges()[0].collapsed, "Undo must preserve collapsed state");
        assert_eq!(doc.folding().collapsed_anchors(), &[anchor]);

        doc.execute(CoreCommand::Redo).unwrap();
        assert_eq!(doc.folding().ranges()[0].start_byte, moved.start_byte);
        assert!(doc.folding().ranges()[0].collapsed, "Redo must preserve collapsed state");
        assert_eq!(doc.folding().collapsed_anchors(), &[moved.start_byte]);
    }
}
