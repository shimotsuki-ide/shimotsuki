//! Syntax highlighting: the language registry, the tree-sitter grammars for
//! the six supported languages, the shared capture vocabulary and the
//! incremental highlight engine.
//!
//! This module is the base of the syntax highlighting feature: the highlight
//! engine, the large file degradation and the theme token mapping all consume
//! the contracts defined here.

pub mod degrade;
pub mod engine;
pub mod injection;
pub mod language;
pub mod parser_pool;
pub mod theme;
pub mod token;

pub use degrade::{
    HighlightBudgetObservation, HighlightBudgetReport, HighlightDegradePolicy,
    HighlightDegradeTier, HighlightLanguageMemory, DEFAULT_HIGHLIGHT_BUDGET_BYTES,
    DEFAULT_MAX_FULL_PARSE_MICROS, DEFAULT_MAX_LIVE_PARSERS, DEFAULT_MAX_VIEWPORT_PARSE_MICROS,
};
pub use engine::{
    HighlightError, Highlighter, ParseMode, DEFAULT_IDLE_STEPS_BEFORE_PARSER_RELEASE,
    DEFAULT_MAX_LINES_PER_IDLE_STEP, DEFAULT_REHIGHLIGHT_CONTEXT_LINES,
};
pub use injection::{InjectionSite, INJECTION_CONTENT_CAPTURE, INJECTION_LANGUAGE_CAPTURE};
pub use language::{HighlightLanguage, LanguageRegistry, HIGHLIGHT_CAPTURE_VOCABULARY};
pub use parser_pool::ParserPool;
pub use theme::{
    placeholder, HighlightSpanWire, RgbColor, ThemeMode, ThemePalette, ThemePalettes, ThemeSlot,
};
pub use token::{
    match_recognised_name, HighlightDelta, HighlightSnapshot, HighlightSpan, HighlightTokenClass,
};

#[cfg(test)]
mod degrade_tests;
#[cfg(test)]
mod engine_tests;
#[cfg(test)]
mod tests;
