---
title: "Subagents and background tasks"
description: "How subagents and background shell commands run in ACP sessions, and how a client guides them."
---

Subagents and background shell commands work as they do in the TUI: a task or shell command the model starts with `background: true` runs in the background, and so does a shell command still running at the [foreground limit](/docs/sessions/background-tasks/#execution-policies). Cancelling a turn cancels its subagents and stops the session's background work. Closing a session ACP started stops both too. Closing a shared native session only detaches the connection.

Each connection picks one of three ways to see this work, from its own `initialize` request. Connections attached to the same session can pick different ways, and the client that opened the session decides nothing for the others.

| Connection advertises | What it sees |
| --- | --- |
| `clientCapabilities.subagents` | ACP subagent sessions |
| `clientCapabilities._meta["caudra/childWork"]: true` and `"caudra/childSessions": true`, with [structured output](/docs/acp/structured-output/) | Subagent sessions with structured calls, plus `_caudra/*` notifications |
| Anything else | The subagents' tool calls on the parent |

Caudra advertises `agentCapabilities._meta.caudra.childWork: true`, and `childSessions: true` to a connection that asked for it. A connection that advertises `subagents` gets ACP subagent sessions whatever else it advertises, and the same work is never shown twice.

**Subagent sessions.** Each subagent gets its own session, with the id `<parent session id>/<subagent id>`, such as `ses_01k8zpx2scfn79y451pb1x9sfp/tsk_find-the-callers`. Before anything from the subagent arrives, the parent session gets a `subagent_update` naming the child session, with the subagent's label as `title`, its prompt as `description`, the state `running`, and `capabilities.cancel`. Then the subagent's messages, thoughts, and tool calls stream on the child session. When it ends, another `subagent_update` moves it to `idle` with stop reason `end_turn`, `cancelled`, or `error`. `session/cancel` naming the child session cancels only that subagent.

**Subagent sessions with structured calls.** The subagent's messages, thoughts, and tool calls stream on its child session, as above, and carry the same [structured output](/docs/acp/structured-output/) as the parent's: tool output, live shell output, batch progress, and decisions. `_caudra/subagent/spawned` replaces the `subagent_update` and names the child session as `childSessionId`. A connection that joins while a subagent runs gets the subagent's current message from its start, with its open calls and their latest output. When that message is over 4 MiB, or the session's running subagents hold over 16 MiB together, the connection sees the subagent from its next message.

**Tool calls on the parent.** A subagent's tool calls appear in the parent session with the id `<subagent id>:<tool call id>`. The title starts with the subagent's label, and `_meta.caudra.subagentId` names the subagent. Its messages, thoughts, and structured output are not shown. A permission prompt from the subagent names that call, or the call that started the subagent when the connection was not shown the subagent's call.

**`_caudra/*` notifications.** These are extension notifications and requests on the parent session, sent to connections that see subagent sessions with structured calls. A frame is at most 32 KiB. Labels, errors, commands, and directories are cut to 1 KiB. Output is cut to fit the frame. A field without a value is left out. These limits do not apply to the answers of `_caudra/task/list`, `_caudra/task/transcript`, `_caudra/task/output`, and the [task guidance queue](#task-guidance-queue-experimental) methods. Nor do they apply to `_caudra/task/queue/changed`, which carries the full text of every item.

| Method | Kind | Params |
| --- | --- | --- |
| `_caudra/subagent/spawned` | Notification | `sessionId`, `subagentId`, `childSessionId`, `parentPromptId`, `description` (the subagent's label), `model` |
| `_caudra/subagent/progress` | Notification | `sessionId`, `subagentId`, `durationMs`, `turnCount`, `toolCallCount`, `tokensUsed`, `contextUsagePct`, `activity` |
| `_caudra/subagent/finished` | Notification | `sessionId`, `subagentId`, `status` (`completed`, `failed`, or `cancelled`), `error`, `durationMs`, `toolCalls`, `turns`, `tokensUsed`, `output` |
| `_caudra/task/backgrounded` | Notification | `sessionId`, `toolCallId`, `taskId`, `command`, `cwd` |
| `_caudra/task/completed` | Notification | `sessionId`, `taskId`, `state` (such as `succeeded`, `failed`, or `cancelled`), `exitCode`, `signal`, `output`, `truncated`, `outputTotalBytes` |
| `_caudra/subagent/cancel` | Request | `sessionId`, `subagentId`. Cancels that subagent and answers `{"outcome": "stopped"}`. |
| `_caudra/task/kill` | Request | `sessionId`, `taskId`. Stops that background shell command and answers `{"outcome": "stopped"}` once it has stopped. |
| `_caudra/task/background` | Request | `sessionId`, `taskId`. Moves a running subagent to the background, as the TUI's task panel does, so the turn that waits on it goes on. Answers `{"outcome": "backgrounded"}`. Every attached connection also gets the `tool_call_update` that completes the `task` call that waited on it, in no set order with the answer, so rely on the answer. With structured output, its `output` is a `Tasks` card with `background: true`. A subagent started in the background answers the same, with no update, since its `task` call completed when it started. `_caudra/task/backgrounded` is sent only for shell commands. A task that is not a subagent, such as a shell command, fails with `invalid_request`. |
| `_caudra/task/guide` | Request | `sessionId`, `taskId`, `message`, and optionally `interrupt`. Sends a running subagent a message, as the `task_control` tool does. The subagent reads it at its next step. With `interrupt: true`, its current turn stops and the next one starts from the message. Answers `{"taskId", "state", "guidance"}`, where `guidance` is `"queued"` or `"replacing"`. Every connection that negotiated [structured output](/docs/acp/structured-output/) gets a `task_guidance_queued` event. |
| `_caudra/task/list` | Request | `sessionId`. Answers `{"tasks": […]}`. `tasks` holds the session's subagents and background shell commands, running and recently ended. Each names the `owner` that started it and carries its pending reports. |
| `_caudra/task/transcript` | Request | `sessionId`, `taskId`, and optionally `cursor` or `from: "end"`, never both. Answers `{"taskId", "invocationId", "updates", "nextCursor", "prevCursor", "total"}`, a page of 50 messages of the `total` messages the task's latest run saved, as the `session/update`s a `session/load` would replay. Pass `nextCursor` back as `cursor` for the next page, which is the last when `nextCursor` is `null`. `from: "end"` reads the last page, which starts at a multiple of 50. Pass `prevCursor` back as `cursor` for the page before, until it is `null` on the first page. Every connection that negotiated structured output gets a `task_transcript_saved` [event](/docs/acp/structured-output/#additional-events) when a running task saves, so the client can read the transcript again. |
| `_caudra/task/output` | Request | `sessionId`, and either `taskId` with an optional `invocationId`, or `toolCallId` with an optional `subagentId`. Reads what a background shell command printed so far. Answers the fields of the `taskOutput` [event](/docs/acp/structured-output/#additional-events) without `type`. For a command that ended, `tail` is the end of its result. The event comes only when the output changes, so read the output once when you start to show a command. |
| `_caudra/shell/stop` | Request | `sessionId`, `toolCallId`, and optionally `subagentId`. Stops the shell command that call started in the conversation of `subagentId`, or of the session itself when that is absent, while the call still waits on it. Only that command stops: the call ends cancelled and the turn goes on. Answers `{}`. |
| `_caudra/shell/background` | Request | `sessionId`, `toolCallId`, and optionally `subagentId`, as for `_caudra/shell/stop`. Moves the command, still running, to the background, as the foreground time limit does, and tells the model the user moved it. Answers `{"taskId"}` once the command runs as that background task. |
| `_caudra/turn/started` | Notification | `sessionId`, `promptId`. Sent to every connection attached to the session except the one whose `session/prompt`, sent with no `_meta.caudra.delivery`, started the turn. A connection is told of its own retry, and of its own queued prompt, steer, or interrupt that leads a turn. A turn that a TUI tab's own prompt starts, in a session the tab shares, goes to every connection, and its `promptId` is that prompt's message id. A connection that attaches mid-turn gets it on attach. |
| `_caudra/turn/ended` | Notification | `sessionId`, `promptId`, and either `stopReason` or `error` (an ACP error object), as the prompt was answered. Sent to every connection told the turn started. |
| `_caudra/goal/state` | Notification | `sessionId`, `revision`, `goal`, and `autopilot`: the complete [goal and autopilot state](/docs/acp/session-controls/#goal-and-autopilot-state), sent to structured clients of sessions offering `goal/state` |
| `_caudra/request/resolved` | Notification | `requestId`. A permission prompt or question this connection was asked is settled, by another connection or, for one with a line limit, by its own earlier answer, so it should clear it. |
| `_caudra/request/refused` | Notification | `sessionId`, `requestId`, `kind`, `message`. The answer did not settle the request. Reopen the pending card and show the message. The server sends the request again under the same ID. With `kind: "paused"`, keep answer controls disabled until the instance resumes. With `kind: "policy_denied"`, the answer would save a project or global permission rule but the link cap is `ask`. Keep controls enabled so the user can choose Once, Conversation, or Deny instead. Saving a rule requires a link cap of `auto` or `yolo`. Local stdio ACP is unchanged. The native TUI can still answer. |
| `_caudra/session/delivery` | Notification | `sessionId`, `kind`, `message`. Sent only to clients that advertise `_meta["caudra/structuredOutput"]: 1`. Show `message` as a chat notice. `retrying` reports a background-result save that keeps failing, once per retry episode. `recovered` reports that saving succeeded after a retry notice. `stopFailed` reports that session work failed to stop, with the error as its message. Retry and recovery messages use the TUI's text. These notices are live only and are not replayed on load. |
| `_caudra/session/unshown` | Notification | `sessionId`. An update of the session's turn was too long for this connection to be sent at all, such as a tool call whose id is longer than a browser takes. Sent at most once per turn. |
| `_caudra/interruption/ended` | Notification | `sessionId`. What the session opened on cut off is no longer open, because a run started in it. That includes a run Caudra starts without a prompt, such as for a hook, which sends no `_caudra/turn/started`. Sent once to every connection attached to the session, over stdio too. |

The `turn`, `request`, and `session/unshown` notifications matter only when several connections share sessions, as the browser tabs of [`caudra serve`](/docs/serve/chat/) do. `caudra acp` over stdio has one connection, so it never sends them.

`parentPromptId` is the id of the prompt whose turn spawned the subagent. `progress` is sent only when a count or the activity changed, and at most every 2 seconds per subagent. `finished` carries the final answer as `output`, or the partial answer of a subagent that failed or was cancelled. Caudra sends it once `_caudra/task/list` shows the subagent ended, so a list read after it agrees. `truncated` is `true` when `output` holds less than the `outputTotalBytes` the command wrote. A cancel, kill, or background naming a subagent or task that already ended answers `{"outcome": "not_running", "status": ...}` instead, with the `status` its `finished` notification carried or the `state` of its `completed` one. A background naming a subagent that is being cancelled answers `{"outcome": "cancelling"}`. A background fails with `invalid_request` when the session's background work is stopped until the next prompt, when the session is moving to another workspace, or when the subagent has started a newer run. In a session no TUI tab owns, a task request still in flight when the session's mode changes fails with `invalid_request`. Send it again. A session remembers its last 256 ended subagents and every background command it ran. A cancel, kill, or background naming a subagent or task the session never ran, or none at all, gets an `invalid_params` (`-32602`) error. So does a guide, transcript, or output request for such a task. An output request also fails with `invalid_params` when its task is not a shell command, or when its call started no background shell command in that conversation. It fails with `invalid_request` when its `invocationId` is not the task's latest run. A shell stop or background request fails with `invalid_params` when its call started no shell command in that conversation. It fails with `invalid_request` when the command cannot be stopped or moved, and `data.kind` says why: `settled` when it already ended, `inBackground` when it already runs in the background or is moving there, where `_caudra/task/kill` stops it, `unmovable` when the command cannot move to the background, and `stayed` when it stayed in the foreground because the session took no new background task. A guide also fails with `invalid_params` when its message is blank or over 128 KiB. It fails the same way when the task cannot take guidance, such as a shell command or a subagent that ended, and the error gives the reason. A `cursor` past the end of the transcript fails with `invalid_params`, and so does a request with both `cursor` and `from`. Each read of a transcript gives its messages new message ids. `session/cancel` naming the child session of a subagent that already ended does nothing.

## Task guidance queue (experimental)

Guidance sent with `_caudra/task/guide`, from a TUI task chat, or by the main agent with the `task_control` tool waits in the task's own queue until the subagent reads it. A client with [structured output](/docs/acp/structured-output/) that sets `clientCapabilities._meta["caudra/taskQueue"]: true` in `initialize` can read and change that queue. Sessions list `task/queue` in their features only to such a client, and never when another Caudra process hosts the session. Without the flag, or in such a session, the methods below fail with `-32601`.

`_caudra/task/queue/list` takes `sessionId` and answers `{tasks}`, one entry for each task that holds a queue, ordered by `taskId`. Each entry is `{taskId, revision, delivery, items}`, where `delivery` is `separate` or `batch`. The items come in the order they were sent, each `{id, text, editing, lane, fromAgent}`:

- `id` is a string. Pass it back unchanged to name the item.
- `lane` is `steer` for guidance the task reads at its next step, or `replacing` for the guidance that stops the task's current turn. A task has at most one `replacing` item.
- `editing` is `true` while the item is open in the TUI's editor.
- `fromAgent` is `true` for guidance the main agent sent. No client can change it. Its `text` is the message as the agent wrote it, without the line that tells the task who sent it.

The methods below change one task's queue. Each takes `sessionId`, `taskId`, and the `expectedRevision` from that task's last listing.

| Method | Other params | What changes |
| --- | --- | --- |
| `_caudra/task/queue/edit` | `id`, `text` | Replaces the item's text in one step. It keeps its place, lane, and images |
| `_caudra/task/queue/remove` | `id` | Removes the item |
| `_caudra/task/queue/move` | `id`, `up` | Moves the item one place up or down within its lane. It never passes guidance from the agent |
| `_caudra/task/queue/replace` | `id` | Makes the item the replacing one, as Replace current run does in a TUI task chat |
| `_caudra/task/queue/delivery` | `delivery: "separate" \| "batch"` | Chooses whether the task reads the waiting guidance one item at a time or all together |

A change answers `{outcome, queue}`, where `queue` is the task's listing after the change, or `null` once the task holds no queue. `outcome` has the shape the [prompt queue](/docs/acp/prompts/#prompt-queue-experimental) uses. `notApplied` comes with one of these reasons:

| `reason` | Meaning |
| --- | --- |
| `fromAgent` | The item, or the item a move would pass, is guidance from the agent |
| `beingEdited` | The item is open in the TUI's editor. The answer also has its `id` |
| `gone` | The item no longer waits, because the task read it or ended |
| `otherLane` | The move would leave the item's lane |

A task's revision also moves each time the task reads guidance, so a change often answers `stale`. Find the item again by its `id` in the answer's `queue` and send the change once more at that revision.

After every change to a task's revision, every connection attached to the session that set the flag gets `_caudra/task/queue/changed` with `sessionId` and the task's listing fields, once per revision, and never one at a revision older than one it already got. When the task stops reading guidance, the last one has `ended: true` and empty `items`, and the client drops the task.

When a task ends without reading guidance a person sent, that guidance goes to the first of these that applies:

1. Back to the agent with the task's result, when the session shuts down, as when it closes or Caudra exits.
2. To the connection that sent it with `_caudra/task/guide`, when that connection set the flag and is still attached. Its `_caudra/task/queue/changed` with `ended: true` carries `withdrawn`, a list of `{id, text}`, so the client can put the text back in that task's composer. Images and pasted ranges do not come back. Other connections get the same notification without `withdrawn`. If the connection detaches after the task ends but before that notification goes out, the guidance is lost, and Caudra logs a warning with the task and item ids.
3. To the unsent list of the TUI tab, when a TUI runs the session.
4. Back to the agent with the task's result.

A reloaded browser tab is a new connection, so guidance the tab sent before the reload follows rule 3 or 4. Guidance from the agent always goes back to the agent.
