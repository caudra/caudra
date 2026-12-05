# Agent Instructions

## Purpose

Workcell is the set of protocol-neutral libraries behind Caudra's file, web, shell, source-code,
execution-environment, and workspace-change tools, and the JavaScript runtime of its `code` tool.
Caudra embeds them in process through `caudra-workcell`. There is no Workcell server or binary.

This subtree belongs to Caudra's root Cargo workspace. Its crates retain Apache-2.0 licensing and
inherit the root release version with `version.workspace = true`. The root owns dependency
declarations, the lockfile, build profiles, and the target directory. Keep the libraries independent
of Caudra's agent, UI, and storage crates, and of any protocol SDK.

## Architecture Boundaries

- `crates/tool-contract` owns the protocol-neutral `ToolSpec` contract every tool group shares.
- `crates/workcell` is the embedding facade. It only re-exports; keep logic in the owning crate.
- `crates/workcell-host-contract` owns the typed workspace-change records, limits, and revert
  selections a host passes to `crates/workspace-snapshot`.
- `crates/workspace-snapshot` and `crates/snapshot-store` own workspace change capture, retention,
  revert, and the on-disk store.
- `crates/environment` owns execution-environment inspection and its disclosure shape.
- `crates/mcp-files` owns filesystem schemas, confinement, bounded reads, mutations, and the optional
  native Rust source indexer. Keep every grammar dependency behind its `index` feature; do not add a
  scripting runtime or runtime-loaded extractor assets.
- `crates/mcp-shell` owns Bash analysis, shell permission policy, command execution, process cleanup,
  output bounds, and progress streaming.
- `crates/mcp-web` owns web tool schemas, provider lowering, fetch extraction, and parser bounds.
- `crates/source-code-graph` owns the ranking engine: extraction, the resolution ladder, PageRank,
  BM25, fusion, the fact cache, and optional git signals behind its `git` feature. It has no
  filesystem access. Every reference count it produces is a floor, and no result may present one as
  exact. Determinism breaks most quietly here: ids come from sorted paths, ties break on a total
  order, iteration counts are constants, no ranking module may use a reassociating float operation,
  and the extraction worker count must stay invisible in the output. Each of those has a gate. Do
  not weaken one to make a diff pass.
- `crates/mcp-source-code-graph` owns the crawl, the two `source_code_*` tool schemas, and result
  shaping. It never opens a path: confinement is delegated to `mcp-files`, the only resolver. Do not
  add a write verb to it. `file_edit` and `file_apply_patch` own mutation.
- `crates/js-runtime` owns the Wasmtime engine, the guest's host imports, limits, snapshots, replay,
  and the TypeScript checker. Its `build.rs` precompiles the guest for the build's `TARGET` and
  prepares the checker's TypeScript snapshot. It never caches compiled modules or snapshots on disk.
- `crates/js-guest` is the QuickJS guest and `crates/syntax-guest` the tree-sitter guest, each built
  for `wasm32-unknown-unknown` from its own `Cargo.lock`, outside the workspace.
  `crates/syntax-runtime` runs the syntax guest, and `crates/wasm-host` holds the Wasmtime setup both
  runtimes share.
- `crates/output-filter` owns the declarative rule corpus and the engine that renders command output
  for a model. `rules/` is vendored verbatim from RTK and must stay byte-identical so a refresh is a
  clean copy. `rules-workcell/` holds rules authored here. Both are build inputs. Do not add operator
  or project-local rule loading. Write a rule against output captured from the real tool in
  `crates/output-filter/evals`, never from a remembered format, and ship inline expectations with it.
  The crate also owns terminal redraw rendering, escape stripping, and progress line collapse.
  Terminal rendering is decoding, not policy, so it stays unconditional and single-row. `scan_escape`
  is the only definition of where a sequence ends. Progress collapse is a judgement, so its gates
  stay narrow and every gate keeps a negative fixture. Regenerate `tests/fixtures/progress` with
  `evals/capture-progress.py`. Never hand-write a bar format.
- `crates/net` owns outbound URL, DNS, redirect, retry, proxy, and response-body policy.
- `crates/source-icons` owns bounded source-icon discovery and normalization.
- `crates/source-languages`, `crates/code-intel`, `crates/git`, and `crates/pdf-text` own language
  detection and queries, editor code intelligence, git reads, and PDF text extraction.

## Security Model

- Workcell is not an OS sandbox. Never describe shell execution as safe or sandboxed. Commands run
  with the host process's authority.
- Confinement is a constructor choice, not a crate property. The `_unconfined` constructors exist for
  hosts that own authorization. They relax confinement only. Never fold write permission, permission
  policy, or any other axis into that decision.
- Keep enumeration consistent with resolution. If a path is readable in a given mode, traversal must
  report it. A host cannot authorize what it cannot discover.
- File mutation requires the `allow_write` constructor argument. Without it the crate denies mutation
  calls. Never add a tool-input field that can soften, preview, or negotiate that decision.
- Prepared operations must disclose every resource they would touch before any effect occurs, so the
  host can authorize them.
- Never log roots, paths, URLs, queries, tool arguments or results, environment values, or credentials.
- Preserve outbound SSRF checks, DNS pinning, redirect validation, response bounds, parser gates,
  process concurrency, timeouts, cancellation, and output limits.
- Source-icon resolution stays opt-in. Disabled mode issues no icon requests and omits
  provider-supplied inline icon fields.
- The JavaScript guest gets no WASI and no host import beyond those `crates/js-runtime` defines. Every
  limit stop discards the instance. Never reuse one after a trap or interrupt.
- `WORKCELL_JS_GUEST_WASM`, `WORKCELL_TYPESCRIPT_JS_GZ`, and `WORKCELL_SYNTAX_GUEST_WASM` are build
  inputs that `make js-guest syntax-guest` writes. Never commit the artifacts or read them at runtime.

## Contracts

- Tool names, schemas, annotations, and result shapes are contracts with the models that call them.

## Coding Rules

- Forbid unsafe code outside the places the root `AGENTS.md` names.
- Prefer bounded inputs, outputs, queues, concurrency, deadlines, and retained state.
- Use structured, redacted error variants instead of attaching arbitrary I/O or parser errors.
- Declare dependencies in the workspace `Cargo.toml` and reference them with `workspace = true`.

## Tests

- Unit tests live inline in a `#[cfg(test)]` module. Contract and behavioural tests live in `tests/`.
- A test name states the property that holds: `an_empty_path_is_indistinguishable_from_an_absent_one`,
  never `test_empty_path`.
- A gate is worth committing only once it has been observed to fail. Reinstate the rejection, the
  wrong ordering, or the unbounded input and watch it go red.
- A gate that protects against a false positive keeps a negative fixture naming what it protects.

## Verification

While iterating, scope Cargo to the crate you touched:

```bash
cargo check -p <crate> --all-targets
cargo clippy -p <crate> --all-targets -- -D warnings
cargo test -p <crate>
```

Before handoff, run `make -C workcell`. Its `ci` target runs `fmt-check`, `check`, `check-native`,
`clippy`, and `test`. `check-native` builds every `workcell` facade feature alone and every optional
default feature off, which a workspace-wide `cargo check` cannot show.

For source-code-graph changes that could affect cost, re-run
`cargo run -p workcell-mcp-source-code-graph --release --example graph_build_bench` over a real tree.
`crates/mcp-source-code-graph/README.md` records the current numbers and the host they came from.

## Documentation

Update `README.md` and `SECURITY.md` when embedding or security behaviour changes. Match the voice of
the files you edit: declarative, carrying the reason for a choice, and describing what ships rather
than what is planned.
