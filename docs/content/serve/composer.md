---
title: "Composer and session controls"
description: "Write prompts, attach files and images, and control a session and its background work from the web UI."
---

Use the composer below the [chat](/docs/serve/chat/) to send prompts or steer a running turn.

## Composer

The composer grows as you type and stays above the phone keyboard. `Attach` sits at the left edge of the message box and `Send` at the right edge. The [model and mode pickers](/docs/serve/chat/#model-and-modes) and the [status line](/docs/serve/chat/#status-line) sit below the box. To start a session with an editable draft, open `/new?prompt=Review%20the%20tests` on the server.

| Key | Action |
| --- | --- |
| `Enter` | Send the prompt or [queue it](#steer-a-running-turn) |
| `Shift+Enter` | Add a line |
| `Escape` | Close suggestions |
| `ArrowUp` in an empty composer | Recall a prompt sent from this browser |
| `ArrowUp`, `ArrowDown` after recall | Browse this session's recent prompts until you edit the text |

While offline, sent messages wait above the composer. Choose `Edit` to return one to the composer or `Cancel` to discard it. When the chat reconnects, it sends waiting messages in order, and a [retry](/docs/acp/prompts/#prompts-cancellation-and-steering) cannot run a prompt twice.

The model picker lists starred models under `Favorites`, then groups the rest by provider. The provider name stays at the top as you scroll. Select a star to add or remove a favorite without selecting the model. Changes from the TUI and other clients update the picker.

### Commands and mentions

The composer highlights available commands at the start of a prompt and recognized `@` mentions. Other `/` and `@` text stays plain.

| Type | Choose | Result |
| --- | --- | --- |
| `/` | A session command, skill, or MCP prompt | Suggestions include argument hints when available. |
| `@` | A listed session | Inserts `@session:<id>` without the transcript. |
| `@` | A suggested file in the session directory | Adds a file chip. When the server accepts the prompt, it reads the linked file as context or attaches the PDF. File suggestions need a listed project and server support for quick open. |
| `@` or `@server:` | An MCP resource grouped by server or limited to one server | Reads the resource immediately without approval, like an `@server:uri` mention in the TUI. |

After a turn stops or finishes, send `/continue` on its own to resume the conversation without adding a user message. If the session is still working, wait for it to finish or choose `Stop` first.

Send `/cd <directory>` to move the session to another directory, as [`/cd`](/docs/commands/#built-in-commands) does in the TUI. A relative path starts from the session directory, and `/cd` alone goes home. The next prompt works in the new directory. While the session works, the composer refuses `/cd` until the work finishes or you choose `Stop`.

To search resources, open `Attach` (the paperclip at the left edge of the message box) and choose `MCP resource`. The list tells you when servers are still starting and more resources can appear.

- Text appears as a quote chip, marked `(truncated)` if the server shortened it.
- Images become attachments. For other binary data, a chip says the content was not attached.

### Quote a selection

Select text in a reply, prompt, or tool output to cite it in a draft. On phones the button appears below the selection.

| Destination | Action |
| --- | --- |
| Current chat | Choose `Cite in composer` or press `Mod+Shift+L`. A toast confirms the quote if the composer is out of view. |
| Another chat | Use the chevron beside the button or `Quote in another session` in a prompt or reply's `⋮` menu. The [picker](#add-to-a-session) excludes the source session. |

In an open file, a diff, a text draft, or an app's source, the button over a selection and `Mod+Shift+L` [add it to a session](#add-to-a-session) instead.

Each quote chip names its source, such as `Reply` or a path and line numbers. The model receives quotes after the prompt under source headings. A quote holds up to 16 KiB of text, and the quotes in one message hold up to 64 KiB.

### Attach files and text

Paste images or PDFs, drop files anywhere in chat, or use `Images` or `PDF` in `Attach`. While you drag files over the chat, it shows where they land. Each message takes up to eight attachments, with a combined limit of 5 MiB.

- Images can be PNG, JPEG, WebP, or GIF. Pasting or picking HEIC or any other file type is refused.
- PDF drops, pastes, and the `PDF` item need a server that supports PDF prompts. Otherwise the item is disabled with `Needs a newer server`. A model that cannot read PDFs gets a note naming each attached PDF instead. The server refuses a prompt whose PDFs have more pages than the model reads in one request.
- Dropped files that are not images or PDFs, images and PDFs past the limits, and dropped folders upload to `.caudra/uploads` in the session's directory, with the [upload progress card](/docs/serve/files/#upload-files-and-folders). The draft links each file and folder once it is there. A `.gitignore` in that folder keeps uploads out of Git.
- Files and folders dragged from the [`Files` tree](/docs/serve/files/#move-and-copy-files-and-folders) onto the message box become mentions. The session must be on the same machine, and its directory must contain them.
- A session outside every listed project takes only images and PDFs.
- Pasting 32 KiB of text or more creates a text attachment. The model still reads it as context. The 512 KiB message text limit includes text attachments.

### Inspect attachments

Click a chip above the prompt to see what the model receives, or use its remove button. Chips and the editor summary estimate added tokens, such as `~1.2k tokens`, except for file mentions.

| Chip | What opens |
| --- | --- |
| Image thumbnail | The pencil opens the [image editor](#image-editor). |
| Quote, pasted text, or MCP text | An editor shows the source and heading the model reads. Use `Save` or `Mod+S`. Closing with unsaved edits asks first. |
| File mention | The path with `Copy` and, for files in the session worktree, a preview. The agent reads the file itself. |
| PDF document | The [PDF viewer](/docs/serve/previews/) |

### Steer a running turn

`Send` becomes `Next` while prompts wait or a turn runs, including a turn started in a shared TUI. Open the arrow beside `Next` for the other actions and their keys.

| Action | Key | When the prompt runs |
| --- | --- | --- |
| `Next` | `Enter` | After the current run |
| `Guide` | `Ctrl+Enter` or `Cmd+Enter` | During the turn. Guidance waits under `Guide` until the turn accepts it, then appears in chat. |
| `Replace` | `Ctrl+Shift+Enter` or `Cmd+Shift+Enter` | In place of the running turn |

The queue survives closing or reloading a tab. All attached tabs and the shared TUI see changes. The queue count in the [status line](/docs/serve/chat/#status-line) opens the tray above the message box, or a sheet on a phone. The tray groups prompts by section with sender, mode, and attachments.

- Drag a row, open `⋯`, or use the [queue keys](/docs/queue/#in-the-web-ui) to move, edit, send, or delete prompts. Unsaved edits do not delay a prompt. A prompt open in the TUI editor stays unchanged.
- `Together` lets compatible waiting prompts share the next turn, then turns itself off.
- `/compact` sent while a turn runs waits in `Up next` as a row that no prompt moves past.
- If another tab or the TUI changed the queue first, the tray shows the latest state and tries a move once more if it still applies. Otherwise the change does not apply and the tray says why.
- `Stop` cancels the turn. If a prompt started it, `Stop` also drops prompts this tab queued since opening. Other tabs' prompts run next. A failed turn leaves waiting prompts queued.

### Submit in Plan

Selecting `Plan` while `Build` work runs stops nothing. The session stays in `Build` until the work ends, and the line below the composer says `Plan selected, Build in force until the work ends`, also after a reload.

Sending a `Plan` prompt during a `Build` turn, subagent, or shell job opens `Submit in Plan`, as in the TUI. The dialog stays with the session across tab switches.

| Choice | Result |
| --- | --- |
| `Keep editing`, `Escape`, or click outside | Return the prompt and attachments to the composer. |
| `Queue in Plan` | Wait for all work, including background tasks and reports, then run in `Plan`. |
| `Stop work and submit in Plan` | Stop the work and send immediately. If work cannot stop, chat explains why and returns the unsent prompt to the composer. |

The queue tray marks a `Plan` prompt that waits for the work. `Stop work and run` in its menu stops the work and runs the prompt next. Switching back to `Build` hides this action, and the waiting prompt still runs in `Plan`. To run it in `Build`, delete it and send it again.

A prompt sent from the queue tray cannot open the dialog, so the tray says to send it from the composer. A session linked from another Caudra process never asks.

### Edit or retry a prompt

`Edit` asks before removing an earlier prompt and everything after it in all attached tabs. The prompt and attachments replace your draft, and focus returns to the composer. Files stay unchanged.

- Editing is unavailable during a turn or while a question awaits an answer.
- `Retry` reruns the last prompt. If disabled with `Needs a newer server`, update the server.

### Drafts and history

This browser keeps text drafts, quotes, and prompt history per session without syncing them to other browsers or the TUI.

- History holds up to 40 prompts per session. The browser saves up to 30 sessions within 2 MiB of text.
- Reloading loses other unsent attachments and history entries over 32,768 characters.

### Image editor

Open the image editor from an image chip's pencil or a [browser screenshot](/docs/serve/browser/). Tooltips show Excalidraw shortcuts. Digit keys work by position on any keyboard layout.

| Tool or action | Shortcut | Use |
| --- | --- | --- |
| `Select` | `V` or `1` | Click a mark, `Shift+click` to toggle it, or drag from empty space to enclose marks. `Escape` clears the selection. |
| `Rectangle` | `R` or `2` | Drag a box. Hold `Shift` for a square. |
| `Arrow` | `A` or `5` | Drag an arrow. Hold `Shift` for multiples of 15°. |
| `Pen` | `P` or `7` | Draw freehand. |
| `Label` | `T` or `8` | Click, type, then press `Enter`. Double-click or press `Enter` on a selected label to edit. Empty text deletes it. |
| `Numbered marker` | `M` | Click for consecutive numbers starting at 1. |
| `Eraser` | `E` or `0` | Drag across marks to delete them. |
| Color | `S`, then `Q`, `W`, `E`, or `R` | Red, yellow, green, or blue, respectively |
| `Highlight fill` | `G` | Tint boxes with their color. |
| `Size` | `Mod+Shift+<`, `Mod+Shift+>` | Shrink or enlarge lines, arrowheads, markers, and text together. Choose `Small`, `Medium`, `Large`, or `Extra large`. |

Color, size, and fill apply to selected marks. Drag to move them, holding `Shift` for a straight move. Drag a box corner or arrow end to reshape it.

| Shortcut | Action |
| --- | --- |
| `Mod+A`, `Mod+D` | Select all, duplicate selection |
| Arrow keys | Move 1 screen pixel, or 5 with `Shift` |
| `Delete` or `Backspace` | `Delete mark`: delete the selection and renumber the markers after it. |
| `Mod+Delete` or `Mod+Backspace` | `Clear marks` |
| `Mod+Z` | `Undo` |
| `Mod+Shift+Z` or, outside macOS, `Ctrl+Y` | `Redo` |
| `?` | List shortcuts |
| Wheel, `Space`+drag, middle-button drag, or two-finger touch drag | Scroll or pan |
| `Mod`+wheel or trackpad pinch | Zoom at the pointer. On touch screens pinch with two fingers. |
| `Mod+=`, `Mod+-` | Zoom in or out like the corner buttons. The maximum is eight times the fitted size or 100%, whichever is larger. |
| `Mod+0` | Zoom to 100%. |
| `Shift+1` or click the percentage | Fit the whole image. |
| `Shift+2` | Zoom to the selection or all marks. |

An image takes up to 100 marks. On a PDF page or a video frame, the marks of the file's other notes count toward the limit.

`Save` draws the marks into the image and labels the chip `with marks`. The editor keeps the original, so reopening it changes the marks, and removing them all restores the image. The model receives the marked image, then a list of marks with pixel positions and label text.

## Add to a session

Add files, diffs, notes, artifacts, graph selections, browser tabs, app sources, pull requests, or issues to a session draft.

| Control | Action |
| --- | --- |
| `Add to Fix the login form` or `Add selection to Fix the login form` | Add directly to the named session. |
| Chevron (`Choose session…`) | Open the `Add to a session` picker. A button without a suitable session reads `Add to session` and opens the picker. |
| `Add to session` in a menu | List up to five sessions, default first, then `Choose session…` and `New session in` the source project if available. |

Each picker row explains the match and shows project, machine, and waiting attachments. It starts with the session's [space](/docs/spaces/), unless that is `General`. Type to filter by title and folder. Use arrow keys to move and `Enter` to add.

| Group | Sessions |
| --- | --- |
| `Suggested` | Up to five, including your last choice for this source, sessions that ran, checked out, or published an app, the open session, and worktree or project matches |
| `Needs you`, `Working`, `Finished` | Remaining sessions, including the latest 20 finished ones |
| `Older`, `Archived` | Search results from the server and every linked machine |

`New session` at the bottom or `Mod+Enter` starts a session and adds to it. The button names the project of the source. If the session opens in a space other than `General`, the button names that space first, as in `New session in Release · api`.

For sources without a project, such as apps or pull requests, choose a project in the list beside the button. The list starts on your last choice. While a space is picked in the sidebar, it starts on a project of that space, or on `Choose a project` if there is none.

- This browser remembers the session you pick for each source, such as each file, browser tab, app, or pull request, and never swaps it for another. When that session is archived, deleted, or on a machine that is offline, the button opens the picker, which says the session is no longer available.
- A toast names the destination and chat opens there. Browser tabs and app `Source` tabs stay in front and offer `Open chat` in the toast.
- Files added from `Files` or a tab menu are links. Only sessions on the same machine whose directory contains the file accept them. A toast explains refusals.

## Session controls

Open `Controls` at the end of the [status line](/docs/serve/chat/#status-line), or in `Session menu` on a phone, to see `Session controls` beside chat or at the bottom of a phone screen.

Every session offers `Density` last to set how much finished work stays open in the timeline. Each section shows the response or refusal reason.

Of the [experimental native controls](/docs/acp/session-controls/#native-session-controls-experimental), server-started sessions list only `Stop` and `/compact`. Sessions shared by another Caudra process can offer more.

| Control | Use |
| --- | --- |
| `Goal` | Set a condition or check its status, check count, last reason, and whether autopilot set it. In `⋯`, use `Replace` to change it or confirm `Clear goal`. Results stay until `Dismiss` or `New goal`. |
| `Autopilot` | Toggle autopilot. Turning it on with a typed condition and no goal also sets the goal. |
| `Hooks` | Use `⋯` for `Pause all` or `Resume all`. Each hook shows its state, such as `Needs approval`, the reason, and a `⋯` menu to arm or disarm it. |
| `Model and effort` | Change the model or thinking effort. The next request uses it. A new model also takes over a request whose answer has not started. |
| `Retry now` | End the wait shown at the top after a failed request. |
| `Undo the last revert` | Reverse a revert. |

The status line names an active goal or autopilot. Click it to open the controls. Both update live from the TUI, autopilot, and other tabs. If the owner does not report goals, use `Set goal`, `Clear goal`, `Engage autopilot`, or `Stop autopilot` instead.

In shared conversations:

- `Revert` on a prompt restores chat, files, or both to before that prompt in every tab. When the owner replaces chat through compaction or revert, the page reloads it and keeps your draft.
- `Fork from here` opens a new session with the owner's draft. Any fork warning stays above the composer until dismissed.
- `From` identifies prompts from other controllers, such as `From TUI`. Questions and approvals answered elsewhere close and name who answered.

## Background work

Open `Tasks` in the right panel (bottom bar below 1024 pixels wide) to see subagents and background commands. With no open session, choose from the sidebar's first eight sessions to open one on `Tasks`.

Children appear under their parent task. Rows show status, elapsed time, and, when available, latest activity and model. Stacked layers indicate background work. An hourglass means the turn is waiting.

| Action | Result |
| --- | --- |
| Select a subagent or use `Open conversation` on its card | Open its [conversation](/docs/serve/chat/) in the chat. A subagent that another agent runs shows the messages it saved, else the calls its card saw, else a line that says Caudra cannot show it. |
| Select a command | Open its output. |
| Choose a sidebar subagent or `Open in Tasks` on a chat card | Open the task panel. `/sessions/<id>?panel=tasks&task=<task-id>` selects a task without replacing the main conversation. |
| `Task actions` (`⋯`) in subagent details | `Move to background` moves a running subagent out of the turn that waits on it, as the TUI's task panel does. `Retry now` ends the subagent's retry wait, and `Model and effort` switches its model and effort. Both are also in the `⋯` menu of the subagent's conversation. |
| `Stop task` | Stop a running background command. Finished tasks cannot stop. |

Selecting a conversation or output switches phones to chat. `Tasks` shows details and reports with a back arrow above. Reconnecting reloads the list and open conversation.

- The list holds running tasks and the finished tasks the server still keeps, so older tasks of the session can be missing. A finished run of a task that started again opens as that earlier run, which takes no guidance.
- A TUI-held session makes the panel read-only. Refusals appear beside controls. Update Caudra on the server if the panel flags unavailable controls or chat cannot read recent messages.

## Commissions

Each `messaging` [commission](/docs/messaging/commissions/) call in `code` shows a live card with assignee and machine (such as `@builder on studio`), state, and latest report or result. `Tasks` lists all commissions the agent requested under `Remote commissions` below session tasks.

| Control | Result |
| --- | --- |
| `Watch` on a card or in the [inbox](/docs/messaging/web/#the-inbox-in-the-web-ui) | Once work starts, watch messages and tool calls live with attempt boundaries. The read-only view has no composer. Closing leaves work running. |
| `Show whole conversation` | Expand beyond the commission to the assignee's full session. |
| `Live work` below `Watch` | Watch inline with `Guide` and `Cancel commission`. Collapse to disconnect. |
| `Guide` | For accepted or ongoing work, send [guidance](/docs/messaging/commissions/#guidance) from the view or inbox. `Interrupt its current step` also stops that step. |
| `Cancel commission` | Give a reason and cancel the commission. |

The title reads `Remote · @assignee on <machine> · <commission id> · untrusted agent output`.

- When the view cannot show the work live, it reads `Live view unavailable:` and the reason: no machine has started the commission, its machine is offline or not linked, the session is private, or the Caudra on that machine is too old. A session that stopped shows the conversation it saved. The hub's state and the commission's notes stay shown in every case.
- If the commission changed since the page last read it, guidance or a cancellation shows the hub's refusal as the hub wrote it, and the page reads the commission again. The next try applies to the commission as it is now.

## Move a session to the server {#take-over-a-session}

On Linux and macOS, use the notice for an unshared public TUI session to move it to the server. The TUI must link to the server for its state directory. The [local-control link](/docs/serve/events/#session-status) works even with `[link] auto_local` off or after `/link off`.

| Browser action | Linked TUI command | What happens |
| --- | --- | --- |
| `Move to server` | `/move-to-server` | Wait for the turn, including pending approvals or questions, to end. |
| `Move to server now` | `/move-to-server now` | Stop the turn and its subagents immediately. Only the browser asks for confirmation. |

The TUI shows a notice, saves the session, and closes only that tab. When it was the last tab, a new session takes its place. The server then opens the session itself, so no other program can open it in between, and the page opens it for writing with everything the TUI saved. When the TUI exits while it lets go, the session still moves to the server.

After `/move-to-server`, the TUI opens the session again in a [remote tab](/docs/serve/link-tui/#attach-a-tui-to-a-session) once the server holds it. A remote tab refuses the command. On failure, the tab stays and flashes `The session stays here` with the reason.

| Situation | What to do |
| --- | --- |
| Unsaved workbench edits or workspace changes, even during save | Finish the changes. `Move to server` waits and `Move to server now` refuses with a reason. |
| The TUI does not let go within 10 seconds, for example because its turn runs longer or the process is stopped | The banner says the TUI kept the session, and the session stays open in the TUI. Move it again later. |
| Worktree removal is moving the session | Retry after removal. |
| Windows or another unsupported platform, or a program such as `caudra acp` or a headless run holds the session | Quit the session there and choose `Open here`. |
| Two browsers try at once | One opens the session. The other reports a takeover in progress. |
| The server already has the session or no program holds it | The move opens it immediately. |
| No page opens the moved session within a minute | The server releases it. You can reopen it in a TUI. |
