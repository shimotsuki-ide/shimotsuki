//! Theme color slots and built-in light/dark business palettes for syntax highlighting.
//!
//! This module is the contract between the highlight engine's 27 token
//! classes ([`HighlightTokenClass`] / [`HIGHLIGHT_CAPTURE_VOCABULARY`]) and
//! the built-in light/dark themes of ED-04. It defines **slot names and
//! original "Shimotsuki" business colors**; light pairs a warm moon-paper
//! background with cold ink, plum and pine hues, while dark pairs a
//! frost-night slate with mint, amber and lilac hues.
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

/// The original "Shimotsuki" business color of one slot in one theme.
///
/// Hues are grouped by semantic family rather than generated arithmetically:
/// plum/berry/indigo for keywords and properties, pine/teal for strings,
/// ochre/rust/bronze for literals, sage/steel for comments, cobalt/azure for
/// functions and types, and terracotta/amber/magenta for markup. Light and
/// dark share a family per slot but trade depth for luminance so every slot
/// stays non-gray, pairwise distinct, and legible against its chrome
/// background (minimum contrast 4.95:1 light, 6.57:1 dark).
///
/// The match is deliberately **exhaustive with 54 literal arms and no
/// wildcard**: every slot of every mode requires an explicit color decision.
pub fn builtin_color(theme: ThemeMode, slot: ThemeSlot) -> RgbColor {
    match (theme, slot) {
        (ThemeMode::Light, ThemeSlot::Keyword) => RgbColor { r: 0x7B, g: 0x2D, b: 0x8E },
        (ThemeMode::Light, ThemeSlot::KeywordControl) => RgbColor { r: 0x9B, g: 0x2C, b: 0x6F },
        (ThemeMode::Light, ThemeSlot::KeywordType) => RgbColor { r: 0x5C, g: 0x3A, b: 0x9E },
        (ThemeMode::Light, ThemeSlot::Operator) => RgbColor { r: 0x4A, g: 0x52, b: 0x68 },
        (ThemeMode::Light, ThemeSlot::String) => RgbColor { r: 0x1C, g: 0x7A, b: 0x5C },
        (ThemeMode::Light, ThemeSlot::StringEscape) => RgbColor { r: 0x0F, g: 0x6E, b: 0x75 },
        (ThemeMode::Light, ThemeSlot::Number) => RgbColor { r: 0x9A, g: 0x56, b: 0x00 },
        (ThemeMode::Light, ThemeSlot::Boolean) => RgbColor { r: 0xA6, g: 0x40, b: 0x2E },
        (ThemeMode::Light, ThemeSlot::Constant) => RgbColor { r: 0x6B, g: 0x4E, b: 0x00 },
        (ThemeMode::Light, ThemeSlot::Comment) => RgbColor { r: 0x62, g: 0x70, b: 0x5E },
        (ThemeMode::Light, ThemeSlot::CommentDocumentation) => RgbColor { r: 0x4F, g: 0x6A, b: 0x7A },
        (ThemeMode::Light, ThemeSlot::Function) => RgbColor { r: 0x2B, g: 0x4F, b: 0xA8 },
        (ThemeMode::Light, ThemeSlot::FunctionCall) => RgbColor { r: 0x1F, g: 0x66, b: 0xA3 },
        (ThemeMode::Light, ThemeSlot::Type) => RgbColor { r: 0x0E, g: 0x6B, b: 0x8A },
        (ThemeMode::Light, ThemeSlot::TypeBuiltin) => RgbColor { r: 0x39, g: 0x5E, b: 0x8C },
        (ThemeMode::Light, ThemeSlot::Variable) => RgbColor { r: 0x37, g: 0x41, b: 0x5C },
        (ThemeMode::Light, ThemeSlot::VariableBuiltin) => RgbColor { r: 0x7A, g: 0x4B, b: 0x2A },
        (ThemeMode::Light, ThemeSlot::VariableParameter) => RgbColor { r: 0x4B, g: 0x5B, b: 0x47 },
        (ThemeMode::Light, ThemeSlot::Property) => RgbColor { r: 0x6A, g: 0x3D, b: 0x7A },
        (ThemeMode::Light, ThemeSlot::Tag) => RgbColor { r: 0xB0, g: 0x44, b: 0x1F },
        (ThemeMode::Light, ThemeSlot::Attribute) => RgbColor { r: 0x8E, g: 0x4A, b: 0x10 },
        (ThemeMode::Light, ThemeSlot::Label) => RgbColor { r: 0x8A, g: 0x36, b: 0x70 },
        (ThemeMode::Light, ThemeSlot::MarkupHeading) => RgbColor { r: 0x6A, g: 0x25, b: 0x52 },
        (ThemeMode::Light, ThemeSlot::MarkupLink) => RgbColor { r: 0x1B, g: 0x5F, b: 0xA8 },
        (ThemeMode::Light, ThemeSlot::MarkupEmphasis) => RgbColor { r: 0xA0, g: 0x34, b: 0x4C },
        (ThemeMode::Light, ThemeSlot::MarkupRaw) => RgbColor { r: 0x52, g: 0x6B, b: 0x32 },
        (ThemeMode::Light, ThemeSlot::Punctuation) => RgbColor { r: 0x5A, g: 0x5F, b: 0x70 },
        (ThemeMode::Dark, ThemeSlot::Keyword) => RgbColor { r: 0xD7, g: 0x9B, b: 0xE8 },
        (ThemeMode::Dark, ThemeSlot::KeywordControl) => RgbColor { r: 0xF0, g: 0x95, b: 0xC8 },
        (ThemeMode::Dark, ThemeSlot::KeywordType) => RgbColor { r: 0xB9, g: 0xA4, b: 0xF5 },
        (ThemeMode::Dark, ThemeSlot::Operator) => RgbColor { r: 0xA9, g: 0xB4, b: 0xCC },
        (ThemeMode::Dark, ThemeSlot::String) => RgbColor { r: 0x7B, g: 0xD6, b: 0xAE },
        (ThemeMode::Dark, ThemeSlot::StringEscape) => RgbColor { r: 0x7F, g: 0xD7, b: 0xDF },
        (ThemeMode::Dark, ThemeSlot::Number) => RgbColor { r: 0xF2, g: 0xC0, b: 0x78 },
        (ThemeMode::Dark, ThemeSlot::Boolean) => RgbColor { r: 0xF0, g: 0x9A, b: 0x86 },
        (ThemeMode::Dark, ThemeSlot::Constant) => RgbColor { r: 0xE2, g: 0xD1, b: 0x8A },
        (ThemeMode::Dark, ThemeSlot::Comment) => RgbColor { r: 0x93, g: 0xA3, b: 0x91 },
        (ThemeMode::Dark, ThemeSlot::CommentDocumentation) => RgbColor { r: 0x8F, g: 0xBE, b: 0xD6 },
        (ThemeMode::Dark, ThemeSlot::Function) => RgbColor { r: 0x9A, g: 0xBE, b: 0xFF },
        (ThemeMode::Dark, ThemeSlot::FunctionCall) => RgbColor { r: 0x7C, g: 0xC9, b: 0xF2 },
        (ThemeMode::Dark, ThemeSlot::Type) => RgbColor { r: 0x72, g: 0xD2, b: 0xE8 },
        (ThemeMode::Dark, ThemeSlot::TypeBuiltin) => RgbColor { r: 0xA5, g: 0xC6, b: 0xE8 },
        (ThemeMode::Dark, ThemeSlot::Variable) => RgbColor { r: 0xD8, g: 0xDC, b: 0xEF },
        (ThemeMode::Dark, ThemeSlot::VariableBuiltin) => RgbColor { r: 0xD6, g: 0xB1, b: 0x8F },
        (ThemeMode::Dark, ThemeSlot::VariableParameter) => RgbColor { r: 0xB7, g: 0xD4, b: 0xA8 },
        (ThemeMode::Dark, ThemeSlot::Property) => RgbColor { r: 0xD4, g: 0xA6, b: 0xE8 },
        (ThemeMode::Dark, ThemeSlot::Tag) => RgbColor { r: 0xF0, g: 0xA5, b: 0x7E },
        (ThemeMode::Dark, ThemeSlot::Attribute) => RgbColor { r: 0xE9, g: 0xB9, b: 0x8A },
        (ThemeMode::Dark, ThemeSlot::Label) => RgbColor { r: 0xE6, g: 0x9C, b: 0xCF },
        (ThemeMode::Dark, ThemeSlot::MarkupHeading) => RgbColor { r: 0xF2, g: 0xA8, b: 0xDA },
        (ThemeMode::Dark, ThemeSlot::MarkupLink) => RgbColor { r: 0x8E, g: 0xC4, b: 0xFF },
        (ThemeMode::Dark, ThemeSlot::MarkupEmphasis) => RgbColor { r: 0xF5, g: 0x9E, b: 0xB0 },
        (ThemeMode::Dark, ThemeSlot::MarkupRaw) => RgbColor { r: 0xC3, g: 0xD7, b: 0x9A },
        (ThemeMode::Dark, ThemeSlot::Punctuation) => RgbColor { r: 0xBF, g: 0xC6, b: 0xD9 },
    }
}

/// ED-04 compatibility alias delegating to the business color; no longer a neutral gray.
pub fn placeholder(theme: ThemeMode, slot: ThemeSlot) -> RgbColor {
    builtin_color(theme, slot)
}

/// One theme's slot-to-color table (27 entries).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "protocol", derive(serde::Serialize, serde::Deserialize, ts_rs::TS))]
pub struct ThemePalette {
    pub mode: ThemeMode,
    pub slots: BTreeMap<ThemeSlot, RgbColor>,
}

impl ThemePalette {
    /// Build the built-in business palette for a mode (all 27 slots).
    pub fn builtin(mode: ThemeMode) -> Self {
        let slots = ThemeSlot::ALL
            .into_iter()
            .map(|slot| (slot, builtin_color(mode, slot)))
            .collect();
        Self { mode, slots }
    }

    /// ED-04 compatibility alias delegating to [`ThemePalette::builtin`].
    pub fn placeholder(mode: ThemeMode) -> Self {
        Self::builtin(mode)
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
    /// The built-in light/dark business palette set.
    pub fn builtin_set() -> Self {
        Self {
            light: ThemePalette::builtin(ThemeMode::Light),
            dark: ThemePalette::builtin(ThemeMode::Dark),
        }
    }

    /// ED-04 compatibility alias delegating to [`ThemePalettes::builtin_set`].
    pub fn placeholder_set() -> Self {
        Self::builtin_set()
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

    use std::collections::BTreeSet;
    use std::fs;
    use std::path::Path;

    /// Minimal strict JSON value produced only inside the test build.
    #[derive(Debug, Clone, PartialEq)]
    enum Json {
        Null,
        Bool(bool),
        Number(String),
        Str(String),
        Array(Vec<Json>),
        Object(BTreeMap<String, Json>),
    }

    impl Json {
        fn as_object(&self) -> &BTreeMap<String, Json> {
            match self {
                Json::Object(map) => map,
                other => panic!("expected JSON object, got {:?}", other),
            }
        }

        fn as_str(&self) -> &str {
            match self {
                Json::Str(s) => s,
                other => panic!("expected JSON string, got {:?}", other),
            }
        }
    }

    /// Self-contained strict recursive-descent JSON parser (no new dependencies).
    struct JsonParser<'a> {
        src: &'a str,
        pos: usize,
    }

    impl<'a> JsonParser<'a> {
        fn new(src: &'a str) -> Self {
            Self { src, pos: 0 }
        }

        fn decode(mut self) -> Json {
            self.skip_ws();
            let value = self.parse_value();
            self.skip_ws();
            assert_eq!(self.pos, self.src.len(), "trailing garbage after JSON value");
            value
        }

        fn peek(&self) -> Option<u8> {
            self.src.as_bytes().get(self.pos).copied()
        }

        fn skip_ws(&mut self) {
            while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
                self.pos += 1;
            }
        }

        fn expect(&mut self, byte: u8) {
            assert_eq!(
                self.peek(),
                Some(byte),
                "expected '{}' at byte {}",
                byte as char,
                self.pos
            );
            self.pos += 1;
        }

        fn expect_literal(&mut self, literal: &str) {
            assert!(
                self.src[self.pos..].starts_with(literal),
                "expected {} at byte {}",
                literal,
                self.pos
            );
            self.pos += literal.len();
        }

        fn parse_value(&mut self) -> Json {
            self.skip_ws();
            match self.peek() {
                Some(b'{') => self.parse_object(),
                Some(b'[') => self.parse_array(),
                Some(b'"') => Json::Str(self.parse_string()),
                Some(b't') => {
                    self.expect_literal("true");
                    Json::Bool(true)
                }
                Some(b'f') => {
                    self.expect_literal("false");
                    Json::Bool(false)
                }
                Some(b'n') => {
                    self.expect_literal("null");
                    Json::Null
                }
                Some(b'-' | b'0'..=b'9') => self.parse_number(),
                other => panic!("unexpected byte {:?} at {}", other, self.pos),
            }
        }

        fn parse_object(&mut self) -> Json {
            self.expect(b'{');
            let mut map = BTreeMap::new();
            self.skip_ws();
            if self.peek() == Some(b'}') {
                self.pos += 1;
                return Json::Object(map);
            }
            loop {
                self.skip_ws();
                self.expect(b'"');
                let key = self.parse_string_body();
                self.skip_ws();
                self.expect(b':');
                let value = self.parse_value();
                assert!(map.insert(key, value).is_none(), "duplicate JSON object key");
                self.skip_ws();
                match self.peek() {
                    Some(b',') => self.pos += 1,
                    Some(b'}') => {
                        self.pos += 1;
                        return Json::Object(map);
                    }
                    other => panic!("expected ',' or '}}' at byte {}, got {:?}", self.pos, other),
                }
            }
        }

        fn parse_array(&mut self) -> Json {
            self.expect(b'[');
            let mut items = Vec::new();
            self.skip_ws();
            if self.peek() == Some(b']') {
                self.pos += 1;
                return Json::Array(items);
            }
            loop {
                items.push(self.parse_value());
                self.skip_ws();
                match self.peek() {
                    Some(b',') => self.pos += 1,
                    Some(b']') => {
                        self.pos += 1;
                        return Json::Array(items);
                    }
                    other => panic!("expected ',' or ']' at byte {}, got {:?}", self.pos, other),
                }
            }
        }

        fn parse_string(&mut self) -> String {
            self.expect(b'"');
            self.parse_string_body()
        }

        fn parse_string_body(&mut self) -> String {
            let mut out = String::new();
            let mut chunk_start = self.pos;
            loop {
                let byte = self.peek().expect("unterminated JSON string");
                match byte {
                    b'"' => {
                        out.push_str(&self.src[chunk_start..self.pos]);
                        self.pos += 1;
                        return out;
                    }
                    b'\\' => {
                        out.push_str(&self.src[chunk_start..self.pos]);
                        self.pos += 1;
                        let esc = self.peek().expect("unterminated JSON escape");
                        self.pos += 1;
                        match esc {
                            b'"' => out.push('"'),
                            b'\\' => out.push('\\'),
                            b'/' => out.push('/'),
                            b'b' => out.push('\u{0008}'),
                            b'f' => out.push('\u{000C}'),
                            b'n' => out.push('\n'),
                            b'r' => out.push('\r'),
                            b't' => out.push('\t'),
                            b'u' => {
                                let code = self.parse_hex4();
                                let ch = if (0xD800..=0xDBFF).contains(&code) {
                                    self.expect(b'\\');
                                    self.expect(b'u');
                                    let low = self.parse_hex4();
                                    assert!(
                                        (0xDC00..=0xDFFF).contains(&low),
                                        "invalid low surrogate"
                                    );
                                    let combined = 0x10000
                                        + ((u32::from(code) - 0xD800) << 10)
                                        + (u32::from(low) - 0xDC00);
                                    char::from_u32(combined).expect("invalid surrogate pair")
                                } else {
                                    char::from_u32(u32::from(code)).expect("invalid unicode escape")
                                };
                                out.push(ch);
                            }
                            other => panic!(
                                "illegal JSON escape '{}' at byte {}",
                                other as char, self.pos
                            ),
                        }
                        chunk_start = self.pos;
                    }
                    0x00..=0x1F => panic!("unescaped control byte {} in JSON string", byte),
                    _ => {
                        let len = self.src[self.pos..]
                            .chars()
                            .next()
                            .expect("valid utf-8")
                            .len_utf8();
                        self.pos += len;
                    }
                }
            }
        }

        fn parse_hex4(&mut self) -> u16 {
            let mut value = 0u16;
            for _ in 0..4 {
                let byte = self.peek().expect("truncated \\uXXXX escape");
                let digit = match byte {
                    b'0'..=b'9' => u16::from(byte - b'0'),
                    b'a'..=b'f' => u16::from(byte - b'a' + 10),
                    b'A'..=b'F' => u16::from(byte - b'A' + 10),
                    _ => panic!("invalid hex digit in \\uXXXX escape"),
                };
                value = value * 16 + digit;
                self.pos += 1;
            }
            value
        }

        fn parse_number(&mut self) -> Json {
            let start = self.pos;
            if self.peek() == Some(b'-') {
                self.pos += 1;
            }
            match self.peek() {
                Some(b'0') => self.pos += 1,
                Some(b'1'..=b'9') => {
                    while matches!(self.peek(), Some(b'0'..=b'9')) {
                        self.pos += 1;
                    }
                }
                other => panic!("invalid JSON number at byte {}, got {:?}", self.pos, other),
            }
            if self.peek() == Some(b'.') {
                self.pos += 1;
                assert!(matches!(self.peek(), Some(b'0'..=b'9')), "missing fraction digits");
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            if matches!(self.peek(), Some(b'e' | b'E')) {
                self.pos += 1;
                if matches!(self.peek(), Some(b'+' | b'-')) {
                    self.pos += 1;
                }
                assert!(matches!(self.peek(), Some(b'0'..=b'9')), "missing exponent digits");
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            Json::Number(self.src[start..self.pos].to_string())
        }
    }

    fn ui_theme_resource() -> Json {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../resources/ui_theme.json");
        let bytes = fs::read(&path).expect("read resources/ui_theme.json");
        assert!(
            !bytes.starts_with(&[0xEF, 0xBB, 0xBF]),
            "ui_theme.json must be UTF-8 without BOM"
        );
        assert!(
            !bytes.windows(2).any(|w| w == b"\r\n"),
            "ui_theme.json must use LF line endings"
        );
        let text = std::str::from_utf8(&bytes).expect("ui_theme.json must be valid UTF-8");
        JsonParser::new(text).decode()
    }

    fn parse_hex_color(value: &str) -> RgbColor {
        assert_eq!(value.len(), 7, "expected #RRGGBB color, got {:?}", value);
        assert!(value.starts_with('#'), "expected #RRGGBB color, got {:?}", value);
        let hex = &value[1..];
        assert!(
            hex.bytes().all(|b| b.is_ascii_hexdigit()),
            "expected #RRGGBB color, got {:?}",
            value
        );
        let channel = |offset: usize| u8::from_str_radix(&hex[offset..offset + 2], 16).unwrap();
        RgbColor {
            r: channel(0),
            g: channel(2),
            b: channel(4),
        }
    }

    fn relative_luminance(color: RgbColor) -> f64 {
        let linear = |channel: u8| {
            let c = f64::from(channel) / 255.0;
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
    }

    fn contrast_ratio(a: RgbColor, b: RgbColor) -> f64 {
        let la = relative_luminance(a);
        let lb = relative_luminance(b);
        let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn builtin_palettes_cover_all_27_slots_with_distinct_non_gray_colors() {
        let light = ThemePalette::builtin(ThemeMode::Light);
        let dark = ThemePalette::builtin(ThemeMode::Dark);
        assert_eq!(light.mode, ThemeMode::Light);
        assert_eq!(dark.mode, ThemeMode::Dark);
        assert_eq!(light.slots.len(), 27);
        assert_eq!(dark.slots.len(), 27);
        for slot in ThemeSlot::ALL {
            let l = light.slots[&slot];
            let d = dark.slots[&slot];
            assert_ne!(l, d, "same slot differs between themes: {}", slot.as_str());
            assert!(l.r != l.g || l.g != l.b, "light {} is gray", slot.as_str());
            assert!(d.r != d.g || d.g != d.b, "dark {} is gray", slot.as_str());
            assert_eq!(placeholder(ThemeMode::Light, slot), l);
            assert_eq!(placeholder(ThemeMode::Dark, slot), d);
            assert_eq!(builtin_color(ThemeMode::Light, slot), l);
            assert_eq!(builtin_color(ThemeMode::Dark, slot), d);
        }
        let distinct_light: BTreeSet<RgbColor> = light.slots.values().copied().collect();
        let distinct_dark: BTreeSet<RgbColor> = dark.slots.values().copied().collect();
        assert_eq!(distinct_light.len(), 27);
        assert_eq!(distinct_dark.len(), 27);
        assert_eq!(ThemePalette::placeholder(ThemeMode::Light), light);
        assert_eq!(ThemePalette::placeholder(ThemeMode::Dark), dark);
        let set = ThemePalettes::builtin_set();
        assert_eq!(set.for_mode(ThemeMode::Light), light);
        assert_eq!(set.for_mode(ThemeMode::Dark), dark);
        assert_eq!(ThemePalettes::placeholder_set(), set);
    }

    #[test]
    fn builtin_colors_meet_contrast_against_chrome_background() {
        let resource = ui_theme_resource();
        let chrome = resource.as_object()["chrome"].as_object();
        let light_bg = parse_hex_color(chrome["light"].as_object()["background"].as_str());
        let dark_bg = parse_hex_color(chrome["dark"].as_object()["background"].as_str());
        for (mode, bg) in [(ThemeMode::Light, light_bg), (ThemeMode::Dark, dark_bg)] {
            let palette = ThemePalette::builtin(mode);
            for slot in ThemeSlot::ALL {
                let ratio = contrast_ratio(palette.slots[&slot], bg);
                assert!(
                    ratio >= 3.0,
                    "{:?} {} contrast {:.2}:1 below 3.0",
                    mode,
                    slot.as_str(),
                    ratio
                );
            }
        }
    }

    #[test]
    fn ui_theme_resource_is_valid_json_with_matching_chrome_and_strings() {
        let resource = ui_theme_resource();
        let top = resource.as_object();
        assert_eq!(top.len(), 2);
        assert!(top.contains_key("chrome"));
        assert!(top.contains_key("strings"));
        let chrome = top["chrome"].as_object();
        assert_eq!(chrome.len(), 2);
        assert!(chrome.contains_key("light"));
        assert!(chrome.contains_key("dark"));
        let expected_chrome_keys = [
            "background",
            "foreground",
            "gutter_background",
            "gutter_foreground",
            "border",
            "selection",
            "button_background",
            "button_foreground",
            "banner_foreground",
            "notice_foreground",
            "preedit_background",
            "preedit_border",
        ];
        let light = chrome["light"].as_object();
        let dark = chrome["dark"].as_object();
        assert_eq!(light.len(), expected_chrome_keys.len());
        assert_eq!(dark.len(), expected_chrome_keys.len());
        for key in expected_chrome_keys {
            let l = parse_hex_color(light[key].as_str());
            let d = parse_hex_color(dark[key].as_str());
            assert_ne!(l, d, "chrome key {} has identical light/dark color", key);
        }
        let contrast_pairs = [
            ("foreground", "background"),
            ("gutter_foreground", "gutter_background"),
            ("button_foreground", "button_background"),
            ("banner_foreground", "background"),
            ("notice_foreground", "background"),
            ("preedit_border", "preedit_background"),
            ("foreground", "selection"),
            ("foreground", "button_background"),
            ("foreground", "preedit_background"),
        ];
        for (mode, colors) in [("light", light), ("dark", dark)] {
            for (fg, bg) in contrast_pairs {
                let ratio = contrast_ratio(
                    parse_hex_color(colors[fg].as_str()),
                    parse_hex_color(colors[bg].as_str()),
                );
                assert!(
                    ratio >= 3.0,
                    "{} {}/{} contrast {:.2}:1 below 3.0",
                    mode,
                    fg,
                    bg,
                    ratio
                );
            }
        }
        let strings = top["strings"].as_object();
        assert_eq!(strings.len(), 1);
        let zh_cn = strings["zh_cn"].as_object();
        let expected_string_keys = [
            "theme_switch_to_dark",
            "theme_switch_to_light",
            "highlight_disable_button",
            "highlight_enable_button",
            "highlight_disabled_hint",
            "highlight_auto_hint",
            "degrade_banner_prefix",
            "degrade_banner_hint_format",
            "degrade_reason_suffix",
            "readonly_write_rejected",
            "external_change_detected",
            "reload_button",
            "keep_editing_button",
            "output_panel_title",
            "latency_cold_start_note",
            "latency_frontend_note",
            "core_estimate_label",
            "rope_estimate_label",
        ];
        assert_eq!(zh_cn.len(), expected_string_keys.len());
        for key in expected_string_keys {
            assert!(
                !zh_cn[key].as_str().trim().is_empty(),
                "empty string for key {}",
                key
            );
        }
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
