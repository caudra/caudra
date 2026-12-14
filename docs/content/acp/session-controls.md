---
title: "ACP session controls (experimental)"
description: "Share a session a native Caudra process owns with ACP clients, with its queue, goals, and revert."
---

## Native session controls (experimental)

An ACP host can expose an existing native session through its own controller. Clients load that session by its existing id and share the owner's live conversation, queue, permissions, and questions. The owner still saves the session and controls its lifetime. Closing the session or disconnecting detaches that connection without stopping the native owner or another controller's work. Prompts it queued stay in the queue and run in their turn.

Read `_meta.caudra.features` on the session's new, load, resume, or fork response before offering a control. It lists the controls that session supports, rather than everything the ACP server knows. An unsupported control fails with `invalid_request` rather than succeeding without doing anything. A control can also be refused because the session is busy, its target ended, or its runtime is unavailable.

Sessions that `caudra acp` starts offer some of these controls too. They always offer `autopilot`, `hooks`, `session/revert`, and `session/unrevert`, and run [hooks](/docs/hooks/) as [SDK sessions](/docs/headless/sdk/#hooks) do. While autopilot is engaged, the client still gets each permission prompt. When autopilot answers first, the client gets `$/cancel_request` for the prompt and a `_caudra/permission/resolved` with `by: "autopilot"`.

Every request below takes `sessionId`. A `?` marks an optional field. Hook, goal, and autopilot actions go inside a `request` object.

| Method | Other params | Result |
| --- | --- | --- |
| `_caudra/hooks/control` | `request: {action, ...}` from the hook table below | `{kind, detail?}`, with `kind` such as `hooks`, `hook`, `firings`, or `controls` |
| `_caudra/goal/control` | `request: {action: "set", condition}`, `{action: "clear"}`, or `{action: "setContinuationLimit", limit}` | Set returns `{status: "started", runId}`, `{status: "pending"}`, or `{status: "refused", reason, detail}`. Clear returns `{cleared}`, the condition of the active goal or finished result it removed, or `null` when neither existed. Setting the limit returns `{}` |
| `_caudra/autopilot/control` | `request: {action: "engage", goal?}` or `{action: "stop"}` | `{engaged, goal}`, where `goal` is a goal-admission result or `null` |
| `_caudra/session/revert` | `itemId` or [`at`](#revert-at-an-anchor), `mode: "conversation" \| "files" \| "both"` | `{status}`, one of `applied`, `rewound`, `preview`, `unchanged`, or `refused`. A preview is not an applied revert. A refusal is `{status: "refused", reason, detail}`, as [Revert and unrevert](#revert-and-unrevert) describes |
| `_caudra/session/unrevert` | None | The same status shape as revert |
| `_caudra/session/implementPlan` | `clearContext?` | Implements the plan the session finished in Plan, as the TUI's **Plan complete** form does, and switches the session to Build. Without `clearContext`, the plan runs in this session, and the answer is `{}` once the run is queued. With `clearContext: true`, the plan starts in a new session, and the answer is `{sessionId, warning?}`, where `warning` says what of the plan did not reach the new session. With no plan waiting, it fails with `invalid_request` and `data.kind: "noPlan"` |
| `_caudra/session/liveSwitch` | `taskId?`, `model?`, `thinking?` | `{}`. At least one setting is required. Without `taskId`, it targets the main conversation. A running task takes the change at its next request, and a stopped task keeps it for its next continuation |
| `_caudra/session/retryNow` | `taskId?` | `{}`. Wakes the target conversation's current retry delay, rather than sending its last prompt again |
| `_caudra/session/cancel` | `_meta: {caudra: {runId}}` | `_meta.caudra.cancel` is `{status: "cancelled", runId}`, `{status: "stale", currentRunId}`, `{status: "notIssued"}`, or `{status: "idle"}`. A stale id never cancels a later run. An id the owner has handed out but not started yet is answered `cancelled`, and that run starts cancelled. An id the owner has not handed out is answered `notIssued` and cancels nothing, so it never stops the run that takes that id later |
| `_caudra/btw/ask` | `question`, `taskId?`, `newThread?`, `clarify?`, `catchUp?`, `summarize?`, `suggest?` | `{asideId, runId}`. The native owner chooses the conversation or task context |
| `_caudra/btw/cancel` | `runId?` | `{cancelled}`. With `runId`, it stops only that run, so a late stop cannot cancel its replacement. Without it, it stops the last side question a client asked in the session |

A plan waits from the end of the run that wrote it in Plan until the next prompt, a switch out of Plan, its implementation, a revert, or a move to another directory or prompt profile. A `clearContext` request that fails leaves the session in Plan with its plan waiting. ACP sends no update for the wait. `caudra serve` reports it as the `{"blocked": "plan"}` [session status](/docs/serve/events/#session-status). A restart of the host forgets it.

Every connection attached to a native session gets the same `_caudra/btw/started`, `_caudra/btw/update`, and `_caudra/btw/ended` notifications as above for every side question the owner runs. That includes questions asked in the TUI or by another connection. `controller` is left out when the question was asked in the TUI, and the notifications can also carry:

- `taskId`, the task whose conversation the question reads. It is left out for the main conversation.
- `clarifying: true` when the question asks about a question form waiting for an answer, asked in the TUI or with `clarify`. A client continues that thread only by asking with `clarify` again.

The owner runs one side question at a time. An ask while one runs fails with `invalid_request`: `a side question is still being answered`. So when two clients ask at once, only the first question runs, and the TUI keeps nothing of the refused one. Either client can stop the running question with its `runId`, and every client then gets `_caudra/btw/ended` with `outcome: "cancelled"`.

| Hook `request.action` | Other request fields |
| --- | --- |
| `list` | None |
| `arm` | `name`, `spec?`, `args?` |
| `disarm` | `name` |
| `history` | `name?`, `limit?` |
| `pause`, `resume` | None |

These action objects reject unknown fields. `arm` without `spec` arms a hook the session registered, and with one registers it, in the shape the [`hook_arm` control](/docs/headless/sdk/#hook-controls) takes. Arming uses a manual origin and follows the session's [permissions](/docs/hooks/#permissions). When the mode and rules leave it to a person and nobody approved the same registration before, the session sends `session/request_permission` with the whole registration in `rawInput` and arms the hook only once it is allowed. Plan mode and a deny rule refuse it without asking. A hook stopped for approval lists with an `availability` of kind `needs_approval` and its `reason`. History stays within the attached session. Response `detail` keeps the native snapshot's field names. Hook errors retain their typed error in `error.data.error`.

A native fork is offered only when the owner can create and retain the child session. It uses the owner's live history rather than a saved copy of the parent. Keep the same `cwd` and pass no new MCP servers or additional directories. The fork response supplies the child's id. Its `_meta.caudra.fork` holds `{draft, warning, loadRequired: true}`, so load the child before prompting. Detaching the parent does not detach the child.

### Goal and autopilot state

Structured clients whose session lists `goal/state` receive `_meta.caudra.goalState` on new, load, resume, and fork responses, including attachments to a TUI-owned session. Live sessions returned by `session/list` carry it too. Its shape is `{revision, goal, autopilot}`. `goal` is `null` when no goal is active or retained as a finished result. Otherwise it contains:

| Field | Value |
| --- | --- |
| `number` | The session's goal number |
| `condition` | The goal's completion condition |
| `phase` | `idle`, `running`, `checking`, `waiting`, `stalled`, or `finished` |
| `evaluations` | Number of completed evaluations |
| `lastVerdict` | `not_met`, `met`, `impossible`, or `null` before an evaluation |
| `lastReason` | The last evaluator reason, or `null` |
| `kickoffPending` | Whether the goal still awaits its first run |
| `setAtMs` | When the goal was set, in Unix milliseconds |

`autopilot` is `{engaged, ownsGoal}`, both booleans. `idle` means the session keeps the goal but no run pursues it; `running` means a run is working on it. A pending kickoff or a goal waiting for background work or an outside change has phase `waiting`. A finished goal keeps its condition and verdict until replaced or cleared. Clear returns the removed condition for a finished result too, so a client showing `finished` can report that the result was dismissed.

The `_caudra/goal/state` notification carries `{sessionId, revision, goal, autopilot}` with the same complete state. `revision` is an unsigned integer that increases with changes for the lifetime of the process holding the session. Keep the higher revision, whether it came from metadata or a notification, so a late response cannot overwrite newer state. A process restart may reset it; a reload replaces the client's session state.

Changes made in the web UI, the TUI, or by autopilot use this notification, including evaluation results and automatic stops. Clients do not need to infer state from `_caudra/event` status messages. Plain ACP clients receive neither this metadata nor these notifications.

A session loaded again reads its goal and autopilot from the owner or saved session. A pending kickoff or saved timed wait stays `waiting`; a stalled goal stays `stalled`. Other unfinished goals reopen as `idle`, including an interrupted evaluation. Stop, an evaluator failure, or a run limit also leaves a retained goal `idle` when nothing is scheduled.

### Session notices

Structured clients whose session lists `session/notices` get the rows the TUI writes into a session as `_caudra/event` events of type `notice`. These cover goal checks and results, autopilot rows, model reroutes, account switches, and reminders and messages Caudra added to the conversation. Each event has `kind`, `tone` (`info`, `success`, `warning`, `error`, or `autopilot`), and `text`. `observation: true` marks text the model was shown, whose first line is its title. A later notice with the same `slot` replaces the earlier row. Without a `slot`, show one row per `eventId`, even if two rows have the same text.

Live notices carry the run's `runId`, and a connection that attaches mid-turn gets each one once. A load replays the saved ones after the message they follow, with a `null` `runId`. Notices that only report a wait, such as a deferred goal check, are not saved.

### Revert and unrevert

`_caudra/session/revert` works as a [conversation revert](/docs/sessions/revert/#conversation-revert) or a [file revert](/docs/sessions/revert/#file-revert) does in the TUI. A revert with `mode` `files` or `both` first answers `preview` and changes nothing. Send the same revert again to run it. The preview belongs to the session, so any attached client, or the TUI that owns the session, can confirm it. Only the first confirm runs. The next confirm finds nothing to run and is refused.

A turn that starts after the preview drops it, and the next confirm is refused with reason `files`. Another revert, an unrevert, or a rewind also drops the preview. Asking for the same revert after that previews it again.

A refusal leaves the conversation where it was, and only an `unsettled` one can have changed files. `detail` explains the refusal in words, or is `null`. `reason` is one of:

- `busy`: a turn runs, a permission prompt or a question waits for an answer, or a cancel is still stopping a turn. So does another session in the same directory that runs a turn or is starting.
- `target`: the conversation cannot go back to `itemId` or `at`.
- `files`: the file half changed nothing, for example because of a conflict or missing records.
- `unsettled`: a file operation stopped part way. The session keeps the revert pending, and `_caudra/session/unrevert` puts back what it changed.
- `history`: Caudra could not read the stored conversation.

### Revert at an anchor

A client with [structured output](/docs/acp/structured-output/) finds `session/revertAt` in a session's features when that session offers `session/revert`. Such a session takes `at` in place of `itemId` on `_caudra/session/revert`, and in place of `messageId` on `_caudra/session/fork`. Passing both, or neither, fails with `invalid_params`. `at` names a row of the conversation by the ids a load replays, in one of these shapes:

| `at` | Keeps |
| --- | --- |
| `{"messageId", "role": "user"}` | What came before that prompt, as a rewind does. A fork drafts the prompt |
| `{"messageId", "role": "agent"}` | The reply up to its last text. Tool calls the reply made after that text are dropped |
| `{"messageId", "role": "thought", "part"}` | The reply up to the end of its thinking run `part`, the `<n>` in the run's `<message id>:thought:<n>` |
| `{"toolCallId"}` | The reply up to that tool call and its result, along with the results of the calls made beside it. The call must have its own result, and so must every call made beside it |

`role` takes `part` only when it is `thought`, and a message never goes with `toolCallId`. Any other shape fails with `invalid_params`. An anchor resolves only among the rows a load replays, the conversation as it stands now.

A revert is refused with reason `target`, and a fork fails with `invalid_params`, when the conversation has nothing to go back to at the anchor:

- No row of the conversation has that `messageId` and `role`, or the message has no thinking run `part`.
- No call has that `toolCallId`, or more than one call has it.
- The call, or a call made beside it, has no result yet.

When Caudra cannot read the stored conversation, a revert is refused with reason `history`, and a fork fails with `internal_error`.

Such a session also carries `_meta.caudra.pendingRevert` on its new, load, resume, and fork responses: `true` while a revert waits that `_caudra/session/unrevert` can undo, and `false` otherwise. Each time that changes, every connection attached to the session with structured output gets `_caudra/session/revertPending` with `sessionId` and `pending`. A revert or a rewind sets it. An unrevert clears it, and so does a prompt that starts a new turn. A revert or unrevert that fails to save leaves it as it was.

## Shared native queues and boundaries

A shared session's [prompt queue](/docs/acp/prompts/#prompt-queue-experimental) is its owner's queue, so the TUI and every attached client list and change the same entries. Native queue admission keeps the prepared attachments and command context. If a native restart cannot keep that prepared content, a notice names the prompt so it can be resubmitted. Controller ids and labels identify live submissions and echoes. Caudra does not keep them across process restarts.

Both `session/cancel` and `_caudra/session/cancel` accept `_meta.caudra.runId`, in sessions `caudra acp` starts too. With it, the cancel reaches only that run, so one that arrives after its run ended never reaches the next one. Without it, native cancellation withdraws that controller's unconsumed prompts and cancels the current run. With it, the cancel withdraws them too when it stops a run that a prompt started. A disconnect leaves them queued, and a cancel from a later connection, a reconnect included, never withdraws them. In a shared native session, a cancel of the current run keeps what other controllers queued behind it, and the next of those prompts starts once the cancelled run ends. On an idle session, a cancel with `runId` stops no running work, so it never frees a waiting prompt. If the owner handed out the id for a run that has not started, that run starts cancelled, and it may be an automatic run rather than the waiting prompt's.

When a rewind, retry, revert, or move replaces a session's conversation, every attached client receives `_caudra/session/boundary` with `{sessionId, sequence, epoch, historyRevision, runId}`, the client that asked for it included. This holds in every session, whether the TUI, another client, or the client itself made the change. Clear the old live view and call `session/load` again. The connection receives no further live content until the new replay is attached, and until it loads, requests naming the session fail with `-32002`. `epoch` tracks history rewrites, not every native restart. A restart can advance `sequence` and `runId` without changing `epoch`. Once `/cd` or a worktree removal has moved the session to another directory, every later notice also carries `cwd`, the directory it works in now. Load the session from there. A connection that has not loaded since its last notice gets no second one. For a local session, the `session/load` result names the current directory in `_meta.caudra.cwd`. If the conversation changes again during replay, load is refused with `-32003` so the client can retry.
