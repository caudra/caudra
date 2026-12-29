---
title: "Spaces in the web UI"
description: "Switch spaces, move or share projects, check access, and set limits and budgets in the web UI."
---

With only `General`, open the pages under `Workspace` in the [web UI](/docs/serve/web-ui/) sidebar. There is no space switcher and the pages show no space names.

`Settings` > `Spaces` lists `General` from the start. Choose `New space` there to move selected projects into another [space](/docs/spaces/), or `Limits` to set the baseline for every space.

## Switch spaces

Once you have a second space, use the switcher at the top of the sidebar to search by name. It shows the open space, such as `Acme / Work`. The pages under `In this space` follow your choice. Choose `All spaces` to see the pages under `In all spaces`.

| Where you switch | What changes |
| --- | --- |
| Chat | The chat stays open in its original space. |
| Note, computer or app | The page opens the corresponding list in the new space. |
| [Sessions](/docs/serve/chat/#pick-a-project-or-worktree) | The list includes inner spaces. `Needs you` and `Working` always show sessions from every space with their space names. |
| Phone | Tap the space name in the page header or open the sidebar. Tap the heading above the pages to unfold them. On a desktop they start open. |

## Pages of a space

Each list shows what belongs to the space and what other spaces share with it. Links such as `2 in Work` and `4 more in other spaces` open an inner space or the full list. With only `General`, you already see the full lists.

| Page | What you can do |
| --- | --- |
| [`Memory`](/docs/memory/global/#the-memory-page) | Search `Project notes` and `Collections`. Choose `All spaces` to switch machines or see the activity of every collection. |
| [`Agents and topics`](/docs/messaging/web/) | Create agents and topics, check messages and work, and manage `Webhooks`. Choose `All spaces` for `Overview`, `Inbox` and `Map`. |
| [`Computers`](/docs/computers/) | Start computers on the hub or a linked machine. Choose `All spaces` for `Templates` and `Firewalls`. |
| [`Apps`](/docs/apps/page/) | Open an app or check its runs and triggers. |
| [`Secrets`](/docs/secrets/#manage-secrets) | Manage secrets and move or share [named browser profiles](/docs/serve/browser/#browser-profiles). For variables, open `Settings` > `Manage` > `Variables`. |
| [`Limits and budget`](#change-a-limit) | Set what agents may use and spend. The sidebar shows spending beside the page name when there is room. |
| [`Activity`](#see-what-a-space-used-and-blocked) | Check what sessions used, what limits blocked and who changed the space. |

New collections, [agents and topics](/docs/messaging/web/#message-agents-as-you), webhook tokens, computers, secrets and named browser profiles belong to the open space. Under `All spaces`, choose `Space` in the form.

A copy of a computer stays in the original space unless you choose another. A [new chat](/docs/serve/chat/) offers a choice when several spaces can use its folder.

## Read the tree of spaces

Choose `Settings` > `Spaces` or `Open Spaces` in the command palette. Once you have several spaces, `Manage spaces…` in the switcher opens the same overview at `/spaces`. It lists each space below the one it is in. The first row, `All spaces`, sets the baseline limits for every space.

With only `General`, the overview has one row. It opens the baseline, which also holds in every space you create later. `General` can have limits of its own, for example from the time when you had several spaces. The row then shows them after `Only in General` and links to them.

| Part of the row | Meaning |
| --- | --- |
| Summary | The projects, starting [permission mode](/docs/spaces/#permission-mode-of-a-space) and limits set here |
| Amount | What the space and the spaces inside it spent of its [budget](/docs/spaces/limits/#set-a-budget). Without a budget, what they spent this month in dollars or, if that is zero, in tokens. |
| Bar | The spent share of the budget, amber from 80% on and red once the budget is spent |
| `2 running`, `1 waiting` | Sessions that are working and sessions that wait for you, including those in the spaces inside |
| `Paused` or `Paused by Acme` | You paused this space or one around it |

Select a row to open `Limits and budget`. The [page address](/docs/serve/web-ui/#server-pages) keeps the space and an open limit or undo dialog across reloads. You can also manage spaces with [`caudra space`](/docs/cli/spaces/).

## Create a space on the page

Choose `New space` in the overview or, if you have several spaces, in the switcher. Only the name is required.

| Choice | Effect |
| --- | --- |
| `Name` | Two spaces next to each other cannot have the same name. |
| `Inside` | The new space follows the limits of the space you choose here. |
| `Projects` | They move into the new space with their sessions, boards and notes, and with the [memory collections](/docs/memory/global/#collections-and-spaces) that show only in them. |
| `Budget` | The most its agents may spend in a day, a week or a month |
| `Commands only in computers` | Blocks the tools that run programs or change files on this machine, such as `shell`, `pstack` and `code_intel`, and every MCP server except the remote ones in your global `mcp.toml` that are enabled now. Agents can still read files here, make documents and run commands in [computers](/docs/computers/). |
| `Include your general preferences` | Agents can read the notes in your `default` memory collection, and cannot change them. The page turns this on by default. |

- The page offers `Commands only in computers` only where this machine can run computers. In such a space, an MCP server that you add later stays blocked until you allow it.
- `caudra space new` does not share your preferences. Run `caudra space share memory default Acme` for that.

## Change a limit

Open `Limits and budget` in the sidebar. With only `General` or with `All spaces` selected, you change the baseline for every space.

In a space you pick by name, `New sessions start in` saves the [permission mode](/docs/spaces/#permission-mode-of-a-space) at once. Each limit shows its value here and the limits inherited from spaces around it. Select an inherited limit to open the space that sets it.

`Change` opens one [limit](/docs/spaces/limits/). For a list of names, choose one of these:

| Choice | Effect |
| --- | --- |
| `Same as above` | This space sets nothing itself. The baseline calls this choice `No limit`. |
| `Only these` | Everything you do not check is blocked, also what is added later. |
| `All except these` | Everything you do not check is allowed, also what is added later. |

Search the list and check what you need. It finds names, IDs and group headings, and keeps your search while you check several entries. To add a name the list does not have, type it and select `Add`. `Used here` comes from [activity on this machine](#see-what-a-space-used-and-blocked).

The box beside a heading checks everything the search shows below it. For a whole tool module or provider Caudra saves one entry, such as `browser` or `openai/*`, which also covers what is added later. If you then clear one tool of that module, Caudra saves the others by name.

`Covered by example.com` marks an entry that a wider entry of the same limit already includes. To change it on its own, clear `example.com` first.

Nothing is saved until you select `Save`. The preview above it shows which open sessions lose something.

| Field | Example |
| --- | --- |
| `Websites` | Paste a link to `www.example.com`. Caudra fills in `example.com`, which covers that host and all its subdomains. To limit only `www.example.com` and its subdomains, type `www.example.com`. |
| `Commands` | To block one, choose `git push origin main` from the recent commands under `All commands`. `Only this command` keeps those arguments. `Every git push` fills in `git push *`, which also covers `git push` alone. Caudra never blocks a command just because you ran it. |
| `File changes` | Choose `Only in projects` to limit changes to the projects of the space, their worktrees and the scratch directory. The dialog lists the projects, or warns you if there are none. For `All spaces` it lists none, because each space has its own. Choose `No limit` to remove the limit here, or `Same as above` if an outer space sets it. |
| `Chat models`, `Image models` | Search by provider or by the name you see in the model picker. The list also shows the name the limit uses. |
| `Budget` | Compare what you spent today, this week and this month. Pick a suggested amount or enter your own. For `1,000` dollars, choose `Use 1000` or `Use 1.00`. |

You can also change a limit from a chat, by [allowing what a space blocked](/docs/spaces/limits/#allow-something-from-a-chat) or [blocking the tool of a permission prompt](/docs/spaces/limits/#block-a-tool-from-a-permission-prompt). When a space refuses a file change outside its projects, the card `Blocked by Release` says `Agents here change files only in the projects of their space.` Select `Open Release` on that card to change `File changes`.

### Choose which commands may run

`Commands` in `Limits and budget` sets which commands agents may run on this machine.

| Choice | Effect |
| --- | --- |
| `All commands` | Agents can run any command except those you block below the choices. |
| `Read-only commands` | Agents can run [commands that only look](/docs/spaces/limits/#allow-only-commands-that-read), such as `ls`, `cat`, `rg`, `git log` and `git diff`, in the folders the space may open. Caudra refuses everything else, also builds and tests. |
| `No commands` | Agents cannot use the tool `shell` on this machine, so the row `Tools` shows this limit too. They can still run commands in [computers](/docs/computers/). |

- Commands you blocked one by one stay blocked with every choice.
- If a space around this one limits its commands, the first choice is `Same as above`. The limit of the outer space holds whatever you choose here.
- Caudra checks each command before it runs, but does not sandbox it. With `Read-only commands`, agents that can also change files on this machine can still get around the limit. `Limits and budget` warns you until `Tools` allows no tool that changes files here.
- When a space with `Read-only commands` refuses a command that does more than read, the card `Blocked by Release` in the chat says `Only read-only commands run here.` Select `Open Release` on that card to change the choice.
- `File changes` does not limit commands, MCP servers or plugins. With `All commands`, the dialog warns that an agent can use `shell` to change files outside the projects. With `Read-only commands`, an agent can still edit a project script you run later.

### Check access in settings

Once you have several spaces, entries in `Settings` > `Manage` show a line such as `Allowed in 3 of 5 spaces`. Expand it to check each space and the baseline. The count excludes the baseline.

| Page | Entries |
| --- | --- |
| `Providers` | Provider accounts, plus decision and embedding models whose IDs the hub knows. Expand `Chat models` below a provider's accounts to search by name or ID. |
| `MCP servers` | Each server |
| `Skills & prompts` | Skills and prompt profiles |
| `Integrations` | Each saved connection |

Choose `Block…` or `Allow…` and review the change. `Blocked by Acme` means you must change the limit in `Acme`, which affects its other spaces too. On a machine managed by another hub, make changes on that hub.

### See who a change affects

The preview names sessions that will stop or lose a tool, MCP server or model they used. For example, `Fix the login in Acme loses the tool shell.` With `Read-only commands`, it names the sessions that lose `commands that do more than read`. With `Only in projects`, it names the sessions whose folder is in no project of the space, because each loses `write access to its folder`. Other limits also apply to open sessions, without a list of those affected.

The preview omits sessions on linked machines. If someone changes the same limit, review it again before saving.

## Move or share what a space holds

Once you have several spaces, open the item's row menu on its page. For a project, use its [row menu in the sidebar](/docs/serve/projects/#the-projects-list). To move or share several items together, open the destination space's row menu in the [overview](#read-the-tree-of-spaces) and select `Add items…`.

- `Move to another space…` changes where the item belongs. For topics and saved secrets, use `caudra space move`.
- `Share with another space…` keeps the item here. Choose `Stop sharing with Acme` to withdraw access, or `Stop sharing` from the space that received it.
- `Can use` lets agents of the other space work with it. `Read only` is offered for projects, memory collections and topics.
- Sharing a project also shares its own browser profile, with every website you are signed in to there. A [named profile](/docs/serve/browser/#browser-profiles) that the project uses needs a share of its own.

## Pause, move or delete a space on the page

Choose `Pause…` in the overview row menu to [stop work](/docs/spaces/#pause-a-space) in a space and its inner spaces. `Resume` lifts the pause. `Resume Acme` lifts it in the space around this one.

`New space inside` creates an inner space. The menu of a space you created also offers `Rename…`, `Move into another space…` and `Delete…`. `General` offers none of these. To create a space in it, choose `New space` and pick `General` under `Inside`. When you [delete a space](/docs/spaces/#move-or-delete-a-space), choose which space gets its contents. Its limits and budget are gone.

## See what a space used and blocked

`Activity` covers sessions on this machine in the open space and its inner spaces. With only `General` or with `All spaces` selected, it covers every space.

| Group | Shows |
| --- | --- |
| `Used so far` | The tools, websites, models, provider accounts and connections that sessions used, how many sessions used each one, and a link to the first of them |
| `Latest shell commands` | Up to ten commands that succeeded in the last five sessions that used a tool |
| `Blocked lately` | Up to 20 refusals that would happen again now, each with its session. Those of the session that was active last come first. `Allow in Release` [lifts the limit](/docs/spaces/limits/#allow-something-from-a-chat). If the space allows no commands, one that only reads also gets `Allow read-only commands in Release`, which leaves all other commands blocked. |

- `Websites` lists the pages that agents opened or fetched. It leaves out what a page loads by itself.
- [Linked machines](/docs/serve/nodes/) and [sessions in a computer](/docs/computers/sessions/) follow the same limits. The page leaves out what they used.

### Limit a space to the tools it used

`Activity` offers `Limit Release to the tools it used?` once the last five sessions that used a tool needed no new one. This blocks every tool outside the list you save. Other limits stay as they are.

1. Select `Review limits`. `Tools` opens with `Only these` selected. The suggestions at the top include tools used here, those its apps may call and those Caudra needs to find tools and learn from sessions.
2. Uncheck the tools that the space must not use, and check any that are missing.
3. Turn on `Stop asking (YOLO)` if new sessions should use these tools without asking you. Open sessions keep their mode.
4. Select `Save`.

In an Ask mode chat, `Review limits` below a permission prompt opens `Activity`. `Not now` hides the offer in this browser until the suggested tools change.

Caudra makes no offer in these cases:

- The space is `All spaces`, or it limits its tools already.
- Its sessions start in Auto or YOLO.
- A linked machine has worked in the space.

## See who changed a space

`Changes` on the `Activity` page lists when each change happened and who made it: a browser by its [device](/docs/serve/sign-in/#devices) name, `Command line` or `Terminal`. If you have several spaces, choose `All spaces` to see every change. The confirmation message also offers `Undo`.

`Undo` shows what changed and asks for confirmation. It refuses if the same thing changed again. You cannot undo creation, deletion, or changes to topics and saved secrets.
