---
title: "Web UI"
description: "The Caudra Serve web UI: the sidebar, center tabs, panels, server pages, and built-in docs."
---

The web UI has a sidebar for projects and sessions, [center tabs](#center-tabs) that hold the [chats](/docs/serve/chat/) of your sessions, and a collapsible right panel. Drag the dividers to resize the sidebar and the right panel. The page remembers the widths and the selected panel for each session in this browser.

## Layout

On a screen 1024 pixels wide or more, the sidebar, the center tabs, and the right panel show side by side.

- The sidebar's first row has the sidebar toggle, `Search everything`, and `New session`.
- `Needs you` and `Working` show sessions from every [space](/docs/spaces/web/). Below them, `Workspace` lists the [pages you can open](/docs/spaces/web/#pages-of-a-space).
- Once you have a second space, switch spaces at the top. The pages then appear under `In this space` or `In all spaces`, depending on your choice.
- Below the pages, select the name beside `Graph` to switch [projects or worktrees](/docs/serve/projects/#the-projects-list). Select `Sessions` or press `Esc` to return to [sessions](/docs/serve/chat/#sessions-in-the-sidebar) without switching.
- With the project switcher focused, the left arrow opens the project list and the right arrow returns to sessions. `Overview` sits beside `Settings` at the bottom. When the server has apps, the [`Apps` launcher](/docs/apps/#open-an-app-ui) sits there too.
- The button at the end of the tab bar, in the top right pane when the tabs are split, opens and closes the right panel.

| Button | Effect |
|---|---|
| `New session` | Opens a tab where you can choose a folder and write the first prompt. To start a blank chat directly, use `New session` on a project or worktree row |
| `Graph` | Opens the [graph tab](/docs/serve/changes/#graph-tab) of the picked worktree, or of a project with one checkout. For a project with several checkouts, or `All projects`, it opens `Choose a worktree`, which lists each worktree with its project, its path, and, on a linked node, the machine. Without a Git project, it says to add one |
| `Overview` | Shows the picked row's [Home](#home) |

### Settings menu

`Settings` at the sidebar's foot opens a menu.

| Item | Opens |
|---|---|
| `Inbox…` and `Spaces`, under `Workspace` | The [inbox](/docs/messaging/web/#the-inbox-in-the-web-ui) and the [overview of spaces](/docs/spaces/web/#read-the-tree-of-spaces) |
| `Preferences` | A dialog for this browser alone: `Theme`, `Effects`, `Open finished artifacts beside the chat`, and `Notifications`, as [Accessibility and appearance](#accessibility-and-appearance) describes |
| `Manage` | A dialog that lists the server's pages and dialogs by what they affect, as the next table shows |
| `Keyboard shortcuts` | The [shortcut list](#keyboard-shortcuts) |
| The server's version | Its [Release notes](/docs/release-notes/) in the Docs panel |

| `Manage` group | Items |
|---|---|
| `Server node` | `Server settings` and `Models` of the server's own machine |
| `Across nodes` | [`Nodes`](/docs/serve/nodes/), `Usage`, and the [`Provider accounts`](#provider-accounts-dialog) dialog |
| `Hub` | [`Spaces`](/docs/spaces/web/), `Providers`, `MCP servers`, `Variables`, `Skills & prompts`, `Projects`, [`Devices`](/docs/serve/sign-in/#devices), `Integrations`, `caudra connect`, [`Session hosts`](/docs/serve/#session-hosts) while the server uses them, [`Webhooks`](/docs/serve/sign-in/#webhooks) while the hub's mail is available, and `Restart server…` |
| `This browser` | `Notifications` and `Preferences` |
| `Workspace` | `Memory`, `Agents and topics`, `Computers`, `Apps`, `Secrets`, `Limits and budget`, and `Activity` |

- A spent [budget](/docs/spaces/limits/#set-a-budget) also waits in the inbox. Raise the budget for good, or let the work wait until the budget starts over.
- The search field in `Manage` matches page names and other words for them, so `machines` finds `Nodes`.
- While the server is unreachable, `Manage` and the `Workspace` items are greyed out. `Preferences` still opens.

### Collapsed sidebar

The collapsed sidebar shows a narrow rail. From top to bottom it holds:

- The sidebar toggle, `Search everything`, and `New session`.
- The space switcher if you have several spaces, then the `Needs you` count if anything needs you. Select the count to see the full list.
- Icons for `Memory`, `Agents and topics`, `Computers`, `Apps`, `Secrets`, `Limits and budget`, and `Activity`.
- `Graph` and a folder button that opens the project list.
- Session icons in the order `Needs you`, `Working`, `Pinned`, and `Done`. A speech bubble follows them if the open session is in `Recent`.
- `Settings`.

A number on a session icon counts running subagents. A dot means the session has shell commands running. Point at the icon or focus it to open the same card that a [session row](/docs/serve/events/#session-status) shows. Select a subagent or the count of shell commands in the card to show it in the chat. Click the icon to open the session.

### Right panel

The right panel has five tabs.

| Tab | Shows |
|---|---|
| `Files` | The [workbench](/docs/serve/files/)'s file tree. Files opened from it become [center tabs](#center-tabs) |
| `Changes` | The workbench's Git changes. Diffs opened from it become center tabs |
| `Artifacts` | A [gallery of the pages, images, and files](/docs/serve/previews/#artifacts) in the session |
| `Tasks` | The session's [background work](/docs/serve/composer/#background-work) |
| `Docs` | The [built-in docs](#built-in-docs) |

Closing the right panel offers an `Undo` button. As the panel narrows, its tabs hide their icons, then their names. Point at a tab without its name to see the name in a tooltip.

### Phones and tablets

Below 1024 pixels wide, on phones and most tablets, the page shows one panel at a time. The bottom bar's icons switch between `Tabs`, `Files`, `Changes`, `Artifacts`, and `Tasks`.

- `Tabs` shows the center tabs. Its bar shows the open tab, with the sidebar toggle before it and `Menu` at the end, which holds `Search everything` and `New session`.
- The number beside the tab counts the open tabs of every pane. Tap it to list them, pinned ones first, then pick one, close one, or touch and hold one for its menu. `New tab` sits above the list. Touch and hold the tab in the bar for its menu.
- Every other panel has the toggle and `Menu` at the ends of its top row. `Files` and `Changes` have no title row, because the bottom bar shows which panel is open, and their `?` button sits beside `Search`.
- The sidebar opens as a sheet. Its list of pages starts folded on a phone. If you have several spaces, you can also switch between them in the header of a space page. Drag the sheet to the left to close it.
- While the sheet is closed, the toggle shows what its sessions other than the open one do: the icon of their most pressing [status](/docs/serve/events/#session-status), how many sessions have it when more than one does, a robot icon with the number of running subagents, and a dot while shell commands run.
- The `Session menu` at the end of the status line below the message box holds `Side question`, `Controls`, `Rename session`, `Open in terminal`, and the full directory.
- Swipe in from the left edge to go from a panel back to `Tabs`, or from `Tabs` to the sidebar.
- On any touch screen, buttons and rows have touch targets of at least 44 pixels.

The on-screen keyboard follows these rules:

- The keyboard opens only when you tap a text field. Opening the palette, a dialog, a rename field, or a terminal leaves it closed.
- Dragging or tapping away from the field closes the keyboard, and so does opening a sheet such as `Controls` or the queue. Closing the sheet leaves the keyboard closed.
- `Send`, `Stop`, and the buttons beside a field keep the keyboard open.
- The composer follows the visible viewport when the keyboard opens, and dialogs and sheets stay above the keyboard. The bottom bar leaves room for the phone's home indicator.
- While you type in the composer, a terminal, or a file with the keyboard open, the tab bar and the bottom bar hide to give you more room.
- Terminals and the fields for paths, names, and searches turn off word suggestions.

## Install as an app

To install the web UI as an app, choose `Install` or `Add to Home Screen` in the browser menu.

- Browsers install apps only from HTTPS pages or from `localhost`, so on a phone use [Caudra Connect](/docs/connect/) or a TLS proxy, as [Another device](/docs/serve/sign-in/#another-device) describes.
- The installed app opens full screen where the browser allows it, otherwise without the browser's address bar. It works only while it reaches the server.
- In a browser tab, `Full screen` in `Menu` hides the browser's bars, and `Exit full screen` brings them back. `Full screen` shows only where the browser offers full screen.

## Accessibility and appearance

`Tab` reaches every control, and the focused control always shows an outline. Dialogs and sheets return focus to the control that opened them.

Select a dialog or sheet title to fold it and read the page behind it. The page stays inactive until you close the dialog or sheet. Select the title again to return to the form with your entries intact.

| Where | Keys |
|---|---|
| File tree | The arrow keys, `Home`, and `End` move between rows. `ArrowRight` opens a folder, and `Shift+F10` opens a row's actions |
| Conversation | `Shift+F10` or the menu key opens the actions of the prompt, reply, reasoning, or tool call that holds focus. Arrow keys move through the menu, typing finds an action, and `Escape` returns focus to its `⋮` |

Screen readers announce a question from the agent when it arrives and the reply once the turn ends, rather than each streamed word. When the system asks for reduced motion, the page skips its animations.

Choose `Settings` > `Preferences` to change the appearance of the web UI in this browser. Each change applies at once:

| Setting | Values | Effect |
|---|---|---|
| `Theme` | `Light`, `Dark`, or `System` | The saved choice applies before the app loads |
| `Effects` | `Auto`, `Full`, or `Reduced` | `Reduced` replaces the blur behind dialogs and sheets with a plain dark backdrop and skips animations. `Auto` picks `Reduced` when the system asks for reduced transparency, or when the browser has no GPU and draws on the CPU. `Full` keeps blurs and animations anyway |

On a CPU-only browser, terminals run without WebGL even with `Full`. The UI uses system fonts.

`Preferences` also lets you turn off [`Open finished artifacts beside the chat`](/docs/serve/previews/#artifacts) and open [`Notifications`](/docs/serve/sign-in/#browser-notifications).

## Keyboard shortcuts

Press `?` or select `Keyboard shortcuts` in the `Settings` menu to list the shortcuts. `Mod` means `Command` on Mac and `Ctrl` elsewhere.

| Shortcut | Action |
|---|---|
| `Ctrl+N` or `Alt+N` | Open the `New` picker: chat, file, terminal, or browser tab |
| `Mod+K` | Search sessions, messages, docs, files, and actions |
| `Mod+/` | Search the [built-in docs](#built-in-docs) |
| `Mod+Alt+ArrowDown` or `Mod+Alt+ArrowUp` | Open the next or previous session, in the sidebar's order |
| `Mod+Shift+ArrowDown` | Open the next session in `Needs you` |
| `ArrowUp`, `ArrowDown`, `Home`, or `End` | Move between sessions while a sidebar row has the focus |
| `F2` | Rename the focused session |
| `E` | Archive the focused session |
| `F2` | While a question card shows and no session row has the focus, ask a [side question](/docs/serve/chat/) about it |
| `F4` | While a question card shows, answer it later, or show the next deferred question |
| `Alt+N` | With focus on a question card, open or close its note. On a Mac, only outside a text field |
| `Alt+S` | With focus on a question card, stop the agent that asked. On a Mac, only outside a text field |
| `Esc` | With focus on a question card outside a text field, dismiss it, or put deferred questions aside |
| `Mod+B` | Toggle the sidebar |
| `Mod+Shift+B` | Toggle the right panel |
| `Mod+Z` | Undo the last change in this tab |
| `Alt+Shift+ArrowUp` or `Alt+Shift+ArrowDown` | Move the focused pinned session |
| `Mod+P` | Open a file picker |
| `Mod+Shift+F` | Search project files |
| `Mod+F` | Search the loaded conversation |
| `Mod+Shift+L` | Cite the selected text in the composer, or [add it to a session](/docs/serve/composer/#add-to-a-session) from a file, diff, or app source |
| `Alt+T` | Show or hide the conversation's [todo list](/docs/serve/chat/) |
| `Alt+W` | Close the active pane's tab. On a pinned tab, show the pane's last unpinned tab instead |
| `Alt+Shift+W` | Close every unpinned tab in the active pane |
| `Alt+Shift+P` | Pin or unpin the active pane's tab |
| `Alt+Shift+C` | Copy the path of the active pane's tab |
| `Mod+Alt+Shift+C` | Copy the path of the active pane's tab, relative to its worktree |

Where shortcuts work:

- Search shortcuts work while typing, and `Mod+Shift+L` works in the file editor.
- `Alt+N` and `Alt+T` work in text fields and editors too, except on a Mac, where `Option+N` types a letter such as ñ. With focus on a question card, `Alt+N` opens the card's note instead.
- Most browsers open a new window on `Ctrl+N` before the page gets the key, so `Alt+N` is the one that works there. In a window where you [installed the web UI as an app](#install-as-an-app), `Mod+N` opens the picker as well.
- `New session` beside `Search everything` opens a `New session` tab.
- Other shortcuts leave text fields and editors alone. Terminals and open dialogs keep their keys. Undo in a text field, editor, or terminal belongs to that control.

### Ctrl+W and closing the page

`Ctrl+W` deletes the word before the cursor in a text field or editor, as it does in Caudra's TUI.

- A press stops after `/`, `=`, `:`, or `@`, so it takes `lib/` out of `src/lib/`.
- At the start of a line it deletes the line break, and when text is selected it deletes the selection.
- A browser tab on Windows or Linux closes on `Ctrl+W` before the page gets the key, so there the key works only in a window where you [installed the web UI as an app](#install-as-an-app). In that window, `Ctrl+W` outside a text field, editor, or terminal does nothing, so it never closes the window.
- On a Mac, `Ctrl+W` works in any tab, and `Command+W` still closes the tab.

Before the page closes or reloads, the browser asks first when a chat tab's session has an unsent prompt, the focused field holds text, or a terminal tab is open. Terminals keep running in the server after the page closes.

## Search everything

The `Search everything` button opens the same palette as `Mod+K`. Arrow keys select a result and `Enter` opens it. On a phone, the palette fills the screen.

| Group | Finds |
|---|---|
| Sessions | Sessions, ranked by recent and frequent visits saved in this browser |
| `In messages` | Saved conversations across projects. While the server is still indexing them, it shows `Indexing messages…` and searches again until indexing finishes |
| `Docs` | The five best sections of the [built-in docs](#built-in-docs) |
| `Files` | File names in the current worktree |
| `Projects` | Without a worktree, the Git checkouts whose names match. Choosing one picks it as the sidebar does |
| Actions | Start with `>` to find an action, such as `Open Devices`, `Open Preferences`, `Theme: Dark`, or `Effects: Reduced`. A page action such as `Open Agents and topics` uses the open space. Each word must match the action's name or another word for it, so `> machines` finds `Open Nodes` |

## Connection and links

The page follows the server through its [event stream](/docs/serve/events/).

- When the server stops, a banner says that it is unreachable, and it clears once the server answers again.
- Open tabs stay as they were behind the banner. A chat keeps its place, and terminals, editors, and panels stay open and reconnect once the server is back.
- A restarted server keeps the browser signed in. When the browser was signed out, the tabs give way to [the sign-in page](/docs/serve/#the-sign-in-page).
- After a server upgrade, reload to get the new UI.

Every path outside `/api` and `/auth` loads the app, so a link such as `/sessions/<id>` opens it directly. A missing file under `/assets/` gets `404 Not Found`, as does an unknown route under `/api` or `/auth`. Browser Back and Forward switch the focused chat's session without stopping any turn.

Session links take these query parameters:

| Parameter | Opens |
|---|---|
| `panel=files`, `changes`, `preview`, `tasks`, or `docs` | That right panel tab. `panel=chat` closes the panel |
| `file=src/main.rs:42` | The file in a center tab, at that one-based line |
| `diff=src/main.rs` | The file's working-tree diff. Add `&staged=1` for its staged diff |
| `panel=docs&doc=serve/sign-in&section=devices` | A docs page and a heading anchor, from the docs site's addresses |
| `panel=preview&media=<sha256>` | That version of an artifact, by the stored file's 64-character lowercase hash |
| `panel=preview&artifact=<id>` | The artifact's latest version |

- The page removes `file` and `diff` from the address once it opens them.
- Paths are relative to the session's worktree, and must be URL-encoded when they contain reserved characters.
- The `Artifacts` panel uses the media type from the conversation when available.

The page loads scripts, styles, images, and fonts only from the server, and connects only to the server, including WebSockets to the same host and port.

## Server pages

Open a page of a space in the sidebar. For server settings, choose [`Settings` > `Manage`](#settings-menu). The command palette opens both kinds of page. `Preferences` also opens `Notifications`.

- The workspace keeps its tabs, terminals, and drafts. To return from a space page, choose `Close page` or tap `Tabs` on a phone. On a settings page, choose `Workspace` at the top or use a keyboard shortcut that acts on the workspace.
- Settings pages list the other settings down the left side, or across the top on a phone. If you have several spaces, [check which ones can use an entry](/docs/spaces/web/#check-access-in-settings) under its name.
- Opening a page moves keyboard focus to its title. On a settings page the browser tab names the page and, on a node's pages, the machine.

Each page has its own address, so Back, a reload, and a link reopen it:

| Address | Page |
|---|---|
| `/nodes` | Every machine, as [Nodes](/docs/serve/nodes/) describes |
| `/usage` | The [usage](/docs/serve/usage/#usage) of the server and every node it manages, added up |
| `/nodes/<id>/overview` | One machine's instances, policies, and grants. `/nodes/<id>` opens it too |
| `/nodes/<id>/usage` | One machine's [usage](/docs/serve/usage/#usage) |
| `/nodes/<id>/providers` | One machine's [providers](/docs/serve/node-settings/#node-providers) and their accounts, and on a paired node, the custom providers its managing hub lends it and the [hub provider accounts](/docs/serve/hub/#hub-provider-accounts) it may borrow |
| `/nodes/<id>/settings/<section>` | One machine's [settings](/docs/serve/node-settings/#node-settings). `/nodes/<id>/settings` opens the first section, and `Server settings` opens `/nodes/self/settings` |
| `/nodes/<id>/mcp` | One machine's [MCP servers](/docs/serve/node-settings/#node-mcp-servers), and on a paired node, the servers its managing hub lends it |
| `/nodes/<id>/env` | One machine's [variables](/docs/serve/node-settings/#node-env-and-secrets) and, on a paired node, its secrets and the entries its managing hub lends it |
| `/nodes/<id>/memory` | One machine's [memory collections](/docs/memory/global/#the-memory-page) and notes |
| `/spaces` | The [overview of spaces](/docs/spaces/web/#read-the-tree-of-spaces). Older links to `/hub/spaces` still open the overview or the space they name |
| `/spaces/<id>/memory`, `/spaces/<id>/agents`, `/spaces/<id>/computers`, `/spaces/<id>/apps`, `/spaces/<id>/secrets` | The [pages of one space](/docs/spaces/web/#pages-of-a-space). The ID stays the same when you rename or move the space |
| `/spaces/<id>/limits`, `/spaces/<id>/activity` | `Limits and budget` and `Activity`. `/spaces/<id>` opens `Limits and budget` |
| `/hub/providers` | The accounts the server keeps and [lends](/docs/serve/hub/#hub-provider-accounts) to nodes, `Sign in`, custom providers, and access to models |
| `/hub/mcp` | The server's own MCP servers, which ones it may [lend](/docs/serve/hub/#hub-mcp-servers), and the nodes each one is assigned to |
| `/hub/env` | The server's variables and the [entries it lends](/docs/serve/hub/#hub-env-and-secrets) to nodes |
| `/hub/secrets` | The server's [secrets](/docs/secrets/#manage-secrets) and [browser profiles](/docs/serve/browser/#browser-profiles) across spaces |
| `/hub/library` | The [hub library](/docs/serve/hub-library/) of skills, prompts, and commands |
| `/hub/memory` | The server's [memory collections](/docs/memory/global/#the-memory-page) and their notes, and the nodes that sync each shared collection. `/hub/memory/<collection>` opens one collection, `/hub/memory/<collection>/notes/<name>` one note, and `/hub/memory?view=activity` the [activity](/docs/memory/global/#the-memory-page) of every collection |
| `/hub/projects` | The [projects](/docs/projects/#hubs-and-nodes) of the server and the nodes it manages, each machine's folders, and the folders and merges that wait for a decision |
| `/hub/devices` | The signed-in [devices](/docs/serve/sign-in/#devices) |
| `/hub/integrations` | The server's [integrations](/docs/integrations/) |
| `/hub/apps` | The server's [apps](/docs/apps/page/), their health, and `/hub/apps/<name>` for each app's triggers, runs, tools, and revisions |
| `/hub/computers` | The server's [computers](/docs/computers/), and `/hub/computers/self/<name>` for each one's details and terminals |
| `/hub/messaging` | [`Agents and topics`](/docs/messaging/web/#the-messaging-page) across all spaces, including `Overview`, `Inbox`, and `Map` |
| `/hub/connect` | The [caudra connect](/docs/connect/#set-up) status and setup |
| `/hub/push` | Whether this browser shows the server's [notifications](/docs/serve/sign-in/#browser-notifications), and the button that turns them on or off |

The server's own machine is `self`, as in `/nodes/self/providers`. A machine the server does not list shows a notice that no such node is paired.

The question mark beside a page's title, a section's heading, or a dialog's title opens the [built-in docs](#built-in-docs) at the section about it.

- The docs open beside the page, and the address keeps them open across a reload. A dialog closes first, so the docs are not hidden behind it.
- To resize the docs, drag the divider between them and the page, or focus the divider and press the arrow keys. This browser remembers the width.
- Below 1024 pixels wide, the docs cover the page.

### Provider accounts dialog

`Provider accounts` in `Settings` > `Manage`, or in the command palette, shows account states, quota windows, and reset times.

- Once a node is paired, the dialog groups the accounts by machine: this server first, then each paired node it [manages](/docs/serve/nodes/#manage-a-node).
- Each machine's quotas stay separate. The dialog never adds subscriptions of two machines together.
- A node that is offline, that another server manages, or whose Caudra cannot link with this server's says so under its name, and the other machines still show.
- When a read fails, the dialog keeps the accounts it listed last for that machine and shows how long ago that was.
- The refresh button beside the title asks this server and each managed node that is linked now for new readings.
- Select a machine's name to open its `Providers` page, or `Open Nodes` for the [Nodes](/docs/serve/nodes/) page.

## Built-in docs

The `Docs` tab reads the docs that shipped with the server, the same pages as `/docs` in the TUI, without leaving the page.

- With no page open, the tab lists every page under its group. Choose a page in the contents to read it, and a section under it to jump there.
- In a wide panel the contents stay beside the page. In a narrow one, `Contents` shows them. As you scroll, the contents and the line above the page name the section at the top.
- `Back` and `Forward` step through the pages and sections you opened.
- After you close the tab or switch sessions, the tab reopens at the section you were reading. Every session shares that place.
- The link button beside a section copies its address on caudra.ai.

`Search the docs` finds sections containing every search word, best matches first, with matches marked. Results show any spelling correction. Choose a result to read it or press `Escape` to clear the search.

Ways to open the docs:

- A link to `https://caudra.ai/docs/` in a reply or a docs page opens in the tab. Hold `Ctrl`, `Command`, or `Shift` while clicking, or middle-click, to open the site instead.
- The `?` button in the `Files`, `Changes`, `Artifacts`, and `Tasks` panels, and in `Devices`, `Nodes`, and `Notifications`, opens the section about that panel.
- `Mod+/` opens the tab with its search focused.
- The phone bottom bar has no `Docs` button. On a phone, open the tab from a docs result in the palette, a `?` button, or a docs link.

## Center tabs

The center of the page holds tabs: a [chat](/docs/serve/chat/) for each session you open, the server's [terminals](/docs/serve/terminals/), the pages of the [built-in browser](/docs/serve/browser/), and the files and diffs you open from [Files and Changes](/docs/serve/files/).

`New tab` beside the tabs offers these items, and `Ctrl+N` or `Alt+N` lists the same items in the same order in the `New` picker:

1. `New session`
2. Under `Open`, `New terminal` and `New browser tab`
3. Under `New file`, `Markdown file…`, `Spreadsheet…`, `Excalidraw drawing…`, `Typst document…`, and `Text draft`, as [New files](#new-files) describes

- In the picker, type to filter, and `Enter` opens the selected item, `New session` at first.
- With no session open and no project picked, the picker offers `New terminal in…` and `New browser tab in…` instead, which list every machine's checkouts and projects. Choosing one opens the tab there and leaves the picked project as it was.
- A terminal or page that you open takes focus. Pages that the agent or a popup opens, and terminals that another device opens, join the tab bar without taking focus.

Every copy on the page says what it copied without showing the text. For a path, link, or commit ID, it names the kind, as in `Path copied`. For other text, it gives the size, as in `Copied 3 lines` or `Copied 42 characters`. A token or password you copy never shows on screen, and a screen reader never reads it aloud.

### Open sessions in tabs

Any number of chats can be open, each in its own tab, and panes can show them side by side. A chat tab shows the session's title. Point at it to see the whole title, the linked machine it runs on, if any, and its directory.

| To | Do this |
|---|---|
| Start a session in a new tab | Choose `New session` to [write a prompt and choose where to run it](/docs/serve/chat/). The chat takes that tab. Starting from [Home](#home) opens the chat in a new tab |
| Show a session | Click it in the sidebar. Its tab comes to the front. A session with no tab replaces the session in the chat you focused last |
| Open a session in a new tab | Middle-click it, or choose `Open in new chat tab` from its menu |
| Open a session in a new pane | `Open to the side` opens it in a new pane to the right |
| Open a session in a chosen place | With a mouse, drag it from the sidebar onto a tab bar, or onto a pane's edge to split the pane |

- A fork opens in a new pane beside the chat it came from.
- The `Mod+K` palette has `Open Home`, `New session tab`, `New session to the side`, and `Close chat tab`.
- The address, the sidebar's highlight, and the `Files` and `Changes` panels follow the chat you focused last.

### Panes

You can split the workspace into up to 8 panes.

- Drag a tab along its bar to reorder it, onto another pane to move it, or to a pane's edge to split the pane.
- Drag the divider between two panes to resize them.
- In a tab bar, the arrow keys, `Home`, and `End` move focus without selecting a tab. Press `Enter` or `Space` to select it.

A new tab opens in the pane you used last. From the [graph tab](/docs/serve/files/), opening works differently so the graph stays in view:

- A commit, diff, or file that you open from the graph tab opens in the pane you used before the graph's pane. With one pane, it opens in the graph's pane.
- A preview opened this way leaves the keyboard in the graph, and a tab that stays open takes it.
- In the graph tab and in `Graph` under `Changes`, hold `Ctrl`, `Command`, or `Alt` while you open a commit or a file to open it in the next pane to the right, or in a new pane when there is none.
- Middle-click opens it in a tab that stays open and leaves the keyboard where it is.

Below 1024 pixels wide the tabs of every pane share one list, which the number in the tab bar opens, and tabs cannot be dragged or split there.

### Tab actions

`Tab actions` beside the tabs, and a tab's right-click menu, list the tab's actions in groups. A shortcut or a tab count shows at the right of an item.

| Group | Actions |
|---|---|
| Close | `Close tab`, `Close others`, `Close to the right`, `Close saved`, and `Close all`. The last four skip pinned tabs |
| Copy | `Copy path` and `Copy relative path` for a file or a diff, `Copy path` for a terminal's current directory, `Copy link address` for a page, and `Copy commit ID` for a commit |
| Files | `Reveal in Files`, which selects the file in the tree, `Open changes` for a changed file, `Open file` for a diff, and [`Add to session`](/docs/serve/composer/#add-to-a-session) |
| Keep | `Keep open` for a preview tab, and `Pin tab` or `Unpin tab` |
| Split | `Split right`, `Split down`, `Split left`, `Split up`, and `Move to pane` with each other pane's number. These do what dragging does |
| Tab kind | `Rename session` and [`Open in terminal`](/docs/serve/terminals/) for a chat, and a terminal's own items |

### Pinned tabs

Pin a tab to keep it at the front of its pane.

- Pinned tabs come first, a divider follows the last one, and they stay in view while the rest of the tab bar scrolls.
- A pin button replaces a pinned tab's close button. Click the pin button to unpin the tab.
- New tabs and the preview tab open after the pinned tabs.
- Dragging a tab among the pinned tabs pins it, and dragging it past them unpins it.
- A tab keeps its pin when it moves to another pane, and the saved layout keeps pins through a reload.
- Middle-click closes an unpinned tab and leaves a pinned one open.
- [Home](#home) always comes first and has neither button.

### Close tabs

Closing a tab ends what it shows only for terminals and pages.

| Tab | Closing it |
|---|---|
| Terminal | Closes the terminal |
| Browser page | Closes the page in the browser |
| Chat | Leaves the session running and listed in the sidebar |
| [Home](#home) | Not possible. Closing every other tab leaves Home showing |

Closing tabs asks first when a file among them has unsaved edits, an [untitled file](#new-files) has text, or several tabs include a terminal.

- For one file, the dialog offers `Save`, `Don't save`, and `Cancel`. `Save` on an untitled file asks where to save it, and closes the tab once saved.
- For several tabs, the dialog names what would be lost, and `Cancel` closes nothing. Click a file or terminal it names to close the dialog and show that tab.
- An empty untitled file closes without asking. A file that is still saving stays open.

A hidden chat, terminal, or file editor keeps its screen and scroll position. A browser page connects to the built-in browser only while its tab is visible. Diffs and media files also load only in visible tabs.

### Layouts per project

The page saves its panes and their tabs in this browser, one layout for each project row, worktree row, and `All projects` in the sidebar, up to 32 of them. A project's row and its main checkout's row each have their own.

- Picking a row puts the shown layout aside and shows that row's layout, or that row's [Home](#home) the first time. Nothing closes or stops when you switch.
- Each browser tab keeps the layout of the row it picked.
- When you open a session that neither the picked row lists nor its tabs hold, from search, a link, or Back, the page picks a row that lists it. Of those rows, it picks the one whose tabs you saw last, else the session's worktree. The session opens without switching if you picked `All projects` or no row in the selected [space](/docs/spaces/#in-the-web-ui) holds it.
- When [`Open in terminal`](/docs/serve/terminals/) moves a session into a terminal, its chat leaves every layout.
- A removed project or worktree takes its layout with it.

## Home

Home is the first tab of its pane in every layout, and each layout has exactly one. Its projects and sessions follow the row you pick in the sidebar.

- Home cannot be closed, unpinned, dragged, split, or moved to another pane.
- Its tab shows a house. Point at it to read `Home` and the picked row's name. Below 1024 pixels wide, the list of tabs spells out `Home`.
- `Open Home` in the `Mod+K` palette, or `Overview` under the sidebar's projects, shows it.

The heading names the picked row, or `All projects`. When the row holds a single checkout, the branch follows the heading, with `Open board` for the [board](/docs/board/), `Open graph` for the commit graph, and `Open terminal`. Any other picked row gets `Open terminal` alone. `Search` opens the `Mod+K` palette.

On a new server, `Getting started` lets you add a project folder, connect a model provider, and start your first session, as [First run](/docs/serve/#first-run) describes. If the default model's provider already has an account or needs none, the model's name appears beside the completed provider step.

Below the heading, Home [starts a session](/docs/serve/chat/) in a new tab and stays open. A row of buttons opens a `Terminal` or a `Browser tab` and makes a `Markdown` file, a `Spreadsheet`, a `Drawing`, a `Document`, or a `Text draft`, as `New tab` does. In a single checkout they open there, and elsewhere a button asks where first. Below 1024 pixels wide, the kinds of file share one `New file…` menu.

### Home lists

Home shows these lists, each hidden while empty:

| List | Shows |
|---|---|
| `Needs you` | `See all` opens the full list. Below it are sessions waiting on you, held up by a [model provider](/docs/serve/chat/#model-provider-problems), or stopped by a failure, the most pressing first. Then come reviews, quotas and sign-ins, and the [apps](/docs/apps/page/#health) of every space whose health is `Failing`, `Outcome unknown`, `Needs setup`, or `Limited`, with the main reason. Click an app to open its page |
| `Working` | The sessions running a turn, the latest to start first. The heading counts them, such as `Working · 2` |
| `Resume` | Up to eight of the newest other sessions |
| `Commit graph` | When the row holds a single checkout, its ten newest commits on their lanes. Click one to open it, or `Open graph` for the whole graph |
| `Projects & worktrees` | When the row holds more than one checkout, each checkout with what its sessions do, newest work first. A worktree that a session added follows the checkout where that session works, indented, and its chip opens that session. Click a row to pick it in the sidebar. Its `New session` button opens a `New session` tab there. Its `⋯` menu has `Open board`, `Open graph`, and `Open terminal` |

- `Needs you`, `Working`, and `Resume` show three rows each, and `Projects & worktrees` shows five. `Show all` lists the rest.
- On Home, `Needs you` and `Working` list sessions from every [space](/docs/spaces/#in-the-web-ui) in the picked project or worktree. The sidebar lists them across all projects.
- When Home's pane is at least 896 pixels wide at the default text size, `Commit graph` or `Projects & worktrees` shows in a second column beside the sessions. Otherwise Home shows one column.

These lists start folded to one line that sums them up. Click a line to open it, and this browser remembers which you left open.

| List | Shows |
|---|---|
| `Recent files` | The five files this browser opened last in the picked row, newest first. A preview counts once you keep it open. A file deleted from disk leaves the list |
| `Board cards` | The cards still open on the boards of the listed repositories, newest change first. Click one to open it on its board |
| `Apps` | [Apps](/docs/apps/) in or shared with the open space or any space inside it, the least healthy first, with their health unless it is `OK`, last run, and next trigger. Click an app to open its UI in a tab, or its page when it has no UI. `All apps` opens the [Apps page](/docs/apps/page/) for the open space |
| `Machines` | Each paired machine and whether it is online, once you have paired one. Click one to open its page |

- A row opens in a new tab and leaves Home where it is. A row from another machine shows the machine's name.
- An open folded list shows five rows. `Show all` lists the rest, except in `Apps`, where `All apps` takes its place.

## New files

`New file` in `New tab`, and the matching buttons on [Home](#home), make a new file or an untitled tab.

| Item | Makes |
|---|---|
| `Markdown file…` | `untitled.md`, which opens in the editor, ready to type in |
| `Spreadsheet…` | `untitled.xlsx`, one empty sheet |
| `Excalidraw drawing…` | `untitled.excalidraw`, an empty canvas |
| `Typst document…` and `Document` | A `.typ` file from a template, as [Documents](/docs/documents/#in-the-web-ui) describes |
| `Text draft` | An untitled tab that saves nothing to disk until you save it |

The first three make an empty file on disk and open it. Their dialog picks a worktree the way `Save…` does below, starting with the checkout you are in, and suggests the name above. `Create` never replaces a file. When the name is taken, the dialog says so and stays open for another name.

### Text drafts

`Text draft` opens an empty tab named `Untitled-1`, or the lowest number no other untitled tab holds. The text you type stays in this browser's local storage until you save or close the tab, so a reload keeps it.

- While the tab is empty, `Select a language` picks its language.
- Once you type, Caudra guesses the language from how the text starts: a `#!` line, an Emacs or Vim modeline, `<?xml`, `<!DOCTYPE html>`, `<?php`, YAML front matter, a Markdown heading, or text that parses as JSON.
- When the text shows none of these and has at least 20 non-blank lines and 400 characters, the browser sends its first 4 KiB to the Caudra server that served the page. The server returns a language when it is confident enough, and stores none of the text. Nothing else leaves the browser before you save.

The language button shows the language of a file or untitled tab. Use it or `Change language` in the `Mod+K` palette to choose a language, `Plain text`, or `Auto-detect` from the name or text. Your choice survives a reload and keeps the undo history.

### Save a draft

`Save…` or `Mod+S` in an untitled tab asks where to save it.

1. Pick a worktree on any machine.
2. Pick the worktree itself or that project's `Plans`, `Memories`, or `Scratch` folder. `Config` is listed too on a machine that serves terminals.
3. Type a folder, completed from the folders already there. Caudra creates the folders that are missing.
4. Edit the name. It starts as `untitled-1` with the extension of the shown language, or `.txt`, and the dialog shows the full path.

- When a file with that name exists, the dialog asks before replacing it. A replace fails if the file changes while it saves, and Caudra never replaces a binary file with text.
- The saved file takes the untitled tab's place, and the browser drops its copy.
