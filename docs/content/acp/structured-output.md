---
title: "Structured output (experimental)"
description: "An ACP extension that sends structured tool output, bounded output pages, and more events."
---

Set `clientCapabilities._meta["caudra/structuredOutput"]: 1` in `initialize` for version 1 of this experimental extension. Each connection opts in independently, even within one session. Other clients keep standard ACP output.

Read these `_meta.caudra` fields on `tool_call` and `tool_call_update`. Standard `content` and `rawOutput` stay unchanged.

| Field | Value |
| --- | --- |
| `output` | Tool result at preview or completion when available. The outer key identifies the variant, for example `{"Diff":{"path":"a.rs","before":"old","after":"new","summary":"changed"}}`. |
| `preview` | Decoded arguments only: `preview`, `size`, `body`, `roster`, `todos`, `patch`, `delegations`, and `complete`. A `null` field means no change. Append body and delegation text. Replace rosters, todos, and patches. |
| `card` | `{collapsed, compact, write, row, live, label}` follows TUI policy and `ui.always_collapsed`, including read-only actions. `label` names the action. `live` is `"script"`, `"markdown"`, `"json"`, or `null`. Other fields are booleans. |
| `annotation` | Tool annotation or `null` to clear. Shell starts include an ETA when available. |
| `resultTokens` | Estimated context cost on completion, when the TUI shows `~N tokens`. |
| `structuredOnly` | `true` for updates carrying only these fields. Only opted-in clients receive them. |

`session/load` restores saved `output`, `card`, and `resultTokens` when available, plus the live `annotation` or `null`. Older calls keep their text without a saved result. Calls predating token estimates omit `resultTokens`.

## Extension features

Hide controls absent from the feature list for the current session.

| Response | Feature list |
| --- | --- |
| `initialize` | `agentCapabilities._meta.caudra.features` lists baseline `_caudra` extensions for opted-in clients only. |
| `session/new`, `session/load`, `session/resume`, `session/fork` | `_meta.caudra.features` replaces the baseline. It leaves out controls the session's owner does not support and can add native controls. |

| Feature | What it names |
| --- | --- |
| `session/fork` | `_caudra/session/fork` |
| `session/rewind` | `_caudra/session/rewind` and `_caudra/session/rewound` |
| `session/retry` | `_caudra/session/retry` |
| `session/rename` | `_caudra/session/rename` and `_caudra/session/renamed` |
| `session/observe` | [`_caudra/session/observe`](/docs/acp/sessions/#observing-a-session-experimental) and `_caudra/commission/span` |
| `session/list/arrangement` | `pinned`, `pinOrder`, and `archivedAt` on `session/list` entries, and its `archived` filter |
| `session/new/model` | An explicit model spec in the new-session request's `_meta.caudra.model` |
| `session/new/mode` | `plan` or `build` in the new-session request's `_meta.caudra.mode`, and [`_caudra/session/defaults`](/docs/acp/sessions/#start-mode) |
| `models/favorite` | `_caudra/models/favorite` and `favorite` in the [model catalog](/docs/acp/#model-catalog) |
| `prompt/pdf` | PDFs in prompts, as `application/pdf` blob resources |
| `prompt/planChoice` | `_meta.caudra.planChoice` on `session/prompt`, for a client that sets `caudra/planChoice` |
| `session/implementPlan` | `_caudra/session/implementPlan`, for a client that sets `caudra/taskQueue` |
| `queue` | The [prompt queue](/docs/acp/prompts/#prompt-queue-experimental) and its `_caudra/queue/*` methods |
| `queue/messageId` | `messageId` on queued prompts, and steered and queued prompts sent back to the connection that sent them |
| `queue/lanes` | The revisioned [queue listing](/docs/acp/prompts/#prompt-queue-experimental), with lanes, admission, and batch delivery |
| `queue/details` | `mode` and `attachments` on each listed queue entry, and `replaceAttachments` on `_caudra/queue/edit` |
| `queue/place` | `_caudra/queue/place` |
| `queue/send` | `_caudra/queue/send` |
| `queue/replace` | `_caudra/queue/admission` with `interrupt` replaces the running turn with the entry |
| `queue/content` | `_caudra/queue/get` |
| `task/guide` | `_caudra/task/guide` |
| `task/queue` | The [task guidance queue](/docs/acp/subagents/#task-guidance-queue-experimental) and its `_caudra/task/queue/*` methods, for a client that sets `caudra/taskQueue` |
| `task/list` | `_caudra/task/list` |
| `task/transcript` | `_caudra/task/transcript` |
| `task/transcript/tail` | `from: "end"`, `prevCursor`, and `total` on `_caudra/task/transcript`, and the `task_transcript_saved` event |
| `task/background` | `_caudra/task/background`. Only sessions with background tasks list it |
| `task/output` | `_caudra/task/output` and the `taskOutput` event. Only sessions with background tasks list it |
| `shell/control` | `_caudra/shell/stop` and `_caudra/shell/background`. Only sessions with background tasks list it |
| `btw` | [Side questions](/docs/acp/sessions/#side-questions-experimental): `_caudra/btw/*` |
| `btw/shared` | `_caudra/btw/started`, and side question notifications sent to every attached connection with `runId`, `threadId`, and `controller`, plus `taskId` and `clarifying` on native sessions |
| `btw/tasks` | Native side questions targeted at a task |
| `btw/newThread` | `newThread: true` on `_caudra/btw/ask`. Only sessions started by ACP list it |
| `btw/clarify` | `clarify` on `_caudra/btw/ask`, in a session that sends its questions as `_caudra/question` |
| `btw/catchUp` | `catchUp` on `_caudra/btw/ask`, and custom commands asked as side questions |
| `btw/summarize` | `summarize` on `_caudra/btw/ask` |
| `btw/suggest` | `suggest` and `clarify.questions` on `_caudra/btw/ask`, and `suggestion` on `_caudra/btw/ended`. Listed wherever `btw/clarify` is |
| `session/changes` | [Changed files](/docs/acp/sessions/#changed-files-experimental): `_caudra/session/changes` and `_caudra/session/changes/diff` |
| `diff` | `_caudra/diff` for [changed files](/docs/acp/sessions/#changed-files-experimental) |
| `mcp/resources` | [MCP resources](/docs/acp/sessions/#mcp-resources-experimental): `_caudra/mcp/resources` and `_caudra/mcp/resource/read` |
| `changeRequestCompose` | [Change request text](/docs/acp/sessions/#change-request-text-experimental): `_caudra/changeRequest/compose` |
| `hooks`, `goal`, `autopilot` | The corresponding [native control](/docs/acp/session-controls/#native-session-controls-experimental) method |
| `goal/state` | `_meta.caudra.goalState` and `_caudra/goal/state`, for [goal and autopilot state](/docs/acp/session-controls/#goal-and-autopilot-state) (structured clients only) |
| `session/notices` | `notice` events, as [Session notices](/docs/acp/session-controls/#session-notices) describes. Structured clients only |
| `session/revert`, `session/unrevert` | Conversation and file restore controls |
| `session/revertAt` | `at` on `_caudra/session/revert` and `_caudra/session/fork`, `_meta.caudra.pendingRevert`, and `_caudra/session/revertPending`, as [Revert at an anchor](/docs/acp/session-controls/#revert-at-an-anchor) describes. Structured clients only |
| `session/liveSwitch`, `session/retryNow` | Change the active conversation's model or thinking, wake its retry delay, or send a slow request again |
| `session/compact` | `/compact` in this session |
| `session/cancel` | Cancel by run ID with `_caudra/session/cancel` |

## Refused calls

A call that the [limits of a space](/docs/spaces/limits/) refuse carries a `refusal`, which says what was refused and by whom. Read it instead of the error text, for example to offer a button that allows the tool. [Errors](/docs/acp/#errors) describes its fields.

| Refused call | Where its `refusal` is |
| --- | --- |
| Tool call, or an entry of a `batch` | `output.Plain.state.refusal`. Ignore it when `output.Plain` has a `lua_provenance`, because a plugin wrote that `state`. |
| Call inside `code` | `refusal` of the call in `output.Code.calls` |
| Call in a [deferred output](#bounded-output-pages) | `refusals` beside its `handle` |

## Bounded output pages

Structured clients use `_caudra/tool/output` to reconstruct a deferred JSON value one page at a time.

Above 256 KiB, an output or preview becomes `{"deferred":true,"bytes":524288,"handle":"opaque-snapshot-id"}`. `bytes` measures UTF-8 JSON before framing.

A deferred output of `batch` or `code` can also carry the lists `renders` and `refusals`, so that a client can show both without reading the pages. An entry of `renders` is `{path, output}`, where `output` is a page or a picture from the [render module](/docs/serve/previews/#the-render-module). An entry of `refusals` is `{path, refusal}`. `path` lists the positions that lead to the call, counted from 0 and outermost first, such as `[2, 0]` for the first call of the `code` run that is the third entry of a `batch`.

Request one snapshot by handle:

```json
{
  "sessionId": "session-id",
  "toolCallId": "call-id",
  "handle": "opaque-snapshot-id",
  "offset": 0,
  "limit": 65536
}
```

The result is `{handle, bytes, offset, nextOffset, text}`.

- Use zero-based UTF-8 byte offsets and a `limit` of 4 to 65536 bytes. Pages end on character boundaries.
- Append `text` until `nextOffset` is `null`, then parse the combined JSON.
- Live snapshots share a per-session limit of 64 entries and 64 MiB. Saved results remain readable after reload. For `invalid_params` on an expired preview or changed handle, reload the call for its current result and handle.

## Additional events

Only opted-in connections receive `_caudra/event` with `{sessionId, runId, eventId?, event}`. Events describe live activity. Saved decisions and [session notices](/docs/acp/session-controls/#session-notices) replay on load. Running shells supply their latest output on attachment.

- For events above 256 KiB, use [output pages](#bounded-output-pages) with `eventId` as `toolCallId`.
- Subagent status and background task notifications still require the [child-work capability](/docs/acp/subagents/).

| Event | Shape of `event` |
| --- | --- |
| [Shell output](#shell-output) | `{type: "shellOutput", toolCallId, tail, bytes, lines?}` |
| Background shell output | `{type: "taskOutput", taskId, invocationId, toolCallId, subagentId?, state, tail, bytes, lines}` with `runId: null` |
| Tool annotation and shell ETA changes | `{type: "tool_annotation", id, annotation}`. An empty annotation clears it. |
| [Decision activity](#decision-activity) | `{type: "decision", feature, label, mode, outcome, summary, details, anchor, screening?, chip, tone}` |
| Decision wait or settlement | `{type: "decision_pending" \| "decision_settled", feature, label, anchor, cause?, details?, phase?, chip?, tone?}` |
| Turn usage | `{type: "turnUsage", usage, costUsd, model, provider}` for each completed model response. The existing prompt response still reports the whole prompted turn. |
| Side-call usage | `{type: "model_usage", usage, cost, billing, provider, model, purpose, account?}`. |
| Thinking duration | `{type: "thinkingDuration", messageId, durationMs}` when a live thinking segment ends. |
| Compaction | `{type: "compacting"}` at start and `{type: "compaction_done"}` after the history changes. Standard ACP compaction updates still require `session.compaction`. |
| Queue consumption | `{type: "queue_item_consumed", id, text}`, `{type: "queue_batch_consumed", items}`, or `{type: "queue_drained"}`. |
| Task guidance | `{type: "task_guidance_queued", task_id, id, text, interrupt, superseded}`. |
| Task transcript saved | `{type: "task_transcript_saved", taskId, invocationId, messages}` at most once per second per running task invocation, plus the final save before `_caudra/subagent/finished`. `messages` counts saved messages. `runId` is `null`. |
| Batch progress | `{type: "batch_progress", id, index, entry}`. The entry replaces one child. |
| Code progress | `{type: "code_progress", id, index, call}`. The call replaces one child. |
| Pending tool call | `{type: "tool_pending", id, name}` before its arguments or result are available. |
| Goal | `type` is `goal_evaluating`, `goal_evaluation`, `goal_finished`, `goal_deferred`, `goal_loop_cap`, `goal_stalled`, `goal_waiting`, `goal_turn_limit`, `goal_skipped`, `goal_evaluation_failed`, or `goal_cleared_after_error`. Fields carry the evaluation, verdict, reason, usage, retry delay, or limit that changed. |
| Autopilot | `{type: "autopilot", event, ...details}`. `event` is `engaged`, `deciding`, `decided`, `stood_down`, `settled`, `retrying`, `implement_plan`, `caveat`, or `ended`. |
| Hook completion | `{type: "hook_fired", ...firing, absorbed?}` includes `fire_id`, `hook`, `trigger`, `status`, `reason`, and `error` as applicable. `absorbed` identifies the earlier skipped `fire_id` it replaces. |
| Hook notice | `{type: "hook_notice", hook, fire_id, text}` reports `notify()`, refused arming, or a stop pending approval. `fire_id` is `null` outside a firing. Both hook events come from ACP-started sessions with `runId: null`. |
| Live settings | `{type: "settings_changed", model, thinking?}` or `{type: "model_rerouted", ...reroute}`. |
| Retry and nudge | `{type: "retry", attempt, message, delay_ms}` or `{type: "nudge", attempt, limit}`. |
| Automatic input | `{type: "injected", text, task_event?, peer_event?, automation_event?, autopilot_event?}`. |
| Missing change record | `{type: "unrecorded", gap, notice}`. File revert cannot undo the call named by `gap`. |
| Learning and memory | `{type: "learned", ...notice}`, `{type: "learner_activity", ...activity}`, or `{type: "memory_changed"}`. |
| Prompt progress | `{type: "prompt_progress", processed, total, cache}`. When a request whose last progress was below `total` stops prefilling, because its answer starts or it restarts, fails, or is cancelled, one event with all three at `0` follows, and no later progress comes for that request. A request that reached `total` sends no reset. Subagent progress appears only in its child session. |
| Request wait | `{type: "request_wait", wait}`. `wait` is `{provider, model, accepted, elapsed_ms, slow_after_ms}` while a request has no output. It is sent when the request goes out, with `accepted: true` when the provider responds, and once more when the wait reaches `slow_after_ms`. `null` means output started or the request ended. A client that attaches during the wait receives the current state. |
| Credentials restored | `{type: "auth_restored"}`. |

### Shell output

Structured clients receive running shell text through `shellOutput` without duplicate `tool_call_update` text. Standard clients and subagent calls shown in ACP subagent sessions or the parent transcript keep those updates. All clients get the same completion update.

| Field | Display rule |
| --- | --- |
| `tail` | Replace displayed text with up to the last 300 lines and 64 KiB. Caudra strips terminal escapes, even incomplete ones. At the byte limit, display starts at the first whole line or mid-line if the final line alone exceeds it. |
| `bytes`, `lines` | Count accumulated text within the retained 64 KiB for `shellOutput`. Subtract displayed lines from `lines` for the omitted count. |
| `toolCallId` | Identifies the starting call in the session or, for `taskOutput` with `subagentId`, in that subagent's conversation. |

- On attachment, expect the latest `shellOutput` after run updates or the latest `taskOutput` for a background command. Up to 64 running shells retain output, including background commands. The least recent to print loses its output first.
- Commission observers see output from calls running during that commission.
- `taskOutput` reports changes up to four times per second per command with the same tail and count fields. Subagent commands require [subagent sessions with structured calls](/docs/acp/subagents/).

### Decision activity

Use `_meta.caudra.showDecisions` on new, load, resume, or fork responses for the session's opening `ui.show_decisions` value.

- `label` names the feature's configuration key. `chip` is TUI text without `◆` or trailing `…`.
- `tone` is `shadow`, `acted`, or `loud` for a decision, `pending` while waiting, and `quiet` for a settled chip. A settlement without `chip` removes the wait.
- Load replays each saved decision immediately after its row update with `runId` set to `null`.
