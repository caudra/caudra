---
title: "Queue and Steering"
description: "Send work next, guide the current run, or stop and replace it."
---

The input stays active while Caudra works. Each prompt can wait for another run, guide the current run, or replace it. The queue shows these in delivery order, with a section for each group: Replacing, Guide, and Up next.

## Send next

Press `Enter` or click `next` while Caudra is working. The prompt waits until the main agent and its background tasks, shell commands, and workflows finish. Pending reports and results still wake the main agent, even with next prompts waiting. The main agent processes those results before the next prompt starts. A final response that leaves background work running does not release the queue.

Queued user input takes priority over automatic `/goal` checks. If no input is waiting, the goal can be checked after the current work and result delivery finish. An [open todo reminder](/docs/context/#open-todo-items) comes before both, as part of the run that is ending.

A `/goal` or `/autopilot <goal>` sent while Caudra works takes effect at once and does not enter the queue. Its first turn starts once the current work and every queued prompt are done.

Queued prompts appear above the input. Each section header shows the group's name and the number of waiting prompts. Focus the queue with `/queue`, `Enter` on an idle task panel, or a click.

Every row opens with a `⋯` handle. Click it, or press `.` on the focused row, to open the item menu. The menu carries Send now, Edit, Move up, Move down, Move to Guide, Move to Up next, Replace current run, Move to Main, and Delete, filtered to what that item allows right now. `Shift+Up` and `Shift+Down` also reorder the focused item. A prompt stays within its Replacing, Guide, or Up next group and cannot cross a compact operation. The same controls reorder live subagent guidance and unsent guidance on completed tasks without crossing between those collections. In a running [task chat](#task-chats), guidance rows also offer Replace current run. `Ctrl+Q` removes the first item. Press `g` to move an Up next item to Guide, or `n` to defer guidance to Up next.

Press `b` while the queue is focused or click its mode control to toggle Together. Together sends compatible pending next-run prompts as separate user messages in one model turn. Prompts with different execution modes run in separate turns. The setting resets after those batches are claimed.

## Selecting Plan while work runs

Cycling Build and Plan selects the mode for your next submission. It does not stop running agents or shell jobs. The mode indicator shows the pending transition until the new mode runs. Once all work and reporting finish, the new mode and its restored model take effect without a message. Until then, Caudra processes background reports and results in the current execution mode. Editors, the browser, and SDK sessions do the same, and so does a TUI tab linked to one of them.

When you submit in Plan while Build work is outstanding, choose:

- **Keep editing** preserves the draft and leaves work running. This is the default, and `Escape` does the same.
- **Queue in Plan** waits for existing work and its result processing to finish, then runs the prompt in Plan. Later mode cycling does not change that queued prompt.
- **Stop work and submit in Plan** cancels and drains the current session work before starting the prompt. Other Up next prompts remain queued.

Work continues while you decide. Stop includes tasks, shell jobs, and workflows, and suppresses late automatic results. It does not undo edits already made. With no conflicting work, a Plan submission starts without this choice.

If stopping fails, the Plan prompt stays blocked. Retry Stop to finish draining the work before the prompt can start.

## Guide the current run

Press `Ctrl+X g` or click `guide` to send the input as guidance. Caudra waits for the current provider response and any tool calls to settle, then adds all waiting guidance before the next model request. An in-flight response is never modified.

A late guide may arrive after the run ends. It then starts before queued next-run prompts instead of being lost. If a replacement is pending, compatible waiting guides enter its first model request before the replacement message. Guidance in a different execution mode waits for its own turn.

When the main agent is waiting for background work, guide wakes it without cancelling the running tasks or commands. Main-chat guidance goes to the main agent, not to every child. Open a [task chat](#task-chats) to guide or replace that child directly.

## Stop and replace

Press `Ctrl+X x` or click `replace` to cancel the active run and start the input as its replacement. Existing Up next prompts remain queued behind it. Sending another replacement before it starts updates the pending replacement, so the newest one wins.

A prompt that is already waiting can take over the same way. Choose Replace current run from its menu, or press `r` on the focused row. Caudra takes the prompt out of the queue and applies it at once, which cancels the running turn and starts that prompt in its place. When another replacement is already stopping a run, the prompt returns to the group it came from and a message says why.

Deleting a pending replacement turns the operation into a plain cancellation. Caudra waits for the old run to stop before accepting another replacement, while normal Up next prompts can still be queued.

`Esc Esc` stops the main run and all session tasks and workflows, clears the queue, and suppresses automatic continuation from late reports or completion notices. To pick the cancelled turn back up later, use `/continue`, which resumes without adding a message of your own. See [Commands](/docs/commands/#resuming-after-an-interruption).

Replacing a main run also stops and drains its session tasks, shell commands, and workflows before the replacement starts. This applies while the main agent is waiting for background work too. A new user turn re-enables automatic continuation. For task-specific cancellation and promotion, see [Background tasks](/docs/sessions/#background-tasks).

## Task chats

A running task chat offers guide and replace, with no Up next group. `Enter`, `Ctrl+X g`, or the `guide` control sends guidance to that child. `Ctrl+X x` or the `replace` control stops the child's current turn, including its model response, tool calls, nested tasks, and background jobs. The child then runs again on the same history with the replacement message. The task keeps running, and the agent that started it receives the result of that new turn.

Waiting guidance can take over too. Press `r` on its row or choose Replace current run from its menu. The main chat rules apply here as well. A newer replacement drops the older one, waiting guidance stays queued, and deleting a pending replacement before it starts ends the task as cancelled. `Esc Esc` still cancels the task, and nothing runs again. A finished task cannot be replaced, so the draft stays in the input.

Guidance the main agent sends with [`task_control` `guide`](/docs/sessions/#inspect-and-control-tasks) joins the same queue and follows the same rules. When the task ends without reading it, the guidance goes back to the agent with the task's result rather than to your unsent list.

When a task in a session this TUI runs ends without reading your guidance, the guidance goes to your unsent list. When you quit, it goes back to the agent with the task's result instead. In a session another Caudra process runs, the rules of that process apply. Guidance sent from a [web UI](#in-the-web-ui) task chat goes back to that chat while its browser tab stays open. [ACP](/docs/acp/#task-guidance-queue-experimental) lists these rules in order.

## In the web UI

The [web UI](/docs/serve/#composer) shows the same queue in a tray above the composer, with the same sections, menu, and rules. On a phone, a row above the composer counts the waiting prompts and opens the tray as a sheet. Opening the sheet closes the on-screen keyboard, and closing the sheet leaves the keyboard closed. On a wider touch screen, tapping the tray's own buttons or a row's text while you type keeps the keyboard open. `/queue` moves focus into the tray.

- While a run goes or prompts wait, **Send** becomes **Next**. `Enter` sends next, `Ctrl+Enter` or `Cmd+Enter` guides, and `Ctrl+Shift+Enter` or `Cmd+Shift+Enter` replaces. The arrow beside **Next** offers Guide and Replace.
- Drag a row by its grip to reorder it within its section. The other rows slide aside to open a slot where it will land. On a touch screen, hold the grip first. Drop a row on Guide or Up next to move it to that section, which lights up while the row names the move. While you drag, an empty Guide or Up next shows too, so you can drop there. The prompt keeps its place in the queue, so it may land ahead of prompts queued after it. Replacing and Held until sent take no drops, and no drop moves a prompt past a waiting `/compact`.
- On a focused row, `Up` and `Down` move between rows, and with `Alt` or `Shift` they reorder. The TUI's `.`, `g`, `n`, `r`, and `b` work too, as do `s` for Send now, `e` for Edit, and `d` or `Delete` to delete. `Escape` returns to the composer. The web UI has no `Ctrl+Q`.
- Edit opens the prompt in the composer with its attachments. A prompt in Replacing has no Edit. Save puts it back where it waits, and Cancel, `Escape`, or a reload brings back your draft. Anything you add from elsewhere in the web UI while editing, such as a browser grab or a cited file, goes to your draft rather than the queued prompt. If the prompt starts or moves to Replacing before you save, Save becomes Send and sends your text as a new prompt.

A subagent's chat shows the guidance waiting for it in a tray of its own. You can edit, reorder, or delete your guidance there, and guidance from the agent shows too but cannot be changed.

A session hosted by another Caudra process, such as a linked TUI, offers fewer controls. Send now and Replace current run do not show, drag only moves a row between Guide and Up next, and Edit takes only prompts without images, documents, or commits.

## Recovery

Caudra saves unclaimed prompts, their delivery modes, and their captured Build or Plan modes with the session. Editing or reordering a prompt keeps its captured mode. A provider or tool error pauses delivery so the next prompt cannot start during error recovery.

Saved prompts are held when the session opens again, whether you reopen it, resume it at startup, pick it in `/resume`, or rewind it. The turn they were waiting behind is gone, so they never run on their own. Held prompts appear under Held until sent. Choose Send now from a prompt's menu to deliver it as though you had just typed it, or edit or delete it. Held prompts stay held across later reopens until you act on them.
