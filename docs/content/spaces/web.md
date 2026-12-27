---
title: "Spaces in the web UI"
description: "Switch spaces, move or share projects, check access, and set limits and budgets in the web UI."
---

Choose a [space](/docs/spaces/) at the top of the [web UI](/docs/serve/web-ui/) sidebar to see its projects and sessions. The pages under `In this space` follow your choice.

With only `General`, the pages appear under `Workspace`. There is no switcher and no form asks for a space. Choose `Settings` > `Spaces`, then `New space` to move selected projects into a space or `Set limits for everything` to set the baseline.

## Switch spaces

The switcher shows the open space, such as `Acme / Work`. Search by name or choose `All spaces` to see the pages under `In all spaces`.

| Where you switch | What changes |
| --- | --- |
| Chat | The chat stays open in its original space. |
| Note, computer or app | The page opens the corresponding list in the new space. |
| [Sessions](/docs/serve/chat/#pick-a-project-or-worktree) | The list includes inner spaces. `Needs you` and `Working` always show sessions from every space with their space names. |
| Phone | Tap the space name in the page header or open the sidebar. Tap `In this space` to unfold the pages. On a desktop they start open. |

## Pages of a space

Each list shows what belongs to the space and what other spaces share with it. Links such as `2 in Work` and `4 more in other spaces` open the other lists.

| Page | What you can do |
| --- | --- |
| [`Memory`](/docs/memory/global/#the-memory-page) | Search `Project notes` and `Collections`. |
| [`Agents and topics`](/docs/messaging/web/) | Create agents and topics, check messages and work, and manage `Webhooks`. Choose `All spaces` for `Overview`, `Inbox` and `Map`. |
| [`Computers`](/docs/computers/) | Start computers on the hub or a linked machine. Choose `All spaces` for `Templates` and `Firewalls`. |
| [`Apps`](/docs/apps/page/) | Open an app or check its runs and triggers. |
| [`Secrets`](/docs/secrets/#manage-secrets) | Manage saved secrets and see browser profiles. Variables stay in `Settings` > `Manage` > `Variables`. |
| [`Limits and budget`](#change-a-limit) | Set what agents may use and spend. The sidebar shows spending beside the page name. |
| [`Activity`](#see-what-a-space-used-and-blocked) | Check what sessions used, what limits blocked and who changed the space. |

New collections, agents, topics, computers and secrets belong to the open space. Under `All spaces`, choose `Space` in the form. If Caudra cannot tell which space an agent's folder belongs to, [the hub chooses](/docs/messaging/web/#message-agents-as-you) when you create the agent.

A copy of a computer stays in the original space unless you choose another. A [new chat](/docs/serve/chat/) offers a choice when several spaces can use its folder.

## Read the tree of spaces

Choose `Manage spaces…` in the switcher, `Settings` > `Spaces`, or `Open Spaces` in the command palette. The overview at `/spaces` lists each space below the one it is in. The first row, `All spaces`, sets the baseline limits for every space.

| Part of the row | Meaning |
| --- | --- |
| Summary | The projects, starting [permission mode](/docs/spaces/#permission-mode-of-a-space) and limits set here |
| Amount | What the space and the spaces inside it spent of its [budget](/docs/spaces/limits/#set-a-budget). Without a budget, what they spent this month in dollars or, if that is zero, in tokens. |
| Bar | The spent share of the budget, amber from 80% on and red once the budget is spent |
| `2 running`, `1 waiting` | Sessions that are working and sessions that wait for you, including those in the spaces inside |
| `Paused` | You paused this space or one around it |

Select a row to open `Limits and budget`. The [page address](/docs/serve/web-ui/#server-pages) keeps the space and an open limit or undo dialog across reloads. You can also manage spaces with [`caudra space`](/docs/cli/spaces/).

## Create a space on the page

Choose `New space` in the switcher or the overview. Only the name is required.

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

In `Limits and budget`, `New sessions start in` saves the [permission mode](/docs/spaces/#permission-mode-of-a-space) at once. Each limit shows its value here and the limits inherited from spaces around it. Select an inherited limit to open the space that sets it.

`Change` opens one [limit](/docs/spaces/limits/). For a list of names, choose one of these:

| Choice | Effect |
| --- | --- |
| `Same as above` | This space sets nothing itself. The baseline calls this choice `No limit`. |
| `Only these` | Everything you do not check is blocked, also what is added later. |
| `All except these` | Everything you do not check is allowed, also what is added later. |

Search the list or type a name and press `Enter`. Suggestions draw on [activity on this machine](#see-what-a-space-used-and-blocked). Choosing a suggestion or correction never saves a limit. Check the preview and select `Save`.

| Field | Example |
| --- | --- |
| `Websites` | Paste a link to `www.example.com`. Caudra fills in `example.com`, which covers that host and all its subdomains. To limit only `www.example.com` and its subdomains, type `www.example.com`. |
| `Blocked commands` | Choose `git push origin main` from recent commands. `Only this command` keeps those arguments. `Every git push` fills in `git push *`, which also covers `git push` alone. Caudra never blocks a command just because you ran it. |
| `Chat models`, `Image models` | Search by the name you see in the model picker. The list also shows the name the limit uses. |
| `Budget` | Compare what you spent today, this week and this month. Pick a suggested amount or enter your own. For `1,000` dollars, choose `Use 1000` or `Use 1.00`. |

You can also change a limit from a chat, by [allowing what a space blocked](/docs/spaces/limits/#allow-something-from-a-chat) or [blocking the tool of a permission prompt](/docs/spaces/limits/#block-a-tool-from-a-permission-prompt).

### Check access in settings

In `Settings` > `Manage`, an entry such as a provider account shows `Allowed in 3 of 5 spaces`. Expand that line to check each space and the baseline.

| Page | Entries |
| --- | --- |
| `Providers` | Provider accounts, decision and embedding models. Expand `Chat models` below a provider's accounts to search by name or ID. |
| `MCP servers` | Each server |
| `Skills & prompts` | Skills and prompt profiles |
| `Integrations` | Each saved connection |

Choose `Block…` or `Allow…` and review the change. `Blocked by Acme` means you must change the limit in `Acme`, which affects its other spaces too. On a machine managed by another hub, make changes on that hub.

### See who a change affects

The preview names sessions that will stop or lose a tool, MCP server or model they used. For example, `Fix the login in Acme loses the tool shell.` Other limits also apply to open sessions, without a list of those affected.

The preview omits sessions on linked machines. If someone changes the same limit, review it again before saving.

## Move or share what a space holds

Open the item's row menu on its page. To move or share several items together, open the destination space's row menu in the [overview](#read-the-tree-of-spaces) and select `Add items…`.

- `Move to another space…` changes where the item belongs. For topics and saved secrets, use `caudra space move`.
- `Share with another space…` keeps the item here. Use `Stop sharing` to withdraw access.
- `Can use` lets agents of the other space work with it. `Read only` is offered for projects, memory collections and topics.
- Sharing a project also shares its own browser profile, with every website you are signed in to there. A [named profile](/docs/serve/browser/#browser-profiles) that the project uses needs a share of its own.

## Pause, move or delete a space on the page

Choose `Pause…` in the overview row menu to [stop work](/docs/spaces/#pause-a-space) in a space and its inner spaces. `Resume` lifts the pause. `Resume Acme` lifts it in the space around this one.

The same menu creates an inner space, renames this one, moves it into another, or deletes it. When you [delete a space](/docs/spaces/#move-or-delete-a-space), choose which space gets its contents. Its limits and budget are gone.

## See what a space used and blocked

`Activity` covers sessions on this machine in the open space and its inner spaces. Once you create a second space, set a limit or pause a space, it shows:

| Group | Shows |
| --- | --- |
| `Used so far` | The tools, websites, models, provider accounts and connections that sessions used, how many sessions used each one, and a link to the first of them |
| `Latest shell commands` | Up to ten commands that succeeded in the last five sessions that used a tool |
| `Blocked lately` | Up to 20 refusals that would happen again now, each with its session. Those of the session that was active last come first. `Allow in Release` [lifts the limit](/docs/spaces/limits/#allow-something-from-a-chat). |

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

`Activity` > `Changes` lists when each change happened and who made it: a browser by its [device](/docs/serve/sign-in/#devices) name, `Command line` or `Terminal`. Choose `All spaces` to see every change. The confirmation message also offers `Undo`.

`Undo` shows what changed and asks for confirmation. It refuses if the same thing changed again. You cannot undo creation, deletion, or changes to topics and saved secrets.
