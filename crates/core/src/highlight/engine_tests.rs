//! White-box unit tests of the incremental highlight engine.
//!
//! The tests cover the query legality, the capture vocabulary alignment, the
//! equivalence with the reference implementation, the per language sample
//! coverage, the injection chain, the incrementality and the mutual
//! exclusion of the two parsing paths.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use tree_sitter::{Node, Query};
use tree_sitter_highlight::{Highlight, HighlightConfiguration, HighlightEvent};

use super::engine::{Highlighter, ParseMode};
use super::injection;
use super::language::{HighlightLanguage, HIGHLIGHT_CAPTURE_VOCABULARY};
use super::token::{match_recognised_name, HighlightSpan, HighlightTokenClass};

use crate::buffer::{Document, TextBuffer, TextEdit};
use crate::io::{CoreCommand, CoreEvent};
use crate::test_support::TestDir;

/// The six samples of the repository, one per language.
const SAMPLES: [(HighlightLanguage, &str); 6] = [
    (HighlightLanguage::CSharp, "sample.cs"),
    (HighlightLanguage::Lua, "sample.lua"),
    (HighlightLanguage::Cpp, "sample.cpp"),
    (HighlightLanguage::Json, "sample.json"),
    (HighlightLanguage::Xml, "sample.xml"),
    (HighlightLanguage::Markdown, "sample.md"),
];

/// The path of a sample file of the repository.
fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("highlight")
        .join(name)
}

/// The content of a sample file of the repository.
fn read_sample(name: &str) -> String {
    let path = fixture_path(name);
    let content = std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("the sample {} must exist: {err}", path.display()));
    assert!(
        !content.is_empty(),
        "the sample {} must not be empty",
        path.display()
    );
    content
}

/// A buffer that holds the content of a sample.
fn sample_buffer(lang: HighlightLanguage, source: &str) -> TextBuffer {
    let name = format!("sample.{}", lang.id());
    TextBuffer::from_bytes(name, source.as_bytes()).expect("the sample must be valid UTF-8")
}

/// The spans the self-built highlight path produces.
fn engine_spans(lang: HighlightLanguage, source: &str) -> Vec<HighlightSpan> {
    let buffer = sample_buffer(lang, source);
    let mut highlighter = Highlighter::new();
    highlighter.set_language(Some(lang));
    highlighter
        .reparse_all(&buffer)
        .expect("the sample must be parsed");
    highlighter
        .snapshot()
        .expect("the sample must have a snapshot")
        .spans
}

/// The merged highlight configurations of the reference implementation.
fn reference_configurations() -> HashMap<HighlightLanguage, HighlightConfiguration> {
    let mut configurations = HashMap::new();
    for lang in HighlightLanguage::ALL {
        let grammar = lang.grammar();
        let injection = lang.injections_query().unwrap_or("");
        let mut configuration =
            HighlightConfiguration::new(grammar, lang.id(), lang.highlights_query(), injection, "")
                .expect("the merged query of every language must compile");
        configuration.configure(HIGHLIGHT_CAPTURE_VOCABULARY);
        configurations.insert(lang, configuration);
    }
    configurations
}

/// The spans the reference implementation produces.
///
/// The reference implementation reports the start and the end of a highlight
/// as two separate events; the spans are rebuilt from the event stream.
fn reference_spans(
    lang: HighlightLanguage,
    source: &str,
    configurations: &HashMap<HighlightLanguage, HighlightConfiguration>,
) -> Vec<HighlightSpan> {
    let config = configurations
        .get(&lang)
        .expect("the configuration must exist");
    let mut highlighter = tree_sitter_highlight::Highlighter::new();
    let events = highlighter
        .highlight(config, source.as_bytes(), None, None, |name| {
            HighlightLanguage::from_info_string(name).and_then(|target| configurations.get(&target))
        })
        .expect("the reference implementation must highlight the sample");
    let mut stack: Vec<(usize, HighlightTokenClass)> = Vec::new();
    let mut spans: Vec<HighlightSpan> = Vec::new();
    let mut offset = 0usize;
    for event in events {
        match event.expect("the reference implementation must not fail") {
            HighlightEvent::Source { end, .. } => offset = end,
            HighlightEvent::HighlightStart(Highlight(index)) => {
                let class = HighlightTokenClass::from_index(index)
                    .expect("the reference index must be inside the vocabulary");
                stack.push((offset, class));
            }
            HighlightEvent::HighlightEnd => {
                let (start, class) = stack.pop().expect("every start has an end");
                spans.push(HighlightSpan {
                    start_byte: start,
                    end_byte: offset,
                    class,
                });
            }
        }
    }
    spans
}

/// The canonical order of a span set: start byte ascending, end byte
/// ascending, classification ascending.
fn canonical(spans: &mut [HighlightSpan]) {
    spans.sort_by(|left, right| {
        left.start_byte
            .cmp(&right.start_byte)
            .then_with(|| left.end_byte.cmp(&right.end_byte))
            .then_with(|| left.class.cmp(&right.class))
    });
}

/// The nodes of a tree as `(kind, start byte, end byte)`.
fn tree_nodes(node: Node<'_>) -> Vec<(String, usize, usize)> {
    let mut nodes = Vec::new();
    let mut cursor = node.walk();
    let mut stack = vec![node];
    while let Some(current) = stack.pop() {
        nodes.push((
            current.kind().to_string(),
            current.start_byte(),
            current.end_byte(),
        ));
        for child in current.named_children(&mut cursor) {
            stack.push(child);
        }
    }
    nodes.sort();
    nodes
}

/// The SHA256 digest of a byte slice.
fn sha256(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

/// Count the non-overlapping occurrences of a byte needle.
fn count_occurrences(haystack: &[u8], needle: &[u8]) -> usize {
    if needle.is_empty() || haystack.len() < needle.len() {
        return 0;
    }
    let mut count = 0;
    let mut index = 0;
    while let Some(found) = haystack[index..]
        .windows(needle.len())
        .position(|window| window == needle)
    {
        count += 1;
        index += found + needle.len();
    }
    count
}

/// Collect every regular file of a directory tree.
fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, out);
        } else if path.is_file() {
            out.push(path);
        }
    }
}

/// Search a directory tree for the given needles (case sensitive).
fn search(dir: &Path, needles: &[&str]) -> Vec<String> {
    let mut files = Vec::new();
    collect_files(dir, &mut files);
    files.sort();
    let mut hits = Vec::new();
    for file in files {
        let Ok(bytes) = std::fs::read(&file) else {
            continue;
        };
        for needle in needles {
            let count = count_occurrences(&bytes, needle.as_bytes());
            if count > 0 {
                hits.push(format!("{} [{needle}] x{count}", file.display()));
            }
        }
    }
    hits
}

/// The first byte of a line of a text.
fn line_start(source: &str, line: usize) -> usize {
    let mut offset = 0usize;
    for (index, text) in source.split_inclusive('\n').enumerate() {
        if index == line {
            return offset;
        }
        offset += text.len();
    }
    offset
}

/// The classification groups a sample has to hit.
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

/// The number of classification groups a span set hits.
fn hit_categories(spans: &[HighlightSpan], groups: &[&[&str]]) -> usize {
    groups
        .iter()
        .filter(|group| {
            spans.iter().any(|span| {
                group
                    .iter()
                    .any(|name| HighlightTokenClass::from_capture_name(name) == Some(span.class))
            })
        })
        .count()
}

/// The programming language classifications of a span set.
fn programming_classes(spans: &[&HighlightSpan]) -> usize {
    spans
        .iter()
        .filter(|span| {
            matches!(
                span.class,
                HighlightTokenClass::Keyword
                    | HighlightTokenClass::KeywordControl
                    | HighlightTokenClass::KeywordType
                    | HighlightTokenClass::String
                    | HighlightTokenClass::Number
                    | HighlightTokenClass::Comment
                    | HighlightTokenClass::CommentDocumentation
                    | HighlightTokenClass::Function
                    | HighlightTokenClass::Type
                    | HighlightTokenClass::Variable
                    | HighlightTokenClass::Property
            )
        })
        .count()
}

#[test]
fn every_highlight_query_and_the_injection_query_compile() {
    for lang in HighlightLanguage::ALL {
        let grammar = lang.grammar();
        let query = Query::new(&grammar, lang.highlights_query())
            .unwrap_or_else(|err| panic!("the query of {} must compile: {err}", lang.id()));
        assert!(
            !query.capture_names().is_empty(),
            "the query of {} must capture something",
            lang.id()
        );
    }
    let markdown = HighlightLanguage::Markdown.grammar();
    let injection = HighlightLanguage::Markdown
        .injections_query()
        .expect("Markdown must have an injection query");
    Query::new(&markdown, injection).expect("the injection query must compile");
    for lang in HighlightLanguage::ALL {
        let grammar = lang.grammar();
        HighlightConfiguration::new(
            grammar,
            lang.id(),
            lang.highlights_query(),
            lang.injections_query().unwrap_or(""),
            "",
        )
        .unwrap_or_else(|err| panic!("the merged query of {} must compile: {err}", lang.id()));
    }
}

#[test]
fn an_illegal_node_type_is_rejected_by_query_new() {
    let grammar = HighlightLanguage::Cpp.grammar();
    let error = Query::new(&grammar, "(\"int\") @keyword")
        .expect_err("the illegal node type must be rejected");
    let message = error.to_string();
    assert!(
        message.contains("Invalid node type"),
        "the error must name the invalid node type: {message}"
    );
}

#[test]
fn the_capture_vocabulary_is_mirrored_by_the_token_classes() {
    assert_eq!(HIGHLIGHT_CAPTURE_VOCABULARY.len(), 27);
    assert_eq!(HighlightTokenClass::ALL.len(), 27);
    for (index, name) in HIGHLIGHT_CAPTURE_VOCABULARY.iter().enumerate() {
        let class = HighlightTokenClass::ALL[index];
        assert_eq!(class.as_str(), *name, "the class {index} must carry {name}");
        assert_eq!(class.index(), index);
        assert_eq!(HighlightTokenClass::from_index(index), Some(class));
        assert_eq!(HighlightTokenClass::from_capture_name(name), Some(class));
    }
    assert!(HighlightTokenClass::from_index(27).is_none());
    for forbidden in ["none", "text.title", "string.special.key", "text.uri"] {
        assert!(
            !HIGHLIGHT_CAPTURE_VOCABULARY.contains(&forbidden),
            "the upstream capture name {forbidden} must not leak into the vocabulary"
        );
    }
    for unmapped in ["none", "text.title", "text.uri"] {
        assert!(
            HighlightTokenClass::from_capture_name(unmapped).is_none(),
            "the capture name {unmapped} must not map to a class"
        );
    }
    // The mapping follows the rule of `configure()`: every part of a
    // recognised name has to be a part of the capture name, and the name with
    // the most parts wins. `string.special.key` therefore lands in the
    // `string` slot even though the name itself is not part of the
    // vocabulary.
    assert_eq!(
        HighlightTokenClass::from_capture_name("string.special.key"),
        Some(HighlightTokenClass::String)
    );
}

#[test]
fn the_injection_capture_names_stay_out_of_the_vocabulary() {
    let injection = HighlightLanguage::Markdown
        .injections_query()
        .expect("Markdown must have an injection query");
    let query = Query::new(&HighlightLanguage::Markdown.grammar(), injection)
        .expect("the injection query must compile");
    let mut names: Vec<&str> = query.capture_names().to_vec();
    names.sort_unstable();
    assert_eq!(
        names,
        vec!["injection.content", "injection.language"],
        "the injection query must use the reserved names only"
    );
    for name in &names {
        assert!(
            !HIGHLIGHT_CAPTURE_VOCABULARY.contains(name),
            "the injection name {name} must not enter the vocabulary"
        );
        assert!(HighlightTokenClass::from_capture_name(name).is_none());
    }
}

#[test]
fn the_highlight_query_directory_holds_exactly_six_queries() {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src")
        .join("highlight")
        .join("queries");
    let mut names: Vec<String> = std::fs::read_dir(&directory)
        .expect("the query directory must exist")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".scm"))
        .collect();
    names.sort();
    assert_eq!(
        names,
        vec![
            "cpp.scm",
            "csharp.scm",
            "json.scm",
            "lua.scm",
            "markdown.scm",
            "xml.scm",
        ],
        "the query directory must hold exactly the six highlight queries"
    );
}

#[test]
fn the_capture_name_mapping_follows_the_configure_rule() {
    assert_eq!(
        HighlightTokenClass::from_capture_name("keyword.control"),
        Some(HighlightTokenClass::KeywordControl)
    );
    assert_eq!(
        HighlightTokenClass::from_capture_name("string.escape"),
        Some(HighlightTokenClass::StringEscape)
    );
    assert_eq!(
        HighlightTokenClass::from_capture_name("keyword"),
        Some(HighlightTokenClass::Keyword)
    );
    assert_eq!(
        HighlightTokenClass::from_capture_name("comment.documentation"),
        Some(HighlightTokenClass::CommentDocumentation)
    );
    assert!(HighlightTokenClass::from_capture_name("text.title").is_none());

    // The documented rule of the reference implementation: every segment of
    // the recognised name must occur in the capture name and the recognised
    // name with the most segments wins.
    let recognised = ["function", "function.builtin", "function.call"];
    assert_eq!(
        match_recognised_name("function.method.builtin", &recognised),
        Some("function.builtin")
    );
    assert_eq!(
        match_recognised_name("function.method", &recognised),
        Some("function")
    );
    assert_eq!(
        match_recognised_name("function.call", &recognised),
        Some("function.call")
    );
    assert_eq!(match_recognised_name("nothing", &recognised), None);
}

#[test]
fn the_self_built_path_matches_the_reference_implementation() {
    let configurations = reference_configurations();
    for (lang, name) in SAMPLES {
        let source = read_sample(name);
        let mut ours = engine_spans(lang, &source);
        let mut theirs = reference_spans(lang, &source, &configurations);
        canonical(&mut ours);
        canonical(&mut theirs);
        assert_eq!(
            ours,
            theirs,
            "the self-built path of {} must match the reference implementation",
            lang.id()
        );
        assert!(
            !ours.is_empty(),
            "the sample of {} must be highlighted",
            lang.id()
        );
    }
}

#[test]
fn the_json_keys_are_properties_and_the_values_are_strings() {
    let source = read_sample("sample.json");
    let spans = engine_spans(HighlightLanguage::Json, &source);
    let keys: Vec<&HighlightSpan> = spans
        .iter()
        .filter(|span| span.class == HighlightTokenClass::Property)
        .collect();
    assert!(
        keys.len() >= 4,
        "the four object keys must be properties, got {keys:?}"
    );
    for key in &keys {
        let text = &source[key.start_byte..key.end_byte];
        assert!(
            text.starts_with('"') && text.ends_with('"'),
            "a property must be a quoted key, got {text:?}"
        );
    }
    assert!(
        spans
            .iter()
            .any(|span| span.class == HighlightTokenClass::String
                && !span.start_byte.eq(&span.end_byte)),
        "the value strings must stay in the string slot"
    );
    assert!(
        !spans
            .iter()
            .any(|span| span.class == HighlightTokenClass::String
                && source[span.start_byte..span.end_byte].contains("count")),
        "the key of a member must not fall back to the string slot"
    );
}

#[test]
fn the_samples_hit_the_expected_categories() {
    for (lang, name) in SAMPLES {
        let source = read_sample(name);
        let spans = engine_spans(lang, &source);
        assert!(
            !spans.is_empty(),
            "the sample of {} must be highlighted",
            lang.id()
        );
        let groups = categories(lang);
        let hit = hit_categories(&spans, &groups);
        assert!(
            hit >= 3,
            "the sample of {} hit {hit} of 4 categories, expected at least 3",
            lang.id()
        );
    }
}

#[test]
fn the_cpp_minimal_sample_is_not_empty() {
    let spans = engine_spans(HighlightLanguage::Cpp, "int main() { return 0; }");
    assert!(
        !spans.is_empty(),
        "the self-built C++ query must not produce an empty highlight"
    );
}

#[test]
fn the_markdown_sample_injects_the_csharp_code_block() {
    let source = read_sample("sample.md");
    let buffer = sample_buffer(HighlightLanguage::Markdown, &source);
    let mut highlighter = Highlighter::new();
    highlighter.set_language(Some(HighlightLanguage::Markdown));
    highlighter
        .reparse_all(&buffer)
        .expect("the sample must be parsed");
    let tree = highlighter.tree().expect("the sample must have a tree");
    let sites = injection::resolve_injections(HighlightLanguage::Markdown, tree, source.as_bytes());
    let csharp = sites
        .iter()
        .find(|site| site.language == HighlightLanguage::CSharp)
        .expect("the csharp fence must be an injection site");
    let spans = highlighter.snapshot().expect("a snapshot").spans;
    let inside: Vec<&HighlightSpan> = spans
        .iter()
        .filter(|span| {
            span.start_byte >= csharp.content_range.start
                && span.end_byte <= csharp.content_range.end
        })
        .collect();
    assert!(
        !inside.is_empty(),
        "the injected code block must be highlighted"
    );
    assert!(
        programming_classes(&inside) >= 1,
        "the injected code block must contain programming language tokens: {inside:?}"
    );
}

#[test]
fn the_injection_ranges_exclude_the_children_of_the_content_node() {
    let source = read_sample("sample.md");
    let buffer = sample_buffer(HighlightLanguage::Markdown, &source);
    let mut highlighter = Highlighter::new();
    highlighter.set_language(Some(HighlightLanguage::Markdown));
    highlighter
        .reparse_all(&buffer)
        .expect("the sample must be parsed");
    let tree = highlighter.tree().expect("the sample must have a tree");

    let grammar = HighlightLanguage::Markdown.grammar();
    let merged = format!(
        "{}\n{}",
        HighlightLanguage::Markdown
            .injections_query()
            .expect("Markdown must have an injection query"),
        HighlightLanguage::Markdown.highlights_query()
    );
    let query = Query::new(&grammar, &merged).expect("the merged query must compile");
    let nodes = injection::resolve_injection_nodes(&query, tree, source.as_bytes());
    let (site, node) = nodes
        .iter()
        .find(|(site, _)| site.language == HighlightLanguage::CSharp)
        .expect("the csharp fence must be an injection site");

    let ranges = injection::fragment_ranges(node);
    assert!(!ranges.is_empty(), "the fence must produce ranges");

    let mut cursor = node.walk();
    let children: Vec<std::ops::Range<usize>> = node
        .children(&mut cursor)
        .map(|child| child.byte_range())
        .collect();
    assert!(!children.is_empty(), "the content node must have children");
    let origin = site.content_range.start;

    // No range may overlap a child of the content node.
    for range in &ranges {
        assert!(
            range.start_byte < range.end_byte,
            "an injection range must not be empty: {range:?}"
        );
        for child in &children {
            let child = child.start - origin..child.end - origin;
            assert!(
                range.end_byte <= child.start || range.start_byte >= child.end,
                "the injection range {range:?} must not overlap the child {child:?}"
            );
        }
    }

    // The ranges and the children together cover the whole content.
    let mut covered: Vec<(usize, usize)> = ranges
        .iter()
        .map(|range| (range.start_byte, range.end_byte))
        .chain(
            children
                .iter()
                .map(|child| (child.start - origin, child.end - origin)),
        )
        .collect();
    covered.sort();
    let mut cursor = 0usize;
    for (start, end) in covered {
        assert_eq!(start, cursor, "the content must be covered without a gap");
        cursor = end;
    }
    assert_eq!(cursor, site.content_range.len());
}

#[test]
fn an_unknown_fence_language_is_skipped() {
    let source = read_sample("sample.md");
    let buffer = sample_buffer(HighlightLanguage::Markdown, &source);
    let mut highlighter = Highlighter::new();
    highlighter.set_language(Some(HighlightLanguage::Markdown));
    highlighter
        .reparse_all(&buffer)
        .expect("the sample must be parsed");
    let tree = highlighter.tree().expect("the sample must have a tree");
    let sites = injection::resolve_injections(HighlightLanguage::Markdown, tree, source.as_bytes());
    assert_eq!(
        sites.len(),
        1,
        "only the csharp fence is an injection site: {sites:?}"
    );
    assert_eq!(sites[0].language, HighlightLanguage::CSharp);

    let fence_start = source
        .find("```python")
        .expect("the sample must have a python fence");
    let fence_end = fence_start
        + source[fence_start..]
            .find("```")
            .expect("the fence must be closed")
        + 3;
    let spans = highlighter.snapshot().expect("a snapshot").spans;
    let inside: Vec<&HighlightSpan> = spans
        .iter()
        .filter(|span| span.start_byte >= fence_start && span.end_byte <= fence_end)
        .collect();
    assert!(
        inside.is_empty(),
        "the unsupported fence must stay uncoloured: {inside:?}"
    );
}

#[test]
fn the_injection_query_and_the_info_string_mapping_are_exposed() {
    assert!(HighlightLanguage::Markdown.injections_query().is_some());
    for lang in [
        HighlightLanguage::CSharp,
        HighlightLanguage::Lua,
        HighlightLanguage::Cpp,
        HighlightLanguage::Json,
        HighlightLanguage::Xml,
    ] {
        assert!(
            lang.injections_query().is_none(),
            "{} must not have an injection query",
            lang.id()
        );
    }
    assert_eq!(
        HighlightLanguage::from_info_string("csharp"),
        Some(HighlightLanguage::CSharp)
    );
    assert_eq!(
        HighlightLanguage::from_info_string("cs"),
        Some(HighlightLanguage::CSharp)
    );
    assert_eq!(
        HighlightLanguage::from_info_string("cpp"),
        Some(HighlightLanguage::Cpp)
    );
    assert_eq!(
        HighlightLanguage::from_info_string("c++"),
        Some(HighlightLanguage::Cpp)
    );
    assert_eq!(
        HighlightLanguage::from_info_string("json"),
        Some(HighlightLanguage::Json)
    );
    assert_eq!(
        HighlightLanguage::from_info_string("xml"),
        Some(HighlightLanguage::Xml)
    );
    assert_eq!(
        HighlightLanguage::from_info_string("lua"),
        Some(HighlightLanguage::Lua)
    );
    assert_eq!(
        HighlightLanguage::from_info_string("markdown"),
        Some(HighlightLanguage::Markdown)
    );
    assert!(HighlightLanguage::from_info_string("python").is_none());
    assert!(HighlightLanguage::from_info_string("").is_none());
}

#[test]
fn the_highlight_parsing_is_not_in_the_input_path() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    // The editing module must not mention the highlight mechanism at all.
    let hits = search(
        &root.join("edit"),
        &[
            "HighlightLanguage",
            "LanguageRegistry",
            "ParserPool",
            "highlight",
            "Highlight",
        ],
    );
    assert!(
        hits.is_empty(),
        "the editing module must not reference the highlight registry: {hits:?}"
    );
    // Neither the editing module nor the buffer module may parse.
    for directory in ["edit", "buffer"] {
        let hits = search(&root.join(directory), &["parse("]);
        assert!(
            hits.is_empty(),
            "the {directory} module must not parse: {hits:?}"
        );
    }
    // Every parser call of the core lives in the highlight module.
    let hits = search(&root, &[".parse("]);
    let outside: Vec<String> = hits
        .iter()
        .filter(|hit| {
            let normalised = hit.replace('\\', "/");
            !normalised.contains("/highlight/engine.rs")
                && !normalised.contains("/highlight/tests.rs")
                && !normalised.contains("/highlight/engine_tests.rs")
        })
        .cloned()
        .collect();
    assert!(
        outside.is_empty(),
        "the parser calls must stay inside the highlight module: {outside:?}"
    );
}

#[test]
fn the_edit_invalidates_the_highlight_and_the_idle_step_refreshes_it() {
    let dir = TestDir::new("highlight-document");
    let path = dir.file("sample.cs");
    let source = read_sample("sample.cs");
    std::fs::write(&path, source.as_bytes()).unwrap();

    let (mut doc, _) = Document::open_file(&path).unwrap();
    let before = doc
        .highlight_snapshot()
        .expect("the sample must be highlighted");
    assert!(!before.spans.is_empty());
    assert!(!doc.is_highlight_stale());

    let events = doc
        .execute(CoreCommand::InsertText {
            text: "// typed\n".into(),
        })
        .unwrap();
    assert!(
        events
            .iter()
            .any(|event| matches!(event, CoreEvent::TextChanged { .. })),
        "the edit must report a text change"
    );
    assert!(
        doc.is_highlight_stale(),
        "the edit must invalidate the highlight"
    );
    let during = doc.highlight_snapshot().expect("a snapshot");
    assert_eq!(
        during.revision, before.revision,
        "the revision must not advance before the idle step"
    );

    let workload = doc.run_idle_step().unwrap();
    assert!(workload > 0, "the idle step must do work");
    assert!(!doc.is_highlight_stale());
    let after = doc.highlight_snapshot().expect("a snapshot");
    assert!(
        after.revision > before.revision,
        "the revision must advance in the idle step"
    );
    let delta = doc
        .take_highlight_delta()
        .expect("the idle step must produce a delta");
    assert!(!delta.changed_lines.is_empty());
    assert_eq!(delta.revision, after.revision);
    assert!(doc.take_highlight_delta().is_none());
}

#[test]
fn a_zero_change_invalidation_is_settled_by_the_idle_step() {
    let source = read_sample("sample.cs");
    let buffer = sample_buffer(HighlightLanguage::CSharp, &source);
    let mut highlighter = Highlighter::new();
    highlighter.set_language(Some(HighlightLanguage::CSharp));
    highlighter
        .reparse_all(&buffer)
        .expect("the sample must be parsed");
    let before = highlighter.snapshot().expect("a snapshot");

    // The text does not change at all, only the invalidation is recorded.
    highlighter.invalidate(&[0..10], 7);
    assert!(
        highlighter.is_stale(),
        "the invalidation must be observable"
    );

    assert_eq!(
        highlighter.run_idle_step(&buffer),
        0,
        "a zero change needs no recomputation"
    );
    assert!(
        !highlighter.is_stale(),
        "the engine must not stay stale after a zero change"
    );
    let after = highlighter.snapshot().expect("a snapshot");
    assert_eq!(
        after.revision, 7,
        "the revision must advance to the pending revision"
    );
    assert_eq!(
        after.spans, before.spans,
        "the spans must not change when the text does not change"
    );
    assert!(
        highlighter.pending_line_ranges().is_empty(),
        "no line may stay pending"
    );
}

#[test]
fn a_zero_change_edit_frame_is_settled_by_the_idle_step() {
    let dir = TestDir::new("highlight-zero-change");
    let path = dir.file("sample.cs");
    let source = read_sample("sample.cs");
    std::fs::write(&path, source.as_bytes()).unwrap();

    let (mut doc, _) = Document::open_file(&path).unwrap();
    let before = doc
        .highlight_snapshot()
        .expect("the sample must be highlighted");
    assert!(!doc.is_highlight_stale());

    // Two edits inside one idle frame: the net text change is zero.
    doc.execute(CoreCommand::InsertText { text: "z".into() })
        .unwrap();
    doc.execute(CoreCommand::Backspace).unwrap();
    assert!(
        doc.is_highlight_stale(),
        "the edits must invalidate the highlight"
    );
    let during = doc.highlight_snapshot().expect("a snapshot");
    assert_eq!(
        during.revision, before.revision,
        "the revision must not advance before the idle step"
    );

    let workload = doc.run_idle_step().unwrap();
    assert_eq!(workload, 0, "a zero change needs no recomputation");
    assert!(
        !doc.is_highlight_stale(),
        "the engine must not stay stale after a zero change"
    );
    let after = doc.highlight_snapshot().expect("a snapshot");
    assert!(
        after.revision > before.revision,
        "the revision must advance in the idle step"
    );
    let delta = doc
        .take_highlight_delta()
        .expect("the idle step must produce a delta");
    assert!(!delta.changed_lines.is_empty());
    assert_eq!(delta.revision, after.revision);
}

#[test]
fn the_delta_carries_the_newest_revision_of_its_changes() {
    let source = read_sample("sample.cs");
    let mut buffer = sample_buffer(HighlightLanguage::CSharp, &source);
    let mut highlighter = Highlighter::new();
    highlighter.set_language(Some(HighlightLanguage::CSharp));
    highlighter
        .reparse_all(&buffer)
        .expect("the sample must be parsed");

    // The first edit opens the delta with the revision 7.
    let first = line_start(&source, 1);
    let first_text = "// first\n";
    buffer
        .apply_edit(TextEdit {
            range: first..first,
            text: first_text.to_string(),
        })
        .expect("the first edit must be applied");
    highlighter.invalidate(&[first..first + first_text.len()], 7);
    highlighter.run_idle_step(&buffer);
    assert_eq!(
        highlighter.snapshot().expect("a snapshot").revision,
        7,
        "the first edit must advance the revision to 7"
    );

    // The second edit arrives with the revision 9 and appends to the delta
    // that is still open: the label must follow the newest change.
    let second = first + first_text.len();
    let second_text = "// second\n";
    buffer
        .apply_edit(TextEdit {
            range: second..second,
            text: second_text.to_string(),
        })
        .expect("the second edit must be applied");
    highlighter.invalidate(&[second..second + second_text.len()], 9);
    highlighter.run_idle_step(&buffer);

    // A third invalidation with a zero net text change appends to the very
    // same delta: the label must follow it as well.
    highlighter.invalidate(&[second..second + second_text.len()], 11);
    highlighter.run_idle_step(&buffer);

    let snapshot = highlighter.snapshot().expect("a snapshot");
    let delta = highlighter
        .take_delta()
        .expect("the delta must carry the changes of all three invalidations");
    assert_eq!(
        delta.revision, 11,
        "the delta must carry the newest revision, not the first one"
    );
    assert_eq!(
        delta.revision, snapshot.revision,
        "the delta revision must match the snapshot revision"
    );
    assert!(
        delta.changed_lines.len() >= 2,
        "the delta must carry the changes of more than one invalidation: {:?}",
        delta.changed_lines
    );
}

#[test]
fn the_invalidation_does_not_parse_anything() {
    let source = read_sample("sample.cs");
    let buffer = sample_buffer(HighlightLanguage::CSharp, &source);
    let mut highlighter = Highlighter::new();
    highlighter.set_language(Some(HighlightLanguage::CSharp));
    highlighter
        .reparse_all(&buffer)
        .expect("the sample must be parsed");
    let before = highlighter.snapshot().expect("a snapshot");
    let recomputed_before = highlighter.last_recomputed_span_count();

    highlighter.invalidate(&[0..10], 7);

    let after = highlighter.snapshot().expect("a snapshot");
    assert_eq!(before.revision, after.revision);
    assert_eq!(before.spans, after.spans);
    assert!(highlighter.is_stale());
    assert_eq!(
        recomputed_before,
        highlighter.last_recomputed_span_count(),
        "the invalidation must not recompute a single span"
    );
}

#[test]
fn only_the_affected_lines_are_recomputed() {
    let source = read_sample("sample.cs");
    let mut buffer = sample_buffer(HighlightLanguage::CSharp, &source);
    let mut highlighter = Highlighter::new();
    highlighter.set_language(Some(HighlightLanguage::CSharp));
    highlighter.set_context_lines(0);
    highlighter
        .reparse_all(&buffer)
        .expect("the sample must be parsed");
    let total = highlighter.snapshot().expect("a snapshot").spans.len();
    assert!(total > 0);

    let start = line_start(&source, 4);
    let inserted = "// inserted\n";
    buffer
        .apply_edit(TextEdit {
            range: start..start,
            text: inserted.to_string(),
        })
        .expect("the edit must be applied");
    highlighter.invalidate(&[start..start + inserted.len()], 1);

    let workload = highlighter.run_idle_step(&buffer);
    assert!(workload > 0);
    assert!(
        highlighter.last_recomputed_span_count() < total,
        "only the affected lines must be recomputed ({} of {total})",
        highlighter.last_recomputed_span_count()
    );
    assert!(highlighter.pending_line_ranges().is_empty());
    assert!(!highlighter.is_stale());
}

#[test]
fn the_incremental_tree_matches_the_full_tree() {
    let source = read_sample("sample.cs");
    let mut buffer = sample_buffer(HighlightLanguage::CSharp, &source);
    let mut highlighter = Highlighter::new();
    highlighter.set_language(Some(HighlightLanguage::CSharp));
    highlighter
        .reparse_all(&buffer)
        .expect("the sample must be parsed");

    let start = line_start(&source, 6);
    let inserted = "        // a comment\n";
    buffer
        .apply_edit(TextEdit {
            range: start..start,
            text: inserted.to_string(),
        })
        .expect("the edit must be applied");
    highlighter.invalidate(&[start..start + inserted.len()], 1);
    assert!(highlighter.run_idle_step(&buffer) > 0);

    let mut fresh = Highlighter::new();
    fresh.set_language(Some(HighlightLanguage::CSharp));
    fresh
        .reparse_all(&buffer)
        .expect("the edited sample must be parsed");

    assert_eq!(
        highlighter.snapshot().expect("a snapshot").spans,
        fresh.snapshot().expect("a snapshot").spans,
        "the incremental spans must match the spans of a full parse"
    );
    let incremental = tree_nodes(highlighter.tree().expect("a tree").root_node());
    let full = tree_nodes(fresh.tree().expect("a tree").root_node());
    assert_eq!(
        incremental, full,
        "the incremental tree must be structurally equal to the full tree"
    );
}

#[test]
fn the_spans_behind_the_edit_are_shifted() {
    let source = read_sample("sample.cs");
    let mut buffer = sample_buffer(HighlightLanguage::CSharp, &source);
    let mut highlighter = Highlighter::new();
    highlighter.set_language(Some(HighlightLanguage::CSharp));
    // Without a context window only the edited line is recomputed, so every
    // span behind the edit has to be shifted and nothing else.
    highlighter.set_context_lines(0);
    highlighter
        .reparse_all(&buffer)
        .expect("the sample must be parsed");
    let before = highlighter.snapshot().expect("a snapshot").spans;

    let start = line_start(&source, 1);
    let inserted = "// inserted\n";
    buffer
        .apply_edit(TextEdit {
            range: start..start,
            text: inserted.to_string(),
        })
        .expect("the edit must be applied");
    highlighter.invalidate(&[start..start + inserted.len()], 1);
    assert!(highlighter.run_idle_step(&buffer) > 0);
    let after = highlighter.snapshot().expect("a snapshot").spans;

    let delta = inserted.len() as i64;
    let region_end = start + inserted.len();
    let shifted: Vec<&HighlightSpan> = before
        .iter()
        .filter(|span| span.start_byte >= region_end)
        .collect();
    assert!(
        !shifted.is_empty(),
        "the sample must have spans behind the edit"
    );
    for span in shifted {
        let expected_start = (span.start_byte as i64 + delta) as usize;
        let expected_end = (span.end_byte as i64 + delta) as usize;
        assert!(
            after.iter().any(|candidate| {
                candidate.class == span.class
                    && candidate.start_byte == expected_start
                    && candidate.end_byte == expected_end
            }),
            "the span behind the edit must move by {delta} bytes: {span:?}"
        );
    }
    let text_len = buffer.len_bytes();
    for span in &after {
        assert!(
            span.start_byte <= span.end_byte,
            "a span must not be inverted: {span:?}"
        );
        assert!(
            span.end_byte <= text_len,
            "a span must stay inside the document: {span:?}"
        );
    }
}

#[test]
fn the_range_path_and_the_incremental_path_are_mutually_exclusive() {
    let source = read_sample("sample.cs");
    let buffer = sample_buffer(HighlightLanguage::CSharp, &source);
    let mut highlighter = Highlighter::new();
    highlighter.set_language(Some(HighlightLanguage::CSharp));

    let first = line_start(&source, 5);
    let last = line_start(&source, 8);
    highlighter
        .reparse_range(&buffer, first..last)
        .expect("the range must be parsed");
    assert_eq!(highlighter.parse_mode(), ParseMode::Range);
    let spans = highlighter.snapshot().expect("a snapshot").spans;
    assert!(!spans.is_empty(), "the range must be highlighted");
    for span in &spans {
        assert!(
            span.start_byte >= first && span.end_byte <= last,
            "the span {span:?} must stay inside the requested range"
        );
    }

    // Switching back to the incremental path forces a full rebuild.
    highlighter
        .reparse_all(&buffer)
        .expect("the document must be parsed");
    assert_eq!(highlighter.parse_mode(), ParseMode::Incremental);
    let full = highlighter.snapshot().expect("a snapshot").spans;
    assert!(
        full.len() > spans.len(),
        "the full rebuild must cover the whole document"
    );
}

#[test]
fn the_idle_step_is_bounded() {
    let source = read_sample("sample.cs");
    let mut buffer = sample_buffer(HighlightLanguage::CSharp, &source);
    let mut highlighter = Highlighter::new();
    highlighter.set_language(Some(HighlightLanguage::CSharp));
    highlighter.set_context_lines(0);
    highlighter.set_max_lines_per_step(2);
    highlighter
        .reparse_all(&buffer)
        .expect("the sample must be parsed");

    let start = line_start(&source, 1);
    let inserted = "// a\n// b\n// c\n// d\n// e\n";
    buffer
        .apply_edit(TextEdit {
            range: start..start,
            text: inserted.to_string(),
        })
        .expect("the edit must be applied");
    highlighter.invalidate(&[start..start + inserted.len()], 1);

    let workload = highlighter.run_idle_step(&buffer);
    assert_eq!(workload, 2, "the idle step must respect its line budget");
    assert!(
        !highlighter.pending_line_ranges().is_empty(),
        "the remaining lines must wait for the next idle step"
    );
    let mut total = workload;
    while !highlighter.pending_line_ranges().is_empty() {
        let step = highlighter.run_idle_step(&buffer);
        assert!(step <= 2, "every idle step must respect its line budget");
        total += step;
    }
    assert!(total >= 5, "the whole region must be re-highlighted");
}

#[test]
fn the_highlight_path_does_not_write_the_sample_files() {
    for (lang, name) in SAMPLES {
        let path = fixture_path(name);
        let before = sha256(&std::fs::read(&path).expect("the sample must exist"));
        let source = read_sample(name);
        let _ = engine_spans(lang, &source);
        let after = sha256(&std::fs::read(&path).expect("the sample must exist"));
        assert_eq!(
            before,
            after,
            "the sample {} must not be modified by the highlight path",
            path.display()
        );
    }
}

#[test]
fn an_unknown_extension_has_no_highlight() {
    let dir = TestDir::new("highlight-unknown");
    let path = dir.file("notes.txt");
    std::fs::write(&path, b"plain text\n").unwrap();
    let (mut doc, _) = Document::open_file(&path).unwrap();
    assert!(doc.highlight_snapshot().is_none());
    assert!(doc.highlight_spans_in_lines(0, 10).is_empty());
    assert!(doc.take_highlight_delta().is_none());
    assert!(!doc.is_highlight_stale());
    for extension in ["txt", "rs", "toml", "yaml"] {
        assert_eq!(
            HighlightLanguage::from_extension(extension),
            None,
            "the extension {extension} must not resolve to a language"
        );
    }
}

#[test]
fn a_degraded_engine_never_builds_a_whole_document_tree() {
    let source = read_sample("sample.cs");
    let buffer = sample_buffer(HighlightLanguage::CSharp, &source);
    let mut highlighter = Highlighter::new();
    highlighter.set_language(Some(HighlightLanguage::CSharp));
    highlighter.set_degraded(true);
    assert!(highlighter.is_degraded());

    // The full parse is a no-op in the degraded mode: the engine holds no
    // tree and no spans, so the caller is never blocked by a full parse of
    // a 10MB document.
    highlighter
        .reparse_all(&buffer)
        .expect("the degraded parse must not fail");
    assert!(
        highlighter.tree().is_none(),
        "a degraded engine must not hold a whole-document tree"
    );
    assert!(
        highlighter.snapshot().is_none(),
        "a degraded engine must not report a whole-document snapshot"
    );
    assert!(
        !highlighter.is_stale(),
        "a degraded engine has no whole-document highlight that could be outdated"
    );

    // The idle step must not rebuild the whole document either.
    highlighter.invalidate(&[0..10], 7);
    assert_eq!(
        highlighter.run_idle_step(&buffer),
        0,
        "the idle step of a degraded engine must not do any work"
    );
    assert!(highlighter.pending_line_ranges().is_empty());
    assert!(highlighter.tree().is_none());
}

#[test]
fn a_degraded_engine_answers_the_viewport_path() {
    let source = read_sample("sample.cs");
    let buffer = sample_buffer(HighlightLanguage::CSharp, &source);
    let mut highlighter = Highlighter::new();
    highlighter.set_language(Some(HighlightLanguage::CSharp));
    highlighter.set_degraded(true);

    let first = line_start(&source, 5);
    let last = line_start(&source, 8);
    highlighter
        .reparse_range(&buffer, first..last)
        .expect("the viewport range must be parsed");
    assert_eq!(highlighter.parse_mode(), ParseMode::Range);
    let spans = highlighter.snapshot().expect("a snapshot").spans;
    assert!(!spans.is_empty(), "the viewport range must be highlighted");
    for span in &spans {
        assert!(
            span.start_byte >= first && span.end_byte <= last,
            "the span {span:?} must stay inside the requested range"
        );
    }
}

#[test]
fn leaving_the_degraded_mode_rebuilds_the_document() {
    let source = read_sample("sample.cs");
    let buffer = sample_buffer(HighlightLanguage::CSharp, &source);
    let mut highlighter = Highlighter::new();
    highlighter.set_language(Some(HighlightLanguage::CSharp));
    highlighter.set_degraded(true);
    highlighter
        .reparse_all(&buffer)
        .expect("the degraded parse must not fail");
    assert!(highlighter.tree().is_none());

    highlighter.set_degraded(false);
    assert!(!highlighter.is_degraded());
    highlighter
        .reparse_all(&buffer)
        .expect("the document must be parsed");
    let spans = highlighter.snapshot().expect("a snapshot").spans;
    assert!(
        !spans.is_empty(),
        "the document must be highlighted after the degraded mode is left"
    );
}
