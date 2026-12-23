---
title: "Files"
description: "Browse, edit, search, and annotate a worktree's files in the Caudra Serve web UI."
---

`Files` shows the open session's Git worktree (including the main checkout) or its project outside Git. With no session or one outside listed projects, it shows the selected project or worktree.

If neither is available, `Files` and `Changes` explain why and list projects and worktrees on every machine. Choosing one leaves the open session, as in the sidebar. Outside Git, `Changes` reports that the project is not a Git repository.

## Browse the file tree

Expand a folder to load its contents. Chains of single folders share a row. `Files`, `Changes`, and file tabs use Material Icon Theme icons.

- Git status letters mark changed files and parent folders. Ignored entries such as `node_modules` appear gray but open normally. Reopen an ignored folder or choose `Refresh` to see changes inside it.
- Other dotfiles and folders such as `.github` appear normally. The tree excludes `.git`.
- Open a row's menu with its action button, a right click, or a long press.
- Use `+` to create or upload at the project root. Open the three-dot `Files menu` for other tree actions, or right-click or long-press below the rows for the full menu.

| Menu | Actions |
| --- | --- |
| Row | Create a file or folder, rename with `Undo` while open tabs follow the file, copy a relative path, download, [upload](#upload-files-and-folders) into a folder, or confirm permanent deletion of a file or empty folder. [`Add to session`](/docs/serve/composer/#add-to-a-session) adds a file link. |
| Selected rows | Add files to a session, copy paths, or delete the selection. |
| Tree | Create or upload at the root, download the worktree as a `.zip`, copy its full path, refresh, or collapse all folders. |

`Download` saves a file unchanged. `Download as .zip` archives a folder. Archives keep symlinks as links and exclude `.git` and other special files. They omit ignored files unless the folder itself is ignored.

| Shortcut | Selection |
| --- | --- |
| `Ctrl`+click (`Cmd`+click on macOS) | Add or remove a row |
| `Shift`+click | Select the intervening rows |
| `Shift` and arrow keys | Extend the selection |
| `Mod+A` | Select all visible rows |
| `Escape` | Keep only the focused row |
| `Delete` (`Cmd+Backspace` on macOS) | Confirm permanent deletion |

### Upload files and folders

Use a folder menu or drop desktop files and folders, including subfolders, onto the tree. Each file can be up to 1 GiB.

| Drop target | Destination |
| --- | --- |
| Folder | Inside it. Hold the drag over a closed folder to expand it. |
| File | Beside it |
| Empty space | Worktree root |

For existing files, choose once whether to replace or skip them. The progress card shows the fraction complete, files and bytes sent, speed, time left, and files in progress.

- Pause, resume, cancel, or retry failed files. `Show in Files` selects uploaded items.
- After a successful upload, the card closes after a few seconds unless hovered or focused.

### Move and copy files and folders

Drag a file or folder in the tree to move it. Dragging a selected row takes the whole selection. Drag with a mouse or trackpad, since a long press on a touch screen opens the row's menu.

| Drop target | Result |
| --- | --- |
| Folder | Move inside it. Hold the drag over a closed folder to expand it. |
| File | Move beside it |
| Empty space | Move to the worktree root |
| Middle of a pane, or its tab bar | Open the files there. Folders are left out. |
| Edge of a pane | Open the files in a new pane on that side |
| Message box of a chat | [Mention the files and folders](/docs/serve/composer/#attach-files-and-text) |

Hold `Ctrl` (`Option` on macOS) while you drop on the tree to copy instead of move. A copy beside its original gets a name such as `main copy.ts`.

- A move happens at once, and its toast offers `Undo`. Copies have no `Undo`. Open tabs follow a moved file.
- When the folder already has an item of the same name, choose `Replace`, `Skip existing`, or `Cancel` before anything moves. Caudra deletes a replaced item permanently, and `Undo` does not bring it back.
- Save or close tabs with unsaved edits before you move or replace their files.
- Drags stay within one worktree. Read-only folders accept no drops, but you can open and mention their files.
- `Replace` and copying on a [linked node](/docs/serve/nodes/) need a current Caudra there. Otherwise a message asks you to update it.

### Project and Caudra folders

In the `Files menu`, choose `Project` or `Caudra` under `Files to show`. The browser remembers the choice and folder sizes. Drag dividers to resize and select a title to collapse a folder.

`Caudra` includes the TUI workbench folders plus `Downloads`. Open and save files normally except in read-only folders.

| Folder | Contents |
| --- | --- |
| `Config` | Caudra configuration. The tab warns that saving writes exactly what you type. Caudra checks and upgrades it on the next read. Because files can contain credentials, [linked nodes](/docs/serve/nodes/) show this folder only with `terminal` in their [link limits](/docs/serve/nodes/#link-limits). |
| `Plans` | Project plans, newest first, shared with the main checkout |
| `Memories` | Project memory notes shared with the main checkout |
| `Scratch` | This worktree's scratch directory |
| `Downloads` | Read-only files from the project's [built-in browser](/docs/serve/browser/), newest first |

### Pinned folders

As you scroll, parent folders stay above the first visible row, one row per level. Click a pinned folder to scroll to it or its arrow to fold it. At most seven rows pin, covering up to two fifths of the list.

- `Files`, `Changes`, the graph, and commit file lists in the graph tab pin folders. `Changes` also pins the group, such as `Staged Changes`. The graph pins the open commit.
- Changed files under a chat turn pin folders and keep an open file's row above its diff.

## Editor

Open a file in a [center tab](/docs/serve/web-ui/#center-tabs) to edit it. The editor, diffs, and merge editor use the filename or extension for syntax highlighting in over 100 languages, including TOML, YAML, Astro, Typst, and shell scripts.

| Action | Tab behavior |
| --- | --- |
| Click a tree entry, `Quick open` result, search result, or file link | Replace the pane's preview tab, marked in italics. |
| Double-click a tree entry | Open a tab that stays open. |
| Edit, save, double-click the tab, move or split it, or choose `Keep open` | Keep a preview tab open. |
| Switch file tabs | Expand parents and highlight the active file in `Files` without moving keyboard focus. |
| Open the tab menu | See the full path, `Reveal in Files`, `Copy path`, and `Copy relative path`. |
| Switch sessions | Tabs from other worktrees stay open with the worktree name. If a worktree disappears from the list, tabs retain drafts, explain why, and offer `Close tab`. |

### Save drafts and resolve conflicts

A dot on a tab marks unsaved edits, and `Save` appears in the tab bar. `Save` or `Mod+S` writes the draft only if the file still matches the version you opened. The server writes a draft to disk only when you save it, and [code intelligence](/docs/code-intelligence/) checks open drafts for syntax errors before then.

- When the file changes on disk, a tab without unsaved edits reloads. A tab with unsaved edits keeps its draft and shows a banner.
- On a save conflict, `Compare` shows the disk contents against your draft. `Reload` replaces your draft after you confirm, and `Overwrite` asks before saving over the latest disk version. A concurrent change can still refuse the overwrite.
- Closing an editor tab with unsaved edits asks before dropping them.
- The browser tab backs up unsaved drafts, so a reload or a switch between desktop and phone layouts restores them. Closing the browser tab clears that backup. If the browser refuses a backup, the panel warns you to save before reloading or changing the window layout.

### Open Editors

Choose `Open editors` in the `Files menu` to list file, diff, and merge tabs across worktrees in tab order. Multiple panes appear as `Group 1`, `Group 2`, and so on. A preview tab's name shows in italics, a dot marks unsaved edits, and the title counts the tabs with unsaved edits.

- Select a row to show its tab or right-click for the tab menu. Navigate with arrow keys, `Home`, and `End`.
- `Save all` saves files and working tree diffs. Use `Complete Merge` for merge results. `Close saved` closes unpinned tabs without unsaved edits.
- `Save all` and `Close saved` also appear in the `Files menu`.

### Minimap and line wrapping

`Minimap` and `Wrap` apply across tabs in this browser, which remembers both choices. Use the file tab menu or diff toolbar. Merge editor toolbars also offer `Wrap`.

| Control | Behavior |
| --- | --- |
| `Minimap` | Editors and diffs at least 480 pixels wide show syntax colors and a box around visible lines at the right. Diff colors mark added, removed, and moved lines. Split diffs show old lines on the left and new lines on the right. Chat cards, commit details, and pull request reviews omit the minimap. |
| Click or tap anywhere on the minimap, including inside the box | Center that line without moving the cursor. Drag or scroll anywhere on it to scroll the view. |
| `Wrap`, `Alt+Z` (`Option+Z` on macOS) | Toggle wrapping in editors, diffs, merge editors, chat code blocks and shell output. By default long lines extend past the edge. The shortcut works outside text fields and terminals. |
| `Home`, `End` | Go to the start or end of the wrapped row. Press again for the full line. |

Wrapped rows align with indentation unless it takes up half the editor width. Split diffs keep paired lines level even when one wraps more.

### Pinned definitions

As you scroll, the editor pins the first lines of enclosing definitions up to five levels deep and one third of the editor height. Click or tap one to scroll and move the cursor there.

| File | What pins |
| --- | --- |
| JavaScript, TypeScript, Rust, Python, C, C++, CUDA, Go, Java, PHP | Functions, classes, methods, and other declarations |
| CSS, JSON, Markdown | CSS rules, JSON keys with multiline values, Markdown headings |
| Typst | Headings and lines with unclosed brackets such as `#figure(`, `caption: list(`, `#block[`, or `#let f(x) = {` |
| LaTeX | `\part` through `\subparagraph`, multiline environments from `\begin` to `\end`, and multiline `\newcommand` or `\def` bodies. Sections end with their enclosing environment. Excludes `\begin{document}`, commands in `%` comments, `\verb`, and verbatim environments such as `lstlisting`. |
| HTML, Vue, Astro | Multiline elements except self-closing tags, plus definitions in scripts, styles, and Astro frontmatter |

### Multiple cursors

Typing, deleting, and moving affect every cursor. Paste one line per cursor to distribute the lines. The editor follows VS Code shortcuts except where noted. On macOS, `Mod` means `Command` and `Alt` means `Option`.

| Shortcut | Action |
| --- | --- |
| `Mod+D` | Select the current word, then add the next match. |
| `Mod+K` `Mod+D` | Move the last added selection to the next match. |
| `Mod+F2` | Select all matches. |
| `Mod+Shift+L` | [Add the selection to a session](/docs/serve/composer/#add-to-a-session), unlike VS Code. |
| `Alt+Click` | Add a cursor. |
| `Shift+Alt`+drag | Select a column. |
| `Mod+Alt+ArrowUp`, `Mod+Alt+ArrowDown` | Add a cursor above or below. On Linux use `Shift+Alt+ArrowUp`, `Shift+Alt+ArrowDown`, `Ctrl+Shift+ArrowUp`, or `Ctrl+Shift+ArrowDown`. |
| `Mod+Shift+Alt` with an arrow key, `Page Up`, or `Page Down` | Extend a column selection outside Linux. |
| `Shift+Alt+I` | Add a cursor at each selected line's end. |
| `Mod+U`, `Escape` | Undo the last cursor change or return to one cursor. |
| `Shift+Alt+ArrowUp`, `Shift+Alt+ArrowDown` | Copy the line up or down. On Linux use `Ctrl+Shift+Alt` with the arrow. |

### Find and replace in a tab

`Mod+F` opens the find bar above the editor, in a merge pane, or across both sides of a diff. On touch screens use `Find` in the tab bar. Diffs need a toolbar with `Find in diff`, so chat card diffs have no find bar.

| Control | Action |
| --- | --- |
| `Match case`, `Regular expression`, `Whole word` | Filter matches. Diffs count matches as `3 of 17` or `100+` past 100. Finding a match in folded unchanged lines expands them. |
| `Next`, `Previous` | Press `Enter` in `Find` or `F3` to advance. `Shift+Enter` or `Shift+F3` goes back. |
| `Mod+H` (`Cmd+Alt+F` on macOS) | Focus `Replace` in a writable editor. `Enter` replaces the next match. The editor also offers `Select all` and `Replace all`. |
| `Escape` | Close the bar. In a diff, return the cursor to the diff. |
| `Ctrl+G` even on macOS | `Go to line` accepts a line number, `line:column`, relative moves such as `+5` or `-5`, or a percentage such as `50%`. |

Even without the bar, placing the cursor in a word highlights whole-word matches. Selecting text highlights every occurrence. Editors, merge panes, and diffs skip this highlighting above 100 visible matches. Split diffs highlight both sides and unified diffs include removed lines.

### Fold code

Use gutter chevrons to fold or unfold blocks in the editor. Chevrons appear on hover and stay visible on folded blocks and touch screens. Diffs and merge editors do not fold code.

| Action | Keys |
| --- | --- |
| Fold or unfold at the cursor | `Ctrl+Shift+[` or `Ctrl+Shift+]` (`Cmd+Alt+[` or `Cmd+Alt+]` on macOS) |
| Fold or unfold all | `Mod+K` `Mod+0` or `Mod+K` `Mod+J` |

Select `…` at the first line's end to unfold. Moving the cursor into folded lines through search or `Go to line` also unfolds them. Folded lines disappear from the minimap and folded definitions unpin.

### Type and complete code

The editor, editable diff side, and merge `Result` close brackets and quotes as you type or wrap selected text.

- `Tab` and `Enter` follow the file's tabs or space count. A tab spans four columns.
- `Ctrl+Space` lists language completions and words in the file. With [code intelligence](/docs/code-intelligence/) ready, project definitions appear and the list opens as you type. Choose with arrow keys, insert with `Enter`, or dismiss with `Escape`.
- Hover over an invisible character marker for its code. Markers include zero-width spaces, byte order marks, and direction changes that can disguise code. Zero-width joiners for emoji and some scripts stay hidden.
- Faint marks indicate trailing spaces and tabs except in Markdown, where trailing spaces create line breaks.

### Stage or revert a change

Gutter marks compare your draft with the staged file as you type. Bars mark additions and edits, triangles mark deletions. Untracked and conflicted files have no marks.

| Control | Action |
| --- | --- |
| Click a mark, `Alt+F3` (`Next change`), `Shift+Alt+F3` (`Previous change`) | Show the staged lines below the change with a count such as `Change 2 of 5`. |
| `Revert` or `Mod+K` `Mod+R` inside the change | Restore staged lines to the draft as one undo step. |
| `Stage` or `Mod+K` `Mod+Alt+S` inside the change | Stage the change. Save the file first. |
| `Close` or `Escape` | Close the change. |

## File previews

File tabs use the [conversation media viewers](/docs/serve/previews/) for images, documents, and media. The opening limit is 8 MiB except for drawings (16 MiB) and PDFs, audio, and video (any size).

| File | Views |
| --- | --- |
| Markdown, HTML, CSV, TSV | `Preview`, `Split`, and `Source` show unsaved edits. `Split` scrolls editor and preview together. Drag the divider or focus it and use arrow keys to resize. Phones omit `Split`. A new Markdown or HTML file opens in `Split`, or in `Source` on a phone. This browser remembers the view you picked last for each kind of file. |
| Markdown | `Preview` uses an 80-character column. `Split` fills the pane. Chat formatting and GitHub's HTML allow-list apply. Scripts never run. |
| [HTML](/docs/serve/previews/#html-files) | Runs in a sandbox. |
| SVG | Edit in `Source`. `Preview` shows the saved file with its styles. |
| [`.xlsx`](/docs/serve/previews/#workbooks) | Opens for editing. |
| Audio and video | Play, seek, or download in place. Like PDFs, files above 8 MiB stream and reopen when changed. If `The file changed on disk.` appears, choose `Reload`. |

### Hex viewer

Binary files never open in the editor. Binary and non-UTF-8 files without another viewer show size and type above the hex viewer. Otherwise choose `Hex` in the tab bar.

| Control | Action |
| --- | --- |
| Click, drag, or `Shift`+click | Select bytes. Scroll to see each byte's offset, hex value, and character. |
| Arrow keys, `Page Up`, `Page Down`, `Home`, `End` | Move through the file. |
| `Go to offset` | Enter `0x1f` or `4096`, for example. |
| `Copy hex` (`Mod+C`), `Copy text`, `Copy base64` | Copy up to 1 MiB. |
| `Data inspector` | Read integers, floats, and a UTF-8 character at the cursor, with either byte order. |
| `View as text` | Read UTF-8, UTF-16, Windows-1252, or ISO-8859-1 without editing. A byte order mark selects UTF-16. Non-UTF-8 bytes otherwise select Windows-1252. |

## Find files and text

`Quick open` and `Search` cover only the project, never the `Caudra` folders. Without a worktree, both list the projects and worktrees, and the one you pick opens in the same dialog.

| Control | Action |
| --- | --- |
| `Quick open` (`Mod+P`) | Find by filename. |
| `Search` (`Mod+Shift+F`) | Search contents with regex, case, whole-word, and include or exclude glob filters. Results group by file. Select a match to open its line. |
| `Cancel search` | Stop a running search. Search also reports reaching the result limit. |

A link such as `/sessions/<id>?search=TODO&case=1` opens `Files` and runs the search. Set `regex`, `case`, `word`, or `ignored` to `1` to enable it. `include` and `exclude` take globs.

### Replace across files

Replacement applies to whole files you select, never to single matches, and has no undo.

1. In `Search`, choose `Show replace` to open a replacement field with the same filters. Regex replacements accept `$1`, `${name}`, and `$$` for a literal dollar sign.
2. Choose `Preview replacements` to see before and after text grouped by file. A limited preview warns that every match in a selected file changes, including matches it does not show.
3. Select files. Files with unsaved edits start unchecked. Selecting one changes only its saved contents and keeps the draft with a conflict banner.
4. Confirm `Replace in N files`. The results say what happened to each file. Files changed since the preview are skipped, with an option to preview again. Use `Open Changes` to review the result.

## Image notes

Choose `Annotate` on an image tab to open the [image editor](/docs/serve/composer/#image-editor). `Save notes` writes your marks to a notes file beside the image, named after it with `.caudra.json` added, such as `shot.png.caudra.json`. The image itself never changes. The tab draws saved marks over the image. Reopen `Annotate` to edit them.

- Each new mark creates a numbered note below the image with the area it covers in the image's pixels, a text field of up to 2,000 characters, and a delete button. Pointing at a note or focusing its field fades the marks of the other notes. The text saves when you leave the field.
- If the notes file changed on disk while you edited marks, Caudra keeps your marks in the editor and saves nothing. Cancel, then annotate again to see the new notes. If it changed while you edited text, Caudra saves nothing, reads the notes again, and keeps your text in the field. Leave the field again to save it.
- If the image changed after the notes were made, the tab says so and still shows the notes, which may no longer line up. Notes written by a newer Caudra open read-only. A notes file Caudra cannot read stays as it is, and saves keep fields Caudra does not know.
- A notes file holds at most 100 notes, with at most 100 marks among them. Caudra says why when it refuses a note or mark past either limit, or a change that would leave the notes file unreadable.
- A note icon in `Files` marks annotated files. `Show notes files` in the tree menu reveals hidden notes files. Moving, renaming, or deleting an image there also affects its notes. If the new name already has notes, renaming leaves the old notes in place.

Choose `Add to` with a [session title](/docs/serve/composer/#add-to-a-session) to send written notes and, as space permits, the original followed by a marked copy. A toast identifies omissions and reasons. An agent reading the notes file sees written notes below the file text.

| Attachment | When omitted |
| --- | --- |
| Original | The [composer](/docs/serve/composer/#composer) refuses it, for example a BMP or image above 5 MiB. |
| Marked copy | The image changed after the notes were made, or the browser cannot draw the copy in 5 MiB or less. The copy is a PNG, or a JPEG when the PNG passes 5 MiB, so it can go without the original. |

## PDF notes

`Annotate` opens the [image editor](/docs/serve/composer/#image-editor) on the numbered page with its displayed rotation. `Save notes` preserves other pages' notes and writes beside the unchanged PDF, for example to `report.pdf.caudra.json`.

- Marks appear at every zoom on every annotated page. The model receives positions in points from the visible area's top left before PDF rotation.
- Below the PDF, each note lists page and area. Click `Show` or press `Enter` to visit that page. Text editing, file icons, and read-only notes follow [image notes](#image-notes).
- When the PDF changed after the notes were made, the tab says so and still shows the notes, also for a PDF past 8 MiB that the tab streams. Saving notes on any page then records the new version for the notes on every page, so check the other pages first.
- `Add to` with a [session title](/docs/serve/composer/#add-to-a-session) adds written notes, a marked picture of the page, and the PDF if supported and small enough for one message. After a PDF change the picture omits marks.

## Audio and video notes

Use the controls below the player to annotate a moment or interval. Keys work with focus in the tab outside text fields. Notes save beside the unchanged file, for example in `clip.webm.caudra.json`.

| Control | Action |
| --- | --- |
| `Set start` (`I`), `Set end` (`O`) | Use the current playback time as that endpoint. |
| `Add note` (`N`) | Annotate the interval, the single endpoint if only one is set, or the current time if neither is set. |
| `Mark frame` on video | Pause and open the [image editor](/docs/serve/composer/#image-editor) at the next note's start, at native size without player bars. `Save notes` adds the note with marks in video pixels. Marks appear during the interval. |
| `Play` on a note | Play the interval and pause at its end, or seek to a single moment. |

The list shows each note's interval and, for a video note with marks, the area they cover. Text editing, icons, and read-only notes follow [image notes](#image-notes). When the file changed after the notes were made, the tab says so and still shows the notes, also for a file past 8 MiB that the tab streams. Adding a note then records the new version for every note, so check the other notes first.

`Add to` with a [session title](/docs/serve/composer/#add-to-a-session) adds written notes without the media file. The first four marked video notes include their marked starting frames. Caudra skips unreadable frames and omits all pictures if the video changed.

## Graph documents

Open a worktree `.cgraph` from `Files` or a [`graph` call's card](/docs/code/#graphs) for a graph tab. `Open as text` shows lines instead. Graphs in the project's private folder have no graph tab.

Search labels, aliases, and identifiers. `Enter` selects a match and `Shift+Enter` adds it to the selection. The schema counts types and link types. Filter the records table by type, status, source, and valid time.

| Pane or control | Use |
| --- | --- |
| `Focus` | See nearby links grouped by type beside a picture. `Expand` adds a node's links and `Lay out again` redraws. |
| `Paths` | Find paths between two objects up to 4 hops, grouped by length. |
| `Changes` | Compare versions by record and field. Defaults to working tree against last commit. |
| `Review` | Inspect the first 100 pending records with proposers, quotes, same-name objects, and a decision model's suggestion. `Accept`, `Reject`, `Dispute`, and `Reopen` write a review by `user` to the working tree file. |
| `Evidence` | See the selected record's facts, claims with sources and quotes, and notes. |
| `View` | Set `Valid at` for when facts held, `Known as of` for what the file recorded by then, `Jump to batch` for one write, or `Include proposed`. On phones open the button naming the view. |
| `Revision` | Read the file as a commit left it. |
| `Add to session…` | Preview the text the model receives with file, version, view, and selected records. File text is marked as data. `Add to` adds the selection to a [session](/docs/serve/composer/#add-to-a-session). |

The address keeps the pane, the selection, the view, and the revision, so a reload shows the same thing.
