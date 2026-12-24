//! Shared incremental line-level lexer cache for folding, bracket matching and indent.
//!
//! Scans rope lines chunk-by-chunk (never allocating a full-buffer String),
//! carries multi-line lexical state across lines, and re-scans only from the
//! first affected line until the `(end_state, start_depth, delim)` converges.

use std::ops::Range;
use std::path::Path;

use crate::buffer::TextBuffer;
use crate::io::FileIoError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LexLanguage {
    CSharp,
    Cpp,
    Lua,
    Plain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LexState {
    Code,
    BlockComment,
    LineComment,
    String,
    Char,
    VerbatimString,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "protocol", derive(serde::Serialize, serde::Deserialize, ts_rs::TS))]
pub enum BracketKind {
    Paren,
    Bracket,
    Brace,
}

impl BracketKind {
    pub fn closing(self) -> char {
        match self {
            Self::Paren => ')',
            Self::Bracket => ']',
            Self::Brace => '}',
        }
    }

    pub fn opening(self) -> char {
        match self {
            Self::Paren => '(',
            Self::Bracket => '[',
            Self::Brace => '{',
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LexTokenKind {
    Open(BracketKind),
    Close(BracketKind),
    RegionStart,
    RegionEnd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LexToken {
    pub kind: LexTokenKind,
    /// Line-relative byte offset within the line's content (UTF-8 char boundary).
    /// Use `LineLexCache::absolute_offset` to resolve a buffer-absolute offset.
    pub col_byte_offset: usize,
    pub byte_len: usize,
    /// `true` only for code-state bracket tokens and region markers.
    pub in_code: bool,
}

/// Lexical state snapshot after a line, used to resume scanning at a window
/// boundary without scanning from line 0.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LexCheckpoint {
    pub line: usize,
    pub end_state: LexState,
    pub end_depth: i32,
    pub delim: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LexLine {
    start_state: LexState,
    end_state: LexState,
    start_depth: i32,
    end_depth: i32,
    delim: String,
    tokens: Vec<LexToken>,
}

impl Default for LexLine {
    fn default() -> Self {
        Self {
            start_state: LexState::Code,
            end_state: LexState::Code,
            start_depth: 0,
            end_depth: 0,
            delim: String::new(),
            tokens: Vec::new(),
        }
    }
}

/// Detect lexical dialect from a file path (no LSP/Roslyn dependency).
pub fn detect_language(path: &Path) -> LexLanguage {
    match path.extension().and_then(|e| e.to_str()).map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("cs") => LexLanguage::CSharp,
        Some("cpp" | "h" | "hpp" | "cc" | "cxx") => LexLanguage::Cpp,
        Some("lua") => LexLanguage::Lua,
        _ => LexLanguage::Plain,
    }
}

#[derive(Debug, Clone)]
pub struct LineLexCache {
    language: LexLanguage,
    lines: Vec<LexLine>,
    /// Absolute line index of `lines[0]` (0 for full cache, >0 for window cache).
    window_base: usize,
    deferred: bool,
    /// `true` when the cached lines may not match the buffer (deferred edit or
    /// shifted lines) and the next intersecting refresh must do a full window scan.
    cache_dirty: bool,
    generation: u64,
    last_refresh_scanned: usize,
    total_bytes: usize,
}

impl Default for LineLexCache {
    fn default() -> Self {
        Self::new()
    }
}

impl LineLexCache {
    pub fn new() -> Self {
        Self {
            language: LexLanguage::Plain,
            lines: Vec::new(),
            window_base: 0,
            deferred: false,
            cache_dirty: false,
            generation: 0,
            last_refresh_scanned: 0,
            total_bytes: 0,
        }
    }

    pub fn with_language(language: LexLanguage) -> Self {
        Self {
            language,
            ..Self::new()
        }
    }

    pub fn language(&self) -> LexLanguage {
        self.language
    }

    /// Monotonic generation bumped whenever tokens/states actually change.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Number of lines rescanned by the most recent `refresh` / `reset`.
    pub fn last_refresh_scanned(&self) -> usize {
        self.last_refresh_scanned
    }

    /// Resident cached lines (for memory budget observability).
    pub fn resident_lines(&self) -> usize {
        self.lines.len()
    }

    /// First line covered by this cache (`0` for full-cache mode).
    pub fn window_base(&self) -> usize {
        self.window_base
    }

    pub fn is_deferred(&self) -> bool {
        self.deferred
    }

    fn cached_line(&self, line: usize) -> Option<&LexLine> {
        if line < self.window_base {
            return None;
        }
        self.lines.get(line - self.window_base)
    }

    pub(crate) fn estimate_bytes(&self) -> usize {
        let tokens: usize = self.lines.iter().map(|l| l.tokens.capacity()).sum();
        let delims: usize = self.lines.iter().map(|l| l.delim.capacity()).sum();
        self.lines.capacity() * std::mem::size_of::<LexLine>() + tokens * std::mem::size_of::<LexToken>() + delims
    }

    pub fn tokens_for_line(&self, line: usize) -> &[LexToken] {
        self.cached_line(line).map_or(&[], |l| l.tokens.as_slice())
    }

    /// Resolve a token's line-relative offset into a BOM-stripped buffer offset.
    pub fn absolute_offset(&self, buffer: &TextBuffer, line: usize, token: &LexToken) -> usize {
        buffer.rope().line_to_byte(line) + token.col_byte_offset
    }

    pub fn end_state(&self, line: usize) -> LexState {
        self.cached_line(line).map_or(LexState::Code, |l| l.end_state)
    }

    pub fn start_depth(&self, line: usize) -> i32 {
        self.cached_line(line).map_or(0, |l| l.start_depth)
    }

    /// Full rebuild, e.g. on file open or reload.
    pub fn reset(&mut self, buffer: &TextBuffer) {
        self.language = detect_language(buffer.path());
        self.lines.clear();
        self.window_base = 0;
        self.deferred = false;
        self.cache_dirty = false;
        let mut state = LexState::Code;
        let mut depth = 0i32;
        let mut delim = String::new();
        for line in 0..buffer.len_lines() {
            let scanned = scan_buffer_line(buffer, line, self.language, state, depth, &delim);
            state = scanned.end_state;
            depth = scanned.end_depth;
            delim = scanned.delim.clone();
            self.lines.push(scanned);
        }
        self.generation += 1;
        self.last_refresh_scanned = buffer.len_lines();
        self.total_bytes = buffer.len_bytes();
    }

    /// Incrementally rescan from the first affected line until state converges.
    /// Returns `true` if the token sequence or lexical state changed.
    pub fn refresh(
        &mut self,
        buffer: &TextBuffer,
        changed: &[Range<usize>],
    ) -> Result<bool, FileIoError> {
        if changed.is_empty() {
            return Ok(false);
        }
        if self.lines.is_empty() {
            self.reset(buffer);
            return Ok(true);
        }
        let new_len = buffer.len_lines();
        let old_len = self.lines.len();
        let delta = new_len as isize - old_len as isize;
        let max_start = buffer.len_bytes();
        let l0 = changed
            .iter()
            .map(|r| buffer.rope().byte_to_line(r.start.min(r.end).min(max_start)))
            .min()
            .unwrap_or(0)
            .min(old_len.saturating_sub(1))
            .min(new_len.saturating_sub(1));
        let l1 = changed
            .iter()
            .map(|r| buffer.rope().byte_to_line(r.end.min(max_start)))
            .max()
            .unwrap_or(0)
            .min(new_len.saturating_sub(1));

        // Shift cached lines to their post-edit positions via memmove.
        if delta > 0 {
            let shift = delta as usize;
            self.lines.resize(new_len, LexLine::default());
            self.lines[l0..].rotate_right(shift);
        } else if delta < 0 {
            let shift = (-delta) as usize;
            self.lines[l0..].rotate_left(shift.min(new_len.saturating_sub(l0)));
            self.lines.truncate(new_len);
        }

        let mut state = if l0 > 0 { self.lines[l0 - 1].end_state } else { LexState::Code };
        let mut depth = if l0 > 0 { self.lines[l0 - 1].end_depth } else { 0 };
        let mut delim = if l0 > 0 { self.lines[l0 - 1].delim.clone() } else { String::new() };
        let mut changed_tokens = delta != 0;
        let mut scanned = 0usize;
        let min_converge_line = l1.max(l0 + delta.max(0) as usize);

        for line in l0..new_len {
            let fresh = scan_buffer_line(buffer, line, self.language, state, depth, &delim);
            let same_shape = state_signature(&fresh) == state_signature(&self.lines[line])
                && token_kinds_eq(&fresh, &self.lines[line]);
            if line >= min_converge_line && same_shape {
                self.lines[line] = fresh;
                scanned += 1;
                break;
            }
            changed_tokens |= !same_shape;
            state = fresh.end_state;
            depth = fresh.end_depth;
            delim = fresh.delim.clone();
            self.lines[line] = fresh;
            scanned += 1;
        }
        self.total_bytes = buffer.len_bytes();
        self.last_refresh_scanned = scanned;
        if changed_tokens {
            self.generation += 1;
        }
        Ok(changed_tokens)
    }

    /// Build lexical checkpoints every `stride` lines without retaining tokens.
    /// Checkpoint at `line` holds the lexical state *after* scanning `line`.
    pub fn build_checkpoints(
        &self,
        buffer: &TextBuffer,
        stride: usize,
    ) -> Vec<LexCheckpoint> {
        let mut out = Vec::new();
        let stride = stride.max(1);
        let mut state = LexState::Code;
        let mut depth = 0i32;
        let mut delim = String::new();
        for line in 0..buffer.len_lines() {
            let (end_state, end_depth, next_delim) =
                scan_state_line(buffer, line, self.language, state, depth, &delim);
            state = end_state;
            depth = end_depth;
            delim = next_delim;
            if (line + 1) % stride == 0 {
                out.push(LexCheckpoint {
                    line,
                    end_state: state,
                    end_depth: depth,
                    delim: delim.clone(),
                });
            }
        }
        out
    }

    /// State-only catch-up: rebuild checkpoint entries between the last exact
    /// checkpoint and `target` (used after invalidation, before a window move).
    /// Returns the exact `(state, depth, delim)` entering `target`.
    pub fn ensure_checkpoint_state(
        buffer: &TextBuffer,
        checkpoints: &mut Vec<LexCheckpoint>,
        scanned_to: &mut usize,
        stride: usize,
        target: usize,
    ) -> (LexState, i32, String) {
        let total = buffer.len_lines();
        let target = target.min(total);
        let language = detect_language(buffer.path());
        let stride = stride.max(1);
        let (mut state, mut depth, mut delim, start) = match Self::resume_point(checkpoints, target)
        {
            Some((cp_state, cp_depth, cp_delim, cp_line)) => {
                (cp_state, cp_depth, cp_delim, cp_line + 1)
            }
            None => (LexState::Code, 0i32, String::new(), 0),
        };
        for line in start..target {
            let (s, d, dl) = scan_state_line(buffer, line, language, state, depth, &delim);
            state = s;
            depth = d;
            delim = dl;
            if (line + 1) % stride == 0 {
                checkpoints.push(LexCheckpoint {
                    line,
                    end_state: state,
                    end_depth: depth,
                    delim: delim.clone(),
                });
            }
        }
        if target > *scanned_to {
            *scanned_to = target;
        }
        (state, depth, delim)
    }

    /// Bounded idle-frame advance of the checkpoint chain (≤ `max_lines` scans).
    /// Returns the number of lines scanned (0 when the chain covers the buffer).
    pub fn advance_checkpoints(
        buffer: &TextBuffer,
        checkpoints: &mut Vec<LexCheckpoint>,
        scanned_to: &mut usize,
        stride: usize,
        max_lines: usize,
    ) -> usize {
        let total = buffer.len_lines();
        if *scanned_to >= total {
            return 0;
        }
        let language = detect_language(buffer.path());
        let stride = stride.max(1);
        let (mut state, mut depth, mut delim, start) = match Self::resume_point(checkpoints, total)
        {
            Some((cp_state, cp_depth, cp_delim, cp_line)) => {
                (cp_state, cp_depth, cp_delim, cp_line + 1)
            }
            None => (LexState::Code, 0i32, String::new(), 0),
        };
        let end = total.min(start.saturating_add(max_lines.max(1)));
        for line in start..end {
            let (s, d, dl) = scan_state_line(buffer, line, language, state, depth, &delim);
            state = s;
            depth = d;
            delim = dl;
            if (line + 1) % stride == 0 {
                checkpoints.push(LexCheckpoint {
                    line,
                    end_state: state,
                    end_depth: depth,
                    delim: delim.clone(),
                });
            }
        }
        let scanned = end - start;
        if end > *scanned_to {
            *scanned_to = end;
        }
        scanned
    }

    /// Drop checkpoint entries at/after `from_line`; their states no longer match
    /// the edited buffer (content from `from_line` onward may have changed).
    pub fn invalidate_checkpoints_from(
        checkpoints: &mut Vec<LexCheckpoint>,
        scanned_to: &mut usize,
        from_line: usize,
    ) {
        checkpoints.retain(|cp| cp.line < from_line);
        *scanned_to = (*scanned_to).min(from_line);
    }

    /// Last exact checkpoint strictly before `line` (entries are always exact:
    /// invalidation truncates stale ones).
    fn resume_point(
        checkpoints: &[LexCheckpoint],
        line: usize,
    ) -> Option<(LexState, i32, String, usize)> {
        checkpoints
            .iter()
            .rev()
            .find(|cp| cp.line < line)
            .map(|cp| (cp.end_state, cp.end_depth, cp.delim.clone(), cp.line))
    }

    /// Resume `(state, depth, delim)` from the latest checkpoint before `window.start`.
    pub fn checkpoint_state(
        checkpoints: &[LexCheckpoint],
        window_start: usize,
    ) -> (LexState, i32, String) {
        Self::resume_point(checkpoints, window_start)
            .map_or((LexState::Code, 0i32, String::new()), |(s, d, dl, _)| (s, d, dl))
    }

    /// Rescan only `window` lines, starting from the nearest checkpoint state.
    /// Edits entirely outside the window set `deferred = true` and return `Ok(false)`.
    pub fn refresh_window(
        &mut self,
        buffer: &TextBuffer,
        changed: &[Range<usize>],
        window: Range<usize>,
        checkpoints: &[LexCheckpoint],
    ) -> Result<bool, FileIoError> {
        if changed.is_empty() {
            return Ok(false);
        }
        let max_start = buffer.len_bytes();
        let window_start_byte = buffer.rope().line_to_byte(window.start.min(buffer.len_lines()));
        let window_end_byte = buffer
            .rope()
            .line_to_byte(window.end.min(buffer.len_lines()));
        let intersects = changed.iter().any(|r| {
            let a = r.start.min(r.end).min(max_start);
            let b = r.end.min(max_start);
            a < window_end_byte && b >= window_start_byte
        });
        if !intersects {
            self.deferred = true;
            // Cache lines may have shifted with the out-of-window edit.
            self.cache_dirty = true;
            return Ok(false);
        }
        self.deferred = false;
        self.language = detect_language(buffer.path());
        let (mut state, mut depth, mut delim) = Self::checkpoint_state(checkpoints, window.start);
        let window_end = window.end.min(buffer.len_lines());
        let scan_start = window.start.min(window_end);
        let line_delta = window_end - scan_start;
        let window_changed = self.window_base != scan_start || self.lines.len() != line_delta;
        self.lines.resize(line_delta, LexLine::default());
        let mut changed_tokens = window_changed;
        self.window_base = scan_start;
        // First line affected by this refresh: before it the cache is exact, so a
        // partial scan may start there instead of the checkpoint boundary.
        let first_changed_line = changed
            .iter()
            .map(|r| buffer.rope().byte_to_line(r.start.min(r.end).min(max_start)))
            .min()
            .unwrap_or(scan_start);
        let last_changed_line = changed
            .iter()
            .map(|r| buffer.rope().byte_to_line(r.end.min(max_start)))
            .max()
            .unwrap_or(scan_start);
        let start_line = if window_changed || self.cache_dirty {
            scan_start
        } else {
            first_changed_line.min(window_end).max(scan_start)
        };
        self.cache_dirty = false;
        let min_converge_line = last_changed_line.max(start_line);
        let mut scanned = 0usize;
        let mut converged = false;
        if start_line > scan_start {
            // Resume the carried state from the cached line before `start_line`.
            let prev = &self.lines[start_line - 1 - scan_start];
            state = prev.end_state;
            depth = prev.end_depth;
            delim = prev.delim.clone();
        }
        for line in start_line..window_end {
            let fresh = scan_buffer_line(buffer, line, self.language, state, depth, &delim);
            let slot = &mut self.lines[line - scan_start];
            let same_shape = state_signature(&fresh) == state_signature(slot)
                && token_kinds_eq(&fresh, slot);
            if line >= min_converge_line && same_shape {
                *slot = fresh;
                scanned += 1;
                converged = true;
                break;
            }
            changed_tokens |= !same_shape;
            state = fresh.end_state;
            depth = fresh.end_depth;
            delim = fresh.delim.clone();
            *slot = fresh;
            scanned += 1;
        }
        if !converged {
            // Scanned through the window end without proving convergence: the
            // cached suffix beyond the scan is not proven against the buffer.
            self.cache_dirty = !window_changed || scanned < line_delta;
        }
        self.last_refresh_scanned = scanned;
        self.total_bytes = buffer.len_bytes();
        if changed_tokens {
            self.generation += 1;
        }
        Ok(changed_tokens)
    }
}

fn state_signature(line: &LexLine) -> (LexState, i32, i32, &str) {
    (line.end_state, line.start_depth, line.end_depth, &line.delim)
}

/// Strict convergence comparison: kinds, in-code flags AND offsets must all
/// match. A chunk-boundary-split line previously converged on kind-equality
/// alone, which can mask a stale `col_byte_offset` (the convergence window
/// bug class fixed alongside the per-feed offset error in `LineScanner::feed`).
fn token_kinds_eq(a: &LexLine, b: &LexLine) -> bool {
    a.tokens.len() == b.tokens.len()
        && a.tokens.iter().zip(&b.tokens).all(|(x, y)| {
            x.kind == y.kind
                && x.in_code == y.in_code
                && x.col_byte_offset == y.col_byte_offset
                && x.byte_len == y.byte_len
        })
}

struct LineScanner {
    language: LexLanguage,
    state: LexState,
    depth: i32,
    delim: String,
    tokens: Vec<LexToken>,
    region_line: bool,
    collect_tokens: bool,
}

impl LineScanner {
    fn new(
        language: LexLanguage,
        state: LexState,
        depth: i32,
        delim: &str,
        collect_tokens: bool,
    ) -> Self {
        Self {
            language,
            state,
            depth,
            delim: delim.to_string(),
            tokens: Vec::new(),
            region_line: false,
            collect_tokens,
        }
    }

    fn push(&mut self, kind: LexTokenKind, col_byte_offset: usize, byte_len: usize, in_code: bool) {
        if !self.collect_tokens {
            return;
        }
        self.tokens.push(LexToken {
            kind,
            col_byte_offset,
            byte_len,
            in_code,
        });
    }

    /// Feed one segment of a line. `base_offset` is the byte offset of `s`
    /// within the line's *content*, so token `col_byte_offset` stays line-
    /// relative even when a ropey chunk boundary splits the line across
    /// multiple `feed` calls (a chunk boundary can fall mid-line for any
    /// rope whose leaf layout differs — see `tree::MAX_BYTES`).
    fn feed(&mut self, base_offset: usize, s: &str) {
        let mut i = 0usize;
        while i < s.len() {
            let abs = base_offset + i;
            let rest = &s[i..];
            match self.state {
                LexState::LineComment => {
                    // Line comment eats the rest of the line; `finish` resets to Code.
                    break;
                }
                LexState::BlockComment => {
                    if !self.delim.is_empty() && rest.starts_with(self.delim.as_str()) {
                        let len = self.delim.len();
                        self.state = LexState::Code;
                        self.delim.clear();
                        i += len;
                    } else {
                        i += rest.chars().next().map_or(1, char::len_utf8);
                    }
                    continue;
                }
                LexState::String | LexState::Char => {
                    let quote = if self.state == LexState::String { '"' } else { '\'' };
                    let ch = rest.chars().next().expect("non-empty suffix");
                    if ch == '\\' {
                        i += 1;
                        if let Some(escaped) = s[i..].chars().next() {
                            i += escaped.len_utf8();
                        }
                        continue;
                    }
                    if ch == quote {
                        self.state = LexState::Code;
                    }
                    i += ch.len_utf8();
                    continue;
                }
                LexState::VerbatimString => {
                    if self.language == LexLanguage::CSharp && self.delim == "\"" {
                        if rest.starts_with("\"\"") {
                            i += 2;
                        } else if rest.starts_with('"') {
                            self.state = LexState::Code;
                            self.delim.clear();
                            i += 1;
                        } else {
                            i += rest.chars().next().map_or(1, char::len_utf8);
                        }
                    } else if !self.delim.is_empty() && rest.starts_with(self.delim.as_str()) {
                        let len = self.delim.len();
                        self.state = LexState::Code;
                        self.delim.clear();
                        i += len;
                    } else {
                        i += rest.chars().next().map_or(1, char::len_utf8);
                    }
                    continue;
                }
                LexState::Code => {
                    let c_style = matches!(
                        self.language,
                        LexLanguage::CSharp | LexLanguage::Cpp | LexLanguage::Plain
                    );
                    if c_style && rest.starts_with("//") {
                        self.state = LexState::LineComment;
                        i += 2;
                        continue;
                    }
                    if c_style && rest.starts_with("/*") {
                        self.state = LexState::BlockComment;
                        self.delim = "*/".to_string();
                        i += 2;
                        continue;
                    }
                    if self.language == LexLanguage::Lua && rest.starts_with("--") {
                        if let Some((eq, close_delim)) = lua_long_delim(&rest[2..]) {
                            self.state = LexState::BlockComment;
                            self.delim = close_delim;
                            i += 2 + eq + 2;
                        } else {
                            self.state = LexState::LineComment;
                            i += 2;
                        }
                        continue;
                    }
                    if self.language == LexLanguage::Lua && rest.starts_with('[') {
                        if let Some((eq, close_delim)) = lua_long_delim(rest) {
                            self.state = LexState::VerbatimString;
                            self.delim = close_delim;
                            i += 1 + eq + 2;
                            continue;
                        }
                    }
                    if self.language == LexLanguage::CSharp && rest.starts_with("@\"") {
                        self.state = LexState::VerbatimString;
                        self.delim = "\"".to_string();
                        i += 2;
                        continue;
                    }
                    let ch = rest.chars().next().expect("non-empty suffix");
                    if ch == '"' {
                        self.state = LexState::String;
                        i += ch.len_utf8();
                        continue;
                    }
                    if ch == '\'' {
                        self.state = LexState::Char;
                        i += ch.len_utf8();
                        continue;
                    }
                    let bracket = match ch {
                        '(' => Some((LexTokenKind::Open(BracketKind::Paren), 1)),
                        ')' => Some((LexTokenKind::Close(BracketKind::Paren), -1)),
                        '[' => Some((LexTokenKind::Open(BracketKind::Bracket), 1)),
                        ']' => Some((LexTokenKind::Close(BracketKind::Bracket), -1)),
                        '{' => Some((LexTokenKind::Open(BracketKind::Brace), 1)),
                        '}' => Some((LexTokenKind::Close(BracketKind::Brace), -1)),
                        _ => None,
                    };
                    if let Some((kind, step)) = bracket {
                        if !self.region_line {
                            self.push(kind, abs, ch.len_utf8(), true);
                        }
                        self.depth = (self.depth + step).max(0);
                    }
                    i += ch.len_utf8();
                }
            }
        }
    }

    fn finish(self, start_state: LexState, start_depth: i32) -> LexLine {
        // A line comment terminates at end of line; all other states persist.
        let end_state = if self.state == LexState::LineComment {
            LexState::Code
        } else {
            self.state
        };
        LexLine {
            start_state,
            end_state,
            start_depth,
            end_depth: self.depth,
            delim: self.delim,
            tokens: self.tokens,
        }
    }
}

/// Return `(number_of_equals, closing_delimiter)` for `[=[` / `[[` long brackets.
fn lua_long_delim(s: &str) -> Option<(usize, String)> {
    if !s.starts_with('[') {
        return None;
    }
    let rest = &s[1..];
    let eq = rest.bytes().take_while(|b| *b == b'=').count();
    if !rest[eq..].starts_with('[') {
        return None;
    }
    let mut close = String::with_capacity(eq + 2);
    close.push(']');
    for _ in 0..eq {
        close.push('=');
    }
    close.push(']');
    Some((eq, close))
}

fn region_marker(language: LexLanguage, trimmed: &str) -> Option<(LexTokenKind, usize)> {
    let lower = trimmed.to_ascii_lowercase();
    let (prefix, offset) = match language {
        LexLanguage::CSharp | LexLanguage::Cpp | LexLanguage::Plain => {
            if lower.starts_with("#region") {
                ("#region", 0)
            } else if lower.starts_with("#endregion") {
                ("#endregion", 0)
            } else if let Some(rest) = lower.strip_prefix("//") {
                let stripped = rest.trim_start();
                let lead = rest.len() - stripped.len();
                if stripped.starts_with("#region") {
                    ("#region", 2 + lead)
                } else if stripped.starts_with("#endregion") {
                    ("#endregion", 2 + lead)
                } else {
                    return None;
                }
            } else {
                return None;
            }
        }
        LexLanguage::Lua => {
            if let Some(rest) = lower.strip_prefix("--") {
                let stripped = rest.trim_start();
                let lead = rest.len() - stripped.len();
                if stripped.starts_with("#region") {
                    ("#region", 2 + lead)
                } else if stripped.starts_with("#endregion") {
                    ("#endregion", 2 + lead)
                } else {
                    return None;
                }
            } else {
                return None;
            }
        }
    };
    let kind = if prefix == "#region" {
        LexTokenKind::RegionStart
    } else {
        LexTokenKind::RegionEnd
    };
    Some((kind, offset))
}

fn scan_buffer_line(
    buffer: &TextBuffer,
    line: usize,
    language: LexLanguage,
    start_state: LexState,
    start_depth: i32,
    start_delim: &str,
) -> LexLine {
    let rope = buffer.rope();
    let slice = rope.line(line);
    let term_len = buffer
        .line_ending_map()
        .get(line)
        .map(|e| e.as_str().len())
        .unwrap_or(0);
    let content_len = slice.len_bytes().saturating_sub(term_len);
    let mut scanner = LineScanner::new(language, start_state, start_depth, start_delim, true);

    if matches!(start_state, LexState::Code | LexState::LineComment) && language != LexLanguage::Plain
    {
        let mut prefix = String::new();
        let mut prefix_len = 0usize;
        let mut leading_ws_bytes = 0usize;
        for chunk in slice.chunks() {
            for ch in chunk.chars() {
                if prefix_len + ch.len_utf8() > content_len {
                    break;
                }
                prefix_len += ch.len_utf8();
                if ch.is_whitespace() && ch != '\n' && ch != '\r' {
                    continue;
                }
                leading_ws_bytes = prefix_len - ch.len_utf8();
                prefix.push(ch);
                if prefix.len() >= 16 {
                    break;
                }
            }
            if !prefix.is_empty() || prefix_len >= content_len {
                break;
            }
        }
        if let Some((kind, offset)) = region_marker(language, &prefix) {
            scanner.push(kind, leading_ws_bytes + offset, 7, true);
            scanner.region_line = true;
        }
    }

    let mut cursor = 0usize;
    for chunk in slice.chunks() {
        if cursor >= content_len {
            break;
        }
        let take = (content_len - cursor).min(chunk.len());
        scanner.feed(cursor, &chunk[..take]);
        cursor += take;
    }
    scanner.finish(start_state, start_depth)
}

/// State-only line scan (no token allocation) used for checkpoint building.
fn scan_state_line(
    buffer: &TextBuffer,
    line: usize,
    language: LexLanguage,
    start_state: LexState,
    start_depth: i32,
    start_delim: &str,
) -> (LexState, i32, String) {
    let slice = buffer.rope().line(line);
    let term_len = buffer
        .line_ending_map()
        .get(line)
        .map(|e| e.as_str().len())
        .unwrap_or(0);
    let content_len = slice.len_bytes().saturating_sub(term_len);
    let mut scanner = LineScanner::new(language, start_state, start_depth, start_delim, false);
    let mut cursor = 0usize;
    for chunk in slice.chunks() {
        if cursor >= content_len {
            break;
        }
        let take = (content_len - cursor).min(chunk.len());
        scanner.feed(cursor, &chunk[..take]);
        cursor += take;
    }
    let finished = scanner.finish(start_state, start_depth);
    (finished.end_state, finished.end_depth, finished.delim)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::TextBuffer;

    fn tokens(cache: &LineLexCache) -> Vec<LexToken> {
        (0..cache.lines.len())
            .flat_map(|line| cache.tokens_for_line(line).iter().copied())
            .collect()
    }

    fn cache_of(path: &str, text: &str) -> (TextBuffer, LineLexCache) {
        let buf = TextBuffer::from_bytes(path, text.as_bytes()).unwrap();
        let mut cache = LineLexCache::new();
        cache.reset(&buf);
        (buf, cache)
    }

    #[test]
    fn csharp_brackets_regions_and_string_comment_skipping() {
        let text = concat!(
            "class C {\n",
            "  void M() {\n",
            "    string s = \"a{b}\"; // }\n",
            "    /* [ */\n",
            "    #region 区域\n",
            "    int x = (1);\n",
            "    #endregion\n",
            "  }\n",
            "}\n",
        );
        let (buf, cache) = cache_of("sample.cs", text);
        assert_eq!(cache.language(), LexLanguage::CSharp);
        let toks = tokens(&cache);
        let opens = toks
            .iter()
            .filter(|t| matches!(t.kind, LexTokenKind::Open(_)))
            .count();
        let closes = toks
            .iter()
            .filter(|t| matches!(t.kind, LexTokenKind::Close(_)))
            .count();
        assert_eq!(opens, 4, "two braces and two parens in code");
        assert_eq!(closes, 4);
        assert_eq!(buf.slice_text(1..2).unwrap(), "l");
        assert!(toks.iter().any(|t| t.kind == LexTokenKind::RegionStart));
        assert!(toks.iter().any(|t| t.kind == LexTokenKind::RegionEnd));
        assert!(toks.iter().all(|t| t.in_code));
        // Verify no token offsets fall inside the string / comment literal regions.
        let string_start = text.find("\"a{b}\"").unwrap();
        let comment_start = text.find("// }").unwrap();
        let block_start = text.find("/* [ */").unwrap();
        for line in 0..cache.lines.len() {
            for t in cache.tokens_for_line(line) {
                let abs = cache.absolute_offset(&buf, line, t);
                assert!(!(string_start..string_start + 6).contains(&abs));
                assert!(!(comment_start..comment_start + 4).contains(&abs));
                assert!(!(block_start..block_start + 7).contains(&abs));
            }
        }
    }

    #[test]
    fn cpp_and_lua_lexical_states() {
        let (_, cpp) = cache_of("a.cpp", "void f() { char c = '{'; /* [ */ // }\n}\n");
        assert_eq!(cpp.language(), LexLanguage::Cpp);
        let cpp_toks = tokens(&cpp);
        assert_eq!(cpp_toks.len(), 4); // (, ), {, }

        let lua = concat!(
            "--[[ { ]]\n",
            "--[=[ [ ]=]\n",
            "local s = [[ { ]]\n",
            "--#region 块\n",
            "local t = { x = (1) }\n",
            "--#endregion\n",
        );
        let (_, cache) = cache_of("a.lua", lua);
        assert_eq!(cache.language(), LexLanguage::Lua);
        let toks = tokens(&cache);
        assert_eq!(
            toks.iter().filter(|t| matches!(t.kind, LexTokenKind::Open(_))).count(),
            2,
            "one brace and one paren"
        );
        assert_eq!(
            toks.iter().filter(|t| matches!(t.kind, LexTokenKind::Close(_))).count(),
            2
        );
        assert!(toks.iter().any(|t| t.kind == LexTokenKind::RegionStart));
        assert!(toks.iter().any(|t| t.kind == LexTokenKind::RegionEnd));
    }

    #[test]
    fn csharp_verbatim_multiline_string_skips_braces() {
        let text = "class C {\n  string s = @\"a\"\"{b\n  still { string\";\n  int x = (1);\n}\n";
        let (_, cache) = cache_of("v.cs", text);
        let toks = tokens(&cache);
        assert_eq!(
            toks.iter().filter(|t| matches!(t.kind, LexTokenKind::Open(BracketKind::Brace))).count(),
            1
        );
        assert!(toks.iter().any(|t| t.kind == LexTokenKind::Open(BracketKind::Paren)));
    }

    #[test]
    fn incremental_refresh_converges_without_full_rescan() {
        let mut body = String::new();
        for _ in 0..200 {
            body.push_str("  { int x = 1; }\n");
        }
        let text = format!("class C {{\n{body}}}\n");
        let (mut buf, mut cache) = cache_of("big.cs", &text);
        assert_eq!(cache.last_refresh_scanned(), buf.len_lines());
        let first_line_end = "class C {\n".len();
        buf.apply_edit(crate::buffer::TextEdit {
            range: first_line_end..first_line_end,
            text: "  // inserted\n".into(),
        })
        .unwrap();
        let affected = first_line_end..first_line_end + "  // inserted\n".len();
        assert!(cache.refresh(&buf, &[affected]).unwrap());
        assert!(
            cache.last_refresh_scanned() < 12,
            "should converge near affected line, scanned = {}",
            cache.last_refresh_scanned()
        );
        let mut full = LineLexCache::new();
        full.reset(&buf);
        assert_eq!(tokens(&cache), tokens(&full), "incremental tokens must match full reset");
        assert_eq!(cache.end_state(202), full.end_state(202));
    }

    #[test]
    fn refresh_ten_mb_keeps_scan_bounded() {
        let dir = crate::test_support::TestDir::new("lex-10mb");
        let path = dir.file("huge.cs");
        let block = "    void M12345() {\r\n        int value = 12345; // 中文，全角（测试）\n        string s = @\"verbatim { not a fold\n        still { string\";\n    }\n";
        let mut content = String::with_capacity(10 * 1024 * 1024 + 1024);
        content.push('\u{feff}');
        while content.len() < 10 * 1024 * 1024 {
            content.push_str(block);
        }
        std::fs::write(&path, content.as_bytes()).unwrap();
        let (mut buf, mut cache) = cache_of(path.to_str().unwrap(), &content);
        let gen_before = cache.generation();
        assert_eq!(cache.last_refresh_scanned(), buf.len_lines());

        // Insert a CJK char inside a mid-file line comment: no line count or token shape change.
        let mut mid_line = buf.len_lines() / 2;
        let (offset, edit_line) = (0..20)
            .find_map(|step| {
                let line = mid_line + step;
                let start = buf.rope().line_to_byte(line);
                let end = buf.rope().line_to_byte(line + 1);
                let slice = buf.slice_text(start..end).ok()?;
                slice.find("//").map(|pos| (start + pos + 2, line))
            })
            .expect("fixture must contain a line comment near mid-file");
        mid_line = edit_line;
        buf.apply_edit(crate::buffer::TextEdit {
            range: offset..offset,
            text: "字".into(),
        })
        .unwrap();
        let affected = offset..offset + "字".len();
        assert!(!cache.refresh(&buf, &[affected]).unwrap());
        assert!(
            cache.last_refresh_scanned() <= 16,
            "10MB refresh must be bounded, scanned = {}",
            cache.last_refresh_scanned()
        );
        assert_eq!(cache.generation(), gen_before, "generation must not bump on shape-stable edit");

        let mut full = LineLexCache::new();
        full.reset(&buf);
        for line in [
            0,
            1,
            mid_line - 1,
            mid_line,
            mid_line + 1,
            buf.len_lines() - 2,
            buf.len_lines() - 1,
        ] {
            let a = cache.tokens_for_line(line);
            let b = full.tokens_for_line(line);
            assert_eq!(a.len(), b.len(), "token count mismatch at line {line}");
            for (x, y) in a.iter().zip(b) {
                assert_eq!(x.kind, y.kind);
                assert_eq!(
                    cache.absolute_offset(&buf, line, x),
                    full.absolute_offset(&buf, line, y),
                    "absolute offset mismatch at line {line}"
                );
            }
        }
    }
}
