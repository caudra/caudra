---
title: "Structured output (experimental)"
description: "An ACP extension that sends structured tool output, bounded output pages, and more events."
---

A client opts in with `clientCapabilities._meta["caudra/structuredOutput"]: 1` in `initialize`. The integer names version 1 of this experimental extension. Each connection negotiates it independently, including connections attached to the same session. Clients without it keep the existing ACP output.

Opted-in clients receive these fields under `_meta.caudra` on `tool_call` and `tool_call_update`:

| Field | Value |
| --- | --- |
| `output` | The structured tool result, such as `{"Diff":{"path":"a.rs","before":"old","after":"new","summary":"changed"}}`. The single outer key names the result variant. It is present when the tool supplies output, including a start preview and the final result. |
| `preview` | Decoded argument previews with `preview`, `size`, `body`, `roster`, `todos`, `patch`, `delegations`, and `complete`. A null field means no change. `body` and delegation prompts append text. Rosters, todo lists, and patches replace their previous values. Caudra never includes raw argument fragments. |
| `card` | `{collapsed, compact, write, row, live, label}`. `live` is `"script"`, `"markdown"`, `"json"`, or null. The other flags are booleans. The label names the current action. These hints use the TUI policy and the user's `ui.always_collapsed` settings, including read-only action entries. |
| `annotation` | The tool's annotation, or null to clear it. Shell start annotations include the ETA when available. |
| `resultTokens` | On a finished call, the estimated number of tokens its result costs the context, the same number as the `~N tokens` the TUI card shows. Absent when the card shows no estimate. |
| `structuredOnly` | `true` on an update that exists only to carry these fields. Clients without the capability never receive it. |

`session/load` restores `output` and `card` when the session saved a structured result, `annotation` as the live update sent it (null when the call had none), and `resultTokens` when the call had it. Older calls without a saved result keep their text, and calls saved before this release restore no `resultTokens`. The standard ACP `content` and `rawOutput` fields remain unchanged.

While a shell command runs, an opted-in client gets what it printed only from the [`shellOutput` event](#additional-events). It gets no `tool_call_update` that repeats the text printed so far. Clients without the capability keep getting those updates, and so do subagent calls shown as ACP subagent sessions or on the parent's transcript. The update that finishes the call is the same for every client.

## Extension features

The `initialize` answer to an opted-in client also carries `agentCapabilities._meta.caudra.features`, which names the server's baseline `_caudra` extensions. Clients that did not opt in get no list at initialization. For an open session, use `_meta.caudra.features` from its new, load, resume, or fork response instead. That list excludes controls its owner does not support and can add the native controls below. A missing feature means the client should hide that control.

| Feature | What it names |
| --- | --- |
| `queue` | The [prompt queue](/docs/acp/prompts/#prompt-queue-experimental) and its `_caudra/queue/*` methods |
| `queue/messageId` | `messageId` on queued prompts, and steered and queued prompts sent back to the connection that sent them |
| `session/fork` | `_caudra/session/fork` |
| `session/rewind` | `_caudra/session/rewind` and `_caudra/session/rewound` |
| `session/retry` | `_caudra/session/retry` |
| `session/rename` | `_caudra/session/rename` and `_caudra/session/renamed` |
| `session/observe` | [`_caudra/session/observe`](/docs/acp/sessions/#observing-a-session-experimental) and `_caudra/commission/span` |
| `session/list/arrangement` | `pinned`, `pinOrder`, and `archivedAt` on `session/list` entries, and its `archived` filter |
| `models/favorite` | `_caudra/models/favorite` and `favorite` in the [model catalog](/docs/acp/#model-catalog) |
| `task/guide` | `_caudra/task/guide` |
| `task/queue` | The [task guidance queue](/docs/acp/subagents/#task-guidance-queue-experimental) and its `_caudra/task/queue/*` methods, for a client that sets `caudra/taskQueue` |
| `task/list` | `_caudra/task/list` |
| `task/transcript` | `_caudra/task/transcript` |
| `task/background` | `_caudra/task/background`. Only sessions with background tasks list it |
| `task/output` | `_caudra/task/output` and the `taskOutput` event. Only sessions with background tasks list it |
| `shell/control` | `_caudra/shell/stop` and `_caudra/shell/background`. Only sessions with background tasks list it |
| `prompt/planChoice` | `_meta.caudra.planChoice` on `session/prompt`, for a client that sets `caudra/planChoice` |
| `session/implementPlan` | `_caudra/session/implementPlan`, for a client that sets `caudra/taskQueue` |
| `prompt/pdf` | PDFs in prompts, as `application/pdf` blob resources |
| `task/transcript/tail` | `from: "end"`, `prevCursor`, and `total` on `_caudra/task/transcript`, and the `task_transcript_saved` event |
| `btw` | [Side questions](/docs/acp/sessions/#side-questions-experimental): `_caudra/btw/*` |
| `btw/shared` | `_caudra/btw/started`, and side question notifications sent to every attached connection with `runId`, `threadId`, and `controller`, plus `taskId` and `clarifying` on native sessions |
| `session/changes` | [Changed files](/docs/acp/sessions/#changed-files-experimental): `_caudra/session/changes` and `_caudra/session/changes/diff` |
| `diff` | `_caudra/diff` for [changed files](/docs/acp/sessions/#changed-files-experimental) |
| `mcp/resources` | [MCP resources](/docs/acp/sessions/#mcp-resources-experimental): `_caudra/mcp/resources` and `_caudra/mcp/resource/read` |
| `changeRequestCompose` | [Change request text](/docs/acp/sessions/#change-request-text-experimental): `_caudra/changeRequest/compose` |
| `session/new/model` | An explicit model spec in the new-session request's `_meta.caudra.model` |
| `hooks`, `goal`, `autopilot` | The corresponding [native control](/docs/acp/session-controls/#native-session-controls-experimental) method |
| `goal/state` | `_meta.caudra.goalState` and `_caudra/goal/state`, as [Goal and autopilot state](/docs/acp/session-controls/#goal-and-autopilot-state) describes. Only clients with structured output see it |
| `session/notices` | `notice` events, as [Session notices](/docs/acp/session-controls/#session-notices) describes. Only clients with structured output see it |
| `session/revert`, `session/unrevert` | Conversation and file restore controls |
| `session/revertAt` | `at` on `_caudra/session/revert` and `_caudra/session/fork`, `_meta.caudra.pendingRevert`, and `_caudra/session/revertPending`, as [Revert at an anchor](/docs/acp/session-controls/#revert-at-an-anchor) describes. Only clients with structured output see it |
| `session/liveSwitch`, `session/retryNow` | Change the active conversation's model or thinking, or wake its retry delay |
| `session/compact` | `/compact` through the session's supported compaction path |
| `session/cancel` | Run-fenced cancellation through `_caudra/session/cancel` |
| `queue/lanes` | The revisioned [queue listing](/docs/acp/prompts/#prompt-queue-experimental), with lanes, admission, and batch delivery |
| `queue/details` | `mode` and `attachments` on each listed queue entry, and `replaceAttachments` on `_caudra/queue/edit` |
| `queue/place` | `_caudra/queue/place` |
| `queue/send` | `_caudra/queue/send` |
| `queue/replace` | `_caudra/queue/admission` with `interrupt` takes the entry over the running turn |
| `queue/content` | `_caudra/queue/get` |
| `btw/tasks` | Native side questions targeted at a task |
| `btw/newThread` | `newThread: true` on `_caudra/btw/ask`. Only sessions started by ACP list it |
| `btw/clarify` | `clarify` on `_caudra/btw/ask`, in a session that sends its questions as `_caudra/question` |
| `btw/catchUp` | `catchUp` on `_caudra/btw/ask`, and custom commands asked as side questions |
| `btw/summarize` | `summarize` on `_caudra/btw/ask` |
| `btw/suggest` | `suggest` and `clarify.questions` on `_caudra/btw/ask`, and `suggestion` on `_caudra/btw/ended`. Listed wherever `btw/clarify` is |

## Bounded output pages

A serialized output or preview above 256 KiB becomes `{"deferred":true,"bytes":524288,"handle":"opaque-snapshot-id"}`. The byte count measures its UTF-8 JSON before framing. `_caudra/tool/output` reads that snapshot with these parameters:

```json
{
  "sessionId": "session-id",
  "toolCallId": "call-id",
  "handle": "opaque-snapshot-id",
  "offset": 0,
  "limit": 65536
}
```

The result is `{handle, bytes, offset, nextOffset, text}`. Offsets are zero-based UTF-8 byte positions. `limit` is between 4 and 65536 bytes. A page ends at a character boundary. `nextOffset` is null on the last page. Concatenating `text` across pages reconstructs the JSON value.

Handles identify one snapshot. Live snapshots share a bounded cache of 64 entries and 64 MiB per session. Saved tool results remain readable after reload. For a page of one that is no longer cached, Caudra reads only that result from the saved session. An open session then caches it for the next pages. An expired live preview or a changed handle returns `invalid_params`. Reloading the call supplies its current result and handle. Paging requires the structured-output capability.

## Additional events

`_caudra/event` carries `{sessionId, runId, eventId?, event}`. These notifications go only to opted-in connections. They describe live activity and do not replay after reload, except decisions and the output of running shells, as the table says.

| Event | Shape of `event` |
| --- | --- |
| Shell live output | `{type: "shellOutput", toolCallId, tail, bytes, lines?}`. `tail` replaces the displayed tail. It holds at most the last 300 lines and 64 KiB of the output, with terminal escape sequences removed, including one the output cut short. When the 64 KiB limit cuts it, `tail` starts at the first line that begins within the limit, or mid-line when the last line alone is longer. `bytes` counts the accumulated text and `lines` its lines, so `lines` minus the lines of `tail` is how many lines the tail leaves out. Caudra holds the last 64 KiB of a running command's output, so past that `bytes` and `lines` count what it holds. A connection that attaches while the call runs gets the call's latest `shellOutput` after the run's updates. Caudra keeps the latest output of at most 64 running shells, background commands included, and drops the one that printed longest ago first. An observer of a commission gets the output of the calls that run while the session works on it. |
| Background shell output | `{type: "taskOutput", taskId, invocationId, toolCallId, subagentId?, state, tail, bytes}` while a background shell command runs, when its output changed, at most 4 times a second for each command. `toolCallId` is the call that started it, in the conversation of `subagentId`, or of the session itself when that is absent. `tail`, `bytes`, and `lines` work as in `shellOutput`. A connection that attaches while the command runs gets its latest `taskOutput`. The `taskOutput` of a subagent's command goes only to connections that see [subagent sessions with structured calls](/docs/acp/subagents/). `runId` is `null`. |
| Tool annotation and shell ETA changes | `{type: "tool_annotation", id, annotation}`. An empty annotation clears it. |
| Decision activity | `{type: "decision", feature, label, mode, outcome, summary, details, anchor, screening?, chip, tone}` or `{type: "decision_pending" \| "decision_settled", feature, label, anchor, cause?, details?, phase?, chip?, tone?}`. `label` is the feature's configuration key, and `chip` is the TUI's chip text without its `◆` or trailing `…`. `tone` is `shadow`, `acted`, or `loud` on a decision, `pending` on a wait, and `quiet` on a settle whose chip stays. A settle without `chip` removes the wait. When a session loads, each saved decision replays with a `null` `runId` right after the update for the row it belongs to. `_meta.caudra.showDecisions` on new, load, resume, and fork responses carries the session's `ui.show_decisions` from when it opened. |
| Turn usage | `{type: "turnUsage", usage, costUsd, model, provider}` for each completed model response. The existing prompt response still reports the whole prompted turn. |
| Side-call usage | `{type: "model_usage", usage, cost, billing, provider, model, purpose, account?}`. |
| Thinking duration | `{type: "thinkingDuration", messageId, durationMs}` when a live thinking segment ends. |
| Compaction | `{type: "compacting"}` at start and `{type: "compaction_done"}` after the history changes. Standard ACP compaction updates still require `session.compaction`. |
| Queue consumption | `{type: "queue_item_consumed", id, text}`, `{type: "queue_batch_consumed", items}`, or `{type: "queue_drained"}`. |
| Task guidance | `{type: "task_guidance_queued", task_id, id, text, interrupt, superseded}`. |
| Task transcript saved | `{type: "task_transcript_saved", taskId, invocationId, messages}` after a running task saves its transcript, at most once a second for each run of the task. The last save of a run is always sent when the run ends, before its `_caudra/subagent/finished`. `messages` counts the saved messages, and `runId` is `null`. |
| Batch progress | `{type: "batch_progress", id, index, entry}`. The entry replaces one child. |
| Code progress | `{type: "code_progress", id, index, call}`. The call replaces one child. |
| Pending tool call | `{type: "tool_pending", id, name}` before its arguments or result are available. |
| Goal | `type` is `goal_evaluating`, `goal_evaluation`, `goal_finished`, `goal_deferred`, `goal_loop_cap`, `goal_stalled`, `goal_waiting`, `goal_turn_limit`, `goal_skipped`, `goal_evaluation_failed`, or `goal_cleared_after_error`. Fields carry the evaluation, verdict, reason, usage, retry delay, or limit that changed. |
| Autopilot | `{type: "autopilot", event, ...details}`. `event` is `engaged`, `deciding`, `decided`, `stood_down`, `settled`, `retrying`, `implement_plan`, `caveat`, or `ended`. |
| Hook | Sent by sessions that `caudra acp` starts, with `runId` `null`. `{type: "hook_fired", ...firing, absorbed?}` when a firing ends, with fields such as `fire_id`, `hook`, `trigger`, `status`, `reason`, and `error`. `absorbed` is the `fire_id` of an earlier skipped firing this one replaces. `{type: "hook_notice", hook, fire_id, text}` carries the text of a handler's `notify()`, the reason an arming was refused, or why a hook stopped until it is approved again. `fire_id` is `null` when no firing sent it. |
| Live settings | `{type: "settings_changed", model, thinking?}` or `{type: "model_rerouted", ...reroute}`. |
| Retry and nudge | `{type: "retry", attempt, message, delay_ms}` or `{type: "nudge", attempt, limit}`. |
| Automatic input | `{type: "injected", text, task_event?, peer_event?, automation_event?, autopilot_event?}`. |
| Missing change record | `{type: "unrecorded", gap, notice}`. File revert cannot undo the call named by `gap`. |
| Learning and memory | `{type: "learned", ...notice}`, `{type: "learner_activity", ...activity}`, or `{type: "memory_changed"}`. |
| Prompt progress | `{type: "prompt_progress", processed, total, cache}`. When a request whose last progress was below `total` stops prefilling, whether its answer starts, it restarts, fails, or is cancelled, one event with all three at `0` follows, and the request's later progress is dropped. A request whose last progress reached `total` sends none, because that event already shows the prefill finished. A subagent's progress arrives only on its child session. |
| Credentials restored | `{type: "auth_restored"}`. |

An event above 256 KiB uses the same deferred shape. Its `eventId` is the `toolCallId` for paging. Subagent status and background task notifications keep the existing [child-work capability](/docs/acp/subagents/).
