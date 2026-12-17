---
title: "Workbench"
description: "File explorer, editor, source control, and search beside the transcript."
---

The workbench lets you browse files, edit, manage changes, and search the project in the terminal while the session runs. You can [send the agent a reference](#sending-a-reference-to-the-agent) to an exact line.

| Task | Key or command |
| --- | --- |
| Open the workbench | `Ctrl+X w` or `/workbench` |
| Return to the transcript | `Esc` or `Ctrl+X w`. With text selected, press `Esc` twice. The first press clears the selection. In [search](#search), `Ctrl+X w` toggles whole words |

## Layout

The sidebar is on the left, tabs and a buffer are on the right, and a status row runs along the bottom.

```
┌─────────────────┬───────────────────────────────┐
│ FILES GIT FIND  │  a.txt ×  ●b.rs ×             │
│  sub/           │  1  one                       │
│  a.txt        M │  2  two                       │
│  b.rs         U │  3  three                     │
├─────────────────┴───────────────────────────────┤
│ a.txt        Ln 3, Col 1  LF  Ctrl+X Enter send │
└─────────────────────────────────────────────────┘
```

| Key | Mouse | Action |
| --- | --- | --- |
| `Tab`, `Shift+Tab` | | Move between sidebar and editor |
| `Ctrl+X 1` | `FILES` | Focus the explorer |
| `Ctrl+X 2` | `GIT` | Focus source control |
| `Ctrl+X 3` | `FIND` | Focus search |
| `Ctrl+X b` | | Hide the sidebar |
| `Ctrl+X -`, `Ctrl+X =` | Drag the divider | Resize the sidebar |

On narrow terminals the editor takes the full width and the sidebar disappears.

## Mouse

The workbench highlights the target under the pointer unless the row is already selected.

| Action | Result |
| --- | --- |
| Click a file in the explorer | Open a [preview tab](#editor). Click again to keep it |
| Click a folder or section header | Expand or collapse it |
| Click a tab | Switch to it |
| Middle-click a tab or click its `×` | Close it |
| Click a key in the status row | Press that key |
| Click a row in search or the `Ctrl+P` picker | Same as `Enter`. Files open in persistent tabs |
| Click in the buffer | Place the cursor. Double-click selects a word and triple-click selects a line |
| Drag in the buffer | Select text. Drag past the top or bottom to scroll and extend the selection |
| Release a selection | Copy it to the system clipboard. You can still use `Ctrl+C`, `Shift+Delete`, or `Backspace` on it |
| Wheel over a pane | Scroll that pane. Hold `Alt` for four times the distance |
| Wheel sideways over the buffer | Pan left or right |

For row and header actions, see [Context menu](#context-menu), [Explorer](#explorer), [Source control](#source-control), and [Search](#search).

### Scrollbars

A pane with more rows than fit uses its last column for a scrollbar. Other panes keep their full width. Set `ui.scrollbar` to `false` to disable scrollbars throughout Caudra.

- Drag the thumb to scroll. Click elsewhere on the track to move the thumb there, then keep dragging. The drag continues when the pointer leaves the column.
- One track row can span hundreds of lines. Hold `Alt` while dragging to move one eighth as far. The editor shows the line under the thumb.
- Scrolling moves the view without moving the cursor. The next arrow key returns the view to the cursor.

### Touch

Touch handling widens the scrollbar target to three columns while the bar stays one column wide. Each wheel event moves one line instead of `ui.mouse_scroll_lines` to keep text under your finger.

| Where Caudra runs | `ui.touch` |
| --- | --- |
| On a phone in Termux | Caudra detects Termux and enables touch automatically |
| On a host you reach over SSH | Set it to `on` in the config on that host. SSH does not pass the Termux variable through |
| In Termux with a Bluetooth mouse | Set it to `off` |

Termux reports finger drags as wheel events. Tap the track to jump because a finger cannot drag the thumb. With touch on, Caudra leaves selection to the terminal's long press.

## Context menu

Open a menu with `Ctrl+X .` at the cursor, right-click anywhere on an explorer row or tab, or click `⋮` on its left. Opening a tab menu leaves the displayed file in place.

| Key or action | Result |
| --- | --- |
| Arrow keys | Move through items |
| `Home`, `End` | Jump to the first or last item |
| `Enter` | Choose the highlighted item |
| `Esc` or click outside | Close without acting on anything underneath |

| Target | Menu items |
| --- | --- |
| Explorer file | `Open`, plus the path actions below. Clicking a folder expands it instead |
| Explorer path | `New File`, `New Folder`, `Copy Path`, `Copy Relative Path`, `Send to Composer`, `Rename`, `Delete`. [Outside the project](#files-outside-the-project), some actions are unavailable |
| Explorer section header | [Add Folder](#folders-of-your-own) |
| Tab | `Close`, `Close Others`, `Close to the Right`, `Close Saved`, `Close All`, `Reveal in Explorer`. Diff tabs omit file actions because they have no backing file |
| Preview or edited tab | `Keep Open` for a preview, `Save` for unsaved edits |

### Create, rename, or delete a path

The explorer creates files and folders inside the selected folder or beside the selected file.

1. Choose `New File`, `New Folder`, or `Rename` in the [context menu](#context-menu).
2. Enter a name in the status row. `Rename` starts with the current name.
3. Press `Enter` to confirm or `Esc` to cancel. For an empty name, a path separator, or a duplicate, the status row explains the error and keeps your input for correction.

`Delete` is permanent. There is no trash.

- Check the path and, for a folder, the count of paths inside it, including ignored ones. Press `D` to delete or `C` to cancel.
- Deletion closes affected tabs. Tabs with unsaved edits stay open with a conflict so you can save the edits elsewhere.

## Explorer

The explorer shows the project tree with vertical lines at each indent to identify parent folders. A chain of single folders shares a row, such as `src/main/java`. Opening that row opens the last folder.

| Key | Action |
| --- | --- |
| `Up`, `Down` | Move through the tree |
| `Right`, `Enter` | Expand a folder or open a file |
| `Left` | Collapse or move to the parent |
| `C` or click `FOLD` | Fold the current section to the top level |
| `Ctrl+X h` | Show dotfiles |
| `Ctrl+P` | Open the fuzzy file picker for the project |
| `F5` | Reload the tree, source control, and the `Ctrl+P` list |

Each path has a [menu](#context-menu) before the indent lines, aligned at every depth. The git mark on the right sets the name's colour.

| Mark | State |
| --- | --- |
| `M` | Modified |
| `A` | Added |
| `D` | Deleted |
| `U` | Untracked |
| `!` | Conflicted |

- Closed folders show the highest-priority mark inside, so conflicts remain visible.
- The explorer also marks files changed on disk while open, including files Caudra wrote. Ignored paths stay visible but dimmed so you can browse build directories.
- In `Ctrl+P`, type part of a path and press `Enter`. Before you type, other open tabs come first, most recent first. `Ctrl+P` then `Enter` returns to the previous file.
- The `Ctrl+P` list also reloads after `Ctrl+X h` and when a file appears or disappears on disk.

### Files outside the project

The folded `CAUDRA` section below the project lets you read and edit Caudra's own files.

| Folder | What it holds |
|--------|---------------|
| `Config` | Your [config directory](/docs/configuration/#directory-layout), with `caudra.toml`, `permissions.toml`, system prompts, and skills |
| `Plans` | The plans written in this project |
| `Memories` | This project's [memory notes](/docs/memory/) |
| `Scratch` | The scratch directory the agent puts temporary files in, which stays the one Caudra started in |

Missing folders appear once they exist. You cannot rename or delete these top-level folders because Caudra sets their locations. Search, `Ctrl+P`, and source control cover only the project.

With multiple sections, the project also gets a header. Each section folds, resizes, and scrolls independently.

| Action | Result |
| --- | --- |
| Click a header or press `Enter` | Toggle the section |
| `Left`, `Right` on a header | Fold or unfold |
| `Up`, `Down` | Cross between the last row and the next header |
| Drag a header | Resize the section above, as in [source control](#source-control) |
| `Ctrl+X ↑`, `Ctrl+X ↓` | Resize the section at the cursor |

The workbench watches these folders for changes to the tree and open tabs. Loaded policy files open in the validating editor used by [Edit source](/docs/permissions/rules/#editing-policy-sources). The current plan and notes open in their [own tabs](#plans-memory-notes-and-prompt-drafts), as with `Ctrl+O` and `/memory`. Other files open normally.

### Folders of your own

Add any local folder to `FOLDERS` below `CAUDRA` in the explorer.

1. Press `Ctrl+X d` in the explorer or choose `Add Folder` from a section header's context menu.
2. Type the path in the status row. Start with `/` or use `~` for home. If the explorer already lists the folder, including in the project or `CAUDRA`, it shows the existing row.

The workbench watches added folders. Inside one, you can create, rename, and delete paths as in the project, and files open as ordinary files. Search, `Ctrl+P`, and source control still cover only the project.

- On the folder itself, `Remove Folder` replaces `Rename` and `Delete`. It removes only the explorer entry, leaving files on disk and tabs open.
- Caudra [remembers](#what-is-remembered) added folders per project and hides missing ones until they return.

## Editor

The editor shows tabs above the buffer and reuses a single preview tab as you browse the explorer.

```mermaid
stateDiagram-v2
  state "Preview" as preview
  state "Kept tab" as kept
  state "Unsaved edits" as edited
  [*] --> preview : click a file
  preview --> preview : click another file
  preview --> kept : click again
  [*] --> kept : Enter
  preview --> edited : type
  kept --> edited : type
  edited --> kept : save
```

A preview has an italic title. Click the file again, press `Enter`, or type in the preview to keep it. The strip scrolls to the active tab and marks hidden ends with `‹` or `›`.

| Key | Action |
| --- | --- |
| `Ctrl+PageUp`, `Ctrl+PageDown` | Cycle tabs |
| `Ctrl+X k` | Close the active tab |
| `Ctrl+S` | Save |
| `Ctrl+X z` | Toggle word wrap per project. Lines break between words, show their number only on the first row, and ignore sideways scrolling |

Binary files, files over 8 MiB, and invalid UTF-8 open read-only. The status row explains why.

### Close unsaved tabs

Closing an edited tab asks what to do with unsaved changes, including during a batch close from the [context menu](#context-menu).

| Key | Choice | Result |
| --- | --- | --- |
| `S` | `Save` | Write and close. A failed save keeps the tab open and shows the reason in the status row |
| `D` | `Don't Save` | Discard edits and close |
| `C` or `Esc` | `Cancel` | Keep the tab open |

You can also use `Left` and `Right` and press `Enter` on a choice. A batch close asks about one unsaved tab at a time and continues after each close. Cancellation or a failed save leaves the remaining tabs open.

### Edit and find text

The editor shares text controls with the composer and picker filters.

| Key | Action |
| --- | --- |
| Type, `Enter`, `Backspace` | Insert text, start a line, or delete backwards |
| `Shift` with a movement key, `Ctrl+A` | Extend a selection or select the buffer |
| `Ctrl+Left`, `Ctrl+Right` | Move by word |
| `Home` | Move to the first nonblank character, then column zero |
| `End` or `Ctrl+E` | Move to line end |
| `Ctrl+Home`, `Ctrl+End` | Move to file start or end |
| `Ctrl+W` or `Ctrl+Backspace` | Delete the selection or previous word |
| `Ctrl+Delete` | Delete the selection or next word |
| `Ctrl+K` | Delete to line end, or join the next line if already there |
| `Super+Left`, `Super+Right`, `Super+Backspace` | With the kitty keyboard protocol, move to line start, move to line end, or delete to line start |
| `Ctrl+C` | Copy to the system clipboard |
| `Shift+Delete` or `Ctrl+X x` | Cut to the system clipboard. With no selection, leave the text intact |
| `Ctrl+V` | Paste what the workbench last copied or cut. A terminal paste inserts at the cursor |
| `Ctrl+Z` | Undo, including a run of typing in one press |
| `Ctrl+Y` or `Ctrl+Shift+Z` | Redo |
| `Ctrl+F` | Open find in file |
| `Enter` or `Down`, `Shift+Enter` or `Up` | Next or previous match in the find bar |
| `Esc` | Close the find bar and return to the buffer |
| `F3`, `Shift+F3` | Next or previous match even with the bar closed |
| `Ctrl+G` | Go to a line number |

`Ctrl+X` stays the leader even with a selection, so other chords still work. Use `Ctrl+X x` if the terminal takes `Shift+Delete`.

### View images

Supported local images open as pictures, each with its own view while the tab stays open. See [Images](/docs/markdown/#images) for rendering modes and character graphics limits.

| Control | Action |
| --- | --- |
| `+`, `-` | Zoom in or out |
| Wheel | Zoom around the pointer |
| `0`, `1` | Fit or show actual size |
| Arrow keys or drag | Pan |
| `s` | Switch between smooth and nearest-neighbour sampling |

### When the agent writes the same file

The open workbench watches the project and protects unsaved edits when a file changes on disk.

```mermaid
flowchart TD
  A[File changes] --> B{Unsaved edits?}
  B -->|No| C[Reload at cursor]
  B -->|Yes| D[Conflict]
  D -->|Ctrl+S| E[Refuse stale save]
  D -->|Ctrl+R| F[Discard edits and reload]
```

- A clean tab reloads in place without moving the cursor. A conflict keeps your edits and appears in the status row. `Ctrl+S` cannot overwrite the other writer's changes.
- Before `Ctrl+R`, copy any edits you want to keep. Reloading replaces the buffer with the file on disk.
- After a build or `git checkout`, the panes refresh when writes finish.
- Agent tool writes outside the project, such as to the [plan](#plans-memory-notes-and-prompt-drafts), follow the same reload rules.
- Closing the workbench stops the watch. Reopening checks every tab for changes. Opening a file already in a tab also checks it.
- If a remote watch fails to start, the status row reports unavailable live updates. You can still browse and refresh manually. Retries are limited and stop on close. A successful connection refreshes the listing to include earlier changes.

## Rendered Markdown

The workbench renders `.md` files, `.markdown` files, and the [prompt draft](#plans-memory-notes-and-prompt-drafts) like the transcript, hiding syntax for headings, lists, tables, and code blocks.

| Action | Result |
| --- | --- |
| `Ctrl+X v`, or `Show Rendered` or `Show Source` in the [tab menu](#context-menu) | Switch views at the same document position. The source cursor stays put. Outside the workbench the key switches transcript views |
| Arrow keys, `PageUp`, `PageDown`, `Home`, `End`, wheel, or scrollbar | Scroll |
| Type, `Shift+Delete`, or `Ctrl+X x` | Show a read-only notice. Cutting would delete hidden source |
| Drag, double-click a word, or triple-click a drawn row | Select and copy the underlying [Markdown source](/docs/markdown/#copying) on release, as in the transcript |
| `Ctrl+C` | Copy again. After `Ctrl+A`, copy the exact tab text, including unsaved edits and original line endings |
| `Esc` | Clear the selection |
| `Ctrl+X Enter` on a file | Send a mention without a line number because the rendered view has no cursor |

Reloads, theme changes, and resizes update the view immediately.

## Source control

`Ctrl+X 2` shows the current branch above three stacked sections in the sidebar.

```
┌─────────────────┐
│ FILES GIT FIND  │
│ ▾ STAGED CHANGES│
│   a.txt       M │
│ ▾ CHANGES     3 │
│   src/          │
│     one.rs    M │
│     two.rs    U │
│ ▾ GRAPH         │
│ ◆   ▸ 4f2a1c fix│
│ ◉─╮ ▸ 91be07 me…│
│ │ ● ▸ 0cd334 wip│
│ ●─╯ ▸ 5e1d2a in…│
└─────────────────┘
```

Outside a repository, including in a remote directory, the pane shows `Not a Git repository`. Browsing and editing still work. Inaccessible or damaged repositories report errors.

| Control | Action |
| --- | --- |
| Click a header | Fold or unfold its section. Headers show a chevron, title, and row count. Empty sections appear folded |
| `Left`, `Right` | Fold or unfold a folder, commit, or section |
| Drag a header | Resize the section above it |
| `Ctrl+X ↑`, `Ctrl+X ↓` | Resize the current section |
| `T` or click `TREE` or `FLAT` at the header's right | Switch all sections between nested folders and flat full paths. Single-child folders share a row, such as `src/main/rust` |

The bottom open section takes the remaining space when the terminal resizes. Other borders stay where you set them.

Only fetch, pull, and push require `git`. To commit or manage branches, use the terminal or ask the agent.

### Stage and discard changes

In `CHANGES` and `STAGED CHANGES`, hover over a row to see actions beside the git letter. The button under the pointer lights up.

| Key | Mouse | Action |
| --- | --- | --- |
| `Space` | `+` in `CHANGES`, `-` in `STAGED CHANGES` | Stage or unstage a file, folder, or every path under a header |
| `Enter` | Click a change | Open its diff in a persistent tab, or toggle a folder or section |
| `D` | | Open the diff |
| `O` | `↗` | Open the working file and reveal it in the explorer with parent folders open. `O` also works under a commit. The status row reports missing paths |
| `X` | `↺` | Discard unstaged changes after confirmation |

Discarding destroys changes. Check the scope before confirming.

- For one file, check the status row and press the key or click the button again. Clicking elsewhere cancels.
- For a folder or section, check the file count in the confirmation dialog.
- A rename appears under the new path as `new ← old` with `R`, including in commits. Stage, unstage, and discard affect both paths. The diff reads the old side from the old path.

### Read the commit graph

`GRAPH` shows one lane per line of history, by default for `HEAD` and its upstream.

| Mark | Meaning |
| --- | --- |
| `◆`, `◉`, `●` | `HEAD`, a merge, or another commit |
| `↑ Outgoing changes` above `HEAD` | Local commits missing upstream. The range runs from the split to `HEAD` |
| `↓ Incoming changes` above the split | Upstream commits missing locally. The row names the upstream and covers the split to its tip |
| `[main]`, `[v1.0]`, `+2` after a subject | Branches and tags pointing to the commit, with a count of hidden names |
| `¶` | The message continues beyond the subject |

- Lane colours stay fixed for the checked-out branch, upstream, and shared history below the split. Other lines cycle through five more colours.
- Lanes occupy at most a third of a row. The last visible lane combines overflow into `…` or shows the commit mark for a hidden lane.
- Scrolling or moving the cursor near the end loads another page of 200 commits.

| Key or action | Result |
| --- | --- |
| `Enter` on incoming or outgoing changes | List changed paths. Press `Enter` on a path for its diff across that range |
| `Enter` on a commit | Toggle its changed paths with git marks. The listing reports when it stops at 100 paths |
| `Enter` on a commit path | Open its diff against the first parent |
| `D` on a commit | Open the full message in a read-only tab |
| Click a closed commit | List paths and open the message together |
| Click an open commit | Collapse it without changing the current tab |
| `/` | Search loaded subjects and messages, authors, or hash prefixes of at least four characters. Jump to the first match |
| `N`, `Shift+N` | Find the next or previous match, reading up to 10 more pages. The header shows a position such as `2 of 5` or `no match` |

Any number of commits can stay open. Each remembers its own folded folders. The message, commit diff, and working tree diff for the same path use separate tabs.

The message tab includes the hash, branches, tags, author, date, parents, original message, and affected paths. Long lines stay intact to preserve code fences and tables. Use `Ctrl+X z` to wrap, `Ctrl+F` to search, and `Ctrl+C` to copy.

### Choose history and sync branches

The `GRAPH` header names the selected history and shows controls on hover. Right-click the pane or press `Ctrl+X .` for the action menu.

| Key | Button | Action |
| --- | --- | --- |
| `B` | `⎇` | Choose `Auto` for `HEAD` and upstream, `All` for every branch, or one branch |
| `F` | `⇣` | Fetch |
| `P` | `↓` | Pull by fast-forward only |
| `Shift+P` | `↑` | Push, publishing the branch if it has no upstream |
| `Shift+F` | | Fetch 100 older commits when the graph ends with `history is shallow: older commits were not cloned` |

Git runs one background operation at a time. The header names the operation. On completion the graph refreshes and the status row shows the last line from git or the failure reason.

### Review diffs and change hunks

Read-only diff tabs start with a line diff and switch to a syntax diff when ready. The status row shows `Computing syntax diff…` while you wait.

| Condition | Result |
| --- | --- |
| Either side exceeds 1 MiB, lines are very long, the file is minified, or comparison takes too long | Keep the line diff and show a reason such as `Line diff because the change is too large` |
| Too many pending syntax diffs | Keep the line diff with `Line diff because other diffs were still being worked out` |
| No grammar | Keep the line diff without a note |
| `.excalidraw` or `.xlsx` | Show `Summarizing the changes…`, then the summary the agent reads through `drawing.diff` or `sheet.diff`. `Ctrl+X v` switches between summary and line diff. The status row names the other view |

For drawings and workbooks, hunk keys work only in the line diff.

| Key | Hunk under the caret |
| --- | --- |
| `S` | Stage a working tree change |
| `X`, then `D` to confirm | Discard a working tree change |
| `U` | Unstage a staged change |

After a change, the tab refreshes with the caret on the replacement hunk. If the file changed since the diff loaded, Caudra refuses the action and refreshes the diff.

### Resolve merge conflicts

A file marked `!` opens at the first conflict in a merge tab. Caudra merges one-sided changes automatically. Each conflict shows `Current` from `HEAD`, `Incoming` from the commit being merged, and the proposed `Result`. Headers include available branch names.

| Key | Action |
| --- | --- |
| `C`, `I` | Accept `Current` or `Incoming`. Accept both in key order or repeat a key to remove that side |
| `B` | Accept both, `Current` first. Press again to clear the choice |
| `N`, `Shift+N` | Next or previous conflict |
| `M` | Write and stage `Result`, then close the tab. Choose a side for every text conflict first |

- For non-text files or a deletion on one side, `M` offers `Keep Current`, `Keep Incoming`, and `Delete File`.
- If the conflict changed on disk, the tab reloads and tells you. If no markers remain, it warns that resolving here replaces the file.

## Search

`Ctrl+X 3` searches file contents across the project. Narrow the paths with comma-separated globs.

| Key | Toggle | Action |
| --- | --- | --- |
| `Ctrl+X i` | | Switch between query and glob fields |
| `Ctrl+X c` | `Aa` | Match case |
| `Ctrl+X w` | `ab` | Match whole words |
| `Ctrl+X r` | `.*` | Use a regular expression |

1. Press `Enter` to search. Editing the query or changing a toggle makes the next `Enter` search again.
2. With current results, press `Enter` on a file heading to open the top of the file or on a match to open its line.

Search respects `.gitignore` and skips `.git`, binaries, and oversized files. Results stream into the pane, which reports when it stops at 5,000 matches.

## Sending a reference to the agent

`Ctrl+X Enter` adds a [mention](/docs/context/) to the composer and closes the workbench so you can finish the prompt. For an unopened path, choose `Send to Composer` in its [context menu](#context-menu).

| Source | Example |
| --- | --- |
| Explorer or source control | `@path/to/file` |
| Search match or editor cursor | `@path/to/file:L42` |
| Editor selection | `@path/to/file:L10-L20` |

When you send the prompt, Caudra reads the named lines into the request, saving the agent a `file_read` call.

## Plans, memory notes, and prompt drafts

The workbench opens Caudra's own text in named tabs with details in the status row.

| Tab | Status | Open |
| --- | --- | --- |
| `Plan` | `Plan · <file>` | `Ctrl+O` or `Ctrl+X o` in Plan or Build mode, or `Ctrl+O` on the plan form |
| Note name | `Memory · <note>` | `Enter` in the [`/memory` inspector](/docs/memory/#the-inspector) or click a note in `memory` output in the transcript |
| `Prompt` | `Prompt · <chat>` | `Ctrl+X e` in the composer opens the draft with folded pastes expanded |

Plans and notes live in the state directory under [files outside the project](#files-outside-the-project) in the explorer. Agent writes follow the [reload rules](#when-the-agent-writes-the-same-file).

- The status bar reports if the agent has yet to write a plan. The plan form stays behind the workbench and gives it every key.
- `Ctrl+S` saves the plan. `Implement` reads from disk, so unsaved edits bring the tab back with a request to save first.
- Each chat has a draft in memory. `Ctrl+S` returns it to its original composer and keeps the workbench open. `Ctrl+X Enter` returns it and closes the workbench so you can send it.
- Saving with another chat in front shows a reminder and keeps edits until you switch back.
- Leaving drops saved draft tabs. The next `Ctrl+X e` reads the composer again unless the tab has unsaved edits, which reopen intact.

## What is remembered

Caudra restores the workbench layout once per run for each project directory. Separate clones of one repository keep separate layouts.

| Restored | Exceptions |
| --- | --- |
| Open tabs and active tab | Deleted files, prompt drafts, and diffs are skipped. Restored plan tabs use the file name |
| Sidebar view and width, hidden file visibility, [added folders](#folders-of-your-own), word wrap, section sizes and folds in explorer and source control | None |

## Limits

The workbench supports editing alongside the agent. Use your own editor for language servers, completion, split panes, modal editing, or search and replace. Edit [rendered Markdown](#rendered-markdown) in source view. For partial staging, use [hunk keys](#review-diffs-and-change-hunks).

## Keys

The [keybindings reference](/docs/keybindings/) lists every binding under `Workbench`, `Workbench Explorer`, `Workbench Editor`, `Workbench Source Control`, and `Workbench Search`. See [Text Fields](/docs/keybindings/#text-fields) for shared editing keys.
