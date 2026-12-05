# Workcell

Workcell is a set of Rust libraries for agent tools: filesystem, web, shell, source-code graph,
execution environment, workspace change snapshots, and a JavaScript runtime. Caudra embeds them in
process through `caudra-workcell`. The crates share Caudra's Cargo workspace and lockfile and keep
their Apache-2.0 license. Run the commands below from the repository root.

> [!WARNING]
> Workcell does not create a sandbox. Shell commands run with the authority of the process that
> embeds Workcell. Only the JavaScript runtime and the tree-sitter parsers run inside WebAssembly.

## The facade

The `workcell` crate (`crates/workcell`) re-exports the tool groups. Each group is a feature, so a
host compiles only what it uses.

| Feature | Provides |
| --- | --- |
| `files` | `FileToolGroup`, `PreparedFilePatch`, filesystem schemas and bounded operations, and `file_index` with its typed output |
| `web` | `WebToolGroup`, `PreparedWebsearch`, `PreparedWebfetch`, extraction and provider lowering, and `net`, the bounded HTTP client those tools share |
| `shell` | `ShellToolGroup`, `PreparedShell`, `ShellPreparationError`, Bash analysis, progress streaming, and `output_filter` |
| `source-code-graph` | `SourceCodeGraphToolGroup` and the two `source_code_*` tools over a confined source tree |
| `environment` | `ExecutionEnvironment` inspection |
| `host-contract` | The typed workspace-change records and limits |
| `snapshots` | `SnapshotManager` and `ChangeStore` for workspace change capture and revert |

`ToolSpec` carries each tool's contract: name, description, input and output schemas, annotations,
presentation profile, and contract identity. A host registers those directly.

Operations separate preparation from execution. `prepare_apply_patch`, `ShellToolGroup::prepare`,
and the web `prepare_*` methods return a value that exposes the paths, command scopes, or URL the
host can authorize before a mutation, a launch, or a request. It does not predict every later
effect, such as what a launched command goes on to do. The host authorizes under its own policy,
then calls the matching `execute_*` method.

A shell execution returns two renderings. `ShellExecution::model_text` is the filtered text a model
reads, and `ShellExecution::output` is the unfiltered capture with complete byte accounting.
`ShellExecution::filter` names every reduction that ran. Chunks sent to a `ShellProgressSink` while
the process runs are byte-exact. A host that displays them renders redraws with
`output_filter::RowRenderer`.

A shell child starts from a fixed environment allowlist. `ShellToolGroup::with_environment` adds
resolved name and value pairs after it. Names that decide which Bash runs or how it starts, among them
every `BASH*` name, `ENV`, `SHELLOPTS`, `CDPATH`, and `PWD`, are dropped even when supplied.

### Confinement is a host decision

`FileToolGroup::new` and `ShellToolGroup::new` confine to a root. The `_unconfined` constructors are
for hosts that own authorization, and they relax confinement only. Write access stays an explicit
argument.

`FileToolGroup::new_unconfined` turns off root-escape rejection and protected-path denial together,
so `.env`, `.ssh`, `.netrc`, `*.key`, and `id_rsa` become reachable. Traversal reports those entries
too, so a host can always discover what a call would touch. `ShellToolGroup::new_unconfined` accepts
any workdir and leaves the permission policy fail-closed.

## Build inputs

`workcell-js-runtime` embeds the QuickJS guest and the TypeScript compiler, which
`make js-guest` writes to `target/js-guest/`. `workcell-syntax-runtime` embeds tree-sitter and its
grammars compiled to WebAssembly with no imports, which `make syntax-guest` writes to
`target/syntax-guest/`. Every compiling Make target builds both and exports
`WORKCELL_JS_GUEST_WASM`, `WORKCELL_TYPESCRIPT_JS_GZ`, and `WORKCELL_SYNTAX_GUEST_WASM`. Export the
same paths before running Cargo directly.

## Development

`make -C workcell` formats, checks, lints, and tests every Workcell crate. `make -C workcell
check-native` builds each facade feature alone and each tool crate without its optional default
features. `make -C workcell help` lists the targets.

## Project layout

Paths are relative to `workcell/`. Build outputs live in the repository-root `target/`.

```text
crates/workcell/                Embedding facade
crates/tool-contract/           Tool contracts every group shares
crates/workcell-host-contract/  Workspace-change records and limits
crates/workspace-snapshot/      Workspace change capture, retention, and revert
crates/snapshot-store/          On-disk snapshot store
crates/files/                   Filesystem tools and the source indexer
crates/shell/                   Shell tool, Bash analysis, and progress streaming
crates/web/                     Search, fetch, extraction, and PDF handling
crates/source-code-tools/       The source_code_context and source_code_refs tools
crates/source-code-graph/       Ranking engine behind the source-code tools
crates/source-languages/        Language detection and tree-sitter queries
crates/code-intel/              Editor code intelligence
crates/environment/             Execution environment inspection
crates/net/                     Outbound URL, DNS, redirect, retry, proxy, and body policy
crates/source-icons/            Bounded favicon discovery and normalization
crates/output-filter/           Shell output filter rules and rendering
crates/git/                     Git reads
crates/pdf-text/                PDF text extraction
crates/js-guest/                QuickJS guest for wasm32-unknown-unknown, with its own lockfile
crates/js-runtime/              Wasmtime host for the guest: limits, replay, and the TypeScript checker
crates/syntax-guest/            tree-sitter and its grammars for wasm32-unknown-unknown, with its own lockfile
crates/syntax-runtime/          Wasmtime host for the syntax guest
crates/syntax-parity/           The syntax guest checked against native tree-sitter, outside the workspace
crates/wasm-host/               Epoch ticker and precompiled-module loading the two runtimes share
```

## License

Apache License, Version 2.0. See [LICENSE.md](LICENSE.md). [THIRD_PARTY.md](THIRD_PARTY.md) records
incorporated third-party material.
