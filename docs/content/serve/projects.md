---
title: "Projects and worktrees"
description: "How Caudra Serve lists projects and Git worktrees, and how to add, create, and remove them."
---

Caudra Serve lists directories you add and those where saved or open server sessions work. Added projects survive restarts until you remove them. Starting or opening a session outside listed projects refreshes the list so you can use its files before the first prompt.

| Directory | Project and worktrees |
| --- | --- |
| Anywhere in a Git repository | One project named after the main checkout. The main checkout comes first, then linked worktrees, each with its branch and sessions. |
| Bare repository | Project named after the repository directory, with linked worktrees only |
| Submodule | Main checkout of a separate project with its own linked worktrees |
| Outside Git | Separate project without worktrees |

Branch switches and worktrees added or removed through Git or `/worktree` appear immediately on open pages. A directory deleted outside Git disappears on the next list refresh.

## The projects list

Select `All projects` or the current name beside `Graph` in the sidebar to see each project's checkouts. When two projects share a name, each row adds the name of the folder that holds it.

If you have several spaces, the [space switcher](/docs/spaces/web/#switch-spaces) narrows the list to projects in or shared with the selected space or any space inside it.

- A project with one checkout shows its branch beside the project name. If the project and checkout have separate saved tabs, use `Show project tabs` or `Show checkout tabs` in the row menu to switch.
- For several checkouts, the number beside the branch icon counts them all. Expand the project to see the primary checkout and linked worktrees. Inactive projects start folded. This browser remembers which ones you open or fold.
- Pick a project to see [sessions](/docs/serve/chat/#pick-a-project-or-worktree) across its checkouts or a worktree to see just its sessions. As you scroll, the machine, project and parent worktrees stay at the top as space allows.
- Pick `Sessions` to return to the session list without changing projects.
- `Graph` and `Overview` use the picked row, as [Layout](/docs/serve/web-ui/#layout) describes.
- Use `New session` on a project or linked worktree to start a session there. Hover or focus the row to show its buttons with a mouse or keyboard.

Open `⋯`, right-click, or touch and hold for row commands.

| Command | Result |
| --- | --- |
| `New worktree…` | Ask for a branch, [create a worktree](#create-and-remove-worktrees), select it, and start a chat there. |
| `Open board` | Open the repository's [board](/docs/board/). |
| `Copy path` | Copy the directory path. |
| `Move to another space…` or `Share with another space…` | [Move or share a project](/docs/spaces/web/#move-or-share-what-a-space-holds) when you have several spaces. A project shared with the selected space offers `Stop sharing` instead. |
| [`Publish to`](/docs/integrations/#publish-a-project) | Publish a project without a remote on a connected host. |
| `Remove…` | Confirm [worktree removal](#create-and-remove-worktrees) or [project removal](#remove-a-project). For projects, review which sessions archive and which terminals, browser tabs, and page tabs close. |

A refusal stays on the row until dismissed. Select a link in the refusal or removal dialog to close the dialog and open the relevant chat or file diff, or bring a terminal, browser page, or tab forward in its project or worktree.

### Session status and worktree groups

Project rows count sessions across all checkouts, and worktree rows count their own.

The arrow before a row's name hides the rows under it: a project's checkouts, or the worktrees under a worktree. This browser remembers the choice.

- The arrow only folds, and never picks the row.
- While its worktrees are hidden, a worktree row's marks count their sessions too.
- A row stays highlighted while the picked row is hidden under it. Picking a hidden worktree shows it again.

| Mark | Meaning |
| --- | --- |
| [Status icon](/docs/serve/events/#session-status) | Most pressing status, with `Done` ahead of `Working`. A count appears for multiple sessions with that status. |
| Robot and count | Running subagents |
| Dot | Running shell commands |

`Needs you` and `Working` above the project switcher include sessions outside the picked row. In the [collapsed sidebar](/docs/serve/web-ui/#collapsed-sidebar), their session icons follow the folder button.

When a session runs `git worktree add` in its shell, the new worktree's row has a chip with that session's status icon. Click the chip to open the session. The same Git hook [credits commits](/docs/serve/changes/#session-marks-and-commit-credit) to sessions.

- A worktree a session adds appears under the linked worktree where that session worked. A subagent counts as its parent session.
- Worktrees created from the main checkout, by hand, or by a since-deleted session appear directly under the project.
- Recreating a worktree at the same path loses the original credit. Caudra records no session for `git worktree add --no-checkout` or `--orphan`.
- With Git older than 2.54, credit misses other repositories and scripts whose command lacks the words `worktree add`.

### Add a project

Select `+` beside `All projects`, or beside a machine's name once a node is paired, to open the folder browser. In an empty sidebar, choose `Add project`.

1. Start at home or, if excluded, the machine's first allowed root. Buttons above the list jump to home, allowed roots, and folders containing projects.
2. Open a folder or type a path. A branch icon marks repositories and `Project` marks listed folders.
3. Choose `Add` for the displayed folder or hover or focus a row to add that folder. `Open` selects an existing project. A refusal leaves the browser open with the reason.

| Control | Action |
| --- | --- |
| Path field | Start with `~` for home. `Tab` completes a name or common prefix. `Enter` opens the path. `Add` opens a typed path first and adds it only if the server can list it. |
| Arrow keys, `Home`, `End` | Move between folders. Click or press `Enter` to open one. |
| `Up` or `Backspace` in the list | Open the parent. Click a path segment to go farther up. |
| `Show hidden` | Include dot folders. This browser remembers the choice. Inside a dot folder such as `~/.config`, hidden folders appear regardless of the setting. |
| `Create and add` | When a typed path is missing, create the folders and add the last one. |
| `New folder` beside `Up` | Name and create a folder here. |
| `Initialize a git repository` | On by default for folders Caudra creates. Adding initializes Git unless inside another repository. |
| `Clone from a service` in the footer | With a connected repository service, open the clone form with `Parent directory` set to this folder. `Browse…` there reopens the folder browser. |

## Create and remove worktrees

Use `New worktree…` in a repository's `⋯` menu to create a branch and directory under `worktrees.directory`, as [`/worktree`](/docs/worktrees/#creating-a-worktree) does outside Herdr and Orca.

- Leave the branch blank for a generated `caudra/` name. The starting point defaults to `HEAD` unless you specify a branch, tag, or commit.
- To [remove a linked worktree](/docs/worktrees/#removing-a-worktree), confirm `Remove…` on its row. Removal keeps the branch but deletes ignored files such as `.env` and `node_modules`, as `/worktree` does. You cannot remove the main checkout.

### Where sessions move

Removal moves the worktree's saved sessions out of it, including sessions opened through a symlink or in a directory deleted since.

- A session moves to the same directory in the main checkout, or to the main checkout itself when that directory does not exist.
- A session in a bare repository's worktree moves to the repository's own directory.
- A server started with `--ephemeral` moves only its own sessions and leaves saved sessions in place.

### If worktree removal fails

The server refuses removal under these conditions. While removal runs, attempts to open sessions or start terminals there, even through symlinks, return an error.

| Reason | What to do |
| --- | --- |
| Uncommitted changes | Commit, stash, or discard them. Untracked files count even when the repository's Git config hides them. Ignored files do not count. The refusal names the first ten files and counts the rest. |
| A session there is starting, running a turn, waiting for an answer or approval, or open in another Caudra | Let the turns finish, or close the sessions. The server closes none of the sessions there. The refusal names the first ten and counts the rest. A server started with `--ephemeral` also refuses while one of your saved sessions there is open. |
| A session there does not close within 30 seconds | Remove the worktree again once the session has stopped. The refusal names each such session, saved or not: by name alone when it is busy, followed by `still stopping` when it closed but has not stopped, or by `still open` when the server cannot tell in time. |
| Open browser terminals started in or below the worktree, including through symlinks | Close the counted terminals, even when their shells exited. A terminal that entered later with `cd` does not block removal and loses its directory. |
| Removal already underway | Wait for it to finish. |
| Server stopping | Retry after the server restarts. It creates no worktree while stopping either. |

### Reopen a closed chat

Before removal the server closes its idle worktree sessions. The page says `This chat closed so its worktree, <name>, could be removed.`

- The prompt box takes nothing until you choose `Reopen` or select the chat in the sidebar, which opens the session from the directory it moved to. When the removal was refused after the chat closed, because a file changed meanwhile or a session there is open in another Caudra, the session opens where it was. A new chat the server has not saved yet also opens where it was.
- For a session still stopping, `Reopen` says so and opens the session where it was once it has stopped. For a session whose stop failed, it says why.
- A page that was disconnected while its chat closed, or whose chat failed to open, asks the server where the session works now when it reconnects and when you select the chat in the sidebar.
- If the worktree is gone but the server reports that sessions could not move, list the projects again to move them. This also moves a session opened through a symlink to the worktree, unless the symlink leads to a directory that exists by then.
- A session another Caudra opens in the worktree during removal stays in the removed directory until that Caudra closes it. It moves out the next time the projects list loads.

## Remove a project

Confirm `Remove…` on a project row to unlist the project and its worktrees while keeping files and branches on disk.

The server refuses, and changes nothing, while a session there is busy, open in another Caudra, or slow to close, as for a [worktree](#if-worktree-removal-fails). It also refuses while a terminal there is still starting. Other listed projects inside the removed one, such as repositories in a home folder you added, keep their sessions and terminals.

| Affected item | Result |
| --- | --- |
| Sessions | The server closes its idle sessions and archives project sessions. Pages showing them return to the session list. |
| Terminals and [browser](/docs/serve/browser/) | Terminals started there close and the project browser stops. |
| Tabs on every page | Project files, diffs, graphs, commits, merges, browser tabs, and chats close. |

Adding the project again, opening a session there, or unarchiving or saving one of its sessions restores the listing.
