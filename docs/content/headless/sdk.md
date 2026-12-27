---
title: "SDK stream mode"
description: "Drive Caudra over the Claude Code SDK wire protocol, with background tasks, goals, hooks, and autopilot."
---

SDK stream mode lets a tool that speaks the Claude Code SDK wire protocol, such as Conductor, Windsurf, or a custom orchestrator, drive a Caudra session. Start it with `--input-format stream-json`:

```bash
caudra --print --input-format stream-json
```

Caudra then reads NDJSON from stdin and writes NDJSON to stdout, one JSON object per line, until stdin closes.

| Stream | Message types |
| --- | --- |
| stdin | `user`, `control_request`, `control_response`, `control_cancel_request` |
| stdout | `system`, `assistant`, `user` (tool results), `stream_event`, `result`, `control_request`, `control_response`, `control_cancel_request` |

- Inbound messages drive the agent. Outbound messages match the Claude Code SDK shape.
- Sessions, tools, and tool-call permissions follow the same policy as the TUI and the ACP server.
- Approve project MCP startup trust through `/mcp` in the TUI before a headless run.
- The [CLI flag matrix](/docs/cli/#flags-by-run-path) lists the SDK-only flags, such as `--system-prompt`, `--session-id`, `--fork-session`, `--permission-mode`, and `--include-partial-messages`.
- `--json-schema` holds the final answer of each run to a schema and adds `structured_output` to its `result`. See [Structured answers](/docs/headless/structured/#answers-from-the-full-agent).
- `--effort`, `--thinking`, and `--max-thinking-tokens` set [how much the model thinks](/docs/headless/structured/#effort-and-thinking) and override `always_thinking`. `--max-thinking-tokens 0` turns thinking off. `--effort` and `--thinking` win over it.
- A headless run reads the active [decision endpoint](/docs/providers/#decision-endpoints) when it starts and keeps it until it exits. A switch made in the TUI or with `caudra decisions use` applies to the next run.
- Auto mode works without a decision endpoint, and then prompts for every line that needs screening. See [SDK permission modes](/docs/cli/#permission-modes-sdk).

| Session | Mode and persistence |
| --- | --- |
| One-shot `--print` | Always starts a new session in `build` mode. On exit, the session appears in session lists with its transcript and [retained tool outputs](/docs/sessions/#managed-tool-outputs). Resume with `caudra --session <ID>` using the JSON `session_id`. With `--ephemeral`, Caudra removes the temporary session on exit. |
| TUI, web UI, and app | Opens in plan mode unless [`ui.default_mode`](/docs/configuration/#ui) is `build`. The web UI and the app can pick the other mode before starting. Use the TUI or SDK for plan mode or session resume. |
| SDK `--permission-mode plan` | Like the TUI and ACP, saves plans under `projects/<project-id>/plans/<slug>.md` in the state directory. The plan survives mode switches. Remote plans belong to the client and use opaque references. A `--fork-session` fork starts without a plan. |

## Quick example

This client sends one SDK prompt and limits the run to three turns:

```bash
echo '{"type":"user","message":{"content":"explain this repo"}}' \
  | caudra --print --input-format stream-json --max-turns 3
```

## Background tasks

Persistent stream-JSON sessions support [background tasks and shell jobs](/docs/sessions/background-tasks/). The `init` message advertises what the session supports:

| `init` field | Value |
| --- | --- |
| `background_jobs`, `background_tasks`, `background_shell` | `true` if the session supports background work, otherwise `false` |
| `job_kinds` | `["agent","shell"]`, or empty without background work |
| `task_controls` | The [task control](#task-controls) subtypes, or empty without background work |
| `shell_execution.foreground_limit_secs` | How long a shell command waits before it moves to the background, or `null` when commands always wait. See [execution policies](/docs/sessions/background-tasks/#execution-policies). |

One-shot `--print`, including `--output-format stream-json` without stream input, always waits. Its tasks have no `background` argument, and every shell command waits until it ends.

### Task controls

Task controls use a `control_request` envelope:

```json
{"type":"control_request","request_id":"t1","request":{"subtype":"task_status","task_id":"tsk_implement-active-footer-chips"}}
```

| Subtype | Arguments | Effect |
|---------|-----------|--------|
| `task_list` | None | List session-owned agent and shell jobs |
| `task_status` | `task_id` | Return one task's status |
| `task_cancel` | `task_id` | Cancel one task |
| `task_promote` | `task_id` | Promote an agent task without restarting it |

A successful `control_response` carries the task list or status in `response.response`. Failures use `response.error`.

- Status `kind` is `agent` or `shell`. Shell entries carry command metadata and have no child transcript. You can inspect and cancel them, but `task` cannot promote or resume them.
- A command that a child started returns its result to that child, and starts no main-agent continuation.
- New task IDs start with `tsk_` and come from the description. Shell jobs use command labels such as `tsk_shell-cargo-test`, or `tsk_shell`. Collisions add suffixes such as `-2`. Pass the returned ID unchanged. Older IDs remain valid. See [task and output IDs](/docs/sessions/background-tasks/#task-and-output-ids).

### Task results

Task status `result` is a JSON outcome object. Read `result.output` directly, keeping its object, array, scalar, or string type. Do not JSON-decode `result` a second time. Earlier versions sent `result` as a JSON-encoded string.

- For outcomes over 32 KiB of JSON, `task_status` omits `result`, sets `result_truncated` to `true`, and returns `result_preview` as text. The preview may be incomplete JSON. The session retains the full outcome.
- When `output_ref` is present, pass its `id` as `output_id` to `tool_output` to read or search the full outcome. Output handles name their producer, such as `out_output-file-grep`, with numeric suffixes for collisions. Older handles remain valid.
- Model-facing status and completion notices explain how to fetch incomplete results with an output reference. Complete results need no further fetch.
- `reports_truncated` marks report text shortened or omitted to fit the 16 KiB limit.
- Task lists omit result and report details to limit their size. Request `task_status` for details and the output reference.

### Runs and automatic continuations

A parent `result` ends that run, and the session's background work continues. Keep stdin open to receive the automatic runs that start after reports and outcomes arrive.

- Each parent run emits a `system` message with subtype `turn_start`. Its `run_id`, `automatic`, `task_event_ids`, and [`hook_events`](#hook-runs) also appear under `run` in the matching `result`.
- The result's `background_active` counts active managed tasks.
- Permission requests can still arrive from children after the parent result.
- A waiting `user` message always starts before an automatic run. A report or message that arrives together with a prompt joins the prompt's run.

### Interrupt and close

The `interrupt` control stops the parent and all session tasks, shell jobs, and restarted `code` runs, and turns off late automatic continuations.

- A new user prompt turns automatic continuations back on. The setting is saved with the session, so after `--resume <ID>` they stay off until the next prompt.
- `interrupt` also [pauses the session's hooks](#pause-and-resume) until the next prompt or `hook_resume`, even on an idle session. `hook_pause` pauses them and lets the run go on.
- Closing stdin cancels and drains owned work. It does not leave a daemon running.

### Resume a cut-off turn

A session reopened with `--resume <ID>` on a turn that a Caudra stop cut off follows `[agent] resume_interrupted`, as the TUI does. See [Resuming after a restart](/docs/sessions/#resuming-after-a-restart).

| `resume_interrupted` | Headless behavior |
| --- | --- |
| `auto` | Caudra starts one automatic run that resumes the turn as soon as the session is idle. A prompt that is already waiting runs first and resumes the turn in its own run. |
| `ask` | Works like `off`, because a headless session has no one to ask. |
| `off` | The next prompt starts a run that is told what was cut off. |

### Change the permission mode

A `set_permission_mode` request never cancels the running turn. The turn finishes in the mode it started in, and the next run starts in the new mode. On an idle session with no background work running, the switch happens before the response.

A switch into plan mode stops nothing at once:

- Until the session's tasks, shell jobs, and their reports finish, automatic runs stay in the earlier mode. The response can come before the new mode applies.
- A plan-mode prompt waits for that work. The `interrupt` control stops the work, and the waiting prompt then runs.
- If the work does not stop, each prompt that would have started ends with its own error `result`, even when several would have run as one turn. The switch keeps waiting. Send the prompt again or send an `interrupt` to retry the stop.
- A switch out of plan mode leaves work running.

On resume, the mode carries over:

- A session left in plan mode resumes in it with `--resume <ID>`, unless you pass `--yolo` or a `--permission-mode` other than `auto`. Runs that no prompt starts then run in plan mode too: automatic runs, the resumed cut-off turn, goal check-ins, and the runs that deliver task reports.
- Under `resume_interrupted = "auto"`, the tasks and `code` runs that a Caudra stop cut off restart in the mode in force. Until a switch takes effect, that is the mode the session ran in when it closed.
- A session that closed before its switch into plan mode took effect keeps the switch pending. Its restarted work runs in build mode, and the switch takes effect once that work finishes and its reports are delivered.

## Goals

A stream-json session can pursue a [completion goal](/docs/commands/#completion-goals), checked by the same evaluator as `/goal` in the TUI. A `/goal` user message reaches the model as plain text, so the client sets and watches the goal through controls. Every stream-json session answers them, and `init` lists them:

```json
{"type":"system","subtype":"init","goal_controls":["goal_set","goal_clear","goal_status","goal_log"],...}
```

Caudra checks the goal at the end of a run unless it [defers the check](#check-ins-and-resume). See [goal events](#goal-events) for verdicts, limits, and errors.

### Goal controls

Goal controls use the same `control_request` envelope as task controls, with arguments beside `subtype`:

```json
{"type":"control_request","request_id":"g1",
 "request":{"subtype":"goal_set","condition":"tests pass and cargo clippy is clean","continuation_limit":8}}
```

| Subtype | Arguments | Effect | Reply |
|---------|-----------|--------|-------|
| `goal_set` | `condition`, `continuation_limit` (optional), `kickoff` (optional, default `true`) | Set the goal, replacing the active goal and the last finished one. Unless `kickoff` is `false`, queue the condition as a prompt | The new goal's status |
| `goal_clear` | None | Clear the active goal. A finished goal stays on record | `cleared`: the condition it cleared, or `null` |
| `goal_status` | None | Read the active goal, or the last finished one when none is active | `status`: `active`, `finished`, or `none` |
| `goal_log` | `goal` (optional), `before` (optional), `limit` (optional, default `100`, at most `500`) | Read the session's [log](#goal-log), with goals or without | The log |

A successful `control_response` carries the reply in `response.response`. Failures use `response.error`.

- A status reply always carries the session's `continuation_limit`. Unless `status` is `none`, it also carries the goal under the field names of the [`finished` event](#goal-events).
- `goal` numbers the session's goals from 1, and `set_at_ms` is when the goal was set.
- For an active goal, `verdict` and `reason` come from the latest evaluation and are `null` before the first.
- The queued prompt is the condition with the kickoff instructions `/goal` adds. It runs like a prompt the client sent, with its own `turn_start` and `result`. With `kickoff: false`, nothing starts, and the goal is evaluated when the next run ends.
- `continuation_limit` caps the automatic continuations one run may make. It defaults to 16, and Caudra clamps a value above 100 to 100. The limit belongs to the session, so later goals keep it.
- `goal_set` refuses a missing or blank `condition`, or one over 4,000 characters. `error` gives the reason, such as `goal condition is empty`, and a refused request changes nothing.

### Goal events

Every goal event arrives as a `system` message with subtype `goal`, before the `result` of the run it belongs to. `kind` names the event, and its fields sit beside it:

```json
{"type":"system","subtype":"goal","kind":"evaluation","verdict":"not_met",
 "reason":"two tests still fail","seq":7,"goal":2,"evaluation":2,"applied":true,
 "started_at_ms":1790000000000,"at_ms":1790000004200,"outcome":{"status":"applied"},
 "cost":0.0054,"billing":"api","model":"anthropic/claude-haiku-4-5",...}
```

| `kind` | Fields | When |
|--------|--------|------|
| `evaluating` | `evaluation` | An evaluation starts. `evaluation` numbers it within the goal |
| `evaluation` | `verdict` (`met`, `not_met`, or `impossible`), `reason`, `seq`, `goal`, `evaluation`, `started_at_ms`, `at_ms`, `applied`, `outcome`, `usage`, `cost`, `billing`, `account`, `model` | The evaluator answered |
| `evaluation_failed` | `seq`, `goal`, `evaluation`, `started_at_ms`, `at_ms`, `message`, `applied`, `usage`, `cost`, `billing`, `account`, `model` | The evaluator call failed. The goal stays active |
| `skipped` | `seq`, `goal`, `evaluation`, `probability`, `at_ms` | The decision engine's [goal prescreen](/docs/configuration/#decisions) skipped an evaluation it judged unlikely to pass. `probability` is the estimated chance of a pass |
| `deferred` | `active_background_tasks` | The run ended before session work settled, so evaluation waits. See [Check-ins and resume](#check-ins-and-resume) |
| `finished` | `goal`, `condition`, `set_at_ms`, `verdict`, `reason`, `evaluations`, `duration_ms`, `usage`, `cost`, `subscription_cost` | The goal was met or judged impossible, and cleared itself |
| `loop_cap` | `evaluations`, `continuations`, `limit` | The run used all its automatic continuations. The goal stays active |
| `stalled` | `evaluations`, `turns` | The goal's last `turns` turns in a row made no progress, so the run stopped. The goal stays active |
| `waiting` | `evaluations`, `attempt`, `limit`, `delay_ms` | The goal waits on a change outside the session, so the run stopped. The goal stays active and is checked again after `delay_ms`. See [Check-ins and resume](#check-ins-and-resume) |
| `turn_limit` | `evaluations` | The run reached its turn limit. The goal stays active |
| `cleared_after_error` | `condition`, `message` | An unrecoverable error ended the run and cleared the goal |

The event fields follow these rules:

- `applied` is `false` when the outcome no longer counts, such as when the goal was replaced while the evaluator ran.
- An evaluation's `usage` and `cost` total every attempt the check made. `billing` says who pays `cost`, `api` or `subscription`, and `account` names the provider account that served the check. When a retry went to another account, both describe the last attempt. `account` is absent when routing named no account.
- The `usage`, `cost`, and `subscription_cost` of `finished` total the goal's whole spend, evaluator calls included. As in the `result`, `cost` is money owed and `subscription_cost` the list price a subscription covered.
- `seq` numbers every check in the session, across goals. The `seq` of events can skip numbers that the [log](#goal-log) holds, because a failed attempt before a fallback to the chat model sends an event only when it spent tokens. The log records that attempt with `applied: false`.

`outcome` says what became of the check. Its `status` is one of these:

| `status` | Meaning |
|----------|---------|
| `applied` | The verdict took effect |
| `reconsidered` | The evaluator said `impossible` and a second opinion disagreed, so the goal continued as not met |
| `deferred` | Work or input arrived during the check, so the goal waits for a [check-in](#check-ins-and-resume) |
| `stale` | The goal was cleared or replaced during the check |
| `skipped` | The goal prescreen skipped the check. `pass_probability` holds its estimate |
| `failed` | The evaluator call failed. `message` says why, and `applied` says whether the goal it checked was still active |

Evaluator spend also counts in the run's `result`. Unlike one-shot `--print`, an impossible goal, a failed evaluation, or the continuation cap leaves that `result` a success, so read these outcomes from the goal events.

### Check-ins and resume

A check-in is an automatic run whose hidden prompt asks the model to review its work and continue. The goal is evaluated when the check-in ends. Keep stdin open to receive check-ins.

| Goal state | When the check-in comes |
| --- | --- |
| `deferred` | After session tasks and shell jobs settle with nothing to deliver. Results that arrive start an automatic run through the usual [continuation lifecycle](#background-tasks) instead, and the goal is evaluated when that run ends. |
| `waiting` | Once `delay_ms` has passed. Its hidden prompt asks the model to check whether the outside change happened. |

- A prompt that arrives first takes the check-in's place. A prompt or an `interrupt` that arrives first ends a wait.
- An `interrupt`, a `set_permission_mode` request, or a run that stops before a normal end of turn cancels a `deferred` check-in. That covers an error, a cancellation, and the turn or output-token limit. The goal stays active and is evaluated when the next run ends.
- A one-shot `-p` run reports a wait as its result and does not check again.

The session saves the goal after each run and when stdin closes. `--resume <ID>` restores it:

- The active goal comes back with its evaluation count, spend, elapsed time, and latest verdict and reason, along with the last finished goal and the continuation limit. `goal_status` reports what came back.
- A resumed goal waits for the next prompt and is evaluated at the end of that run.
- A goal that was `waiting` keeps its wait and its count of waits. The check-in comes when the wait is over, or as soon as the session is resumed if the wait is already over.
- The [goal log](#goal-log) survives `--resume` too.

### Goal log

`goal_log` reads the session's goals and their checks. A session that never had a goal replies with empty lists:

```json
{"goals":[{"goal":2,"condition":"tests pass and cargo clippy is clean",
   "set_at_ms":1790000000000,"set_history_len":14,"ended_at_ms":1790000900000,
   "ended_history_len":88,"end":{"end":"met"},"evaluations":3,"elapsed_ms":900000,
   "usage":{...},"cost_usd":0.62,"subscription_cost_usd":0.0}],
 "evaluations":[{"seq":7,"goal":2,"evaluation":3,"started_at_ms":1790000895000,
   "at_ms":1790000899000,"history_len":88,"verdict":"met",
   "reason":"all tests pass and clippy reports no warnings",
   "outcome":{"status":"applied"},"model":"anthropic/claude-haiku-4-5",
   "usage":{...},"cost":0.0049}],
 "next_before":7}
```

| Field | Value |
| --- | --- |
| `goals` | The session's goals, newest first. With the `goal` argument, only that goal. |
| `evaluations` | The newest `limit` checks older than `before`, newest first. With the `goal` argument, only that goal's checks. |
| `set_history_len`, `ended_history_len` | The transcript length when the goal was set and when it ended |
| `cost_usd`, `subscription_cost_usd` | The goal's total spend, evaluator calls included |
| `end` | `null` while the goal is active. Otherwise its `end` field says how the goal ended. |
| `next_before` | While more checks remain, the `seq` to pass as `before` for the next page. Otherwise `null`. |

An evaluation has these fields beyond the event's:

- `cost` is what the call came to at list price, whoever pays it. `usage` holds the tokens with that price under `cost` when billed to the API key, or under `subscription_cost` when a subscription covered it.
- `verdict` is the evaluator's raw answer, `met`, `not_met`, or `impossible`, and is `null` when it gave none. `reason` is empty when there is none.
- `outcome` has the fields of the [event's `outcome`](#goal-events).

| `end` | Meaning |
|-------|---------|
| `met` | The evaluator judged the goal met |
| `impossible` | The evaluator judged the goal impossible |
| `cleared` | The goal was cleared, such as by `goal_clear` |
| `replaced` | A new goal took its place |
| `error` | An unrecoverable error cleared it. `message` says what failed |

A session keeps its last 200 goals and 2,000 evaluations. The log is deleted with the session, and a fork starts without one.

## Hooks

[Hooks](/docs/hooks/) act on session events such as the session going idle or a schedule coming due. Their messages can start runs. The client manages hooks through controls and the model uses the [`hooks` module](/docs/code/#modules) of `code`.

The `init` message says whether the runtime is attached and which controls it answers:

```json
{"type":"system","subtype":"init","hooks":true,
 "hook_controls":["hook_list","hook_arm","hook_disarm","hook_history","hook_pause","hook_resume"],...}
```

When the runtime failed to start, `hooks` is `false`, `hook_controls` is empty, and every hook control answers with the `unavailable` error, even a malformed one. One-shot `--print` attaches no runtime.

### Arming

Hooks are saved with the session. `--resume <ID>` arms them again, and those with an `armed` event fire it with reason `resume`.

An arming from the client follows the session's [permissions](/docs/hooks/#permissions):

- YOLO, Auto, or an allow rule for `hook:<name>` settles it, and so does an approval that the same registration already holds.
- The client gets no permission prompt. Where `/hooks` would show one, the arming answers `refused` with a reason that says what is missing.
- Plan mode and deny rules refuse it too.

SDK hooks see only `working` and `idle` statuses. Even when the session receives [agent messages](/docs/headless/#cross-session-messaging), `hook_arm` rejects `needs_input`, `message_received`, `work_finished`, and `commission_finished` triggers. It returns `invalid` with a reason such as `meta.triggers[0]: needs_input is unavailable in SDK sessions`.

### Hook controls

Hook controls use the same `control_request` envelope as task and goal controls, with arguments beside `subtype`:

```json
{"type":"control_request","request_id":"a1",
 "request":{"subtype":"hook_arm","name":"deploy-watch","args":{"branch":"main"}}}
```

| Subtype | Arguments | Effect | Reply `kind` |
|---------|-----------|--------|--------------|
| `hook_list` | None | List every hook the session registered | `hooks`: one entry per hook |
| `hook_arm` | `name`, `spec` and `args` (optional objects) | Arm the registered hook again, or register `spec` under `name` and arm it. Without `args`, the stored args or the defaults apply. The arming records `sdk` as its origin | `hook`: its entry |
| `hook_disarm` | `name` | Disarm it and drop its queued firings and messages | `hook` |
| `hook_history` | `name`, `fire_id`, `limit` (all optional) | List this session's newest firings, of one hook or all, at most `limit` (default 20, at most 50). With `fire_id`, read that firing with its event, actions, and state patch | `firings`, or `firing` with `fire_id` |
| `hook_pause` | None | [Pause](#pause-and-resume) every hook of the session. The run and its tasks continue | `controls`: the pause and the limit counters |
| `hook_resume` | None | Lift the pause without a prompt | `controls` |

- An entry carries the hook's `availability`, whose `kind` is `armed`, `available`, `expired`, `needs_approval` with a `reason`, or `invalid` with a `reason`.
- An entry's `armed` field holds the origin of the arming, `sdk` or `manual`, and is `null` while the hook is not armed.
- A `null` optional argument counts as absent.
- A `spec` is the registration as the runtime stores it: `action` as `{"kind":"prompt","text":...}` or `{"kind":"source","text":...}`, an optional `delivery`, and `meta` with the hook's `name`, `description`, `triggers`, `args`, `limits`, `expires`, and `timezone`.

The answer appears in a `control_response` under `response.response.hook`, as a `kind` and `detail` pair:

```json
{"type":"control_response","response":{"subtype":"success","request_id":"a1",
 "response":{"hook":{"kind":"hook","detail":{"name":"deploy-watch",
   "availability":{"kind":"armed"},"armed":"sdk","args":{"branch":"main"},...}}}}}
```

A refused request is an `error` response. `error` carries the message and `response.hook_error` the structured cause:

```json
{"type":"control_response","response":{"subtype":"error","request_id":"a2",
 "error":"unknown hook firing \"3vQBu5nX2kYmR8tL7eHcWd\"",
 "response":{"hook_error":{"kind":"unknown_firing","detail":{"fire_id":"3vQBu5nX2kYmR8tL7eHcWd"}}}}}
```

| Error `kind` | `detail` | Cause |
|--------------|----------|-------|
| `unavailable` | None | No runtime serves the session, or it stopped |
| `unknown_hook` | `name` | The session registered no hook of this name, and the request carried no `spec` |
| `invalid` | `name`, `reason` | The hook cannot run here, or its spec does not load |
| `args` | `name`, `reason` | The args do not fit what the hook declares |
| `refused` | `name`, `reason` | The session's mode or permissions refuse the arming |
| `unknown_firing` | `fire_id` | This session has no firing with this id |
| `session_not_saved` | `session_id` | The session has no saved record yet |
| `storage` | The message | The hook store failed |
| `internal` | The message | The runtime failed |

A control that lacks a required argument, or carries one of another type, is refused without a `hook_error`. `error` names the control and the argument, as in `hook_arm requires a string name`.

### Firings and notices

Firings and notices share the ordered stdout stream with agent messages. Those sent before the session ends are written before Caudra exits. Every firing that has ended arrives once, as a `system` message with subtype `hook_fired` and the firing's fields beside it:

```json
{"type":"system","subtype":"hook_fired","fire_id":"3vQBu5nX2kYmR8tL7eHcWd",
 "hook":"deploy-watch","trigger":"schedule","trigger_index":0,"status":"completed",
 "reason":null,"error":null,"queued_at":1790000000000,"started_at":1790000000004,
 "finished_at":1790000000011,"action_count":1,"first_action":"message",...}
```

| Field | Meaning |
|-------|---------|
| `fire_id`, `hook`, `digest` | The firing, its hook, and the digest of the registration that ran |
| `trigger`, `trigger_index` | The event kind and its position in the hook's `on` list |
| `event_key` | The event key, or `null` for an event without a key |
| `status` | `completed`, `skipped`, `failed`, `rate_limited`, `cancelled`, `paused`, `dropped`, or `interrupted` |
| `reason` | The reason for an outcome such as a skip or a pause, or `null` |
| `error` | How it failed or was stopped, with `kind`, `message`, and the handler `line` and `column` when known, or `null` |
| `repeats` | How many firings this report stands for, counting the quiet skips it absorbed |
| `attempts` | How often a limit deferred it |
| `state_outcome` | `committed` when its state change was saved, `conflict` when a newer revision took precedence, or `null` without a change |
| `queued_at`, `deferred_until`, `started_at`, `finished_at` | Unix time in milliseconds. Only `queued_at` is never `null` |
| `action_count`, `first_action` | How many actions it took, and the kind of the first, such as `message` or `notify`, or `null` |
| `absorbed` | Present only when the firing replaced an earlier quiet skip. It names that skip's `fire_id`, whose report no longer stands, and `repeats` counts it |

A `system` message with subtype `hook_notice` carries text for the client to show:

```json
{"type":"system","subtype":"hook_notice","hook":"deploy-watch",
 "fire_id":"3vQBu5nX2kYmR8tL7eHcWd","text":"deploy finished"}
```

- `text` is what a handler passed to `notify()`, or why the session refused a goal or an arming.
- A goal that a handler's `set_goal()` requested while another goal is active gets `a goal is active or already queued; pass replace: true to replace it`. The run starts with the active goal unchanged.
- `fire_id` names the firing the notice came from. It is absent when an arming on resume failed or a hook stopped because it [needs approval](/docs/hooks/#permissions).

Caudra keeps up to 1,024 hook updates waiting for stdout and drops the oldest past that. Read missed firings back with `hook_history`.

### Hook runs

Messages that hooks queue start automatic runs, each with its own `turn_start` and `result`.

- A hook run can start before the first prompt. It then uses the session's current permission mode, thinking level, and fast mode, and later automatic runs keep those settings until a prompt replaces them.
- Pending task results join a hook run.
- A queued `user` message runs before any hook message.
- A message with `delivery: "guide"` joins a run already going. While a prompt is queued, it waits and then joins that prompt's run.
- Hook runs are billed like any other run. The [`[hooks]`](/docs/configuration/#hooks) limits and each hook's own limits apply as in the TUI.

`turn_start`, and `run` in the `result`, list the hook messages a run took as `hook_events`, beside `task_event_ids`:

```json
{"type":"system","subtype":"turn_start","run_id":3,"automatic":true,"task_event_ids":[],
 "hook_events":[{"automation":"deploy-watch","fire_id":"3vQBu5nX2kYmR8tL7eHcWd","seq":0}],...}
```

Each entry names the hook under `automation`, the firing, and the message's `seq` among that firing's actions. `turn_start` lists the messages the run started with. The `result` adds the `guide` messages that joined it, in order and without duplicates.

### Pause and resume

A pause stops the session's hooks from firing until human input or `hook_resume` lifts it.

| Control or input | Effect on the pause |
| --- | --- |
| `interrupt` | Pauses every hook of the session, even when the session is idle |
| `hook_pause` | Sets the same pause and lets the run and its tasks continue |
| The next `user` message, or a `goal_set` kickoff | Lifts the pause. Because both are human input, they also reset the turn count that `max_unattended_turns` caps and end the delivery backoff that follows a failed hook run. |
| `hook_resume` | Lifts the pause without a prompt, and leaves the turn count and the delivery backoff as they are. Without a pause, it changes nothing. |

While the hooks are paused:

- Running firings end as `cancelled`.
- Events that were waiting, and those that arrive during the pause, end as `paused` firings with the pause's reason, such as `paused by the SDK client`.
- Messages already queued wait for delivery.
- A second pause keeps the first one's reason and source.
- Once the pause lifts, armed hooks with an `armed` event fire it with reason `unpaused`.

`hook_pause` and `hook_resume` return a `controls` reply:

```json
{"type":"control_response","response":{"subtype":"success","request_id":"p1",
 "response":{"hook":{"kind":"controls","detail":{"controls":{
   "pause":{"reason":"paused by the SDK client","source":{"kind":"sdk"},"at":1790000000000},
   "turn_window":{"turns":[]},"unattended":{"count":0},"delivery_backoff":{"errors":0,"until":null}},
   "turns_per_hour":6,"max_unattended_turns":3,"blockers":[]}}}}}
```

| Field under `response.response.hook.detail` | Value |
| --- | --- |
| `controls.pause` | The pause with its `reason`, its `source`, and the time `at` it was set. Absent once the pause lifts. |
| `controls.unattended.count` | The turn count that `max_unattended_turns` caps |
| `controls.unattended.hook_goal` | The condition of the last goal a hook set, until that goal ends. Meeting the goal resets the count to 0. |
| `controls.delivery_backoff.errors` | The hook runs that ended in error since the last successful run or human input |
| `controls.delivery_backoff.until` | When the next delivery may start |
| `controls.turn_window.turns` | The start times of the hook turns in the rolling hour that `turns_per_hour` caps |
| `blockers` | What keeps the session from settling |

Closing stdin never pauses hooks, but once it closes, no hook run starts. Hooks stop before the rest of the session's work, and firings still running end as `interrupted`. The session is saved with any pause and its limit counters, and `--resume <ID>` restores both. A session closed while paused stays paused until the next human input or `hook_resume`.

## Autopilot

With [autopilot](/docs/autopilot/), a stream-json session hands its permission prompts, plans, and stalls to a delegate model while it works toward a goal. `--autopilot` engages the session Caudra starts with, and the client can engage it later through controls. The `init` message lists the controls and the current state:

```json
{"type":"system","subtype":"init",
 "autopilot_controls":["autopilot_start","autopilot_stop","autopilot_status","autopilot_log"],
 "autopilot":{"status":"none","limits":{"max_continuations":100,"max_cost":null,"max_minutes":null}},...}
```

Both fields are absent when autopilot is unavailable. An available session that has never engaged reports `status: "none"`.

### Autopilot controls

Send a `control_request` with an `autopilot` control subtype to manage the session's engagement.

| Subtype | Arguments | Effect |
|---------|-----------|--------|
| `autopilot_start` | `goal` (optional), `kickoff` (optional, default `true`) | Engage with a fresh budget. An engaged session keeps its engagement and budget. With `goal`, set it as `goal_set` does, and autopilot owns it. Unless `kickoff` is `false`, queue the goal as a prompt |
| `autopilot_stop` | None | Disengage. The end reads as stopped by `sdk` |
| `autopilot_status` | None | Read the engagement |
| `autopilot_log` | `engagement` (optional), `before` (optional), `limit` (optional, default `100`, at most `500`) | Read the session's [log](#autopilot-log), engaged or not |

The first three reply with the engagement in `response.response`:

```json
{"status":"engaged","engaged":true,"engagement":3,"owns_goal":true,
 "engaged_at_ms":1790000000000,"continuations":12,"cost_usd":0.84,
 "subscription_cost_usd":0.0,"elapsed_ms":540000,"retries":0,
 "limits":{"max_continuations":100,"max_cost":null,"max_minutes":null}}
```

- `status` is `engaged`, `ended`, or `none`. A session that never engaged replies with `status` and `limits` alone.
- `engagement` numbers the session's engagements from 1, and `retries` counts the provider errors the engagement retried.
- After an end, `last_end` holds the [end](#autopilot-events).
- `limits` are the [`[autopilot]`](/docs/configuration/#autopilot) values, which a stream-json session reads once at startup. A limit that is not set is `null`, and so is `max_continuations` when it is `0`.
- `goal_set` and `goal_clear` leave autopilot engaged, and the goal they set or clear is no longer autopilot's.

### Autopilot events

Every autopilot event arrives as a `system` message with subtype `autopilot`. `kind` names the event:

```json
{"type":"system","subtype":"autopilot","kind":"decided",
 "decision":{"seq":4,"at_ms":1790000000000,"kind":"permission","action":"allow",
  "subject":"shell: cargo test","reason":"the goal needs the tests run",
  "agent":null,"tool_use_id":"toolu_01","history_len":38,
  "model":"anthropic/claude-opus-4-6","usage":{...},"cost":0.0031,
  "engagement":3,"item":"shell wants to run `cargo test` ...","payload":null,
  "outcome":{"status":"applied"}}}
```

| `kind` | Fields | When |
|--------|--------|------|
| `engaged` | `engagement`, `goal` | Autopilot engaged. `goal` is `null` without one |
| `deciding` | `decision` with `seq`, `kind`, and `subject` | The delegate started a decision |
| `decided` | `decision` | The delegate decided. An escalation is a decision whose `action` is `escalate` |
| `stood_down` | `decision` with `seq`, `at_ms`, `kind`, `subject`, `item`, `agent`, `tool_use_id`, `history_len`, `engagement`, and `outcome` | A decision ended before the delegate answered |
| `settled` | `seq`, `outcome` | Something followed a decision, such as a human answer after an escalation |
| `retrying` | `attempt`, `limit`, `delay_ms`, `error` | A provider error ended the run, and the run starts again after `delay_ms` |
| `ended` | `end`, `engagement`, `continuations`, `cost_usd`, `subscription_cost_usd`, `elapsed_ms`, `retries` | Autopilot ended, with what the engagement spent |
| `caveat` | `engagement`, `caveat`, `message` | After `engaged`, once for each thing the engagement runs without. See [caveats](#caveats) |

A decision has these fields:

- `kind` is `permission`, `question`, `reply`, `plan`, `review`, or `second_opinion`.
- `agent` names the subagent the decision was for, and is `null` for the main agent.
- `item` is what the delegate was asked, cut at 2 KiB.
- `payload` is what the action carried beside its reason, and is `null` for `allow`, `escalate`, `done`, `implement`, and `agree`.

| `payload.kind` | `payload.value` | Actions |
|----------------|-----------------|---------|
| `guidance` | Text | `deny`, `continue` |
| `text` | Text | `reply` |
| `feedback` | Text | `revise` |
| `answers` | One list of labels per question | `answer` |

`outcome` records the result of the decision and is `null` while that result is pending. Its `status` is one of these:

| `status` | Meaning |
|----------|---------|
| `applied` | The action took effect |
| `human_first` | A human answered first, so the decision went unused. `answer` says how |
| `taken_over` | A human took the card while the delegate decided |
| `superseded` | A reload or a rule settled the request first |
| `cancelled` | The run stopped before anyone answered |
| `answered` | The decision was left to a human, who then answered. `answer` says how |
| `denied_unattended` | The decision was left to a human, and with no one present the request was denied |

An end has a `reason`:

| `reason` | More fields |
|----------|-------------|
| `stopped` | `by`: `command`, `interrupt`, `question_cancel`, or `sdk` |
| `goal_met` | None |
| `goal_impossible` | None |
| `budget` | `kind`: `continuations`, `cost`, or `time` |
| `error` | `message` |

What the client sees as autopilot acts:

- When the delegate allows or denies a permission request, Caudra withdraws the request from the client with a `control_cancel_request`, as for any request that something else answered. An escalated request stays with the client.
- When the delegate approves a plan, the session leaves plan mode and starts the implementation run by itself, with its own `turn_start` and `result`.
- The `interrupt` control ends autopilot as stopped by `interrupt`, besides its other effects.
- The session saves the engagement and its decision log. `--resume <ID>` restores both, engaged, with the budget it has used. When a goal is active, one check-in run starts and counts as a continuation.
- Delegate spend counts in the engagement's `cost_usd` and in the run's `result`. Like the rest of a stream-json session's model jobs, it stays out of the lifetime ledger in `/usage`.

### Caveats

A `caveat` event follows `engaged` when autopilot runs without something it relies on. It changes nothing about the engagement, and the log does not keep it. `message` is the text the terminal UI shows, and `caveat.kind` is one of these:

| `caveat.kind` | More fields | Meaning |
|---------------|-------------|---------|
| `no_decision_endpoint` | None | No [decision endpoint](/docs/providers/#decision-endpoints) is active, so nothing screens content |
| `content_screening_off` | None | An endpoint is active, and `content_screening` is `off` |
| `delegate_unavailable` | `model`, `reason` | The model bound to the Autopilot job cannot be used, so the delegate leaves every item to a human |

```json
{"type":"system","subtype":"autopilot","kind":"caveat","engagement":3,
 "caveat":{"kind":"content_screening_off"},
 "message":"Content screening is off, so autopilot may approve calls ..."}
```

A one-shot `-p` run prints `autopilot: <message>` to stderr without `--verbose` or `stream-json`. See [headless output formats](/docs/headless/#autopilot-in-headless-runs).

### Autopilot log

`autopilot_log` reads the session's [log](/docs/autopilot/#the-log), whether autopilot is engaged or not:

```json
{"engagements":[{"engagement":3,"engaged_at_ms":1790000000000,"engaged_history_len":12,
   "goal":"The test suite passes","owns_goal":true,"ended_at_ms":1790002400000,
   "ended_history_len":96,"end":{"reason":"goal_met"},"continuations":12,
   "cost_usd":0.84,"subscription_cost_usd":0.0,"elapsed_ms":2400000,"retries":1}],
 "decisions":[{"seq":41,"at_ms":1790002300000,"kind":"permission","action":"allow",...}],
 "next_before":41}
```

| Field | Value |
| --- | --- |
| `engagements` | The session's engagements, newest first. With the `engagement` argument, only that engagement. |
| `decisions` | The newest `limit` decisions older than `before`, newest first, with the fields of a `decided` event. With the `engagement` argument, only that engagement's decisions. |
| `next_before` | While more decisions remain, the `seq` to pass as `before` for the next page. Otherwise `null`. |

- On a decision that stood down, `action` is `null` and `reason` is empty.
- On a decision recorded before preview 9, `engagement`, `item`, `payload`, and `outcome` are `null`.

## Decision rows

A stream-json session sends a `system` message with subtype `decision` when a [decision feature](/docs/permissions/auto-mode/#decision-rows-in-the-transcript) changes what happens, would have changed it in `shadow` mode, or falls back because the engine failed. It carries the same row the transcript shows:

```json
{"type":"system","subtype":"decision",
 "decision":{"feature":"source_code_context","mode":"enforce","outcome":"acted",
  "summary":"moved 3 of 12 rows up",
  "details":["0.97  src/parser.rs:88 report_error  moved 7th to 1st"],
  "anchor":{"tool":"toolu_01"}},
 "parent_tool_use_id":"toolu_00"}
```

| Field | Value |
| --- | --- |
| `feature` | The name the decision log uses |
| `outcome` | `acted`, `shadow`, or `fell_back` |
| `anchor` | `{"tool": ID}` for a row about a tool call, or `{"history": N}` for a row about a turn, placed before the session's Nth transcript item |
| `parent_tool_use_id` | The task call of the subagent the row came from. Absent for the main agent. |

The model never sees these rows, and the session saves them with the rest of its state.
