//! Large file degradation of the syntax highlighting: the tier model, the
//! budget policy and the observability of the highlight memory and of the
//! parse time.
//!
//! The module owns **three** concepts:
//!
//! * the **tier** ([`HighlightDegradeTier`]): how much highlight the engine
//!   produces — the whole document (`Normal`), only the visible window
//!   (`Viewport`) or nothing at all (`Disabled`);
//! * the **policy** ([`HighlightDegradePolicy`]): the thresholds that decide
//!   when the engine has to leave a tier;
//! * the **report** ([`HighlightBudgetReport`]): what the engine currently
//!   holds and how long its last parse took.
//!
//! # The two layer tier model
//!
//! The tier of the engine is **derived** from two independent layers:
//!
//! | layer | field | driven by | monotonicity |
//! |-------|-------|-----------|-------------|
//! | automatic | `auto_tier` | the budget and the parse time | only more conservative, never back to `Normal` |
//! | user | `user_tier` | the user (the switch of the frontend) | free, in both directions |
//!
//! The **effective** tier is the more conservative of the two
//! ([`HighlightDegradeTier::conservative_of`]). The user can therefore never
//! make the engine more aggressive than the budget allows — a 10MB document
//! can not be pulled back into a full parse — but the user **can** switch the
//! highlight off and on again, because the *effective* tier is not subject to
//! the monotonicity of the automatic layer.
//!
//! # The threshold is injected, never declared here
//!
//! The size threshold of the degradation is the threshold of the existing
//! large file policy of the editing module. It is **injected** by the
//! orchestration layer (`buffer`), so this module holds no threshold literal
//! of its own and never depends on the editing module.

use crate::highlight::language::HighlightLanguage;

/// The default number of parser instances that may stay alive at the same
/// time.
///
/// Six languages would never fit into a small memory budget; two instances
/// cover the most common combination (the main language plus the language of
/// an injected fragment).
pub const DEFAULT_MAX_LIVE_PARSERS: usize = 2;

/// The default memory budget of the highlight (128 MiB).
///
/// The real gate is the **combined** budget of the core and the highlight
/// (see the §6.1 report of the document layer); this value is the early
/// fuse of the highlight itself.
pub const DEFAULT_HIGHLIGHT_BUDGET_BYTES: usize = 128 * 1024 * 1024;

/// The default upper bound of a single **full** parse (0.5 s).
///
/// A full parse of a 10MB C# document takes seconds, so a parse that needs
/// more than half a second is already unacceptable.
pub const DEFAULT_MAX_FULL_PARSE_MICROS: u64 = 500_000;

/// The default upper bound of a single **viewport** parse (50 ms).
///
/// A viewport parse is expected to be in the microsecond range; 50 ms means
/// that the window or the implementation is broken (for example a full
/// document range was passed in), and stopping the highlight is safer than
/// continuing to gamble.
pub const DEFAULT_MAX_VIEWPORT_PARSE_MICROS: u64 = 50_000;

/// The estimated bytes of one syntax tree node.
///
/// The value is an **estimation constant**, not a measurement: the runtime
/// report never presents it as a measured number.
pub const ESTIMATED_TREE_BYTES_PER_NODE: usize = 64;

/// The estimated bytes of one compiled highlight query.
///
/// The value is an **estimation constant**, not a measurement.
pub const ESTIMATED_QUERY_BYTES: usize = 16 * 1024;

/// How much highlight the engine produces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum HighlightDegradeTier {
    /// The whole document is parsed incrementally and edited locally.
    Normal,
    /// Only the visible window is parsed; the document never gets a whole
    /// document tree.
    Viewport,
    /// The highlight is stopped; the document is rendered as plain text.
    Disabled,
}

impl HighlightDegradeTier {
    /// All three tiers in the order of increasing caution.
    pub const ALL: [HighlightDegradeTier; 3] = [
        HighlightDegradeTier::Normal,
        HighlightDegradeTier::Viewport,
        HighlightDegradeTier::Disabled,
    ];

    /// The stable identifier of the tier (for logs, reports and the
    /// frontend).
    pub fn as_str(self) -> &'static str {
        match self {
            HighlightDegradeTier::Normal => "normal",
            HighlightDegradeTier::Viewport => "viewport",
            HighlightDegradeTier::Disabled => "disabled",
        }
    }

    /// Whether the tier still produces a highlight at all.
    pub fn produces_highlight(self) -> bool {
        match self {
            HighlightDegradeTier::Normal | HighlightDegradeTier::Viewport => true,
            HighlightDegradeTier::Disabled => false,
        }
    }

    /// The more conservative of two tiers.
    ///
    /// The tier order is `Normal` < `Viewport` < `Disabled` and the more
    /// conservative tier is the one that produces less highlight. The
    /// decision is an explicit table on purpose: the **effective** tier must
    /// not be derived from a "never downgrade" comparison, because it follows
    /// the user override in both directions. The monotonicity of the
    /// automatic layer is enforced in
    /// [`HighlightDegradePolicy::escalated_tier`] instead.
    pub fn conservative_of(left: Self, right: Self) -> Self {
        match (left, right) {
            (HighlightDegradeTier::Normal, HighlightDegradeTier::Normal) => {
                HighlightDegradeTier::Normal
            }
            (
                HighlightDegradeTier::Normal,
                HighlightDegradeTier::Viewport,
            )
            | (
                HighlightDegradeTier::Viewport,
                HighlightDegradeTier::Normal,
            )
            | (
                HighlightDegradeTier::Viewport,
                HighlightDegradeTier::Viewport,
            ) => HighlightDegradeTier::Viewport,
            (
                HighlightDegradeTier::Normal,
                HighlightDegradeTier::Disabled,
            )
            | (
                HighlightDegradeTier::Viewport,
                HighlightDegradeTier::Disabled,
            )
            | (HighlightDegradeTier::Disabled, _) => HighlightDegradeTier::Disabled,
        }
    }
}

/// The policy of the highlight degradation: the tier decision and the
/// budget thresholds.
///
/// The policy is immutable; a change of a threshold is a new policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HighlightDegradePolicy {
    /// The size threshold of the degradation.
    ///
    /// The **only** source of this value is the threshold of the existing
    /// large file policy of the editing module; the orchestration layer
    /// injects it. This module therefore holds no threshold literal.
    pub threshold_bytes: usize,
    /// The number of parser instances that may stay alive at the same time.
    pub max_live_parsers: usize,
    /// The memory budget of the highlight (bytes).
    pub budget_bytes: usize,
    /// The upper bound of a single **full** parse (microseconds): a parse
    /// that is slower leaves the normal tier for the viewport tier.
    pub max_full_parse_micros: u64,
    /// The upper bound of a single **viewport** parse (microseconds): a
    /// parse that is slower stops the highlight.
    pub max_viewport_parse_micros: u64,
}

impl Default for HighlightDegradePolicy {
    /// A policy without a size threshold.
    ///
    /// The size threshold is **injected** by the orchestration layer, so a
    /// default constructed policy never degrades a document by size; it only
    /// carries the confirmed budget defaults.
    fn default() -> Self {
        Self::new(usize::MAX)
    }
}

impl HighlightDegradePolicy {
    /// A policy with the confirmed budget defaults and the given size
    /// threshold.
    pub fn new(threshold_bytes: usize) -> Self {
        Self {
            threshold_bytes,
            max_live_parsers: DEFAULT_MAX_LIVE_PARSERS,
            budget_bytes: DEFAULT_HIGHLIGHT_BUDGET_BYTES,
            max_full_parse_micros: DEFAULT_MAX_FULL_PARSE_MICROS,
            max_viewport_parse_micros: DEFAULT_MAX_VIEWPORT_PARSE_MICROS,
        }
    }

    /// The tier a document of the given size belongs to.
    ///
    /// The decision is the same one the editing module makes for its own
    /// degradation, but it uses the injected threshold instead of a constant
    /// of its own.
    pub fn tier_for_size(&self, len_bytes: usize) -> HighlightDegradeTier {
        if len_bytes >= self.threshold_bytes {
            HighlightDegradeTier::Viewport
        } else {
            HighlightDegradeTier::Normal
        }
    }

    /// The tier the engine has to move to after an observation.
    ///
    /// The order of the decisions is fixed: **memory first, time second**,
    /// which follows the requirement that the memory must never be traded
    /// for a highlight. The escalation moves **one tier at a time**: a
    /// document that exceeds the memory budget while it is in the normal
    /// tier drops to the viewport tier first; only a document that exceeds
    /// the budget *in the viewport tier* loses its highlight.
    ///
    /// The function never returns a tier that is less conservative than
    /// `current`: the automatic layer is monotonic.
    pub fn escalated_tier(
        &self,
        current: HighlightDegradeTier,
        observation: &HighlightBudgetObservation,
    ) -> HighlightDegradeTier {
        if observation.highlight_bytes > self.budget_bytes {
            return match current {
                HighlightDegradeTier::Normal => HighlightDegradeTier::Viewport,
                HighlightDegradeTier::Viewport => HighlightDegradeTier::Disabled,
                HighlightDegradeTier::Disabled => HighlightDegradeTier::Disabled,
            };
        }
        match current {
            HighlightDegradeTier::Normal => {
                if observation.parse_micros > self.max_full_parse_micros {
                    HighlightDegradeTier::Viewport
                } else {
                    HighlightDegradeTier::Normal
                }
            }
            HighlightDegradeTier::Viewport => {
                if observation.parse_micros > self.max_viewport_parse_micros {
                    HighlightDegradeTier::Disabled
                } else {
                    HighlightDegradeTier::Viewport
                }
            }
            HighlightDegradeTier::Disabled => HighlightDegradeTier::Disabled,
        }
    }
}

/// One observation of the budget of the highlight.
///
/// The engine produces an observation after every parse; the orchestration
/// layer turns it into the tier of the automatic layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HighlightBudgetObservation {
    /// The estimated memory of the highlight at the moment of the
    /// observation (bytes).
    pub highlight_bytes: usize,
    /// The duration of the parse that produced the observation
    /// (microseconds).
    pub parse_micros: u64,
    /// The number of parser instances that are alive.
    pub live_parsers: usize,
}

/// The memory and the duration of the highlight, in the §6.1 vocabulary.
///
/// Every number of the report is an **estimation** unless the field comment
/// says otherwise; the report never presents an estimation as a measurement.
/// The measured values (the heap growth per language, the resident set of the
/// process) live in the benchmark data under `perf/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HighlightBudgetReport {
    /// The **effective** tier of the two layer model.
    pub tier: HighlightDegradeTier,
    /// The **automatic** tier (driven by the budget, only more
    /// conservative).
    pub auto_tier: HighlightDegradeTier,
    /// The **user** override (`None` = not overridden).
    pub user_tier: Option<HighlightDegradeTier>,
    /// The size of the document (bytes).
    pub document_bytes: usize,
    /// The effective size threshold (injected from the existing large file
    /// policy).
    pub threshold_bytes: usize,
    /// The memory budget of the highlight.
    pub budget_bytes: usize,
    /// The bytes of the cached text snapshot.
    ///
    /// The value is **exact**. The degraded tier holds the snapshot as well:
    /// the memory of the degradation is booked honestly instead of being
    /// hidden.
    pub text_snapshot_bytes: usize,
    /// The estimated bytes of the syntax tree (node count times the
    /// estimation constant).
    pub tree_bytes: usize,
    /// The bytes of the span collection (exact).
    pub span_bytes: usize,
    /// The estimated bytes of the compiled queries.
    pub query_bytes: usize,
    /// The number of parser instances that are alive.
    pub live_parsers: usize,
    /// The estimated total of the highlight.
    pub highlight_total_bytes: usize,
    /// Whether the highlight stays inside its budget.
    pub within_budget: bool,
    /// The duration of the last full parse (microseconds).
    pub last_full_parse_micros: u64,
    /// The duration of the last viewport parse (microseconds).
    pub last_viewport_parse_micros: u64,
    /// The number of escalations of the automatic tier.
    pub escalations: u32,
    /// The runtime measurable memory per language.
    ///
    /// The entry holds the tree nodes and the spans of the language. The
    /// **static** data of the grammar is process wide read only data that
    /// does not live on the Rust heap; its per language resident size is
    /// measured by the benchmark harness and lives in the `perf/` data.
    pub per_language: Vec<HighlightLanguageMemory>,
}

/// The runtime measurable memory of one language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HighlightLanguageMemory {
    /// The language the entry belongs to.
    pub language: HighlightLanguage,
    /// The estimated bytes of the tree nodes of the language.
    pub tree_bytes: usize,
    /// The bytes of the spans of the language.
    pub span_bytes: usize,
    /// The sum of the two entries above.
    pub total_bytes: usize,
}
