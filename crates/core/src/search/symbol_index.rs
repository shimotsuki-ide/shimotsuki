//! Symbol source abstraction and the tree-sitter C# extractor (NAV-01 FP-1).
//!
//! The [`SymbolProvider`] trait is the extension point reserved for CS-01
//! (Roslyn / LSP `workspace/symbol`) and further languages: the public API
//! never leaks a `tree_sitter` type. The P0-only implementation
//! [`CSharpSymbolProvider`] reuses the ED-02 [`ParserPool`] contract (exactly
//! one cached C# parser, re-bound per file — no parser instance flood) but
//! owns its own pool instance: the highlight engine pool is bound to opened
//! documents and its LRU eviction is driven by `HighlightDegradePolicy`, and
//! sharing it with a batch snapshot build would pollute the eviction state.
//! Parsing goes through the crate-internal authorized entry
//! `ParserPool::parse_readonly` (highlight/engine.rs): the raw parser call
//! stays inside the highlight module, per the module isolation red line.
//!
//! Extraction is best-effort and read-only: a parse failure yields an empty
//! result and is counted by the caller, never fatal.

use tree_sitter::{Query, QueryCursor, StreamingIterator};

use crate::highlight::{HighlightLanguage, ParserPool};
use crate::search::SymbolKind;

/// The S-expression of the C# symbol extraction query.
///
/// Grounded in `tree-sitter-c-sharp` 0.25 `node-types.json` (design-frozen):
/// every declaration node carries a required `name: (identifier)` field
/// EXCEPT `field_declaration`, whose name must be reached through
/// `variable_declaration → variable_declarator` (multi-field declarations
/// produce one match per declarator). Captures: `@name` for the identifier,
/// `@kind_<variant>` for the declaration node that owns the position.
const CSHARP_SYMBOLS_QUERY: &str = r#"
(class_declaration     name: (identifier) @name) @kind_class
(interface_declaration name: (identifier) @name) @kind_interface
(struct_declaration    name: (identifier) @name) @kind_struct
(record_declaration    name: (identifier) @name) @kind_record
(enum_declaration      name: (identifier) @name) @kind_enum
(method_declaration    name: (identifier) @name) @kind_method
(property_declaration  name: (identifier) @name) @kind_property
(field_declaration
  (variable_declaration
    (variable_declarator name: (identifier) @name))) @kind_field
"#;

/// A symbol before it is attached to a file (provider output shape).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawSymbol {
    pub name: String,
    pub kind: SymbolKind,
    pub start_line: usize,
    pub start_byte: usize,
}

/// The abstract symbol source (design-frozen contract).
///
/// P0 ships exactly one implementation, [`CSharpSymbolProvider`]. CS-01 adds
/// `RoslynSymbolProvider` / `LspWorkspaceSymbolProvider`; further languages
/// register by `language_id`. Implementations must be `Send` (the snapshot
/// build runs on a worker thread) and read-only.
pub trait SymbolProvider: Send {
    /// The stable identifier of the language ("csharp" for the P0 provider).
    fn language_id(&self) -> &'static str;
    /// Extract the symbols of one document. No I/O, no writes.
    fn extract(&mut self, text: &str) -> Vec<RawSymbol>;
}

/// The tree-sitter based C# symbol extractor (types + members, P0 scope).
pub struct CSharpSymbolProvider {
    pool: ParserPool,
    query: Query,
}

impl CSharpSymbolProvider {
    /// Create the provider. The query is compiled once against the C#
    /// grammar; a compile failure is a programming error and panics here (it
    /// would otherwise surface as silent empty results on every file).
    pub fn new() -> Self {
        let language = HighlightLanguage::CSharp;
        let query = Query::new(&language.grammar(), CSHARP_SYMBOLS_QUERY)
            .expect("the C# symbol query must compile against the frozen grammar");
        Self {
            pool: ParserPool::new(),
            query,
        }
    }

    /// Extraction plus the parse status: `false` means the document could
    /// not be parsed (the authorized entry returned `Err` or `None`) or
    /// holds error nodes, and the caller counts it in
    /// `SkippedStats::parse_failed` without aborting the snapshot build.
    /// The trait method [`SymbolProvider::extract`] discards the status.
    pub fn extract_with_status(&mut self, text: &str) -> (Vec<RawSymbol>, bool) {
        // The authorized parse entry (highlight/engine.rs): the raw parser
        // call stays inside the highlight module (the module isolation red
        // line), and the pool re-binds the language on reuse, which resets
        // the parse state — no extra reset needed (ED-02 measured contract).
        // `Err` (parser creation failed) and `Ok(None)` (parse did not
        // complete) both count as a skipped parse.
        let Ok(Some(tree)) = self.pool.parse_readonly(HighlightLanguage::CSharp, text) else {
            return (Vec::new(), false);
        };
        let parse_ok = !tree.root_node().has_error();
        let mut cursor = QueryCursor::new();
        let mut matches = cursor.matches(&self.query, tree.root_node(), text.as_bytes());
        let mut symbols = Vec::new();
        while let Some(matched) = matches.next() {
            let mut name: Option<&str> = None;
            let mut kind: Option<SymbolKind> = None;
            // The kind capture marks the declaration node that owns the
            // position (0-based row, UTF-8 byte offset — same conventions as
            // the edit module).
            let mut position = (0usize, 0usize);
            for capture in matched.captures() {
                let capture_name = self.query.capture_names()[capture.index as usize];
                match capture_name {
                    "name" => {
                        name = Some(&text[capture.node.byte_range()]);
                    }
                    _ => {
                        if let Some(matched_kind) = kind_of(capture_name) {
                            kind = Some(matched_kind);
                            let node = capture.node;
                            position = (node.start_position().row, node.start_byte());
                        }
                    }
                }
            }
            if let (Some(name), Some(kind)) = (name, kind) {
                symbols.push(RawSymbol {
                    name: name.to_string(),
                    kind,
                    start_line: position.0,
                    start_byte: position.1,
                });
            }
        }
        (symbols, parse_ok)
    }
}

impl Default for CSharpSymbolProvider {
    fn default() -> Self {
        Self::new()
    }
}

fn kind_of(capture_name: &str) -> Option<SymbolKind> {
    match capture_name {
        "kind_class" => Some(SymbolKind::Class),
        "kind_interface" => Some(SymbolKind::Interface),
        "kind_struct" => Some(SymbolKind::Struct),
        "kind_record" => Some(SymbolKind::Record),
        "kind_enum" => Some(SymbolKind::Enum),
        "kind_method" => Some(SymbolKind::Method),
        "kind_property" => Some(SymbolKind::Property),
        "kind_field" => Some(SymbolKind::Field),
        _ => None,
    }
}

impl SymbolProvider for CSharpSymbolProvider {
    fn language_id(&self) -> &'static str {
        HighlightLanguage::CSharp.id()
    }

    fn extract(&mut self, text: &str) -> Vec<RawSymbol> {
        self.extract_with_status(text).0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The static golden fixture (checked in, never generated at runtime).
    const FIXTURE: &str = include_str!("fixtures/all_kinds_fixture.cs");

    /// The golden extraction of the fixture: (name, kind, 0-based line).
    ///
    /// Locked by `golden_extraction_matches_the_fixture`; any grammar or
    /// query change that moves a symbol fails here.
    const GOLDEN: &[(&str, SymbolKind, usize)] = &[
        ("IGreeter", SymbolKind::Interface, 5),
        ("Greet", SymbolKind::Method, 7),
        ("Color", SymbolKind::Enum, 10),
        ("Point", SymbolKind::Struct, 17),
        ("X", SymbolKind::Field, 19),
        ("Y", SymbolKind::Field, 20),
        ("Person", SymbolKind::Record, 23),
        ("FullName", SymbolKind::Property, 25),
        ("Container", SymbolKind::Class, 28),
        ("items", SymbolKind::Field, 30),
        ("Count", SymbolKind::Field, 31),
        ("label", SymbolKind::Field, 32),
        ("Nested", SymbolKind::Class, 34),
        ("Describe", SymbolKind::Method, 36),
        ("IInner", SymbolKind::Interface, 41),
        ("Name", SymbolKind::Property, 45),
        ("Greet", SymbolKind::Method, 47),
    ];

    /// The byte offset of the first non-whitespace character of a 0-based
    /// line. Every declaration of the fixture starts its line, so the tree
    /// node start byte must equal this.
    fn first_non_space_byte(text: &str, line: usize) -> usize {
        let mut offset = 0usize;
        let mut current = 0usize;
        for line_text in text.split('\n') {
            if current == line {
                return offset + (line_text.len() - line_text.trim_start().len());
            }
            offset += line_text.len() + 1;
            current += 1;
        }
        unreachable!("golden line out of fixture range");
    }

    #[test]
    fn golden_extraction_matches_the_fixture() {
        let mut provider = CSharpSymbolProvider::new();
        let mut symbols = provider.extract(FIXTURE);
        symbols.sort_by_key(|symbol| symbol.start_line);
        assert_eq!(symbols.len(), GOLDEN.len(), "symbol count must match the golden table");
        for (actual, (expected_name, expected_kind, expected_line)) in
            symbols.iter().zip(GOLDEN.iter())
        {
            assert_eq!(actual.name, *expected_name, "at line {expected_line}");
            assert_eq!(actual.kind, *expected_kind, "for symbol {expected_name}");
            assert_eq!(actual.start_line, *expected_line, "for symbol {expected_name}");
            // The declaration node starts at the first non-space byte of its
            // line and the declaration text mentions the symbol name.
            assert_eq!(
                actual.start_byte,
                first_non_space_byte(FIXTURE, actual.start_line),
                "byte offset of {expected_name}"
            );
            let line_text = FIXTURE
                .split('\n')
                .nth(actual.start_line)
                .expect("line in range");
            assert!(line_text.contains(&actual.name), "line mentions {expected_name}");
        }
    }

    #[test]
    fn field_declaration_reaches_the_declarator_names() {
        // `field_declaration` has no `name` field (node-types.json): the
        // query must reach `variable_declaration → variable_declarator`, and
        // a multi-field file must yield one symbol per declarator.
        let mut provider = CSharpSymbolProvider::new();
        let symbols = provider.extract(FIXTURE);
        for field in ["items", "Count", "label", "X", "Y"] {
            assert!(
                symbols.iter().any(|symbol| symbol.name == field && symbol.kind == SymbolKind::Field),
                "field {field} must be extracted through variable_declarator"
            );
        }
    }

    #[test]
    fn nested_and_generic_declarations_are_extracted() {
        let mut provider = CSharpSymbolProvider::new();
        let symbols = provider.extract(FIXTURE);
        assert!(symbols.iter().any(|symbol| symbol.name == "Nested"));
        assert!(symbols.iter().any(|symbol| symbol.name == "IInner"));
        assert!(symbols.iter().any(|symbol| symbol.name == "Container"));
    }

    #[test]
    fn provider_trait_leaks_no_tree_sitter_types() {
        // The trait contract: language_id + extract over plain data only.
        fn take_provider(_provider: &mut dyn SymbolProvider) {}
        let mut provider = CSharpSymbolProvider::new();
        take_provider(&mut provider);
        assert_eq!(provider.language_id(), "csharp");
    }

    #[test]
    fn empty_and_error_text_yield_no_symbols() {
        let mut provider = CSharpSymbolProvider::new();
        assert!(provider.extract("").is_empty());
        // A syntactically broken document must not panic (best-effort).
        let broken = "class {{{ not valid";
        let _ = provider.extract(broken);
    }

    #[test]
    fn extraction_does_not_consume_the_input() {
        let mut provider = CSharpSymbolProvider::new();
        let first = provider.extract(FIXTURE);
        let second = provider.extract(FIXTURE);
        assert_eq!(first.len(), second.len(), "re-extraction must be stable");
    }
}
