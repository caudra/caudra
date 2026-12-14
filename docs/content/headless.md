---
title: "Headless Mode"
description: "--print for scripts and CI. Drop-in Claude Code compatible."
---

Run Caudra non-interactively in scripts, CI, and automation with `--print` / `-p`.

```bash
caudra --print --prompt "explain this codebase"
```

Pipe via stdin:

```bash
echo "list all TODO comments" | caudra -p
```

When you use both, Caudra appends the piped text after `--prompt`, so you can attach command output to an instruction. Running `--print` with neither is an error.

## Output Formats

| Format | Description |
|--------|-------------|
| `text` | The final answer only (default) |
| `json` | Single JSON object with metadata |
| `stream-json` | JSONL stream, one event per line |

```bash
caudra --print --output-format json --prompt "fix the tests"
```

JSON output includes `type`, `subtype`, `is_error`, `duration_ms`, `num_turns`, `result`, `stop_reason`, `session_id`, `total_cost_usd`, `subscription_cost_usd`, and `usage`. `result` holds the final answer as `text` prints it, without text the model wrote before its last tool call or a compaction summary.

Caudra exits with code 1 when the run ends in an error, such as a provider refusing the request or a goal that was not met. That is every run whose JSON result has `is_error: true`, whatever the output format. A successful run exits with 0.

With `--autopilot`, [autopilot](/docs/autopilot/#headless-and-ci) answers the run's permission prompts, and a prompt it leaves to a human is denied. A `/goal <condition>` prompt becomes the goal autopilot owns. The JSON result then carries an `autopilot` object:

```json
"autopilot":{"ended":true,"end":{"reason":"budget","kind":"continuations"},
             "continuations":100,"decisions":37,"escalations":2}
```

`end` is absent while autopilot is still engaged, and its shapes are listed under [Autopilot events](#autopilot-events). An end for a spent budget or an error makes the run an error, as an impossible goal already does. A stall that autopilot recovered from does not. `--verbose` and `stream-json` also print each autopilot event as the `system` message the SDK sends. Without them, a [caveat](#caveats) still goes to stderr.

`total_cost_usd` is money owed. When a subscription covers the run, its list
price appears in `subscription_cost_usd` instead, and the two are never added
together. See [Token economy](/docs/token-economy/#spend-on-a-subscription).

Add `--verbose` to include full turn-by-turn messages in the output.

## Claude Code Compatibility

Caudra's `--print` is a drop-in replacement for Claude Code:

```bash
# Before
claude "fix the bug" --print --output-format json

# After
caudra --print --output-format json --prompt "fix the bug"
```

The JSON fields, `--output-format` options, and `--verbose` behavior are the same. Scripts that parse Claude Code output work unchanged. The prompt itself moves to `--prompt`, because Caudra reads a bare word as a subcommand.

## Agent messaging {#cross-session-messaging}

Messages travel through a [hub](/docs/messaging/#the-hub), and these sessions take part once their process links to one: those that `caudra serve` and [`caudra node`](/docs/serve/nodes/) run, a one-shot `--print` run, an [SDK stream session](#sdk-stream-mode), and a session that a standalone [`caudra acp`](/docs/acp/) starts.

The last three link to the hub that holds this machine's mail, picked as [The hub](/docs/messaging/#the-hub) describes. That link carries only messages. The hub shows neither the process nor its sessions in the web UI and opens nothing on the link. While the process runs, it dials again after a lost or failed link, so a hub started later picks it up. As it starts, the process waits at most one second for the hub. Without one it runs anyway, and a send fails with `Messaging needs a running hub`.

A session that takes part answers to a [messaging name](/docs/messaging/#messaging-names) that resuming keeps, along with its inbound policy. Messages that arrive during a run join it at a safe boundary. A message to an idle session starts an automatic run that reads it. `--group` is TUI-only, but a session opened with saved [consumer group](/docs/messaging/topics/#consumer-groups) memberships keeps them and takes their work between runs, as a TUI member does. A `--print` run never takes work.

To tell running agents about an event from a script or CI job without starting an agent, use [`caudra message`](/docs/cli/messaging/#caudra-message).

The same [inbound policy, same-user trust assumption, and provider exposure](/docs/permissions/#cross-session-messages) apply as in the TUI.

## SDK / Stream Mode

For tools like Conductor, Windsurf, or custom orchestrators that speak the Claude Code SDK wire protocol, use `--input-format stream-json`:

```bash
caudra --print --input-format stream-json
```

This enters a bidirectional NDJSON loop over stdio instead of the one-shot print path:

```
your orchestrator                     caudra --print --input-format stream-json
        │                                             │
        │  {"type":"user",...}            (stdin)     │
        ├─────────────────────────────────────────────►
        │                                             │
        ◄─────────────────────────────────────────────┤
        │  system / assistant / stream_event / result │
        │  one JSON object per line       (stdout)    │
```

Inbound messages (`user`, `control_request`, `control_response`, `control_cancel_request`) drive the agent. Outbound messages match the Claude Code SDK shape. The SDK path uses the same driver as the TUI and ACP server, so sessions, tools, and tool-call permissions use the same policy. Approve project MCP startup trust through `/mcp` in the TUI before a headless run.

SDK-only flags (`--system-prompt`, `--max-turns`, `--session-id`, `--fork-session`, `--permission-mode`, `--include-partial-messages`, ...) are listed in the [CLI flag matrix](/docs/cli/#flags-by-run-path).

A headless run reads the active [decision endpoint](/docs/providers/#decision-endpoints) when it starts, and keeps it until it exits. A switch made in the TUI or with `caudra decisions use` meanwhile applies to the next run. Auto mode works without an endpoint, and then prompts for every line that needs screening. See [SDK permission modes](/docs/cli/#permission-modes-sdk).

Two caveats:

- One-shot `--print` always starts a **new** session in **build** mode, unlike the TUI, which opens in plan mode unless [`ui.default_mode`](/docs/configuration/#ui) is `build`. Plan mode and session resume need the SDK path (or the TUI). The run saves its session, with its transcript and [retained tool outputs](/docs/sessions/#managed-tool-outputs), when it ends, so it appears in session lists and `caudra --session <ID>` resumes it. Its `session_id` is in the JSON output. With `--ephemeral`, the session is saved in the temporary store and removed when the run exits.
- SDK `--permission-mode plan` writes the same state-dir plan files as the TUI and ACP (`projects/<project-id>/plans/<slug>.md`). A session keeps one plan across mode switches. Remote plans remain client-owned documents addressed by opaque reference. A `--fork-session` fork starts without a plan.

### Quick example

```bash
echo '{"type":"user","message":{"content":"explain this repo"}}' \
  | caudra --print --input-format stream-json --max-turns 3
```

### Background tasks

Persistent stream-JSON sessions support [background tasks and shell jobs](/docs/sessions/#background-tasks). The `init` message advertises `background_jobs`, `background_tasks`, `background_shell`, `job_kinds`, and `task_controls`. `shell_execution.foreground_limit_secs` gives how long a shell command waits before it moves to the background, and is `null` when commands always wait.

One-shot `--print`, including `--output-format stream-json` without stream input, always waits: tasks have no `background` argument, and every shell command waits for termination. See [execution policies](/docs/sessions/#execution-policies) for the foreground limit.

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

Status `kind` distinguishes `agent` from `shell`. Shell entries carry command metadata and have no child transcript. They support inspection and cancellation, but cannot be promoted or resumed with `task`. Child-owned command results return to that exact child invocation rather than starting a main-agent continuation.

New task IDs start with `tsk_` and come from the description. Shell jobs use safe command labels such as `tsk_shell-cargo-test`, falling back to `tsk_shell`. Collisions add numeric suffixes such as `-2`. Pass the returned ID unchanged. Older IDs remain valid. See [task and output IDs](/docs/sessions/#task-and-output-ids).

Task status `result` is now a native JSON outcome object, replacing the JSON-encoded string. Read `result.output` directly, preserving its object, array, scalar, or string type. Do not JSON-decode `result` a second time. This corrects the SDK wire shape without rewriting saved outcomes.

If an outcome exceeds the status limit, `result` is omitted, `result_truncated` is `true`, and `result_preview` contains bounded text. The preview may be incomplete JSON and is not a complete result. The full outcome is retained in the session's output store. When `output_ref` is present, pass its `id` as `output_id` to `tool_output` to read or search that outcome. New output handles identify the producer, such as `out_output-file-grep`, with numeric suffixes for collisions. Older handles remain valid. Model-facing status and terminal notices include retrieval guidance when their result is incomplete. Complete short results do not prompt another fetch.

`reports_truncated` marks shortened or omitted report text. Task lists omit result and report details to limit their size. Request `task_status` for details and the retained output reference.

A parent `result` ends that run. The session's background work continues. Keep stdin open to receive automatic continuation after reports and outcomes arrive. Each parent run emits a `system` message with subtype `turn_start`. Its `run_id`, `automatic`, `task_event_ids`, and [`hook_events`](#hook-runs) also appear under `run` in the matching `result`. The result's `background_active` counts active managed tasks. Permission requests can still arrive from children after the parent result.

A `user` message that is waiting always starts before an automatic run. Caudra starts an automatic run only while no prompt waits, so a report or message that arrives together with a prompt joins the prompt's run.

The `interrupt` control stops the parent and all session tasks, shell jobs, and restarted `code` runs, and it suppresses late automatic continuations. A new user prompt re-enables them. It also [pauses the session's hooks](#pause-and-resume) until the next prompt or `hook_resume`, even on an idle session. `hook_pause` pauses them and lets the run go on. Closing stdin cancels and drains owned work. It does not leave a daemon running. The suppression is saved with the session, so after `--resume <ID>` automatic continuations stay off until the next prompt.

A session reopened with `--resume <ID>` on a turn that a Caudra stop cut off follows `[agent] resume_interrupted`, as the TUI does. Under `auto`, Caudra starts one automatic run that resumes the turn as soon as the session is idle. A prompt that is already waiting runs first and resumes the turn in its own run. A headless session has no one to ask, so `ask` works like `off`, and the next prompt starts a run that is told what was cut off. See [Resuming after a restart](/docs/sessions/#resuming-after-a-restart).

A `set_permission_mode` request does not cancel the running turn. The turn finishes in the mode it started in, and the next run starts in the new mode. On an idle session with no background work running, the switch happens before the response. A switch into plan mode stops nothing at once. Until the session's tasks, shell jobs, and their reports finish, automatic runs stay in the earlier mode. The response can come before the new permission mode applies. A plan-mode prompt waits for that work. The `interrupt` control stops the work, and the waiting prompt then runs. If the work does not stop, each prompt that would have started ends with its own error `result`, even when several would have run as one turn. The switch keeps waiting. Send a prompt again or send an `interrupt` to retry the stop. A session left in plan mode resumes in it with `--resume <ID>`, unless you pass `--yolo` or a `--permission-mode` other than `auto`. The runs that no prompt starts then run in plan mode too: automatic runs, the resumed cut-off turn, goal check-ins, and the runs that deliver task reports. Under `resume_interrupted = "auto"`, the tasks and `code` runs that a Caudra stop cut off restart in the mode in force. Until a switch takes effect, that is the mode the session ran in when it closed. A session that closed before its switch into plan mode took effect keeps the switch pending. Its restarted work runs in build mode, and the switch takes effect once that work finishes and its reports are delivered. A switch out of plan mode leaves work running.

### Goals

A stream-json session can pursue a [completion goal](/docs/commands/#completion-goals), checked by the same evaluator as `/goal` in the TUI. A `/goal` user message reaches the model as plain text, so the client sets and watches the goal through controls. Every stream-json session answers them, and `init` lists them:

```json
{"type":"system","subtype":"init","goal_controls":["goal_set","goal_clear","goal_status","goal_log"],...}
```

#### Goal controls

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

A successful `control_response` carries the reply in `response.response`. Failures use `response.error`. A status reply always carries the session's `continuation_limit`. Unless `status` is `none`, it also carries the goal under the field names of the [`finished` event](#goal-events). `goal` numbers the session's goals from 1, and `set_at_ms` is when the goal was set. For an active goal, `verdict` and `reason` come from the latest evaluation and are `null` before the first.

The queued prompt is the condition with the kickoff instructions `/goal` adds. It runs like a prompt the client sent, with its own `turn_start` and `result`. With `kickoff: false`, nothing starts, and the goal is evaluated when the next run ends.

`continuation_limit` caps the automatic continuations one run may make. It defaults to 16, and a value above 100 is clamped to 100. The limit belongs to the session, so later goals keep it.

`goal_set` refuses a missing or blank `condition`, or one over 4,000 characters, and `error` gives the reason, such as `goal condition is empty`. A refused request changes nothing.

#### Goal events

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

`applied` is `false` when the outcome no longer counts, for example because the goal was replaced while the evaluator ran. An evaluation's `usage` and `cost` total every attempt the check made. `billing` says who pays `cost`, `api` or `subscription`, and `account` names the provider account that served the check. When a retry went to another account, both describe the last attempt. `account` is absent when routing named no account. The `usage`, `cost`, and `subscription_cost` of `finished` total the goal's whole spend, evaluator calls included. As in the `result`, `cost` is money owed and `subscription_cost` the list price a subscription covered.

`seq` numbers every check in the session, across goals, and `goal` numbers the session's goals from 1. When the bound evaluator fails and the check falls back to the chat model, the [log](#goal-log) records the failed attempt with `applied: false`. That attempt sends an event only when it spent tokens, so the `seq` of events can skip numbers the log holds.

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

#### Check-ins and resume

A `deferred` goal waits for session tasks and shell jobs to settle, so keep stdin open. Results that arrive start an automatic run through the usual [continuation lifecycle](#background-tasks), and the goal is evaluated when that run ends. If the work settles with nothing to deliver, Caudra starts an automatic check-in run instead. Its hidden prompt asks the model to review the work and continue, and the goal is evaluated when it ends.

A prompt that arrives first takes the check-in's place. An `interrupt`, a `set_permission_mode` request, or a run that stops before a normal end of turn cancels the check-in. That covers an error, a cancellation, and the turn or output-token limit. In each case the goal stays active and is evaluated when the next run ends.

A `waiting` goal gets the same check-in once `delay_ms` has passed, with stdin still open. Its hidden prompt asks the model to check whether the outside change happened. A prompt or an `interrupt` that arrives first ends the wait. A one-shot `-p` run reports the wait as its result and does not check again. The session saves the wait, so resuming it later continues that wait.

The goal belongs to the session, which saves it after every run and when stdin closes. `--resume <ID>` restores the active goal with its evaluation count, spend, elapsed time, and latest verdict and reason, along with the last finished goal and the continuation limit. `goal_status` reports what came back. A resumed goal waits for the next prompt and is evaluated at the end of that run. A goal that was `waiting` keeps its wait and its count of waits: the check-in comes when the wait is over, or as soon as the session is resumed if it already is. The [goal log](#goal-log) lives in the session's database, so it survives `--resume` too.

#### Goal log

`goal_log` reads the session's goals and their checks from its database. A session that never had a goal replies with empty lists:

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

Both lists run newest first. `goals` holds the session's goals, and `evaluations` its newest `limit` checks older than `before`. With `goal`, both hold that goal's alone. `set_history_len` and `ended_history_len` give the transcript length when the goal was set and when it ended. `cost_usd` and `subscription_cost_usd` total the goal's spend, evaluator calls included. An evaluation's `cost` is what its call came to at list price, whoever pays it, and its `usage` holds the tokens with that price under `cost` when billed to the API key or under `subscription_cost` when a subscription covered it.

`end` is `null` while the goal is active. Otherwise its `end` field says how the goal ended:

| `end` | Meaning |
|-------|---------|
| `met` | The evaluator judged the goal met |
| `impossible` | The evaluator judged the goal impossible |
| `cleared` | The goal was cleared, for example by `goal_clear` |
| `replaced` | A new goal took its place |
| `error` | An unrecoverable error cleared it. `message` says what failed |

An evaluation's `verdict` is the evaluator's raw answer, `met`, `not_met`, or `impossible`, and is `null` when it gave none. `reason` is empty when there is none. `outcome` has the fields of the [event's `outcome`](#goal-events). While more checks remain, `next_before` is the `seq` to pass as `before` for the next page, and otherwise it is `null`.

A session keeps its last 200 goals and 2,000 evaluations. The log is deleted with the session, and a fork starts without one.

### Hooks

A stream-json session runs a [hook](/docs/hooks/) runtime beside the agent. Its hooks act on session events, such as the session going idle or a schedule coming due, and the messages they queue start runs of their own. The client lists, arms, and watches them through controls, and the model reaches the same runtime through the [`hooks` module](/docs/code/#modules) of `code`.

The `init` message says whether the runtime is attached and which controls it answers:

```json
{"type":"system","subtype":"init","hooks":true,
 "hook_controls":["hook_list","hook_arm","hook_disarm","hook_history","hook_pause","hook_resume"],...}
```

When the runtime failed to start, `hooks` is `false`, `hook_controls` is empty, and every hook control answers with the `unavailable` error, even a malformed one. One-shot `--print` attaches no runtime.

#### Arming

Hooks are saved with the session. `--resume <ID>` arms them again, and those with an `armed` event fire it with reason `resume`.

An arming from the client follows the session's [permissions](/docs/hooks/#permissions): YOLO, Auto, or an allow rule for `hook:<name>` settles it, and so does an approval the same registration already holds. Where `/hooks` would show a permission prompt, the client gets none, so anything else answers `refused` with a reason that says what is missing. Plan mode and deny rules refuse it too.

An SDK session reports only the `working` and `idle` statuses and takes no [peer messages](#cross-session-messaging), so a hook with a `needs_input`, `message_received`, `work_finished`, or `commission_finished` event is invalid here. `hook_arm` answers with the `invalid` error and a reason such as `meta.triggers[0]: needs_input is unavailable in SDK sessions`.

#### Hook controls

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

An entry carries the hook's `availability`, whose `kind` is `armed`, `available`, `expired`, `needs_approval` with a `reason`, or `invalid` with a `reason`. Its `armed` field holds the origin of the arming, `sdk` or `manual`, and is `null` while the hook is not armed. A `null` optional argument counts as absent.

A `spec` is the registration in the form the runtime stores: `action` as `{"kind":"prompt","text":...}` or `{"kind":"source","text":...}`, an optional `delivery`, and `meta` with the hook's `name`, `description`, `triggers`, `args`, `limits`, `expires`, and `timezone`.

The answer appears in a `control_response` under `response.response.hook`, as a `kind` / `detail` pair:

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

A control that lacks a required argument, or carries one of another type, is refused before it reaches the runtime. `error` names the control and the argument, as in `hook_arm requires a string name`, and no `hook_error` comes with it.

#### Firings and notices

Firings and notices share the ordered stdout stream with agent messages, and those sent before the session ends are written before Caudra exits. Every firing that has ended arrives once, as a `system` message with subtype `hook_fired` and the firing's fields beside it:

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

`text` is what a handler passed to `notify()`, or why the session refused a goal or an arming. A goal that a handler's `set_goal()` requested while another goal is active gets `a goal is active or already queued; pass replace: true to replace it`, and the run starts with the active goal unchanged. `fire_id` names the firing the notice came from. It is absent when an arming on resume failed or a hook stopped because it [needs approval](/docs/hooks/#permissions).

Caudra keeps up to 1,024 hook updates waiting for stdout and drops the oldest past that, so read missed firings back with `hook_history`.

#### Hook runs

Messages that hooks queue start automatic runs, each with its own `turn_start` and `result`. Such a run can start before the first prompt. It then uses the session's current permission mode, thinking level, and fast mode, and later automatic runs keep those settings until a prompt replaces them. Pending task results join that run.

A queued `user` message runs before any hook message. A message with `delivery: "guide"` joins a run already going, but while a prompt is queued it waits and then joins that prompt's run.

`turn_start`, and `run` in the `result`, list the hook messages a run took as `hook_events`, beside `task_event_ids`:

```json
{"type":"system","subtype":"turn_start","run_id":3,"automatic":true,"task_event_ids":[],
 "hook_events":[{"automation":"deploy-watch","fire_id":"3vQBu5nX2kYmR8tL7eHcWd","seq":0}],...}
```

Each entry names the hook under `automation`, the firing, and the message's `seq` among that firing's actions. The key keeps the name `automation` from before hooks replaced automations, because saved transcripts hold it. `turn_start` lists the messages the run started with. The `result` adds the `guide` messages that joined it, in order and without duplicates.

Hook runs are billed like any other run. The [`[hooks]`](/docs/configuration/#hooks) limits and each hook's own limits apply as in the TUI.

#### Pause and resume

The `interrupt` control pauses every hook of the session, even when the session is idle. `hook_pause` sets the same pause and lets the run and its tasks continue. Running firings end as `cancelled`. Events that were waiting, and those that arrive during the pause, end as `paused` firings with the pause's reason, such as `paused by the SDK client`. Messages already queued wait for delivery. If the hooks are paused already, the pause keeps its first reason and source.

The next `user` message lifts the pause, and so does a `goal_set` kickoff, since both are human input. Human input also resets the turn count that `max_unattended_turns` caps and ends the delivery backoff that follows a failed hook run. `hook_resume` lifts the pause without a prompt and leaves that turn count and the delivery backoff as they are. Once the pause lifts, armed hooks with an `armed` event fire it with reason `unpaused`. Without a pause, `hook_resume` changes nothing.

Both controls answer with `controls`. Its `controls.pause` holds the pause with its `reason`, its `source`, and the time `at` it was set, and is absent once the pause lifts:

```json
{"type":"control_response","response":{"subtype":"success","request_id":"p1",
 "response":{"hook":{"kind":"controls","detail":{"controls":{
   "pause":{"reason":"paused by the SDK client","source":{"kind":"sdk"},"at":1790000000000},
   "turn_window":{"turns":[]},"unattended":{"count":0},"delivery_backoff":{"errors":0,"until":null}},
   "turns_per_hour":6,"max_unattended_turns":3,"blockers":[]}}}}}
```

`unattended.count` is the turn count that `max_unattended_turns` caps. `unattended.hook_goal` holds the condition of the last goal a hook set, until that goal ends. When it ends met, the count goes back to 0. `delivery_backoff.errors` counts the hook runs that ended in error since the last successful run or human input. `delivery_backoff.until` is when the next delivery may start. `turn_window.turns` holds the start times of the hook turns in the rolling hour that `turns_per_hour` caps, and `blockers` lists what keeps the session from settling.

Closing stdin never pauses hooks. Once it closes, no hook run starts. Hooks stop before the rest of the session's work, and firings still running end as `interrupted`. The session is then saved with any pause and its limit counters, and `--resume <ID>` restores both, so a session closed while paused stays paused until the next human input or `hook_resume`.

### Autopilot

With [autopilot](/docs/autopilot/), a stream-json session can hand its permission prompts, plans, and stalls to a delegate model while it works toward a goal. `--autopilot` engages the session Caudra starts with, and the client can engage it later through controls. The `init` message lists the controls and the current state:

```json
{"type":"system","subtype":"init",
 "autopilot_controls":["autopilot_start","autopilot_stop","autopilot_status","autopilot_log"],
 "autopilot":{"status":"none","limits":{"max_continuations":100,"max_cost":null,"max_minutes":null}},...}
```

Both fields are absent while the switch is off.

#### Autopilot controls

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

`status` is `engaged`, `ended`, or `none`. A session that never engaged replies with `status` and `limits` alone. `engagement` numbers the session's engagements from 1, and `retries` counts the provider errors the engagement retried. After an end, `last_end` holds the [end](#autopilot-events). `limits` are the [`[autopilot]`](/docs/configuration/#autopilot) values, which a stream-json session reads once at startup. A limit that is not set is `null`, and so is `max_continuations` when it is `0`.

`goal_set` and `goal_clear` leave autopilot engaged, and the goal they set or clear is no longer autopilot's.

#### Autopilot events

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

A decision's `kind` is `permission`, `question`, `reply`, `plan`, `review`, or `second_opinion`. `agent` names the subagent the decision was for, and is `null` for the main agent. `item` is what the delegate was asked, cut at 2 KiB.

`payload` is what the action carried beside its reason, and is `null` for `allow`, `escalate`, `done`, `implement`, and `agree`:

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

When the delegate allows or denies a permission request, Caudra withdraws it from the client with a `control_cancel_request`, as for any request that something else answered. An escalated request stays with the client. When the delegate approves a plan, the session leaves plan mode and starts the implementation run by itself, with its own `turn_start` and `result`.

The `interrupt` control ends autopilot as stopped by `interrupt`, in addition to its other effects. The session saves the engagement and its decision log with the rest of its state. `--resume <ID>` restores both, engaged, with the budget it has used. When a goal is active, one check-in run starts and counts as a continuation.

Delegate spend counts in the engagement's `cost_usd` and in the run's `result`. Like the rest of a stream-json session's model jobs, it stays out of the lifetime ledger in `/usage`.

#### Caveats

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

A `-p` run prints each caveat to stderr as `autopilot: <message>`, with or without `--verbose`.

#### Autopilot log

`autopilot_log` reads the session's [log](/docs/autopilot/#the-log) from its database, whether autopilot is engaged or not:

```json
{"engagements":[{"engagement":3,"engaged_at_ms":1790000000000,"engaged_history_len":12,
   "goal":"The test suite passes","owns_goal":true,"ended_at_ms":1790002400000,
   "ended_history_len":96,"end":{"reason":"goal_met"},"continuations":12,
   "cost_usd":0.84,"subscription_cost_usd":0.0,"elapsed_ms":2400000,"retries":1}],
 "decisions":[{"seq":41,"at_ms":1790002300000,"kind":"permission","action":"allow",...}],
 "next_before":41}
```

Both lists run newest first. `engagements` holds the session's engagements, and `decisions` its newest `limit` decisions older than `before`. With `engagement`, both hold that engagement's alone. A decision has the fields of a `decided` event. On a decision that stood down, `action` is `null` and `reason` is empty. On one recorded before preview 9, `engagement`, `item`, `payload`, and `outcome` are `null`. While more decisions remain, `next_before` is the `seq` to pass as `before` for the next page, and otherwise it is `null`.

### Decision rows

When a [decision feature](/docs/permissions/auto-mode/#decision-rows-in-the-transcript) changes what happens, would have changed it in `shadow` mode, or falls back because the engine failed, a stream-json session sends a `system` message with subtype `decision`. It carries the same row the transcript shows:

```json
{"type":"system","subtype":"decision",
 "decision":{"feature":"source_code_context","mode":"enforce","outcome":"acted",
  "summary":"moved 3 of 12 rows up",
  "details":["0.97  src/parser.rs:88 report_error  moved 7th to 1st"],
  "anchor":{"tool":"toolu_01"}},
 "parent_tool_use_id":"toolu_00"}
```

`feature` is the name the decision log uses, and `outcome` is `acted`, `shadow`, or `fell_back`. `anchor` is `{"tool": ID}` for a row about a tool call, or `{"history": N}` for a row about a turn, placed before the session's Nth transcript item. `parent_tool_use_id` names the task call of the subagent the row came from, and is absent for the main agent. The model never sees these rows, and the session saves them with the rest of its state.

## Examples

Pipe compiler errors back for a fix:

```bash
cargo build 2>&1 | caudra --print --yolo --prompt "Fix these compiler errors."
```

Generate a changelog from recent commits:

```bash
git log --oneline v1.2.0..HEAD | caudra --print --prompt "Write a user-facing \
  changelog grouped by: Added, Changed, Fixed. Skip chores."
```

Automated PR summaries in CI:

```bash
SUMMARY=$(git diff main..HEAD | caudra --print --prompt "Write a 2-3 sentence \
  summary of this change for a PR description.")
gh pr edit --body "$SUMMARY"
```

Migrate an API across many files:

```bash
grep -rl 'old_api_call' src/ | while read file; do
  caudra -p --yolo --allowed-tools Read,Edit </dev/null \
    --prompt "In $file, migrate old_api_call() to new_api_call(). Keep behavior identical."
done
```

Use `</dev/null` inside a loop fed by a pipe. Otherwise, Caudra reads the remaining loop input as prompt text.

Cost tracking:

```bash
caudra -p --output-format json --prompt "refactor the database layer" | jq '.total_cost_usd'
```
