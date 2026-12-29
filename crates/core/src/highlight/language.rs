//! Syntax highlighting foundation: language identity, grammar lookup and the
//! shared highlight capture vocabulary.
//!
//! This module owns its own language identity on purpose: the editing
//! assistance scanner in `crate::edit` is a separate, independent mechanism
//! (see `design.md` isolation red line). The two never call each other and
//! never share an enum.

use std::path::Path;

use tree_sitter::{Language, LanguageError, Parser};

/// The unified highlight capture vocabulary shared by the highlighting engine
/// (sub-2) and the theme token mapping (sub-4).
///
/// Every capture name used by the self-built `queries/*.scm` assets must be a
/// member of this list; the order is the order sub-2 has to pass to
/// `HighlightConfiguration::configure`.
///
/// The vocabulary intentionally does **not** contain the upstream capture names
/// (`none`, `text.title`, `string.special.key`, ...): upstream grammars use 6 to
/// 29 mutually incompatible names, which would leak an unmanageable mapping
/// surface into sub-4.
pub const HIGHLIGHT_CAPTURE_VOCABULARY: &'static [&'static str] = &[
    "keyword",
    "keyword.control",
    "keyword.type",
    "operator",
    "string",
    "string.escape",
    "number",
    "boolean",
    "constant",
    "comment",
    "comment.documentation",
    "function",
    "function.call",
    "type",
    "type.builtin",
    "variable",
    "variable.builtin",
    "variable.parameter",
    "property",
    "tag",
    "attribute",
    "label",
    "markup.heading",
    "markup.link",
    "markup.emphasis",
    "markup.raw",
    "punctuation",
];

/// The user visible highlighting languages (the six languages of AC-2).
///
/// The enum is the single source of truth for file type mapping, protocol
/// fields and theme slot mapping. `Language::name()` is **not** usable as an
/// identity: it returns `None` for the cpp / json / xml grammars.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum HighlightLanguage {
    CSharp,
    Lua,
    Cpp,
    Json,
    Xml,
    Markdown,
}

impl HighlightLanguage {
    /// All six languages in a fixed order (for tests and iteration).
    pub const ALL: [HighlightLanguage; 6] = [
        HighlightLanguage::CSharp,
        HighlightLanguage::Lua,
        HighlightLanguage::Cpp,
        HighlightLanguage::Json,
        HighlightLanguage::Xml,
        HighlightLanguage::Markdown,
    ];

    /// Stable identifier used by protocol fields, theme slots and logs.
    ///
    /// The values are fixed to `csharp` / `lua` / `cpp` / `json` / `xml` /
    /// `markdown`.
    pub fn id(self) -> &'static str {
        match self {
            HighlightLanguage::CSharp => "csharp",
            HighlightLanguage::Lua => "lua",
            HighlightLanguage::Cpp => "cpp",
            HighlightLanguage::Json => "json",
            HighlightLanguage::Xml => "xml",
            HighlightLanguage::Markdown => "markdown",
        }
    }

    /// Resolve a language from a file extension (ASCII case insensitive).
    ///
    /// The extension may be given with or without the leading dot. An
    /// unrecognised extension returns `None`, which means *no highlighting at
    /// all* — never an error and never a fallback grammar.
    pub fn from_extension(ext: &str) -> Option<Self> {
        let ext = ext.strip_prefix('.').unwrap_or(ext);
        if ext.is_empty() {
            return None;
        }
        match ext.to_ascii_lowercase().as_str() {
            "cs" => Some(HighlightLanguage::CSharp),
            "lua" => Some(HighlightLanguage::Lua),
            "cpp" | "cc" | "cxx" | "hpp" | "h" | "hxx" | "hh" | "inl" => {
                Some(HighlightLanguage::Cpp)
            }
            "json" => Some(HighlightLanguage::Json),
            "xml" | "xsd" | "xsl" | "xslt" | "csproj" | "props" | "targets" => {
                Some(HighlightLanguage::Xml)
            }
            "md" | "markdown" => Some(HighlightLanguage::Markdown),
            _ => None,
        }
    }

    /// Resolve a language from a file path (only the last extension counts).
    ///
    /// A path without an extension and a dot file (a name starting with `.`)
    /// both return `None`.
    pub fn from_path(path: &Path) -> Option<Self> {
        let name = path.file_name()?.to_str()?;
        if name.starts_with('.') {
            // Dot file: treated as a hidden file without an extension.
            return None;
        }
        let (_, ext) = name.rsplit_once('.')?;
        Self::from_extension(ext)
    }

    /// The primary grammar of the language.
    ///
    /// Markdown uses the block grammar, XML uses the XML grammar, every other
    /// language uses its single grammar. Grammars are process wide read-only
    /// static data; `Language::new` only takes a static pointer, so building
    /// one per call is cheap.
    pub fn grammar(self) -> Language {
        match self {
            HighlightLanguage::CSharp => Language::from(tree_sitter_c_sharp::LANGUAGE),
            HighlightLanguage::Lua => Language::from(tree_sitter_lua::LANGUAGE),
            HighlightLanguage::Cpp => Language::from(tree_sitter_cpp::LANGUAGE),
            HighlightLanguage::Json => Language::from(tree_sitter_json::LANGUAGE),
            HighlightLanguage::Xml => Language::from(tree_sitter_xml::LANGUAGE_XML),
            HighlightLanguage::Markdown => Language::from(tree_sitter_md::LANGUAGE),
        }
    }

    /// The auxiliary grammar of the language, if the language has one.
    ///
    /// Markdown exposes the inline grammar (block content is parsed by the
    /// inline grammar), XML exposes the DTD grammar (for standalone DTD
    /// documents). Every other language returns `None`.
    pub fn auxiliary_grammar(self) -> Option<Language> {
        match self {
            HighlightLanguage::Xml => Some(Language::from(tree_sitter_xml::LANGUAGE_DTD)),
            HighlightLanguage::Markdown => Some(Language::from(tree_sitter_md::INLINE_LANGUAGE)),
            _ => None,
        }
    }

    /// The self-built highlight query source (`queries/<lang>.scm`).
    ///
    /// The queries are embedded into the binary with `include_str!`; the
    /// upstream query constants are deliberately **not** used because their
    /// capture names are mutually incompatible across grammars.
    pub fn highlights_query(self) -> &'static str {
        match self {
            HighlightLanguage::CSharp => include_str!("queries/csharp.scm"),
            HighlightLanguage::Lua => include_str!("queries/lua.scm"),
            HighlightLanguage::Cpp => include_str!("queries/cpp.scm"),
            HighlightLanguage::Json => include_str!("queries/json.scm"),
            HighlightLanguage::Xml => include_str!("queries/xml.scm"),
            HighlightLanguage::Markdown => include_str!("queries/markdown.scm"),
        }
    }

    /// The self-built injection query source (`injections/<lang>.scm`).
    ///
    /// Only Markdown ships an injection asset: the fenced code block of a
    /// Markdown document is highlighted by the language named in its info
    /// string. Every other language has no language-in-language embedding and
    /// therefore returns `None`.
    ///
    /// The asset lives in `injections/` and **not** in `queries/`: the six
    /// highlight queries of `queries/` are the frozen capture vocabulary
    /// surface of the highlighting foundation, while the injection query uses
    /// the reserved tree-sitter capture names `injection.language` and
    /// `injection.content`, which are deliberately not part of that
    /// vocabulary.
    pub fn injections_query(self) -> Option<&'static str> {
        match self {
            HighlightLanguage::Markdown => Some(include_str!("injections/markdown.scm")),
            _ => None,
        }
    }

    /// Resolve the language of a Markdown code fence info string.
    ///
    /// The info string is the text behind the fence markers, for example
    /// `csharp` in ```` ```csharp ````. The comparison is ASCII case
    /// insensitive and ignores surrounding whitespace.
    ///
    /// An unknown name (for example `python`, which is not one of the six
    /// supported languages) returns `None`; the caller then skips the code
    /// block instead of failing.
    pub fn from_info_string(info: &str) -> Option<Self> {
        let info = info.trim();
        match info.to_ascii_lowercase().as_str() {
            "csharp" | "cs" => Some(HighlightLanguage::CSharp),
            "cpp" | "c++" | "c" => Some(HighlightLanguage::Cpp),
            "json" => Some(HighlightLanguage::Json),
            "xml" => Some(HighlightLanguage::Xml),
            "lua" => Some(HighlightLanguage::Lua),
            "markdown" | "md" => Some(HighlightLanguage::Markdown),
            _ => None,
        }
    }
}

/// The language registry: the single entry point from a file type to a
/// language and from a language to its grammar.
#[derive(Debug, Clone, Copy, Default)]
pub struct LanguageRegistry;

impl LanguageRegistry {
    /// Create the registry. The registry is stateless, so this is a no-op
    /// constructor kept for symmetry with the other core types.
    pub fn new() -> Self {
        LanguageRegistry
    }

    /// Resolve the language of a path.
    ///
    /// An unrecognised path returns `None` (no highlighting, no error, no
    /// fallback grammar).
    pub fn resolve(path: &Path) -> Option<HighlightLanguage> {
        HighlightLanguage::from_path(path)
    }

    /// The primary grammar of a language (process wide read-only static data).
    pub fn grammar(lang: HighlightLanguage) -> Language {
        lang.grammar()
    }

    /// The highlight query source of a language (self-built `.scm` asset).
    pub fn highlights_query(lang: HighlightLanguage) -> &'static str {
        lang.highlights_query()
    }

    /// Create a parser already bound to the given language.
    ///
    /// Every call returns a fresh, independent parser instance; reuse is the
    /// job of the parser pool. The error is passed through unchanged from
    /// `tree_sitter`.
    pub fn create_parser(lang: HighlightLanguage) -> Result<Parser, LanguageError> {
        let mut parser = Parser::new();
        parser.set_language(&lang.grammar())?;
        Ok(parser)
    }

    /// The unified capture vocabulary; identical to
    /// [`HIGHLIGHT_CAPTURE_VOCABULARY`] and in the same order.
    pub fn capture_vocabulary() -> &'static [&'static str] {
        HIGHLIGHT_CAPTURE_VOCABULARY
    }
}
