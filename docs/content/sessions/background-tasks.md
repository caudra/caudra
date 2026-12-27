---
title: "Background tasks"
description: "Run tasks and shell commands in the background, inspect and control them, and read their reports."
---

A background task or shell command returns a receipt while work continues. The receipt confirms admission, not success. The session delivers reports and final results to the agent that owns the work.

Background work runs in the TUI, [ACP](/docs/acp/subagents/), and the persistent [stream-JSON SDK](/docs/headless/sdk/#background-tasks).

## Execution policies

Both `task` and `shell` wait by default, but a shell command still running at the foreground limit moves to the background.

```mermaid
stateDiagram-v2
  state "Waiting for a shell slot" as queued
  state "Foreground" as foreground
  state "Background shell job" as background
  [*] --> foreground : foreground slot free
  [*] --> queued : foreground slots full
  queued --> foreground : slot frees
  [*] --> background : start in background
  foreground --> background : foreground limit
  foreground --> [*] : command ends
  background --> [*] : result delivered
```

| Call | Waits by default | Moves to the background when |
| --- | --- | --- |
| `task` | Until its final result | The model passes `background: true` for independent work, you run `/tasks background <id>`, or its [model provider does not answer](#tasks-waiting-for-a-model-provider) |
| `shell` | Up to `agent.shell_foreground_limit_secs` (default 600 seconds, or 10 minutes) | The command reaches that limit, or the model passes `background: true` to start a server, watcher, or long build in the background immediately |
| Either call in one-shot `--print` | Until it ends, with no foreground limit | Never. Neither tool accepts `background` |

- A `batch` still waits for tasks that wait, so each task that should return early needs its own `background: true`.
- A command that moves to the background keeps running without a restart. Its receipt includes the output so far, filtered like the final result.
- `timeoutSec` sets the execution deadline. Moving to the background leaves it unchanged.
- A moved command keeps its row in `/shells`, and `/tasks cancel <task_id>` stops it.
- Every 30 minutes that a background shell runs, Caudra asks the agent waiting on it whether the command [still deserves the wait](/docs/context/#long-running-background-shells).

Change the foreground limit in `[agent]`:

```toml
[agent]
shell_foreground_limit_secs = 600
```

### Tasks waiting for a model provider

A task whose model has no quota left does not hold up the agent that started it:

- **Before it starts.** `task` refuses, and names the model and when its quota resets. The agent can start a task on another model or ask you. The task starts as usual when [another provider or an API key](/docs/accounts/) can take over.
- **While it runs.** Once the quota runs out or requests have failed for two minutes, the task moves to the background. The agent gets one note with the reason and the reset time. It can carry on with other work, or cancel the task and start a new one on another model.

You can still choose `Retry now` or `Switch model` in the task's conversation. In `--print`, the task keeps waiting because background work is not available.

### Foreground shell slots

One Caudra process runs at most 32 foreground shell commands at once, across all sessions and their subagents. Set `agent.shell_max_concurrent` to change the limit.

- A command past the limit waits, and its card reads `waiting for a shell slot (N running)` until a slot frees.
- The `timeoutSec` deadline counts from when the command starts, not from when it queued.
- Background commands do not count. A foreground command stops counting once it moves to the background.

## Results and continuation

Background reports and results wake the parent agent at a safe boundary, even after its final answer.

```mermaid
stateDiagram-v2
  state "Working" as working
  state "Waiting for background work" as waiting
  state "Idle" as idle
  [*] --> working : prompt
  working --> waiting : final answer, work pending
  working --> idle : final answer, nothing pending
  waiting --> working : report or result arrives
  waiting --> idle : stop all work
  idle --> working : new prompt
```

- The parent continues independent work without polling, sleeping, or repeating delegated work. When only background work remains, it gives a final answer that says what is pending.
- On each report or result, the parent checks it against the latest instructions, verifies its claims, and continues the original work without asking whether to continue.
- Continuation works while the session stays open and automatic continuation has not been [stopped](#stop-and-close).

### The waiting footer

The footer shows a differently styled spinner and `waiting for background work` while background work or result delivery will wake the main agent. A crowded footer shortens the message to `waiting`.

- The message does not mean a model request is running.
- Queued next messages and goal checks wait until that work settles and the main agent processes its results. See [Queue and Steering](/docs/queue/) for guide and replace behavior.

### Results while the database is busy

A finished task keeps its result while the session database is busy, for example when many sessions write at once.

- Caudra retries the save and delivers the result once, after a save succeeds.
- The footer shows a retry notice until then.
- Other save errors still stop background work.
- A result that an earlier release lost to a busy database is recovered when the session is reopened. See [Resuming after a restart](/docs/sessions/#resuming-after-a-restart).

### Background-work reminders

The main agent receives bounded [background-work reminders](/docs/context/#background-work-awareness) when background state changes and after compaction.

- Set `agent.background_reminder_turns` for periodic reminders during ongoing work. The default is `0` (off).
- These reminders do not start idle turns. The reminder about a [long-running background shell](/docs/context/#long-running-background-shells) does, like a result.

## Inspect and control tasks

`/tasks` and `/shells` show background work and let you steer it. These commands act locally, without sending a model prompt or adding transcript messages.

| Command | Effect |
|---------|--------|
| `/tasks`, `/tasks list`, `Ctrl+X a` | Open or refresh the task picker |
| `/tasks status <id>` | Open the picker with that task selected and its details visible |
| `/tasks background <id>` | Promote an agent task without restarting it |
| `/tasks cancel <id>` | Cancel that invocation, showing `cancelling` until it settles |
| `/shells` | Open the shell modal to inspect or stop shell commands |

The footer shows `[tasks · N]` for running agents and `[shell · N]` for running commands. Each chip disappears at zero.

### Task picker

The task picker lists subagents. See [task navigation](/docs/commands/#tasks) for filtering and keyboard controls.

- Press `Enter` or click a task to inspect its transcript and steer the agent in its chat.
- `bg` at the right of a row marks background tasks, including finished ones.
- Task results and reports render as Markdown, and structured values as JSON.

### Shell modal

The shell modal lists `shell` calls from the main agent and its subagents, in the foreground or the background. See [shell commands](/docs/commands/#shell-commands) for navigation and controls.

- Output appears as literal text.
- `Ctrl+K` stops only the selected command. Its owner continues with a cancelled result that ends with the output so far, filtered like a final result.
- `/tasks status <id>` with a shell ID opens this modal.

### `task_control` for the model

The model inspects and cancels jobs through [`task_control`](/docs/tools/#task_control). In sessions that support background tasks, the main agent can also use its `background` action to promote a running foreground task.

- Every action except `list` requires `task_id`.
- A later `task` call can continue a settled agent task from its saved history. It cannot resume an active or cancelling invocation.
- Shell jobs cannot be resumed or promoted. The model runs a new `shell` call when it needs another command.

### Guide a running task

The main agent sends a running agent task a message with `task_control` `guide`, for changed requirements or a reply to a [child report](#child-reports). The task reads the message at its next step.

- Until then, the message waits in that task chat's queue beside your own guidance.
- With `interrupt: true`, the message replaces the current turn, as `Ctrl+X x` does in a task chat. The turn, its tool calls, and its jobs stop, and the task runs its next turn on the same history with the message.
- The tool result only confirms that the message is queued.
- If the task settles before it reads the message, its result lists the message under `undelivered_guidance`. The agent can continue the task to deliver it.
- Only the main agent can send guidance, and only in a session that runs background tasks.

### Task history

Caudra archives finished tasks and background shell jobs with the session after delivery. Archived jobs do not count against the limit on active jobs.

- In the task picker or the shell modal, `Ctrl+O` loads older archived entries, and `Ctrl+R` returns to recent history.
- Details and task transcripts load on demand.
- Old IDs, results, and continuation history stay available until the session is deleted or removed by retention.
- The model pages history with the `next` cursor that `task_control list` returns, passed as `before` on the next call.
- Shell results stay filtered and limited in size. A truncated result can include a `tool_output` reference to the retained output, not a full process log. Saved references work after reloads and forks.

## Deferred questions

In the TUI, a deferred [`question`](/docs/tools/#question) lets the main agent keep working while you answer.

```mermaid
stateDiagram-v2
  state "Agent waiting" as waited
  state "Deferred, docked" as docked
  state "Deferred, hidden" as hidden
  [*] --> docked : agent defers
  [*] --> waited : agent needs answer now
  waited --> docked : F4 later when available
  docked --> hidden : Esc
  hidden --> docked : reopen or agent blocks
  docked --> [*] : answered or withdrawn
  hidden --> [*] : withdrawn
  waited --> [*] : answered
```

When the agent can proceed without an answer, it passes `background: true`. The form docks immediately and the agent gets a question ID.

- Your answer reaches the agent the way a background task result does: between tool rounds, or by starting a new run once the agent has ended its turn.
- When the agent cannot continue without an answer, it ends its turn and says which answer it waits for. The oldest open question docks again, and the pane shows the session as blocked on a question.
- At most 3 deferred questions can be open at a time.
- Only the main agent can defer a question. One-shot `--print`, the SDK, and ACP keep their existing question handling.
- Set `agent.deferred_questions = false` to make every question wait for its answer.

### Answer a deferred question

A deferred form reads `Deferred question 1 of N`.

| Key | Effect |
| --- | --- |
| `Esc` | Hides every deferred form and keeps your drafts. The footer then shows `[? N]`, the number of unanswered questions |
| Click `[? N]`, or `Ctrl+X u` | Opens the oldest unanswered question again |
| `F4` | Shows the next open question |
| `F4` when a waiting form shows `F4 later` | Defers the question and keeps your draft. The agent gets a question ID instead of an answer and continues |
| `Ctrl+C` | Stops the run, which withdraws every deferred question |

- `/tasks` lists open questions as `waiting for your answer`. Press `Enter` to open one.
- Questions the agent waits on, permission prompts, and sign-in requests go ahead of deferred questions. They never replace a deferred form you have started to answer.
- The model can withdraw a deferred question with `task_control` `cancel`.
- A question that was open when the session closed is delivered as interrupted.

## Shell history

Caudra saves foreground `shell` calls with the session, including calls from subagents. Background shell jobs keep their records with the session's background tasks.

- If Caudra cannot save the record of a command before it starts, the call fails without running the command.
- Each session keeps its 200 most recent finished commands, with up to 64 KiB of output each. Longer output keeps the end of each stream.
- Closing a session cancels its running commands and waits for them to settle.
- After a crash, a command that was still running shows as `interrupted` on reload, because its outcome is unknown.
- Restoring history never runs a command again or reconnects to one.
- Forking a session does not copy its shell history, and deleting a session deletes it.

## Task and output IDs

Task IDs and output handles are readable names built from what produced them. Always use the returned `task_id` or output reference unchanged rather than rebuilding it from a label.

| ID | Prefix | Name comes from | Example | Fallback name |
| --- | --- | --- | --- | --- |
| Agent task | `tsk_` | The task description | `Implement active footer chips` becomes `tsk_implement-active-footer-chips` | `task` |
| Shell job | `tsk_` | A safe command label | `tsk_shell-cargo-test` | `shell` |
| Stored output | `out_` | The producer | `out_output-file-grep`, `out_output-cargo-test` | `out_output-shell` for generic shell output, `out_output` without a known producer |

- Names use lowercase ASCII letters, digits, and hyphens. A label with no usable characters gets the fallback name. Display descriptions stay unchanged.
- Only recognized executable names and fixed subcommands contribute to a shell label. Arguments, paths, and command output do not, and unknown or complex commands fall back to `shell`.
- Duplicate names get `-2`, `-3`, and so on, without an upper limit. A shell job and its output can have different suffixes. Names after the prefix are at most 64 characters including the suffix, so a long name is cut to fit a longer number.
- Existing IDs and output handles stay valid, and so does an ID given without its prefix.
- Continuations keep the original task ID even when the description changes.
- Reloading or copying a session preserves its saved output references.

## Child reports

A managed child calls `report_to_parent` for an important finding, correction, or blocker. Reports are one-way. The child does not wait or poll for a reply, and it continues useful independent work after reporting.

| Argument | Required | Meaning |
| --- | --- | --- |
| `message` | Yes | The full report. Expand the card to read it |
| `title` | No | A short, single-line title of up to 80 characters for the compact card. Without one, the card uses the first nonempty line of `message` |
| `blocked` | No, defaults to `false` | `true` ends the invocation with a non-success outcome, for a child that cannot proceed without information or authority. The message should say exactly what is missing |

- A report does not replace a successful final result or its `output_schema`.
- Child reports are data, not new authority.
- The parent can answer with [guidance](#guide-a-running-task), which the child reads at its next step. Guidance begins with a fixed marker and wins over the original prompt where the two conflict. It grants no authority beyond the child's mode and permissions.

### Subagent shell jobs

Subagents can own asynchronous shell jobs, even when their parent task waits synchronously.

- Results return only to that child invocation.
- When its commands are the only remaining work, the child waits without polling, processes their results, and then finishes.
- A blocked report, a cancellation, or a hard limit cancels and drains the child's commands before the child settles.

## Stop and close

Stopping all session tasks cancels owned work and suppresses automatic continuation, including late reports and completion notices. A new user turn turns continuation back on. See [Stop and replace](/docs/queue/#stop-and-replace) for the TUI controls.

- If a stop cancels tasks started in the main chat, the main agent sees their IDs in a one-time `Stopped tasks` reminder on its next turn. Closing the session first drops the reminder.
- Caudra does not restart stopped tasks. The agent continues one with `task` only if it still needs the result, and you can continue one from its [task chat](/docs/commands/#tasks).
- Switching TUI tabs leaves the owning session open.
- Quitting Caudra stops a session's turn, children, and shell commands, marks them interrupted, and then saves and releases the session. Background work belongs to the session, so it stops when Caudra exits rather than running on as a daemon.
- A subagent's transcript then ends with `[Interrupted: Caudra shut down]` rather than `[Cancelled by user]`, so the resumed subagent does not take the shutdown for your cancel.

See [Resuming after a restart](/docs/sessions/#resuming-after-a-restart) for what happens when the session opens again.
