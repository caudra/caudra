---
title: "Chat"
description: "Start sessions, follow a conversation, and read tool output in the Caudra Serve web UI."
---

[Home](/docs/serve/web-ui/#home) and every `New session` tab let you write the first prompt before choosing where to run it. Open `New session` from the sidebar or, below 1024 pixels wide, from `Menu` at the end of the tab bar.

1. Write a prompt or leave the box empty for a blank chat.
2. Check the mode, model, and folder around the prompt. To work on a separate Git branch, turn on `New worktree`.
3. Choose `Start and send` to send the prompt or `Start session` to start without one. On desktop, `Enter` starts the session and `Shift+Enter` adds a line. On a phone, `Return` adds a line.

Caudra offers the tab's own folder first, then the project or worktree selected in the sidebar. If neither sets the folder, the choice depends on the [space](/docs/spaces/#in-the-web-ui):

- With no space selected, Caudra offers the focused chat's directory or the checkout you used last.
- With a space selected, Caudra looks for the last checkout that space can use, then one in an inner space. If it finds neither, choose a folder.

| To | Do this |
|---|---|
| Switch folders | Open `Choose a place` and search by machine, project, branch, or path. Select a result to use it |
| Choose a space | The space name beside the folder opens a list if several spaces can use that folder. Choosing one sets where the new chat works |
| Add a project | Choose `Browse folders…` and select a folder or type its path |
| Change models | If the machine supports model selection, choose a model in place of the default. If the provider has no account on the server, choose `Connect` |
| Set reasoning effort | If the model offers `Effort`, choose a level for the first prompt or leave `Default`. The chip and `Default` name the level the session opens with: `always_thinking` when set, else the level last chosen for that model. If Caudra cannot confirm your choice, it keeps the prompt as a draft in the new chat |
| Change the mode | Choose `Plan` or `Build`. The chip starts on the folder's [`ui.default_mode`](/docs/configuration/#ui), which is `plan` unless you set it, and marks it `Default`. Starting from a project's `New chat` or from `New session` in an `Add to session` menu uses the default |

With `New worktree` on, Caudra creates the worktree only when you start the session:

- The new branch starts at the selected checkout's last commit, even with a detached `HEAD`. Uncommitted changes stay in the original checkout.
- The name field beside `New worktree` holds a generated branch name, which also names the worktree's directory. Caudra never uses your prompt to name it. Type over it to choose your own, or clear it to get a new generated name. To choose another base, open the worktree settings and use `Start from`.
- If the branch already exists, choose another name. If the connection drops during creation, check the list for the new worktree before retrying.
- If Caudra creates the worktree but cannot start the session, retry in the same worktree. If the chat opens but the prompt fails to send, it stays in the composer.

The session opens at `/sessions/<id>`, so a reload or a copy of the link in another tab opens the same session. The address names only the session. The page asks the server where the session runs and loads it there, so a link cannot choose the directory. When the server does not list the session, the page asks you for the project directory.

## Sessions in the sidebar

Each session appears in one sidebar section. Archived sessions take precedence, followed by sessions that need you, pins, working sessions, unread completions, and recent sessions.

```mermaid
flowchart TD
  Row[Session] --> Archived{Archived?}
  Archived -->|yes| A[Archived]
  Archived -->|no| Needs{Waits for you or failed?}
  Needs -->|yes| N[Needs you]
  Needs -->|no| Pin{Pinned?}
  Pin -->|yes| P[Pinned]
  Pin -->|no| Work{Working?}
  Work -->|yes| W[Working]
  Work -->|no| Done{Done and unread?}
  Done -->|yes| D[Done]
  Done -->|no| R[Recent]
```

| Section | Holds | Order |
|---|---|---|
| `Needs you` | Sessions that wait for an approval, a secret, an answer, or a decision on a finished plan, sessions whose [model provider does not answer](#model-provider-problems), and sessions whose last turn failed, from every project and linked process, whichever row you picked | Sessions in the picked row first |
| `Working` | Sessions with a [Working](/docs/serve/events/#session-status) status that need nothing from you, from every project and linked process | The session that started working last first. Each keeps its place while it works |
| `Pinned` | Pinned sessions in the picked row, which stay there while they work | The order you gave them |
| `Done` | Unpinned sessions with a [Done](/docs/serve/events/#session-status) status. `Mark all as read` at the heading clears that status from all of them, which moves them to `Recent` | |
| `Recent` | The rest of the picked row's sessions, under `Today`, `Yesterday`, `This week`, and `Older` when they span more than one | Newest first |
| `Archived` | Archived sessions. The section loads when you open it | |

- `Needs you` and `Working` sit above the sidebar's pages. Each shows the first three rows and the open session if it comes later. `Show all` opens the full list. `Needs you` also lists sign-ins, quotas, reviews, and apps that need attention.
- Click a section's heading to fold or open it. This browser remembers your choice. `Archived` starts folded. `Done` never folds.
- Switching to a chat tab scrolls its session's row into view. `Pinned` opens if it holds the session. `Needs you`, `Working`, and `Recent` show the open session even when folded.
- Below the project switcher, a section's heading stays at the top of the list while you scroll through its sessions.
- Lists load 100 sessions at a time, with `Show more` for the next page.

### Session rows

`Needs you` and `Working` show the status icon and title on one line. If you have several spaces, the space name follows. Other session rows in the sidebar show up to three lines.

| Line | Shows |
|---|---|
| First | The [status](/docs/serve/events/#session-status) icon and the title. A session that is not working shows how long ago it changed |
| Second | The project and branch, unless you picked that project or worktree. If you have several [spaces](/docs/spaces/), the space name comes first. The row omits the picked space's name, or the project's own space if you picked only a project. The line also shows the count of subagents and shell commands the session runs, an icon while a terminal has the session open, and the machine's name when another machine holds the session |
| Third | For a session that works or waits for you and has a plan, one dot per step around the current step, as many as the sidebar's width holds, and how many steps are done, such as `3/7` |

The plan dots use these marks:

- A green dot is done, an amber ring is in progress, a hollow dot is still to do, and a faded dot was cancelled.
- Stacked dots at either end stand for the steps that do not fit.
- Rest the pointer on a dot to see its step, or on a stack to list its steps.

Rest the pointer on a row, or move the keyboard focus to it, to see a card about the session. The card shows its status, checkout, model, when it last changed, its last and first prompts, the subagents and shell commands it runs, and up to 12 steps of its plan around the current one, one per line. For a session open in the page, the card also shows how full its context is. The card closes once the pointer leaves the row and the card, or the focus moves on.

### Session actions

Right-click a session in the sidebar or use the button beside its title to open its actions. The button shows when the pointer or the keyboard focus reaches the row, and always on a touch screen. On a touch screen, touch and hold the row for the same menu.

| Action | Effect |
|---|---|
| `Open in new chat tab`, `Open to the side`, and `Open in new browser tab` | Open the session in another tab, pane, or browser tab |
| `Pin` or `Unpin` | Changes the pin. [`Needs you`](#sessions-in-the-sidebar) takes precedence |
| `Move pin up` and `Move pin down` | Reorder a pinned row, as dragging it or pressing `Alt+Shift+ArrowUp` or `Alt+Shift+ArrowDown` does |
| `Rename` | Opens a field for the title. `Rename session` in a chat tab's right-click menu, or in the `Session menu` at the end of the status line, opens the same field in a dialog |
| `Archive` or `Unarchive` | Archives the session at once or restores it to the active list |
| `Fork` | Forks the session |
| `Copy link` | Copies the session's link |
| `Delete…` | Asks first, then deletes the session, its history, and its links to [board](/docs/board/) cards. You cannot undo it. A working session stops first |

- Pinning, reordering, archiving, and renaming offer `Undo`. `Mod+Z` undoes the latest change outside a text field, editor, terminal, or dialog. Undo history lasts until this page reloads.
- The page cannot delete a session open in a terminal, and that row's `Delete…` says so.
- A server without open-session rename support asks you to close the session first.

To archive or delete several sessions together, hold `Command` on Mac or `Ctrl` elsewhere and click each row, or hold `Shift` and click to add every row from the last one you clicked.

- A bar above the list counts the selected rows. Its `Archive` archives them all, and one `Undo` restores them.
- Its `Delete` deletes them all after one confirmation, and so does `Delete N sessions…` in the actions of any selected row. Deleting stops at the first session the server refuses.
- `Escape` or `Clear` drops the selection.

### Pick a project or worktree

Select `All projects` or the current name beside `Graph` in the sidebar. Pick a [project or worktree](/docs/serve/projects/) to see its sessions. If you have several spaces, the [switcher at the top](/docs/spaces/web/#switch-spaces) narrows the list to the space you pick and the spaces inside it.

| Pick | Lists |
|---|---|
| A worktree | Sessions in it and its subdirectories, including sessions opened through a symlink |
| A project | Every session in it, in each of its worktrees too |
| `All projects` | Every session on this server in the selected space and the spaces inside it, or every session on this server if you have not picked a space |

- To see all sessions of a [linked machine](/docs/serve/nodes/), pick its projects. `Needs you` and `Working` show its sessions whatever you pick.
- Each tab remembers the row and space you pick. A new tab opens on the row picked last in any tab of this browser. If a project or worktree disappears or leaves the selected space, the list returns to `All projects` in that space. If the space disappears, the project or worktree stays selected.
- Each project or worktree keeps its own [center tabs](/docs/serve/web-ui/#center-tabs). Picking a row opens its tabs and their focused chat, if any. Switching spaces keeps an open chat.
- Picking the row that is already picked changes nothing and keeps the open chat. `Overview` shows the row's [Home](/docs/serve/web-ui/#home).
- Every session keeps running, and the browser's Back button returns to the session you left.
- The [event stream](/docs/serve/events/) keeps the list and the projects current. The list loads again when the page opens a session it does not hold.

The sidebar search stays within the selected project or space. Each match shows the passage that matched, with the searched words marked. While the server is still indexing messages, the search says so and asks again until indexing finishes.

### Browser tab title

The browser tab's title starts with the number of sessions in `Needs you`, then names the focused tab and where it lives, and ends with Caudra, such as `(2) Fix the login form · orca · Caudra`.

| Focused | Title |
|---|---|
| Chat | The session's title and directory |
| File | Its name and worktree, with `●` in front while it has unsaved changes |
| Terminal | Its title and directory |
| A phone panel other than `Tabs` | The panel's name |
| Signed-out page | `Sign in · Caudra` |

## The conversation

Each open session shows what it does beside its name, as [Session status](/docs/serve/events/#session-status) describes. When a session fails to load, the page names the directory it tried to open it in.

A session that another process holds shows depending on how it is shared:

| Session | What the page shows |
|---|---|
| A linked TUI's session | Opening its tab connects to its native owner, with live chat and controls. The TUI keeps running and saving the session |
| A public session that another process holds but does not share | A notice naming the holder's kind and process ID, without the conversation. The composer stays disabled until you close the session there, use `Open here` after it is released, or [move it to the server](/docs/serve/composer/#take-over-a-session) |
| A private TUI session | Nothing. The session appears nowhere in the browser while the TUI holds it |

### Prompts

`Enter` sends the prompt and `Shift+Enter` adds a line. The reply and the model's reasoning stream in as they arrive. See [Composer](/docs/serve/composer/#composer).

- While a turn runs, a prompt can go next, guide the running turn, or replace it.
- `Stop` cancels the turn. When a prompt started the turn, `Stop` also drops the prompts this tab queued since it opened. Prompts that other tabs queued run next.
- `Stop` applies only to the last run the page showed. If that run ended, the page says so and leaves the next run alone.

Replies and tool output show as Markdown:

- HTML in them shows as text.
- Web and email links open in a new tab, and a link to anywhere else shows as plain text.
- A footnote mark jumps to its note in the same reply, and the note's arrow jumps back.
- An image that names a file in the session's worktree shows as a thumbnail that opens the image viewer. A relative path starts from the session's directory. A web image shows as a link rather than loading.

### Media

Attached images and image tool results open from thumbnails. Stored PDF attachments open from document chips. SVG illustrations, charts, and tables from the `render` module show just before the reply, as [Inline visuals](/docs/serve/previews/#inline-visuals) describes. `render.html` results show live sandboxed pages. Stored media can open in the `Artifacts` panel, and stays available after a page reload while a session references it.

### Tool calls

Tool calls show as cards with structured results, live shell output, annotations, and decision summaries.

- Commands, `code` snippets, subagents, image generation, and MCP tools show on the card how long they have run. Other calls show it in the card's `⋮`. A time under one second also shows only there.
- Consecutive routine calls fold into work summaries, with failures marked.
- Consecutive notices about the environment, mode, or memory fold into a count. Select the count to see the titles, then a title to read its details. Errors and notices that need action stay visible.
- Click anywhere on a card's or a summary's line to open or fold it.
- When a [space](/docs/spaces/) blocks a call, a card below it names the space and offers to [allow it](/docs/spaces/limits/#allow-something-from-a-chat).
- File changes show the same diffs as the [workbench](/docs/serve/files/), with a `Split` toggle. Read and search cards link to the file and line, which open in a center tab.

Cards fold by these rules:

- A card that opened only because it was running folds once your next prompt starts. If you can see the card at that moment, it waits until you scroll it out of view, and the row you are reading stays where it is.
- Writes, diffs, failures, and approvals never fold. A folded run still shows its cancelled calls and the calls a response left behind.
- A card you opened or closed yourself stays that way.
- `Density` in [Controls](/docs/serve/composer/#session-controls) changes folding for the session in this browser. `Compact` folds the work as soon as its turn ends. `Expanded` shows every call in a run and folds nothing until you fold it.

### Changed files

Select the info icon below a reply to see the file tree and the lines added and removed in that turn. Open a file to compare the edits in unified or split view, or open it in a center tab.

- A turn that ran a shell command, a subagent, or a `code` snippet says that edits made by commands may be missing, because those can change files without saying which.
- The list loads as the turn scrolls into view and refreshes when the turn ends.

### Side questions

A side question asks the model about the conversation without adding to it. To ask one, select `Side question` at the end of the status line below the message box, or type `/btw <question>` in the composer. The panel opens beside the conversation, or at the bottom of a phone screen.

- The model answers from the conversation so far, with read-only tools, and the answer never joins the conversation.
- The answer's text, reasoning, and tool calls stream into the panel of every tab on the session. The panel shows the thread as one conversation, with each question as a prompt and tool calls as cards. Its row menus offer only copy, review, and cite actions.
- If the provider reports how much of the prompt it has read, the panel shows the same `Processing prompt` bar and read rate as [the status line](#while-the-provider-has-not-answered) until each response starts. Otherwise, it says what the request waits for.
- A question asked in another tab, on another device, or with `/btw` in the TUI that holds the session shows there too, under `Asked from` and who asked it. The TUI shows the questions a browser asks the same way.
- A follow-up continues the side conversation. Select `New thread` beside Close to start without the earlier questions.
- While the model answers, `Stop` replaces `Ask` in the message box. You can draft a follow-up, but you need to send it yourself once the answer ends. Stopping the side answer keeps your draft and leaves the main chat running.
- A session that has not sent a prompt yet refuses side questions.

Type `/` in the panel to list its commands:

| Command | Effect |
|---|---|
| `/new` | Starts a new thread and asks any text after it there |
| `/catchup [focus]` | Asks for a summary of the session so far, headed `Catch me up`. Works in the composer too |
| `/summarize` | Runs the panel's summary button |
| A [custom command](/docs/commands/#custom-commands) | Asks its text, with your arguments filled in |

Other commands do not run in side questions, and the panel keeps what you typed.

### Summaries from side questions

The button below the message box depends on where you opened the side question. Use the button beneath the result to fill a draft or form without sending it.

| Opened from | Button | Result |
|---|---|---|
| The chat | `Summarize for chat` | A message that stands on its own, worded as your message to the agent. `Use in chat` adds it to the message box after any draft and closes the panel |
| `Ask about this` on a question form | `Suggest an answer` | Answers to the form. Caudra checks the reply against the form's questions and options, and asks once more when it does not match. `Apply to form` picks the suggested options, fills in typed answers, adds the reason for each answer to the form's note, and returns to the form |
| `Ask about the plan` on the `Plan complete` card | `Refine plan` | Instructions for revising the plan. `Use in chat` adds them to the message box and closes the panel |

- If the second answer still does not match the form, the panel says so, and you can still copy it.
- Forms from an MCP server and secret prompts offer no suggestion.

### Approvals and questions

In Ask mode, a tool that needs approval shows a card with what it would do: the command, the diff of a file edit or the whole content of a file write, the permission scopes each choice covers, any decision engine caution, and the tool's exact input. Below it is one button per choice, named as Caudra names it, such as allowing it once or rejecting it. Once you use [spaces](/docs/spaces/), another button [blocks the tool in the whole space](/docs/spaces/limits/#block-a-tool-from-a-permission-prompt).

Questions from the `question` tool and forms that an MCP server asks for show as a form with a field per answer: text, a number, a checkbox, or a choice of one or several. The form checks required fields and numbers before it sends.

Select the title line of an approval or question card to fold or open the card.

When a `question` form asks more than one question:

- Its header counts the answered ones, such as `1 of 3 answered`, and each question shows whether it has an answer.
- Until every question has one, the main button reads `Next unanswered` with how many are left, and moves to the first question without an answer. `Enter` in a field does the same, and sends the form once every question has an answer.
- `Send anyway` first lists each question with its answer, or `(no answer)`. `Send` then sends the form as it is, and `Back` or `Esc` returns to it.

| Control | Effect |
|---|---|
| `Skip` | Declines a form |
| `Ask about this`, or `F2` | Opens a [side question](#side-questions) with the card's questions and choices as context, so you can ask what they mean before you answer. Works on a question, a form, or a plan's choices |
| `Add note` | On a `question` form, writes a note that the agent gets with your answer or your dismissal |
| `Later` in `More actions` (`⋯`) | Where the agent can [defer the question](/docs/sessions/background-tasks/#deferred-questions), lets it continue and keeps what you picked. The question waits aside until you press `Show` |
| `Dismiss` in `More actions` | Closes the card without an answer |
| `Stop agent` in `More actions` | While the agent that asked runs, stops it. On a subagent's question, it stops that subagent, and the main agent carries on. On a `question` form with a note, it moves the note to the message box |
| `Next` and `Put aside` | On a deferred question, `Next` shows the next one, and `Put aside` hides them all |

- When the turn ends with every deferred question aside, the oldest one shows again, as in the TUI.
- Once you answer, the `question` card in the timeline shows each question with the options it offered, your picks marked, and anything you typed or wrote as a note. It folds with the rest of the turn's finished work, as `Density` sets.
- When the same session is open in two tabs, both show the card, and answering in one clears it in the other.

### Finished plans

When the agent finishes a plan in Plan mode, `Plan complete` appears above the message box with the same choices as the TUI. Select the title to hide or show the choices without answering.

| Choice | Effect |
|---|---|
| `Implement plan` | Switches the session to Build and runs the plan in it |
| `Clear context and implement` | Starts the plan in a new session, opens that session in a tab, and switches this one to Build |
| `Refine plan` | Hides the card in this page and moves the focus to the message box |
| `Ask about the plan` | Opens a [side question](#side-questions) about the plan and leaves it waiting |

- The session stays in `Needs you` until you send a prompt, switch it out of Plan, implement the plan, revert it, or move it to another directory or prompt profile.
- When the server cannot start the new session, the session stays in Plan with its plan waiting.
- A server restart loses a waiting plan in a session running inside the server.

### Todo list

When the model keeps a todo list, the status line below the message box shows a checklist icon with how many items are done, such as `3/7`. A plain ACP agent's plan shows the same way.

- Point at the icon to see the item in progress. Click it, or press `Alt+T`, to open the list above the message box, with the same status icons as the TUI.
- The list shows up to eight items, and scrolls to keep the item in progress in view until you scroll it yourself.
- This browser remembers whether the list is open, and a new list never opens it.
- While a subagent's conversation is open, the list is that subagent's, under `Task:` and its name. When the subagent wrote its list before the messages that loaded, its conversation loads earlier messages until it finds the list.
- On a phone, the count and `Alt+T` open the list in a sheet.
- Each update shows in the timeline as `Updated todos` with the count and its list open. The list folds with the rest of the turn's finished work, as `Density` sets.

### Subagents

Subagents appear in the timeline as compact cards.

- A card's head shows the subagent's label, its status, such as `Running` or `In background`, and how long it has run.
- While the subagent runs, `Activity` shows its last 10 steps, with individual calls under each batch. Use `Open conversation` for the full history.
- When the subagent finishes, the card switches from `Activity` to `Results` to show the reply. Select `Brief` for the instructions or `Details` for run information.
- A background command's card shows its latest output beside `Open in Tasks`.
- While a subagent or command runs, the card's `⋯` menu holds `Move to background`, where the server offers it, and `Cancel subagent` or `Stop task`, which ask for confirmation.
- `Move to background` lets the turn that waits on the subagent go on without it. The subagent keeps working, and its card and `Tasks` say `In background`.

A nested subagent's approval or question shows where its parent can find it:

- An approval or a question from a subagent that another subagent started shows in the conversation of the subagent that started it, at its call. `Waiting for you` in the status line names the asking subagent and opens that conversation.
- When the starting subagent has already ended, the request shows at the main conversation's card for the subagent it descends from. `Waiting for you` then names the subagent still working under it and marks that subagent's card `Needs your answer`.
- When more than one could have asked, `Waiting for you` says that a subagent of that one asked, and marks none.

### Subagent conversations

`Open conversation` shows a subagent's conversation in place of the main one, or beside it on a wide screen. Find, row menus, and following new output work as in the main chat.

- `Load earlier` at the top, or scrolling there, reads the messages the subagent saved before.
- Select the status in the header for `Subagent details`, including the model, elapsed time and links to the conversations that started it.
- In a split view, drag the divider to resize the conversation. This browser remembers the split.
- Its `⋯` menu holds `Move to background`, `Stop subagent`, `Retry now`, `Model and effort`, and `Ask about this task`, which asks a side question without interrupting it.

The message box at the bottom guides the subagent:

- `Send guidance`, or `Enter`, queues your message for its next step.
- `Replace…` in the send menu asks first, then ends its current turn and starts a new one with your message.
- Neither undoes work already done.
- When the subagent takes no guidance, such as after it finished, the box stays and a line under it says why.

### Status line

Select the info icon below a reply to see that turn's [changed files](#changed-files), duration, token counts and cost when available.

The status line below the message box sums up the session in these parts:

| Part | Shows |
|---|---|
| Activity | What the turn is doing and how long it has run, or [what a request waits for](#while-the-provider-has-not-answered) before its answer starts |
| [Activity chips](#activity) | Running subagents and shell commands, `Waiting for you`, and hooks |
| [Todo count](#todo-list) | How many items of the todo list are done |
| Context and spend | How full the context window is, as a bar and a share, the tokens used out of the window, and what the session spent. Select it for the session's input, output, cache read, and cache write tokens, its cost, and its number of turns |
| Queue count | How many prompts wait. Select it to open the [queue tray](/docs/serve/composer/#steer-a-running-turn) |
| Goal | The active goal or autopilot, which opens [Session controls](/docs/serve/composer/#session-controls) |
| Machine | The [linked node](/docs/serve/nodes/#nodes-in-the-web-ui) the session runs on. On a phone, it moves into `Session menu` |
| `Side question`, `Controls`, and `Session menu` | The [side question](#side-questions) panel, `Session controls`, and the session's menu. On a phone, the first two move into `Session menu` |

As the line narrows, it hides the tokens used, then the bar.

### Activity

Chips in the status line below the message box count the session's work, and show only while their count is above zero.

| Chip | Lists |
|---|---|
| `Running` | The running subagents with their status and elapsed time. Choosing one opens its conversation |
| `Shells` | The running shell commands, the same way. Choosing one opens its output |
| `Waiting for you` | Opens the conversation of a subagent that asks a question or for approval |
| `Hooks` | The armed [hooks](/docs/hooks/), with failures you have not seen marked. Opens them in `Session controls` |

- An hourglass marks work that the turn waits for, and a stack of layers marks work in the background.
- In a narrow chat, the chips fold into one, such as `2 running`, that opens the same lists.
- A subagent's conversation shows the same chips in its head.

### Model and modes

The pickers below the message box switch the model, thinking effort, Build or Plan, and permissions.

- The model picker searches the server's catalog and puts `Favorites` first. Its stars are shared with the TUI and other clients.
- Thinking effort appears only for models that support it.
- The mode picker stands out while it holds `Plan`. The permissions picker turns the warning colour and shows a shield while it holds anything other than `Ask`.
- In a narrow chat, the pickers take a row of their own, and the [status line](#status-line) goes below them.

The server's permission flags apply to every session a browser opens or reloads. `caudra serve --yolo` starts each one in Full access, and `--auto` in Auto, over the mode a session saved. Without them, a new session starts in the mode of its [space](/docs/spaces/#permission-mode-of-a-space), or else in the one that global `always_yolo` and `always_auto` set, as [Permissions](/docs/permissions/) describes. Anyone signed in to the server gets that mode.

## Reading the timeline

The chat timeline follows new output until you scroll away. `Jump to latest` shows how many new rows arrived while you were reading.

- A long session opens on its latest messages. Scrolling to the top loads the 50 before them, back to the session's first prompt. Messages from before a compaction load too, below a `Context compacted` divider.
- Switching sessions restores their scroll positions within the tab.
- On desktop, the turn numbers along the right edge jump to earlier prompts.
- `Mod+F` searches the loaded messages and tool titles. `Enter` moves to the next match, `Shift+Enter` moves back, and `Escape` closes search.

Prompts and replies render Markdown:

- Code blocks show syntax colours, the language in a corner, and buttons that wrap long lines and copy the code. With a mouse, the buttons appear when you point at the block or focus it. `Wrap lines` also applies to shell output, editors and diffs. The browser remembers the setting.
- A shell call numbers the lines of its command and output when there is more than one. Selecting and copying leave the numbers out.
- A shell command shows one statement to a line, and long `&&` chains and pipelines break after each operator. A `code` snippet is laid out the way Prettier lays out TypeScript. `Format code` on a command or snippet switches every one back to how the model wrote it, and the browser remembers the choice. Copying gives the text as written.
- Math between `$…$`, `$$…$$`, or `\(…\)`, or in a `\[…\]` that starts a line, renders locally with KaTeX. A price such as `$5` stays text.
- [Pele](https://pele.run) draws Mermaid diagrams in the page's light or dark theme. It draws every Mermaid diagram type with the diagram's own styles and configuration, and leaves out links and images. A diagram over 16 KiB or 500 edges, or one Pele cannot read, stays as source.
- No renderer loads scripts or fonts from another server.

Reasoning opens by default. Select its title to fold or reopen it. The row shows `Thinking` with a running clock while the model reasons, then a title and duration when available. A duration under one second shows only in the row's `⋮`.

Live reasoning shows up to 10 lines. It follows the newest lines like live command output. Click or tap inside the window and scroll up to pause. Scroll to the end or select `Resume` to follow new output again.

When reasoning ends, the last lines stay visible. Select `Show full reasoning` to read a longer passage in the conversation, then `Show less` to return to the preview.

Each tool icon shows the call's status in its lower corner. A check mark means the call succeeded.

Large structured tool results load their first page when you expand the card. `Load next page` fetches more. The browser limits a deferred result to 32 MiB. While you scroll through an open card, its header stays at the top of the timeline, and the headers of cards inside it stack below.

The [status line](#status-line) shows the session's token and cost totals.

## Row menus

Every prompt, reply, reasoning row, and tool card has a `⋮` menu. It shows details such as creation time, model, thinking level, duration, tool name, and whether a call started early. A tool result's token estimate is not a billed count.

- With a mouse, the `⋮` appears on hover or focus. On a touch screen it always shows and opens a wide menu.
- Right-click also opens the row menu, except on selected text, links, images, text fields, and code editors, where the browser menu stays available.

| Row | Actions |
|---|---|
| Prompt | `Copy`, `Cite in composer`, `Quote in another session`, `Edit`, and `Retry` on the last prompt where the session supports it. `Fork before this prompt` opens a new session with the earlier conversation and leaves the original unchanged |
| Reply | `Copy response` copies all replies to the prompt. If there are several, `Copy this message` copies only the selected reply |
| Reply, reasoning, or completed tool call | `Fork here` where the session supports it |
| Tool call | Also copies input or output and opens available files, full output, or subagents |
| Row inside a subagent | Facts, copy, and review actions |

`Revert…` opens a dialog to restore the conversation, files, or both. A prompt reverts to before that prompt, and other rows keep the conversation through that row.

1. A file revert first prepares a preview without changing anything.
2. Select `Revert` again to apply it.
3. Where the session supports undo, the result offers `Undo`. `Undo the last revert` stays in row menus and `Controls` while it is available.

Copying selected chat text or choosing `Cite in composer` uses the same [Markdown as the TUI](/docs/markdown/#copying).

| Selection | What you get |
|---|---|
| Within a code block | Code as shown |
| Within one row | Markdown source |
| Across rows | A section per row, headed `## User` or ``## Tool: `shell` `` for example |

## Tool output

While a tool card's output grows, its scroll box follows the end. Scroll up to stop following, and scroll back to the bottom to follow again.

`Open output` on a shell call, in its `⋮` menu, or on a background command's card opens the command's output beside the conversation, or over it in a narrow pane.

- The output updates while the command runs, including in the background on a server that streams it, and stays open after the command ends.
- The head shows the command's status, whether it runs in the background, and its elapsed time.
- `Show in chat` scrolls the conversation to the call, and opens the subagent's conversation first when a subagent ran it. A subagent's conversation has the same button, which shows the call that started the subagent.
- The head's `⋯` menu copies the command or its output and opens a background command in `Tasks`.
- While a command holds up its turn, `Move to background` lets the turn go on without it, and `Stop command` asks first, then stops it while the turn goes on. Both need a server that offers them. A background command has `Stop command` too.

Other tool output details:

- `Review passages` in a row menu lets you select source lines, collect notes across rows, and insert them into the composer as one collapsed paste. See [Review in the web UI](/docs/review/#in-the-web-ui).
- What the decision engine decided shows as `◆` chips on tool cards, batch rows, and the message or notice that a turn's decision belongs to, as [Decision rows in the transcript](/docs/permissions/auto-mode/#decision-rows-in-the-transcript) describes. Click or tap them for the details.
- A filtered shell result says how much smaller its output got. Point at or tap that line to see the printed and read sizes in bytes and the filters that ran.
- Guiding or replacing a subagent is not available from timeline controls.

## While the provider has not answered

A slow or overloaded provider can take a while to start its answer. After two seconds without output, the status line says where the request stands and for how long:

| Status line | Meaning |
|---|---|
| `Waiting for Anthropic · 6s` | Caudra sent the request, and the provider has not responded |
| `Anthropic accepted the request · 14s` | The provider responded, but its answer has not started |
| `Anthropic is slow to respond · 48s` | The wait is longer than usual for this model on this machine. Without earlier requests to compare with, that is 30 seconds |
| `Provider is overloaded · retrying in 12s` | The request failed, and Caudra tries again when the time runs out |
| `Processing prompt` with a bar | The provider reports how much of the prompt it has read. The bar marks the share read from cache apart from the rest. Point at the bar or focus it for the exact counts |

Point at the line to see the model. A subagent's card and conversation show the same for its own requests, and so do side questions and incognito chats.

When a request is slow or waits to be retried, these buttons appear above the message box:

- `Send again` stops the slow request and sends it once more. The new request may lose its place in the provider's queue, and the provider may bill both. Caudra never does this on its own.
- `Retry now` ends the wait after a failed request.
- `Switch model` opens the model picker. The model you pick takes over the request.

`Send again` works only until the answer starts. Side questions and incognito chats show the status without the buttons.

### Model provider problems

A session moves to `Needs you` when its model provider, or the provider of one of its subagents, stops answering:

- No quota is left. The session moves at once.
- Requests have failed for two minutes, or the next retry is due only after that. This covers outages, rate limits, and connection errors.

The full `Needs you` list shows details when available, such as `Review auth · OpenAI has no quota left · resets Mon, 9:00 AM`. Open the row to go to the conversation that waits, then choose `Switch model` or `Retry now`. The session leaves `Needs you` once the provider answers.

For what the main agent does about a waiting subagent, see [Tasks waiting for a model provider](/docs/sessions/background-tasks/#tasks-waiting-for-a-model-provider).

## Connection

A turn continues if you close or reload the tab. By default, local sessions run inside the server and stop with it. [Session hosts](/docs/serve/#session-hosts) let turns continue across server restarts.

If the page loses its connection, it reports that it is reconnecting and keeps retrying. On reconnect, it reloads the sessions it shows. A session waiting for worktree removal reloads after it moves.

- Each session keeps showing what it showed until its new copy arrives.
- Until then, and when a session fails to load, you cannot send it a prompt, stop its turn, or change its model or modes. What you type stays in the box. A reload tries a failed session again.
- When the server is still sending the page an earlier session, or is busy starting many other sessions, the session says `Catching up…` and the page tries again shortly.
- A new session that the server is too busy to start opens once it can, and the page says why when the server stays busy.
- A reload does not bring back the rows of subagents that finished in an earlier turn. The transcript's card for each subagent still shows what it returned.

### Resumed after a restart

When a server stop or crash interrupts a session, [Resuming after a restart](/docs/sessions/#resuming-after-a-restart) describes how work picks back up. The first page to open the session shows a notice above the prompt box. The notice says what was cut off, the turn or how many tasks, and whether the tasks restarted.

| Notice | When | Your next prompt |
|---|---|---|
| `Resumed after interruption` | Caudra picked the work back up | Continues a cut-off turn |
| `Interrupted when Caudra stopped` | Caudra did not pick the work back up, as with `resume_interrupted = "off"` or work that stopped long ago | Starts a new turn that is told what was cut off |

- The notice goes away once a turn starts in the session, wherever it was started, including a turn that Caudra starts without a prompt, such as for a hook.
- When the first page reconnects and loads the session again, it shows the notice only while no turn has started since the interruption.
- Caudra tells only the first page. Another tab or device that opens the session later, or the same tab reloaded, shows no notice.
- When you [move a session to the server](/docs/serve/composer/#take-over-a-session), the page that moved it shows the notice.

### Large messages

The browser gets a shortened copy of very large output. The session keeps everything, and the page says what it does not show.

- Long text can still appear in full. When it exceeds the browser's size limits, the page cuts it short.
- Tool output, a diff, or a long list, such as a plan, is cut short with a note of how much is not shown. An image shows as a note in its place.
- A model, mode, or permissions picker whose list is cut short says how many more choices it held, below the ones it offers. When whole settings are left out, `+N` after the pickers counts them. Point at it for the note.
- A message that cannot be cut short enough shows as a note in its place.
- A message whose session, tool call, or address alone is too long for the browser does not reach it at all. A tool call left out this way shows as one note per turn that a tool call could not be shown. When a turn or a subagent ends, any of its tool cards still running show `Interrupted`.
- An answer that is too large, such as a page of the session list, comes back as an error.

If an approval or question is too large to display, you cannot approve or answer it:

- An approval too large for the browser shows as a short note that offers only its reject choices and `Dismiss`. `Reject exact call for project` on such a note denies that exact call in this project, as it does on a full card.
- A question too large for the browser shows as a short note that you can only skip.
- When an open approval's details change, such as a new caution, its card shows the change, or turns into such a note when the browser can show the change only shortened.
- An approval or a question that cannot reach the browser even as a short note is cancelled, unless another client takes it.
- One asked while no page is open, or while every page just lost its socket, waits, and the next page that connects shows it.

### Chat socket

The page speaks the [Agent Client Protocol](/docs/acp/) to the server over a WebSocket at `GET /api/acp?node=self`, one JSON-RPC message per text message. The server opens the socket only for a page it served, as [API](/docs/serve/api/) describes for every request that changes something.

1. Trade a device token for a ticket with `POST /api/acp/ticket`. A browser cannot send an `Authorization` header on a WebSocket. A ticket works once and only for 30 seconds.
2. Open the socket and offer the ticket as a second subprotocol, `caudra.ticket.<ticket>`, beside `caudra.acp`. The server answers with `caudra.acp` alone. The ticket stays out of URLs, browser history, and request logs.

| Response | Cause |
|---|---|
| `403 Forbidden` | The socket comes from another origin. The server refuses it before it uses the ticket |
| `400 Bad Request` | The request is not a WebSocket handshake, or its `Sec-WebSocket-Key` is not one 16-byte key |
| `426 Upgrade Required` | The request asks for a WebSocket version other than 13 |
| `401 Unauthorized` | The socket has no fresh ticket |
| `503 Service Unavailable` | 64 sockets are already open |
| Close code `1007` | A message holds a line break |
| Close code `1009` | A message is over 32 MiB. The session that was loading says why, and loads again only when you open it again |

Open chat sockets are exempt from the [256-connection limit and 10-second lifetime](/docs/serve/#connection-limits). The server pings each socket every 15 seconds and closes it after 45 seconds without a reply. At a Caudra Connect address that takes HTTP/3, the page opens its sockets over WebTransport, as [Browsers](/docs/connect/#browsers) describes, and the server checks their origin and ticket the same way.
