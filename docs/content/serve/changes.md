---
title: "Source control"
description: "See a worktree's changes, commit, browse history, read diffs, resolve conflicts, and compare branches."
---

Use `Changes` to review and update a Git worktree. To browse and edit files, open [Files](/docs/serve/files/).

## Changes

`Changes` groups files by folder under `Merge Changes`, `Staged Changes`, and `Changes`. Choose `View as List` in `More Actions` for full paths. This browser remembers the view. With [GitHub connected](/docs/integrations/), the panel shows the branch's pull request and the repository's pull requests.

Untracked files sit among the changes, marked `U`. Point at a file to open, discard, or stage it, or right-click it for the same actions and `Copy Path`. Group headers stage, unstage, or discard the whole group. Discard asks first and cannot be undone. The list takes one `Tab` stop.

| Key | Action |
| --- | --- |
| Arrow keys, `Home`, `End` | Move among group headers, folders, and files. `Right` expands a group or folder. `Left` folds it or moves from file to folder. |
| `Enter` | Open the file's [diff](#diffs). |
| `Alt+Enter` | `Open File` opens an editor tab and expands parent folders to select the file in `Files`. Unavailable for deleted files. |
| `Space` | Stage or unstage a file, folder, or group. Staging uses saved contents. |
| `Delete` or `Backspace` | Confirm discarding an unstaged change. This permanently deletes untracked files (`U`) and restores tracked files to staged contents. |

A rename (`R`) appears once under the new path as `new ← old`. The diff shows the old path's contents on the old side. Staging, unstaging, and discarding cover both paths.

### Commit changes

Press `Mod+Enter` in the commit box or use the button beside it. The adjacent menu offers both commit modes and an `(Amend)` variant of each.

| Control | Result |
| --- | --- |
| `Commit` | Commit staged files. |
| `Commit Tracked` | Default when nothing is staged. Commit all tracked changes like `git commit -a`, excluding untracked files. |
| `Commit & Push` | Commit and push. |
| `Undo Last Commit` | Return changes to `Staged Changes` and the message to the commit box. Caudra warns if the upstream already has the commit. |

Git hooks and signing settings apply. A rejected commit retains the message and shows command output. Git operations run one at a time in each worktree, whether the panel or the graph tab starts them, and both show the one running. A finished one offers its output in a notification.

### Switch and sync branches

Select the branch name to switch or create branches. `Create new branch from…` asks for a local branch, remote branch, or tag as the starting point. Checking out a remote branch creates a local tracking branch.

What the sync button does depends on the branch's upstream. When the two differ, the button shows the commits to pull and push.

```mermaid
flowchart TD
  Sync{Upstream?} -->|none| Publish[Publish branch]
  Sync -->|matches| Fetch[Fetch]
  Sync -->|differs| Diverged{Diverged?}
  Diverged -->|yes| Rebase[Pull and rebase unpushed commits]
  Diverged -->|no| Pull[Pull]
  Rebase --> Push[Push]
  Pull --> Push
```

| `More Actions` | Behavior |
| --- | --- |
| `Pull`, `Pull (Rebase)` | Fast-forward only or pull with rebase |
| `Push`, `Force Push` | Push normally or confirm `git push --force-with-lease`. Git refuses a force push if the remote has unfetched commits. |
| `Fetch`, `Fetch All Remotes` | Fetch updates. With multiple remotes, you can also fetch each separately. |
| Stash commands | Apply, pop, or drop the latest stash or one from the list. |

## Commit graph

`Graph` below the changes shows one line per branch, initially the checked-out branch and its upstream. Scroll for older commits. Repository changes refresh the graph.

Drag the divider to resize `Changes` and `Graph` or select a title to collapse it. This browser remembers sizes and each worktree's filter.

| Control | Action |
| --- | --- |
| Filter | Choose `Local Branches`, `Local + Upstreams`, `All Branches`, or one `Branch`. Type in the submenu and press `Enter` for the first match. Under `All Branches`, use `Remotes` to hide a remote's branches. |
| `Incoming Changes`, `Outgoing Changes` | When branches differ, list changes since they split up to the upstream tip or `HEAD`, respectively. Select a file for its diff over that range. |
| `Sync` in the header | Choose `Fetch` (shows last fetch), `Pull`, `Push`, or `Refresh`. Multiple remotes add `Fetch All Remotes` and individual fetches. The icon pulses during the operation. |
| `Fetch More`, `Fetch All` | In a shallow clone, fetch 100 more commits or the rest of the history. Lines end in a dashed stub at the clone's edge, and a note after the last commit says `History is shallow: older commits were not cloned`. |

### Inspect commits and files

Hover over a commit in `Graph` for message, author, date, and changed lines. Use `View Commit`, click the short hash, or double-click the commit to open a [commit tab](#commit-tabs).

- Right-click to open the commit, copy its ID, message, or a tag, visit the code host, check out, create a branch or tag, or cherry-pick.
- Select a commit to list files by folder. `View as List` in the header shows full paths here and in the graph tab. Select a file to see its change.
- Hover for `Open File` to select and open the working tree version in `Files`, if present. Right-click for `Open File at` followed by the short hash to read the committed file without editing.

### Session marks and commit credit

`Graph` marks active sessions after worktree branch labels using session list colors for working, waiting for approval or input, failed, and done.

- Point at a mark for the session's title, and click it to open the session in a new tab. When several sessions work on a commit's branches, their marks pile up, with a count such as `+2` past the third. Point at the pile or click it to spread it out.
- `Active sessions` in commit tabs and graph details lists these sessions. The branch row above the commit box shows this worktree's session activity.
- For a commit made by a session's shell command, click the icon after pull requests or the `Session` row in details to open that session. Credit stays on this machine, outside the commit. The `Commit` button gives no credit.
- Rebasing, amending, and cherry-picking preserve the original credit. Git versions before 2.54 miss commits in other repositories.

### Branch and tag badges

A commit shows its first branch or tag beside the message. Hover or click a stack such as `+2` to reveal all badges. Each branch keeps its color.

| Mark | Meaning |
| --- | --- |
| Dashed line and hollow dot | Only remote branches reach this commit. |
| Cloud | A branch and its upstream share one commit and badge. Otherwise `↑` and `↓` count commits ahead and behind. |
| Muted check mark | All branch commits are in the default branch. The tooltip reads, for example, `Merged into main`. The last commit of a merged request also counts, including squash and rebase merges. |
| No check | The tooltip counts commits missing from the default branch or reports no common history. Widely separated branches can lack marks or counts against the default or upstream. |
| `#123` | With a [connected host](/docs/integrations/), open the pull or merge request ending at that commit in a tab. |

For the default branch, Caudra looks for remote `HEAD` on the checked-out branch's tracked remote, then the default remote. Next it tries `init.defaultBranch`, then `main` or `master`.

Click an expanded badge for its menu. Right-click a lone badge or stack for all refs on the commit.

- Copy a name, check out a ref, or branch from it. Checking out a tag detaches `HEAD`.
- For a remote branch, fetch its remote or confirm deletion there. If an existing tracking branch is behind, `Fast-forward and Switch` updates it first. `Switch Only` leaves it unchanged.
- `Delete Branch` and `Delete Tag` ask first. You cannot delete the checked-out branch. A branch with commits on no other branch or upstream requires a second confirmation for forced deletion.

### Graph tab

The graph tab shows a worktree's graph in a [center tab](/docs/serve/web-ui/#center-tabs). Each worktree has one graph tab, so opening the graph again brings that tab to the front.

| To open it | Use |
| --- | --- |
| From the panel | `Open Graph` in the graph header or `More Actions` |
| At a commit | `Show in Graph` in a commit menu |
| From the sidebar | `Graph` under the projects, as [Layout](/docs/serve/web-ui/#layout) describes. For a project with several checkouts, or `All projects`, it asks which checkout first |

The toolbar offers the panel's filter and `Sync` menu, `Toggle Details`, and the current branch, which selects the commit `HEAD` points at (`Go to Current History Item`). A wide tab also says when the repository last fetched.

The list keeps its place while you read. Scrolled away from the newest commit, it holds its rows still when commits arrive or you switch tabs and come back, and `Jump to latest` counts the new commits, such as `Jump to latest · 2 new`. Select it to go back to the newest commit. At the newest commit, the list shows new commits as they arrive.

Drag column edges to resize or right-click the header to show or hide columns. The browser remembers both. Narrow tabs keep the graph and at least 240 pixels for the message, dropping author, date, and hash as needed.

| Key or gesture | Action |
| --- | --- |
| `Mod+F` or search box | Search messages, authors, or hashes. `Match Case` narrows results. The first match is selected with a position counter. With no loaded match, search checks up to 20 more pages. |
| `Enter`, `Shift+Enter` in search | Next or previous match |
| Arrow keys, `Page Up`, `Page Down`, `Home`, `End` in the list | Move the selection |
| Double-click a commit | Open a replaceable preview and keep focus in the list. |
| `Enter` in the list | Open a persistent commit tab. |
| Right-click a commit | Open the same commit menu as in the panel. |
| `Mod+C`, `Mod+Shift+C` | Copy the full hash when no text is selected, or copy the message. |
| `Escape` | Clear search in the box or selection in the list. |

### Graph details

Select a commit in the graph tab to show details beside the list, or below it in a narrow tab. Drag the divider to resize. This browser remembers the size.

- The header identifies the commit, author, age, short hash, and refs. `Commit actions` opens the host page, copies the ID, or selects a parent.
- Scroll through the linked message, `Details`, and changed files with file counts in view. Select a parent to visit it. Missing parents show plain hashes marked `(not in this shallow clone)`.
- Select a file for its diff or double-click to keep it open. `View as List` shows full paths. `View Commit` at the bottom opens the commit tab.
- For `Incoming Changes` or `Outgoing Changes`, `Open All Changes` opens the first listed diff. Use `Next changed file` for the rest.

### Commit tabs

A commit tab shows one commit: its message, author, date, hash, parents, refs, and line counts, then the diff of every changed file. `Open Changes` in a commit's menu opens one too. The tab returns with the layout on reload.

| Control | Action |
| --- | --- |
| `Commit actions` | Open the host page, copy the ID, or open a parent in its own tab. |
| `Older Commit` or `Right` | Replace this commit with the next one down the graph list. On touch screens drag left. |
| `Newer Commit` or `Left` | Move up one commit. On touch screens drag right. |
| File header | Fold its diff or use `Open File` or `Open Changes`. Diffs appear as you scroll near them. |

During a drag, the next header and files slide into view. Flick or release past about one third of the width to switch. Release earlier to return.

While a commit tab is in front, `Graph` in the panel highlights its commit, lists the commit's files, and scrolls to it. When you step to another commit, the graph folds away the files it listed for the last one, unless you opened them yourself.

### Open a commit on its host

Choose `Open on` followed by the host name in a commit menu or `Commit actions` in graph details or a commit tab. Caudra uses the tracked remote's URL, then `origin`, then the sole remote. Local remotes have no host page.

| Host name contains | Commit path |
| --- | --- |
| `gitlab` | `/-/commit/<id>` |
| `bitbucket` | `/commits/<id>` |
| Anything else | `/commit/<id>` |

## Diffs

Select a changed file for a preview diff or double-click to keep its tab open. Below 1024 pixels wide each panel fills the screen and opening a file or diff shows center tabs. File rows and workbench actions have touch targets of at least 44 pixels.

| Control | Action |
| --- | --- |
| `Stage`, `Unstage` | Move the file between groups. |
| `Open file` | Open an editor tab. |
| `Previous changed file`, `Next changed file` | Show the adjacent file's diff in this tab. |
| `Alt+F5`, `Shift+Alt+F5` or toolbar arrows | Go to the next or previous change. |
| `Split` | Show both sides on screens at least 768 pixels wide. This browser remembers the choice across diffs. Diffs narrower than 720 pixels stay unified. |
| `Text`, `Rendered` for Markdown and HTML | `Rendered` shows the file before and after side by side, and the two sides scroll together. The working tree side shows your unsaved edits. Below 768 pixels wide, `Before` and `After` switch between the sides. A side where the file does not exist says `No file on this side.` This browser remembers the choice. |

Each hunk header names the kind of change and enclosing definition. Diffs mark only the words that changed. A diff that takes more than a moment shows `Computing diff…` until it arrives. When Caudra compares a file line by line, because the file is too large or the comparison took too long, the bar says why.

- Select `Moved from L7` or `Moved to L1` to jump between new and old locations.
- Indentation-only edits show marked whitespace in one row. Runs of four or more reformatted lines or unchanged lines between hunks fold into rows such as `6 lines reformatted`. Select to expand.

### Edit and stage hunks

The new side of a working tree diff shares the file tab's draft. `Mod+S` saves it. `Updating diff` appears while the view catches up. Staged and commit diffs are read-only.

Each hunk header of a working tree diff has `Stage` and `Revert`, and each hunk header of a staged diff has `Unstage`. The shortcuts act on the hunk that holds the cursor. Save or undo your edits to the file before you use a hunk action. If the file changed since the diff was read, the server refuses the action and the diff reloads.

| Action | Shortcut | Result |
| --- | --- | --- |
| `Stage` | `Mod+K` `Mod+Alt+S` | Stage the working tree hunk. |
| `Unstage` | `Mod+K` `Mod+Alt+U` | Restore `HEAD` lines in the staged version. |
| `Revert` | `Mod+K` `Mod+R` | Restore staged lines to the file. A notification offers `Undo`. A revert that would empty the file asks first and cannot be undone. |

### Visual and binary diffs

Images, `.excalidraw` drawings, and `.xlsx` workbooks open on `Visual`, which draws the change. This browser remembers your last view for each kind of file. Changes and commits in source control, branch and revision comparisons, and pull request reviews show these files the same way.

Binary diffs show addition, deletion, or modification, file type, and both sizes and short hashes. Files marked `binary` or `-diff` in `.gitattributes` count as binary even for text. Caudra never runs `textconv` drivers.

| View | Contents |
| --- | --- |
| `Visual` | A file-specific comparison. Audio and video appear side by side. |
| `Source` | Text diff for SVG, drawings, and other text. Binary sides use `Text` decoding when readable in full, up to 8 MiB each. |
| `Text` | Both sides in the selected encoding. `Text` and `Source` allow 100,000 lines per side and 30 seconds. The diff explains exceeded limits. |
| `Hex` | Inspect either side's bytes even when another view fails. `Jump to first difference` goes to the first changed byte. |

### Image diffs

Before `Visual` draws an image, it reads the size the image declares: from the header of a PNG, JPEG, GIF, WebP, BMP, ICO, or AVIF, and from the `width`, `height`, or `viewBox` of an SVG.

Each side can have up to 33,554,432 pixels (8192 × 4096). Past that, the diff names the side and its size. When it cannot read the size, it says so. Either way it draws neither side, and `Hex` still shows the bytes.

| View | What it shows |
| --- | --- |
| `Highlight` | Default for equal sizes. Outlines the largest 500 changed regions, counts all regions, and reports the share of pixels changed. |
| `2-up` | Default for different sizes. Shows both images side by side. |
| `Swipe`, `Onion skin` | Use a slider to reveal or fade the new image over the old one. |
| `Difference` | Marks changed pixels. |

For different sizes, `Highlight` and `Difference` offer `Top left` corner alignment or `Scale to fit` to fit the old image inside the new one. They compare up to 16,777,216 pixels (4096 × 4096) in each side and in the frame that lines them up. Past that, or when the browser cannot compare the pixels, the diff says why and offers the other views.

### PDF diffs

PDF diffs pair pages by text with `Before` on the left and `After` on the right. The server compares both files under [PDF limits](/docs/code/#pdf) without storing them.

- A page on one side only sits beside a gap that says `Page added` or `Page removed`. An added page has a green outline, and a removed one a dashed red outline. Amber boxes mark the areas of a changed page that look different, on both sides.
- The summary counts changed, added, and removed pages. The list under it names each changed page, the share of the page that changed, and up to 20 of its word changes. Select an entry to scroll to its pages.
- Each side can be up to 64 MiB and 200 pages. A PDF that needs a password shows why it cannot be compared. `Hex` still shows the bytes.

### Drawing diffs

`Changes` shows the new drawing with removed elements faded red, additions outlined green, and changes boxed amber. Select a listed text, color, or position change to zoom to it.

Both sides share a scale for `2-up`, `Swipe`, and `Onion skin`. If a side exceeds drawing limits, it explains why. The list, `Source`, and `Hex` remain available.

### Workbook diffs

A workbook's diff shows one sheet at a time. Each sheet's tab counts its changes and says whether the sheet was added, removed, or renamed. The grid marks added, removed, and changed cells. Point at or focus a changed cell to see what was typed in it and what it showed, before and after.

| Control | Result |
| --- | --- |
| `Both` | Mark all changed cells. |
| `Formulas` | Mark changes to typed contents only. |
| `Values` | Mark changes to computed values, including totals affected by other cells. |
| `Changes only` | Replace the grid with a list. Select a change to return to its cell. |
| `Later rows`, `Earlier rows`, `Later columns`, `Earlier columns` | Move through the rest of the sheet. The grid shows 200 rows and 50 columns at a time. |

- Green bands mark inserted rows and columns, and struck-through red bands mark deleted ones. A line above the grid counts them. Inserting a row marks only that row, never every row below it. A row or column that moved shows its old and new number, such as `1→2`.
- Empty rows and columns count too, so inserting blank rows or moving a value down shows the rows inserted. A run of empty rows or columns shows as one band, such as `2–40`.
- A sheet whose used rows times used columns pass one million compares each cell with the one at the same address, and the diff says so.
- `Values` compares the type and exact value a cell computes, not the digits its number format shows. A result that moves past the digits shown counts as a changed value, and so does text such as `TRUE` in place of the logical value it reads as. When the shown text stays the same, the diff shows every digit, or the type of each side.
- A new number format alone counts as a formatting change. A line above the grid counts the cells whose formatting alone changed.
- The server stores neither side. `Visual` compares workbooks of up to 200,000 filled cells each and stops after 60 seconds. Past either limit, or when the viewer cannot open a side, the diff says why, and `Hex` still shows the bytes.

### Drawing and workbook summaries

`Summary` counts changes and lists one per element or cell up to 200 lines and 8 KiB. File text appears in quotes with instructions to treat it as data. The agent sees the same text through `drawing.diff` and `sheet.diff`.

Use `Copy summary` or `Add to` with a [session title](/docs/serve/composer/#add-to-a-session) to add a block naming the file. Workbook summaries follow viewer limits. Retry when `Summary` reports too many workbook conversions.

## Merge conflicts

Select a file under `Merge Changes` or use `Open in Merge Editor` in its file or tab menu. `Incoming` and `Current` show branch or commit names side by side above the editable `Result`. This browser remembers pane sizes.

1. Review `Result`. Nonconflicting changes start merged and hand-resolved files retain their contents. `Show Base` adds the common ancestor.
2. Choose a resolution above each conflict or edit by hand. The toolbar counts remaining conflicts. Use `Alt+F5` and `Shift+Alt+F5` to move forward and back.
3. Choose `Complete Merge` to write and stage the result and close the tab. Confirm first if conflicts remain.

| Choice | Effect |
| --- | --- |
| `Accept Incoming`, `Accept Current` | Take that side. |
| `Accept Both` | Put the side where you choose it first. |
| `Accept Combination` | Combine edits when the sides changed different lines of one conflict. |
| `Reset to Base`, `Reset Result` | Clear one choice or reset the result. `Result` distinguishes unresolved, accepted, and hand-edited conflicts. |
| `Keep Current`, `Keep Incoming`, `Delete File` | Alternatives when one side deleted the file or the file is not text. |

In any file tab, tinted blocks run from `<<<<<<<` to `>>>>>>>` with an optional `|||||||` base. `Accept Current`, `Accept Incoming`, and `Accept Both` each take one undo step. For merge conflicts, `Compare` opens the merge editor there. The lower bar counts conflicts and offers `Previous` and `Next`.

## Compare

A compare tab shows changes between revisions, the working tree, or folders. Whole revisions include commits, changed files, and a check for merging the head into the base, as on GitHub. Folder comparisons list only changed files. The tab's title reads `main...feature`, or `main..feature` for a direct compare.

| Start from | Command |
| --- | --- |
| `Changes` under `More Actions` or command palette | `Compare Branches…` or `Compare branches…` compares the checked-out branch with its upstream or, without one, the default branch. |
| Graph branch or tag menu | `Compare with Current Branch` or `Compare with…` to choose a base |
| Graph commit menu | `Compare with HEAD` or `Compare with Working Tree` for direct comparisons. Commit tab headers also offer the latter. |
| `Incoming Changes` or `Outgoing Changes` menu | `Open Comparison` compares the branch with its upstream. |

### Pick revisions and review changes

Use `base` and `head` in the compare header to choose the working tree, `HEAD`, a local or remote branch, or a tag. Type to filter or enter a commit hash or revision. Either side can specify a folder.

| Control | Result |
| --- | --- |
| `Swap Sides`, `Refresh` | Exchange sides or reread both. The header counts commits ahead and behind. |
| `Since merge base` (`main...feature`) | Like `git diff main...feature`, show head changes since the split. Requires a whole base revision and a whole head revision or working tree. When the sides share no history, it lists no files and offers `Switch to Direct`. |
| `Direct` (`main..feature`) | Compare the sides as they are. |
| `Commits` | List up to 250 commits unique to the head, newest first. Select one to open its tab. |
| `Files changed` | Scroll through stacked read-only diffs. `Open Changes` opens one separately with `Next changed file` for the rest. |

### Merge from a comparison

Between two whole revisions, a banner says how merging the head into the base would go: able to merge, a fast-forward, already up to date, no common history, or the number of conflicting files. When the head is the working tree, the banner asks you to commit your changes to check mergeability.

| Checked out | Banner button |
| --- | --- |
| The base | `Merge` merges the head into it, as a fast-forward when it can, else with a merge commit. Its menu has `Create Merge Commit`, `Fast-forward Only`, and `Squash`, which stages the head's changes as one change and commits nothing. |
| The head | A button such as `Update feature from main` merges the base into the head. |
| Neither, with a local base branch | `Switch` checks out the base. |

- The banner lists each conflicting file with what conflicts, such as changes on both sides. `Preview Conflict` opens the file in a read-only merge editor that shows the merge's result and writes nothing.
- Every merge asks first. When the merge would conflict and you have uncommitted changes, it also warns that an abort may not restore them. A merge that stops on conflicts opens `Changes` and the first conflicting file in the merge editor.
- While a merge, cherry-pick, revert, or rebase is in progress, a bar above the commit box says so and offers `Abort Merge`, `Abort Cherry Pick`, `Abort Revert`, or `Abort Rebase`. Abort asks first, then returns the branch and files to where they were before the operation started. Conflicts you resolved are lost.

With a [connected host](/docs/integrations/), a checked-out head and another branch as base enable `Create pull request` or the service equivalent, such as `Create merge request`. The form starts with the base filled in.

### Compare selected files and folders

Within one worktree, select two files for a diff or two folders for a direct compare tab. The first selection is the old side and lasts until replaced or the page reloads.

| Location | Commands |
| --- | --- |
| `Files` | `Select for compare`, then `Compare with selected` on another entry of the same kind. For two selected rows use `Compare selected`. `Compare with revision…` asks for a revision and compares the file or folder there with the working tree. The empty-space menu picks the whole worktree. |
| File, diff, and merge tabs | `Select for compare`, `Compare with selected`, and `Compare with revision…` |
| Changed files in graph, commit, or compare tabs, graph commits, branches, and tags | `Select for Compare`, then `Compare with Selected` |
| Command palette | `Compare active file with selected` or `Compare active file with revision…` |
