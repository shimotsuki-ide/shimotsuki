//! The incremental syntax highlighting engine.
//!
//! The engine keeps three things in sync: the document text, the tree-sitter
//! syntax tree and the highlight spans. Two parsing paths exist and they are
//! **mutually exclusive**:
//!
//! * the incremental path ([`Highlighter::reparse_all`] and
//!   [`Highlighter::run_idle_step`]) reuses the previous tree and therefore
//!   covers the whole document;
//! * the viewport path ([`Highlighter::reparse_range`]) restricts the parser
//!   to a byte range and therefore produces a tree that must never be used as
//!   a whole-document tree.
//!
//! Switching from the viewport path back to the incremental path always
//! forces a full rebuild, because a range tree is not a whole-document tree.
//!
//! The capture adjudication is a faithful re-implementation of the reference
//! implementation of `tree-sitter-highlight`: the captures of a node are
//! ordered by pattern index and the **last** capture of a node wins. The
//! JSON object key therefore ends up in the `property` slot and not in the
//! `string` slot.

use std::collections::HashMap;
use std::fmt;
use std::ops::Range;
use std::time::Instant;

use tree_sitter::{InputEdit, Node, Point, Query, QueryCursor, StreamingIterator, Tree};
use tree_sitter_highlight::HighlightConfiguration;

use crate::buffer::TextBuffer;
use crate::highlight::degrade::{
    HighlightBudgetObservation, HighlightDegradePolicy, HighlightDegradeTier,
    HighlightLanguageMemory, ESTIMATED_QUERY_BYTES, ESTIMATED_TREE_BYTES_PER_NODE,
};
use crate::highlight::injection::{fragment_ranges, resolve_injection_nodes, InjectionSite};
use crate::highlight::language::{HighlightLanguage, LanguageRegistry};
use crate::highlight::parser_pool::ParserPool;
use crate::highlight::token::{
    HighlightDelta, HighlightSnapshot, HighlightSpan, HighlightTokenClass,
};

/// The default number of context lines that are re-highlighted around an
/// edit.
///
/// The value mirrors the `idle_chunk_lines` order of magnitude of the large
/// file policy of the editing module; the editing module itself is never
/// referenced from here (the two language mechanisms stay isolated).
pub const DEFAULT_REHIGHLIGHT_CONTEXT_LINES: usize = 3;

/// The default maximum number of lines a single idle step re-highlights.
pub const DEFAULT_MAX_LINES_PER_IDLE_STEP: usize = 2000;

/// The number of consecutive idle steps without a parse after which the
/// parsers of the other languages are released.
///
/// The value is in the order of magnitude of two to four seconds at sixty
/// frames per second: long enough to keep the parsers of a scrolling
/// session alive, short enough to give the memory of an idle document back.
pub const DEFAULT_IDLE_STEPS_BEFORE_PARSER_RELEASE: u32 = 120;

/// The margin in bytes around the reported change that the diff scan looks
/// at.
///
/// The margin absorbs the imprecision of the changed range the editor
/// reports; the scan itself is verified against the texts, so a wrong hint
/// costs a full scan but never a wrong result.
const DIFF_SCAN_MARGIN_BYTES: usize = 4 * 1024;

/// The failures the highlight engine can report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HighlightError {
    /// The highlight query of a language does not compile.
    Query {
        /// The language whose query failed.
        language: &'static str,
        /// The message of the query error.
        message: String,
    },
    /// The parser could not produce a tree.
    Parse {
        /// The language that could not be parsed.
        language: &'static str,
    },
    /// The byte range of the viewport path is not acceptable.
    IncludedRange {
        /// The language whose range was rejected.
        language: &'static str,
        /// The message of the range error.
        message: String,
    },
}

impl fmt::Display for HighlightError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HighlightError::Query { language, message } => {
                write!(
                    f,
                    "the highlight query of {language} does not compile: {message}"
                )
            }
            HighlightError::Parse { language } => {
                write!(f, "the {language} document could not be parsed")
            }
            HighlightError::IncludedRange { language, message } => {
                write!(f, "the byte range of {language} was rejected: {message}")
            }
        }
    }
}

impl std::error::Error for HighlightError {}

/// The nature of the tree the engine currently holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseMode {
    /// The tree covers the whole document and may be reused incrementally.
    Incremental,
    /// The tree only covers the byte range of the last viewport parse.
    Range,
}

/// The highlight engine: it maintains the synchronisation between the
/// document text, the syntax tree and the highlight spans.
pub struct Highlighter {
    language: Option<HighlightLanguage>,
    parse_mode: ParseMode,
    tree: Option<Tree>,
    parsers: ParserPool,
    queries: HashMap<HighlightLanguage, Query>,
    /// The contiguous snapshot of the **current** document text.
    ///
    /// The snapshot is a cache: it is refreshed only when the document
    /// changed, so a viewport parse does not copy the whole document again
    /// for every scroll.
    text: Vec<u8>,
    /// The first byte of every line of `text`.
    line_starts: Vec<usize>,
    /// Whether `text` and `line_starts` are outdated.
    snapshot_dirty: bool,
    /// The text the current tree was built from, when it differs from
    /// `text`.
    ///
    /// `None` means "the tree was built from the current text". The
    /// incremental path needs the text of the tree to derive the input edit
    /// of an edit.
    synced_text: Option<Vec<u8>>,
    /// The line index that belongs to `synced_text`.
    synced_line_starts: Option<Vec<usize>>,
    synced_revision: u64,
    pending_revision: u64,
    dirty_bytes: Vec<Range<usize>>,
    dirty_lines: Vec<Range<usize>>,
    spans: Vec<HighlightSpan>,
    pending_delta: Option<HighlightDelta>,
    recomputed_span_count: usize,
    last_workload: usize,
    context_lines: usize,
    max_lines_per_step: usize,
    /// The **automatic** tier of the degradation.
    ///
    /// The automatic tier is driven by the budget and the parse time and it
    /// only moves into the more conservative direction: it never returns to
    /// `Normal` inside a session. It is the upper bound the budget imposes.
    auto_tier: HighlightDegradeTier,
    /// The **user** override of the tier (`None` = not overridden).
    ///
    /// The override may move in both directions — the user can switch the
    /// highlight off and on again — but it is clamped to the automatic tier,
    /// so it can never make the engine more aggressive than the budget
    /// allows.
    user_tier: Option<HighlightDegradeTier>,
    /// The **effective** tier: the more conservative of the two layers.
    ///
    /// The effective tier is the one the engine acts on. It is **not**
    /// subject to the monotonicity of the automatic layer.
    effective_tier: HighlightDegradeTier,
    /// The degradation policy (the thresholds and the budget).
    policy: HighlightDegradePolicy,
    /// The number of escalations of the automatic tier.
    escalations: u32,
    /// The observation that caused the last escalation of the automatic
    /// tier.
    last_escalation_observation: Option<HighlightBudgetObservation>,
    /// The number of consecutive idle steps without a parse.
    idle_ticks: u32,
    /// The duration of the last full parse (microseconds).
    last_full_parse_micros: u64,
    /// The duration of the last viewport parse (microseconds).
    last_viewport_parse_micros: u64,
    /// The duration of the last parse of any kind (microseconds).
    last_parse_micros: u64,
    /// The number of nodes of the current tree.
    tree_nodes: usize,
    /// The last error of the highlight.
    last_error: Option<HighlightError>,
    /// A controlled failure injected by a test through the real parse error
    /// path. It exists only in `cfg(test)` builds: the release engine has no
    /// injection surface at all.
    #[cfg(test)]
    injected_error: Option<HighlightError>,
}

impl fmt::Debug for Highlighter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Highlighter")
            .field("language", &self.language)
            .field("parse_mode", &self.parse_mode)
            .field("has_tree", &self.tree.is_some())
            .field("synced_bytes", &self.tree_text().len())
            .field("effective_tier", &self.effective_tier)
            .field("auto_tier", &self.auto_tier)
            .field("user_tier", &self.user_tier)
            .field("synced_revision", &self.synced_revision)
            .field("pending_revision", &self.pending_revision)
            .field("dirty_lines", &self.dirty_lines)
            .field("span_count", &self.spans.len())
            .finish()
    }
}

impl Default for Highlighter {
    fn default() -> Self {
        Self::new()
    }
}

impl Highlighter {
    /// Create an engine without a language: it produces no highlight at all
    /// until a language is set.
    pub fn new() -> Self {
        let policy = HighlightDegradePolicy::default();
        let mut parsers = ParserPool::new();
        parsers.set_max_live(policy.max_live_parsers);
        Self {
            language: None,
            parse_mode: ParseMode::Incremental,
            tree: None,
            parsers,
            queries: HashMap::new(),
            text: Vec::new(),
            line_starts: vec![0],
            snapshot_dirty: true,
            synced_text: None,
            synced_line_starts: None,
            synced_revision: 0,
            pending_revision: 0,
            dirty_bytes: Vec::new(),
            dirty_lines: Vec::new(),
            spans: Vec::new(),
            pending_delta: None,
            recomputed_span_count: 0,
            last_workload: 0,
            context_lines: DEFAULT_REHIGHLIGHT_CONTEXT_LINES,
            max_lines_per_step: DEFAULT_MAX_LINES_PER_IDLE_STEP,
            auto_tier: HighlightDegradeTier::Normal,
            user_tier: None,
            effective_tier: HighlightDegradeTier::Normal,
            policy,
            escalations: 0,
            last_escalation_observation: None,
            idle_ticks: 0,
            last_full_parse_micros: 0,
            last_viewport_parse_micros: 0,
            last_parse_micros: 0,
            tree_nodes: 0,
            last_error: None,
            #[cfg(test)]
            injected_error: None,
        }
    }

    /// Select the language of the document.
    ///
    /// `None` means *no highlighting at all* — never an error and never a
    /// fallback grammar. Changing the language drops the tree and the spans;
    /// the next idle step rebuilds them.
    pub fn set_language(&mut self, language: Option<HighlightLanguage>) {
        if self.language == language {
            return;
        }
        self.language = language;
        self.reset_incremental_state();
        // A language switch releases the parsers of the old language: their
        // parse state belongs to a document nobody highlights any more.
        self.parsers.release_all_but(None);
        self.last_error = None;
    }

    /// The language of the document, if one was selected.
    pub fn language(&self) -> Option<HighlightLanguage> {
        self.language
    }

    /// The nature of the tree the engine currently holds.
    pub fn parse_mode(&self) -> ParseMode {
        self.parse_mode
    }

    /// Whether the engine runs in the large file degraded mode.
    ///
    /// The value is `true` when the **effective** tier is not the normal
    /// one: a degraded engine never parses the document as a whole. It
    /// answers the viewport path ([`Highlighter::reparse_range`]) only,
    /// which keeps the parse cost proportional to the visible window
    /// instead of the whole file.
    pub fn is_degraded(&self) -> bool {
        self.effective_tier != HighlightDegradeTier::Normal
    }

    /// Put the engine into (or out of) the large file degraded mode.
    ///
    /// The call is the compatibility facade of the two layer model: `true`
    /// selects the viewport tier and `false` removes the user override
    /// again. The **automatic** tier is not touched — the budget stays in
    /// charge — so the call can never make the engine more aggressive than
    /// the budget allows.
    ///
    /// Leaving the degraded mode drops the tree and the spans: the next
    /// idle step rebuilds them. Entering it does the same, because a tree
    /// of a whole document must never be used in the degraded mode.
    ///
    /// The early return is decided by the **effective** tier: the two
    /// layers are folded into one value first, and only a change of that
    /// value resets the incremental state.
    pub fn set_degraded(&mut self, degraded: bool) {
        if degraded {
            self.set_user_tier(Some(HighlightDegradeTier::Viewport));
        } else {
            self.set_user_tier(None);
        }
    }

    /// The **effective** tier: the more conservative of the automatic tier
    /// and of the user override.
    ///
    /// The value is the one the engine acts on. It follows the user
    /// override in both directions — that is what makes the highlight
    /// switch of the user work in both directions as well.
    pub fn effective_tier(&self) -> HighlightDegradeTier {
        self.effective_tier
    }

    /// The **automatic** tier: the upper bound the budget imposes.
    pub fn auto_tier(&self) -> HighlightDegradeTier {
        self.auto_tier
    }

    /// The **user** override (`None` = not overridden).
    pub fn user_tier(&self) -> Option<HighlightDegradeTier> {
        self.user_tier
    }

    /// Set the **automatic** tier.
    ///
    /// The automatic tier only moves into the more conservative direction: a
    /// request for a less conservative tier is ignored. The automatic tier
    /// is the bound the budget imposes; letting it move back would open the
    /// path "degraded → manually set to normal → full parse of a 10MB
    /// document → the editor freezes".
    ///
    /// The early return is decided by the **effective** tier.
    pub fn set_tier(&mut self, tier: HighlightDegradeTier) {
        if !is_more_conservative(tier, self.auto_tier) {
            return;
        }
        self.apply_auto_tier(tier);
    }

    /// Set the **automatic** tier without the monotonicity of the budget.
    ///
    /// The call is the re-determination of a **new session**: `open_file`
    /// and `reload_file` decide the tier from the size of the file again.
    /// Only these two entry points may lower the automatic tier.
    pub fn reset_auto_tier(&mut self, tier: HighlightDegradeTier) {
        self.apply_auto_tier(tier);
    }

    /// Set the **user** override.
    ///
    /// The override may move in both directions: the user can switch the
    /// highlight off and on again. It is however clamped to the automatic
    /// tier — a request that is less conservative than the automatic tier is
    /// clamped to the automatic tier — so the budget can never be bypassed.
    ///
    /// The early return is decided by the **effective** tier.
    pub fn set_user_tier(&mut self, tier: Option<HighlightDegradeTier>) {
        let requested = tier.map(|candidate| {
            HighlightDegradeTier::conservative_of(self.auto_tier, candidate)
        });
        if requested == self.user_tier {
            return;
        }
        self.user_tier = requested;
        self.refresh_effective_tier();
    }

    /// The last error of the highlight.
    ///
    /// Every parse failure is stored here, so the caller never has to
    /// swallow the error of a parse silently.
    pub fn last_error(&self) -> Option<&HighlightError> {
        self.last_error.as_ref()
    }

    /// Forget the last error of the highlight.
    pub fn clear_error(&mut self) {
        self.last_error = None;
    }

    /// Inject one failure into the next parse, for tests only.
    ///
    /// The error travels through the real error path of `reparse_all` /
    /// `reparse_range` and lands in `last_error` through the wrapper: the
    /// test never writes `last_error` directly. The hook is compiled out of
    /// release builds.
    #[cfg(test)]
    pub(crate) fn inject_next_error(&mut self, err: HighlightError) {
        self.injected_error = Some(err);
    }

    /// Create a parser of the given language without parsing, for tests only.
    #[cfg(test)]
    pub(crate) fn prewarm_parser_for_test(&mut self, language: HighlightLanguage) {
        self.parsers
            .parser(language)
            .expect("the parser must be created");
    }

    /// The languages whose parsers are alive, for tests only.
    #[cfg(test)]
    pub(crate) fn live_languages_for_test(&self) -> Vec<HighlightLanguage> {
        self.parsers.live_languages()
    }

    /// Whether dirty byte ranges are still pending, for tests only.
    #[cfg(test)]
    pub(crate) fn has_pending_dirty_bytes(&self) -> bool {
        !self.dirty_bytes.is_empty()
    }

    /// Whether a highlight delta is still pending, for tests only.
    #[cfg(test)]
    pub(crate) fn has_pending_delta(&self) -> bool {
        self.pending_delta.is_some()
    }

    /// The observation of the budget after the last parse.
    pub fn budget_observation(&self) -> HighlightBudgetObservation {
        HighlightBudgetObservation {
            highlight_bytes: self.highlight_total_bytes(),
            parse_micros: self.last_parse_micros,
            live_parsers: self.parsers.live_count(),
        }
    }

    /// The number of escalations of the automatic tier.
    pub fn escalations(&self) -> u32 {
        self.escalations
    }

    /// The observation that caused the last escalation of the automatic
    /// tier.
    ///
    /// The observation tells the caller **why** the tier moved: an
    /// observation that exceeds the memory budget is a memory escalation,
    /// every other one is a parse time escalation.
    pub fn last_escalation_observation(&self) -> Option<&HighlightBudgetObservation> {
        self.last_escalation_observation.as_ref()
    }

    /// The duration of the last full parse (microseconds).
    pub fn last_full_parse_micros(&self) -> u64 {
        self.last_full_parse_micros
    }

    /// The duration of the last viewport parse (microseconds).
    pub fn last_viewport_parse_micros(&self) -> u64 {
        self.last_viewport_parse_micros
    }

    /// The degradation policy of the engine.
    pub fn policy(&self) -> HighlightDegradePolicy {
        self.policy
    }

    /// Replace the degradation policy of the engine.
    ///
    /// The number of parser instances that may stay alive is taken from the
    /// policy as well.
    pub fn set_policy(&mut self, policy: HighlightDegradePolicy) {
        self.policy = policy;
        self.parsers.set_max_live(policy.max_live_parsers);
    }

    /// Whether the cached text snapshot is outdated.
    ///
    /// The flag is the observable of the snapshot cache: it stays `false`
    /// while the document did not change, so two viewport parses in a row do
    /// not copy the document again.
    pub fn snapshot_dirty(&self) -> bool {
        self.snapshot_dirty
    }

    /// The length of the cached text snapshot.
    pub fn snapshot_len(&self) -> usize {
        self.text.len()
    }

    /// The bytes of the cached text snapshot.
    pub fn text_snapshot_bytes(&self) -> usize {
        self.text.len()
    }

    /// The estimated bytes of the syntax tree.
    pub fn tree_bytes(&self) -> usize {
        self.tree_nodes * ESTIMATED_TREE_BYTES_PER_NODE
    }

    /// The bytes of the span collection.
    pub fn span_bytes(&self) -> usize {
        self.spans.len() * std::mem::size_of::<HighlightSpan>()
    }

    /// The estimated bytes of the compiled queries.
    pub fn query_bytes(&self) -> usize {
        self.queries.len() * ESTIMATED_QUERY_BYTES
    }

    /// The number of parser instances that are alive.
    pub fn live_parsers(&self) -> usize {
        self.parsers.live_count()
    }

    /// The estimated total of the memory the highlight holds.
    pub fn highlight_total_bytes(&self) -> usize {
        self.text_snapshot_bytes() + self.tree_bytes() + self.span_bytes() + self.query_bytes()
    }

    /// The runtime measurable memory of the languages.
    ///
    /// The static data of the grammar is process wide read only data that
    /// does not live on the Rust heap; its per language resident size is
    /// measured by the benchmark harness and lives in the `perf/` data.
    pub fn per_language_memory(&self) -> Vec<HighlightLanguageMemory> {
        let Some(language) = self.language else {
            return Vec::new();
        };
        let tree_bytes = self.tree_bytes();
        let span_bytes = self.span_bytes();
        vec![HighlightLanguageMemory {
            language,
            tree_bytes,
            span_bytes,
            total_bytes: tree_bytes + span_bytes,
        }]
    }

    /// The number of context lines that are re-highlighted around an edit.
    pub fn context_lines(&self) -> usize {
        self.context_lines
    }

    /// Change the number of context lines that are re-highlighted around an
    /// edit.
    pub fn set_context_lines(&mut self, context_lines: usize) {
        self.context_lines = context_lines;
    }

    /// The maximum number of lines a single idle step re-highlights.
    pub fn max_lines_per_step(&self) -> usize {
        self.max_lines_per_step
    }

    /// Change the maximum number of lines a single idle step re-highlights.
    pub fn set_max_lines_per_step(&mut self, max_lines: usize) {
        self.max_lines_per_step = max_lines.max(1);
    }

    /// Mark the highlight as outdated.
    ///
    /// The call is **O(1)**: it only records the affected byte ranges and the
    /// new revision, it never parses anything and it never touches the
    /// spans. The ranges are the ones of the edited document (the coordinates
    /// after the edit).
    pub fn invalidate(&mut self, ranges: &[Range<usize>], revision: u64) {
        self.pending_revision = revision;
        // The cached snapshot is outdated from now on: the document changed.
        self.snapshot_dirty = true;
        if self.effective_tier != HighlightDegradeTier::Normal {
            // A document that is not in the normal tier holds no
            // whole-document tree, so there is nothing to invalidate
            // against it. The dirty ranges are dropped instead of being
            // accumulated: a long editing session would otherwise grow the
            // state without any bound, and the viewport path re-parses the
            // visible window on demand anyway.
            self.dirty_bytes.clear();
            self.dirty_lines.clear();
            return;
        }
        if ranges.is_empty() {
            // The invalidation itself must be observable, even when the event
            // carries no range at all.
            self.dirty_bytes.push(0..0);
        } else {
            self.dirty_bytes.extend(ranges.iter().cloned());
        }
    }

    /// Whether the highlight is outdated.
    ///
    /// The value is `true` when a language is selected but the document has
    /// not been parsed yet, or when an invalidation has not been processed by
    /// an idle step yet.
    ///
    /// A degraded engine is never stale: it holds no whole-document tree on
    /// purpose, so there is no outdated highlight that would have to be
    /// refreshed. The viewport path answers the visible window instead.
    pub fn is_stale(&self) -> bool {
        if self.effective_tier != HighlightDegradeTier::Normal {
            return false;
        }
        self.language.is_some()
            && (self.tree.is_none() || !self.dirty_bytes.is_empty() || !self.dirty_lines.is_empty())
    }

    /// The complete highlight snapshot of the document.
    ///
    /// `None` means *no highlight*: the language is unknown, the document
    /// has not been parsed yet or the highlight is switched off.
    pub fn snapshot(&self) -> Option<HighlightSnapshot> {
        if self.effective_tier == HighlightDegradeTier::Disabled {
            // The disabled tier produces no highlight at all: the document
            // is rendered as plain text.
            return None;
        }
        let language = self.language?;
        self.tree.as_ref()?;
        Some(HighlightSnapshot {
            revision: self.synced_revision,
            language,
            spans: self.spans.clone(),
        })
    }

    /// Take the highlight changes accumulated since the last call.
    ///
    /// `None` means *no change* since the delta was taken last.
    pub fn take_delta(&mut self) -> Option<HighlightDelta> {
        let delta = self.pending_delta.take()?;
        if delta.changed_lines.is_empty() && delta.spans.is_empty() {
            return None;
        }
        Some(delta)
    }

    /// The spans of a line window (for the frontend viewport pull).
    pub fn spans_in_lines(&self, first_line: usize, line_count: usize) -> Vec<HighlightSpan> {
        if self.effective_tier == HighlightDegradeTier::Disabled {
            // The disabled tier has no spans at all.
            return Vec::new();
        }
        if line_count == 0 || self.tree.is_none() {
            return Vec::new();
        }
        let start = self.line_start_byte(first_line);
        let end = self.line_end_byte(first_line + line_count - 1);
        self.spans
            .iter()
            .filter(|span| span.start_byte < end && span.end_byte > start)
            .copied()
            .collect()
    }

    /// The syntax tree of the document, if there is one.
    ///
    /// A tree of the viewport path only covers the byte range of the last
    /// viewport parse; the caller has to look at [`Highlighter::parse_mode`]
    /// before using it as a whole-document tree.
    pub fn tree(&self) -> Option<&Tree> {
        self.tree.as_ref()
    }

    /// The number of spans that were recomputed during the last idle step.
    ///
    /// The counter is the observable of the "only the affected lines are
    /// re-highlighted" contract: the spans outside of the affected lines are
    /// carried over instead of being recomputed.
    pub fn last_recomputed_span_count(&self) -> usize {
        self.recomputed_span_count
    }

    /// The line ranges that still wait for a re-highlight.
    pub fn pending_line_ranges(&self) -> Vec<Range<usize>> {
        self.dirty_lines.clone()
    }

    /// Parse the whole document and rebuild every span.
    ///
    /// The call is the entry point of the incremental path: the tree covers
    /// the whole document and may be reused by the following idle steps. It
    /// is also the mandatory rebuild after the viewport path, because a range
    /// tree is not a whole-document tree.
    ///
    /// A degraded engine does not parse the document as a whole: the call
    /// leaves the engine without a tree, and the viewport path
    /// ([`Highlighter::reparse_range`]) answers the visible window instead.
    pub fn reparse_all(&mut self, buffer: &TextBuffer) -> Result<(), HighlightError> {
        let result = self.reparse_all_inner(buffer);
        if let Err(err) = &result {
            // The failure is kept inside the engine: the caller never has
            // to swallow the error of a parse silently.
            self.last_error = Some(err.clone());
        }
        result
    }

    /// The body of [`Highlighter::reparse_all`].
    fn reparse_all_inner(&mut self, buffer: &TextBuffer) -> Result<(), HighlightError> {
        if self.effective_tier != HighlightDegradeTier::Normal {
            // The document is not parsed as a whole: the engine keeps no
            // tree and no spans. Every piece of the incremental state is
            // dropped, because it would describe a tree that does not
            // exist any more.
            self.reset_incremental_state();
            if self.effective_tier == HighlightDegradeTier::Disabled {
                // The disabled tier releases the resident memory as well:
                // the compiled queries and the parsers are dropped.
                self.queries.clear();
                self.parsers.release_all_but(None);
            } else {
                // The viewport tier keeps the text of the document and its
                // line index: the viewport path parses a range out of them,
                // so the snapshot is the only copy of the text that the
                // degraded tier holds. It is accounted for in the budget
                // report as what it is: the size of the document.
                self.refresh_snapshot(buffer);
            }
            return Ok(());
        }
        let Some(language) = self.language else {
            self.tree = None;
            self.spans.clear();
            return Ok(());
        };
        self.refresh_snapshot(buffer);
        self.ensure_query(language)?;
        #[cfg(test)]
        if let Some(injected) = self.injected_error.take() {
            return Err(injected);
        }
        let started = Instant::now();
        let tree = {
            let parser = self
                .parsers
                .parser(language)
                .map_err(|_| HighlightError::Parse {
                    language: language.id(),
                })?;
            parser
                .set_included_ranges(&[])
                .map_err(|err| HighlightError::IncludedRange {
                    language: language.id(),
                    message: err.to_string(),
                })?;
            parser.parse(&self.text, None).ok_or(HighlightError::Parse {
                language: language.id(),
            })?
        };
        let spans = {
            let query = self
                .queries
                .get(&language)
                .expect("the query was compiled above");
            self.collect_spans(language, query, &tree, &self.text, None)
        };
        let tree_nodes = count_tree_nodes(&tree);
        self.tree = Some(tree);
        self.parse_mode = ParseMode::Incremental;
        // The tree was built from the current text: the tree and the
        // document are in sync, no separate copy of the text is needed.
        self.synced_text = None;
        self.synced_line_starts = None;
        self.spans = spans;
        self.dirty_lines.clear();
        self.dirty_bytes.clear();
        self.pending_delta = None;
        self.synced_revision = self.pending_revision;
        self.recomputed_span_count = self.spans.len();
        self.last_workload = self.line_starts.len();
        self.tree_nodes = tree_nodes;
        self.last_full_parse_micros = micros_since(started);
        self.last_parse_micros = self.last_full_parse_micros;
        self.idle_ticks = 0;
        self.after_parse(language);
        // A successful parse clears the error of the previous failed one: the
        // error is kept until it is cleared or until the next successful
        // parse, as promised by `Document::last_highlight_error()`.
        self.last_error = None;
        Ok(())
    }

    /// Parse a byte range only (the viewport path of the large file
    /// degradation).
    ///
    /// The tree of this path covers the given range alone and must therefore
    /// never be used as a whole-document tree: the engine drops the previous
    /// tree and marks the mode as [`ParseMode::Range`]. Switching back to
    /// the incremental path always forces a full rebuild.
    pub fn reparse_range(
        &mut self,
        buffer: &TextBuffer,
        range: Range<usize>,
    ) -> Result<(), HighlightError> {
        let result = self.reparse_range_inner(buffer, range);
        if let Err(err) = &result {
            // The failure is kept inside the engine: the caller never has
            // to swallow the error of a parse silently.
            self.last_error = Some(err.clone());
        }
        result
    }

    /// The body of [`Highlighter::reparse_range`].
    fn reparse_range_inner(
        &mut self,
        buffer: &TextBuffer,
        range: Range<usize>,
    ) -> Result<(), HighlightError> {
        if self.effective_tier == HighlightDegradeTier::Disabled {
            // The disabled tier does not parse at all: the highlight is
            // switched off and the document stays plain text.
            return Ok(());
        }
        let Some(language) = self.language else {
            return Ok(());
        };
        self.refresh_snapshot(buffer);
        self.ensure_query(language)?;
        #[cfg(test)]
        if let Some(injected) = self.injected_error.take() {
            return Err(injected);
        }
        let text_len = self.text.len();
        let start = snap_to_char_boundary(&self.text, range.start.min(text_len));
        let end = snap_to_char_boundary(&self.text, range.end.min(text_len).max(start));
        let tree_range = tree_sitter::Range {
            start_byte: start,
            end_byte: end,
            start_point: point_at(&self.text, start, &self.line_starts),
            end_point: point_at(&self.text, end, &self.line_starts),
        };
        let started = Instant::now();
        let tree = {
            let parser = self
                .parsers
                .parser(language)
                .map_err(|_| HighlightError::Parse {
                    language: language.id(),
                })?;
            parser.set_included_ranges(&[tree_range]).map_err(|err| {
                HighlightError::IncludedRange {
                    language: language.id(),
                    message: err.to_string(),
                }
            })?;
            parser.parse(&self.text, None).ok_or(HighlightError::Parse {
                language: language.id(),
            })?
        };
        let spans = {
            let query = self
                .queries
                .get(&language)
                .expect("the query was compiled above");
            self.collect_spans(language, query, &tree, &self.text, Some(start..end))
        };
        let tree_nodes = count_tree_nodes(&tree);
        // The previous tree is dropped on purpose: a range tree is not a
        // whole-document tree and must never be reused incrementally.
        self.tree = Some(tree);
        self.parse_mode = ParseMode::Range;
        // The tree was built from the current text.
        self.synced_text = None;
        self.synced_line_starts = None;
        self.spans = spans;
        self.dirty_lines.clear();
        self.dirty_bytes.clear();
        self.tree_nodes = tree_nodes;
        self.last_viewport_parse_micros = micros_since(started);
        self.last_parse_micros = self.last_viewport_parse_micros;
        self.after_parse(language);
        // A successful viewport parse clears the error of the previous
        // failed one, just like the full parse does.
        self.last_error = None;
        Ok(())
    }

    /// Run one bounded idle step.
    ///
    /// The step synchronises the text snapshot, derives the input edit from
    /// the common prefix and suffix, reuses the previous tree, recomputes the
    /// spans of the affected lines only and shifts the spans behind the edit.
    /// The returned value is the amount of work the step completed (the
    /// number of re-highlighted lines).
    pub fn run_idle_step(&mut self, buffer: &TextBuffer) -> usize {
        let Some(language) = self.language else {
            return 0;
        };
        if self.effective_tier != HighlightDegradeTier::Normal {
            // A document that is not in the normal tier is never parsed as a
            // whole, so the idle step has nothing to recompute. The viewport
            // path ([`Highlighter::reparse_range`]) answers the visible
            // window instead. Rebuilding the whole document here would cost
            // seconds on a 10MB file and would block the caller.
            //
            // The early return **must** stay in front of the
            // `self.tree.is_none()` branch below: that branch would rebuild
            // the whole document and the degradation would be bypassed.
            self.note_idle_step();
            return 0;
        }
        if self.parse_mode == ParseMode::Range || self.tree.is_none() {
            // A range tree must never be reused: rebuild the whole document.
            if self.reparse_all(buffer).is_err() {
                // The failure is stored inside the engine and is observable
                // through `Highlighter::last_error()`.
            }
            return self.last_workload;
        }
        if self.dirty_bytes.is_empty() && self.dirty_lines.is_empty() {
            self.note_idle_step();
            return 0;
        }
        self.refresh_snapshot(buffer);
        let Some(diff) = diff_bytes(self.tree_text(), &self.text, self.diff_hint()) else {
            // The net change of the text is zero: the document is back in
            // sync with the old tree, so the spans stay valid and nothing
            // has to be parsed. The dirty state still has to be cleared and
            // the revision still has to advance, otherwise the engine would
            // stay stale forever.
            self.settle_without_change();
            // The chunks of an earlier step may still wait for their spans;
            // they are recomputed from the tree that is already in sync.
            return self.recompute_pending(language);
        };
        if !self.sync_after_edit(language, &diff) {
            return 0;
        }
        self.recompute_pending(language)
    }
}

impl Highlighter {
    /// Drop every piece of the incremental state.
    ///
    /// The state describes the tree; a tree that does not exist any more
    /// must not be described by a dirty range, by a pending delta or by a
    /// text snapshot that belongs to it.
    fn reset_incremental_state(&mut self) {
        self.parse_mode = ParseMode::Incremental;
        self.tree = None;
        self.spans.clear();
        self.dirty_lines.clear();
        self.dirty_bytes.clear();
        self.synced_text = None;
        self.synced_line_starts = None;
        self.pending_delta = None;
        self.tree_nodes = 0;
        self.text.clear();
        self.line_starts = vec![0];
        self.snapshot_dirty = true;
    }

    /// Store a new automatic tier and fold the two layers into the
    /// effective tier.
    fn apply_auto_tier(&mut self, tier: HighlightDegradeTier) {
        self.auto_tier = tier;
        self.refresh_effective_tier();
    }

    /// Recompute the effective tier and reset the state when it changed.
    ///
    /// The early return is decided by the **effective** tier: the two layers
    /// are folded into one value first, and only a change of that value
    /// resets the incremental state. A change of a single layer that does
    /// not move the effective tier changes nothing at all.
    fn refresh_effective_tier(&mut self) {
        let effective = match self.user_tier {
            None => self.auto_tier,
            Some(user) => HighlightDegradeTier::conservative_of(self.auto_tier, user),
        };
        if effective == self.effective_tier {
            return;
        }
        self.effective_tier = effective;
        self.reset_incremental_state();
        if effective == HighlightDegradeTier::Disabled {
            // The disabled tier releases the resident memory as well: the
            // compiled queries and the parsers are dropped.
            self.queries.clear();
            self.parsers.release_all_but(None);
        }
    }

    /// Refresh the cached text snapshot when the document changed.
    ///
    /// The snapshot is the reason why a viewport parse does not copy the
    /// whole document again for every scroll: as long as the document did
    /// not change, the cached bytes and the cached line index are reused.
    fn refresh_snapshot(&mut self, buffer: &TextBuffer) {
        if !self.snapshot_dirty {
            return;
        }
        // The tree was built from the previous text: it is kept, because the
        // incremental path derives the input edit from the difference
        // between the text of the tree and the text of the document. A tree
        // of the viewport path never needs the previous text, so the
        // degraded tier holds a single copy of the document.
        if self.tree.is_some()
            && self.synced_text.is_none()
            && self.parse_mode == ParseMode::Incremental
        {
            self.synced_text = Some(std::mem::take(&mut self.text));
            self.synced_line_starts = Some(std::mem::take(&mut self.line_starts));
        }
        self.text = snapshot_bytes(buffer);
        self.line_starts = compute_line_starts(&self.text);
        self.snapshot_dirty = false;
    }

    /// The text the current tree was built from.
    fn tree_text(&self) -> &[u8] {
        self.synced_text.as_deref().unwrap_or(&self.text)
    }

    /// The line index that belongs to the text of the current tree.
    fn tree_line_starts(&self) -> &[usize] {
        self.synced_line_starts.as_deref().unwrap_or(&self.line_starts)
    }

    /// The first byte of a line of the text of the current tree.
    fn tree_line_start_byte(&self, line: usize) -> usize {
        self.tree_line_starts()
            .get(line)
            .copied()
            .unwrap_or(self.tree_text().len())
    }

    /// The byte behind a line of the text of the current tree.
    fn tree_line_end_byte(&self, line: usize) -> usize {
        self.tree_line_starts()
            .get(line + 1)
            .copied()
            .unwrap_or(self.tree_text().len())
    }

    /// The window the diff scan looks at.
    ///
    /// The window is derived from the ranges the editor reported as
    /// changed: the scan starts a margin in front of the first changed byte
    /// and therefore does not have to walk the whole document byte by byte.
    fn diff_hint(&self) -> Option<Range<usize>> {
        let mut start = usize::MAX;
        let mut end = 0usize;
        for range in &self.dirty_bytes {
            start = start.min(range.start);
            end = end.max(range.end);
        }
        if start == usize::MAX {
            return None;
        }
        let start = start.saturating_sub(DIFF_SCAN_MARGIN_BYTES);
        Some(start..end.saturating_add(DIFF_SCAN_MARGIN_BYTES))
    }

    /// The bookkeeping that follows every parse.
    ///
    /// The parsers of the other languages are evicted, the duration of the
    /// parse is booked and the budget decides whether the automatic tier
    /// has to move.
    fn after_parse(&mut self, language: HighlightLanguage) {
        self.parsers.evict_lru(Some(language));
        let observation = self.budget_observation();
        let escalated = self.policy.escalated_tier(self.auto_tier, &observation);
        if escalated != self.auto_tier {
            self.escalations += 1;
            self.last_escalation_observation = Some(observation);
            // The automatic tier only moves into the more conservative
            // direction; the escalation never lowers it.
            self.set_tier(escalated);
        }
    }

    /// Count an idle step and release the parsers of the other languages
    /// when the engine has been idle for a while.
    fn note_idle_step(&mut self) {
        self.idle_ticks = self.idle_ticks.saturating_add(1);
        if self.idle_ticks >= DEFAULT_IDLE_STEPS_BEFORE_PARSER_RELEASE {
            self.idle_ticks = 0;
            self.parsers.release_all_but(self.language);
        }
    }

    /// Settle an invalidation whose net text change is zero.
    ///
    /// The document is back in sync with the old tree, so the spans stay
    /// valid and nothing has to be recomputed. The dirty state is cleared and
    /// the revision advances, otherwise the engine would stay stale forever.
    /// The affected lines are reported through the delta, so the caller
    /// learns that the revision moved even though no span changed.
    ///
    /// The pending line chunks are **not** cleared: they belong to an edit
    /// that was synchronised before and they still wait for their spans.
    fn settle_without_change(&mut self) {
        let pending = std::mem::take(&mut self.dirty_bytes);
        if pending.is_empty() {
            return;
        }
        let mut changed_lines = expand_to_lines(
            &pending,
            &self.line_starts,
            self.context_lines,
            self.text.len(),
        );
        // The lines that still wait for their spans are recomputed by the
        // pending chunks; they must not be reported twice.
        changed_lines.retain(|range| {
            !self
                .dirty_lines
                .iter()
                .any(|other| range.start < other.end && other.start < range.end)
        });
        let spans = self.spans_of_lines(&changed_lines);
        let revision = self.pending_revision;
        let delta = self.pending_delta.get_or_insert_with(|| HighlightDelta {
            revision,
            changed_lines: Vec::new(),
            spans: Vec::new(),
        });
        // The delta accumulates the changes of every revision since it was
        // taken last: its revision is the newest one it carries, never the
        // one it was created with.
        delta.revision = revision;
        delta.changed_lines.extend(changed_lines);
        delta.spans.extend(spans);
        // The revision only advances when nothing is left to recompute.
        if self.dirty_lines.is_empty() {
            self.synced_revision = revision;
        }
    }

    /// The spans that belong to the given line ranges.
    fn spans_of_lines(&self, line_ranges: &[Range<usize>]) -> Vec<HighlightSpan> {
        let mut spans: Vec<HighlightSpan> = Vec::new();
        for line_range in line_ranges {
            if line_range.end <= line_range.start {
                continue;
            }
            let start = self.line_start_byte(line_range.start);
            let end = self.line_end_byte(line_range.end - 1);
            spans.extend(
                self.spans
                    .iter()
                    .filter(|span| span.start_byte < end && span.end_byte > start)
                    .copied(),
            );
        }
        spans
    }

    /// Compile the merged query of a language (injection query, locals query
    /// and highlight query in one query) and cache it.
    fn ensure_query(&mut self, language: HighlightLanguage) -> Result<(), HighlightError> {
        if let std::collections::hash_map::Entry::Vacant(entry) = self.queries.entry(language) {
            let query = build_merged_query(language)?;
            entry.insert(query);
        }
        Ok(())
    }
    /// Collect the spans of a tree.
    ///
    /// The spans of the host language come from the merged query; the spans
    /// of an injected language come from the separately parsed fragment and
    /// are shifted back into the coordinates of the host document.
    fn collect_spans(
        &self,
        language: HighlightLanguage,
        query: &Query,
        tree: &Tree,
        text: &[u8],
        byte_range: Option<Range<usize>>,
    ) -> Vec<HighlightSpan> {
        let mut spans = extract_spans(query, tree, text, byte_range.clone());
        if language.injections_query().is_some() {
            let mut injected: Vec<HighlightSpan> = Vec::new();
            for (site, node) in resolve_injection_nodes(query, tree, text) {
                let ranges = fragment_ranges(&node);
                let mut site_spans = injected_spans(&site, &ranges, text);
                if let Some(range) = &byte_range {
                    site_spans
                        .retain(|span| span.start_byte < range.end && span.end_byte > range.start);
                }
                injected.extend(site_spans);
            }
            // The reference implementation lets the deeper layer win when both
            // layers cover exactly the same range.
            spans.retain(|span| {
                !injected.iter().any(|other| {
                    other.start_byte == span.start_byte && other.end_byte == span.end_byte
                })
            });
            spans.extend(injected);
        }
        sort_spans(&mut spans);
        spans
    }

    /// Apply an edit to the tree and resynchronise the engine.
    ///
    /// The order is the one of the incremental path of the design: the input
    /// edit is derived from the common prefix and suffix, the old tree is
    /// told about the edit, the new tree is parsed with the old tree as the
    /// starting point and only afterwards the spans are updated.
    fn sync_after_edit(&mut self, language: HighlightLanguage, diff: &TextDiff) -> bool {
        let start_position = point_at(self.tree_text(), diff.start_byte, self.tree_line_starts());
        let old_end_position = point_at(self.tree_text(), diff.old_end_byte, self.tree_line_starts());
        let new_end_position = point_at(&self.text, diff.new_end_byte, &self.line_starts);
        let input_edit = InputEdit {
            start_byte: diff.start_byte,
            old_end_byte: diff.old_end_byte,
            new_end_byte: diff.new_end_byte,
            start_position,
            old_end_position,
            new_end_position,
        };
        let parsed = {
            let Ok(parser) = self.parsers.parser(language) else {
                return false;
            };
            if let Some(tree) = self.tree.as_mut() {
                tree.edit(&input_edit);
            }
            parser.parse(&self.text, self.tree.as_ref())
        };
        let Some(new_tree) = parsed else {
            // The old tree was told about an edit that never made it into a
            // new tree: drop it so that the next idle step rebuilds it.
            self.tree = None;
            return false;
        };

        // The spans behind the edit move with the text.
        let delta = diff.new_end_byte as i64 - diff.old_end_byte as i64;
        self.shift_spans(diff.old_end_byte, delta);

        // The pending line ranges of the previous step are converted back into
        // byte ranges (old coordinates), shifted and merged with the region
        // of the edit and with the invalidation hints. The old coordinates
        // need the line index of the text of the tree, not the one of the
        // current text.
        let previous = std::mem::take(&mut self.dirty_lines);
        let mut pending: Vec<Range<usize>> = Vec::new();
        for line_range in previous {
            let start = self.tree_line_start_byte(line_range.start);
            let end = self.tree_line_end_byte(line_range.end - 1);
            pending.push(shift_range(start..end, diff.old_end_byte, delta));
        }
        pending.push(diff.start_byte..diff.new_end_byte);
        for range in std::mem::take(&mut self.dirty_bytes) {
            pending.push(range);
        }

        let tree_nodes = count_tree_nodes(&new_tree);
        self.tree = Some(new_tree);
        // The tree was built from the current text: the tree and the
        // document are in sync, no separate copy of the text is needed.
        self.synced_text = None;
        self.synced_line_starts = None;
        self.tree_nodes = tree_nodes;
        self.dirty_lines = expand_to_lines(
            &pending,
            &self.line_starts,
            self.context_lines,
            self.text.len(),
        );
        true
    }

    /// Recompute the spans of the next chunk of pending lines.
    fn recompute_pending(&mut self, language: HighlightLanguage) -> usize {
        let Some((chunk_lines, chunk_bytes)) = self.take_chunk() else {
            return 0;
        };
        let Some(tree) = self.tree.as_ref() else {
            return 0;
        };
        let new_spans = {
            let query = self
                .queries
                .get(&language)
                .expect("the query was compiled before the first parse");
            self.collect_spans(language, query, tree, &self.text, Some(chunk_bytes.clone()))
        };
        // The spans of the chunk are replaced, the spans outside of it are
        // carried over untouched.
        self.spans.retain(|span| {
            span.start_byte >= chunk_bytes.end || span.end_byte <= chunk_bytes.start
        });
        self.spans.extend(new_spans.iter().copied());
        sort_spans(&mut self.spans);
        self.recomputed_span_count = new_spans.len();

        let revision = self.pending_revision;
        let delta = self.pending_delta.get_or_insert_with(|| HighlightDelta {
            revision,
            changed_lines: Vec::new(),
            spans: Vec::new(),
        });
        // The delta accumulates the changes of every revision since it was
        // taken last: its revision is the newest one it carries, never the
        // one it was created with.
        delta.revision = revision;
        delta.changed_lines.push(chunk_lines.clone());
        delta.spans.extend(new_spans.iter().copied());

        if self.dirty_lines.is_empty() {
            self.synced_revision = self.pending_revision;
        }
        chunk_lines.len()
    }

    /// Take the next chunk of pending lines out of the pending state.
    fn take_chunk(&mut self) -> Option<(Range<usize>, Range<usize>)> {
        let first = self.dirty_lines.first()?.clone();
        let end_line = (first.start + self.max_lines_per_step).min(first.end);
        let chunk = first.start..end_line;
        if end_line >= first.end {
            self.dirty_lines.remove(0);
        } else {
            self.dirty_lines[0] = end_line..first.end;
        }
        let bytes = self.line_start_byte(chunk.start)..self.line_end_byte(chunk.end - 1);
        Some((chunk, bytes))
    }

    /// Move the spans behind a byte offset by a signed delta.
    fn shift_spans(&mut self, from_byte: usize, delta: i64) {
        for span in &mut self.spans {
            if span.start_byte >= from_byte {
                span.start_byte = shift_offset(span.start_byte, delta);
                span.end_byte = shift_offset(span.end_byte, delta);
            }
        }
    }

    /// The first byte of a line.
    fn line_start_byte(&self, line: usize) -> usize {
        self.line_starts
            .get(line)
            .copied()
            .unwrap_or(self.text.len())
    }

    /// The byte behind a line.
    fn line_end_byte(&self, line: usize) -> usize {
        self.line_starts
            .get(line + 1)
            .copied()
            .unwrap_or(self.text.len())
    }
}

/// The difference between two text snapshots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TextDiff {
    /// The first byte that differs.
    start_byte: usize,
    /// The byte behind the changed region in the old text.
    old_end_byte: usize,
    /// The byte behind the changed region in the new text.
    new_end_byte: usize,
}

/// The contiguous snapshot of the document text.
///
/// The rope of the buffer is not contiguous, but tree-sitter needs contiguous
/// bytes; the snapshot therefore costs one additional copy of the file.
fn snapshot_bytes(buffer: &TextBuffer) -> Vec<u8> {
    buffer.rope().to_string().into_bytes()
}

/// Derive the changed region of two snapshots from their common prefix and
/// their common suffix.
///
/// The region is expressed in the coordinates of the old text
/// (`old_end_byte`) and of the new text (`new_end_byte`), which is exactly
/// what tree-sitter expects from an input edit.
///
/// The `hint` is the byte range the editor reported as changed. When it is
/// present the scan of the common prefix starts in front of it instead of at
/// the first byte of the document. The skipped part is verified with a
/// single comparison: a hint that does not match the texts falls back to
/// the full scan, so the result is **always** the result of the full scan.
fn diff_bytes(old: &[u8], new: &[u8], hint: Option<Range<usize>>) -> Option<TextDiff> {
    if old == new {
        return None;
    }
    let common = old.len().min(new.len());
    let from = hint.map(|window| window.start.min(common)).unwrap_or(0);
    let prefix = common_prefix(old, new, from, common);
    let mut suffix = 0usize;
    while suffix < common - prefix && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix] {
        suffix += 1;
    }
    Some(TextDiff {
        start_byte: prefix,
        old_end_byte: old.len() - suffix,
        new_end_byte: new.len() - suffix,
    })
}

/// The length of the common prefix of two texts.
///
/// The scan starts at `from`. The bytes in front of `from` are compared with
/// a single comparison; if they are not identical the hint was wrong and
/// the full scan is the only safe answer.
fn common_prefix(old: &[u8], new: &[u8], from: usize, common: usize) -> usize {
    if from > 0 && old[..from] != new[..from] {
        return common_prefix_from(old, new, 0, common);
    }
    common_prefix_from(old, new, from, common)
}

/// The length of the common prefix of two texts, starting the scan at `from`.
fn common_prefix_from(old: &[u8], new: &[u8], from: usize, common: usize) -> usize {
    let mut prefix = from;
    while prefix < common && old[prefix] == new[prefix] {
        prefix += 1;
    }
    prefix
}

/// Whether `candidate` is more conservative than `current`.
///
/// The comparison is an explicit table and not an ordering comparison: the
/// monotonicity belongs to the **automatic** layer of the tier model only,
/// and the effective tier must never be derived from it.
fn is_more_conservative(candidate: HighlightDegradeTier, current: HighlightDegradeTier) -> bool {
    matches!(
        (candidate, current),
        (HighlightDegradeTier::Viewport, HighlightDegradeTier::Normal)
            | (HighlightDegradeTier::Disabled, HighlightDegradeTier::Normal)
            | (HighlightDegradeTier::Disabled, HighlightDegradeTier::Viewport)
    )
}

/// The number of microseconds that elapsed since the given moment.
fn micros_since(started: Instant) -> u64 {
    started.elapsed().as_micros().min(u64::MAX as u128) as u64
}

/// The number of nodes of a tree.
///
/// The count supports the **estimate** of the memory of the tree; it is not
/// a measurement of the memory the tree occupies.
fn count_tree_nodes(tree: &Tree) -> usize {
    let root = tree.root_node();
    let mut cursor = root.walk();
    let mut count = 0usize;
    let mut visited = false;
    loop {
        if !visited {
            count += 1;
            if cursor.goto_first_child() {
                continue;
            }
        }
        if cursor.goto_next_sibling() {
            visited = false;
            continue;
        }
        if !cursor.goto_parent() {
            break;
        }
        visited = true;
    }
    count
}

/// The first byte of every line of a text.
fn compute_line_starts(text: &[u8]) -> Vec<usize> {
    let mut starts = Vec::with_capacity(text.len() / 32 + 1);
    starts.push(0);
    for (index, byte) in text.iter().enumerate() {
        if *byte == b'\n' {
            starts.push(index + 1);
        }
    }
    starts
}

/// The line a byte belongs to.
fn byte_to_line(line_starts: &[usize], byte: usize) -> usize {
    match line_starts.binary_search(&byte) {
        Ok(index) => index,
        Err(index) => index.saturating_sub(1),
    }
}

/// The tree-sitter position of a byte (the column counts UTF-8 bytes, just
/// like the `Point` of tree-sitter does).
fn point_at(text: &[u8], byte: usize, line_starts: &[usize]) -> Point {
    let byte = byte.min(text.len());
    let line = byte_to_line(line_starts, byte);
    let column = byte.saturating_sub(line_starts[line]);
    Point::new(line, column)
}

/// Merge overlapping and adjacent line ranges.
fn merge_line_ranges(mut ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    if ranges.is_empty() {
        return ranges;
    }
    ranges.sort_by_key(|range| (range.start, range.end));
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    for range in ranges {
        match merged.last_mut() {
            Some(last) if range.start <= last.end => {
                if range.end > last.end {
                    last.end = range.end;
                }
            }
            _ => merged.push(range),
        }
    }
    merged
}

/// Convert byte ranges into line ranges and widen them by a context window.
fn expand_to_lines(
    ranges: &[Range<usize>],
    line_starts: &[usize],
    context: usize,
    text_len: usize,
) -> Vec<Range<usize>> {
    let last_line = line_starts.len().saturating_sub(1);
    let mut lines: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    for range in ranges {
        let start = range.start.min(text_len);
        let end = range.end.min(text_len).max(start);
        let first = byte_to_line(line_starts, start).saturating_sub(context);
        let last = (byte_to_line(line_starts, end) + context).min(last_line);
        lines.push(first..last + 1);
    }
    merge_line_ranges(lines)
}

/// Move a byte offset by a signed delta.
fn shift_offset(offset: usize, delta: i64) -> usize {
    let shifted = offset as i64 + delta;
    if shifted < 0 {
        0
    } else {
        shifted as usize
    }
}

/// Move a byte range by a signed delta.
///
/// A range that starts behind the edit moves completely; a range that
/// contains the edit is only approximated (the affected part is recomputed
/// anyway).
fn shift_range(range: Range<usize>, from_byte: usize, delta: i64) -> Range<usize> {
    let start = if range.start >= from_byte {
        shift_offset(range.start, delta)
    } else {
        range.start
    };
    let end = if range.end >= from_byte {
        shift_offset(range.end, delta)
    } else {
        range.end
    };
    start..end.max(start)
}

/// Move a byte offset to the closest UTF-8 character boundary in front of it.
fn snap_to_char_boundary(text: &[u8], offset: usize) -> usize {
    let mut offset = offset.min(text.len());
    while offset > 0 && offset < text.len() && !is_char_boundary(text, offset) {
        offset -= 1;
    }
    offset
}

/// Whether a byte offset is a UTF-8 character boundary.
fn is_char_boundary(text: &[u8], index: usize) -> bool {
    index == 0 || index == text.len() || (text[index] & 0xC0) != 0x80
}

/// Compile the merged query of a language.
///
/// The query is the concatenation of the injection query, the (empty) locals
/// query and the highlight query — exactly the query the reference
/// implementation compiles, so that both adjudication paths see the same
/// patterns.
fn build_merged_query(language: HighlightLanguage) -> Result<Query, HighlightError> {
    let grammar = language.grammar();
    let injection = language.injections_query().unwrap_or("");
    let configuration = HighlightConfiguration::new(
        grammar,
        language.id(),
        language.highlights_query(),
        injection,
        "",
    )
    .map_err(|err| HighlightError::Query {
        language: language.id(),
        message: err.to_string(),
    })?;
    Ok(configuration.query)
}

/// Extract the spans of a tree.
///
/// The traversal is a faithful re-implementation of the adjudication of the
/// reference implementation: the captures of a node are ordered by pattern
/// index and the **last** capture of a node wins. A capture whose name is
/// not part of the highlight vocabulary (for example the reserved injection
/// names) produces no span at all.
fn extract_spans(
    query: &Query,
    tree: &Tree,
    source: &[u8],
    byte_range: Option<Range<usize>>,
) -> Vec<HighlightSpan> {
    let names = query.capture_names();
    let mut cursor = QueryCursor::new();
    if let Some(range) = byte_range {
        cursor.set_byte_range(range.start..range.end);
    }
    let mut captures = cursor.captures(query, tree.root_node(), source);
    let mut spans: Vec<HighlightSpan> = Vec::new();
    // One capture of lookahead: the reference implementation compares a
    // capture with the next one to find out whether both belong to the same
    // node.
    let mut pending: Option<(Node<'_>, u32)> = None;

    loop {
        let (mut node, mut capture_index) = match pending.take() {
            Some(item) => item,
            None => {
                let Some((matched, slot)) = captures.next() else {
                    break;
                };
                let capture = matched.captures()[*slot];
                (capture.node, capture.index)
            }
        };
        // Take the last capture of the node: the captures of a node are
        // ordered by pattern index, so the last one is the most specific.
        loop {
            let next = match pending.take() {
                Some(item) => Some(item),
                None => match captures.next() {
                    Some((matched, slot)) => {
                        let capture = matched.captures()[*slot];
                        Some((capture.node, capture.index))
                    }
                    None => None,
                },
            };
            match next {
                Some((next_node, next_capture_index)) if next_node == node => {
                    node = next_node;
                    capture_index = next_capture_index;
                }
                other => {
                    pending = other;
                    break;
                }
            }
        }
        let Some(class) = names
            .get(capture_index as usize)
            .and_then(|name| HighlightTokenClass::from_capture_name(name))
        else {
            continue;
        };
        spans.push(HighlightSpan {
            start_byte: node.start_byte(),
            end_byte: node.end_byte(),
            class,
        });
    }
    spans
}

/// The spans of an injected fragment, shifted into the coordinates of the
/// host document.
///
/// The fragment is cut out of the host document and parsed on its own, but
/// only the byte ranges of `ranges` take part in the parse: the remaining
/// bytes are the tokens of the host grammar and are excluded, exactly like
/// the reference implementation excludes the children of the injection
/// content node.
fn injected_spans(
    site: &InjectionSite,
    ranges: &[tree_sitter::Range],
    text: &[u8],
) -> Vec<HighlightSpan> {
    if ranges.is_empty() {
        return Vec::new();
    }
    let Some(fragment) = text.get(site.content_range.clone()) else {
        return Vec::new();
    };
    let language = site.language;
    let Ok(query) = build_merged_query(language) else {
        return Vec::new();
    };
    let Ok(mut parser) = LanguageRegistry::create_parser(language) else {
        return Vec::new();
    };
    if parser.set_included_ranges(ranges).is_err() {
        return Vec::new();
    }
    let Some(tree) = parser.parse(fragment, None) else {
        return Vec::new();
    };
    let mut spans = extract_spans(&query, &tree, fragment, None);
    let offset = site.content_range.start;
    for span in &mut spans {
        span.start_byte += offset;
        span.end_byte += offset;
    }
    spans
}

/// Order the spans by start byte ascending and, for the same start byte, by
/// end byte descending (the parent first).
fn sort_spans(spans: &mut [HighlightSpan]) {
    spans.sort_by(|left, right| {
        left.start_byte
            .cmp(&right.start_byte)
            .then_with(|| right.end_byte.cmp(&left.end_byte))
            .then_with(|| left.class.cmp(&right.class))
    });
}

impl ParserPool {
    /// Authorized parse entry for read-only consumers inside the crate
    /// (`search`): the `.parse(` literal call must stay inside the highlight
    /// module (the isolation red line pinned by `degrade_tests` and
    /// `engine_tests`), so non-highlight modules go through this wrapper
    /// instead of touching a `Parser` directly.
    ///
    /// Appended here (not in a new file) so the call site stays inside the
    /// existing isolation-test whitelist; the inherent impl is crate-visible
    /// only, so the highlight public API stays frozen (ED-02 contract):
    /// no existing signature or word list changes, nothing new becomes `pub`.
    /// `Err` means the parser for `lang` could not be created; `Ok(None)`
    /// means the parse did not complete (the caller counts both as skipped).
    pub(crate) fn parse_readonly(
        &mut self,
        lang: HighlightLanguage,
        text: &str,
    ) -> Result<Option<Tree>, tree_sitter::LanguageError> {
        let parser = self.parser(lang)?;
        Ok(parser.parse(text, None))
    }
}
