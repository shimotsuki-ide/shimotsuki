; Markdown highlight query (self-built, ED-02 sub-1).
;
; Node names are taken from tree-sitter-md 0.5.4 block grammar
; (`tree-sitter-markdown/src/node-types.json`). The block grammar is the
; primary grammar; the inline grammar only becomes relevant through the
; injection plumbing of the highlight engine sub-requirement.
;
; The query deliberately produces **no** capture inside a code block: the
; fenced code content is highlighted by the injected language, and capturing
; it here would colour the same range twice.
;
; Every capture name must be a member of HIGHLIGHT_CAPTURE_VOCABULARY.

; --- headings ------------------------------------------------------------

(atx_heading) @markup.heading
(setext_heading) @markup.heading

[
  (atx_h1_marker)
  (atx_h2_marker)
  (atx_h3_marker)
  (atx_h4_marker)
  (atx_h5_marker)
  (atx_h6_marker)
  (setext_h1_underline)
  (setext_h2_underline)
] @punctuation

; --- links ---------------------------------------------------------------

(link_destination) @markup.link
(link_label) @markup.link
(link_title) @markup.link

; --- block markers -------------------------------------------------------

[
  (list_marker_plus)
  (list_marker_minus)
  (list_marker_star)
  (list_marker_dot)
  (list_marker_parenthesis)
  (task_list_marker_checked)
  (task_list_marker_unchecked)
  (thematic_break)
  (block_quote_marker)
] @punctuation

; --- escapes -------------------------------------------------------------

(backslash_escape) @string.escape
