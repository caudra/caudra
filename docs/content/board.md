---
title: "Board"
description: "Track work on a kanban board per repository, and link cards to sessions, commits, branches, and pull requests."
---

The [web server](/docs/serve/) has a kanban board where you track work in lanes of cards. Link a card to the sessions and commits behind it. For issues your team shares, use [GitHub, GitLab, Gitea, or Jira](/docs/integrations/).

## One board per repository

All worktrees of a git repository share one board on the machine that holds them.

- Caudra finds a repository's board by the repository's location on disk, as it does for [projects](/docs/worktrees/#one-project-per-repository). Moving the repository leaves the board at the old path.
- A directory outside git has its own board.
- A board belongs to the [space](/docs/spaces/) of the repository's project. Agents of other spaces cannot open it unless you share the project. The browser shows you every board.
- Boards stay in your local [state directory](/docs/configuration/#directory-layout), outside the repository. Each [linked node](/docs/serve/nodes/) keeps its own boards. The browser shows the board on the worktree's node.

## Open the board

The board opens in a tab for the worktree.

| Where | Action | Worktree |
| --- | --- | --- |
| Sidebar project list | Open a row's `⋯` menu, right-click, or touch and hold. Choose `Open board` | The row's worktree, or the main checkout for a project row |
| `Changes` | Choose `More Actions…`, then `Open Board` | The worktree whose changes you see |
| Command palette | Run `Open board` | The open session's worktree, otherwise the selected project or worktree. For a directory outside every worktree, Caudra uses the enclosing project's main checkout |

The repository menu at the left of the filter bar names the current repository and lists all git repositories on the machine. Pick one to switch to its board tab or open a new one.

## Lanes

A new board has five lanes: `Backlog`, `Todo`, `In progress`, `Review`, and `Done`.

| Task | Action |
| --- | --- |
| Add a lane | Use the lane menu to insert one on the right, or `Add lane` to append one |
| Rename or move a lane | Use the lane menu to rename it or move it left or right. You can also drag its header |
| Mark a lane for finished work | Choose `Done lane` in its menu |
| Delete a lane | Use its menu. If it holds cards, pick a destination lane. Caudra appends the cards in order. You cannot delete the last lane |

## Cards

To create a card, choose `Add card` below a lane, type a title, and press `Enter`.

Click a card to edit it.

| Control | Action |
| --- | --- |
| `Title` | Rename the card |
| `Lane` and `Labels` | Move the card and edit labels in the same row |
| `Description` | Write Markdown and check `Preview`. Task lists work as checklists |
| `⋯` beside the copy button at the top | Choose `Archive` or `Delete…` |

Focus `Labels` to list existing labels by frequency, most used first, including those on archived cards. A label's text determines its color across cards.

- Type to narrow the list. Click a label or use the arrow keys and `Enter`.
- With no selection, `Enter` adds the typed text. `Escape` closes the list.

Drag a card within or between lanes. On a phone or with a keyboard, use `Move to lane`, `Move up`, or `Move down` in the card menu.

Each saved edit or move raises the card's revision. Saving a draft with a new lane also moves the card. If someone else changed the card, the dialog keeps your draft or archive request and shows their version.

- `Use theirs` loads their version.
- `Keep mine` saves over their version. If you left the lane unchanged, their lane wins.

### Find cards

The search box above the lanes matches titles and descriptions. `Filters` beside it counts active filters, for example `Filters (2)`.

| Filter | Result |
| --- | --- |
| `Labels` | Cards with matching labels |
| `Session` | Cards linked to a session. The picker names each worktree below the session title |
| `Working now` | Only cards with a linked session that is working |
| `Show archived` | Include archived cards, hidden by default |
| `Reset filters` | Clear all filters and keep the search text |

### Change several cards

A bulk change applies to all selected cards or none. Only visible cards stay selected, so filters protect hidden cards from changes.

| Selection | Action |
| --- | --- |
| Toggle a card | Click its top-left checkbox, `Ctrl`-click, or `Command`-click on macOS. Checkboxes appear on hover, on every card after the first selection, and on touch screens |
| Range from the last card picked | `Shift`-click a card to select every card from the last one you picked to it |
| All visible cards in a lane | Choose `Select all cards` in the lane menu to add them |
| All visible cards on the board | `Ctrl+A`, or `Command+A` on macOS |
| Clear | `Escape` |

The bottom bar counts selected cards and offers these actions.

| Action | Result |
| --- | --- |
| `Move to` | Append cards to a lane in board order. Cards already there keep their positions |
| `Labels` | Add an existing or new label, or remove a label on any selected card |
| `Archive` | Archive the selection. If all selected cards are archived, choose `Unarchive` instead |
| `Copy as Markdown` | Copy each card as the [card menu](#copy-as-markdown) does |
| `Delete…` | Confirm once to delete the selection |

## Copy as Markdown

Copy a card as Markdown to paste it into a chat, issue, or document. The copy includes a title heading, lane, labels, description as written, and lists of linked sessions, commits, branches, and pull requests. Empty parts disappear.

| Control | Card version | Commits |
| --- | --- | --- |
| Card menu, `Copy as Markdown` | Saved | Pinned only |
| Copy button beside the title in the dialog | As shown, including unsaved edits | Pinned and made in linked sessions |

Use `Export` at the end of the filter bar to copy the board or download `<repository>-board.md`. The export groups visible cards by lane with labels, descriptions, linked sessions, and references. With filters on, it names them below the title and skips lanes without visible cards.

## Sessions

A card can link to any number of sessions, and a session can link to any number of cards.

| Where | Action |
| --- | --- |
| Card dialog | `Link session…` lists sessions across the repository, newest first. Each shows its worktree by branch or, without a branch, by directory |
| Linked session on a card | Click to open its chat or use the unlink button |
| Session menu | `Link to card…` picks a card in the session's repository |
| Chat header | Click a linked card to open it on the board |
| [Agent](#agents) | Use `board.link(id)` to link the calling session |

Deleting a session removes its links and keeps the cards. Open boards show the change at once.

### Start a session from a card

You can start work on a card in the board's checkout or on a new branch. Both actions open a `New session` tab for review.

1. In the card menu or dialog, choose `Start session` to keep the board's checkout or `Start in new worktree` to [create a worktree](/docs/serve/chat/) from its last commit.
2. Review the prompt. It includes the card title and description, then asks the agent to move the card by ID with the `board` module. You decide when to move it to a done lane.
3. You can edit the prompt and switch `New worktree` on or off. Choose `Start and send` to confirm. Closing the tab before you start creates neither a worktree nor a session.

The browser links the saved session to the original card even if you edit the prompt. It keeps the pending link across reloads for a day and retries if the server is unreachable.

The prompt uses the first matching lane, ignoring case, spaces, hyphens, and underscores. It excludes done lanes and omits steps without a destination.

| When | Lane names | Fallback |
| --- | --- | --- |
| Start | `In progress`, `Doing`, `WIP` | None |
| Finish | `Review`, `In review`, `Code review` | The lane immediately before the first done lane, only if it follows the working lane |

## Commits, branches, and pull requests

A card's `Commits` section separates recorded commits from those you pin by hand.

| List | Contents |
| --- | --- |
| `Made in linked sessions` | Commits Caudra records for the [graph](/docs/serve/files/), grouped by session. The session with the newest commit comes first. Each group shows the session title and commit count |
| `Pinned` | To pin a commit, open it or select it in the graph tab and choose `Link to card…` |

- Click a group arrow to show commits or the session title to open chat. Groups start open for cards with at most five commits.
- Headings count linked sessions and commits. `Show all` expands lists past five sessions or groups and twelve commits per group or pinned list.
- The commit page, graph tab details, and `Source Control` graph hover card show the cards that pin the commit or whose linked sessions made it. Click one to open it on the board.
- Under `Branches and change requests`, link branch names and pull requests. Pull requests from connected services open in their own tabs.

## Agents

The [`code` tool](/docs/code/#modules) gives saved sessions access to their repository's board through `board`.

| Call | Result |
| --- | --- |
| `board.list({ lane?, label?, query?, archived? })` | Lists lanes and cards. `lane` accepts an ID or name |
| `board.read(id)` | Returns a card with sessions, references, and commits |
| `board.create({ title, description?, labels?, lane? })` | Appends a card to `lane`, defaulting to the first lane |
| `board.update(id, { revision, title?, description?, labels?, archived? })` | Edits a card. A stale `revision` fails and reports the current one |
| `board.move(id, { lane, before?, after? })` | Moves a card to `lane`, by default to the end |
| `board.link(id)`, `board.unlink(id)` | Links or unlinks the calling session |

- Reads need no prompt and omit other processes' private sessions.
- Writes require [permission](/docs/permissions/) for `board`. An `Always` rule covers one repository. Plan mode refuses writes.
- Module help asks agents to move finished work to review and leave done lanes to you unless asked. Caudra does not enforce this advice.

## API

Authenticated clients access a listed worktree's board at `/api/n/<node>/worktrees/<id>/board`.

| Read | Returns |
| --- | --- |
| `GET board` | `{repository, clock, lanes, cards}` |
| `GET card/commits?card=` | Commits of linked sessions |
| `GET session?session=` | Cards linked to the session |
| `GET commit?commit=` | Cards associated with the commit |

Each `POST` returns the whole updated board.

| Endpoint | Body |
| --- | --- |
| `lane/create` | `name`, and `before` or `after` a lane |
| `lane/update` | `lane`, and `name` or `done` |
| `lane/move` | `lane`, and `before` or `after` a lane |
| `lane/delete` | `lane`, and `moveTo` if it holds cards |
| `card/create` | `title`, and optional `description`, `labels`, and `lane` |
| `card/update` | `card`, `revision`, and at least one of `title`, `description`, `labels`, `archived`, or `lane`. A new `lane` appends the card there |
| `card/move` | `card`, `lane`, and `before` or `after` a card |
| `card/delete` | `card` |
| `card/bulk` | `cards` lists up to 500 IDs. `action` takes `move` with `lane`, `addLabel` or `removeLabel` with `label`, `archive`, `unarchive`, or `delete`. Changes apply to all or none. Moves append in list order |
| `card/link`, `card/unlink` | `card` and `session` |
| `card/ref/add`, `card/ref/remove` | `card`, `kind` (`commit`, `branch`, or `change_request`), and `value` |

| Status | Cause |
| --- | --- |
| `400` | Empty update or bulk change without cards |
| `404` | Missing card, lane, or session |
| `409` | Stale `revision` (response includes the card as `current`), deletion of the last lane, or deletion of a nonempty lane without `moveTo` |

The [event stream](/docs/serve/events/) sends `board` on local changes, including changes by agents and other Caudra processes. Example: `{"node": "self", "repository": "…", "clock": 7}`.

- Session changes refresh the board in the browser to show who is working on each card.
- Linked nodes send no `board` events. Their boards also refresh when the stream reconnects.
