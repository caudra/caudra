---
title: "Queue and Steering"
description: "Send work next, guide the current run, or stop and replace it."
---

The queue holds the prompts you send while Caudra works. The input stays active, and each prompt can wait for another run, guide the current run, or replace it.

The queue lists prompts in delivery order. You can [change how a waiting prompt runs](#manage-queued-prompts).

| Queue section | Send with | Delivered |
| --- | --- | --- |
| `Replacing` | `Ctrl+X x`, or `replace` | After cancelling the active run |
| `Guide` | `Ctrl+X g`, or `guide` | Before the next model request of the current run |
| `Up next` | `Enter`, or `next` | After the main agent, its background tasks, and its shell commands finish |
| `Held until sent` | Reopening a session with saved prompts | When you choose `Send now`, the prompt follows the usual queue rules |

## Send next

While Caudra works, press `Enter` or click `next` to queue a prompt for the next run.

- Pending reports and results still wake the main agent. The main agent processes them before the next prompt starts.
- A final response that leaves background work running does not release the queue.
- Queued user input takes priority over automatic `/goal` checks. If no input is waiting, the goal can be checked after the current work and result delivery finish.
- An [open todo reminder](/docs/context/#open-todo-items) comes before both queued input and goal checks, as part of the run that is ending.
- A `/goal` or `/autopilot <goal>` sent while Caudra works takes effect at once and does not enter the queue. Its first turn starts once the current work and every queued prompt are done.

### Manage queued prompts

Queued prompts appear above the input, and each section header shows the group's name and the number of waiting prompts. Focus the queue with `/queue`, `Enter` on an idle task panel, or a click on the queue.

Click the `⋯` handle at the start of a row to see the actions available for that prompt.

| Key on the focused queue | Action |
| --- | --- |
| `.` | Open the item menu, which can also offer `Send now`, `Edit`, `Move to Main`, and `Delete` |
| `Shift+Up`, `Shift+Down` | Reorder the focused item with `Move up` or `Move down` |
| `g` | `Move to Guide` |
| `n` | `Move to Up next` |
| `r` | `Replace current run` |
| `b` | Toggle [the queue mode](#send-prompts-together) |
| `Ctrl+Q` | Remove the first item |

- Reordering keeps a prompt within its group and cannot move it past a queued `/compact`.
- The same controls reorder live subagent guidance and unsent guidance on completed tasks, without crossing between those collections.
- In a running [task chat](#task-chats), guidance rows also offer `Replace current run`.

### Send prompts together

The `[Mode: Together]` setting sends compatible `Up next` prompts as separate user messages in one model turn. Press `b` while the queue is focused, or click its mode control, to toggle it.

- Prompts with different execution modes run in separate turns.
- Caudra resets the setting once it takes those prompts for delivery.

## Selecting Plan while work runs

Cycling `Build` and `Plan` selects the mode for your next submission. It does not stop running agents or shell jobs.

- The mode indicator shows the pending transition until the new mode runs.
- Once all work and reporting finish, the new mode and its restored model take effect without a message. Until then, Caudra processes background reports and results in the current execution mode.
- Editors, the browser, and SDK sessions do the same, and so does a TUI tab linked to one of them.

When you submit in `Plan` while `Build` work is outstanding, Caudra asks what to do. Work continues while you decide. With no conflicting work, a `Plan` submission starts without this choice.

| Choice | Effect |
| --- | --- |
| `Keep editing` | Keeps the draft and leaves work running. This is the default, and `Escape` does the same |
| `Queue in Plan` | Waits for existing work and its result processing to finish, then runs the prompt in `Plan`. Later mode cycling does not change that queued prompt |
| `Stop work and submit in Plan` | Cancels the session work and waits for it to stop before starting the prompt. Other `Up next` prompts stay queued |

- Stopping cancels tasks and shell jobs and suppresses late automatic results. It does not undo edits already made.
- If stopping fails, the `Plan` prompt stays blocked. Choose `Stop work and submit in Plan` again to finish stopping the work.

## Guide the current run

Guidance joins the current run before its next model request. Press `Ctrl+X g` or click `guide` to send the input as guidance.

- Caudra waits for the current provider response and any tool calls to settle, then adds all waiting guidance before the next model request. An in-flight response is never modified.
- A late guide that arrives after the run ends starts before queued next-run prompts instead of being lost.
- If a replacement is pending, compatible waiting guides enter its first model request before the replacement message. Guidance in a different execution mode waits for its own turn.
- When the main agent is waiting for background work, guidance wakes it without cancelling the running tasks or commands.
- Main-chat guidance goes to the main agent, not to every child. Open a [task chat](#task-chats) to guide or replace that child directly.

## Stop and replace

A replacement cancels the active run and starts in its place. Press `Ctrl+X x` or click `replace` to send the input as a replacement.

- Existing `Up next` prompts stay queued behind the replacement.
- Sending another replacement before it starts updates the pending replacement, so the newest one wins.
- A replacement waits for session tasks and shell commands to stop, even if the main agent was waiting for background work. A new user turn restores automatic continuation.
- Deleting a pending replacement turns the operation into a plain cancellation. Caudra waits for the old run to stop before it accepts another replacement, while normal `Up next` prompts can still be queued.

To replace the run with a queued prompt, choose `Replace current run` from its menu, or press `r` on the focused row. Caudra takes the prompt out of the queue and applies it at once. When another replacement is already stopping a run, the prompt returns to the group it came from and a message says why.

For task-specific cancellation and promotion, see [Background tasks](/docs/sessions/background-tasks/).

### Stop everything with `Esc Esc`

`Esc Esc` stops the main run and all session tasks, clears the queue, and suppresses automatic continuation from late reports or completion notices.

To pick the cancelled turn back up later, use `/continue`, which resumes without adding a message of your own. See [Commands](/docs/commands/#resuming-after-an-interruption).

## Task chats

A running task chat offers `guide` and `replace` for that child, with no `Up next` group.

| Action | Send with | Effect |
| --- | --- | --- |
| `Guide` | `Enter`, `Ctrl+X g`, or `guide` | Sends guidance to the child |
| `Replace` | `Ctrl+X x`, or `replace` | Stops the child's current turn, including its model response, tool calls, nested tasks, and background jobs. The child then runs again on the same history with the replacement message |

The task keeps running after a replacement, and the agent that started it receives the result of the new turn.

- Waiting guidance can take over too. Press `r` on its row or choose `Replace current run` from its menu.
- The main chat rules apply. A newer replacement drops the older one, and waiting guidance stays queued.
- Deleting a pending replacement before it starts ends the task as cancelled.
- `Esc Esc` still cancels the task, and nothing runs again.
- A finished task cannot be replaced, so the draft stays in the input.

### Guidance a task never reads

Guidance waits in the task chat's queue until the task reads it at its next step. Guidance that the main agent sends with [`task_control` `guide`](/docs/sessions/background-tasks/#guide-a-running-task) joins the same queue and follows the same rules.

| Guidance | When the task ends without reading it |
| --- | --- |
| From the main agent | Goes back to the agent with the task's result, not to your unsent list |
| Yours, in a session this TUI runs | Goes to your unsent list. When you quit, it goes back to the agent with the task's result instead |
| Yours, in a session another Caudra process runs | Follows the rules of that process |
| Yours, from a [web UI](#in-the-web-ui) task chat | Goes back to that chat while its browser tab stays open |

[ACP](/docs/acp/subagents/#task-guidance-queue-experimental) lists these rules in order.

## In the web UI

The [web UI](/docs/serve/composer/#composer) shows the same queue in a tray above the composer, with the same sections, menu, and rules. `/queue` moves focus into the tray.

While a run is active or prompts wait, `Send` becomes `Next`. The arrow beside `Next` offers `Guide` and `Replace`.

| Key in the composer | Action |
| --- | --- |
| `Enter` | Send next |
| `Ctrl+Enter`, `Cmd+Enter` | `Guide` |
| `Ctrl+Shift+Enter`, `Cmd+Shift+Enter` | `Replace` |

| Key on a focused row | Action |
| --- | --- |
| `Up`, `Down` | Move between rows |
| `Alt` or `Shift` with `Up` or `Down` | Reorder |
| `.`, `g`, `n`, `r`, `b` | Use the [TUI queue controls](#manage-queued-prompts) |
| `s` | `Send now` |
| `e` | `Edit` |
| `d`, `Delete` | Delete |
| `Escape` | Return to the composer |

The web UI has no `Ctrl+Q`.

### Queue tray on touch screens

On a phone, the web UI shows a row above the composer that counts waiting prompts and opens the queue tray as a sheet.

- Opening the sheet closes the on-screen keyboard, and closing the sheet leaves the keyboard closed.
- On a wider touch screen, tapping the tray's own buttons or a row's text while you type keeps the keyboard open.

### Drag queued prompts

In the web UI, drag a queued prompt by its grip to reorder it within its section. The other rows slide aside to open a slot where it will land. On a touch screen, hold the grip first.

- Drop a row on `Guide` or `Up next` to move it to that section. The section lights up while the row names the move.
- While you drag, an empty `Guide` or `Up next` shows too, so you can drop there.
- The prompt keeps its place in the queue, so it may land ahead of prompts queued after it.
- `Replacing` and `Held until sent` take no drops, and no drop moves a prompt past a waiting `/compact`.

### Edit a queued prompt

In the web UI, `Edit` opens a queued prompt and its attachments in the composer. Prompts in `Replacing` have no `Edit` action.

- `Save` puts the prompt back where it waits. `Cancel`, `Escape`, or a reload brings back your draft.
- Anything you add from elsewhere in the web UI while editing, such as a browser grab or a cited file, goes to your draft rather than the queued prompt.
- If the prompt starts or moves to `Replacing` before you save, `Save` becomes `Send` and sends your text as a new prompt.

### Subagent and hosted queues in the web UI

In the web UI, a subagent's chat shows the guidance waiting for it in a tray of its own. You can edit, reorder, or delete your guidance there. Guidance from the agent shows too but cannot be changed.

A session hosted by another Caudra process, such as a linked TUI, offers fewer controls:

- `Send now` and `Replace current run` do not show.
- Drag only moves a row between `Guide` and `Up next`.
- `Edit` works only for prompts without images, documents, or commits.

## Recovery

Caudra saves unclaimed prompts, their delivery modes, and their captured `Build` or `Plan` modes with the session. Editing or reordering a prompt keeps its captured mode.

- A provider or tool error pauses delivery, so the next prompt cannot start during error recovery.
- Saved prompts are held when the session opens again, whether you reopen it, resume it at startup, pick it in `/resume`, or rewind it. The turn they were waiting behind is gone, so they never run on their own.
- Held prompts appear under `Held until sent`. Choose `Send now` from a prompt's menu to deliver it as though you had just typed it, or edit or delete it.
- Editing a held prompt or reopening the session again leaves the prompt on hold.
