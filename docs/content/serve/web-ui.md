---
title: "Web UI"
description: "The Caudra Serve web UI: the sidebar, center tabs, panels, server pages, and built-in docs."
---

The web UI has a sidebar for projects and sessions, [center tabs](#center-tabs) that hold the [chats](/docs/serve/chat/) of your sessions, and a collapsible right panel. Drag the dividers to resize the sidebar and right panel. The page remembers the widths and selected panel for each session in this browser.

Open **Provider accounts** from **Settings** or the command palette to see account states, quota windows, and reset times. Once a node is paired, the dialog groups the accounts by machine: this server first, then each paired node it [manages](/docs/serve/nodes/#manage-a-node). It asks at most four machines at a time. Each machine's quotas stay separate, and the dialog never adds subscriptions of two machines together. A node that is offline, that another server manages, or whose Caudra cannot link with this server's says so under its name, and the others still show. When a read fails, the dialog keeps the accounts it listed last for that machine and shows how long ago that was. The refresh button beside the title asks each managed node that is linked now, and this server, for new readings. Select a machine's name to open its **Providers** page, or **Open Nodes** for the [Nodes](/docs/serve/nodes/) page.

## Layout

On a screen 1024 pixels wide or more, the sidebar's first row has the sidebar toggle, **Search everything**, and **New session**. **Settings** at the sidebar's foot opens a menu with [**Devices**](/docs/serve/sign-in/#devices), [**Nodes**](/docs/serve/nodes/), and the other panels first, then **Appearance**, **Keyboard shortcuts**, and the server's version. Select the version to open its [Release notes](/docs/release-notes/) in the Docs panel. **Devices** and **Nodes** are greyed out while the server is unreachable. A collapsed sidebar keeps those four buttons in a rail 48 pixels wide. Under the first three, a folder button opens the list of projects. Between it and **Settings**, the rail shows an icon for each session in **Needs you**, **Pinned**, **Working**, and **Done**, in the list's order. When none of them holds the open session, a speech bubble icon at the end marks it. A number at an icon's corner counts the session's running subagents, and a dot means it has shell commands running. Point at an icon, or move the keyboard focus to it, to open the same card a [row](/docs/serve/events/#session-status) shows. Select a subagent or the count of shell commands in the card to show it in the session's chat, as a [row's card](/docs/serve/events/#session-status) does, and click the icon to open the session. The button at the end of the tab bar, in the top right pane when the tabs are split, opens and closes the right panel.

The right panel has **Files**, **Changes**, **Artifacts**, **Tasks**, and **Docs** tabs. **Files** shows the [workbench](/docs/serve/files/)'s file tree and **Changes** its Git changes. Files and diffs opened from either become [center tabs](#center-tabs). **Artifacts** opens the [pages, images, and files](/docs/serve/previews/) the conversation showed. **Tasks** lists the session's [background work](/docs/serve/composer/#background-work). **Docs** shows the [built-in docs](#built-in-docs). Closing the right panel offers an **Undo** button. As the panel narrows, its tabs hide their icons, then their names. Point at a tab without its name to see the name in a tooltip.

Below 1024 pixels wide, on phones and most tablets, the page shows one panel at a time. The bottom bar's icons switch between **Tabs**, **Files**, **Changes**, and **Tasks**. **Tabs** shows the center tabs. Its bar shows the open tab, with the sidebar toggle before it and **Menu** at the end, which holds **Search everything** and **New session**. The number beside the tab counts the open tabs of every pane: tap it to list them, pinned ones first, and pick one, close one, or touch and hold one for its menu. **New tab** sits above the list. Touch and hold the tab in the bar for its menu. The sidebar opens as a sheet. The **Session menu** at the end of the line above the composer holds **Side question**, **Controls**, **Rename session**, **Open in terminal**, and the full directory. While the sheet is closed, the toggle shows what the sessions in it do, other than the open one: the icon of their most pressing [status](/docs/serve/events/#session-status), how many sessions have it when more than one does, a robot icon with the number of running subagents, and a dot while shell commands run. Drag the sheet to the left to close it. The composer follows the visible viewport when the keyboard opens, and the bottom bar leaves room for the phone's home indicator. The keyboard opens only when you tap a text field. Opening the palette, a dialog, a rename field, or a terminal leaves it closed. Terminals and the fields for paths, names, and searches turn off word suggestions. Dragging or tapping away from the field closes it, and so does opening a sheet such as **Controls** or the queue. Closing the sheet leaves the keyboard closed. **Send**, **Stop**, and the buttons beside a field keep it open. Dialogs and sheets stay above the keyboard. While you type in the composer, a terminal, or a file with the keyboard open, the tab bar and the bottom bar hide to give you more room. Every other panel has the toggle and **Menu** at the ends of its top row. **Files** and **Changes** have no title row, because the bottom bar shows which panel is open, and their **?** button sits beside **Search**. Swipe in from the left edge to go from a panel back to **Tabs**, or from **Tabs** to the sidebar. On a phone, a tablet, or any touch screen, buttons and rows have touch targets of at least 44 pixels.

## Install as an app

To install the web UI as an app, choose **Install** or **Add to Home Screen** in the browser menu. Browsers install apps only from HTTPS pages or from `localhost`, so a phone needs the server behind a TLS proxy, as [Another device](/docs/serve/sign-in/#another-device) describes. The installed app opens full screen where the browser allows it, otherwise without the browser's address bar, and works only while it reaches the server. In a browser tab, **Full screen** in **Menu** hides the browser's bars, and **Exit full screen** brings them back. It shows only where the browser offers full screen.

## Accessibility and appearance

Tab reaches every control, and the focused control always shows an outline. Dialogs and sheets return focus to the control that opened them. In the file tree, the arrow keys, Home, and End move between rows, ArrowRight opens a folder, and Shift+F10 opens a row's actions. In the conversation, Shift+F10 or the menu key opens the actions of the prompt, reply, reasoning, or tool call that holds focus. Arrow keys move through the menu, typing finds an action, and Escape returns focus to its `⋮`. Screen readers announce a question from the agent when it arrives and the reply once the turn ends, rather than each streamed word. When the system asks for reduced motion, the page skips its animations.

**Theme** under **Appearance** in the **Settings** menu selects **Light**, **Dark**, or **System**. The saved choice applies before the app loads. The UI uses system fonts and loads no fonts or scripts from another server.

**Effects** under **Appearance** selects **Auto**, **Full**, or **Reduced**. **Reduced** replaces the blur behind dialogs and sheets with a plain dark backdrop and skips animations. **Auto** picks **Reduced** when the system asks for reduced transparency, or when the browser has no GPU and draws on the CPU, where each frame of a blur is slow. Terminals on such a browser draw without WebGL whatever the choice. Choose **Full** to keep blurs and animations anyway. This browser remembers the choice.

## Keyboard shortcuts

Press `?` or select **Keyboard shortcuts** in the **Settings** menu to list the shortcuts. Mod means Command on Mac and Ctrl elsewhere.

| Shortcut | Action |
|---|---|
| `Ctrl+N` or `Alt+N` | Open the **New** picker: chat, file, terminal, or browser tab |
| `Mod+K` | Search sessions, messages, docs, files, and actions |
| `Mod+/` | Search the [built-in docs](#built-in-docs) |
| `Mod+Alt+ArrowDown` or `Mod+Alt+ArrowUp` | Open the next or previous session, in the sidebar's order |
| `Mod+Shift+ArrowDown` | Open the next session in **Needs you** |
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

Search shortcuts work while typing, and `Mod+Shift+L` works in the file editor. `Alt+N` and `Alt+T` work in text fields and editors too, except on a Mac, where `Option+N` types a letter such as ñ. With focus on a question card, `Alt+N` opens the card's note instead. Most browsers open a new window on `Ctrl+N` before the page gets the key, so `Alt+N` is the one that works there. In a window where you [installed the web UI as an app](/docs/serve/web-ui/), `Mod+N` opens the picker as well. **New session** beside **Search everything** opens a **New session** tab. Other shortcuts leave text fields and editors alone. Terminals and open dialogs keep their keys. Undo in a text field, editor, or terminal belongs to that control.

`Ctrl+W` deletes the word before the cursor in a text field or editor, as it does in Caudra's TUI. A press stops after `/`, `=`, `:`, or `@`, so it takes `lib/` out of `src/lib/`. At the start of a line it deletes the line break, and when text is selected it deletes the selection. A browser tab on Windows or Linux closes on `Ctrl+W` before the page gets the key, so there the key works only in a window where you [installed the web UI as an app](/docs/serve/web-ui/). In that window, `Ctrl+W` outside a text field, editor, or terminal does nothing, so it never closes the window. On a Mac, `Ctrl+W` works in any tab, and `Command+W` still closes it. Before the page closes or reloads, the browser asks first when a chat tab's session has an unsent prompt, the focused field holds text, or a terminal tab is open. Terminals keep running in the server after the page closes.

## Search everything

The **Search everything** button opens the same palette as `Mod+K`. Its session results favor recent and frequent visits, recorded as layout data in this browser. **In messages** searches saved conversations across projects. While the server is still indexing them, it shows **Indexing messages…** and searches again until indexing finishes. **Docs** shows the five best sections of the [built-in docs](#built-in-docs). **Files** searches names in the current worktree. Without one, **Projects** lists the Git checkouts whose names match the query, and choosing one picks it as the sidebar does. Start a query with `>` to find an action, such as **Open Devices**, **Theme: Dark**, or **Effects: Reduced**. Arrow keys select a result and Enter opens it. On a phone, the palette fills the screen.

## Connection and links

The page follows the server through its [event stream](/docs/serve/events/). When the server stops, a banner says that it is unreachable, and it clears once the server answers again. Open tabs stay as they were behind the banner. A chat keeps its place, and terminals, editors, and panels stay open and reconnect once the server is back. A restarted server keeps the browser signed in. When the browser was signed out, the tabs give way to [the sign-in page](/docs/serve/#the-sign-in-page).

Every path outside `/api` and `/auth` loads the app, so a link such as `/sessions/<id>` opens it directly. The script and stylesheet files under `/assets/` carry a hash of their contents in their names, so browsers keep them for a year without asking again. The browser checks the page itself with the server on every load, so an upgraded server takes effect on the next reload. A missing file under `/assets/` gets `404 Not Found`, as does an unknown route under `/api` or `/auth`.

Session links also select a panel, such as `/sessions/<id>?panel=files`. `panel` accepts `files`, `changes`, `preview`, `tasks`, `docs`, or `chat` to close the panel. A file link such as `?file=src/main.rs:42` opens the file in a center tab at that one-based line. A diff link such as `?diff=src/main.rs` opens the file's working-tree diff, and adding `&staged=1` opens its staged diff. The page then removes `file` and `diff` from the address. A docs link uses `?panel=docs&doc=serve&section=devices`, with a page and a heading anchor from the docs site's addresses. A media link uses `?panel=preview&media=<sha256>`, with the stored file's 64-character lowercase hash, and opens that version of an artifact. `?panel=preview&artifact=<id>` follows an artifact's latest version instead. The Artifacts panel uses the conversation's media type when available, or asks the authenticated media endpoint with `HEAD`. Paths are relative to the session's worktree and must be URL-encoded when they contain reserved characters. Browser Back and Forward switch the focused chat's session without stopping any turn.

The page may load only the server's own scripts, styles, images, and fonts, and connect only to the server, including WebSockets to the same host and port. Inline scripts are blocked. The only inline styles allowed are the ones the page adds itself, such as the scroll lock while the sidebar is open on a narrow screen. Those carry a nonce that changes on every load.

## Server pages

**Devices**, **Nodes**, **Server settings**, **Integrations**, **Apps**, **Messaging**, **caudra connect**, and **Notifications** in the **Settings** menu, or in the command palette, open the server's pages in place of the workspace. The workspace keeps its tabs, terminals, and drafts behind them. A list of the pages runs down the left side, or across the top on a phone. **All apps** on [Home](#home) opens **Apps** too. **Workspace** at the top returns to the session you left, and so does a keyboard shortcut that acts on the workspace. Opening a page moves keyboard focus to its title, and the browser tab names the page and, on a node's pages, the machine. Each page has its own address, so Back, a reload, and a link reopen it:

| Address | Page |
|---|---|
| `/nodes` | Every machine, as [Nodes](/docs/serve/nodes/) describes |
| `/usage` | The [usage](/docs/serve/usage/#usage) of the server and every node it manages, added up |
| `/nodes/<id>/overview` | One machine's instances, policies, and grants. `/nodes/<id>` opens it too |
| `/nodes/<id>/usage` | One machine's [usage](/docs/serve/usage/#usage) |
| `/nodes/<id>/providers` | One machine's [providers](/docs/serve/node-settings/#node-providers) and their accounts, and on a paired node, the custom providers its managing hub lends it and the [hub provider accounts](/docs/serve/hub/#hub-provider-accounts) it may borrow |
| `/nodes/<id>/settings/<section>` | One machine's [settings](/docs/serve/node-settings/#node-settings). `/nodes/<id>/settings` opens the first section, and **Server settings** opens `/nodes/self/settings` |
| `/nodes/<id>/mcp` | One machine's [MCP servers](/docs/serve/node-settings/#node-mcp-servers), and on a paired node, the servers its managing hub lends it |
| `/nodes/<id>/env` | One machine's [variables and secrets](/docs/serve/node-settings/#node-env-and-secrets), and on a paired node, the entries its managing hub lends it |
| `/nodes/<id>/memory` | One machine's [memory collections](/docs/memory/global/#the-memory-page) and notes |
| `/hub/providers` | The accounts the server keeps and [lends](/docs/serve/hub/#hub-provider-accounts) to nodes, **Sign in**, and its custom providers |
| `/hub/mcp` | The server's own MCP servers, which ones it may [lend](/docs/serve/hub/#hub-mcp-servers), and the nodes each one is assigned to |
| `/hub/env` | The server's own variables and secrets, and the [entries it lends](/docs/serve/hub/#hub-env-and-secrets) to nodes |
| `/hub/memory` | The server's [memory collections](/docs/memory/global/#the-memory-page) and their notes, and the nodes that sync each shared collection. `/hub/memory/<collection>` opens one collection, `/hub/memory/<collection>/notes/<name>` one note, and `/hub/memory?view=activity` the [activity](/docs/memory/global/#the-memory-page) of every collection |
| `/hub/projects` | The [projects](/docs/projects/#hubs-and-nodes) of the server and the nodes it manages, each machine's folders, and the folders and merges that wait for a decision |
| `/hub/devices` | The signed-in [devices](/docs/serve/sign-in/#devices) |
| `/hub/integrations` | The server's [integrations](/docs/integrations/) |
| `/hub/apps` | The server's [apps](/docs/apps/page/), their health, and `/hub/apps/<name>` for each app's triggers, runs, tools, and revisions |
| `/hub/computers` | The server's [computers](/docs/computers/), and `/hub/computers/self/<name>` for each one's details and terminals |
| `/hub/messaging` | The [Messaging page](/docs/messaging/web/#the-messaging-page): the inbox, participants, topics, work, activity, and map of agent messaging across every machine |
| `/hub/connect` | The [caudra connect](/docs/connect/#set-up) status and setup |
| `/hub/push` | Whether this browser shows the server's [notifications](/docs/serve/sign-in/#browser-notifications), and the button that turns them on or off |

The server's own machine is `self`, as in `/nodes/self/providers`. A machine the server does not list shows a notice that no such node is paired.

The question mark beside a page's title, a section's heading, or a dialog's title opens the [built-in docs](#built-in-docs) at the section about it. They open beside the page, or over it on a phone, and the address keeps them open across a reload. A dialog closes first, so the docs are not hidden behind it.

## Built-in docs

The **Docs** tab reads the docs that shipped with the server, the same pages as `/docs` in the TUI, without leaving the page. With no page open it lists every page under its group. Choose a page in the contents to read it, and a section under it to jump there. In a wide panel the contents stay beside the page. In a narrow one, **Contents** shows them. As you scroll, the contents and the line above the page name the section at the top. **Back** and **Forward** step through the pages and sections you opened. After you close the tab or switch sessions, it reopens at the section you were reading. Every session shares that place. The link button beside a section copies its address on caudra.ai.

Type in **Search the docs** to search every section. The results list each section that holds every word, with the words marked, best first. Search corrects a misspelled word, and the results name the word it used. Choose a result to read its section. Escape clears the search.

A link to `https://caudra.ai/docs/` in a reply or a docs page opens in the tab. Hold Ctrl, Command, or Shift while clicking, or middle-click, to open the site instead. In the **Files**, **Changes**, **Artifacts**, and **Tasks** panels, and in **Devices**, **Nodes**, and **Notifications**, the **?** button opens the section about that panel. `Mod+/` opens the tab with its search focused. The phone bottom bar has no **Docs** button, so on a phone open the tab from a docs result in the palette, a **?** button, or a docs link.

## Center tabs

The center of the page holds tabs: a [chat](/docs/serve/chat/) for each session you open, the server's [terminals](/docs/serve/terminals/), the pages of the [built-in browser](/docs/serve/browser/), and the files and diffs you open from [Files and Changes](/docs/serve/files/). **New tab** beside the tabs offers **New session**, then under **Open** **New terminal** and **New browser tab**, then under **New file** **Markdown file…**, **Spreadsheet…**, **Excalidraw drawing…**, and **Text draft**, as [New files](#new-files) describes. `Ctrl+N` or `Alt+N` lists the same items in the same order in the **New** picker: type to filter, and Enter opens the selected one, **New session** at first. With no session open and no project picked, it offers **New terminal in…** and **New browser tab in…** instead, which list every machine's checkouts and projects. Choosing one opens the tab there and leaves the picked project as it was. A terminal or page that you open takes focus. Pages that the agent or a popup opens, and terminals that another device opens, join the tab bar without taking focus.

Every copy on the page says what it copied without showing the text. For a path, link, or commit ID, it names the kind, as in **Path copied**. For other text, it gives the size, as in **Copied 3 lines** or **Copied 42 characters**. A token or password you copy never shows on screen, and a screen reader never reads it aloud.

Any number of chats can be open, each in its own tab, and panes can show them side by side. A chat tab shows the session's title. Point at it to see the whole title, the linked machine it runs on, if any, and its directory. **New session** opens a tab that asks where to start, offering the focused chat's folder. The session you start there takes the tab. A session started from [Home](#home) opens in a new tab. Clicking a session in the sidebar brings its tab to the front. A session with no tab replaces the session in the chat you focused last. Middle-click a session, or choose **Open in new chat tab** from its menu, to open it in a new tab. **Open to the side** opens it in a new pane to the right. With a mouse, drag a session from the sidebar onto a tab bar to open it there, or onto a pane's edge to split the pane. A fork opens in a new pane beside the chat it came from. The `Mod+K` palette has **Open Home**, **New session tab**, **New session to the side**, and **Close chat tab**. The address, the sidebar's highlight, and the **Files** and **Changes** panels follow the chat you focused last.

Drag a tab along its tab bar to reorder it, or onto another pane to move it there. Drop it on an edge of a pane to split that pane in two, up to 8 panes. Drag the divider between two panes to resize them. In a tab bar, the arrow keys, Home, and End move between tabs without choosing one, and Enter or Space chooses the tab they are on.

A new tab opens in the pane you used last. A commit, diff, or file that you open from the [graph tab](/docs/serve/files/) opens in the pane you used before the graph's pane, so the graph stays in view. With one pane, it opens in the graph's pane. A preview opened this way leaves the keyboard in the graph, and a tab that stays open takes it. In the graph tab and in **Graph** under **Changes**, hold Ctrl, Command, or Alt while you open a commit or a file to open it in the next pane to the right, or in a new pane when there is none. Middle-click opens it in a tab that stays open and leaves the keyboard where it is.

**Tab actions** beside the tabs, and a tab's right-click menu, list the tab's actions in groups. A shortcut or a tab count shows at the right of an item.

- **Close tab**, **Close others**, **Close to the right**, **Close saved**, and **Close all**. The last four skip pinned tabs.
- **Copy path** and **Copy relative path** for a file or a diff, **Copy path** for a terminal's current directory, **Copy link address** for a page, and **Copy commit ID** for a commit.
- **Reveal in Files**, which selects the file in the tree, **Open changes** for a changed file, **Open file** for a diff, and [**Add to session**](/docs/serve/composer/#add-to-a-session).
- **Keep open** for a preview tab, and **Pin tab** or **Unpin tab**.
- **Split right**, **Split down**, **Split left**, **Split up**, and **Move to pane** with each other pane's number. These do what dragging does.
- **Rename session** and [**Open in terminal**](/docs/serve/terminals/) for a chat, and a terminal's own items.

Pin a tab to keep it at the front of its pane. Pinned tabs come first, a divider follows the last one, and they stay in view while the rest of the tab bar scrolls. A pin button replaces a pinned tab's close button, and clicking it unpins the tab. New tabs and the preview tab open after the pinned tabs. Dragging a tab among the pinned tabs pins it, and dragging it past them unpins it. A tab keeps its pin when it moves to another pane, and the saved layout keeps pins through a reload. Middle-click closes an unpinned tab and leaves a pinned one open. [Home](#home) always comes first and has neither button.

Closing a terminal's tab closes the terminal, and closing a page's tab closes the page in the browser. Closing tabs asks first when a file among them has unsaved edits, an [untitled file](#new-files) has text, or several tabs include a terminal. For one file, the dialog offers **Save**, **Don't save**, and **Cancel**. **Save** on an untitled file asks where to save it, and closes the tab once saved. For several tabs, the dialog names what would be lost, and **Cancel** closes nothing. Click a file or terminal it names to close the dialog and show that tab. An empty untitled file closes without asking. A file that is still saving stays open. Closing a chat's tab leaves its session running and listed in the sidebar. [Home](#home) never closes, so closing every other tab leaves it showing. A hidden chat, terminal, or file editor stays loaded, so it keeps its screen and scroll position. A browser page connects to the browser only while its tab shows, and a diff or a media file loads only while its tab shows.

The page saves its panes and their tabs in this browser, one layout for each project row, worktree row, and **All projects** in the sidebar, up to 32 of them. A project's row and its main checkout's row each have their own. Picking a row puts the shown layout aside and shows that row's, or that row's [Home](#home) the first time. Nothing closes or stops when you switch, and each browser tab keeps the layout of the row it picked. When you open a session that neither the picked row lists nor its tabs hold, from search, a link, or Back, the page picks a row that lists it: of those, the one whose tabs you saw last, else the session's worktree. With **All projects** picked, a session opens without switching. When [**Open in terminal**](/docs/serve/terminals/) moves a session into a terminal, its chat leaves every layout. A removed project or worktree takes its layout with it.

Below 1024 pixels wide the tabs of every pane share one list, which the number in the tab bar opens, and tabs cannot be dragged or split there.

## Home

Home is the first tab of its pane in every layout, and each layout has exactly one. It can't be closed, unpinned, dragged, split, or moved to another pane. Its tab shows a house. Point at it to read **Home** and the picked row's name. Below 1024 pixels wide, the list of tabs spells out **Home**. **Open Home** in the `Mod+K` palette shows it. Home shows only what the picked row in the sidebar holds.

The heading names the picked row, or **All projects**. When the row holds a single checkout, the branch follows the heading, with **Open board** for the [board](/docs/board/), **Open graph** for the commit graph, and **Open terminal**. Any other picked row gets **Open terminal** alone. **Search** opens the `Mod+K` palette.

On a new server, **Getting started** lets you add a project folder, connect a model provider, and start your first session. If the default model's provider already has an account or needs none, the model's name appears beside the completed provider step. The checklist disappears when all three steps are done. **Hide** dismisses it in this browser.

Below the heading, Home [starts a session](/docs/serve/chat/) in a new tab and stays open. A row of buttons opens a **Terminal** or a **Browser tab** and makes a **Markdown** file, a **Spreadsheet**, a **Drawing**, or a **Text draft**, as **New tab** does. In a single checkout they open there, and elsewhere a button asks where first. Below 1024 pixels wide, the kinds of file share one **New file…** menu.

These lists follow, each hidden while empty:

- **Needs you** lists the sessions waiting on an approval, a secret, an answer, or a finished plan, or stopped by a failure, the most pressing first. The [apps](/docs/apps/page/#health) whose health is **Failing**, **Outcome unknown**, **Needs setup**, or **Limited** follow, with the main reason, whichever row you picked. Click an app to open its page in place of the workspace.
- **Working** counts the sessions running a turn. Open it to list them, the latest to start first.
- **Resume** holds the newest of the other sessions.
- **Recent files** lists the five files this browser opened last in the picked row, newest first. A preview counts once you keep it open. A file deleted from disk leaves the list.
- **Projects & worktrees** shows when the row holds more than one checkout. It lists each with what its sessions do, newest work first. A worktree that a session added follows the checkout where that session works, indented, and its chip opens that session. Click a row to pick it in the sidebar. Its **New session** button opens a **New session** tab there. Its **⋯** menu has **Open board**, **Open graph**, and **Open terminal**.

The rest start folded to one line that sums them up. Click a line to open it, and this browser remembers which you left open.

- **Recent sessions** lists the rest of the eight newest sessions, with how long ago the newest changed.
- **Commit graph** shows the ten newest commits of a single checkout on their lanes. Click one to open it, or **Open graph** for the whole graph.
- **Board cards** lists the cards still open on the boards of the listed repositories, newest change first. Click one to open it on its board.
- **Apps** lists every [app](/docs/apps/) on the server, the least healthy first, with its health unless it is **OK**, its last run, and its next trigger. It shows while at least one is installed. Click an app to open its UI in a tab, or its page in place of the workspace when it has no UI. **All apps** opens the [Apps page](/docs/apps/page/).
- **Machines** lists each paired machine and whether it is online. It shows once you have paired one. Click one to open its page.

A row opens in a new tab and leaves Home where it is. A row from another machine shows the machine's name. **Needs you** shows three rows and the other lists five. **Show all** lists the rest, except in **Apps**, where **All apps** takes its place. Below 1024 pixels wide, Home shows one column.

## New files

**Markdown file…**, **Spreadsheet…**, and **Excalidraw drawing…** under **New file** in **New tab**, and the matching buttons on [Home](#home), make an empty file on disk and open it. The dialog picks a worktree the way **Save…** does below, starting with the checkout you're in, and suggests `untitled.md`, `untitled.xlsx`, or `untitled.excalidraw`. A Markdown file opens in the editor, ready to type in. A spreadsheet starts as one empty sheet and a drawing as an empty canvas. **Create** never replaces a file: when the name is taken, the dialog says so and stays open for another name. **Typst document…** and **Document** start a `.typ` file from a template, as [Documents](/docs/documents/#in-the-web-ui) describes.

**Text draft** opens an empty tab named **Untitled-1**, or the lowest number no other untitled tab holds. The text you type stays in this browser's local storage until you save or close the tab, so a reload keeps it. While the tab is empty, **Select a language** picks its language. Once you type, Caudra guesses the language from how the text starts: a `#!` line, an Emacs or Vim modeline, `<?xml`, `<!DOCTYPE html>`, `<?php`, YAML front matter, a Markdown heading, or text that parses as JSON. When the text shows none of these and has at least 20 non-blank lines and 400 characters, the browser sends its first 4 KiB to the Caudra server that served the page. A classifier built into the server returns the language when its score is high enough, and the server stores none of the text. Nothing else leaves the browser before you save.

The language button in the tab bar of a file or untitled tab shows the editor's language. Choose it, or **Change language** in the `Mod+K` palette, to pick another language or **Plain text**. **Auto-detect** goes back to the language that the file's name or the text suggests. The tab keeps your choice through a reload. Changing the language keeps the undo history.

**Save…** or `Mod+S` in an untitled tab asks where to save it. Pick a worktree on any machine, then the worktree itself or that project's **Plans**, **Memories**, or **Scratch** folder. **Config** is listed too on a machine that serves terminals. Type a folder, completed from the folders already there. Caudra creates the folders that are missing. The name starts as `untitled-1` with the extension of the shown language, or `.txt`, and the dialog shows the full path. When a file with that name exists, the dialog asks before replacing it. A replace fails if the file changes while it saves, and Caudra never replaces a binary file with text. The saved file takes the untitled tab's place, and the browser drops its copy.
