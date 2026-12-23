---
title: "Code intelligence"
description: "Syntax errors, go to definition, references, and completion in the web editor, and opt-in edit feedback and a code_intel tool for agents."
---

Caudra checks syntax and finds symbols without a language server. Code intelligence is on by default in the [`caudra serve` editor](/docs/serve/files/). [Agents](#for-agents) need explicit configuration. The [TUI workbench](/docs/workbench/) has no code intelligence.

## What it knows

Code intelligence reads syntax without type information. It supports the languages the [code tools](/docs/tools/#code-intelligence) read. Other files, including plain text, show `Unsupported`.

- `Syntax` marks missing or unexpected tokens, such as ``missing `;` `` or ``unexpected `}` ``. Run builds, tests, and linters separately for type errors, build failures, and warnings.
- Caudra matches definitions and references by name. It follows renamed imports, and re-exports in Python, JavaScript, and TypeScript. Typed receivers, dynamic dispatch, and calls that a macro generates can cause missing or wrong matches. Treat reference counts as lower bounds.
- Hover and `code_intel` read signatures and doc comments from the definition's source.

| Match label | Basis |
| --- | --- |
| `Exact` | Syntax, import, or qualifier. Result lists show the label, hover and completion omit it |
| `Approximate` | Scope such as file or directory, the only candidate by name, or one of several candidates |
| `Name-only` | Spelling alone. Another symbol can have the same name |

## In the web editor

The [`caudra serve` editor](/docs/serve/files/) checks unsaved drafts as you type, up to 16 open files, 4 MiB each and 16 MiB total. `Mod` means `Command` on macOS and `Ctrl` elsewhere.

| Action | How |
|--------|-----|
| See syntax errors | Wavy underlines in the text and marks in the gutter, from your unsaved draft |
| Show hover at the cursor | `Mod+K` `Mod+I`, or point at a name |
| Go to definition | `F12`, or hold `Mod` and click the underlined name |
| Peek references | `Shift+F12` |
| Next or previous problem | `F8` or `Shift+F8`, across files |
| Toggle `Problems` | `Mod+Shift+M`, or the status button in the file's tab bar |
| Find a symbol in this file | `@` and a name in the `Mod+K` palette |
| Find a symbol in the worktree | `#` and a name in the `Mod+K` palette |

Hover shows the signature, kind, [match label](#what-it-knows), and doc comment. For a syntax error, it shows the message and `Copy diagnostic`.

- `Count references` counts uses by name. Click the count to open `References`, grouped by file with preview lines. Use `Previous reference` and `Next reference` to navigate.
- When several definitions match, choose by path, line, and label.
- `Outline` in `Files` lists definitions, follows the cursor, and filters by name. Except on phones, breadcrumbs above the editor show the path and enclosing definitions.
- Once the index is ready, completion opens as you type. It ranks local definitions first, then names the file imports or mentions, then other definitions. It also lists words in the file.

### Filter and copy problems

`Problems` opens below the editor or as a sheet on phones. Copy problems as Markdown to paste into an agent chat.

| Control | Action |
| --- | --- |
| Filters | Match message, path, and severity. Choose `Active file`, `Open files`, or `Worktree` |
| `Enter`, `Escape` | Open the selected problem or close the drawer and return to the editor |
| Drag the edge | Resize the drawer. The browser remembers its height |
| Copy button | Copy all visible problems |
| `Mod+C` | Copy the selected problem or the selected file's problems |
| Right-click or long-press on a phone | Copy one problem, its file's problems, all visible problems, or just its message, location, or path |

The header names the worktree and branch and identifies a syntax check without type checking. Each `path:line:column: severity (kind): message` entry includes its source line and a caret under the range.

### Check status and settings

The editor status button opens `Problems` and shows `Indexing`, `Ready`, `Not indexed yet`, `Unsupported`, `Disconnected`, or `Disabled`. The adjacent info button shows disk watch status and [index counts](#how-indexing-works).

| Setting | Scope |
| --- | --- |
| `Code intelligence` and `Automatic completion` in the info panel | This browser. With automatic completion off, press `Ctrl+Space` to open the list |
| `web = false` under `[code_intel]` | Disable code intelligence for every browser |

## For agents

Enable edit feedback and the read-only tool independently in [`[code_intel]`](/docs/configuration/#code-intel).

```toml
[code_intel]
edit_feedback = "syntax"
tool = true
```

| Setting | What the model receives |
| --- | --- |
| `edit_feedback = "syntax"` | `file_write`, `file_edit`, and `file_apply_patch` list new syntax errors, count fixes, and omit pre-existing errors |
| `edit_feedback = "symbols"` | Also lists added (`+`), removed (`-`), and signature-changed (`~`) definitions. An existing index supplies reference counts by name for removed and changed definitions |
| `tool = true` | [`code_intel`](/docs/tools/#code_intel) answers `diagnostics`, `definition`, `hover`, `references`, and `symbols`. Rows carry `exact`, `approximate`, or `name-only` labels |

Use `source_code_context` to find code by description and `source_code_refs` to follow callers across several hops.

The tool card shows a count such as `1 syntax error introduced`. The model sees these details for `syntax`:

```text
Code intel (syntax only, tree-sitter): 1 syntax error introduced
src/main.rs:4: missing `;` | let value = total()
```

For `symbols`, a changed signature looks like this:

```text
Code intel (syntax and definitions from tree-sitter, references matched by name rather than by type): 1 definition changed
Definitions:
~ function total src/lib.rs:12 `fn total(items: &[Item]) -> i32`, 3 references by name
```

Feedback limits:

- Up to 20 edited files of at most 1 MiB each.
- At most 10 errors and 20 definitions.
- Checks never wait for indexing. A timeout omits feedback.

## How indexing works

Caudra builds one index per project or worktree on first use by an editor or agent. Single-file queries can return during the initial scan. Caudra stops an index once no editor or agent has used it for 10 minutes.

The editor builds no index for Caudra's own folders, scratch folders, a folder that holds the temp directory, or a folder it shows only at its top level, such as your home folder. Its status shows `Disabled`, and the info panel says why.

Answers across files wait briefly for the scan, then come from the last finished index. The [editor status](#check-status-and-settings) shows `Indexing` until the scan ends.

- Caudra respects `.gitignore`, watches for changes, and includes agent edits immediately.
- `max_files` defaults to 20,000 per index. Beyond this limit, Caudra indexes part of the project, and the info panel reports incomplete coverage and counts excess files as truncated.
- `Skipped` counts binary, oversized, unsupported, or unparseable files.

## Privacy

Code intelligence runs locally without contacting a service.

- The editor sends open drafts to your `caudra serve`, which keeps them in memory for that browser connection without writing them to disk.
- Agent feedback and `code_intel` read files on disk, never browser drafts. Tool output reaches the model as usual.
