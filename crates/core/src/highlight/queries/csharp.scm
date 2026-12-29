; C# highlight query (self-built, ED-02 sub-1).
;
; Node names are taken from tree-sitter-c-sharp 0.25.0 `node-types.json`.
; Every capture name must be a member of HIGHLIGHT_CAPTURE_VOCABULARY.
; The upstream query constants are deliberately not used: their capture names
; are not compatible with the other five grammars.

; --- keywords -----------------------------------------------------------

[
  "public"
  "private"
  "protected"
  "internal"
  "static"
  "readonly"
  "sealed"
  "abstract"
  "virtual"
  "override"
  "async"
  "unsafe"
  "extern"
  "partial"
  "const"
  "new"
  "typeof"
  "sizeof"
  "checked"
  "unchecked"
  "implicit"
  "explicit"
  "operator"
  "params"
  "ref"
  "out"
  "in"
  "where"
  "this"
  "base"
  "var"
  "event"
  "add"
  "remove"
  "get"
  "set"
  "init"
  "global"
  "required"
  "file"
  "scoped"
] @keyword

[
  "class"
  "interface"
  "struct"
  "enum"
  "record"
  "namespace"
  "delegate"
] @keyword.type

[
  "if"
  "else"
  "switch"
  "case"
  "default"
  "break"
  "continue"
  "return"
  "goto"
  "while"
  "do"
  "for"
  "foreach"
  "try"
  "catch"
  "finally"
  "throw"
  "yield"
  "lock"
  "using"
  "when"
  "await"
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
  "??="
  "=>"
  "->"
] @operator

; --- literals ------------------------------------------------------------

(string_literal) @string
(verbatim_string_literal) @string
(raw_string_literal) @string
(interpolated_string_expression) @string
(character_literal) @string
(escape_sequence) @string.escape
(integer_literal) @number
(real_literal) @number
(boolean_literal) @boolean
(null_literal) @constant

; --- comments ------------------------------------------------------------

(comment) @comment
(documentation_comment) @comment.documentation

; --- types ---------------------------------------------------------------

(predefined_type) @type.builtin

(class_declaration name: (identifier) @type)
(interface_declaration name: (identifier) @type)
(struct_declaration name: (identifier) @type)
(enum_declaration name: (identifier) @type)

; --- functions -----------------------------------------------------------

(method_declaration name: (identifier) @function)
(constructor_declaration name: (identifier) @function)
(local_function_statement name: (identifier) @function)

(invocation_expression function: (identifier) @function.call)
(invocation_expression
  function: (member_access_expression name: (identifier) @function.call))

; --- variables -----------------------------------------------------------

(variable_declarator name: (identifier) @variable)
(parameter name: (identifier) @variable.parameter)
(enum_member_declaration name: (identifier) @constant)

; --- properties, attributes, labels --------------------------------------

(property_declaration name: (identifier) @property)
(attribute name: (identifier) @attribute)
(labeled_statement (identifier) @label)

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
  ":"
  "?"
] @punctuation
