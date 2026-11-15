---
title: "Code intelligence"
description: "Syntax errors, go to definition, references, and completion in the web editor, and opt-in edit feedback and a code_intel tool for agents."
---

Caudra parses your project's source files with the tree-sitter grammars it bundles. It reports syntax errors and matches definitions and references by name. The editor of [`caudra serve`](/docs/serve/) uses it by default. Agents get it only when you turn it on in [`[code_intel]`](/docs/configuration/#code-intel). It runs inside the Caudra process and needs no language server.

## What it knows

Code intelligence works from syntax alone and has no type information.

- **Syntax errors** are missing or unexpected tokens, such as ``missing `;` `` or ``unexpected `}` ``. Every one is labelled **Syntax**. Type errors, lint warnings, and failing builds are out of its reach, so run the build or the tests for those.
- **Definitions and references** are matched by name. A call through a typed receiver, dynamic dispatch, or a macro can resolve to the wrong definition or be missed. Treat a reference count as a lower bound.
- **Signatures and doc comments** come from the definition's source, for hover and the `code_intel` tool.

Each answer says how far to trust it:

| Label | Meaning |
|-------|---------|
| Exact | Read from the syntax, or bound through an import or a qualifier. |
| Approximate | Picked by scope, such as the same file or directory, or the only candidate with that name. Each of several candidates also carries this label. |
| Name-only | Matched by spelling alone, so it may be another symbol with the same name. |

The editor leaves Exact unlabelled in hover and completion, and shows the label in lists of results. Code intelligence covers the languages the [code tools](/docs/tools/#code-intelligence) read. Other files, such as plain text, show **Unsupported**.

## In the web editor (experimental)

The editor of [`caudra serve`](/docs/serve/#files-and-changes-experimental) checks each open file as you type, up to 16 files of at most 4 MiB each and 16 MiB in all. Each worktree has its own index. On a Mac, Mod is Command. Elsewhere it is Ctrl.

| Action | How |
|--------|-----|
| See syntax errors | Wavy underlines in the text and marks in the gutter, from your unsaved draft |
| Show hover at the cursor | `Mod+K` `Mod+I`, or point at a name |
| Go to definition | `F12`, or hold Mod and click the underlined name |
| Peek references | `Shift+F12` |
| Next or previous problem | `F8` or `Shift+F8`, across files |
| Toggle **Problems** | `Mod+Shift+M`, or the status button in the file's tab bar |
| Find a symbol in this file | `@` and a name in the `Mod+K` palette |
| Find a symbol in the worktree | `#` and a name in the `Mod+K` palette |

Hover shows the signature, the kind, the label, and the doc comment. Over a syntax error it shows the message with **Copy diagnostic**. **Count references** counts uses by name, and clicking the count opens them in the **References** panel. When several definitions match, a chooser lists each with its path, line, and label.

Completion opens as you type once the index is ready. It lists definitions from the same file first, then names the file imports or mentions, then the rest, together with the file's words. Turn off **Automatic completion** to open the list only with `Ctrl+Space`.

**Problems** is a drawer below the editor, and a sheet on a phone. Filter it by message, path, and severity, and scope it to the **Active file**, **Open files**, or the **Worktree**. Enter opens the selected problem, and Escape closes the drawer and returns to the editor. Drag its edge to resize it, and this browser remembers the height.

To hand problems to an agent, copy them as Markdown and paste them into a chat. The copy button copies the problems the filters show. Right-click a problem, or long-press it on a phone, to copy that problem, its file's problems, or all shown problems, or only its message, location, or path. `Mod+C` copies the selected problem, or the selected file's problems. Each problem is one `path:line:column: severity (kind): message` line with its source line and a caret under the range. A header names the worktree and branch and says the problems come from a syntax check, not type checking.

The **References** panel groups uses by file with a preview line, and **Previous reference** and **Next reference** step through them.

**Outline**, a section of the **Files** panel, lists the file's definitions, follows the cursor, and filters by name. Breadcrumbs above the editor show the file's path and the definitions around the cursor. Phones have no breadcrumbs.

The status button shows **Indexing**, **Ready**, **Not indexed yet**, **Unsupported**, **Disconnected**, or **Disabled**, and opens **Problems**. The info button beside it shows how many files are indexed, skipped, and truncated, and whether Caudra watches the disk. Its **Code intelligence** and **Automatic completion** switches apply to this browser. `web = false` under `[code_intel]` turns code intelligence off for every browser.

The [TUI workbench](/docs/workbench/) has no code intelligence yet.

## For agents

Agents get code intelligence only in local sessions, and only when you ask for it:

```toml
[code_intel]
edit_feedback = "syntax"
tool = true
```

`edit_feedback` makes `file_write`, `file_edit`, and `file_apply_patch` tell the model about the code they changed. With `syntax`, the result lists the syntax errors the edit introduced and counts those it fixed, and leaves out errors that were already there. The tool card shows the count, such as `1 syntax error introduced`, and the model reads:

```text
Code intel (syntax only, tree-sitter): 1 syntax error introduced
src/main.rs:4: missing `;` | let value = total()
```

With `symbols`, the result also lists the definitions the edit added (`+`), removed (`-`), or whose signature changed (`~`). A removed or changed definition also gets a count of its references by name, when the project's index is already built:

```text
Code intel (syntax and definitions from tree-sitter, references matched by name rather than by type): 1 definition changed
Definitions:
~ function total src/lib.rs:12 `fn total(items: &[Item]) -> i32`, 3 references by name
```

Feedback covers edits of up to 20 files, each 1 MiB or smaller. It shows at most 10 errors and 20 definitions, and it never waits for an index to build. When a check takes too long, the result goes without feedback.

`tool = true` gives the model the read-only [`code_intel`](/docs/tools/#code_intel) tool. It answers `diagnostics`, `definition`, `hover`, `references`, and `symbols`, and labels each row `exact`, `approximate`, or `name-only`. It complements `source_code_context`, which finds code from a description, and `source_code_refs`, which follows callers several hops away.

## How indexing works

Caudra builds one index per project or worktree, the first time the editor or an agent needs it. It reads every source file the project's `.gitignore` rules allow, then watches the disk and reads files again as they change. An agent's edit updates the index at once. Answers about one file come back while the first pass runs. Answers across files wait briefly for it, then come from the last finished index.

`max_files`, 20,000 by default, caps the files in one index. Past it, Caudra indexes part of the project and the editor's info button shows the coverage as incomplete and counts the files left out as truncated. **Skipped** counts files Caudra did not index because they are binary, too large, in a language it does not read, or impossible to parse. A Caudra process keeps up to 8 indexes and drops the idle one used least recently when it needs another.

## Privacy

Code intelligence runs inside the Caudra process on your machine and contacts no service. What it adds to a tool result reaches the model like any other tool output. The web editor sends the drafts of open files to your `caudra serve`, which keeps them in memory for that browser connection and never writes them to disk. Agent feedback and the `code_intel` tool read the files on disk, never a browser's draft.

Sessions in a [remote workspace](/docs/remote-workspaces/) or a [sandbox](/docs/sandboxes/) get neither edit feedback nor the `code_intel` tool.
