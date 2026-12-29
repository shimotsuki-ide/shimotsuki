; Lua highlight query (self-built, ED-02 sub-1).
;
; Node names are taken from tree-sitter-lua 0.5.0 `node-types.json`.
; Lua keeps its keywords as *anonymous* nodes ("function", "end", "then", ...),
; so they are matched with the quoted form; the C++ grammar is the opposite case.
; Every capture name must be a member of HIGHLIGHT_CAPTURE_VOCABULARY.

; --- keywords -----------------------------------------------------------

[
  "local"
  "global"
  "function"
  "end"
  "then"
  "in"
] @keyword

[
  "if"
  "else"
  "elseif"
  "for"
  "while"
  "do"
  "repeat"
  "until"
  "return"
  "goto"
] @keyword.control

; --- operators -----------------------------------------------------------

[
  "and"
  "or"
  "not"
  "+"
  "-"
  "*"
  "/"
  "%"
  "^"
  "#"
  "=="
  "~="
  "<="
  ">="
  "<"
  ">"
  "="
  "//"
  ".."
] @operator

; --- literals ------------------------------------------------------------

(string) @string
(escape_sequence) @string.escape
(number) @number
(true) @boolean
(false) @boolean
(nil) @constant

; --- comments ------------------------------------------------------------

(comment) @comment
(hash_bang_line) @comment

; --- functions -----------------------------------------------------------

(function_declaration name: (identifier) @function)
(function_call name: (identifier) @function.call)

; --- variables -----------------------------------------------------------

(variable_list (identifier) @variable)
(parameters (identifier) @variable.parameter)
(field name: (identifier) @property)
(label_statement (identifier) @label)

; --- punctuation ---------------------------------------------------------

[
  "("
  ")"
  "{"
  "}"
  "["
  "]"
  ";"
  ","
  "."
  ":"
  "::"
] @punctuation
