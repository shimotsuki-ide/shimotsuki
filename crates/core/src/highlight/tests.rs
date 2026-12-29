//! White-box unit tests for the syntax highlighting foundation.
//!
//! The tests cover the extension mapping matrix, the grammar availability of
//! all six languages, the legality of the six self-built query assets, the
//! capture vocabulary and the parser pool reuse invariants.

use std::collections::BTreeSet;
use std::path::Path;

use tree_sitter::{Node, Parser, Query, QueryCursor, StreamingIterator};

use super::language::{HighlightLanguage, LanguageRegistry, HIGHLIGHT_CAPTURE_VOCABULARY};
use super::parser_pool::ParserPool;

const CSHARP_SAMPLE: &str = r#"
// a line comment
using System;

namespace Demo
{
    /// <summary>documentation</summary>
    public class Sample
    {
        private const int Limit = 42;
        private string Name = "hello";
        private bool Enabled = true;
        private object Missing = null;

        public int Count { get; set; }

        public int Compute(int value)
        {
            return value + Limit;
        }
    }
}
"#;

const LUA_SAMPLE: &str = r#"
-- a line comment
local config = { name = "hello", enabled = true }

local function compute(value)
    local text = "hello"
    local number = 42
    local missing = nil
    return value + number
end
"#;

const CPP_SAMPLE: &str = r#"
// a line comment
#include <string>

namespace demo {
class Sample {
private:
    int limit = 42;
    std::string name = "hello";
public:
    int compute(int value) {
        int total = value + limit;
        return total;
    }
};
}

int main() {
    return 0;
}
"#;

const JSON_SAMPLE: &str = r#"// a line comment
{
  "name": "hello",
  "count": 42,
  "enabled": true,
  "extra": null
}
"#;

const XML_SAMPLE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!-- a comment -->
<!DOCTYPE note SYSTEM "note.dtd">
<note id="1">
  <to>Tove</to>
</note>
"#;

const MARKDOWN_SAMPLE: &str = r#"# Title

[label]: https://example.com "Example"

- item
"#;

/// The exact C++ sample the upstream grammar is known to highlight with an
/// empty result; the self-built query must produce a non-empty result.
const CPP_MINIMAL_SAMPLE: &str = "int main() { return 0; }";

/// The four highlight categories a minimal sample has to hit at least three
/// of.
///
/// The five programming languages use the generic "keyword / string / number /
/// comment" taxonomy. Markdown has no keywords, numbers or comments at all, so
/// it uses its own markup taxonomy (heading / link / punctuation / escape)
/// instead; the requirement is the same: at least three of four.
fn categories(lang: HighlightLanguage) -> [&'static [&'static str]; 4] {
    match lang {
        HighlightLanguage::Markdown => [
            &["markup.heading"],
            &["markup.link"],
            &["punctuation"],
            &["string.escape"],
        ],
        _ => [
            &["keyword", "keyword.control", "keyword.type"],
            &["string"],
            &["number"],
            &["comment", "comment.documentation"],
        ],
    }
}

/// Compile the self-built highlight query of a language.
fn build_query(lang: HighlightLanguage) -> Query {
    let language = lang.grammar();
    Query::new(&language, lang.highlights_query())
        .unwrap_or_else(|err| panic!("query for {} must compile: {err}", lang.id()))
}

/// The set of capture names a source snippet produces with the query of a
/// language.
fn capture_names_in(lang: HighlightLanguage, source: &str) -> BTreeSet<String> {
    let language = lang.grammar();
    let query = Query::new(&language, lang.highlights_query())
        .unwrap_or_else(|err| panic!("query for {} must compile: {err}", lang.id()));
    let mut parser = Parser::new();
    parser
        .set_language(&language)
        .unwrap_or_else(|err| panic!("grammar for {} must load: {err}", lang.id()));
    let tree = parser
        .parse(source, None)
        .unwrap_or_else(|| panic!("{} sample must parse", lang.id()));

    let mut names = BTreeSet::new();
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(&query, tree.root_node(), source.as_bytes());
    while let Some(matched) = matches.next() {
        for capture in matched.captures() {
            names.insert(query.capture_names()[capture.index as usize].to_string());
        }
    }
    names
}

/// The role captures a minimal sample has to produce.
///
/// The programming languages must cover the declaration roles of their own
/// language (type name, function name, variable name); JSON and XML have their
/// own roles (member key, element name); Markdown has its markup roles.
fn roles(lang: HighlightLanguage) -> &'static [&'static str] {
    match lang {
        HighlightLanguage::CSharp => &["function", "type", "variable", "property"],
        HighlightLanguage::Lua => &["function", "variable", "property"],
        HighlightLanguage::Cpp => &["function", "type", "variable", "property"],
        HighlightLanguage::Json => &["property"],
        HighlightLanguage::Xml => &["tag", "property"],
        HighlightLanguage::Markdown => &["markup.heading", "markup.link", "punctuation"],
    }
}

/// The number of hit categories of a sample.
fn hit_categories(names: &BTreeSet<String>, groups: &[&[&str]]) -> usize {
    groups
        .iter()
        .filter(|group| group.iter().any(|name| names.contains(*name)))
        .count()
}

/// Find the first node of a given kind in a tree.
fn find_first_node<'tree>(node: Node<'tree>, kind: &str) -> Option<Node<'tree>> {
    if node.kind() == kind {
        return Some(node);
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if let Some(found) = find_first_node(child, kind) {
            return Some(found);
        }
    }
    None
}

/// The number of captures whose range lies inside the first node of a kind.
fn captures_inside(lang: HighlightLanguage, source: &str, kind: &str) -> usize {
    let language = lang.grammar();
    let query = Query::new(&language, lang.highlights_query())
        .unwrap_or_else(|err| panic!("query for {} must compile: {err}", lang.id()));
    let mut parser = Parser::new();
    parser
        .set_language(&language)
        .unwrap_or_else(|err| panic!("grammar for {} must load: {err}", lang.id()));
    let tree = parser
        .parse(source, None)
        .unwrap_or_else(|| panic!("{} sample must parse", lang.id()));
    let Some(container) = find_first_node(tree.root_node(), kind) else {
        panic!("sample must contain a {kind} node");
    };
    let (start, end) = (container.start_byte(), container.end_byte());

    let mut inside = 0;
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(&query, tree.root_node(), source.as_bytes());
    while let Some(matched) = matches.next() {
        for capture in matched.captures() {
            if capture.node.start_byte() >= start && capture.node.end_byte() <= end {
                inside += 1;
            }
        }
    }
    inside
}

#[test]
fn extension_matrix_is_mapped_to_the_expected_language() {
    let expected = [
        ("cs", HighlightLanguage::CSharp),
        ("lua", HighlightLanguage::Lua),
        ("cpp", HighlightLanguage::Cpp),
        ("cc", HighlightLanguage::Cpp),
        ("cxx", HighlightLanguage::Cpp),
        ("hpp", HighlightLanguage::Cpp),
        ("h", HighlightLanguage::Cpp),
        ("json", HighlightLanguage::Json),
        ("xml", HighlightLanguage::Xml),
        ("xsd", HighlightLanguage::Xml),
        ("xsl", HighlightLanguage::Xml),
        ("csproj", HighlightLanguage::Xml),
        ("props", HighlightLanguage::Xml),
        ("targets", HighlightLanguage::Xml),
        ("md", HighlightLanguage::Markdown),
        ("markdown", HighlightLanguage::Markdown),
    ];
    for (ext, lang) in expected {
        assert_eq!(
            HighlightLanguage::from_extension(ext),
            Some(lang),
            "extension {ext} must map to {}",
            lang.id()
        );
        assert_eq!(
            HighlightLanguage::from_extension(&format!(".{ext}")),
            Some(lang),
            "extension .{ext} must map to {}",
            lang.id()
        );
    }
}

#[test]
fn uppercase_extensions_are_matched_case_insensitively() {
    assert_eq!(
        HighlightLanguage::from_extension(".CS"),
        Some(HighlightLanguage::CSharp)
    );
    assert_eq!(
        HighlightLanguage::from_extension(".Cpp"),
        Some(HighlightLanguage::Cpp)
    );
    assert_eq!(
        HighlightLanguage::from_extension(".MD"),
        Some(HighlightLanguage::Markdown)
    );
    assert_eq!(
        HighlightLanguage::from_extension(".XSD"),
        Some(HighlightLanguage::Xml)
    );
}

#[test]
fn unknown_extensions_have_no_highlight_and_no_fallback_grammar() {
    for ext in ["txt", "rs", "toml", "yaml", "hidden", "", "log"] {
        assert_eq!(
            HighlightLanguage::from_extension(ext),
            None,
            "extension {ext} must not resolve to any language"
        );
        assert_eq!(
            HighlightLanguage::from_extension(&format!(".{ext}")),
            None,
            "extension .{ext} must not resolve to any language"
        );
    }
}

#[test]
fn registry_resolves_paths_and_rejects_unknown_ones() {
    assert_eq!(
        LanguageRegistry::resolve(Path::new("src/main.rs")),
        None,
        "a source file of an unknown type must stay unhighlighted"
    );
    assert_eq!(
        LanguageRegistry::resolve(Path::new("README")),
        None,
        "a file without extension must stay unhighlighted"
    );
    assert_eq!(
        LanguageRegistry::resolve(Path::new(".hidden")),
        None,
        "a dot file has no extension"
    );
    assert_eq!(
        LanguageRegistry::resolve(Path::new("src/App.cs")),
        Some(HighlightLanguage::CSharp)
    );
    assert_eq!(
        LanguageRegistry::resolve(Path::new("a.b/notes.md")),
        Some(HighlightLanguage::Markdown)
    );
}

#[test]
fn all_six_languages_share_one_runtime_and_a_compatible_abi() {
    for lang in HighlightLanguage::ALL {
        let mut parser = LanguageRegistry::create_parser(lang)
            .unwrap_or_else(|err| panic!("parser for {} must be created: {err}", lang.id()));
        let grammar = lang.grammar();
        parser
            .set_language(&grammar)
            .unwrap_or_else(|err| panic!("grammar for {} must load: {err}", lang.id()));
        let abi = grammar.abi_version();
        assert!(
            (13..=15).contains(&abi),
            "grammar {} has ABI {abi}, outside the 13..=15 compatibility window",
            lang.id()
        );
    }
}

#[test]
fn auxiliary_grammar_is_exposed_for_markdown_and_xml_only() {
    assert!(HighlightLanguage::Markdown.auxiliary_grammar().is_some());
    assert!(HighlightLanguage::Xml.auxiliary_grammar().is_some());
    for lang in [
        HighlightLanguage::CSharp,
        HighlightLanguage::Lua,
        HighlightLanguage::Cpp,
        HighlightLanguage::Json,
    ] {
        assert!(
            lang.auxiliary_grammar().is_none(),
            "{} has no auxiliary grammar",
            lang.id()
        );
    }
}

#[test]
fn language_identity_comes_from_the_enum_and_not_from_the_grammar_name() {
    let ids: Vec<&str> = HighlightLanguage::ALL
        .iter()
        .map(|lang| lang.id())
        .collect();
    assert_eq!(ids, vec!["csharp", "lua", "cpp", "json", "xml", "markdown"]);

    // The grammar name is not an identity source: several grammars do not
    // report one at all.
    let names: Vec<Option<String>> = HighlightLanguage::ALL
        .iter()
        .map(|lang| {
            let grammar = lang.grammar();
            grammar.name().map(|name| name.to_string())
        })
        .collect();
    assert!(
        names.iter().any(|name| name.is_none()),
        "the grammar name must not be usable as a language identity"
    );
}

#[test]
fn every_highlight_query_compiles_against_its_grammar() {
    for lang in HighlightLanguage::ALL {
        let query = build_query(lang);
        assert!(
            !query.capture_names().is_empty(),
            "query for {} must capture something",
            lang.id()
        );
    }
}

#[test]
fn query_capture_names_stay_inside_the_shared_vocabulary() {
    let vocabulary = LanguageRegistry::capture_vocabulary();
    assert_eq!(vocabulary, HIGHLIGHT_CAPTURE_VOCABULARY);
    for lang in HighlightLanguage::ALL {
        let query = build_query(lang);
        let outside: Vec<&str> = query
            .capture_names()
            .iter()
            .copied()
            .filter(|name| !vocabulary.contains(name))
            .collect();
        assert!(
            outside.is_empty(),
            "query for {} uses capture names outside the vocabulary: {outside:?}",
            lang.id()
        );
    }
}

#[test]
fn vocabulary_excludes_the_upstream_capture_names() {
    let vocabulary = LanguageRegistry::capture_vocabulary();
    for forbidden in ["none", "text.title", "string.special.key", "text.uri"] {
        assert!(
            !vocabulary.contains(&forbidden),
            "the upstream capture name {forbidden} must not leak into the vocabulary"
        );
    }
}

#[test]
fn minimal_samples_hit_at_least_three_categories() {
    let samples = [
        (HighlightLanguage::CSharp, CSHARP_SAMPLE),
        (HighlightLanguage::Lua, LUA_SAMPLE),
        (HighlightLanguage::Cpp, CPP_SAMPLE),
        (HighlightLanguage::Json, JSON_SAMPLE),
        (HighlightLanguage::Xml, XML_SAMPLE),
        (HighlightLanguage::Markdown, MARKDOWN_SAMPLE),
    ];
    for (lang, sample) in samples {
        let names = capture_names_in(lang, sample);
        let groups = categories(lang);
        let hit = hit_categories(&names, &groups);
        assert!(
            hit >= 3,
            "{} sample hit {hit} of 4 categories, expected at least 3; captured names: {names:?}",
            lang.id()
        );
    }
}

#[test]
fn minimal_samples_cover_the_role_captures_of_their_language() {
    let samples = [
        (HighlightLanguage::CSharp, CSHARP_SAMPLE),
        (HighlightLanguage::Lua, LUA_SAMPLE),
        (HighlightLanguage::Cpp, CPP_SAMPLE),
        (HighlightLanguage::Json, JSON_SAMPLE),
        (HighlightLanguage::Xml, XML_SAMPLE),
        (HighlightLanguage::Markdown, MARKDOWN_SAMPLE),
    ];
    for (lang, sample) in samples {
        let names = capture_names_in(lang, sample);
        for role in roles(lang) {
            assert!(
                names.contains(*role),
                "{} sample must produce the {role} capture; captured names: {names:?}",
                lang.id()
            );
        }
    }
}

#[test]
fn cpp_minimal_sample_is_not_empty() {
    let names = capture_names_in(HighlightLanguage::Cpp, CPP_MINIMAL_SAMPLE);
    assert!(
        !names.is_empty(),
        "the self-built C++ query must not produce an empty highlight"
    );
}

#[test]
fn markdown_query_leaves_code_blocks_to_the_injection() {
    let sample = "# Title\n\n```cpp\nint main() { return 0; }\n```\n";
    assert_eq!(
        captures_inside(HighlightLanguage::Markdown, sample, "fenced_code_block"),
        0,
        "the markdown query must not capture inside a code block"
    );
}

#[test]
fn parser_pool_reuses_one_parser_per_language() {
    let mut pool = ParserPool::new();
    assert_eq!(pool.cached_languages(), 0);

    let first = pool.parser(HighlightLanguage::Cpp).unwrap() as *const Parser;
    let second = pool.parser(HighlightLanguage::Cpp).unwrap() as *const Parser;
    assert_eq!(
        first, second,
        "the same language must reuse the same parser"
    );
    assert_eq!(pool.cached_languages(), 1);

    let other = pool.parser(HighlightLanguage::Json).unwrap() as *const Parser;
    assert_ne!(first, other, "a different language must get its own parser");
    assert_eq!(pool.cached_languages(), 2);

    let mut used = 0;
    for lang in HighlightLanguage::ALL {
        let before = pool.cached_languages();
        pool.parser(lang).unwrap();
        let after = pool.cached_languages();
        used += 1;
        assert!(
            after >= before,
            "the cached language count must not decrease"
        );
        assert!(
            after <= before + 1,
            "one request must add at most one parser to the pool"
        );
        assert!(
            after <= HighlightLanguage::ALL.len(),
            "the pool must not hold more parsers than there are languages"
        );
    }
    assert_eq!(pool.cached_languages(), HighlightLanguage::ALL.len());
    assert!(used == HighlightLanguage::ALL.len());
}

#[test]
fn create_parser_returns_independent_instances() {
    let first = LanguageRegistry::create_parser(HighlightLanguage::Lua).unwrap();
    let second = LanguageRegistry::create_parser(HighlightLanguage::Lua).unwrap();
    assert!(
        !std::ptr::eq(&first, &second),
        "every call must return an independent parser"
    );
}
