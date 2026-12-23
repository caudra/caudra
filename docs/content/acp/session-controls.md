---
title: "ACP session controls (experimental)"
description: "Share a session a native Caudra process owns with ACP clients, with its queue, goals, and revert."
---

## Native session controls (experimental)

Load a native session by its existing ID to share the owner's live conversation, queue, permissions, and questions through an ACP host. The owner saves the session and decides when it ends. Closing or disconnecting detaches only your connection. Other work continues and your queued prompts still run.

Check `_meta.caudra.features` on `session/new`, `session/load`, `session/resume`, or `session/fork` before offering controls. Unsupported controls return `invalid_request`. A busy session, a finished target, or an unavailable runtime can also prevent a change.

Sessions started by `caudra acp` always offer `autopilot`, `hooks`, `session/revert`, and `session/unrevert`. While autopilot is engaged, the client still gets each permission prompt. When autopilot answers first, the client gets `$/cancel_request` for the prompt and `_caudra/permission/resolved` with `by: "autopilot"`.

Every control takes `sessionId`. A `?` marks an optional field.

| Method | Other params | Result |
| --- | --- | --- |
| `_caudra/hooks/control` | `request: {action, ...}` | [Hook controls](#hook-controls) |
| `_caudra/goal/control` | `request: {action: "set", condition}` | `{status: "started", runId}`, `{status: "pending"}`, or `{status: "refused", reason, detail}` |
| `_caudra/goal/control` | `request: {action: "clear"}` | `{cleared}` holds the removed active or finished goal's condition, or `null` if neither existed. |
| `_caudra/goal/control` | `request: {action: "setContinuationLimit", limit}` | `{}` |
| `_caudra/autopilot/control` | `request: {action: "engage", goal?}` or `request: {action: "stop"}` | `{engaged, goal}` with the goal result or `null` |
| `_caudra/session/revert` | `itemId` or [`at`](#revert-at-an-anchor), `mode` of `conversation`, `files`, or `both` | [Revert status](#revert-and-unrevert) |
| `_caudra/session/unrevert` | None | Same status as revert |
| `_caudra/session/implementPlan` | `clearContext?` | [Run a completed plan](#run-a-completed-plan) |
| `_caudra/session/liveSwitch` | `taskId?`, `model?`, `thinking?` | `{}`. Set at least one setting. Without `taskId`, changes the main chat. Running tasks switch on the next request, stopped tasks on continuation. A new model also interrupts a request without output and takes it over. |
| `_caudra/session/retryNow` | `taskId?` | `{}`. Ends the current retry delay without resending the last prompt. A request without output for `slow_after_ms` is stopped and sent again, as [`request_wait`](/docs/acp/structured-output/#additional-events) reports. |
| `_caudra/session/cancel` | `_meta: {caudra: {runId}}` | [Cancellation status](#shared-native-queues-and-boundaries) in `_meta.caudra.cancel` |
| `_caudra/btw/ask` | `question`, `taskId?`, `newThread?`, `clarify?`, `catchUp?`, `summarize?`, `suggest?` | `{asideId, runId}` for a [native side question](#native-side-questions) |
| `_caudra/btw/cancel` | `runId?` | `{cancelled}`. Without `runId`, stops the last side question a client asked in the session. |

### Run a completed plan

`_caudra/session/implementPlan` implements the plan the session finished in Plan and switches the session to Build, as the TUI's `Plan complete` form does.

| Request | Result |
| --- | --- |
| Omit `clearContext` | `{}` once the run queues in this session |
| `clearContext: true` | `{sessionId, warning?}` for a new session. `warning` describes missing plan content. Failure leaves the original in Plan with the plan waiting. |
| No plan waiting | `invalid_request` with `data.kind: "noPlan"` |

A plan waits after its writing run ends until implementation, another prompt, leaving Plan, a revert, or a directory or prompt profile change. A host restart forgets the wait. Only `caudra serve` reports the wait as [session status](/docs/serve/events/#session-status) `{"blocked": "plan"}`. ACP sends no wait update.

### Native side questions

The owner chooses the main or task conversation for `_caudra/btw/ask` and runs one [side question](/docs/acp/sessions/#side-questions-experimental) at a time.

- A competing ask returns `invalid_request` and `a side question is still being answered`. The TUI discards the refused question.
- Every attached connection receives `_caudra/btw/started`, `_caudra/btw/update`, and `_caudra/btw/ended`, even for another client's questions. TUI questions omit `controller`.
- `taskId` identifies the task and is absent for the main chat. `clarifying: true` marks questions about a waiting form, including TUI questions. Send `clarify` again to continue that thread.
- Any client can stop the question by `runId` without risking its replacement. All clients then get `_caudra/btw/ended` with `outcome: "cancelled"`.

### Hook controls

`_caudra/hooks/control` runs [hooks](/docs/hooks/) as [SDK sessions](/docs/headless/sdk/#hooks) do. Send `sessionId` and a `request` object. Each action rejects unknown fields. A `?` marks an optional field.

| Hook `request.action` | Other request fields |
| --- | --- |
| `list` | None |
| `arm` | `name`, `spec?`, `args?` |
| `disarm` | `name` |
| `history` | `name?`, `limit?` |
| `pause`, `resume` | None |

- Without `spec`, `arm` uses a registered hook. With `spec`, it registers the hook using the [`hook_arm` shape](/docs/headless/sdk/#hook-controls).
- Manual arming follows [hook permissions](/docs/hooks/#permissions). Plan mode and deny rules refuse without asking. When human approval is required and the registration lacks prior approval, `session/request_permission` includes the whole registration in `rawInput`. Only approval arms it.
- A hook awaiting approval lists `availability` with kind `needs_approval` and a `reason`. History covers only the attached session.
- The response is `{kind, detail?}`. Examples of `kind` include `hooks`, `hook`, `firings`, and `controls`. `detail` uses native snapshot field names. Read typed hook errors in `error.data.error`.

### Native forks

An owner offers a native fork only when it can create and keep the child session. The fork copies the owner's live history rather than a saved copy of the parent.

1. Keep `cwd` and pass no new MCP servers or additional directories.
2. Read the child ID and `_meta.caudra.fork` with `{draft, warning, loadRequired: true}`.
3. Load the child before prompting. Detaching the parent leaves the child attached.

### Goal and autopilot state

[Structured clients](/docs/acp/structured-output/) with `goal/state` get complete goal and autopilot snapshots even when attaching to a TUI session. Plain clients get neither metadata nor notifications.

| Source | State |
| --- | --- |
| New, load, resume, fork, and live `session/list` entries | `_meta.caudra.goalState` with `{revision, goal, autopilot}` |
| `_caudra/goal/state` | `{sessionId, revision, goal, autopilot}` for web, TUI, and autopilot changes, including evaluations and automatic stops. Use this instead of inferring state from `_caudra/event`. |

Keep the higher unsigned `revision` across responses and notifications to ignore late replies. Revisions increase within the owner's process and can reset on restart. Replace session state on reload.

`autopilot` contains two booleans, `{engaged, ownsGoal}`.

`goal` is `null` without an active or retained finished goal. Otherwise it contains these fields:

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

Reload restores the owner's or saved session's goal and autopilot state.

| Phase | Meaning and reload |
| --- | --- |
| `idle` | The session keeps the goal, but no run pursues it. A stop, an evaluator failure, or a run limit leaves a retained goal `idle` when nothing is scheduled. On reload, every unfinished goal the rows below do not keep, including an interrupted evaluation, reopens as `idle`. |
| `running` | A run works on the goal. |
| `checking` | An evaluation checks the goal. |
| `waiting` | A pending kickoff, or a goal waiting for background work or an outside change. A pending kickoff or saved timed wait stays `waiting` on reload. |
| `stalled` | Stays `stalled` on reload. |
| `finished` | Keeps the condition and verdict until replaced or cleared. Clear returns the removed condition for a finished result too, so a client can report that the result was dismissed. |

### Session notices

Structured clients with `session/notices` receive TUI rows as `_caudra/event` notifications of type `notice`. They cover goal checks and results, autopilot, model reroutes, provider account switches, reminders, and messages Caudra adds.

| Field | Display rule |
| --- | --- |
| `kind`, `tone`, `text` | Show the text with tone `info`, `success`, `warning`, `error`, or `autopilot`. |
| `observation: true` | The model saw this text. Use its first line as the title. |
| `slot` | Replace the previous row in this slot. Without a slot, show one row per `eventId` even for identical text. |
| `runId` | Live notices carry the run's `runId`, and a connection that attaches mid-turn gets each one once. A load replays saved notices after the message they follow, with a `null` `runId`. Notices that only report a wait, such as a deferred goal check, do not replay. |

### Revert and unrevert

`_caudra/session/revert` in `files` or `both` mode asks for confirmation before it changes files, as a TUI [file revert](/docs/sessions/revert/#file-revert) does.

```mermaid
sequenceDiagram
  Editor->>Caudra: _caudra/session/revert with files
  Caudra-->>Editor: preview
  Browser->>Caudra: Same revert to confirm
  Caudra-->>Browser: applied
  Editor->>Caudra: Confirm again
  Caudra-->>Editor: refused
```

Use `conversation` for a [conversation revert](/docs/sessions/revert/#conversation-revert). Revert and `_caudra/session/unrevert` return `{status}` with `applied`, `rewound`, `preview`, `unchanged`, or `refused`.

- `preview` changes nothing. Any attached client or the owning TUI can repeat the request to confirm. Only the first confirmation runs.
- A new turn invalidates the preview. Confirmation then fails with `files`. Another revert, unrevert, or rewind also drops it. Requesting the same revert then previews again.
- `{status: "refused", reason, detail}` leaves the conversation unchanged. `detail` explains why or is `null`. Only `unsettled` can leave file changes.

| `reason` | Cause or recovery |
| --- | --- |
| `busy` | A turn runs or is stopping, a permission or question awaits an answer, or another session in this directory starts or runs a turn. |
| `target` | The conversation cannot return to `itemId` or `at`. |
| `files` | No file changes, for example after a conflict or missing records. |
| `unsettled` | File changes stopped partway. The revert stays pending. Use `_caudra/session/unrevert` to restore files. |
| `history` | Caudra could not read the saved conversation. |

### Revert at an anchor

[Structured clients](/docs/acp/structured-output/) with `session/revert` also get `session/revertAt` to target a row from the current `session/load` replay.

Use `at` instead of `itemId` on `_caudra/session/revert` or `messageId` on `_caudra/session/fork`. Sending both selectors or neither returns `invalid_params`.

| `at` | Keeps |
| --- | --- |
| `{"messageId", "role": "user"}` | What came before that prompt, as a rewind does. A fork drafts the prompt |
| `{"messageId", "role": "agent"}` | The reply up to its last text. Tool calls the reply made after that text are dropped |
| `{"messageId", "role": "thought", "part"}` | The reply up to the end of its thinking run `part`, the `<n>` in the run's `<message id>:thought:<n>` |
| `{"toolCallId"}` | The reply up to that tool call and its result, along with the results of the calls made beside it. The call must have its own result, and so must every call made beside it |

| Condition | Revert | Fork |
| --- | --- | --- |
| Invalid shape, including `part` outside `thought` or a message with `toolCallId` | `invalid_params` | `invalid_params` |
| Missing message, role, or thought part, missing or duplicate call ID, or missing result for any parallel call | `refused` with `target` | `invalid_params` |
| Unreadable history | `refused` with `history` | `internal_error` |

New, load, resume, and fork responses include `_meta.caudra.pendingRevert`. When it changes, every attached structured client receives `_caudra/session/revertPending` with `sessionId` and `pending`.

- Revert or rewind sets `true` when `_caudra/session/unrevert` can undo it.
- Unrevert or a prompt starting a new turn clears it to `false`. A failed save leaves the value unchanged.

## Shared native queues and boundaries

The TUI and all attached clients share the owner's [prompt queue](/docs/acp/prompts/#prompt-queue-experimental). Queued prompts keep attachments and command context. If a restart loses that content, resubmit the prompt named in the notice. Controller IDs and labels identify live submissions and echoes only until restart.

Both `session/cancel` and `_caudra/session/cancel` accept `_meta.caudra.runId`, including in ACP-started sessions. The extension returns `_meta.caudra.cancel`:

| Result | Effect |
| --- | --- |
| `{status: "cancelled", runId}` | Stops only that run. If issued but not started, it starts cancelled. This can be an automatic run. |
| `{status: "stale", currentRunId}` | Leaves the newer run alone. |
| `{status: "notIssued"}` | No cancellation, even when the owner later issues this ID. |
| `{status: "idle"}` | No running work to stop. A targeted idle cancel never releases a waiting prompt. |

Native cancellation affects queued work by connection:

- Without `runId`, cancel stops the current run and withdraws the caller's unconsumed prompts. With `runId`, it withdraws them only when stopping a prompt-started run.
- Other controllers' prompts stay queued. The next starts after cancellation finishes.
- Disconnect leaves prompts queued. A later connection cannot withdraw them by cancelling, even after reconnecting.

### Reload after a boundary

A rewind, retry, revert, or move that replaces the conversation stops live updates for every attached client until each reloads. This holds in every session, whether the TUI, another client, or the client itself made the change.

1. On `_caudra/session/boundary` with `{sessionId, sequence, epoch, historyRevision, runId}`, clear the old view even if you requested the change. `epoch` tracks rewrites. A native restart can advance `sequence` and `runId` alone.
2. Call `session/load` before other requests. Until reload, requests naming the session fail with `-32002` and no second boundary arrives. After `/cd` or worktree removal, use `cwd` on this and later notices. Local load results give `_meta.caudra.cwd`.
3. Retry `-32003` if the conversation changes again during replay.
