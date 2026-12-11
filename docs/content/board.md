---
title: "Board"
description: "Track work on a kanban board per repository, and link cards to sessions, commits, branches, and pull requests."
---

The board is a small kanban board in the [web server](/docs/serve/). It tracks work in lanes of cards and links each card to the sessions and commits that did the work. For issues that a team shares, use [GitHub, GitLab, Gitea, or Jira](/docs/integrations/) instead.

## One board per repository

Each git repository has one board, which all of its worktrees share. Caudra identifies the repository by its git common directory, as it does for [projects](/docs/worktrees/#one-project-per-repository). A directory outside git has a board of its own.

The board lives in the session database in your [state directory](/docs/configuration/#directory-layout), so it stays on this machine and out of the repository. A [linked node](/docs/serve/#linked-processes-experimental) keeps its own boards, and the browser shows the board of the node that holds the worktree. When you move a repository to another path, its board stays with the old path.

## Open the board

- In the sidebar's project list, open a project or worktree row's **⋯** menu, or right-click the row or touch and hold it, and choose **Open board**. A project row opens the board of its main checkout.
- In **Changes**, open **More Actions…** and choose **Open Board**.
- In the command palette, run **Open board**. It opens the board of the open session's worktree, else of the picked project or worktree. A directory outside every worktree uses the main checkout of the project that holds it.

The board opens as a tab for that worktree. Every worktree of the repository shows the same cards.

The repository menu at the left of the filter bar names the board's repository and lists every git repository on the same machine. Pick one to open its board in a new tab, or to show its tab when it is already open.

## Lanes

A new board has the lanes Backlog, Todo, In progress, Review, and Done. Each lane's menu can rename it, move it left or right, add a lane to its right, and delete it. **Done lane** marks a lane as the place for finished work. **Add lane** at the end of the board adds one more. Drag a lane by its header to move it.

Caudra never deletes the last lane. Deleting a lane that holds cards asks which lane gets them, and they go to the end of that lane in the same order.

## Cards

**Add card** at the bottom of a lane takes a title. Press Enter to create the card. Click a card to edit it:

- **Title**.
- **Lane** and **Labels**, in one row. Each label gets a color from its text, so a label keeps its color on every card. The label field lists the labels already on the board, archived cards included, as soon as it gets focus, the most used first. Typing narrows the list. Pick a label with the arrow keys and Enter, or click it. Enter with no label picked adds the text you typed, and Escape closes the list.
- **Description**, in Markdown, with **Preview**. Task lists work as checklists.
- **Archive** and **Delete…**, in the **⋯** menu beside the copy button at the top.

Drag a card to another place in its lane or to another lane. On a phone, or from the keyboard, use the card menu: **Move to lane**, **Move up**, and **Move down**.

Each saved edit or move raises the card's revision, and saving a draft with another lane does both at once. When someone else changed the card while you had it open, the dialog keeps your draft, or the archive you asked for, and shows their version. **Use theirs** loads it, and **Keep mine** saves your change over it. When you left the lane alone, the card stays in the lane their version put it in.

The search box above the lanes finds cards by title or description. **Filters** beside it holds **Labels** and **Session**, which find cards by label and by linked session, **Working now**, and **Show archived**. The button counts the filters that are on, such as **Filters (2)**. The session filter names each session's worktree under its title. **Working now** shows only cards with a linked session that is working. Archived cards stay hidden until you turn on **Show archived**. **Reset filters** turns every filter off and keeps the search text.

### Change several cards

To change several cards at once, select them:

- Click the checkbox at a card's top-left corner. It shows when you point at the card, and on every card once one is selected or on a touch screen.
- Ctrl-click a card, or Command-click on macOS, to add it to the selection or take it out. Shift-click selects every card from the last one you picked to this one.
- **Select all cards** in a lane's menu adds every card the lane shows.
- Ctrl+A, or Command+A on macOS, selects every card the board shows. Escape clears the selection.

A bar at the bottom of the board counts the selected cards and changes them all:

- **Move to** puts them at the end of a lane, in the order the board shows them. Cards already in that lane stay where they are.
- **Labels** adds a label from the board, or a new one, or removes a label that any selected card has.
- **Archive**, or **Unarchive** when every selected card is archived.
- **Copy as Markdown** copies each card as the card menu does.
- **Delete…** asks once, then deletes them.

A change applies to every selected card or to none of them. The selection only holds cards the filters show, so a card that a filter hides never changes.

## Copy as Markdown

To paste a card into a chat, an issue, or a document, choose **Copy as Markdown** in the card's menu, or the copy button next to the title in the card dialog. The text has the card's title as a heading, its lane and labels, its description as written, and lists of its linked sessions, commits, branches, and pull requests. Parts the card lacks are left out. The dialog copies what it shows, including edits you have not saved and the commits that linked sessions made. The card menu copies the saved card and lists only pinned commits.

**Export**, the icon button at the end of the filter bar, copies the whole board as Markdown, or downloads it as `<repository>-board.md`. The export holds the cards that the filters show, lane by lane, each with its labels, description, linked sessions, and references. While a filter is on, a line under the title names it, and the export skips lanes that show no card.

## Sessions

A card can link any number of sessions, and a session can link any number of cards.

- **Start session** in a card's menu or dialog opens a **New session** tab in the board's worktree, with the card's title and description in its first prompt. After them, the prompt asks the agent to keep the card current with the `board` module, naming the card's ID: move it to the in-progress lane when it starts, and to the review lane when it finishes, never to a done lane. The prompt finds those lanes by name in any case, In progress, Doing, or WIP for work under way and Review or Code review for review, and never names a done lane. Without a review lane, it names the lane right before the first done lane when that lane comes after the in-progress lane. It leaves out a step that has no lane. Edit the prompt, then press **New session** to start the session and send it. Once the server has saved the session, the browser links it to the card. The browser keeps that link for a day, across reloads, and tries again when the server cannot be reached.
- **Link session…** in the card dialog picks a session from any worktree of the repository, the most recent first. Each entry names its worktree by branch, or by directory when it has no branch. Each linked session opens its chat when you click it, and has a button to unlink it.
- **Link to card…** in a session's menu picks a card of that session's repository.
- An agent can link its own session with the `board` module of the [`code` tool](#agents).

A chat's header shows the cards linked to its session. Clicking one opens the board with that card. Deleting a session removes its links and keeps the cards, and open boards show the change at once.

## Commits, branches, and pull requests

A card's **Commits** section has two lists:

- **Made in linked sessions** lists the commits that a linked session made, grouped by session, with the session that made the newest commit first. Each group names its session and counts its commits. Click the arrow to show the commits, or the session title to open its chat. The groups start open when the card has five commits or fewer. Caudra knows the commits from the ones it records for each session, as the [graph](/docs/serve/#files-and-changes-experimental) shows them.
- **Pinned** lists commits linked by hand. To pin one, open the commit, or select it in the graph tab, and choose **Link to card…**.

Long lists show their first entries and a **Show all** button: five linked sessions or session groups, and twelve commits per group or pinned list. The section headings count the linked sessions and commits.

A commit's page, its details in the graph tab, and its hover card in the Source Control graph show the cards that pin it or whose sessions made it. Click a card to open it on the board.

Under **Branches and change requests**, a card can also link branch names and pull requests. Pull requests from a connected service open in their own tab.

## Agents

The `board` module of the [`code` tool](/docs/code/#modules) reads and changes the board of the session's repository:

| Call | Does |
|---|---|
| `board.list({ lane?, label?, query?, archived? })` | Lists lanes and cards. `lane` takes a lane's ID or name |
| `board.read(id)` | Returns one card with its sessions, references, and commits |
| `board.create({ title, description?, labels?, lane? })` | Adds a card to the end of a lane, the first lane when `lane` is left out |
| `board.update(id, { revision, title?, description?, labels?, archived? })` | Edits a card. A `revision` that is out of date fails and names the current one |
| `board.move(id, { lane, before?, after? })` | Moves a card, by default to the end of `lane` |
| `board.link(id)`, `board.unlink(id)` | Links or unlinks the calling session |

The module's help asks agents to move a card to the review lane when they finish its work, and to leave done lanes to you unless you ask. Caudra does not enforce this. Reads run without a prompt and leave out the private sessions of other processes. Writes ask for the `board` [permission](/docs/permissions/), which an Always rule grants for one repository. Plan mode refuses them. Sessions that are not saved cannot reach the board.

## API

Authenticated clients reach the board of a listed worktree at `/api/n/<node>/worktrees/<id>/board`. `GET board` returns the board as `{repository, clock, lanes, cards}`. Each `POST` returns the whole board after its change:

| Endpoint | Body |
|---|---|
| `lane/create` | `name`, and `before` or `after` a lane |
| `lane/update` | `lane`, and `name` or `done` |
| `lane/move` | `lane`, and `before` or `after` a lane |
| `lane/delete` | `lane`, and `moveTo` when it holds cards |
| `card/create` | `title`, and optional `description`, `labels`, and `lane` |
| `card/update` | `card`, `revision`, and at least one of `title`, `description`, `labels`, `archived`, and `lane`. A new `lane` puts the card at its end |
| `card/move` | `card`, `lane`, and `before` or `after` a card |
| `card/delete` | `card` |
| `card/bulk` | `cards`, a list of card IDs, and `action`: `move` with `lane`, `addLabel` or `removeLabel` with `label`, `archive`, `unarchive`, or `delete`. It changes every card or none, takes at most 500 cards, and puts moved cards at the end of `lane` in the order listed |
| `card/link`, `card/unlink` | `card` and `session` |
| `card/ref/add`, `card/ref/remove` | `card`, `kind` (`commit`, `branch`, or `change_request`), and `value` |

`GET card/commits?card=` lists the commits of a card's linked sessions. `GET session?session=` lists the cards of a session, and `GET commit?commit=` lists the cards of a commit. An update with nothing to change, or a bulk change with no cards, returns `400`. A missing card, lane, or session returns `404`. An out-of-date `revision` returns `409` with the current card as `current`. Deleting the last lane, or a lane with cards and no `moveTo`, also returns `409`.

The [event stream](/docs/serve/#events) sends `board` as `{"node": "self", "repository": "…", "clock": 7}` when a board changes, also when an agent or another Caudra process changed it. Linked nodes send no `board` events, so the browser reads their boards again when their sessions change and when the stream reconnects. It also reads a board again when sessions change, to show which session works on a card.
