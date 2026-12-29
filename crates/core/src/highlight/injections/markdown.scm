; Markdown injection query (self-built, ED-02 sub-2).
;
; Node names are taken from tree-sitter-md 0.5.4 block grammar
; (`tree-sitter-markdown/src/node-types.json`): `fenced_code_block` owns the
; `info_string` field and the `code_fence_content` child.
;
; The capture names `injection.language` and `injection.content` are the
; reserved tree-sitter injection names. They are **not** theme colour slots
; and therefore deliberately not part of the 27 entry highlight vocabulary.
;
; The upstream injection query of tree-sitter-md is not used: it injects four
; more languages (html, yaml, toml, markdown_inline) that are outside of the
; six supported languages.

(fenced_code_block
  (info_string (language) @injection.language)
  (code_fence_content) @injection.content)
