---
title: "Spaces"
description: "Keep projects, agents and spending apart, and decide once what the agents of a space may use."
---

A space holds projects and what their agents work with, such as memory, computers, topics and secrets. You set the [limits](/docs/spaces/limits/) of a space once: the tools and websites its agents may use, the models, and what they may spend. The agents then work without asking you, stay within those limits, and see nothing of other spaces unless you share it.

You can use Caudra without spaces. Everything belongs to the space `General` until you create another one, and `General` starts without limits.

## When to use a space

| You want to | Set up |
| --- | --- |
| Decide once instead of approving calls all day | A space with limits. New spaces start in YOLO, so agents stop only at a limit or at a rule of yours that denies the call. |
| Keep the work for a client apart | A space with its own projects, memory and [provider accounts](/docs/spaces/limits/#limit-provider-accounts) |
| Work on several repositories as one product | One space with all of them |
| Let a group of agents run on its own | An inner space with tighter limits and a budget |
| Cap what all agents together may spend | A budget on the baseline of all spaces |

## Create a space

`caudra space new` creates a space, and `caudra space move` puts projects into it:

```bash
caudra space new Acme --budget 20/day
caudra space move project acme-api Acme
caudra space new Release --in Acme --limits release.toml
```

In the web UI, choose `Settings` > `Spaces` > [`New space`](/docs/spaces/web/#create-a-space-on-the-page).

A new space starts in YOLO and has no limits of its own. `--mode ask` or `--mode auto` picks another [permission mode](#permission-mode-of-a-space). `caudra space show Acme` lists what holds in a space and from which level it comes.

## What belongs to a space

Everything in this table has one home space. Without a choice of yours, that is `General`.

| Thing | Notes |
| --- | --- |
| [Projects](/docs/projects/) | Their sessions, [boards](/docs/board/), notes and browser profile come along when you move a project. |
| [Memory collections](/docs/memory/global/#collections-and-spaces) | A collection shown everywhere is shown in every project of its space. One that shows only in certain projects moves once all of them are in the same other space. |
| [Computers](/docs/computers/) | An agent that creates a computer creates it in its own space. |
| [Named browser profiles](/docs/spaces/computers/#browser-profiles-of-a-space) | A new profile belongs to the open space in the web UI or to `General` from the command line. |
| [Agents](/docs/messaging/#messaging-and-spaces) and their topics | Two spaces can each have an agent or a topic called `builds`. |
| [Apps](/docs/apps/) | An app runs under the limits of its own space and of the agent that calls it. The space of the caller pays. |
| [Saved secrets](/docs/secrets/) | A secret belongs to the space it was saved in. |

What you write in your own config files reaches every space. That includes the global `AGENTS.md` and `[agent.shell_env]`.

## Share something with another space

A share lets agents of another space use something, or only read it. It stays in its home space.

```bash
caudra space share memory house-style Acme
caudra space share project design-system Acme
caudra space share project design-system Acme --stop
```

- A memory collection is shared for reading unless you add `--use`. Everything else is shared for use unless you add `--read`. For a saved secret there is no difference, because commands in the other space receive its value either way.
- Sharing works for one space at a time. Spaces inside that space need a share of their own.
- When you move something to another space, the spaces it is shared with keep their access. Only a saved secret loses its shares.
- When you stop sharing, running agents lose access from their next call on. The `AGENTS.md`, skills, slash commands and MCP servers of a project folder no longer reach them from their next turn on.
- Sharing one agent of an inner space gives other agents a way to ask for work there. The shared agent keeps working under its own limits. An agent that you share for reading only shows up in their lists. They cannot write to it.

## Spaces inside spaces

A space can hold other spaces, up to eight levels deep. Limits pass down: an inner space can only be tighter than the space around it, and what it spends counts there too.

Contents do not pass down or up. Agents of an inner space do not see the projects, memory or agents of the outer one, and agents of the outer space do not see into the inner one, unless you share something. You see all of it.

## What agents of a space cannot see

Agents reach only their own space and what is shared with it, in every part of Caudra:

- Other agents, messages, topics and broadcasts
- Earlier sessions, their history, summaries and saved outputs
- Memory, boards, apps and saved secrets
- Computers and browser profiles
- Folders of projects that belong to other spaces, and the directories where Caudra keeps its state, data and cache
- Temporary files. Each space has its own scratch directory, unless you set `TMPDIR` in `[agent.shell_env]`.

Something hidden looks the same to an agent as something that does not exist, with two exceptions. A name that another space uses for an app, a memory collection or a computer is refused as taken. A closed folder is refused as not open to the space. You can still see the sessions that need you across all spaces.

These rules decide which folders an agent can open:

- A project folder the space may use is open as a whole, including other repositories inside it. A folder inside it that you [bound](/docs/projects/#bound-by-you-bound-by-evidence) to a project of another space stays closed.
- A folder that belongs to no project is open to every space. A skill or slash command in it is also offered to agents that work in a folder below it, unless that folder is part of a repository.
- With the file tools, agents cannot make a repository or a project marker inside a folder that belongs to another space, or around one. This also holds for a project that is shared with them.
- Agents in `General` can open the folders of every project, as they could before you created a space. Caudra's config and logs are open to them only. If a setting such as `mcp.toml` is a link, only they can open the file it leads to.
- Where a space allows [file changes only in projects](/docs/spaces/limits/#allow-file-changes-only-in-projects), its agents only read in a folder that belongs to no project. When `General` has this limit, its agents also only read in projects of other spaces, except those shared with `General` for use.
- Every space can read your global skills, slash commands and document templates. Agents outside `General` can change them only where they lie in a project folder their space may use.
- Caudra's state, data and cache directories are closed to every space, `General` included. While `General` is your only space, they close as soon as you set a limit.
- A search is refused when a closed folder lies below the place it starts from. The agent is told to search a narrower one. This also happens in your home directory, because Caudra keeps its state below it.
- A project folder that you moved or renamed yourself counts as a folder without a project until a session opens there.

### Spaces and your shell

The separation covers what agents do through Caudra's own tools. A command in the host shell runs as you, so without a limit it can read any file you can read.

- In a space whose agents must not get around the separation, block the `shell` tool and let them run commands in a [computer](/docs/computers/).
- If agents only need to look around on this machine, [allow only commands that read](/docs/spaces/limits/#allow-only-commands-that-read). Such commands open only what the file tools may open.

## Which space a session works in

A session works in the space of its folder's project. A folder without a project of its own belongs to the project folder around it that you bound, and otherwise to `General`.

- `caudra --space Acme` picks a space for a folder that has no project, or whose project is shared with that space.
- A repository that is new to Caudra becomes a project of the space where a session first opens it. `caudra --space Acme` puts it into `Acme`, and `caudra` alone into `General`. Inside a project folder that you bound, it joins the space of that project instead. On a machine that a hub manages, a repository with a [project marker](/docs/projects/#the-project-marker) gets the space that its project has on the hub.
- A folder that already has notes or board cards in `General` stays there, unless it [joins a project of the hub](/docs/projects/#hubs-and-nodes) when you link its machine.
- When a folder matches a project of another space only by its remote or its marker, Caudra [asks you once](/docs/projects/#the-space-of-a-project) whether it belongs to that project. A headless run stops with an error instead.
- Forks, subagents, sessions that agents start and fresh sessions that implement a plan stay in the space they came from.
- `/cd` moves a session only into folders its space may use.
- A `caudra` that an agent starts in its shell works in the space of that agent.

When you move a project, the sessions of its former space move along, those in its subfolders too. Sessions of other spaces that worked on the shared project stay where they are. Apart from that, a session changes its space only when you [delete the space](#move-or-delete-a-space). If a session is open in a tab while it moves, its MCP servers keep running until you open it again.

## Permission mode of a space

A space can set the [permission mode](/docs/permissions/) its sessions start in. New spaces start in YOLO, and `General` leaves your own setting in place. The first of these that is set decides:

1. `--yolo` or `--auto` when you start Caudra
2. The mode you chose for the session earlier
3. The mode of the space
4. `always_yolo` or `always_auto` in your configuration

A session takes the mode when it starts or is opened again. An inner space does not take over the mode of the outer one. The highest mode a [linked machine](/docs/serve/node-settings/) allows still applies.

## Pause a space

Pausing a space stops its running turns, subagents and background commands within a few seconds, and nothing starts in it by itself. `caudra space pause Acme` pauses a space and every space inside it, and `caudra space resume Acme` lets them work again.

- When you resume the space, turns that were cut go on by themselves. Messages you sent during the pause are answered then. Neither happens if you set [`resume_interrupted`](/docs/sessions/#agent-resume-interrupted) to `ask` or `off`.
- A turn [in a computer](/docs/spaces/computers/#sessions-in-a-computer-of-a-space) never goes on by itself.
- Subagents and background commands do not start again. Their agent is told that they stopped.
- [Hooks](/docs/hooks/#pause) and [app triggers](/docs/apps/triggers/) skip what comes in during the pause.
- Terminals you opened and commands you ran with `!` keep running, and so do programs an agent left running inside a computer.

## In the terminal

`/space` lists your spaces and shows what each one spent of its [budget](/docs/spaces/limits/#set-a-budget), or what it spent this month without one. The space your session works in is marked `current`.

- `Enter` pauses the selected space, or resumes it if it is paused. Caudra asks you first, because both also reach the spaces inside it. Press `y` to confirm.
- Type to search the list. `Ctrl+R` reads it again.
- For everything else, such as limits and budgets, use [`caudra space`](/docs/cli/spaces/).

The status bar names the space of your session after the mode, as `[Release]`. A paused space shows as `[Release: paused]`. Hover over the name for the full path and for the space that is paused. Click it to open the list. The name appears once you create a second space, set a limit or pause a space. A tab you opened with [`/attach`](/docs/commands/) shows none.

## In the web UI

With only `General`, the sidebar lists the [pages](/docs/spaces/web/#pages-of-a-space) under `Workspace`. Once you have a second space, use the switcher at the top to choose one. Choose `All spaces` to see everything together or `Manage spaces…` to compare limits, spending and session counts.

- The [session list](/docs/serve/chat/#pick-a-project-or-worktree) includes the open space and its inner spaces. Switching spaces leaves an open chat in its original space.
- `Needs you` and `Working` show sessions from every space. With several spaces, they name each session's space. Other [session rows](/docs/serve/chat/#session-rows) leave out the selected space's name.
- A new chat uses the open space if it can use the project or if the folder has no project. Otherwise it uses the project's space. When several spaces can use the folder, choose one beside the folder name.
- When a space blocks something, the chat names the space and offers to [allow it](/docs/spaces/limits/#allow-something-from-a-chat).
- When several spaces have the same name, the web UI shows their paths, such as `Acme/Release`.

## Move or delete a space

- `caudra space set Release --in Client` moves a space into another one, and `--name` renames it.
- `caudra space delete Release --into Acme` deletes a space and gives everything it held to another one, with its sessions and the spaces inside it.
- `caudra space history` lists who changed what and when. In the web UI, [`Activity`](/docs/spaces/web/#see-who-changed-a-space) also lets you undo a change.

When you delete `Release` into `Acme`:

- What `Release` spent counts in the [budget](/docs/spaces/limits/#set-a-budget) of `Acme`.
- `Acme` gets nothing that other spaces shared with `Release`.
- The [webhook tokens](/docs/messaging/programs/#webhooks-and-machine-senders) of `Release` reach `Acme`. Revoke those you no longer want before you delete the space.
- If `Acme` already has a saved secret of the same name, it keeps its own and the other one is deleted. When you delete a space into `General`, a variable of the same name in [`[agent.shell_env] set`](/docs/secrets/#session-and-remembered-secrets) counts as such a secret. Caudra also stops sharing the saved secrets of `Release` with other spaces.
- If `Acme` already has an inner space, a persistent agent, a topic or a [consumer group](/docs/messaging/topics/#consumer-groups) of the same name, Caudra names it and deletes nothing.

`General` and the baseline of all spaces cannot be moved, renamed or deleted. The baseline cannot be paused.

## Spaces on linked machines

The hub that [manages](/docs/serve/nodes/#manage-a-node) a linked machine also decides about its spaces. The machine keeps a copy and enforces it, also while it is offline.

- A machine that already has spaces, limits, a paused space or a permission mode for `General` does not take the spaces of a new hub. Delete or reset them there before the hub manages it. `caudra space set General --limits none --mode none` resets `General`.
- Change spaces on the hub. Changes on the web page reach linked machines at once, changes from a terminal within about a second.
- When you move a project on the hub, its sessions move along on every machine that the hub manages. An offline machine follows once it is connected again. On a machine that the hub did not manage when you moved the project, or that had spaces or limits of its own, the earlier sessions stay where they are.
- Apps, browser profiles and saved secrets belong to each machine, so you move and share those there.
- Once you have a second space, a limit or a pause, the hub opens sessions only on machines that it manages, that run a version which knows spaces and every limit you set, and that have no spaces or limits of their own. The hub ends its sessions on the other machines, and its agents cannot use the computers there. You can still open the files, terminals and computers of those machines.
- A machine that the hub manages keeps the accounts and MCP servers that the hub [lends](/docs/serve/hub/) it, also when it runs an older version or has spaces of its own. Sessions that you start on such a machine use them outside the limits and budgets of the hub.
- A budget counts what all machines spend. An offline machine can spend what remained when it last synced, and other machines can spend that amount too.
- When you stop managing a machine, its spaces stay there. All but `General` are paused: you can read their sessions, and they run again once you resume the space. `General` keeps its limits.
- Values that the hub lends to a machine reach only `General` there. For another space, save the secret in that space on the machine.

## Copy spaces to another setup

`caudra space export` prints the names, modes and limits of all spaces, and `caudra space import` creates or updates spaces from such a file. Projects and other contents are left out because their IDs differ between machines.
