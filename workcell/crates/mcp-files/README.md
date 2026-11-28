# workcell-mcp-files

`workcell-mcp-files` implements the six base filesystem tools and the optional `index` tool. It owns
filesystem behavior, the protocol-neutral tool specs, structured results, bounded previews, and the
fitting of search and index results to the MCP result ceiling. It does not own transport, process
configuration, host permission decisions, or the MCP adapter, which lives in `workcell-mcp`
(`src/adapters/files.rs`).

## Public API

The primary composition type is `FileToolGroup`:

```rust,no_run
use workcell_mcp_files::{FileToolGroup, specs};

# async fn example() -> Result<(), Box<dyn std::error::Error>> {
let files = FileToolGroup::new(".", false, None).await?;
let tools = specs(files.allow_write());
assert_eq!(tools[0].name, "file_read");
# Ok(())
# }
```

`FileToolGroup::new` accepts a root, an `allow_write` flag, and optional `FilesystemLimits`. The group
is cloneable; clones share immutable root policy and a per-service mutation lock. Hosts call its
typed operation methods directly. Every canonical file tool also has a typed
`prepare_*` and consuming `execute_prepared_*` pair. Prepared values expose canonical resources and
captured root-relative display paths, retain validated options and mutation preconditions, and are
intentionally non-cloneable.

## Tools

| Tool               | Behavior                                                                   |
| ------------------ | -------------------------------------------------------------------------- |
| `file_read`        | Bounded file windows and deterministic directory listings.                 |
| `file_glob`        | Bounded `*`, `**`, `?`, and brace matching with UTF-16 wildcard semantics. |
| `file_grep`        | Linear-time regex search over bounded UTF-8 text.                          |
| `file_write`       | Atomic same-directory replacement with a bounded diff.                     |
| `file_edit`        | Exact unique replacement with optional replace-all and a bounded diff.     |
| `file_apply_patch` | Validated add, update, move, and delete sections with bounded results.     |
| `index`            | Feature-gated source skeletons and deterministic typed directory listings. |

`index` and its parser bundle sit behind the crate's `index` feature, which is on by default.
Native execution uses `index` with secure defaults or `index_with_configuration` with host-only
`IndexLimits`; limits are not accepted in model input. `inspect_index` resolves exactly one existing file (`Read`) or directory
(`Traverse`) without opening source content.

Language extraction, import merging, section ordering, formatting, and range metadata are native Rust
visitors over the node table that tree-sitter builds inside the `workcell-syntax-runtime` wasm guest.
The feature has no scripting interpreter or runtime-loaded extractor assets.

Grep supports common alternation, grouping, classes, anchors, and repetition. Look-around and
backreferences are rejected because preserving those JavaScript constructs would permit catastrophic
backtracking controlled by model input.

## Filesystem Invariants

- The root must exist and be a directory.
- Lexical escapes, stable symlink escapes, and protected paths are rejected.
- Broad traversal skips symlinks, protected entries, and directories holding regenerable build output
  or tool caches. Dependency source trees such as `vendor` and ambiguous names such as `build` are not
  skipped. Skipping never applies to an explicitly named path.
- Traversal descends from a canonical root through entries verified not to be symlinks, so a joined
  entry path is already canonical and is authorized without a per-entry `realpath`.
- Exhausting the traversal budget, the result count, the glob work budget, or the protocol result
  ceiling truncates a search result. None of them fails the call. A patch receipt too large to report
  is shortened the same way, so a bound on what can be described never withholds a change.
- `file_glob` reports `total`, exact when `scanComplete` and a lower bound otherwise; `file_grep`
  reports `filesScanned` and `filesListed`. A truncated result states its counts in the model text.
- Binary files are rejected using content signatures and a bounded byte-sample fallback; filename
  extensions do not control classification.
- Reads, lines, traversal, regexes, globs, patches, diffs, plans, and MCP responses have independent
  limits.
- Index source, model text, output lines, directory entries/scans, admission, parser wall time, and
  process-wide concurrency have independent limits. The syntax guest refuses a tree past the node
  limit, stops at the parser deadline or on cancellation, and runs under its own memory limit. The
  depth limit applies after the parse. A guest trap fails only the index of that file.
- Index directory `totalCount` is exact for complete scans and a lower bound on processed visible entries
  when `truncated` is true.
- Write authority is a constructor argument, never tool input. Without it the mutation tools are
  absent from `specs`, the MCP adapter does not own their names, and direct native calls are denied.
- Mutation inputs reject unknown fields, so a stale or misspelled argument cannot be dropped into an
  unintended write.
- Preparation performs validation, canonical resolution, matcher compilation, and mutation planning
  without publication. Write access is checked only by consuming execution.
- Prepared reads and searches stay bound to their captured path, scope, and options while observing
  content at execution time. Prepared mutations additionally reject retargeted paths and stale source
  revisions immediately before atomic publication.
- Existing mode bits are preserved and new files use mode `0600` on supported platforms.
- Missing parent directories are created for every mutation publication, after the write-authority
  check and inside the resolved root. Created directories take the process umask.
- Replacements use exclusive same-directory temporary files and atomic rename.
- Source identity and content are revalidated before edit or patch publication.
- Patch output is constructed and fitted to the host's 64,000-byte MCP result ceiling before the
  first file is published. Per-file previews share one byte allowance, so every file keeps a row and
  its own `truncated` marker rather than losing its preview to a longer neighbour. Only a receipt
  that cannot fit with no preview at all fails, and it fails before publication.

Multi-file publication is validated as a unit but is not transactional after publication starts. A
later I/O failure can leave earlier sections applied, and this behavior has an explicit regression
test.

## Security Boundary

The crate is a bounded local executor, not a sandbox. Canonical path checks prevent stable escapes but
ambient pathname operations have a malicious symlink-swap TOCTOU window between authorization and I/O.
A complete fix requires retaining descriptor-relative capability handles through reads, writes,
renames, and deletes, or running inside an OS sandbox.

## Result Shape

Every tool result carries two forms. The content block is the model-facing rendering: numbered lines
for a file read, a listing for a directory read, relative paths for `file_glob`, `path:line: text`
rows for `file_grep`, a skeleton or listing for `index`, and a unified diff for every mutation. The
structured content is the canonical record a program consumes.

Neither form restates the other. A field is omitted from the structured record only when it is
exactly derivable from a field that remains, so `numberedText` follows from `text` and `lineStart`, a
directory listing from its entry details, the combined `file_apply_patch` `diff` from the per-file
patches, and the `index` `skeleton` and `listing` from `lines` and `entries`. Native callers still read every field on the Rust types; only the serialized record
is deduplicated.

The protocol ceiling is enforced where a result grows with the tree rather than with the request:
`file_glob`, `file_grep`, `index`, and `file_apply_patch` are measured against it and shortened to
fit. `file_read`, `file_write`, and `file_edit` are bounded instead by `maxReadBytes` and
`maxDiffBytes`, which charge the model-facing form. Those budgets sit above the ceiling on purpose:
a full-window read is a larger frame than 64,000 bytes, and halving the read window to hold one
number would cost more than it buys.

A write's structured record additionally carries `previous`, the content it replaced, so a caller can
draw the write as a diff rather than as a wall of new text. It is the one field sized by the file
rather than by the request, so `maxPreviousBytes` bounds it separately and a file above that bound
reports no `previous` at all, leaving the caller the patch it already had.

## Compatibility

Shared fixtures under `fixtures/mcp-conformance` define deterministic catalog, model-text, structured
output, and post-filesystem expectations. The deliberate exception is Rust grep's linear-time subset,
which is disclosed in the catalog and tested independently from the legacy JavaScript-regex wording.

## Verification

```bash
cargo fmt --all --check
cargo clippy -p workcell-mcp-files --all-targets -- -D warnings
cargo test -p workcell-mcp-files
```

The catalog, dispatch, and conformance fixture tests run against the MCP adapter, so they live in
`workcell-mcp`: `cargo test -p workcell-mcp --test adapters`.
