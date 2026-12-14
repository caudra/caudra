---
title: "Background tasks"
description: "Run tasks and shell commands in the background, inspect and control them, and read their reports."
---

In the TUI and [stream-JSON SDK](/docs/headless/sdk/#background-tasks), tasks and shell commands can return an admission receipt while work continues. Admission does not mean success. The session delivers reports and terminal results to the agent that owns the work.

## Execution policies

Tasks wait for their final result by default. The model passes `background: true` for independent work, and you can promote a running task with `/tasks background`. A `batch` still waits for tasks that wait, so each task that should return early needs its own `background: true`.

A shell command waits for up to 10 minutes. A command still running then moves to the background as a shell job. Caudra does not restart or stop it. The call returns a receipt with the output so far, filtered like a final result, and the result arrives like any other background result. The command keeps its `timeoutSec` deadline, so `timeoutSec` only says how long the command may run. The model passes `background: true` to start a server, a watcher, or a long build in the background at once. Change the wait with:

```toml
[agent]
shell_foreground_limit_secs = 600
```

One Caudra process runs at most 32 foreground shell commands at once, across all sessions and their subagents. A command past the limit waits, and its card reads `waiting for a shell slot (N running)` until a slot frees. Its `timeoutSec` deadline counts from when it starts, not from when it queued. Background commands do not count, and a foreground command stops counting once it moves to the background. Change the limit with `agent.shell_max_concurrent`.

A moved command keeps its row in `/shells`, and `/tasks cancel <task_id>` stops it. Every 30 minutes a background shell runs, the agent waiting on it is asked whether the command [still deserves the wait](/docs/context/#long-running-background-shells).

One-shot `--print` always waits. Its tasks and shell commands have no `background` argument, and every shell command waits until it ends, with no limit. Use the TUI, [ACP](/docs/acp/subagents/), or the persistent stream-JSON SDK for background work.

## Results and continuation

The parent can keep working on a separate scope. When nothing independent remains, it gives a normal final answer explaining what is still pending. Background reports and final outcomes then start another parent run automatically at a safe boundary, even after that answer. The parent checks them against the latest instructions, verifies claims, and continues the original work without asking whether to continue. This works while the session stays open and automatic continuation has not been stopped. There is no need to poll, sleep, or repeat the delegated work.

A finished task keeps its result while the session database is busy, for example when many sessions write at once. Caudra retries the save with a growing delay of up to 30 seconds and delivers the result once, after a save succeeds. The footer shows a retry notice until then. Other save errors still stop background work. A result that an earlier release lost to a busy database is recovered when the session is reopened. See [Resuming after a restart](/docs/sessions/#resuming-after-a-restart).

The main agent also receives bounded [background-work reminders](/docs/context/#background-work-awareness) when state changes and after compaction. Periodic refresh during ongoing work is opt-in through `agent.background_reminder_turns`, which defaults to `0` (disabled). These reminders do not start idle turns. The reminder about a [long-running background shell](/docs/context/#long-running-background-shells) does, like a result.

The footer keeps a differently styled spinner and a `waiting for background work` message while background work or result delivery will wake the main agent. A crowded footer shortens the message to `waiting`. It does not mean a model request is running. Queued next messages and goal checks wait until that work settles and the main agent processes its results. See [Queue and Steering](/docs/queue/) for guide and replace behavior.

## Inspect and control tasks

Open `/tasks` or press `Ctrl+X a` to inspect transcripts and steer running children. These commands act locally without sending a model prompt or adding transcript messages:

| Command | Effect |
|---------|--------|
| `/tasks`, `/tasks list` | Open or refresh the task picker |
| `/tasks status <id>` | Open the picker with that task selected and its details visible |
| `/tasks background <id>` | Promote an agent task without restarting it |
| `/tasks cancel <id>` | Cancel that invocation, showing cancelling until it settles |
| `/shells` | Open the shell modal to inspect or stop shell commands |

The task picker lists subagents. Press Enter or click an agent task to open its chat. The picker shows `bg` at the right of background rows, including finished tasks. Task results and reports render as Markdown and structured values as JSON. See [task navigation](/docs/commands/#tasks) for filtering and keyboard controls.

The shell modal lists `shell` calls from the main agent and its subagents, in the foreground or the background. Output appears as literal text. `Ctrl+K` stops only the selected command, and its owner continues with a cancelled result that ends with the output so far, filtered like a final result. `/tasks status <id>` with a shell ID opens this modal. The footer shows `[tasks · N]` for running agents and `[shell · N]` for running commands, and each chip disappears at zero. See [shell commands](/docs/commands/#shell-commands) for navigation and controls.

The model can inspect and cancel jobs through [`task_control`](/docs/tools/#task_control). Task `auto` also permits promotion of agent tasks. All actions except `list` require `task_id`. A later `task` call can continue a settled agent task from its saved history, but cannot resume an active or cancelling invocation. Shell jobs cannot be resumed or promoted. Run a new shell call when another command is needed.

The main agent can send a running agent task a message with `task_control` `guide`, for changed requirements or a reply to a [child report](#child-reports). The task reads it at its next step. Until then it waits in that task chat's queue beside your own guidance. With `interrupt: true` the message replaces the current turn, as `Ctrl+X x` does in a task chat. The turn, its tool calls, and its jobs stop, and the task runs its next turn on the same history with the message. The tool result only confirms that the message is queued. If the task settles before it reads the message, its result lists it under `undelivered_guidance`, and the agent can continue the task to deliver it. Only the main agent can send guidance, and only in a session that runs background tasks.

Settled tasks and background shell jobs are archived with the session once delivery is complete. Finished history does not consume live admission capacity. In either modal, `Ctrl+O` loads older archived entries and `Ctrl+R` returns to recent history. Details and task transcripts load on demand. Old IDs, results, and continuation history remain available until the session is deleted or removed by retention. The model can page history with the `next` cursor returned by `task_control list`, passing it as `before` on the next call.

Shell results keep Workcell's output bounds and filtering. A truncated result can include a `tool_output` reference for the retained output, which is not an unlimited process log. Saved references remain usable after history reloads and forks.

## Deferred questions

In the TUI, the main agent can ask a [`question`](/docs/tools/#question) with `background: true` when it does not need the answer for its next steps. The call returns a question ID at once and the agent keeps working. The form docks right away. Your answer reaches the agent the same way a background task result does: between tool rounds, or by starting a new run once the agent has ended its turn. When the agent cannot continue without an answer, it ends its turn and says which answer it is waiting for. The oldest open question then docks again, and the pane shows the session as blocked on a question.

A deferred form reads `Deferred question 1 of N`. On it, `Esc` hides every deferred form and keeps your drafts. The footer then shows `[? N]`, the number of unanswered questions. Click the chip or press `Ctrl+X u`, for unanswered, to open the oldest one again. `F4` shows the next open question, and `Ctrl+C` stops the run, which withdraws every deferred question.

A question the agent waits on shows `F4 later` while deferral is available. Press it to answer later and let the agent continue. The agent then gets a question ID instead of an answer, and the form joins the deferred questions with your draft kept. Questions the agent waits on, permission prompts, and sign-in requests go ahead of deferred questions, but never replace a deferred form you have started to answer.

At most 3 deferred questions can be open at a time. `/tasks` lists open questions as `waiting for your answer`, and Enter opens that form. The model can withdraw one with `task_control` `cancel`. Stopping the run withdraws them all, and a question that was open when the session closed is delivered as interrupted. Set `agent.deferred_questions = false` to make every question wait for its answer. Only the main agent can defer a question, and one-shot `--print`, the SDK, and ACP keep their existing question handling.

## Shell history

Foreground `shell` calls are saved with the session, including calls from subagents. Caudra records each command before it starts and again when it settles. If that first record cannot be written, the call fails without running the command. Each session keeps its 200 most recent finished commands, with up to 64 KiB of output each. Longer output keeps the end of each stream. Background shell jobs keep their records with the session's background tasks.

Closing a session cancels its running commands and waits for them to settle. After a crash, a command that was still running shows as `interrupted` on reload, because its outcome is unknown. Restoring history never runs a command again or reconnects to one. Forking a session does not copy its shell history, and deleting a session deletes it.

## Task and output IDs

New task IDs start with `tsk_`, followed by a name from the description. `Implement active footer chips` becomes `tsk_implement-active-footer-chips`. Display descriptions stay unchanged. Names use lowercase ASCII letters, digits, and hyphens. Labels with no usable characters fall back to `task`.

Shell jobs use a safe command label such as `tsk_shell-cargo-test`. Only recognized executable names and fixed subcommands contribute to the label. Arguments, paths, and command output do not. Unknown or complex commands fall back to `shell`.

Stored output handles start with `out_` and identify the producer, such as `out_output-file-grep` or `out_output-cargo-test`. Generic shell output uses `out_output-shell`, and output without a known producer uses `out_output`.

Collisions add `-2`, `-3`, and later numeric suffixes. The name after the `tsk_` or `out_` prefix is at most 64 characters, suffixes included. Shell jobs and their outputs allocate suffixes independently. Always use the returned `task_id` or output reference unchanged rather than reconstructing it from a label.

Existing IDs and output handles remain valid, and so does an ID given without its prefix. Continuations keep the original task ID even when its description changes. Reloading or copying a session preserves its saved output references.

## Child reports

A managed child has `report_to_parent` for an important finding, correction, or blocker. It takes a required `message`, an optional `title`, and an optional `blocked` boolean, which defaults to `false`. Use a short, single-line title of up to 80 characters for the compact card. Calls without a title use the first nonempty message line. Expand the card to read the full report. Reports are one-way. The child does not wait or poll for a parent reply and continues useful independent work after reporting. The parent can still answer with [guidance](#inspect-and-control-tasks), which the child reads at its next step.

When the child cannot proceed without information or authority, `blocked: true` ends that invocation with a non-success outcome. The message should say exactly what is missing. A report does not replace a successful final result or its `output_schema`. Child reports are data, not new authority. Guidance from the parent begins with a fixed marker and wins over the original prompt where the two conflict. It grants no authority beyond the child's mode and permissions.

Subagents can own asynchronous shell jobs, even when their parent task waits synchronously. Results return only to that child invocation. The child waits without polling when its commands are the only remaining work, processes their results, and then finishes. A blocked report, cancellation, or hard limit cancels and drains its commands before the child settles.

## Stop and close

Stopping all session tasks cancels owned work and suppresses automatic continuation, including late reports and completion notices. A new user turn re-enables continuation. See [Stop and replace](/docs/queue/#stop-and-replace) for TUI controls.

When a stop cancels agent tasks the main chat started, the main agent's next turn starts with a "Stopped tasks" reminder that lists them by task ID. Caudra does not restart them. The agent continues one with `task` only if it still needs the result, and you can continue one from its [task chat](/docs/commands/#tasks). The agent reads the list once. Closing the session before the next turn drops it.

Switching TUI tabs leaves the owning session open. Quitting Caudra stops a session's turn, children, and shell commands, marks them interrupted, and then saves and releases the session. A subagent's transcript then ends with `[Interrupted: Caudra shut down]` rather than `[Cancelled by user]`, so the resumed subagent does not take the shutdown for your cancel. Background work belongs to the session, so it stops when Caudra exits rather than running on as a daemon. See [Resuming after a restart](/docs/sessions/#resuming-after-a-restart) for what happens when the session opens again.
