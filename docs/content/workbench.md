---
title: "Workbench"
description: "File explorer, editor, source control, and search beside the transcript."
---

The workbench combines a file explorer, tabbed editor, source control, project search, and sandbox file transfers. It takes over the terminal beside the transcript, so you can read a file, stage a change, or point the agent at an exact line without leaving Caudra.

Press `Ctrl+X w` to open it, or run `/workbench`. `Esc` or `Ctrl+X w` goes back to the transcript. If the editor has a selection, the first `Esc` clears it and a second press returns to the transcript. Leaving an active Transfer view waits for cancellation and cleanup. The session keeps running while the workbench is on screen.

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

`Ctrl+X b` hides the sidebar. `Ctrl+X -` and `Ctrl+X =` change its width, and you can drag the divider with the mouse. On a terminal too narrow for both panes, the sidebar is hidden and the editor uses the available width.

`Tab` and `Shift+Tab` move between the sidebar and the editor. `Ctrl+X 1`, `Ctrl+X 2`, and `Ctrl+X 3` switch the sidebar to the explorer, source control, or search, and put the cursor there. The `FILES`, `GIT`, and `FIND` labels in the sidebar header do the same thing with the mouse.

## Mouse

Use the mouse to open files, select text, and control the panes:

| Action | Result |
|--------|--------|
| Click a file | Show it in a preview tab |
| Click a file twice | Keep the tab it was shown in |
| Click a folder | Expand or collapse it |
| Click a tab | Switch to it |
| Click the `×` on a tab | Close it |
| Middle-click a tab | Close it |
| Click the `⋮` on a row or a tab | Open its [context menu](#context-menu) |
| Right-click a row or a tab | Open its [context menu](#context-menu) |
| Click `FILES`, `GIT`, or `FIND` | Switch the sidebar view |
| Click `FOLD` | Fold the explorer back to its top level |
| Click `TREE` or `FLAT` | Switch how source control lists paths |
| Click `Aa`, `ab`, or `.*` | Turn that search toggle on or off |
| Click a key in the status row | Press that key |
| Click a section header | Fold or unfold that section |
| Click `+` or `-` on a source control row | Stage or unstage that path |
| Click `↗` on a file | Open the file instead of its diff |
| Click `↺` twice on an unstaged file | Discard its changes |
| Click `↺` on an unstaged folder or header | Ask before discarding everything it lists |
| Drag a section header | Resize the section above it |
| Drag the divider | Resize the sidebar |
| Wheel over a pane | Scroll that pane |
| Alt and the wheel | Scroll four times as far |
| Sideways wheel over the buffer | Pan the text left or right |
| Drag a scrollbar | Move that pane to anywhere in its content |
| Click a scrollbar track | Jump there, and keep dragging from that point |

In the buffer, click to place the cursor and drag to select. A drag that runs past the top or bottom edge scrolls the buffer and keeps the selection growing. Click twice to take the word under the pointer, three times to take the whole line. Letting go puts whatever is selected on the system clipboard, so `Ctrl+C` is a second way rather than the only one. `Shift+Delete` and `Backspace` also work on that selection.

In source control, search, and the `Ctrl+P` file picker, one click has the same effect as `Enter` on that row. A folder or section folds, and everything else opens in a persistent tab.

Whatever the pointer rests on is highlighted, so you can see what a click would hit. A row that is already selected is left as it is.

A pane whose content runs past its bottom gives up its last column to a scrollbar, so you can see how much is off screen. Panes that fit keep their full width, and setting `ui.scrollbar` to `false` turns the bars off here as it does everywhere else.

Drag the scrollbar thumb to scroll the pane. Press elsewhere on the track to move the thumb there, then keep dragging to adjust the position. Moving the pointer outside the column does not stop the drag. On a long file, each track row can represent hundreds of lines. Hold `Alt` while dragging to cover an eighth of the distance for finer control. The editor shows which line the thumb is on while you drag it.

Dragging a bar moves the window and leaves the cursor where it was, the way scrolling a buffer does. The next arrow key pulls the window back to it.

### Touch

Touch handling widens the scrollbar's touch target to three columns while keeping the visible bar one column wide. It also moves the content one line per wheel event rather than `ui.mouse_scroll_lines`, which keeps the text under your finger as you drag.

Caudra turns touch handling on automatically when it detects Termux, which works when Caudra runs on the phone. Using SSH to reach Caudra on another machine is more common, but the Termux variable is not passed through SSH. Set `ui.touch` to `on` in the config on the host you connect to. Set it to `off` for a Bluetooth mouse in Termux.

Termux reports a finger drag as wheel events, so a thumb cannot be dragged with a finger. Tap the track and the pane jumps to that point. Text selection stays with the terminal, where a long press already handles it, so Caudra starts no selection of its own while touch handling is on.

## Context menu

Every explorer row and every tab carries a `⋮` at its left. Click it to open a menu for that row or tab. The right button does the same from anywhere on the row or the tab, and `Ctrl+X .` opens the menu over whatever the cursor is already on. Opening a tab menu leaves the file on screen alone.

Arrow keys move through the menu, `Home` and `End` jump to either end, `Enter` selects the highlighted item, and `Esc` closes it. Clicking outside the panel closes the menu without acting on what is underneath.

An explorer row offers Open, New File, New Folder, Copy Path, Copy Relative Path, Send to Composer, Rename, and Delete. A folder has no Open, because pressing one expands it. New files and folders are created inside the selected folder, or beside the selected file. A row under [files outside the project](#files-outside-the-project) can offer fewer actions, as that section explains. The header of an explorer section offers [Add Folder](#folders-of-your-own).

Rename, New File, and New Folder ask for a name in the status row, and a rename starts from the name the path already has. `Enter` commits and `Esc` cancels. A name that is empty, holds a path separator, or is already taken is refused with the reason in the status row, and what you typed stays in the box to be corrected.

Delete is permanent, with no trash to recover from. The question says what goes: the path itself, and for a folder the number of paths under it, counting the ones the repository ignores. `D` deletes and `C` cancels. Tabs on a deleted path close with it. A tab holding unsaved edits stays open and raises a conflict instead, so the work is still there to save somewhere else.

A tab offers Close, Close Others, Close to the Right, Close Saved, and Close All, along with Keep Open for a preview tab, Save for a tab with unsaved edits, and Reveal in Explorer. A diff tab has no file behind it, so it offers none of the items that name one.

A batch close stops at the first tab with unsaved changes and asks about that tab alone. Answering the question continues closing the remaining tabs. Cancelling it, or a save that fails, leaves the remaining tabs open.

## Explorer

Arrow keys walk the tree. `Right` and `Enter` expand a directory or open a file, `Left` collapses it or jumps to the parent. `C` folds the whole tree back to its top level, and so does `FOLD` in the header. `Ctrl+X h` shows dotfiles. One click of the [mouse](#mouse) opens a file as a [preview](#editor), two keep it.

A rule runs down each level of indent, so a name three folders deep says which folder it belongs to. Folders holding nothing but one folder share a row, the way `src/main/java` reads as one step rather than three. Opening that row opens the last folder on it.

Rows carry three marks. On the left, a `⋮` opens the [context menu](#context-menu) for that path. It sits before the indent lines, so the marks line up in one column at every tree depth. On the right, a source control letter shows the path's state: `M` modified, `A` added, `D` deleted, `U` untracked, `!` conflicted. The name takes the colour of that letter, and a closed folder shows the highest-priority mark among its contents, so a conflict is visible before you open it. Files that changed on disk while the workbench was open are marked as well, which in practice means the ones Caudra wrote.

Paths the repository ignores are listed but dimmed, so you can still browse a build directory while source files remain more visible.

In a remote workspace, the top-level entries arrive first and the rest of the tree fills in as listing pages arrive. Listing reads file metadata rather than file contents, so a large binary or source map cannot prevent other files from appearing. A partial listing keeps the entries already received and reports that the result is incomplete. Opening or changing a file performs its own checks.

Remote pages use a bounded, short-lived metadata inventory rather than walking the tree again for every page. They describe the tree when that inventory was captured. Watches and manual refresh reconcile later changes, while saves and other mutations still check the selected file's current revision.

`Ctrl+P` opens a fuzzy file picker over the whole project. Type part of a path, `Enter` opens it. Before you type anything it lists your other open tabs first, most recent before the rest, so `Ctrl+P` then `Enter` goes back to the file you came from. The project is walked once and reused, and walked again after `F5`, after `Ctrl+X h`, or when a file appears or disappears on disk.

### Files outside the project

Caudra keeps some of its own files outside the project. A `CAUDRA` section under the project lists them, so you can read and change them without leaving the workbench:

| Folder | What it holds |
|--------|---------------|
| `Config` | Your [config directory](/docs/configuration/#directory-layout), with `caudra.toml`, `permissions.toml`, system prompts, skills, and automations |
| `Plans` | The plans written in this project |
| `Memories` | This project's [memory notes](/docs/memory/) |
| `Scratch` | The scratch directory the agent puts temporary files in, which stays the one Caudra started in |

A folder that does not exist yet is left out until it does.

The section starts folded. Click its header, or press `Enter` on it, to unfold it. Once there is more than one section, the project has a header as well, and every section folds, resizes, and scrolls on its own. Drag a header to resize the section above it, the way [source control](#source-control) works, or press `Ctrl+X ↑` and `Ctrl+X ↓` to resize the section the cursor is in. `Up` and `Down` walk from the last row of one section onto the next header, and `Left` and `Right` on a header fold and unfold it. `C` and `FOLD` fold only the section the cursor is in.

A policy file Caudra has loaded opens in the editor that checks it, as [Edit source](/docs/permissions/#editing-policy-sources) does. This session's plan opens in a tab named `Plan`, and a note in a tab named after the note, as they do from `Ctrl+O` and `/memory`. Anything else opens as an ordinary file. These folders are watched like the project, so a change made elsewhere reaches the tree and any open tab.

A folder at the top of the section cannot be renamed or deleted, because Caudra decides where it is. Search, `Ctrl+P`, and source control cover only the project.

In a [remote workspace](/docs/remote-workspaces/) these files stay on your machine and are read from there. `Plans` lists this session's plans and `Memories` the workspace's notes, both from the local document store, and there is no `Scratch`. The store names the files in those two folders, so their rows offer no New File, New Folder, Rename, or Delete, and a plan or note opens as the same document `Ctrl+O` and `/memory` open. The agent works in the workspace and cannot read a file of your machine, so no row here offers Send to Composer, and `Ctrl+X Enter` over one of their tabs says so instead.

### Folders of your own

Any folder on your machine can join the explorer, in a `FOLDERS` section under `CAUDRA`. Press `Ctrl+X d` in the explorer, or pick Add Folder from the context menu of a section header, and type the folder's path in the status row. The path starts at `/`, or at `~` for your home directory. A folder the explorer lists already, in the project or under `CAUDRA`, is shown where it is rather than added a second time.

An added folder is watched, and you can create, rename, and delete inside it as you would in the project. Its files open as ordinary files. The folder's own row offers Remove Folder where other rows offer Rename and Delete. Removing a folder takes it out of the explorer and leaves it on disk, along with any tab open on one of its files. Search, `Ctrl+P`, and source control still cover only the project.

The added folders are [remembered](#what-is-remembered) per project. A folder that has gone is left out of the section and listed again once it is back. A workbench on a [remote workspace](/docs/remote-workspaces/) keeps them only while Caudra runs. The agent there cannot read your machine, so their rows offer no Send to Composer.

## Editor

Tabs sit above the buffer, each with a `⋮` to open its [context menu](#context-menu) and a `×` to close it. One click in the explorer puts a file in a preview tab, whose title is italic. The next preview takes that tab over, so reading your way through a tree leaves one tab behind rather than twenty. Clicking the file again, opening it with `Enter`, or typing in it keeps the tab for good. `Ctrl+PageUp` and `Ctrl+PageDown` cycle them, `Ctrl+X k` closes the active one. When more tabs are open than the strip can hold, it scrolls to keep the active one in view and marks the end it cut off with `‹` or `›`. A tab with unsaved changes asks before it goes, whichever way you close it: **Save** writes the file and closes, **Don't Save** throws the edits away, **Cancel** keeps the tab. `Left` and `Right` walk the answers, `Enter` takes the highlighted one, `Esc` cancels, and `S`, `D`, and `C` pick one outright. A save that fails leaves the tab open with the reason in the status row.

Editing uses the keys every text field in Caudra shares, from the composer to a picker's filter. Type to insert, and `Enter` and `Backspace` do what they look like. `Shift` with a motion selects, and `Ctrl+A` selects the buffer. `Ctrl+Left` and `Ctrl+Right` move by word. `Home` goes to the first character of the line and then to column zero, and `End` or `Ctrl+E` goes to the end of the line. `Ctrl+Home` and `Ctrl+End` go to the start and end of the file. `Ctrl+W` or `Ctrl+Backspace` deletes the word before the cursor and `Ctrl+Delete` the word after it, and either takes the selection instead when there is one. `Ctrl+K` deletes to the end of the line, or joins the next line when the cursor is already there. A terminal with the kitty keyboard protocol also reports `Super+Left`, `Super+Right`, and `Super+Backspace`, which go to the line start, go to the line end, and delete to the line start. `Ctrl+C` copies and `Shift+Delete` cuts to the system clipboard, `Ctrl+V` puts back what the workbench last took, and a terminal paste inserts at the cursor. `Ctrl+Z` and `Ctrl+Y` undo and redo, grouped so a run of typing undoes in one press, and `Ctrl+Shift+Z` redoes as well.

Cut is `Shift+Delete`, not `Ctrl+X`. `Ctrl+X` is Caudra's leader everywhere, including here, so that the chords above stay reachable while text is selected. `Ctrl+X x` cuts as well, for a terminal that keeps `Shift+Delete` for itself. Cut with nothing selected does nothing rather than deleting the character at the cursor.

`Ctrl+S` saves. `Ctrl+F` opens find in file, then `Enter` or `Down` goes to the next match and `Shift+Enter` or `Up` to the previous one. `F3` and `Shift+F3` do the same thing without the bar open, so `Esc` puts the buffer back and you can keep walking the matches. `Ctrl+G` goes to a line number.

`Ctrl+X z` wraps long lines onto more rows instead of leaving them off to the right. A wrapped line breaks between words, keeps its number in the gutter on the first row only, and ignores the sideways pan, because the pane is already showing every column it has. The workbench remembers the setting per project.

Binaries, files over 8 MiB, and files that are not valid UTF-8 open read-only. The status row explains which restriction applies.

Supported local image files open as pictures. Use `+` and `-` to zoom, `0` to fit, `1` for actual-size inspection, and the arrow keys to pan. The wheel zooms around the pointer, and dragging pans. Press `s` to switch between smooth and nearest-neighbour sampling. Each image tab keeps its own view while open. See [Images](/docs/markdown/#images) for rendering modes and the limits of character graphics.

### When the agent writes the same file

The workbench watches the project while it is open. A file that changes on disk reloads in place when its tab has no unsaved edits, keeping the cursor where it was.

A tab with unsaved edits keeps them and raises a conflict instead. The status row says so, and `Ctrl+R` resolves it by throwing the buffer away and taking what is on disk. `Ctrl+S` refuses a stale save instead of overwriting the other writer's changes. Copy any edits you want to keep before reloading.

The workbench waits for a burst of writes to finish before refreshing the panes, so a build or a `git checkout` causes one refresh rather than one per file.

The watch covers the project and stops while the workbench is closed. A file outside the project, such as the [plan](#plans-memory-notes-and-prompt-drafts), reloads when the agent's own tool call writes it, under the same rules. Reopening the workbench rereads every tab whose file changed while it was closed, and so does opening a file that already has a tab.

If a remote watch cannot start, browsing and manual refresh remain available. The status row reports that live updates are unavailable while bounded retries attempt to reconnect. Closing the workbench stops those retries. A successful watch installation refreshes the listing to cover changes that happened before the watch was ready.

## Rendered Markdown

A Markdown file can use the same rendering as the transcript, with headings, lists, tables, and code blocks displayed without their Markdown syntax. `Ctrl+X v` switches the active tab between its source and its rendered view. The tab's [context menu](#context-menu) does the same with `Show Rendered` or `Show Source`, whichever view is hidden. Files ending in `.md` or `.markdown` have a rendered view, and so does the [prompt draft](#plans-memory-notes-and-prompt-drafts).

The rendered view is for reading. Use the arrow keys, `PageUp`, `PageDown`, `Home`, `End`, the wheel, or the scrollbar to scroll. Typing shows a read-only notice. Each view opens at the same point in the document as the other view, and the cursor stays where you left it in the source. A reload, theme change, or resize updates the view immediately. On a file, `Ctrl+X Enter` sends a mention without a line number, because the rendered view has no cursor.

Select in the rendered view the way you select in the source: drag, click twice for a word, or click three times for a drawn row. Letting go copies the [Markdown source](/docs/markdown/#copying) behind the selection, as in the transcript, and `Ctrl+C` copies it again. After `Ctrl+A`, a copy gives back the tab's text exactly as it stands, with unsaved edits and its own line endings. `Esc` drops the selection. `Shift+Delete` and `Ctrl+X x` flash that the view is read-only, because a cut would delete source you cannot see.

`Ctrl+X v` switches the transcript view everywhere else, and only belongs to the rendered view while the workbench is open.

## Source control

`Ctrl+X 2` shows three stacked sections, with the current branch in the sidebar header.

If the selected remote directory is not inside a Git repository, this pane shows `Not a Git repository`. File browsing and editing remain available. Inaccessible or damaged repositories still report an error.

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

Each header carries a chevron, a title, and how many rows the section holds. `Space` on a header stages or unstages every path the section lists, so one press empties `CHANGES` into `STAGED CHANGES`.

Resting the pointer on a row brings up what it can do, to the left of the git letter. Whichever button the pointer is over is lit, so the row says what a click would press. A row under `CHANGES` offers `+` to stage it, and one under `STAGED CHANGES` offers `-` to unstage it. Both work on a folder as well as a file, and on the header, where they cover the whole section. A file also offers `↗`, which opens the file itself rather than the diff a plain click gives you, and selects it in the explorer with the folders above it open. `O` does the same on a change or on a path under a commit. When the working tree no longer has that path, the status row says so. An unstaged row offers `↺`, which discards its changes. That one is destructive, so it takes two clicks: the first says what it is about to throw away in the status row, and anything else you click cancels it. A folder and the section header offer it too, covering everything they list, and those raise a dialog that says how many files it would reach.

Drag a header to resize the section above it, and click one to fold that section away. A section with nothing in it is drawn folded. The bottom open section takes whatever room is left, so resizing the terminal moves that border and leaves the others where you dragged them. `Ctrl+X ↑` and `Ctrl+X ↓` do the same from the keyboard.

All three sections nest paths as folders. A folder with one child is joined onto its parent, so `src/main/rust` is one row rather than three. `T` switches them to flat full paths, and the `TREE` or `FLAT` label on the right of the sidebar header does the same with the mouse.

A renamed file is one row that reads `new ← old`, filed under its new path and marked `R`. Staging, unstaging, or discarding it covers both paths, and its diff reads the old side from the path the file left. A commit lists its renames the same way.

`GRAPH` shows the history of `HEAD` and of the branch it tracks, one lane per line of history. `◆` marks the commit `HEAD` is on, `◉` a merge, and `●` any other commit. Each line keeps one colour: one for the checked-out branch, one for the branch it tracks, one below the commit where they split, and five more that other lines take in turn. When `HEAD` has commits its upstream lacks, an `↑ Outgoing changes` row sits above it. When the upstream has commits `HEAD` lacks, an `↓ Incoming changes` row that names the upstream sits above the commit where they split. `Enter` on either row opens it into the paths that changed from the commit where they split to the upstream's tip or to `HEAD`, and `Enter` on one of those paths opens its diff across that range.

The header names the history the graph walks. `Auto` is `HEAD` and its upstream. `B` picks another: `All` for every branch, or one branch. `/` searches the loaded commits by message, author, or the start of a hash at least four characters long, and moves to the first match. `N` and `Shift+N` step to the next and previous match, reading up to 10 more pages of history to find one. The header shows where the cursor is among the matches, such as `2 of 5`, or `no match`.

`F` fetches, `P` pulls, which only fast-forwards, and `Shift+P` pushes, publishing a branch that has no upstream. Resting the pointer on the `GRAPH` header brings up `⎇`, `⇣`, `↓`, and `↑`, which pick the history, fetch, pull, and push. Right-click the pane, or press `Ctrl+X .`, for the same actions in a menu. Git runs in the background, one operation at a time, and the header says which one is running. When it ends, the status row shows the last line git wrote, or why it failed, and the graph reads the repository again.

In a shallow clone, the graph ends with `history is shallow: older commits were not cloned`, and `Shift+F` fetches 100 more commits of history.

The lanes take at most a third of the row. Past that, the last lane stands for the rest and shows `…`, or the commit's own mark when the commit sits in a hidden lane. Branches and tags that point at a commit follow its subject, such as `[main]` or `[v1.0]`, and `+2` counts the ones without room. The graph reads 200 commits at a time and reads the next 200 as the cursor or scroll nears the end.

`Enter` on a commit opens it into the paths it changed, laid out as a tree under it and marked with the same git letters the change sections use. `Enter` on one of those paths opens the diff for that path alone, read against the commit's first parent. Only the path you open is read, so a commit touching hundreds of files costs one tree walk to list and one file to show. The listing stops at 100 paths and says so.

Each row shows only the commit subject. A commit with a longer message has a `¶` after its subject. `D` on a commit opens the whole message as a read-only tab: the hash, the branches and tags pointing at it, who wrote it and when, the parents it was built on, the message laid out as it was written, and the paths it touched. The tab is ordinary text, so `Ctrl+F` searches it and `Ctrl+C` copies from it. Long lines are left alone rather than rewrapped, because a message may hold a code fence or a table. `Ctrl+X z` wraps them if you prefer.

Clicking a closed commit does both at once: it lists the paths and opens the message. Clicking an open one only closes it, and leaves whatever tab you are reading where it is.

Any number of commits can stay open at once, and a folder folded under one commit stays open under another. A commit's message, a commit's diff, and the working tree's diff of the same path are all separate tabs.

| Key | Action |
|-----|--------|
| `Space` | Stage or unstage the file, the folder, or the whole section |
| `Enter` | Open the diff, or fold what the cursor is on |
| `D` | Open the diff, or the whole message when the cursor is on a commit |
| `O` | Open the file and select it in the explorer |
| `X` | Discard changes, twice to confirm |
| `T` | Switch between tree and flat |
| `/` | Search the graph's commits |
| `N` / `Shift+N` | Next / previous match |
| `B` | Pick the history the graph walks |
| `F` / `Shift+F` | Fetch / fetch older history of a shallow clone |
| `P` / `Shift+P` | Pull / push |
| `Left` / `Right` | Fold and unfold a folder, a commit, or a section |
| `Ctrl+X ↑` / `Ctrl+X ↓` | Resize the section the cursor is in |

Diffs open as read-only tabs. In the diff of a change in the working tree, `S` stages the hunk under the caret and `X` discards it, after you confirm with `D`. In a staged change's diff, `U` unstages it. The tab then reads the diff again with the caret on the hunk that took its place. If the file changed after the tab read the diff, Caudra refuses the hunk and reads the diff again.

A diff tab opens on a line diff and switches to the syntax diff when it is ready. Until then, the status row reads `Computing syntax diff…`. A side over 1 MiB, very long lines, a minified file, or a change too large to compare in time keeps the line diff, and the status row says why, such as `Line diff because the change is too large`. A diff opened while others waiting for their syntax diffs hold 64 MiB keeps the line diff too, with `Line diff because other diffs were still being worked out`. A file with no grammar gets no note.

The diff of an `.excalidraw` drawing or an `.xlsx` workbook opens on its change summary instead, the text the agent reads from `drawing.diff` and `sheet.diff`. Until it is ready, the tab reads `Summarizing the changes…`. `Ctrl+X v` switches between the summary and the line diff, and the status row names the other view. Hunk keys work only in the line diff.

Discarding is destructive. On one file it asks for a second press of the same key or a second click of `↺`. On a folder or a whole section it raises a dialog instead, because a row says how many paths it covers and not what is in them.

A file with a merge conflict, marked `!`, opens as a merge tab with the caret on its first conflict. Changes that only one side made are already merged. Each conflict shows its Current lines, from `HEAD`, its Incoming lines, from the commit being merged, and the Result it takes now. The headers name each branch when Caudra can find one.

| Key | Action |
|-----|--------|
| `C` / `I` | Accept Current / Incoming. With both accepted, the Result keeps them in the order you pressed. Press again to take the side out |
| `B` | Accept both, Current first. Press again to clear the conflict |
| `N` / `Shift+N` | Next / previous conflict |
| `M` | Write the Result and stage it, which closes the tab |

`M` needs a side in every conflict. When one side deleted the file, or the file is not text, `M` opens a menu with **Keep Current**, **Keep Incoming**, and **Delete File**. If the conflict changed on disk after the tab read it, the tab reads it again and says so. When the file has no conflict markers left, the tab says that resolving it here replaces the file. A remote workspace has no merge tab yet, so open the file itself to read its conflict markers.

Caudra reads and writes the repository directly with [gix](https://github.com/GitoxideLabs/gitoxide). Only fetch, pull, and push run `git`. Committing and branch operations are not part of this view, so use the terminal or ask the agent.

In a [remote workspace](/docs/remote-workspaces/), the graph shows branch and tag names and the incoming and outgoing rows as it does locally. Fetch, pull, push, and picking the history need a repository on this machine, and the status row says so.

A directory outside a repository says so rather than failing.

## Search

`Ctrl+X 3` searches file contents across the project. The pane has a query field, a comma-separated glob field for narrowing by path, and three toggles.

| Key | Action |
|-----|--------|
| `Enter` | Run the search, then open the file at the match |
| `Ctrl+X i` | Move between the query and the glob field |
| `Ctrl+X c` | Match case |
| `Ctrl+X w` | Match whole words |
| `Ctrl+X r` | Read the query as a regular expression |

The first `Enter` runs the search. Once results are current, `Enter` opens the selected row: a file heading opens the top of the file, a match opens that line. Editing the query or a toggle makes the results stale again, so the next `Enter` searches.

The walk respects `.gitignore` and skips `.git`, binaries, and files above the size limit. Results stream in as they are found and stop at 5000 matches. The pane reports when it reaches that limit.

## Transfer

After attaching to a sandbox, select `TRANSFER` or press `Ctrl+X 4`. The editor area shows local files on the left and sandbox files on the right. Your open editor tabs keep their contents and cursor positions. Local-only sessions and direct Workcell connections do not expose this view. It belongs to [managed sandboxes](/docs/sandboxes/), so it needs `experimental.sandboxes`.

The local root starts at Caudra's current working directory and the sandbox root at the workspace. Change either with `L` or `S`, then Compare. The local root must be an existing absolute directory, and the sandbox root an existing workspace-relative directory. Each pane header shows its root, or offers `L` while no local root is set. A root that cannot be compared is named in the status bar, together with the key that edits it. The sandbox root is relative to the exposed Workcell workspace, not the guest filesystem. A remote conversation path is never used as a local directory automatically. Changing the root pair discards the old review and requires a fresh comparison.

The comparison is one tree, laid out like the Explorer. Each row holds the same relative path in both panes. An entry that exists on one side only leaves a dim `·` on the other, so the rows stay aligned. Folders expand in place. Expanded folders stay open when you compare again, and the cursor returns to the same path or its nearest remaining parent.

Comparison checks content and executable metadata rather than choosing the newest timestamp. Marks on the right of each row:

| Mark | Meaning |
|------|---------|
| `≠` | Content differs |
| `+` | Present only on this side |
| `!` | File and folder type conflict |
| `?` | Not determined, for example on an incomplete side |
| `● n` | Folder with n changed entries below it |

Identical rows carry no mark. A folder with matching names can still contain changed or unreadable files. Ignored, skipped, protected, excluded, symlink, nested-repository, special and unsupported entries are dimmed and labelled with a word badge. An expanded folder that is empty, left out or not fully scanned ends with a note row that explains why. A partly listed folder shows the entries that were listed first.

| Note | Meaning |
|------|---------|
| Ignored by .gitignore | `I` includes ignored files |
| Skipped as a dotfile | `.` includes dotfiles |
| Protected | Never transferred |
| Excluded by a transfer pattern | Matched a configured exclude |
| Symbolic link, nested repository or special file | Never followed or transferred |
| Unsupported | Never transferred |
| Not fully scanned | A scan limit or listing error stopped here. `Enter` compares this folder |
| Contents unknown | That side is incomplete. `Enter` compares this folder |
| Empty folder | Can still be transferred |

`I` compares again with `.gitignore` filtering turned off for this Transfer session. Protected names and configured excludes stay excluded. `.` compares again with dotfiles skipped: every name that starts with a dot is left out, and neither side is listed inside a skipped folder. Dotfiles are shown by default. Neither choice is saved, and both reset when Transfer reopens. A review made under one setting cannot be approved under another.

Large trees can stop at a scan limit. Folders that were listed still compare by content. Entries present on one side only stay undetermined while either side is partial. When the Workcell inventory cap truncates a side, file diffs are refused too. A banner names the incomplete side. A large dot folder, such as a tool cache or a second checkout, can use up the limit before later names are listed. `.` skips dotfiles and leaves the limit to the rest of the tree. `Enter` on a "Not fully scanned" or "Contents unknown" note re-roots both sides to the folder that holds the note. That folder must exist on both sides. `Backspace` restores the previous root pair, including one changed with `L` or `S`.

Select files or folders with `Space`, then press `U` to review an upload or `D` to review a download. Without a selection, the row under the cursor is reviewed. Folder selection includes eligible descendants and empty directories. Skipped entries remain visible. Review requires a complete comparison. One review carries at most 128 paths, counting every file and new folder under a selected folder. A larger selection is refused whole rather than copying only part of it. File/directory type conflicts cannot be overwritten by a transfer.

Empty-directory creation requires negotiated directory-publication support. Local directory publication currently requires Linux and private staging on the same filesystem as the destination, outside the transferred tree. When that support is unavailable, file transfers remain available.

`Enter` on a changed file opens a read-only diff drawn like the editor's diff tabs, with line numbers and syntax colours. `←` and `→` pan a wide diff. Each side reads at most 64 KiB, and a badge marks truncation. Binary files show size, digest and kind per side. Inspecting a file does not authorize copying it. The review lists new files, overwrites and directory creation, and native permissions still apply on both ends.

| Key | Action |
|-----|--------|
| `↑` / `↓`, `j` / `k`, `PgUp` / `PgDn`, `Home` / `End` | Move |
| `→` / `Enter` | Expand a folder or open a file's diff. On a note row, run its action |
| `←` | Collapse, or go to the parent |
| `C` | Collapse all |
| `Tab` / `Shift+Tab` | Focus the local or sandbox pane. A narrow terminal shows one pane at a time |
| `Space` | Select or deselect a file or folder |
| `U` / `D` | Review an upload or download of the selection, or of the row under the cursor |
| `A` | Approve the displayed executable review |
| `=` / `F5` | Compare again |
| `I` | Include or exclude ignored files for this session |
| `.` | Skip or include dotfiles for this session |
| `F` | Show changes only |
| `L` / `S` | Edit the local or sandbox root |
| `Ctrl+U` | Clear the root being edited |
| `Backspace` | Restore the previous root pair |
| `O` | Show the last transfer report |
| `Q` | Reconcile recorded uncertain outcomes. This needs the connection a comparison opens, so compare again if it has closed |
| `X` | Stop the running operation |
| `Esc` | Close the prompt or panel, then leave Transfer |

The sidebar sums up the changes, what the selection would carry each way, and the last transfer report. `Ctrl+X b`, `Ctrl+X -` and `Ctrl+X =` hide and resize it as in the other views. `Ctrl+P` leaves Transfer for the Explorer and opens quick open once cleanup ends.

The mouse follows the Explorer. Click a row to move the cursor, click its marker or double-click a folder to expand it, and click the check column to select. Double-click a file to open its diff. Toolbar buttons run their action, and clicking a pane header edits that root. Clicking a key in the status row presses it. While a root is being edited, the toolbar waits for it to be confirmed or cancelled, and the status row offers the keys that do either.

While a transfer connection holds the editing guard, ordinary editing, saves, source-control mutations and composer submission are blocked across Caudra sessions. Save or discard dirty buffers and let active work settle before connecting. Leaving Transfer cancels its worker and waits for cleanup before returning to editing. External editors and processes are outside this guard.

Transfers do not delete destination-only files or synchronize automatically. Earlier confirmed operations remain applied after a later failure. Unknown outcomes require Reconcile, which queries recorded status without retrying publication. See [reviewed transfers](/docs/sandboxes/#reviewed-file-transfers) for permissions, exclusions, CLI commands and recovery guarantees.

## Sending a reference to the agent

`Ctrl+X Enter` puts what you are looking at into the composer as a [mention](/docs/context/), then closes the workbench so you can finish the sentence. `Send to Composer` in a row's [context menu](#context-menu) does the same for a path you have not opened.

- From the explorer or source control: `@path/to/file`
- From a search result: `@path/to/file:L42`
- From the editor with the cursor on a line: `@path/to/file:L42`
- From the editor with a selection: `@path/to/file:L10-L20`

This sends a reference without requiring you to type the path or line numbers. When you send the prompt, Caudra reads the lines a mention names and puts them in the request, so the agent starts with them rather than calling `file_read`.

## Plans, memory notes, and prompt drafts

Caudra opens its own text here as well. Each tab is named for what it holds, and the status row says the rest: `Plan · <file>`, `Memory · <note>`, or `Prompt · <chat>`.

- **The plan.** `Ctrl+O` or `Ctrl+X o` opens this session's plan in a tab named `Plan`, in Plan or Build, and so does `Ctrl+O` on the plan form. `Ctrl+S` saves your edits. Implementing reads the plan from disk, so while its tab holds unsaved edits, Implement brings the tab back and asks you to save first. The plan form stays up behind the workbench and leaves every key to it. A plan the agent has not written yet has nothing to open, and the status bar says so.
- **Memory notes.** `Enter` on a note in the [`/memory` inspector](/docs/memory/#the-inspector), or a click on a note the `memory` tool shows in the transcript, opens it in a tab named after the note.
- **The prompt draft.** `Ctrl+X e` in the composer opens what you have typed in a tab named `Prompt`, with every folded paste spelled out. `Ctrl+S` puts the draft back in the composer and keeps the workbench open. `Ctrl+X Enter` puts it back and closes the workbench, so you can send it.

The plan and the notes live in the state directory, outside the project, and the explorer lists them under [files outside the project](#files-outside-the-project). When the agent rewrites the plan or saves a note, its tab reloads from that tool call, under the same rules as a [watched file](#when-the-agent-writes-the-same-file).

In a [remote workspace](/docs/remote-workspaces/) the plan and the notes stay on your machine, as documents addressed by reference rather than by path. They open here all the same, and `Ctrl+S` writes them back to where they came from. The plan's status row shows the start of its reference where a local plan shows its file name. A save only goes through when nothing else has written the document since its tab last read it. Otherwise the status bar says the document changed, your edits stay in the tab, and `Ctrl+R` replaces them with the newer copy.

A prompt draft is not a file. Each chat has its own, and a draft only goes back to the composer it came from. Saving one while another chat is in front flashes a reminder, and the tab keeps your edits until you switch back. Leaving the workbench drops a draft with nothing unsaved in it, so the next `Ctrl+X e` starts again from the composer. A draft with unsaved edits stays, and `Ctrl+X e` brings it back as you left it.

## What is remembered

Open tabs, the active tab, the sidebar view, its width, whether hidden files are shown, how the explorer and source control sections were sized and folded, and the [folders you added](#folders-of-your-own) are stored per project directory. Reopening the workbench in the same checkout restores them once per run. Files that have since been deleted are skipped. Diff tabs are not restored, because they are built from the repository rather than read from a path. Prompt drafts are not stored either, and a restored plan tab is named after its file. A workbench on a [remote workspace](/docs/remote-workspaces/) stores no layout.

Two clones of the same repository keep separate layouts.

## Limits

The workbench provides editing beside the agent. It has no language server, completion, split panes, or modal editing, so keep your own editor for those features. Search does not support replacement. Staging is per file. The rendered view is read-only, so edit in the source.

## Keys

Every binding is in the [keybindings reference](/docs/keybindings/) under Workbench, Workbench Explorer, Workbench Editor, Workbench Source Control, Workbench Search, and Workbench Transfer. The editing keys every field shares are under [Text Fields](/docs/keybindings/#text-fields).
