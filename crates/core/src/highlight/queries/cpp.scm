; C++ highlight query (self-built, ED-02 sub-1).
;
; Node names are taken from tree-sitter-cpp 0.23.4 `node-types.json`.
; IMPORTANT: `int` and `this` are *named* nodes of this grammar
; (`primitive_type` / `this`), not anonymous ones, so they must never be
; matched with the quoted form -- `("int")` fails at `Query::new` with
; `Invalid node type "int"`.
; Every capture name must be a member of HIGHLIGHT_CAPTURE_VOCABULARY.

; --- keywords -----------------------------------------------------------

[
  "public"
  "private"
  "protected"
  "virtual"
  "static"
  "extern"
  "inline"
  "constexpr"
  "consteval"
  "constinit"
  "explicit"
  "friend"
  "mutable"
  "register"
  "thread_local"
  "volatile"
  "const"
  "noexcept"
  "operator"
  "sizeof"
  "alignof"
  "static_assert"
  "new"
  "delete"
  "throw"
  "try"
  "catch"
  "co_await"
  "co_yield"
  "override"
  "final"
] @keyword

[
  "class"
  "struct"
  "union"
  "enum"
  "namespace"
  "typename"
  "template"
  "using"
  "concept"
  "requires"
] @keyword.type

[
  "if"
  "else"
  "for"
  "while"
  "do"
  "switch"
  "case"
  "default"
  "break"
  "continue"
  "return"
  "goto"
  "co_return"
] @keyword.control

; --- operators -----------------------------------------------------------

[
  "="
  "+"
  "-"
  "*"
  "/"
  "%"
  "!"
  "=="
  "!="
  "&&"
  "||"
  "&"
  "|"
  "^"
  "~"
  "++"
  "--"
  "+="
  "-="
  "*="
  "/="
  "%="
  "&="
  "|="
  "^="
  "<<="
  ">>="
  "->"
] @operator

; --- literals ------------------------------------------------------------

(string_literal) @string
(raw_string_literal) @string
(system_lib_string) @string
(concatenated_string) @string
(char_literal) @string
(escape_sequence) @string.escape
(number_literal) @number
(true) @boolean
(false) @boolean
(null) @constant
"nullptr" @constant
"NULL" @constant

; --- comments ------------------------------------------------------------

(comment) @comment

; --- types ---------------------------------------------------------------

(primitive_type) @type.builtin
(sized_type_specifier) @type.builtin
(type_identifier) @type
(namespace_identifier) @type

(class_specifier name: (type_identifier) @type)
(struct_specifier name: (type_identifier) @type)
(enum_specifier name: (type_identifier) @type)

; --- functions -----------------------------------------------------------

(function_declarator (identifier) @function)
(function_declarator (field_identifier) @function)
(call_expression function: (identifier) @function.call)
(call_expression
  function: (qualified_identifier name: (identifier) @function.call))

; --- variables -----------------------------------------------------------

(init_declarator (identifier) @variable)
(declaration (identifier) @variable)
(parameter_declaration (identifier) @variable.parameter)
(field_declaration (field_identifier) @property)
(this) @variable.builtin
(labeled_statement (statement_identifier) @label)

; --- attributes and preprocessor -----------------------------------------

(attribute_specifier) @attribute
(preproc_def) @keyword
(preproc_include) @keyword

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
  "::"
  "->"
  "..."
  "?"
] @punctuation
