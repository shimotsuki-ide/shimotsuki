; XML highlight query (self-built, ED-02 sub-1).
;
; Node names are taken from tree-sitter-xml 0.7.0 `xml/src/node-types.json`.
; The DTD flavoured keywords ("DOCTYPE", "ELEMENT", ...) are *anonymous* nodes
; of this grammar, so they are matched with the quoted form.
; Every capture name must be a member of HIGHLIGHT_CAPTURE_VOCABULARY.

; --- element and attribute names -----------------------------------------

(STag (Name) @tag)
(ETag (Name) @tag)
(EmptyElemTag (Name) @tag)
(PI (PITarget) @tag)

; --- attribute values and text -------------------------------------------

(Attribute (Name) @property)
(AttValue) @string
(CharData) @string

; --- declaration ---------------------------------------------------------

(XMLDecl (VersionNum) @number)
(XMLDecl (EncName) @attribute)
(URI) @markup.link

; --- DTD -----------------------------------------------------------------

[
  "DOCTYPE"
  "ELEMENT"
  "ATTLIST"
  "ENTITY"
  "NOTATION"
] @keyword

[
  "#REQUIRED"
  "#IMPLIED"
  "#FIXED"
  "#PCDATA"
] @attribute

(doctypedecl (Name) @label)
(EntityRef) @constant
(CharRef) @constant

; --- comments ------------------------------------------------------------

(Comment) @comment

; --- punctuation ---------------------------------------------------------

[
  "<"
  ">"
  "</"
  "/>"
  "="
  "\""
  "'"
] @punctuation
