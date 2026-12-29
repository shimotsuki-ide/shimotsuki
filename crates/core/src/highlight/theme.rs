//! Theme color slots and neutral placeholder palettes for syntax highlighting.
//!
//! This module is the contract between the highlight engine's 27 token
//! classes ([`HighlightTokenClass`] / [`HIGHLIGHT_CAPTURE_VOCABULARY`]) and
//! the built-in light/dark themes of ED-04. It defines **slot names and
//! neutral placeholder grays only**; the final business colors are owned by
//! ED-04 and will replace [`ThemePalettes::placeholder_set`] without touching
//! the slots, the protocol or any frontend.
//!
//! The protocol boundary translates a [`HighlightSpan`] into a
//! [`HighlightSpanWire`] carrying a [`ThemeSlot`], so frontends only look up
//! `palette.slots[span.slot]` and never see tree-sitter capture vocabulary.

use std::collections::BTreeMap;

use crate::highlight::language::HIGHLIGHT_CAPTURE_VOCABULARY;
use crate::highlight::token::{HighlightSpan, HighlightTokenClass};

/// Built-in theme mode (ED-04 light / dark).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "protocol", derive(serde::Serialize, serde::Deserialize, ts_rs::TS))]
pub enum ThemeMode {
    Light,
    Dark,
}

/// An 8-bit RGB color; the placeholder grays are always `r == g == b`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "protocol", derive(serde::Serialize, serde::Deserialize, ts_rs::TS))]
pub struct RgbColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

/// The 27 theme color slots, in the exact order of
/// [`HIGHLIGHT_CAPTURE_VOCABULARY`] and [`HighlightTokenClass::ALL`].
///
/// Each variant pins its wire string to the dotted capture name with both
/// `serde(rename)` and `ts(rename)` under the `protocol` feature: `ts-rs`
/// 10.1.0 reads literal `#[serde(..)]` / `#[ts(..)]` attributes and does not
/// expand `cfg_attr` for `serde-compat`, so both are needed for the generated
/// TS union to match the serde representation verbatim.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "protocol", derive(serde::Serialize, serde::Deserialize, ts_rs::TS))]
pub enum ThemeSlot {
    #[cfg_attr(feature = "protocol", serde(rename = "keyword"), ts(rename = "keyword"))]
    Keyword,
    #[cfg_attr(feature = "protocol", serde(rename = "keyword.control"), ts(rename = "keyword.control"))]
    KeywordControl,
    #[cfg_attr(feature = "protocol", serde(rename = "keyword.type"), ts(rename = "keyword.type"))]
    KeywordType,
    #[cfg_attr(feature = "protocol", serde(rename = "operator"), ts(rename = "operator"))]
    Operator,
    #[cfg_attr(feature = "protocol", serde(rename = "string"), ts(rename = "string"))]
    String,
    #[cfg_attr(feature = "protocol", serde(rename = "string.escape"), ts(rename = "string.escape"))]
    StringEscape,
    #[cfg_attr(feature = "protocol", serde(rename = "number"), ts(rename = "number"))]
    Number,
    #[cfg_attr(feature = "protocol", serde(rename = "boolean"), ts(rename = "boolean"))]
    Boolean,
    #[cfg_attr(feature = "protocol", serde(rename = "constant"), ts(rename = "constant"))]
    Constant,
    #[cfg_attr(feature = "protocol", serde(rename = "comment"), ts(rename = "comment"))]
    Comment,
    #[cfg_attr(feature = "protocol", serde(rename = "comment.documentation"), ts(rename = "comment.documentation"))]
    CommentDocumentation,
    #[cfg_attr(feature = "protocol", serde(rename = "function"), ts(rename = "function"))]
    Function,
    #[cfg_attr(feature = "protocol", serde(rename = "function.call"), ts(rename = "function.call"))]
    FunctionCall,
    #[cfg_attr(feature = "protocol", serde(rename = "type"), ts(rename = "type"))]
    Type,
    #[cfg_attr(feature = "protocol", serde(rename = "type.builtin"), ts(rename = "type.builtin"))]
    TypeBuiltin,
    #[cfg_attr(feature = "protocol", serde(rename = "variable"), ts(rename = "variable"))]
    Variable,
    #[cfg_attr(feature = "protocol", serde(rename = "variable.builtin"), ts(rename = "variable.builtin"))]
    VariableBuiltin,
    #[cfg_attr(feature = "protocol", serde(rename = "variable.parameter"), ts(rename = "variable.parameter"))]
    VariableParameter,
    #[cfg_attr(feature = "protocol", serde(rename = "property"), ts(rename = "property"))]
    Property,
    #[cfg_attr(feature = "protocol", serde(rename = "tag"), ts(rename = "tag"))]
    Tag,
    #[cfg_attr(feature = "protocol", serde(rename = "attribute"), ts(rename = "attribute"))]
    Attribute,
    #[cfg_attr(feature = "protocol", serde(rename = "label"), ts(rename = "label"))]
    Label,
    #[cfg_attr(feature = "protocol", serde(rename = "markup.heading"), ts(rename = "markup.heading"))]
    MarkupHeading,
    #[cfg_attr(feature = "protocol", serde(rename = "markup.link"), ts(rename = "markup.link"))]
    MarkupLink,
    #[cfg_attr(feature = "protocol", serde(rename = "markup.emphasis"), ts(rename = "markup.emphasis"))]
    MarkupEmphasis,
    #[cfg_attr(feature = "protocol", serde(rename = "markup.raw"), ts(rename = "markup.raw"))]
    MarkupRaw,
    #[cfg_attr(feature = "protocol", serde(rename = "punctuation"), ts(rename = "punctuation"))]
    Punctuation,
}

impl ThemeSlot {
    /// All 27 slots in vocabulary order.
    pub const ALL: [ThemeSlot; 27] = [
        ThemeSlot::Keyword,
        ThemeSlot::KeywordControl,
        ThemeSlot::KeywordType,
        ThemeSlot::Operator,
        ThemeSlot::String,
        ThemeSlot::StringEscape,
        ThemeSlot::Number,
        ThemeSlot::Boolean,
        ThemeSlot::Constant,
        ThemeSlot::Comment,
        ThemeSlot::CommentDocumentation,
        ThemeSlot::Function,
        ThemeSlot::FunctionCall,
        ThemeSlot::Type,
        ThemeSlot::TypeBuiltin,
        ThemeSlot::Variable,
        ThemeSlot::VariableBuiltin,
        ThemeSlot::VariableParameter,
        ThemeSlot::Property,
        ThemeSlot::Tag,
        ThemeSlot::Attribute,
        ThemeSlot::Label,
        ThemeSlot::MarkupHeading,
        ThemeSlot::MarkupLink,
        ThemeSlot::MarkupEmphasis,
        ThemeSlot::MarkupRaw,
        ThemeSlot::Punctuation,
    ];

    /// The index of the slot inside the vocabulary (0..=26).
    pub const fn index(self) -> usize {
        self as usize
    }

    /// The dotted capture vocabulary string of the slot.
    pub const fn as_str(self) -> &'static str {
        HIGHLIGHT_CAPTURE_VOCABULARY[self.index()]
    }

    /// The slot of a vocabulary index, or `None` when out of range.
    pub fn from_index(index: usize) -> Option<Self> {
        Self::ALL.get(index).copied()
    }

    /// Translate a highlight token class into its theme slot.
    ///
    /// The match is deliberately **exhaustive with 27 arms and no wildcard**:
    /// adding a token class must force an explicit slot decision here.
    pub const fn from_class(class: HighlightTokenClass) -> Self {
        match class {
            HighlightTokenClass::Keyword => ThemeSlot::Keyword,
            HighlightTokenClass::KeywordControl => ThemeSlot::KeywordControl,
            HighlightTokenClass::KeywordType => ThemeSlot::KeywordType,
            HighlightTokenClass::Operator => ThemeSlot::Operator,
            HighlightTokenClass::String => ThemeSlot::String,
            HighlightTokenClass::StringEscape => ThemeSlot::StringEscape,
            HighlightTokenClass::Number => ThemeSlot::Number,
            HighlightTokenClass::Boolean => ThemeSlot::Boolean,
            HighlightTokenClass::Constant => ThemeSlot::Constant,
            HighlightTokenClass::Comment => ThemeSlot::Comment,
            HighlightTokenClass::CommentDocumentation => ThemeSlot::CommentDocumentation,
            HighlightTokenClass::Function => ThemeSlot::Function,
            HighlightTokenClass::FunctionCall => ThemeSlot::FunctionCall,
            HighlightTokenClass::Type => ThemeSlot::Type,
            HighlightTokenClass::TypeBuiltin => ThemeSlot::TypeBuiltin,
            HighlightTokenClass::Variable => ThemeSlot::Variable,
            HighlightTokenClass::VariableBuiltin => ThemeSlot::VariableBuiltin,
            HighlightTokenClass::VariableParameter => ThemeSlot::VariableParameter,
            HighlightTokenClass::Property => ThemeSlot::Property,
            HighlightTokenClass::Tag => ThemeSlot::Tag,
            HighlightTokenClass::Attribute => ThemeSlot::Attribute,
            HighlightTokenClass::Label => ThemeSlot::Label,
            HighlightTokenClass::MarkupHeading => ThemeSlot::MarkupHeading,
            HighlightTokenClass::MarkupLink => ThemeSlot::MarkupLink,
            HighlightTokenClass::MarkupEmphasis => ThemeSlot::MarkupEmphasis,
            HighlightTokenClass::MarkupRaw => ThemeSlot::MarkupRaw,
            HighlightTokenClass::Punctuation => ThemeSlot::Punctuation,
        }
    }
}

/// The deterministic neutral gray placeholder of one slot in one theme.
///
/// Light uses `208 - 6 * i` and dark uses `48 + 6 * i` for `i = slot.index()`
/// (0..=26), so 27 colors are pairwise distinct within each theme, the same
/// slot always differs between themes and `r == g == b` holds everywhere.
/// ED-04 replaces these colors with real business colors later.
pub fn placeholder(theme: ThemeMode, slot: ThemeSlot) -> RgbColor {
    let i = slot.index();
    let g = match theme {
        ThemeMode::Light => 208 - 6 * i,
        ThemeMode::Dark => 48 + 6 * i,
    } as u8;
    RgbColor { r: g, g, b: g }
}

/// One theme's slot-to-color table (27 entries).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "protocol", derive(serde::Serialize, serde::Deserialize, ts_rs::TS))]
pub struct ThemePalette {
    pub mode: ThemeMode,
    pub slots: BTreeMap<ThemeSlot, RgbColor>,
}

impl ThemePalette {
    /// Build the neutral placeholder palette for a mode (all 27 slots).
    pub fn placeholder(mode: ThemeMode) -> Self {
        let slots = ThemeSlot::ALL
            .into_iter()
            .map(|slot| (slot, placeholder(mode, slot)))
            .collect();
        Self { mode, slots }
    }
}

/// The light and dark palette pair owned by a [`crate::buffer::Document`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "protocol", derive(serde::Serialize, serde::Deserialize, ts_rs::TS))]
pub struct ThemePalettes {
    pub light: ThemePalette,
    pub dark: ThemePalette,
}

impl ThemePalettes {
    /// The initial placeholder set used until ED-04 supplies the real colors.
    pub fn placeholder_set() -> Self {
        Self {
            light: ThemePalette::placeholder(ThemeMode::Light),
            dark: ThemePalette::placeholder(ThemeMode::Dark),
        }
    }

    /// The palette of the requested mode.
    pub fn for_mode(&self, mode: ThemeMode) -> ThemePalette {
        match mode {
            ThemeMode::Light => self.light.clone(),
            ThemeMode::Dark => self.dark.clone(),
        }
    }
}

/// A highlighted span translated to a theme slot at the protocol boundary.
///
/// `start_byte` / `end_byte` keep the BOM-stripped absolute byte coordinates
/// of [`HighlightSpan`]; `slot` is the wire-facing theme slot name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "protocol", derive(serde::Serialize, serde::Deserialize, ts_rs::TS))]
pub struct HighlightSpanWire {
    pub start_byte: usize,
    pub end_byte: usize,
    pub slot: ThemeSlot,
}

impl From<&HighlightSpan> for HighlightSpanWire {
    fn from(span: &HighlightSpan) -> Self {
        Self {
            start_byte: span.start_byte,
            end_byte: span.end_byte,
            slot: ThemeSlot::from_class(span.class),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_mirror_vocabulary_and_token_classes() {
        assert_eq!(ThemeSlot::ALL.len(), 27);
        assert_eq!(HighlightTokenClass::ALL.len(), 27);
        assert_eq!(HIGHLIGHT_CAPTURE_VOCABULARY.len(), 27);
        for (i, &name) in HIGHLIGHT_CAPTURE_VOCABULARY.iter().enumerate() {
            let class = HighlightTokenClass::ALL[i];
            let slot = ThemeSlot::ALL[i];
            assert_eq!(class.index(), i);
            assert_eq!(slot.index(), i);
            assert_eq!(ThemeSlot::from_index(i), Some(slot));
            assert_eq!(ThemeSlot::from_index(27), None);
            assert_eq!(ThemeSlot::from_class(class), slot);
            assert_eq!(slot.as_str(), name);
            assert_eq!(slot.as_str(), class.as_str());
        }
    }

    #[test]
    fn placeholder_palettes_are_neutral_distinct_and_theme_specific() {
        let light = ThemePalette::placeholder(ThemeMode::Light);
        let dark = ThemePalette::placeholder(ThemeMode::Dark);
        assert_eq!(light.slots.len(), 27);
        assert_eq!(dark.slots.len(), 27);
        for slot in ThemeSlot::ALL {
            let l = light.slots[&slot];
            let d = dark.slots[&slot];
            assert_eq!((l.r, l.g, l.b), (l.r, l.r, l.r));
            assert_eq!((d.r, d.g, d.b), (d.r, d.r, d.r));
            assert_eq!(l.r as usize, 208 - 6 * slot.index());
            assert_eq!(d.r as usize, 48 + 6 * slot.index());
            assert_ne!(l, d);
        }
        let distinct_light: std::collections::BTreeSet<u8> =
            light.slots.values().map(|c| c.r).collect();
        let distinct_dark: std::collections::BTreeSet<u8> =
            dark.slots.values().map(|c| c.r).collect();
        assert_eq!(distinct_light.len(), 27);
        assert_eq!(distinct_dark.len(), 27);
        let set = ThemePalettes::placeholder_set();
        assert_eq!(set.for_mode(ThemeMode::Light), light);
        assert_eq!(set.for_mode(ThemeMode::Dark), dark);
    }

    #[test]
    fn span_wire_translates_class_and_keeps_byte_coordinates() {
        let span = HighlightSpan {
            start_byte: 12,
            end_byte: 19,
            class: HighlightTokenClass::KeywordControl,
        };
        let wire = HighlightSpanWire::from(&span);
        assert_eq!(wire.start_byte, 12);
        assert_eq!(wire.end_byte, 19);
        assert_eq!(wire.slot, ThemeSlot::KeywordControl);
    }
}
