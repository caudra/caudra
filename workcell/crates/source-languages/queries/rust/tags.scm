; Seeded from ripwire (Apache-2.0), which derived it from the upstream tree-sitter
; grammar repository (MIT). Re-verified against the grammar version vendored here;
; capture names are normalized to the Workcell vocabulary in src/roles.rs.
; ripwire Rust tags — vendored from tree-sitter-rust v0.23.2 queries/tags.scm.
; Kept verbatim except: (1) the @reference.implementation patterns are dropped (impl blocks are
; not calls; they'd inflate edges without modeling call flow — calls drive edges, not declarations);
; (2) H4 W3 adds the `::`-path and turbofish call patterns below (upstream has neither, so
; upstream loses the dominant Rust call form too); (3) H4 W3 moves the @definition.method capture
; from the `declaration_list` wrapper onto the `function_item` — see the note at that pattern.

; ADT definitions

(struct_item
    name: (type_identifier) @name) @definition.class

(enum_item
    name: (type_identifier) @name) @definition.class

(union_item
    name: (type_identifier) @name) @definition.class

; type aliases

(type_item
    name: (type_identifier) @name) @definition.class

; method definitions
;
; H4 W3 SPAN FIX (divergence from the vendored upstream file — see header). The `@definition.method`
; capture used to sit on the `declaration_list` WRAPPER. That node has no `body:` field, so ingest's
; span-widening walk climbed one more level to the `impl_item`/`mod_item` (which does) and every method
; in a block got THE WHOLE BLOCK as its [startByte,endByte) span. Consequences, all measured before the
; fix: `--expand=bump` printed the entire `impl Widget { ... }`; per-method loc/cx/ccx/params/maxNest
; described the block, not the method; and — the one that breaks the call graph — reference
; enclosing-attribution resolved EVERY call in the block to whichever method the DefSweep's active stack
; happened to leave on top (the last-sorted identical span), so `Self::helper()` inside `bump` was
; attributed to `helper` calling ITSELF. The discriminator this pattern exists for is "the function_item
; sits inside a declaration_list" — that is expressed by the pattern SHAPE, so the capture belongs on the
; function_item, where `body:` is found immediately and no climb happens. Dedup is unaffected: identity is
; (fileId, name-token start byte) and Method still outranks Function on specificity.
;
; Anchored on the `impl`/`trait` that owns the list rather than on any `declaration_list`: an inline
; `mod` body is a declaration_list too, and a free function in `mod tests { … }` is not a method. The
; `@owner` is the impl's self type or the trait's name, which the resolver pairs with a call's
; qualifier and with the types a calling file mentions.
(impl_item
    type: (_) @owner
    body: (declaration_list
        (function_item
            name: (identifier) @name) @definition.method))

(trait_item
    name: (type_identifier) @owner
    body: (declaration_list
        (function_item
            name: (identifier) @name) @definition.method))

; function definitions

(function_item
    name: (identifier) @name) @definition.function

; trait definitions
(trait_item
    name: (type_identifier) @name) @definition.interface

; module definitions
(mod_item
    name: (identifier) @name) @definition.module

; macro definitions

(macro_definition
    name: (identifier) @name) @definition.macro

; module-level settings constants (r3 q10 — bench/headtohead/r3-headroom-2026-08-03; a ripwire
; addition, same divergence discipline as the header notes). `const MAX_CONNECTIONS: usize = …` /
; `static DEFAULT_TIMEOUT_MS: u64 = …` are constants BY CONSTRUCTION — the keyword is the evidence,
; so unlike the convention-based grammars these are NOT SCREAMING_SNAKE-gated in ingest.cpp.
; Shapes verified with --match on the constcheck fixture.

(source_file
    (const_item
        name: (identifier) @name) @definition.constant)

(declaration_list
    (const_item
        name: (identifier) @name) @definition.constant)

(source_file
    (static_item
        name: (identifier) @name) @definition.constant)

(declaration_list
    (static_item
        name: (identifier) @name) @definition.constant)

; references (calls)

(call_expression
    function: (identifier) @name) @reference.call

(call_expression
    function: (field_expression
        value: (_) @receiver
        field: (field_identifier) @name)) @reference.call

; Qualified `::`-path calls — the DOMINANT Rust call form
; (`Widget::new()`, `util::deep::deepfn()`, `Self::helper()`, `Widget::bump(&mut w)`), 100% invisible
; before this pattern. tree-sitter-rust nests scoped_identifier LEFT — `util::deep::deepfn` is
; `scoped_identifier(path: scoped_identifier(path: identifier, name: identifier), name: identifier)` —
; so the `name:` field IS the final segment at EVERY depth and ONE pattern covers all of them. The
; turbofish-on-a-TYPE spelling `Vec::<u32>::new()` is also this node kind
; (`scoped_identifier(path: generic_type, name: identifier)`, verified by --match), so it needs no
; second pattern. ingest.cpp mints the ref's `qualifier` from the `path:` sibling (see rustPathQualifier).
(call_expression
    function: (scoped_identifier
        path: (_) @qualifier
        name: (identifier) @name)) @reference.call

; Turbofish on the callee itself — `generic::<u32>(1)`, `W::assoc::<u8>(2)`, `crate::m::f::<T>(x)`,
; `w.meth::<u32>(4)` — wraps the callee in `generic_function(function: <callee>, type_arguments: …)`.
; One pattern per callee kind, the same three the plain call patterns above take, so the @name node
; and the @qualifier/@receiver beside it are the ones the call written without the turbofish has.
; `Vec::<u32>::new()` puts the turbofish on the type instead (scoped_identifier over generic_type) and
; is covered by the qualified pattern above. Ripwire v0.7.1 (RUST-TURBOFISH) found the scoped and
; method forms missing half of zed's caller files for some symbols.
(call_expression
    function: (generic_function
        function: (identifier) @name)) @reference.call

(call_expression
    function: (generic_function
        function: (scoped_identifier
            path: (_) @qualifier
            name: (identifier) @name))) @reference.call

(call_expression
    function: (generic_function
        function: (field_expression
            value: (_) @receiver
            field: (field_identifier) @name))) @reference.call

(macro_invocation
    macro: (identifier) @name) @reference.call

(macro_invocation
    macro: (scoped_identifier
        path: (_) @qualifier
        name: (identifier) @name)) @reference.call

; `use` declarations: one import per name the declaration binds, with the path as `@qualifier`.
; The resolver reads the path's first segment to tell an outside crate (`std::…`, `serde::…`) from
; this one (`crate::…`, `self::…`, `super::…`, an in-tree module). A glob binds no name and a nested
; brace group's inner path is relative, so neither is captured.

(use_declaration
    argument: (scoped_identifier
        path: (_) @qualifier
        name: (identifier) @name)) @reference.import

(use_declaration
    argument: (use_as_clause
        path: (scoped_identifier) @qualifier
        alias: (identifier) @name)) @reference.import

(use_declaration
    argument: (scoped_use_list
        path: (_) @qualifier
        list: (use_list
            [
                (identifier) @name
                (scoped_identifier
                    name: (identifier) @name)
                (use_as_clause
                    alias: (identifier) @name)
            ]))) @reference.import

; Renamed imports: `use a::b as c`, alone or in a brace group. The extractor reads the module off the
; path and the groups around the name.
(use_as_clause
    path: [
        (identifier) @link.original
        (scoped_identifier name: (identifier) @link.original)
    ]
    alias: (identifier) @link.local)

; Every type the file spells. Evidence only: a member call named like a std method binds an in-tree
; method only when its file mentions the type that owns it.
(type_identifier) @mention
