//! The injection sites of a document.
//!
//! A Markdown code fence names the language of its content in the info
//! string. The injection query finds those fences; this module maps the info
//! string to one of the six supported languages and reports the byte range
//! of the injected content.
//!
//! The injected fragment itself is parsed by the highlight engine: the
//! fragment is cut out of the host document, parsed with the grammar of the
//! target language and shifted back into the coordinates of the host
//! document.
//!
//! The fragment is not parsed as one contiguous block: the block grammar of
//! tree-sitter-md tokenises the content of a code fence, and the tokens of
//! that tokenisation are excluded from the nested parse. This mirrors the
//! reference implementation of `tree_sitter_highlight` byte for byte, which
//! is what the equivalence contract asks for.

use std::ops::Range;

use tree_sitter::{Node, Point, Query, QueryCursor, StreamingIterator, Tree};

use crate::highlight::language::HighlightLanguage;

/// One injection site: the target language and the byte range of the
/// injected content inside the host document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InjectionSite {
    /// The language of the injected content.
    pub language: HighlightLanguage,
    /// The byte range of the injected content inside the host document.
    pub content_range: Range<usize>,
}

/// The capture name of the language of an injected fragment.
pub const INJECTION_LANGUAGE_CAPTURE: &str = "injection.language";

/// The capture name of the content of an injected fragment.
pub const INJECTION_CONTENT_CAPTURE: &str = "injection.content";

/// Resolve the injection sites of a tree.
///
/// A language without an injection query (every language but Markdown) has no
/// injection sites at all. A fence whose info string names a language
/// outside of the six supported ones is skipped silently: the code block
/// stays uncoloured and the rest of the document is not affected.
pub fn resolve_injections(
    language: HighlightLanguage,
    tree: &Tree,
    source: &[u8],
) -> Vec<InjectionSite> {
    let Some(query_source) = language.injections_query() else {
        return Vec::new();
    };
    let grammar = language.grammar();
    let Ok(query) = Query::new(&grammar, query_source) else {
        return Vec::new();
    };
    resolve_injections_with(&query, tree, source)
}

/// Resolve the injection sites with an already compiled query.
///
/// The query may be the merged query of the engine: the injection patterns
/// are part of it, so no second query has to be compiled.
pub fn resolve_injections_with(query: &Query, tree: &Tree, source: &[u8]) -> Vec<InjectionSite> {
    resolve_injection_nodes(query, tree, source)
        .into_iter()
        .map(|(site, _node)| site)
        .collect()
}

/// Resolve the injection sites together with the node of the injected
/// content.
///
/// The node is needed to derive the byte ranges the target language parses:
/// the children of the content node are excluded from the nested parse.
pub fn resolve_injection_nodes<'tree>(
    query: &Query,
    tree: &'tree Tree,
    source: &[u8],
) -> Vec<(InjectionSite, Node<'tree>)> {
    let names = query.capture_names();
    let Some(language_index) = names
        .iter()
        .position(|name| *name == INJECTION_LANGUAGE_CAPTURE)
    else {
        return Vec::new();
    };
    let Some(content_index) = names
        .iter()
        .position(|name| *name == INJECTION_CONTENT_CAPTURE)
    else {
        return Vec::new();
    };
    let language_index = language_index as u32;
    let content_index = content_index as u32;

    let mut sites: Vec<(InjectionSite, Node<'tree>)> = Vec::new();
    let mut cursor = QueryCursor::new();
    let mut captures = cursor.captures(query, tree.root_node(), source);
    while let Some((matched, slot)) = captures.next() {
        let capture = matched.captures()[*slot];
        if capture.index != content_index {
            continue;
        }
        let Some(language_node) = matched
            .captures()
            .iter()
            .find(|candidate| candidate.index == language_index)
            .map(|candidate| candidate.node)
        else {
            continue;
        };
        let Some(info) = node_text(language_node, source) else {
            continue;
        };
        let Some(target) = HighlightLanguage::from_info_string(&info) else {
            continue;
        };
        sites.push((
            InjectionSite {
                language: target,
                content_range: capture.node.byte_range(),
            },
            capture.node,
        ));
    }
    sites
}

/// The byte ranges of an injected fragment that the target language parses.
///
/// The ranges are relative to the start of the fragment and carry the points
/// of the fragment, so the nested parser starts on the right line. They
/// mirror the ranges of the reference implementation of
/// `tree_sitter_highlight`: the children of the content node are excluded, so
/// the nested parse sees exactly the same bytes as the reference sees.
///
/// The port follows the reference implementation down to the byte: the
/// children are chained with the end of the node, an empty range is skipped
/// and the point of the very first range is the end position of the node
/// (the reference implementation pairs the start byte of the node with its
/// end position there). The first range of a code fence is empty in any case,
/// because the block grammar of tree-sitter-md tokenises the first character
/// of the fence content.
pub fn fragment_ranges(node: &Node<'_>) -> Vec<tree_sitter::Range> {
    let origin = node.start_position();
    let mut cursor = node.walk();
    let children: Vec<Node<'_>> = node.children(&mut cursor).collect();

    // The excluded ranges: the children of the content node, chained with
    // the end of the node itself.
    let mut excluded: Vec<(usize, Point, usize, Point)> = children
        .iter()
        .map(|child| {
            (
                child.start_byte(),
                child.start_position(),
                child.end_byte(),
                child.end_position(),
            )
        })
        .collect();
    excluded.push((
        node.end_byte(),
        node.end_position(),
        node.end_byte(),
        node.end_position(),
    ));

    let mut ranges: Vec<tree_sitter::Range> = Vec::new();
    let mut preceding_end = node.start_byte();
    // The reference implementation pairs the start byte of the node with its
    // end position, so the first range inherits that point.
    let mut preceding_point = node.end_position();
    for (excluded_start, excluded_start_point, excluded_end, excluded_end_point) in excluded {
        let range_start = preceding_end;
        let range_start_point = preceding_point;
        preceding_end = excluded_end;
        preceding_point = excluded_end_point;
        if range_start >= excluded_start {
            // The reference implementation skips an empty range.
            continue;
        }
        ranges.push(tree_sitter::Range {
            start_byte: range_start - node.start_byte(),
            end_byte: excluded_start - node.start_byte(),
            start_point: relative_point(range_start_point, origin),
            end_point: relative_point(excluded_start_point, origin),
        });
    }
    ranges
}

/// The point of a host document relative to the origin of a fragment.
fn relative_point(point: Point, origin: Point) -> Point {
    if point.row == origin.row {
        Point::new(0, point.column.saturating_sub(origin.column))
    } else {
        Point::new(point.row.saturating_sub(origin.row), point.column)
    }
}

/// The text of a node.
fn node_text(node: Node<'_>, source: &[u8]) -> Option<String> {
    let range = node.byte_range();
    source
        .get(range)
        .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
}
