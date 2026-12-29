//! The unified highlight token classification and the span / delta / snapshot
//! payloads exchanged with the frontend.
//!
//! The classification is a **one to one mirror** of
//! [`HIGHLIGHT_CAPTURE_VOCABULARY`] (27 entries, same order): the index of a
//! class is the index of its capture name in the vocabulary, which is exactly
//! the index the reference implementation hands out in `Highlight(usize)`.
//! Downstream code must decode with [`HighlightTokenClass::index`] /
//! [`HighlightTokenClass::from_index`] and must **not** use the capture name
//! list of a query configuration (`configuration.names()`), whose order is a
//! completely different thing.

use std::ops::Range;

use crate::highlight::language::{HighlightLanguage, HIGHLIGHT_CAPTURE_VOCABULARY};

/// The unified token classification of the highlighting engine.
///
/// The variants are declared in the exact order of
/// [`HIGHLIGHT_CAPTURE_VOCABULARY`]; the discriminants are pinned so that
/// `index()` is a constant time operation and `from_index()` is its exact
/// inverse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum HighlightTokenClass {
    /// `keyword`
    Keyword = 0,
    /// `keyword.control`
    KeywordControl = 1,
    /// `keyword.type`
    KeywordType = 2,
    /// `operator`
    Operator = 3,
    /// `string`
    String = 4,
    /// `string.escape`
    StringEscape = 5,
    /// `number`
    Number = 6,
    /// `boolean`
    Boolean = 7,
    /// `constant`
    Constant = 8,
    /// `comment`
    Comment = 9,
    /// `comment.documentation`
    CommentDocumentation = 10,
    /// `function`
    Function = 11,
    /// `function.call`
    FunctionCall = 12,
    /// `type`
    Type = 13,
    /// `type.builtin`
    TypeBuiltin = 14,
    /// `variable`
    Variable = 15,
    /// `variable.builtin`
    VariableBuiltin = 16,
    /// `variable.parameter`
    VariableParameter = 17,
    /// `property`
    Property = 18,
    /// `tag`
    Tag = 19,
    /// `attribute`
    Attribute = 20,
    /// `label`
    Label = 21,
    /// `markup.heading`
    MarkupHeading = 22,
    /// `markup.link`
    MarkupLink = 23,
    /// `markup.emphasis`
    MarkupEmphasis = 24,
    /// `markup.raw`
    MarkupRaw = 25,
    /// `punctuation`
    Punctuation = 26,
}

impl HighlightTokenClass {
    /// All 27 classes in vocabulary order.
    pub const ALL: [HighlightTokenClass; 27] = [
        HighlightTokenClass::Keyword,
        HighlightTokenClass::KeywordControl,
        HighlightTokenClass::KeywordType,
        HighlightTokenClass::Operator,
        HighlightTokenClass::String,
        HighlightTokenClass::StringEscape,
        HighlightTokenClass::Number,
        HighlightTokenClass::Boolean,
        HighlightTokenClass::Constant,
        HighlightTokenClass::Comment,
        HighlightTokenClass::CommentDocumentation,
        HighlightTokenClass::Function,
        HighlightTokenClass::FunctionCall,
        HighlightTokenClass::Type,
        HighlightTokenClass::TypeBuiltin,
        HighlightTokenClass::Variable,
        HighlightTokenClass::VariableBuiltin,
        HighlightTokenClass::VariableParameter,
        HighlightTokenClass::Property,
        HighlightTokenClass::Tag,
        HighlightTokenClass::Attribute,
        HighlightTokenClass::Label,
        HighlightTokenClass::MarkupHeading,
        HighlightTokenClass::MarkupLink,
        HighlightTokenClass::MarkupEmphasis,
        HighlightTokenClass::MarkupRaw,
        HighlightTokenClass::Punctuation,
    ];

    /// The vocabulary string of the class (for example `keyword.control`).
    pub const fn as_str(self) -> &'static str {
        HIGHLIGHT_CAPTURE_VOCABULARY[self.index()]
    }

    /// The index of the class inside the vocabulary.
    ///
    /// This is the index the reference implementation reports as
    /// `Highlight(usize)`, i.e. the index of the `configure()` list and
    /// **not** the index of a capture name inside a query.
    pub const fn index(self) -> usize {
        self as usize
    }

    /// The class of a vocabulary index, or `None` when the index is out of
    /// range.
    pub fn from_index(index: usize) -> Option<Self> {
        Self::ALL.get(index).copied()
    }

    /// The class of a capture name.
    ///
    /// The rule is a faithful re-implementation of the matching performed by
    /// `HighlightConfiguration::configure()`: a recognised name matches a
    /// capture name when **every** dot separated segment of the recognised
    /// name is part of the capture name; the recognised name with the most
    /// segments wins (most specific first). `function.builtin` therefore
    /// matches `function.method.builtin` but not `function.method`.
    ///
    /// The vocabulary never grows beyond its 27 entries, so names outside of
    /// it (for example the upstream `none` or `text.title`) return `None`.
    pub fn from_capture_name(capture_name: &str) -> Option<Self> {
        let recognised = match_recognised_name(capture_name, HIGHLIGHT_CAPTURE_VOCABULARY)?;
        let index = HIGHLIGHT_CAPTURE_VOCABULARY
            .iter()
            .position(|name| *name == recognised)?;
        Self::from_index(index)
    }
}

/// The matching rule of `HighlightConfiguration::configure()`, extracted so
/// that it can be exercised with an arbitrary list of recognised names.
///
/// The reference implementation splits the capture name into its dot separated
/// segments and then walks the recognised names in order; a recognised name
/// matches when all of its segments occur in the capture name, and the
/// recognised name with the highest segment count wins. Ties are broken by
/// the order of the recognised list (the first one wins).
pub fn match_recognised_name<'a>(capture_name: &str, recognised: &[&'a str]) -> Option<&'a str> {
    let capture_parts: Vec<&str> = capture_name.split('.').collect();
    let mut best: Option<&'a str> = None;
    let mut best_len = 0usize;
    for name in recognised {
        let mut len = 0usize;
        let mut matches = true;
        for part in name.split('.') {
            len += 1;
            if !capture_parts.contains(&part) {
                matches = false;
                break;
            }
        }
        if matches && len > best_len {
            best = Some(*name);
            best_len = len;
        }
    }
    best
}

/// One highlighted region: a byte range and the classification of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HighlightSpan {
    /// The first byte of the region (inclusive).
    pub start_byte: usize,
    /// The byte behind the region (exclusive).
    pub end_byte: usize,
    /// The classification of the region.
    pub class: HighlightTokenClass,
}

/// The highlight changes accumulated since the delta was taken last.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HighlightDelta {
    /// The newest revision the delta carries.
    ///
    /// A delta **accumulates**: it keeps the changes of every revision since
    /// it was taken last, so this field is the **newest** revision inside it
    /// and not the one the delta was created with. Once the engine has caught
    /// up with the document, it equals the revision of the matching
    /// [`HighlightSnapshot`].
    pub revision: u64,
    /// The line ranges whose spans changed.
    pub changed_lines: Vec<Range<usize>>,
    /// The new spans of the changed lines.
    pub spans: Vec<HighlightSpan>,
}

/// The complete highlight state of a document at a given revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HighlightSnapshot {
    /// The revision the snapshot belongs to.
    pub revision: u64,
    /// The language the snapshot was produced for.
    pub language: HighlightLanguage,
    /// All spans of the document, ordered by start byte ascending and, for
    /// the same start byte, by end byte descending (the parent first).
    pub spans: Vec<HighlightSpan>,
}
