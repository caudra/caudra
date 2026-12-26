---
title: "The Spaces page"
description: "Create spaces, change their limits and contents, and undo changes in the web UI."
---

The Spaces page at `/hub/spaces` in the [web UI](/docs/serve/web-ui/) shows every [space](/docs/spaces/), what its agents may use, and what they have spent. Everything you change there you can also change with [`caudra space`](/docs/cli/spaces/). [Spaces in the web UI](/docs/spaces/#in-the-web-ui) describes how the sidebar and the chats show spaces.

The spaces are on the left and the details of the selected one are on the right. A phone shows one of the two at a time. The address keeps the space, the tab and an open dialog for a limit or an undo, so Back, a reload and a link find them again.

Until you use spaces, the page offers `New space` and `Set limits for everything`. The second button opens the baseline, whose limits hold in every space.

## Read the tree of spaces

Each space stands below the one it is in, with `All spaces` at the top. Its row shows:

| Part of the row | Meaning |
| --- | --- |
| Text below the name | The projects of the space, the [permission mode](/docs/spaces/#permission-mode-of-a-space) its sessions start in, and the limits it sets itself |
| Amount | What the space and the spaces inside it spent of its [budget](/docs/spaces/limits/#set-a-budget). Without a budget, what they spent this month. |
| Bar | The spent share of the budget, amber from 80% on and red once the budget is spent |
| `2 running`, `1 waiting` | Sessions that are working and sessions that wait for you, including those in the spaces inside |
| `Paused` | You paused this space or one around it |

## Create a space on the page

`New space` asks for the following. Only the name is required.

| Choice | Effect |
| --- | --- |
| `Name` | Two spaces next to each other cannot have the same name. |
| `Inside` | The new space follows the limits of the space you choose here. |
| `Projects` | They move into the new space with their sessions, boards and notes. |
| `Budget` | The most its agents may spend in a day, a week or a month |
| `Commands only in computers` | Blocks the shell, the tools that change files on this machine, and every MCP server except the remote ones in your global `mcp.toml` that are enabled now. Agents can still read files here, make documents and run commands in [computers](/docs/computers/). |
| `Include your general preferences` | Agents can read the notes in your `default` memory collection, and cannot change them. The page turns this on by default. |

- The page offers `Commands only in computers` only where this machine can run computers. In such a space, an MCP server that you add later stays blocked until you allow it.
- `caudra space new` does not share your preferences. Run `caudra space share memory default Acme` for that.

## Change a limit

`New sessions start in` at the top of the `Limits` tab sets the [permission mode](/docs/spaces/#permission-mode-of-a-space) of the space and saves at once. Below it, the tab lists every limit with the value this space sets. The lines below a value show what the spaces around it set, which holds here too. Select such a line to open the space it comes from.

`Change` opens one limit. For a limit that is a list of names, choose one of these:

| Choice | Effect |
| --- | --- |
| `Same as above` | This space sets nothing itself. The baseline calls this choice `No limit`. |
| `Only these` | Everything you do not check is blocked, also what is added later. |
| `All except these` | Everything you do not check is allowed, also what is added later. |

Check names in the list, or type a name and press `Enter`. [Limits](/docs/spaces/limits/) explains what each one covers.

### See who a change affects

Before you save, the dialog lists the open sessions that lose something they have used, such as `Fix the login in Acme loses the tool shell.`, and the sessions that the change stops. It knows what a session loses for tools, MCP servers and models. Other limits hold for open sessions too, but the dialog cannot say for which of them that matters.

Sessions on linked machines follow the same limits and are not listed. If somebody changes the same limit while your dialog is open, the page tells you and asks you to review it again.

## Move or share what a space holds

The `Contents` tab lists what belongs to the space and what other spaces share with it.

- `Add items` moves several things into this space at once, or shares them with it.
- The menu of a row moves that thing to another space, shares it, or stops sharing it.
- `Can use` lets agents of the other space work with it. `Read only` is offered for projects, memory collections and topics.
- Sharing a project also shares its browser profile, with every website you are signed in to there.
- The page cannot move topics and saved secrets. Use `caudra space move` for them.

## Pause, move or delete a space on the page

`Pause` stops the work in a space and in the spaces inside it, as [Pause a space](/docs/spaces/#pause-a-space) describes. The button then reads `Resume`. If the pause comes from a space around it, the button names that one, such as `Resume Acme`.

The menu next to the button creates a space inside this one, renames it, moves it into another one, or deletes it. When you delete a space, you choose which space gets everything it holds. Its limits and its budget are gone.

## See who changed a space

The `Activity` tab lists each change with its time and who made it: a browser by the name of its [device](/docs/serve/sign-in/#devices), `Command line` or `Terminal`. `All spaces` lists the changes of every space.

`Undo` shows what the change did and asks you before it puts that back. It is refused when somebody has changed the same thing again since. Creating or deleting a space and changes to topics and saved secrets cannot be undone.
