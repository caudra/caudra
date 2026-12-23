# Third-Party Material

Workcell is Apache-2.0. This file records third-party material incorporated into its source tree.
The repository-root `Cargo.lock` records dependency resolutions, not license texts. Build attribution
from `scripts/build-attribution.py` supplements these notices. Neither the lockfile nor generated
attribution establishes complete license or embedded-asset coverage.

License texts referenced below live in the repository-root `THIRD_PARTY_LICENSES/` directory.

## Vendored tree-sitter tags queries

`crates/source-languages/queries/<language>/tags.scm`

Seventeen queries (bash, c, c_sharp, cpp, go, java, json, lua, objc, php, python, ruby, rust, swift,
toml, typescript, yaml) are adapted from [ripwire](https://github.com/redhat-et/ripwire), Apache-2.0.
Their headers identify upstream tree-sitter queries or grammar node types used by ripwire, under MIT.
`Ripwire.txt` preserves ripwire's license and copyright. `TreeSitterQueries.txt` preserves the MIT
texts and copyright notices for all seventeen upstream grammars, with source revisions.
CUDA has no query of its own: its grammar extends C++'s, and it shares `cpp`. Objective-C's grammar
extends C's, and `objc` holds only the Objective-C layer that is appended to `c`.

These are modified copies or adaptations, not independent originals. Every seeded query was
re-verified against the grammar version used here, which differs from ripwire's, and capture names
were normalized to the vocabulary in `crates/source-languages/src/roles.rs`. The divergences ripwire
documents, notably the Rust `@definition.method` span fix and the `::`-path and turbofish call patterns
upstream lacks, are carried forward with their reasoning intact.

The original ripwire import revision was not recorded in the headers or import commit. The notice
material records an inspected snapshot, `255dc199c54e4c6c43e25b26a713154a84efd6ae`, whose
`THIRD_PARTY.md` pins all seventeen upstream grammars. It is not asserted to be the import revision.
The versioned origins in the query headers agree with that snapshot. Swift and TypeScript headers
do not name versions, so their notice sources use its grammar pins. Resolving the original import
revision remains a provenance gap.

The selective v0.6.8 refresh (`cd11226a6b42f9a63c880ba0d8d24bfbd31e1919`) adopts Go's
package-scope variable/constant restriction and grouped-variable coverage, and Rust's item-scope
constant/static restriction. Go keeps Workcell's `definition.constant` vocabulary and captures
individual variable and constant specs so grouped initializers have separate spans. Rust's local
method-owner and qualified-call patterns are retained. The v0.6.7 Go type-alias adaptation is also
retained. This is not a wholesale replacement or a claim about the original import revision.
New upstream Python/Ruby subscript, Ruby mixin, and Python import captures are not incorporated:
their distinct roles and semantic guards are not implemented by Workcell's extractor. TypeScript's
query did not change between v0.6.7 and v0.6.8; its upstream-only class-factory and import captures
remain unported. The refresh changes no grammar-origin pins in `TreeSitterQueries.txt`.

The selective v0.7.2 refresh (`5d9781e6216a467fec4fa7bc3c46e315169cd0be`, which includes the unreleased
#730 change) adopts Rust's turbofish call patterns on scoped paths and methods, keeping
Workcell's `@qualifier` and `@receiver` captures, and TypeScript's generator-function values in
`const` declarations. It changes no grammar-origin pins.

The remaining 19 (cmake, containerfile, css, dart, elixir, gleam, hcl, html, kotlin, make,
markdown, nix, proto, scala, sql, starlark, tlaplus, xml, zig) are authored here against the
vendored grammars and carry no upstream provenance.

`typst` adapts the heading and `let` patterns of the `queries/tags.scm` that
[tree-sitter-typst](https://github.com/forfudan/tree-sitter-typst) 0.1.3 ships, Apache-2.0. Its
other patterns are authored here. The crate's `LICENSE` reaches the attribution bundle with the
grammar itself.

## Code-graph pipeline

`crates/source-code-graph/`

The ranking pipeline (the resolution ladder, personalized PageRank over an in-edge graph, the BM25
lexical lane, and their reciprocal-rank fusion) is a reimplementation of the corresponding stages of
[ripwire](https://github.com/redhat-et/ripwire), Apache-2.0. No ripwire implementation source is
vendored in this pipeline: it is C++, this is Rust, and the data structures, bounds, cache, and honesty
vocabulary are our own. The debt is to the design, recorded here to explain the connection.

The rules for reading Rust macros in `src/macro_args.rs` follow ripwire 0.7.3 at
`b9ee0580714e0645477d9a9c389dfd5e1c6c5d76`, `src/ingest_rustmacroargs.h`: which macros are never
read, which are read only in their first argument, when a token tree is accepted, and which pieces of
a rejected one are tried. The code is written here.

Ripwire's on-disk cache blob, its write verbs, its own transport, and its remaining verb families are
deliberately not ported. `crates/source-code-tools/README.md` records the benchmark comparison against
the upstream binary.

## Output filter rules

`crates/output-filter/rules/`

Vendored verbatim from RTK. The corpus must stay byte-identical so a refresh is a clean copy.
Rules authored here live in `crates/output-filter/rules-workcell/` instead.

Source: `rtk-ai/rtk` revision `4ef8730cf3a0dea11c8d64a9b90bc0616fe52100`,
`src/filters/*.toml` (tag `v1.0.1`). `RTK.txt` preserves that revision's `LICENSE`,
including `Copyright 2026 RTK AI Labs`. No root upstream `NOTICE` exists at that revision.
`crates/output-filter/NOTICE` records the incorporated material and local behavioral differences.

## JavaScript runtime

Caudra's `code` tool runs QuickJS-NG, which `crates/js-guest` compiles to WebAssembly through
`rquickjs-sys`, and type-checks snippets with `lib/typescript.js` from the npm package `typescript`
5.9.3. Neither is vendored into this tree. `scripts/build-js-guest.py` builds the guest from its own
`crates/js-guest/Cargo.lock` and fetches the TypeScript archive pinned by SHA-256, and
`crates/js-runtime` embeds both at build time from `WORKCELL_JS_GUEST_WASM` and
`WORKCELL_TYPESCRIPT_JS_GZ`. `TypeScript.txt` and `TypeScriptThirdPartyNotices.txt` preserve the
archive's `LICENSE.txt` and `ThirdPartyNoticeText.txt` byte for byte. Build attribution covers the
guest's crates, including QuickJS-NG's license.
