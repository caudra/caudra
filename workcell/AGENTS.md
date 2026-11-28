# Agent Instructions

## Purpose

Workcell MCP is a standalone, harness-independent MCP execution server for filesystem, web, shell,
isolated code, and execution-environment tools. It is designed to run directly or inside an
operator-provided container, VM, sandbox, or host.

This subtree belongs to Caudra's root Cargo workspace. Its crates retain Apache-2.0 licensing and
inherit the root release version with `version.workspace = true`. The root owns dependency
declarations, the lockfile, build profiles, and the target directory. Keep the neutral libraries
independent of Caudra's agent, UI, and storage crates.

Release versions identify source builds, not remote compatibility. Separately deployed servers may
have different release versions. Gate connections on supported protocols, versioned contracts, and
required capabilities, never package-version equality. Keep wire and persisted-format versions
independent of the release version. A breaking contract needs a new contract version.

The server is intentionally single-environment. Do not add users, teams, workspaces, tenant routing,
deployment controllers, lease brokers, ontology tools, or harness-specific state.

## Architecture Boundaries

- `src/` owns process startup, CLI policy, MCP composition, transport lifecycle, authentication, and
  sanitized execution-environment disclosure.
- `src/transfer` owns the server-only file transfer group and its `/files` byte route. It lives in the
  binary, not a crate, so `crates/workcell` cannot re-export it and a native embedder cannot link it.
  Keep it there. Path resolution delegates to `mcp-files`; do not add a second resolver, a signing key,
  or any authority the process bearer does not already carry.
- `src/adapters` owns the MCP projection of every tool group: catalogs, argument parsing, dispatch,
  result envelopes, and shell progress notifications. Tool crates stay protocol-neutral.
- `crates/tool-contract` owns the protocol-neutral `ToolSpec` contract shared by every tool group. It
  must not depend on any protocol SDK.
- `crates/workcell` is the embedding facade. It only re-exports; keep logic in the owning crate.
- `crates/environment` owns execution-environment inspection and its disclosure shape.
- `crates/mcp-files` owns filesystem schemas, confinement, bounded reads, mutations, and the optional
  native Rust source indexer. Keep every grammar dependency behind its `index` feature; do not add a
  scripting runtime or runtime-loaded extractor assets.
- `crates/mcp-shell` owns immutable shell permission policy, command execution, process cleanup,
  output bounds, and progress streaming.
- `crates/mcp-web` owns web tool schemas, provider lowering, fetch extraction, and parser bounds.
- `crates/mcp-code` owns code tool schemas, run limits and concurrency, value rendering, and the
  failure taxonomy. It runs snippets on `crates/js-runtime` and adds no host modules.
- `crates/source-code-graph` owns the protocol-neutral ranking engine: extraction, the resolution ladder,
  PageRank, BM25, fusion, the fact cache, and optional git signals behind its `git` feature. It has
  no filesystem access and no protocol dependency; keep it that way. Every reference count it
  produces is a floor, and no result may present one as exact. Determinism is the property that
  breaks most quietly here: ids come from sorted paths, ties break on a total order, iteration
  counts are constants, no ranking module may use a reassociating float operation, and extraction
  worker count must stay invisible in the output. Each of those has a gate; do not weaken one to
  make a diff pass.
- `crates/mcp-source-code-graph` owns the crawl, the two `source_code_*` tool schemas, and result shaping.
  Its MCP adapter lives in `src/adapters/`. It never opens a path: confinement is delegated to `mcp-files`, which stays the
  only resolver in the process. Do not add a write verb to it — `file_edit` and `file_apply_patch`
  already own mutation, with revalidation and atomic publication.
- `crates/js-runtime` owns the Wasmtime engine, the guest's host imports, limits, snapshots, replay,
  and the TypeScript checker. Its `build.rs` precompiles the guest for the build's `TARGET` and
  prepares the checker's TypeScript snapshot, and one `#[allow(unsafe_code)]` function in
  `src/engine.rs` loads the precompiled guest with `Module::deserialize`. It is the crate's only
  unsafe code, and the crate never caches compiled modules or snapshots on disk.
- `crates/js-guest` is the QuickJS guest, built for `wasm32-unknown-unknown` by
  `scripts/build-js-guest.py` from its own `Cargo.lock`, outside the workspace. It holds the rest of
  Workcell's unsafe code, confined to `src/abi.rs` and checked by its own `[lints]` and the wasm32
  Clippy run in the root `make lint`.
- `crates/output-filter` owns the declarative rule corpus and the engine that renders command output
  for a model. `rules/` is vendored verbatim from RTK and must stay byte-identical so a refresh is a
  clean copy; `rules-workcell/` holds rules authored here. Both are build inputs; do not add operator
  or project-local rule loading. Write a rule against output captured from the real tool in
  `crates/output-filter/evals`, never from a remembered format, and ship inline expectations with it.
  It also owns the three command-independent reductions: terminal redraw rendering, escape stripping,
  and progress line collapse. Terminal rendering is decoding, not policy, so it stays unconditional
  and single-row; do not gate it on a rule or add a screen buffer. `scan_escape` is the only
  definition of where a sequence ends and is shared by the renderer and the strip; a caller may
  remove less than it finds but never more, and the strip must keep the `cat -v` caret form intact so
  the documented way to read escapes back survives. Progress collapse is a judgement, so its gates
  stay narrow and every gate keeps a negative fixture proving what it protects. Regenerate
  `tests/fixtures/progress` with `evals/capture-progress.py`; never hand-write a bar format.
- `crates/net` owns outbound URL, DNS, redirect, retry, and response-body policy.
- `crates/source-icons` owns bounded source-icon discovery and normalization.
- `fixtures/mcp-conformance` contains committed public-contract fixtures.

Keep the tool crates independent from the host. Do not make them depend on client SDKs, harnesses,
container APIs, tenant identity, or host authentication.

## Security Model

- Workcell does not provide an OS sandbox. Never describe shell execution as safe or sandboxed.
- One process represents one execution environment and one configured root.
- In the standalone server, filesystem tools are root-confined; shell commands are not. Shell may
  access anything visible to the process after starting in a root-confined workdir.
- Confinement is a constructor choice, not a crate property. The `_unconfined` constructors exist for
  native hosts that own authorization. They must relax confinement only: never fold write permission,
  permission policy, or any other axis into that single decision.
- Keep enumeration consistent with resolution. If a path is readable in a given mode, traversal must
  report it. A host cannot authorize what it cannot discover.
- Shell is fail-closed without an operator policy or `--yolo`. Preserve tree-sitter scope extraction,
  deny-first atomic decisions, and authorization before semaphore admission or process creation.
- Shell policy is startup configuration. Never add policy, approval, or bypass fields to tool input.
- Describe shell policy as best effort. Allowed interpreters and programs can execute scripts or
  equivalent behavior that is not represented by the visible command scope.
- File mutation requires explicit write access: `--allow-write` in the server, the `allow_write`
  argument in native constructors. Without it the mutation tools are absent from the catalog and
  undispatchable, and the crate denies direct native calls. Never add a tool-input field that can
  soften, preview, or otherwise negotiate that decision.
- Prepared operations must disclose every resource they would touch before any effect occurs, so a
  native host can authorize them.
- Container HTTP bind must remain authenticated. Do not add an unauthenticated wildcard bind.
- HTTP exposes `POST /mcp`, and `GET|POST /files` only with authenticated reviewed transfer and private storage. Both are
  documented in `SECURITY.md`. New control or administrative endpoints require a documented threat
  model and explicit maintainer approval.
- A minted transfer URL is an affordance, not a capability. `/files` must re-resolve and re-authorize
  every request and must never accept a signature, token, or expiry in place of the process bearer.
  A build without the transfer group must answer `/files` exactly as it answers any unknown path.
- Never log roots, paths, URLs, queries, tool arguments/results, environment values, or credentials.
- Preserve outbound SSRF checks, DNS pinning, redirect validation, response bounds, parser gates,
  process concurrency, timeout, cancellation, and output limits.
- Exa MCP is the credential-free default search backend. Keep its endpoint and tool name fixed, retain
  a search-only disable option, and never trust remote catalogs, metadata, errors, or renderer hints.
- Source-icon output and resolution must remain process-level opt-in for every web tool. Disabled mode
  must issue no icon requests and must omit provider-supplied inline icon fields.
- Authentication credentials must be bounded, redacted, and compared in constant time.
- The guest gets no WASI and no host import beyond those `crates/js-runtime` defines. Every limit stop
  discards the instance; never reuse one after a trap or interrupt.
- `WORKCELL_JS_GUEST_WASM` and `WORKCELL_TYPESCRIPT_JS_GZ` are build inputs that `make js-guest` writes.
  Never commit the artifacts or read them at runtime.

## Protocol Contracts

- The supported MCP version is explicit and pinned in the server and SDK dependency.
- Preserve stable catalog order: files, source-code graph, web, shell, code, execution environment.
  Reviewed transfer uses remote-host methods, never model tools or raw path byte routes.
- Within files, `file_index` follows `file_apply_patch` and precedes every web tool when enabled. The two
  source-code tools follow `file_index` in the order `source_code_context`, `source_code_refs`.
- Tool names, schemas, annotations, and complete-result envelopes are compatibility contracts.
- `ai.workcell/*` extension metadata is Workcell-owned. Do not introduce product-specific namespaces.
- Update conformance fixtures and tests whenever a public contract intentionally changes.
- MCP is a projection of `ToolSpec`, not a second source of truth. Derive catalogs from the neutral
  spec. The MCP adapters live in `workcell-mcp` (`src/adapters/`), never in a tool crate, so no tool
  crate depends on `rmcp` and every build compiles each tool crate the same way.

## Coding Rules

- Use stable Rust 1.100 and forbid unsafe code outside the two places named above.
- Keep changes minimal and focused; avoid speculative abstractions.
- Prefer bounded inputs, outputs, queues, concurrency, deadlines, and retained state.
- Use structured, redacted error variants instead of attaching arbitrary I/O or parser errors.
- Keep stdout protocol-only in stdio mode. Logs always go to stderr.
- HTTP may print only the documented single readiness JSON line to stdout.
- Add comments only where security invariants or non-obvious protocol behavior need explanation.
- Declare dependencies in the workspace `Cargo.toml` and reference them with `workspace = true`.
  Reach for an existing dependency before adding one.

## Tests

- Unit tests live inline in a `#[cfg(test)]` module; contract and behavioural tests live in `tests/`.
  A property that only a real process can show, such as what the capture ring evicts, belongs in the
  latter no matter how small it is.
- A test name is a sentence stating the property that holds, not a label for the function under test:
  `an_empty_path_is_indistinguishable_from_an_absent_one`, never `test_empty_path`.
- A gate is worth committing only once it has been observed to fail. Deleting the code it covers is
  not that observation if the test stays green; reinstate the rejection, the wrong ordering, or the
  unbounded input and watch it go red. A gate that has never failed is a claim, not a guarantee.
- A gate that protects against a false positive keeps a negative fixture naming what it protects.

## Verification

Cheapest first, and scope to the crate you touched while iterating:

```bash
cargo check -p <crate> --all-targets
cargo clippy -p <crate> --all-targets -- -D warnings
cargo test -p <crate>
```

Run before considering a change complete:

```bash
make -C workcell
```

From the repository root, `make -C workcell` defaults to `ci`: `fmt-check`, `check`, `check-native`, `clippy`, `test`,
`release`. It costs minutes, so it is the gate rather than the loop. There are no per-crate targets;
use Cargo directly while iterating.

That gate includes `check-native`, which builds every `workcell` facade feature and fails if `rmcp`
becomes reachable from the facade. A workspace-wide `cargo check` cannot catch that regression,
because `workcell-mcp` links `rmcp` in the same build.

For code tool or packaging changes, execute a real snippet through an optimized binary, for example
`make -C workcell docker-smoke`.

For source-code-graph changes that could affect cost, re-run `cargo run -p workcell-mcp-source-code-graph --release --example graph_build_bench`
over a real tree. The standing target is the upstream `ripwire` binary with its on-disk cache warm,
measured against this pipeline with no cache at all. That comparison is deliberately unfair to us: we
have no persistent cache, so the target is what one would have to buy. Keep it that way rather than
crediting the in-process fact cache, which does not survive a process and is not the same capability.
`crates/mcp-source-code-graph/README.md` records the current numbers and the host they came from.

For transport or container changes, also build the image and perform a real discovery/list/call smoke
test against the resulting process. Use `make -C workcell docker-smoke` as the minimum image check.

## Documentation

Update `README.md`, `SECURITY.md`, and `example.env` when startup, transport, authentication,
deployment, embedding, or security behavior changes. Mermaid diagrams are preferred for architecture and flow
documentation.

Match the voice of the files you are editing: declarative, carrying the reason a choice was made
rather than only its shape, and describing what ships rather than what is planned. No marketing
register and no reassurance. A paragraph that could be deleted without losing a fact should be.
