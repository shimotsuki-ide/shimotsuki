; JSON highlight query (self-built, ED-02 sub-1).
;
; Node names are taken from tree-sitter-json 0.24.8 `node-types.json`.
; The object member key is captured as `property`; the generic `string` rule is
; listed first so that the more specific key rule wins for the same node.
; Every capture name must be a member of HIGHLIGHT_CAPTURE_VOCABULARY.

; --- literals ------------------------------------------------------------

(string) @string
(escape_sequence) @string.escape
(number) @number
(true) @boolean
(false) @boolean
(null) @constant

; --- comments ------------------------------------------------------------

(comment) @comment

; --- object members ------------------------------------------------------

(pair key: (string) @property)

; --- punctuation ---------------------------------------------------------

[
  "{"
  "}"
  "["
  "]"
  ","
  ":"
] @punctuation
