---
title: "Subagents and background tasks"
description: "How subagents and background shell commands run in ACP sessions, and how a client guides them."
---

Tasks and shell commands with `background: true` run in the background as in the TUI. Shell commands also move there at the [foreground limit](/docs/sessions/background-tasks/#execution-policies).

Cancelling a turn stops its subagents and the session's background work. Closing an ACP-started session stops both. Closing a shared native session only detaches the connection.

## Choose a subagent view

Each connection chooses its own view in `initialize`, even when sharing a session. The first matching capability wins, so clients see each task once.

| Connection advertises | What it sees |
| --- | --- |
| `clientCapabilities.subagents` | ACP subagent sessions |
| `clientCapabilities._meta["caudra/childWork"]: true` and `"caudra/childSessions": true`, with [structured output](/docs/acp/structured-output/) | Subagent sessions with structured calls, plus `_caudra/*` notifications |
| Anything else | The subagents' tool calls on the parent |

Caudra advertises `agentCapabilities._meta.caudra.childWork: true` and returns `childSessions: true` to clients that requested it.

| View | What to display |
| --- | --- |
| ACP subagent session | [Child session](#acp-subagent-sessions) announced by `subagent_update` |
| Structured calls | `_caudra/subagent/spawned` supplies `childSessionId` instead. Show messages, thoughts, calls, tool results, live shell output, batch progress, and decisions on the child session as on the parent. |
| Parent transcript | Tool calls only, with ID `<subagent id>:<tool call id>`, the label before the title, and `_meta.caudra.subagentId`. No child messages, thoughts, or structured output. |

A structured connection joining mid-task gets the current message from its start, open calls, and latest output. Above 4 MiB for that message or 16 MiB across running subagents, display starts at the next message.

Permission requests name the subagent's call when visible. Otherwise they name the call that started the subagent.

## ACP subagent sessions

With `clientCapabilities.subagents`, each subagent gets its own child session. Before anything from the subagent arrives, the parent session gets a `subagent_update` that names the child session, and another one moves it to `idle` when the subagent ends.

| Field or method | Meaning |
| --- | --- |
| Child session ID | `<parent session id>/<subagent id>`, for example `ses_01k8zpx2scfn79y451pb1x9sfp/tsk_find-the-callers` |
| `running` update | Child session, `title` (label), `description` (prompt), and `capabilities.cancel` |
| Child stream | Messages, thoughts, and tool calls |
| `idle` update | Stop reason `end_turn`, `cancelled`, or `error` |
| `session/cancel` | Naming the child stops only that subagent. After it ends the request has no effect. |

## Child work notifications

Connections with structured child sessions receive `_caudra/*` notifications on the parent session.

| Method | Kind | Params |
| --- | --- | --- |
| `_caudra/subagent/spawned` | Notification | `sessionId`, `subagentId`, `childSessionId`, `parentPromptId`, `description` (the subagent's label), `model` |
| `_caudra/subagent/progress` | Notification | `sessionId`, `subagentId`, `durationMs`, `turnCount`, `toolCallCount`, `tokensUsed`, `contextUsagePct`, `activity` |
| `_caudra/subagent/finished` | Notification | `sessionId`, `subagentId`, `status` (`completed`, `failed`, or `cancelled`), `error`, `durationMs`, `toolCalls`, `turns`, `tokensUsed`, `output` |
| `_caudra/task/backgrounded` | Notification | `sessionId`, `toolCallId`, `taskId`, `command`, `cwd` |
| `_caudra/task/completed` | Notification | `sessionId`, `taskId`, `state` (such as `succeeded`, `failed`, or `cancelled`), `exitCode`, `signal`, `output`, `truncated`, `outputTotalBytes` |

- `parentPromptId` is the ID of the prompt whose turn spawned the subagent. `progress` reports changed counts or activity at most once every 2 seconds per subagent.
- `finished` follows the status change in `_caudra/task/list`. `output` contains the final answer or the partial answer after failure or cancellation.
- Only shell commands send `_caudra/task/backgrounded`. On completion, `truncated` means `output` contains less than `outputTotalBytes`.

Child work frames omit unset fields and cap labels, errors, commands, and directories at 1 KiB each. Output fits the remaining 32 KiB frame budget. These limits exclude task list, transcript, output, and [guidance queue](#task-guidance-queue-experimental) responses. `_caudra/task/queue/changed` also carries full text.

## Task requests

Send `sessionId` on every task request. The session remembers its latest 256 ended subagents and every background command.

| Method | Other parameters | Response |
| --- | --- | --- |
| `_caudra/task/list` | None | `{"tasks": […]}` lists running and recently ended subagents and background shells, their `owner`, and pending reports. |
| `_caudra/subagent/cancel` | `subagentId` | `{"outcome": "stopped"}` for that subagent |
| `_caudra/task/kill` | `taskId` | `{"outcome": "stopped"}` once the background shell stops |
| `_caudra/task/background` | `taskId` | `{"outcome": "backgrounded"}` moves a running subagent into the background as in the TUI task panel. The waiting turn continues. |
| `_caudra/task/guide` | `taskId`, `message`, optional `interrupt` | `{taskId, state, guidance}`. `"queued"` means the subagent reads the message next step. `interrupt: true` returns `"replacing"` and starts a new turn from the message. |
| `_caudra/task/transcript` | `taskId`, optional `cursor` or `from: "end"` | [Saved transcript page](#read-a-task-transcript) |
| `_caudra/task/output` | `taskId` and optional `invocationId`, or `toolCallId` and optional `subagentId` | Background shell output with [`taskOutput` fields](/docs/acp/structured-output/#additional-events) except `type`. For ended commands, `tail` ends with the result's last lines. |
| `_caudra/shell/stop` | `toolCallId`, optional `subagentId` | `{}`. Stops only the command its call still waits for. The call ends cancelled and the turn continues. |
| `_caudra/shell/background` | `toolCallId`, optional `subagentId` | `{taskId}` once the command moves to the background as at the foreground limit. The model learns the user moved it. |

Handle these updates alongside responses:

- Backgrounding a subagent completes the waiting `task` call. Every attached connection gets `tool_call_update` in either order with the response. Rely on the response. Structured `output` contains a `Tasks` card with `background: true`. A subagent started in the background answers the same without an update, because its `task` call completed when it started.
- Guidance works like `task_control`. Every structured connection gets `task_guidance_queued`.
- Shell requests target the main chat unless `subagentId` selects a child. Read output when first displaying a command because live events report only changes.

### Read a task transcript

`_caudra/task/transcript` returns the latest run's saved messages in pages of 50, as `session/update` notifications like those in a `session/load` replay.

1. Send `sessionId` and `taskId`. Add `from: "end"` to start at the last page, whose starting offset is a multiple of 50.
2. Read `{taskId, invocationId, updates, nextCursor, prevCursor, total}`. `total` counts messages. Each read assigns new message IDs.
3. Send `nextCursor` or `prevCursor` as `cursor` without `from`. A `null` cursor marks the end in that direction.
4. Refresh on the `task_transcript_saved` [event](/docs/acp/structured-output/#additional-events) sent to every structured connection when a running task saves.

### Task request errors

A cancel, kill, or background request for ended work returns `{"outcome": "not_running", "status": ...}` with the `finished` status or `completed` state. Backgrounding a subagent during cancellation returns `{"outcome": "cancelling"}`.

| Request | `invalid_params` (`-32602`) |
| --- | --- |
| Cancel, kill, background, guide, transcript, or output | Missing or unknown target |
| Guide | Blank message, over 128 KiB, or a target unable to take guidance, such as a shell or ended subagent. The error explains why. |
| Transcript | Cursor past the end or both `cursor` and `from` |
| Output | Target is not a shell or the call started no background command in that conversation. |
| Shell stop or background | Call started no shell command in that conversation. |

| Request | `invalid_request` |
| --- | --- |
| Any task request without a TUI owner | Mode changed during the request. Send it again. |
| `_caudra/task/background` | Target is not a subagent, a newer run started, background work stopped until the next prompt, or the session is moving workspaces. |
| `_caudra/task/output` | `invocationId` is not the latest run. |
| Shell stop or background | Check `data.kind`. `settled` means finished. For `inBackground` (moving or already there), use `_caudra/task/kill`. `unmovable` means the command cannot move. `stayed` means the session accepted no new background task. |

## Shared session notifications

Clients sharing sessions, such as [Caudra Serve browser tabs](/docs/serve/chat/), use these notifications to keep views in sync. Single-connection `caudra acp` over stdio omits the `turn`, `request`, and `session/unshown` notifications.

| Notification | Fields and handling |
| --- | --- |
| `_caudra/turn/started` | `sessionId`, `promptId`. All attached connections, including mid-turn arrivals, except the sender of an ordinary `session/prompt` without `_meta.caudra.delivery`. Senders see their own retries and turns led by queued prompts, steers, or interrupts. TUI prompts reach everyone with the message ID as `promptId`. |
| `_caudra/turn/ended` | Each start recipient gets `sessionId`, `promptId`, and the prompt's `stopReason` or ACP `error` object. |
| `_caudra/goal/state` | `sessionId`, `revision`, `goal`, `autopilot`. Structured clients with `goal/state` get [complete state](/docs/acp/session-controls/#goal-and-autopilot-state). |
| `_caudra/request/resolved` | Clear the permission or question by `requestId`. Another connection answered, or this line-limited connection already answered. |
| `_caudra/request/refused` | `sessionId`, `requestId`, `kind`, `message`. Reopen the card and show `message`. The request returns under the same ID. |
| `_caudra/session/delivery` | `sessionId`, `kind`, `message`. Only `_meta["caudra/structuredOutput"]: 1` clients get this live chat notice. Load skips it. |
| `_caudra/session/unshown` | `sessionId`, at most once per turn when an update cannot fit the connection, such as an oversized browser tool call ID. |
| `_caudra/interruption/ended` | `sessionId`, sent once to every attached connection, including stdio, when a run starts and so ends the [open interruption](/docs/acp/sessions/#interrupted-sessions). Automatic runs such as hooks count even without `_caudra/turn/started`. |

For `_caudra/request/refused`, check `kind`. Local stdio ACP never gets it, and the native TUI can still answer.

- `paused` disables answers until the instance resumes.
- `policy_denied` means the link cap is `ask` but the answer would save a project or global rule. Keep `Once`, `Conversation`, and `Deny` available. Saving requires `auto` or `yolo`.

For `_caudra/session/delivery`, `retrying` reports a failing background-result save once per retry episode. `recovered` reports success after that notice. Both use TUI text. `stopFailed` shows the error that prevented work from stopping.

## Task guidance queue (experimental)

Each task queues guidance from `_caudra/task/guide`, TUI task chat, and the main agent's `task_control` until the subagent reads it.

Set `clientCapabilities._meta["caudra/taskQueue"]: true` with [structured output](/docs/acp/structured-output/) in `initialize`. Check for `task/queue` in session features. Without opt-in or when another process hosts the session, the feature is absent and methods return `-32601`.

Send `_caudra/task/queue/list` with `sessionId` for `{tasks}` ordered by `taskId`. Each task with a queue has `{taskId, revision, delivery, items}`. `delivery` is `separate` or `batch`. Items appear in submission order.

| Item field | Meaning |
| --- | --- |
| `id` | String to return unchanged |
| `lane` | `steer` for guidance the task reads at its next step, or `replacing` for guidance that stops the task's current turn. A task has at most one `replacing` item. |
| `editing` | `true` while open in the TUI editor |
| `fromAgent`, `text` | When `fromAgent` is `true`, no client can edit the item. `text` contains the agent's message without the sender line. |

To change one task's queue, pass `sessionId`, `taskId`, and its last `revision` as `expectedRevision`.

| Method | Other params | What changes |
| --- | --- | --- |
| `_caudra/task/queue/edit` | `id`, `text` | Replaces the item's text in one step. It keeps its place, lane, and images |
| `_caudra/task/queue/remove` | `id` | Removes the item |
| `_caudra/task/queue/move` | `id`, `up` | Moves the item one place up or down within its lane. It never passes guidance from the agent |
| `_caudra/task/queue/replace` | `id` | Makes the item the replacing one, as `Replace current run` does in a TUI task chat |
| `_caudra/task/queue/delivery` | `delivery: "separate" \| "batch"` | Chooses whether the task reads the waiting guidance one item at a time or all together |

Changes return `{outcome, queue}` with the [prompt queue outcome](/docs/acp/prompts/#edit-the-prompt-queue-experimental) and updated task listing, or `null` for a missing queue. The revision also moves each time the task reads guidance, so a change often answers `stale`. On `stale`, find the item by `id` in the returned `queue` and retry at that revision.

`notApplied` reports one of these reasons:

| `reason` | Meaning |
| --- | --- |
| `fromAgent` | The item, or the item a move would pass, is guidance from the agent |
| `beingEdited` | The item is open in the TUI's editor. The answer also has its `id` |
| `gone` | The item no longer waits, because the task read it or ended |
| `otherLane` | The move would leave the item's lane |

Every attached opted-in client receives `_caudra/task/queue/changed` with `sessionId` and task listing fields once per revision in increasing order. When the task stops reading, drop it on `ended: true` with empty `items`.

### Recover unread guidance

When a task ends without reading guidance a person sent, the first matching rule decides where that guidance goes. Unread guidance from the agent always goes back to the agent.

```mermaid
flowchart TD
  A{Session shutting down?} -->|Yes| B[Agent with task result]
  A -->|No| C{Opted-in sender attached?}
  C -->|Yes| D[Sender gets withdrawn]
  C -->|No| E{TUI owns session?}
  E -->|Yes| F[TUI unsent list]
  E -->|No| B
```

- On session close or Caudra exit, guidance returns with the task result.
- Otherwise, the attached `_caudra/task/guide` sender with `caudra/taskQueue` gets `withdrawn` on the final `_caudra/task/queue/changed`. Restore `{id, text}` entries to the task composer. Images and pasted ranges do not return. Other clients receive no `withdrawn`.
- If the sender disconnects between task end and notification, guidance is lost. Caudra logs a warning with task and item IDs.
- Without an attached, opted-in sender, guidance goes to the TUI tab's unsent list or, without a TUI owner, the agent's task result. This applies after a browser reload because the tab gets a new connection.
