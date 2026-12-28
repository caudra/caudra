---
title: "Worktrees"
description: "Create, open and remove git worktrees, with or without Herdr or Orca."
---

A git worktree is another checkout of the same repository, with its own branch and its own directory. `/worktree` creates, opens, and removes worktrees from inside a session. Caudra treats every checkout of a repository as one project, so checkouts share memory notes and plans, and a session can move from one checkout to another.

Who does the git work depends on where Caudra runs. The commands are the same in every case.

| Where Caudra runs | Who creates and removes worktrees |
| --- | --- |
| A [Herdr](https://herdr.dev) pane | Herdr, which opens each worktree in a workspace grouped with the repository |
| An [Orca](#orca-integration) terminal | Orca, for repositories you added to Orca |
| Anywhere else | Caudra, which runs git itself |

## One project per repository

All checkouts of one repository are one project. Only worktrees registered by the repository share its state. A `.git` file alone cannot claim it. A separate clone is a separate project, even with the same remote.

| Shared by all checkouts | Kept per checkout |
| --- | --- |
| Memory notes and plan documents, under the main checkout's [project state directory](/docs/configuration/#directory-layout) | Sessions |
| Trust in identical project config, as [Trust across checkouts](#trust-across-checkouts) describes | The [scratch directory](/docs/configuration/#directory-layout) |
| | Stored permission rules |

A permission rule can hold absolute paths, so it stays with the checkout where you granted it. To move rules on purpose, use [`caudra permissions rebind`](/docs/cli/permissions/).

A worktree may have notes and plans of its own from an older Caudra release. The first time Caudra starts in that worktree, it copies them into the shared directory.

- Nothing is overwritten or deleted.
- A name that is already taken by different content is kept beside it as `<name>.from-<branch>`.

## The worktree picker

`/worktree` lists every checkout of the repository with its branch, its location, and the number of sessions that work in it. The checkout of the current session is selected.

| Key | Action |
|-----|--------|
| `Enter` | Open the selected checkout |
| `Ctrl+N` | Create a worktree |
| `Ctrl+D` | Remove the selected worktree |
| `Ctrl+R` | Refresh the list |

| Command | Same as |
| --- | --- |
| `/worktree new` | `Ctrl+N` |
| `/worktree new <branch>` | `Ctrl+N`, with the branch named up front |
| `/worktree close`, `/worktree remove` | `Ctrl+D` on the checkout the session works in. Both open the confirmation that closes or removes it. |

You cannot remove the main checkout.

Opening a checkout depends on where Caudra runs:

- Outside Herdr and Orca, every open tab moves into the checkout, as [`/cd`](/docs/commands/) does.
- Inside Herdr, Caudra asks Herdr to open the checkout in its workspace. Herdr focuses the workspace when it is already open.
- Inside Orca, Caudra switches to a terminal Orca has open in the checkout, or opens one there.

## Creating a worktree

Creating a worktree moves the current session into it.

1. Press `Ctrl+N` in the picker, or run `/worktree new`.
2. Type the branch name, or leave it empty to have one generated. `/worktree new <branch>` skips this step.
3. Press `Enter`. The form opens with `Create worktree` selected.
4. To change a field, select it and press `Enter`. Finishing an edit returns to `Create worktree`.
5. Press `Enter` on `Create worktree`.

| Field | Meaning |
|-------|---------|
| `Branch` | The branch to check out. An existing branch is checked out as it is. Leave it empty to have one named for you. |
| `Start at` | A branch, tag, or commit of the current checkout. The default is `HEAD`. |
| `Carry uncommitted changes` | Shown only when the current checkout has changes. |

The session keeps its history but leaves directory permissions behind:

- It works in the same subdirectory there when that subdirectory exists, and otherwise at the worktree root.
- The session ID, the conversation, and the plan stay the same.
- Permissions approved for the conversation and YOLO mode are detached, because you granted them for the directory the session left.

Caudra checks that the session can [move](/docs/sessions/#moving-sessions-to-another-directory) before it creates anything. A pending revert in this session blocks creation, and so does a pending file revert in another session in the same directory. The notice names that session. Unrevert there or send it a prompt, then try again.

### Carry uncommitted changes

Uncommitted changes move through `git stash`: from the current checkout into the new worktree, so they leave the current checkout.

- Carrying works only when the worktree starts at `HEAD`, the one commit where the changes are sure to apply.
- If applying fails anyway, the changes go back to the current checkout and Caudra keeps the worktree.

### Where the new worktree opens

In Herdr and Orca, Caudra opens a new pane or terminal for the worktree. Elsewhere the session continues in place.

| Where Caudra runs | Worktree and branch | Where the session continues |
| --- | --- | --- |
| Outside Herdr and Orca | Git creates `<directory>/<repository>/<branch>` under `worktrees.directory`, with the branch turned into one path component. A generated branch name starts with `caudra/`. | The same Caudra, which reloads the project config in the worktree. See [`[worktrees]`](/docs/configuration/#worktrees). |
| Herdr | Herdr creates the worktree and a workspace grouped with the repository's own. Herdr names the branch when you leave it empty. | The root pane of the new workspace. Caudra labels that pane and its Herdr tab with the branch. |
| Orca | Orca creates the worktree and lists it in its sidebar. When you leave the name empty, Caudra generates one starting with `caudra/`, and Orca may adjust it. When Orca does not know the repository, git creates the worktree as it does outside Orca, and the notice says so. | A new Orca terminal in the worktree, titled with the branch |

In Herdr and Orca, the session's tab closes in the current pane or terminal. When that tab was the last one, Caudra exits and the pane returns to its shell. If Herdr cannot start the session in the new pane, Caudra stays open with a fresh session and shows the command that resumes it.

### Worktrees the agent adds

An agent can also run `git worktree add` in its shell. The [web UI](/docs/serve/projects/) lists it under the checkout the agent was working in at the time.

## Closing a worktree

Closing returns work and sessions to the main checkout before removing the worktree. In the removal confirmation, choose `Bring the work back to <main>, then remove`. The option names the main checkout and describes what comes back.

```mermaid
flowchart TD
  A{Branches diverged?} -->|yes| X[Merge or rebase first]
  A -->|no| B{Uncommitted worktree changes?}
  B -->|no| F[Close the worktree]
  B -->|yes| C{Main checkout ahead?}
  C -->|yes| Z[Commit in the worktree first]
  C -->|no| D{Main checkout clean?}
  D -->|no| Y[Commit or stash in main first]
  D -->|yes| F
```

If closing is unavailable, the confirmation explains why:

| Reason | What to do |
| --- | --- |
| Each branch has commits the other lacks | Merge or rebase the worktree branch first |
| The main checkout is ahead and the worktree has uncommitted changes | Commit the changes in the worktree first |
| Both checkouts have uncommitted changes | Commit or stash the main checkout's changes first |

When you close a worktree:

- Caudra fast-forwards the main branch if it lacks commits. It never creates a merge commit or rebases.
- Uncommitted changes return through `git stash` after sessions move, only to a clean main checkout at the worktree's commit.
- Sessions move back as they do for a [removal](#removing-a-worktree).
- If the changes still do not apply, they stay in the worktree, Caudra keeps the worktree, and it says why.
- Caudra keeps the branch, so `git branch -d <branch>` deletes it once you no longer need it. Orca deletes it itself, because the fast-forward leaves it fully merged.

## Removing a worktree

Removing deletes the worktree and keeps its branch, except [inside Orca](#orca-integration). When the worktree has uncommitted changes, the confirmation offers two ways forward:

| Choice | Effect |
| --- | --- |
| `Stash uncommitted changes, then remove` | Saves the changes with `git stash`. Every checkout of the repository shares stashes, so `git stash apply` brings them back in any of them. |
| `Discard uncommitted changes and remove` | Removes the worktree with `--force` |

Sessions that work in the worktree move back before it goes, to the same subdirectory of the main checkout when it exists, and otherwise to the main checkout root.

Caudra keeps the worktree, stashes nothing, and says why in these cases:

- A session cannot [move](/docs/sessions/#moving-sessions-to-another-directory). Caudra checks every session before it stashes, merges, or removes anything.
- Another tab of the same Caudra that works in the worktree is running a turn. Tabs that are idle save, move to the same place in the main checkout, and keep their sessions. A tab that cannot move closes.
- Another Caudra process has a session open in the worktree. Caudra names that session.

### Removing inside Herdr or Orca

Inside Herdr, closing or removing a worktree also closes its workspace. When the current pane is in that workspace:

- Every session open in Caudra continues in a tab of its own in the repository's workspace, or in a new workspace when the repository has none open.
- Each tab is labelled with its session's title. The focused session's tab opens last, so it keeps the focus.
- Caudra then exits and finishes the removal.
- If a session cannot start in its tab, Caudra keeps the worktree and shows the command that resumes it.

Inside Orca, Orca removes the worktree.

- When the current terminal is in that worktree, every session open in Caudra first continues in a terminal of its own in the repository's main worktree, and Caudra exits.
- Orca deletes the worktree's branch when it is fully merged, so removal keeps only unmerged branches.

## Moving back after a removal

A worktree can also be removed outside Caudra, by `git worktree remove`, by Herdr, or by deleting the directory and pruning. Caudra moves the sessions left behind at these moments:

- when Caudra starts in the repository
- when `/sessions` or `/worktree` opens
- when `caudra --session <id>` resumes a session from a removed worktree

A session goes to the first of these that applies:

1. The checkout git moved the worktree to, if it was moved instead of removed
2. The same subdirectory of another checkout
3. The main checkout root

A session that another Caudra process has open stays where it is until a later pass finds it free. Usage recorded in the worktree stays with it, so [`/usage`](/docs/token-economy/#lifetime-spend) still lists the removed worktree under its project.

## Sessions in other checkouts

`/sessions` lists the sessions of the current directory first, then one section for each other checkout of the repository. Opening a session from another checkout depends on where Caudra runs:

- Outside Herdr and Orca, the tabs move into its checkout, as `/cd` does, and the session gets focus.
- Inside Herdr, Caudra opens the checkout in its Herdr workspace and resumes the session in a pane there. When another Caudra process already has the session open, Caudra only focuses the workspace.
- Inside Orca, Caudra resumes the session in a new terminal in that checkout.

See [Sessions](/docs/sessions/#moving-sessions-to-another-directory) for other ways to move sessions.

## Trust across checkouts

A checkout inherits trust that you granted at the same place in another checkout of the repository when the trusted content is identical. Inheritance works in both directions between the main checkout and its worktrees.

- It covers project permission config, project MCP servers, and the experimental [project `init.lua`](/docs/plugins/#project-trust) with its Lua modules.
- Caudra compares each kind separately, so an edit in one checkout needs fresh trust there and leaves the other checkouts trusted.
- Git copies no ignored files into a new worktree. MCP servers that read variables from `.caudra/.env` start without them there until you copy the file.
- Grants stay on the exact path where you made them.
- Revoking trust in any checkout also revokes it at the same place in every other checkout.

## What the model sees

In a linked worktree, the environment block the model receives names the branch and the main checkout, for example `- Git worktree: branch feature/login, linked to /work/app`.

When a session moves to another directory, Caudra tells the model the old and the new working directory once, together with the new environment. Without this, paths from earlier in the conversation would point at the wrong files.

Inside Herdr or Orca, the agent gets a skill and the pane's variables:

| | Herdr | Orca |
| --- | --- | --- |
| Skill in the [`skill` tool](/docs/skills/) | `herdr`, the output of `herdr --skill`, so it matches the installed Herdr release | `orca`, the output of `orca skills get orca-cli` |
| Variables shell commands get | The ones Herdr sets in the pane, such as `HERDR_ENV` and `HERDR_PANE_ID` | The ones Orca sets in the terminal, such as `ORCA_TERMINAL_HANDLE` and `ORCA_WORKTREE_ID`. Orca's hook and launch tokens and its cloud credentials are never passed on. |
| Suggested permission pattern | Keeps three words: approving `herdr pane read w1:p2` offers `herdr pane read *` | Keeps three words: approving `orca terminal send --terminal t1` offers `orca terminal send *` |

A skill named `herdr` on disk takes precedence over the built-in one.

## Herdr integration

Caudra detects Herdr from the environment Herdr gives every process it starts in a pane. Besides worktrees, Caudra reports these to Herdr:

- the agent state, with the prompt that blocks it, such as `Permission requested: shell`
- the title of the focused session, the model, and the context usage, shown in the Herdr sidebar
- the command that resumes the focused session, `caudra --session <id>`

After a Herdr restart, Herdr runs that command in the restored pane, so the focused tab comes back. Other tabs stay available in `/sessions`.

- Caudra names the pane's tab after the focused session while the tab still shows its number, as [Tab names](/docs/sessions/#tab-names) describes.
- A fork opens in a new Herdr tab with a Caudra of its own, as [Forks in Herdr and Orca](/docs/sessions/#forks-in-herdr-and-orca) describes.
- While native Herdr reporting is active, Caudra sends no [OSC 7501 pane status](/docs/notifications/#persistent-pane-status).
- See [CLI](/docs/cli/) for how reporting works and [Notifications](/docs/notifications/#herdr) for how notifications change inside Herdr.

## Orca integration

Caudra detects [Orca](https://github.com/stablyai/orca) from the variables Orca sets in each terminal, `ORCA_PANE_KEY` or `ORCA_TERMINAL_HANDLE`. Herdr running inside Orca counts as Herdr.

- Besides worktrees, Caudra reports the agent state, the model, and the label of the blocking prompt. See [Notifications](/docs/notifications/#orca) for what the report contains and how notifications change inside Orca.
- The window title carries the session title, which Orca shows on the terminal's tab until you rename it. See [Tab names](/docs/sessions/#tab-names).
- Orca cannot restore a Caudra terminal after a restart. Your sessions stay available in `/sessions` and through `caudra --session <id>`.
- A fork opens in a new terminal in the current worktree, as [Forks in Herdr and Orca](/docs/sessions/#forks-in-herdr-and-orca) describes.
