; Workcell Typst tags — authored against tree-sitter-typst 0.1.3 (`tree_sitter_typst::LANGUAGE`),
; used for `.typ`. Node kinds and fields verified with `examples/dump` against
; tests/fixtures/sample.typ, cross-checked in the grammar's node-types.json. Upstream ships a
; tags.scm with the heading and `let` patterns; the rest is original.
;
; ── THE TABLE OF DECISIONS ────────────────────────────────────────────────────────────────────────
;   = Heading                    → @definition.section, named by the whole heading, marker
;                                  included. The grammar gives a heading's text no node of its own,
;                                  so `= The `index` tool` is the raw source of the line, the same
;                                  trade the Markdown query makes. Every heading counts, including
;                                  one inside a content block or a template's body.
;   #let f(x) = …, #let f = x => … → @definition.function.
;   #let x = …, #let x,          → @definition.constant. Only bindings at file scope are symbols:
;   #let (a, b: c, ..r) = …        they are what `import` reads from another file. A `let` inside a
;                                  code or content block is local to it, so every definition
;                                  pattern is anchored on `source_file`.
;   f(x), f[x], module.f(x)      → @reference.call; `module` is the @qualifier.
;   f.with(x)                    → @reference.call of `f`: `with` binds arguments and returns `f`.
;   #show: template              → @reference.call. The rule applies `template` to the rest of the
;                                  document with no argument list of its own.
;   $ name(x) $                  → @reference.call. Math mode reads a multi-letter name followed by
;                                  parentheses as a call. A single letter before parentheses
;                                  (`f(x)`) is math, never a call, and is no `math_call` node.
;   #import "m.typ": a, b as c   → @reference.import of `a` and `b`, the names the module defines.
;                                  The imported items follow the `:` token, which keeps the module's
;                                  own alias (`import "m.typ" as m`) out.
;   DISCLOSED LIMITATIONS: `#include "file.typ"` and an import without items name a file, which is
;   no symbol, so they mint no reference. Labels (`<intro>`) and references (`@intro`) are not
;   symbols: their names differ by the sigil, so a reference could never resolve its label. A
;   `set` rule targets a built-in element function, which a document cannot define.

; ---- headings ----
(heading) @name @definition.section

; ---- functions ----
(source_file
  (code
    (let_binding
      name: (identifier) @name) @definition.function))

(source_file
  (code
    (let_binding
      pattern: (identifier) @name
      value: (closure)) @definition.function))

; ---- constants ----
; Every value kind but `closure`, which the pattern above records as a function. A query has no
; "anything else", and a binding captured both ways would record as the higher-ranked constant.
(source_file
  (code
    (let_binding
      pattern: (identifier) @name
      value: [
        (array)
        (auto)
        (binary)
        (bool)
        (break_statement)
        (call)
        (code_block)
        (conditional)
        (content_block)
        (contextual)
        (continue_statement)
        (destructuring_assignment)
        (dict)
        (equation)
        (field_access)
        (float)
        (for_loop)
        (identifier)
        (int)
        (label)
        (let_binding)
        (module_import)
        (module_include)
        (none)
        (numeric)
        (parenthesized)
        (raw_block)
        (raw_span)
        (return_statement)
        (set_rule)
        (show_rule)
        (string)
        (unary)
        (while_loop)
      ]) @definition.constant))

(source_file
  (code
    (let_binding
      pattern: (identifier) @name
      !value) @definition.constant))

(source_file
  (code
    (let_binding
      pattern: (array
        [
          (identifier) @name
          (named
            value: (identifier) @name)
          (spread
            value: (identifier) @name)
        ])) @definition.constant))

; ---- calls ----
(call
  function: (identifier) @name) @reference.call

(call
  function: (field_access
    object: [
      (identifier) @qualifier
      (field_access)
    ]
    field: (identifier) @name)
  (#not-eq? @name "with")) @reference.call

(call
  function: (field_access
    object: (identifier) @name
    field: (identifier) @_with)
  (#eq? @_with "with")) @reference.call

(show_rule
  transform: (identifier) @name) @reference.call

(math_call
  function: (math_ident) @name) @reference.call

; ---- imports ----
(module_import
  ":"
  (identifier) @name) @reference.import

(module_import
  ":"
  (import_path
    (identifier) @name .)) @reference.import

(module_import
  ":"
  (renamed_import_item
    path: [
      (identifier) @name
      (import_path
        (identifier) @name .)
    ])) @reference.import
