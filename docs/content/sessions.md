---
title: "Sessions, forks, and revert"
description: "Fork conversation points and revert chat or file changes."
---

Caudra stores conversation history as parent-linked items. User prompts, assistant text, reasoning, tool calls, and tool results are separate items. A session head selects the active path through those items. Moving the head keeps the abandoned path available for unrevert and later forks.

For remote sessions, transcripts stay on the client and [file change records](#file-revert) stay on the Workcell host. Resume requires the original remote workspace identity and generation. See [Remote session identity and recovery](/docs/remote-workspaces/#cwd-and-resume) before moving an endpoint, replacing a workspace, or recovering an interrupted mutation. Caudra disables the `storage` subcommand when you supply a remote Workcell selector.

Managed sandbox sessions keep their sandbox source. `caudra --session ID` resolves it before it validates the remote workspace, and a paused VM resumes only after you approve it. See [sandbox conversation and VM resume](/docs/sandboxes/#resume-a-conversation-or-vm). Saving or deleting conversation history does not delete the VM or extend its disk-retention deadline.

Resuming a session bound to a managed sandbox needs `experimental.sandboxes`, and one bound to a direct remote workspace needs `experimental.remote_workcell`. The rule covers `--continue`, `--session`, the session picker, the SDK, and ACP. Without the switch, resume fails with an error and never falls back to local execution. The session data stays intact, so the session resumes once the switch is on. See [Experimental features](/docs/configuration/#experimental-features).

A session that ran under [autopilot](/docs/autopilot/#resume) resumes engaged, with the budget it has used, and so does one that [moved](#moving-sessions-to-another-directory) to another directory.

## Active sessions

One Caudra runtime can own a session ID at a time. Opening that session from
another Caudra process fails before the agent starts or executes tools. Sessions
with different IDs can run together, including background tabs in one TUI.

Caudra releases ownership on normal exit, process termination, or a crash. A
running process that has stopped responding still owns its session. You can
still fork an active session, because the child gets a new ID.

On Linux and macOS, with the experimental
[web server](/docs/serve/#take-over-a-session) on, a browser signed in to it
can move a session that a TUI holds to the server. The TUI saves the session,
closes its tab with a notice, and stops the session there. The server then opens
it at once, so `caudra --session <id>`
then reports the session in use. When no browser opens the session within a
minute, the server closes it again, and the TUI can open it. Unsaved workbench
edits, and a sandbox transfer or workspace change under way, keep the session in
the TUI, even when they start while the TUI saves the session. Other programs
that hold a session, such as `caudra acp`, cannot be asked to let go of it.

A session is recorded once it holds something worth keeping, such as a prompt, a
typed draft, or a queued message. Starting Caudra and quitting leaves no session
behind, so the picker and `caudra --continue` skip it.

## Agent messaging {#cross-session-messaging}

While the experimental `agent_messaging` switch is on, sessions and persistent agents on your linked machines can message each other and commission work. Scripts and webhooks can message them too. See [Agent messaging](/docs/messaging/).

## Background tasks

In the TUI and [stream-JSON SDK](/docs/headless/#background-tasks), tasks and shell commands can return an admission receipt while work continues. Admission does not mean success. The session delivers reports and terminal results to the agent that owns the work.

### Execution policies

Tasks wait for their final result by default. The model passes `background: true` for independent work, and you can promote a running task with `/tasks background`. A `batch` still waits for tasks that wait, so each task that should return early needs its own `background: true`.

A shell command waits for up to 10 minutes. A command still running then moves to the background as a shell job. Caudra does not restart or stop it. The call returns a receipt with the output so far, filtered like a final result, and the result arrives like any other background result. The command keeps its `timeoutSec` deadline, so `timeoutSec` only says how long the command may run. The model passes `background: true` to start a server, a watcher, or a long build in the background at once. Change the wait with:

```toml
[agent]
shell_foreground_limit_secs = 600
```

One Caudra process runs at most 32 foreground shell commands at once, across every session, subagent, and workflow. A command past the limit waits, and its card reads `waiting for a shell slot (N running)` until a slot frees. Its `timeoutSec` deadline counts from when it starts, not from when it queued. Background commands do not count, and a foreground command stops counting once it moves to the background. Change the limit with `agent.shell_max_concurrent`.

A moved command keeps its row in `/shells`, and `/tasks cancel <task_id>` stops it. Every 30 minutes a background shell runs, the agent waiting on it is asked whether the command [still deserves the wait](/docs/context/#long-running-background-shells).

One-shot `--print` always waits. Its tasks and shell commands have no `background` argument, and every shell command waits until it ends, with no limit. Use the TUI, [ACP](/docs/acp/#subagents-and-background-tasks), or the persistent stream-JSON SDK for background work.

### Results and continuation

The parent can keep working on a separate scope. When nothing independent remains, it gives a normal final answer explaining what is still pending. Background reports and final outcomes then start another parent run automatically at a safe boundary, even after that answer. The parent checks them against the latest instructions, verifies claims, and continues the original work without asking whether to continue. This works while the session stays open and automatic continuation has not been stopped. There is no need to poll, sleep, or repeat the delegated work.

A finished task keeps its result while the session database is busy, for example when many sessions write at once. Caudra retries the save with a growing delay of up to 30 seconds and delivers the result once, after a save succeeds. The footer shows a retry notice until then. Other save errors still stop background work. A result that an earlier release lost to a busy database is recovered when the session is reopened. See [Resuming after a restart](#resuming-after-a-restart).

The main agent also receives bounded [background-work reminders](/docs/context/#background-work-awareness) when state changes and after compaction. Periodic refresh during ongoing work is opt-in through `agent.background_reminder_turns`, which defaults to `0` (disabled). These reminders do not start idle turns. The reminder about a [long-running background shell](/docs/context/#long-running-background-shells) does, like a result.

The footer keeps a differently styled spinner and a `waiting for background work` message while background work or result delivery will wake the main agent. A crowded footer shortens the message to `waiting`. It does not mean a model request is running. Queued next messages and goal checks wait until that work settles and the main agent processes its results. See [Queue and Steering](/docs/queue/) for guide and replace behavior.

### Inspect and control tasks

Open `/tasks` or press `Ctrl+X a` to inspect transcripts and steer running children. These commands act locally without sending a model prompt or adding transcript messages:

| Command | Effect |
|---------|--------|
| `/tasks`, `/tasks list` | Open or refresh the task picker |
| `/tasks status <id>` | Open the picker with that task selected and its details visible |
| `/tasks background <id>` | Promote an agent task without restarting it |
| `/tasks cancel <id>` | Cancel that invocation, showing cancelling until it settles |
| `/shells` | Open the shell modal to inspect or stop shell commands |

The task picker lists subagents and workflow agents. Press Enter or click an agent task to open its chat. A workflow agent without a transcript opens its run in the workflow inspector. The picker shows `bg` at the right of background rows, including finished tasks. Task results and reports render as Markdown and structured values as JSON. See [task navigation](/docs/commands/#tasks) for filtering and keyboard controls.

The shell modal lists `shell` calls from the main agent, subagents, and workflow agents, in the foreground or the background. Output appears as literal text. `Ctrl+K` stops only the selected command, and its owner continues with a cancelled result that ends with the output so far, filtered like a final result. `/tasks status <id>` with a shell ID opens this modal. The footer shows `[tasks · N]` for running agents and `[shell · N]` for running commands, and each chip disappears at zero. See [shell commands](/docs/commands/#shell-commands) for navigation and controls.

The model can inspect and cancel jobs through [`task_control`](/docs/tools/#task_control). Task `auto` also permits promotion of agent tasks. All actions except `list` require `task_id`. A later `task` call can continue a settled agent task from its saved history, but cannot resume an active or cancelling invocation. Shell jobs cannot be resumed or promoted. Run a new shell call when another command is needed.

The main agent can send a running agent task a message with `task_control` `guide`, for changed requirements or a reply to a [child report](#child-reports). The task reads it at its next step. Until then it waits in that task chat's queue beside your own guidance. With `interrupt: true` the message replaces the current turn, as `Ctrl+X x` does in a task chat. The turn, its tool calls, and its jobs stop, and the task runs its next turn on the same history with the message. The tool result only confirms that the message is queued. If the task settles before it reads the message, its result lists it under `undelivered_guidance`, and the agent can continue the task to deliver it. Only the main agent can send guidance, and only in a session that runs background tasks.

Settled tasks and background shell jobs are archived with the session once delivery is complete. Finished history does not consume live admission capacity. In either modal, `Ctrl+O` loads older archived entries and `Ctrl+R` returns to recent history. Details and task transcripts load on demand. Old IDs, results, and continuation history remain available until the session is deleted or removed by retention. The model can page history with the `next` cursor returned by `task_control list`, passing it as `before` on the next call.

Shell results keep Workcell's output bounds and filtering. A truncated result can include a `tool_output` reference for the retained output, which is not an unlimited process log. Saved references remain usable after history reloads and forks.

### Deferred questions

In the TUI, the main agent can ask a [`question`](/docs/tools/#question) with `background: true` when it does not need the answer for its next steps. The call returns a question ID at once and the agent keeps working. The form docks right away. Your answer reaches the agent the same way a background task result does: between tool rounds, or by starting a new run once the agent has ended its turn. When the agent cannot continue without an answer, it ends its turn and says which answer it is waiting for. The oldest open question then docks again, and the pane shows the session as blocked on a question.

A deferred form reads `Deferred question 1 of N`. On it, `Esc` hides every deferred form and keeps your drafts. The footer then shows `[? N]`, the number of unanswered questions. Click the chip or press `Ctrl+X u`, for unanswered, to open the oldest one again. `F4` shows the next open question, and `Ctrl+C` stops the run, which withdraws every deferred question.

A question the agent waits on shows `F4 later` while deferral is available. Press it to answer later and let the agent continue. The agent then gets a question ID instead of an answer, and the form joins the deferred questions with your draft kept. Questions the agent waits on, permission prompts, and sign-in requests go ahead of deferred questions, but never replace a deferred form you have started to answer.

At most 3 deferred questions can be open at a time. `/tasks` lists open questions as `waiting for your answer`, and Enter opens that form. The model can withdraw one with `task_control` `cancel`. Stopping the run withdraws them all, and a question that was open when the session closed is delivered as interrupted. Set `agent.deferred_questions = false` to make every question wait for its answer. Only the main agent can defer a question, and one-shot `--print`, the SDK, and ACP keep their existing question handling.

### Shell history

Foreground `shell` calls are saved with the session, including calls from subagents and workflow agents. Caudra records each command before it starts and again when it settles. If that first record cannot be written, the call fails without running the command. Each session keeps its 200 most recent finished commands, with up to 64 KiB of output each. Longer output keeps the end of each stream. Background shell jobs keep their records with the session's background tasks.

Closing a session cancels its running commands and waits for them to settle. After a crash, a command that was still running shows as `interrupted` on reload, because its outcome is unknown. Restoring history never runs a command again or reconnects to one. Forking a session does not copy its shell history, and deleting a session deletes it.

### Task and output IDs

New task IDs start with `tsk_`, followed by a name from the description or workflow label. `Implement active footer chips` becomes `tsk_implement-active-footer-chips`. Display descriptions stay unchanged. Names use lowercase ASCII letters, digits, and hyphens. Labels with no usable characters fall back to `task`.

Shell jobs use a safe command label such as `tsk_shell-cargo-test`. Only recognized executable names and fixed subcommands contribute to the label. Arguments, paths, and command output do not. Unknown or complex commands fall back to `shell`.

Stored output handles start with `out_` and identify the producer, such as `out_output-file-grep` or `out_output-cargo-test`. Generic shell output uses `out_output-shell`, and output without a known producer uses `out_output`.

Collisions add `-2`, `-3`, and later numeric suffixes. The name after the `tsk_` or `out_` prefix is at most 64 characters, suffixes included. Shell jobs and their outputs allocate suffixes independently. Always use the returned `task_id` or output reference unchanged rather than reconstructing it from a label.

Existing IDs and output handles remain valid, and so does an ID given without its prefix. Continuations and workflow replay keep the original task ID even when its description changes. Reloading or copying a session preserves its saved output references.

Workflow run IDs use random word-list names like plan files, after a `run_` prefix, such as `run_neat-wanted-cowbird`. Collisions add numeric suffixes within the same 64-character limit. Existing workflow IDs remain valid, and pause, resume, and history keep the original ID.

### Child reports

A managed child has `report_to_parent` for an important finding, correction, or blocker. It takes a required `message`, an optional `title`, and an optional `blocked` boolean, which defaults to `false`. Use a short, single-line title of up to 80 characters for the compact card. Calls without a title use the first nonempty message line. Expand the card to read the full report. Reports are one-way. The child does not wait or poll for a parent reply and continues useful independent work after reporting. The parent can still answer with [guidance](#inspect-and-control-tasks), which the child reads at its next step.

When the child cannot proceed without information or authority, `blocked: true` ends that invocation with a non-success outcome. The message should say exactly what is missing. A report does not replace a successful final result or its `output_schema`. Child reports are data, not new authority. Guidance from the parent begins with a fixed marker and wins over the original prompt where the two conflict. It grants no authority beyond the child's mode and permissions.

Subagents and workflow agents can own asynchronous shell jobs, even when their parent task waits synchronously. Results return only to that child invocation. The child waits without polling when its commands are the only remaining work, processes their results, and then finishes. A blocked report, cancellation, or hard limit cancels and drains its commands before the child settles. Workflow scripts still receive one final agent result.

### Stop and close

Stopping all session tasks and workflows cancels owned work and suppresses automatic continuation, including late reports and completion notices. A new user turn re-enables continuation. See [Stop and replace](/docs/queue/#stop-and-replace) for TUI controls.

When a stop cancels agent tasks the main chat started, the main agent's next turn starts with a "Stopped tasks" reminder that lists them by task ID. Caudra does not restart them. The agent continues one with `task` only if it still needs the result, and you can continue one from its [task chat](/docs/commands/#tasks). The agent reads the list once. Closing the session before the next turn drops it.

Switching TUI tabs leaves the owning session open. Quitting Caudra stops a session's turn, children, and shell commands, marks them interrupted, and then saves and releases the session. A subagent's transcript then ends with `[Interrupted: Caudra shut down]` rather than `[Cancelled by user]`, so the resumed subagent does not take the shutdown for your cancel. Background work belongs to the session, so it stops when Caudra exits rather than running on as a daemon. See [Resuming after a restart](#resuming-after-a-restart) for what happens when the session opens again.

## Resuming after a restart

When Caudra stops while a session is working, the next open picks the work back up. A crash, a kill, and quitting mid-turn all count. Reopen the session with `caudra -c`, `caudra --session <id>`, or the session picker.

What resumes:

- The main turn, when one was running. It continues from its saved transcript.
- Every agent task the main chat started, foreground or background. Each task keeps its task ID and continues from the transcript it saved while it ran, at most one second old. A task that ran in the foreground resumes in the background, and its result arrives as a report.

A task that had finished, but whose result was lost to a busy database before this release, is delivered once from its saved transcript. Automatic wakes stopped by that failure are turned back on. Wakes you stopped yourself stay stopped.

Shell commands, questions, and workflow runs are not run again. A command that was running when Caudra stopped gets a result that names the command and its directory and says its outcome is unknown. Processes it detached may still be running.

Each resumed agent first reads a reminder titled "Resumed after interruption". It lists what was cut off and asks the agent to check what the interrupted work changed, such as files, git status, and detached processes, before it carries on. A task's reminder lists its own interrupted jobs, which the task continues itself. When the main chat had already ended its turn and was waiting on tasks, it reads the reminder with the first report a resumed task sends.

The main chat's reminder shows as one row naming what resumed, for example `Resumed after interruption: main turn, 2 tasks`. Click it to read the full reminder the agent got. The row shows even when `[ui] show_reminders` is off. With that setting on, the default, an `[Interrupted: Caudra shut down]` row above it marks where the shutdown cut the turn off. Both rows stay after you reopen the session. Press `Esc` to stop the resumed turn like any other turn.

`[agent] resume_interrupted` in `caudra.toml` sets the behavior:

| Value | Behavior |
| --- | --- |
| `auto` (default) | Resume at once. |
| `ask` | Show what was interrupted. `/continue` resumes it, and a new prompt leaves it. |
| `off` | Show what was interrupted. The main chat reads the reminder with its next turn. |

`auto` asks instead in three cases:

- A resume of the same work already crashed once. This stops a crash loop.
- The work stopped more than `resume_max_age_hours` ago (default `24`).
- Automatic wakes are suppressed in the session.

ACP clients get the same task resume when they load a session. The main turn waits for the next prompt, which carries the reminder. The `session/load` response lists what was cut off in `_meta.caudra.interrupted`: `main` (a turn was running), `tasks` (their task IDs), and `resumed`. Headless `caudra -p -c` shows the reminder to the model with the prompt and resumes nothing.

## Moving sessions to another directory

Use `/sessions migrate [dir]` to move every saved local session with one exact stored working directory. The source directory may already be gone. Choose a destination directory and review the confirmation before applying the move.

The bulk confirmation checks **Include historical project usage** by default. Toggle it off to leave lifetime project attribution unchanged. When included, the move reattributes all usage recorded for that exact source directory, including deleted sessions and ephemeral runs. It covers every model, purpose, and payer category, but excludes child directories with a different recorded cwd. Overlapping destination buckets are added together without replacing existing destination spend. The completion message reports usage buckets moved and merged, or an empty source ledger, separately from sessions moved.

A single-session move retains that session's own counters but leaves the shared lifetime usage ledger attributed to its recorded project. The ledger cannot identify one session's contribution, so single-session moves do not offer the historical usage option.

Before a whole-project rename, stop other Caudra processes using the source directory, including ephemeral runs. Caudra drains the invoking runtime's usage writes before committing the move and aborts if that drain fails. Only ledger rows present at the relocation transaction are reattributed. There is no permanent redirect, so new work started at the old directory records usage there again.

The move keeps session IDs and conversations, and detaches active source plans and approvals. A running [automation](/docs/automations/#storage) firing blocks the move. So does a pending revert of a moving session, or a pending [file revert](#file-revert) of another session in the source directory. Another session's conversation revert does not block it, and pending reverts of sessions already in the destination never do. The move interrupts the session's waiting firings and disarms its project automations, whose scripts belong to the old directory. User automations stay armed. Files are not moved, and file changes made before the move can no longer be reverted. If moving live tabs requires a project environment reload, Caudra exits after committing and asks you to run `caudra --continue` from the destination.

### Other checkouts of a repository

Checkouts of one git repository share memory notes and plans. `/sessions` lists the sessions of the repository's other checkouts below those of the current directory, one section per checkout, and opening one takes you to its checkout. A session left in a worktree that was removed moves back to a remaining checkout the next time Caudra starts in the repository or `/sessions` opens. A session moved by `/worktree`, or moved back from a removed worktree, keeps its plan. See [Worktrees](/docs/worktrees/) for `/worktree` and the rules for moving back.

## Ephemeral sessions

Run `caudra --ephemeral` for a session that leaves no session record behind. Set `storage.ephemeral = true` to make this the default.

Caudra creates a private temporary state root under `XDG_RUNTIME_DIR` or the [scratch directory](/docs/configuration/#directory-layout). Session rows, tool outputs, file change records, input history, and stashed prompts use that root. Caudra removes it when it exits, whether the run succeeded or ended with an error. A forced process kill can leave the temporary root for the operating system to clean up.

Credentials, configuration, trust, model preferences, plans, memory notes, and logs keep their normal persistent locations. Project and global permission decisions remain durable. Ephemeral mode starts with an empty session store, so saved sessions and the persisted tab layout are unavailable during that run. The [automation inspector](/docs/automations/#other-sessions) lists other sessions from that store too, so an ephemeral run and the sessions outside it never see each other's automations.

Managed sandbox lifecycle records and transfer recovery journals also remain persistent. `--ephemeral` is not a disposable-VM or automatic-delete policy.

What the run spends is still recorded in the persistent [usage ledger](/docs/token-economy/#lifetime-spend), labelled as ephemeral, so an ephemeral run stays visible in your spending totals.

## Titles

A new session is named from its first prompt right away, trimmed to 100 characters at a word boundary, so it is findable in the session picker before the first reply arrives.

While the turn runs, the Title job asks its resolved model for a better name and replaces the trimmed text in place. When Title has no binding of its own, it follows the Fast job. That request runs apart from the turn. It never delays a reply, and a failure or timeout leaves the trimmed title in place. It happens once per session, on the first prompt only.

Caudra never overwrites a title you set yourself. Renaming through the session picker, the Lua API, a fork, or the [web server's API](/docs/serve/#pin-archive-and-rename) marks the title as yours, and a generated name arriving afterwards is dropped.

Choose its assignment from the Title row in `/model`, described in [Providers](/docs/providers/#model-jobs). Set `agent.generate_titles = false` to keep the trimmed prompt and skip the request.

### Tab names

Caudra sets the terminal window title to the title of the focused session. It updates the window title when the session gets a new title or you switch to another session. Most terminals, and [Orca](/docs/worktrees/#orca-integration), show the window title on the tab until you name the tab yourself. A session without a title yet leaves the previous window title in place. On exit, a terminal with a title stack gets back the title it had before Caudra started. Once a plugin sets the window title with `caudra.ui.set_window_title`, Caudra stops setting it for the rest of the run.

[Herdr](/docs/worktrees/#herdr-integration) labels a tab with its number rather than with the window title of the program in it, so Caudra leaves the window title alone there. Inside a Herdr pane, Caudra renames the tab to the session title while the tab still shows its number. When the session title changes, Caudra renames the tab again if it still shows the title Caudra gave it. A name you gave the tab stays. Herdr cannot give a tab its number back, so the tab keeps the last title after Caudra exits. A later Caudra in that tab treats a tab named after its own session as its own, as after Herdr restores the pane.

## Pinned and archived sessions

The session picker lists pinned sessions right after the current one, in their pin order, and marks them `pinned` before their age, such as `pinned · 1h`. Archived sessions stay in the picker, marked `archived`. Pin a session with [`caudra storage pin <ID>`](/docs/cli/#caudra-storage), which places it after the other pinned sessions. The experimental [web server](/docs/serve/#pin-archive-and-rename) pins, orders, archives, and renames sessions too, and its sidebar leaves archived sessions out. The TUI reads the same `caudra.db`, so what a browser changes shows the next time the picker opens. A pinned session is always kept by [retention](#retention).

## Message actions

Click `⋮` in the gutter beside a prompt, a reply, reasoning, or a tool call to open Message Actions. Right-clicking the message also works when the terminal forwards it. Clicks in the message body still select text, expand reasoning, and interact with tool output.

The first line of the menu says when the message was sent, or when the tool call started, with its date when that was not today. A tool call that ended a model request also shows the request's tokens and cost, such as `136k↑ 872↓ $0.055`. Card headers do not show either. In a restored session, the time comes from the message's saved ID. Usage shows only for requests made since the session was opened.

For a reply, reasoning, or tool call, the next line names the model that wrote it and the thinking level its request carried, such as `anthropic/claude-opus-5-5 · thinking high`. A model without thinking levels shows only its name. Messages saved before Caudra recorded the model have no model line. See [Switch models while work runs](/docs/commands/#switch-models-while-work-runs) for the rows that mark a change.

In the main chat, the menu offers:

- **Fork here** creates and focuses a new session. Inside Herdr or Orca it opens in a new tab there. See [Forks in Herdr and Orca](#forks-in-herdr-and-orca).
- **Revert both** moves the conversation head and reverts the file changes recorded after the message.
- **Revert conversation** moves only the conversation head.
- **Revert files** reverts only the recorded file changes.
- **Unrevert** puts back the head and the files from before the revert.

**Revert both** and **Revert files** appear only when a [file revert](#file-revert) can run from that message. Otherwise the menu title says why. Revert and unrevert require every live session in the workspace to be idle. Active shell commands and subagents also block them. Forking never starts a model request.

`/fork` forks without the menu. When the session is idle, it forks at the latest message, so the child gets the whole conversation. While a turn is running, it forks at the prompt that started the turn. The child stops before that prompt and gets it in its composer, and the running turn carries on in the parent. A prompt you send to steer the turn counts as a new prompt, so the fork stops before it. With no message to fork at, `/fork` says `Nothing to fork yet`.

A message from the turn that is still running shows its details now, and the actions once the turn is saved. A subagent's transcript has the same `⋮` on its messages, with the details and no actions, because fork and revert work from the main chat.

## Fork boundaries

| Selected item | New session history | Composer |
|---|---|---|
| User prompt | Stops before the prompt | Prompt text and images restored for editing |
| Assistant text | Includes the selected text item | Empty |
| Reasoning | Includes the selected reasoning item | Empty |
| Completed tool | Includes the call and result | Empty |
| Incomplete tool call | Includes the call, and history repair supplies an unavailable result | Empty |

The child receives a new session ID and a title such as `Original title (fork #1)`. It copies the selected ancestor path, reachable tool outputs and subagent histories, and model and execution settings, including the current permission mode (Ask, Auto, or YOLO). That mode stays with the child when it opens in another tab or moves to another worktree. It also holds the parent's [file change records](#file-revert), so the child can revert files too, and it copies no file data. It gets its own copy of the parent's [plan](/docs/tools/#plan), ready to implement if the parent's was. If that copy fails, the child starts without a plan and Caudra shows a warning. Usage totals, goals, queues, pending revert state, and conversation permission rules start clean. So do [automations](/docs/automations/#storage). The child copies none of their bindings, args, state, or firings. [Autopilot](/docs/autopilot/) starts disengaged in the child, with an empty decision log.

Subtasks are different from user-created forks. They share the root conversation's permission rules. Resuming that root restores its rules, while `/new` starts a clean root.

Forking does not restore files. The child uses the same working directory and sees its current contents. Use a revert action first when the workspace must match an older conversation point.

### Forks in Herdr and Orca

Inside a [Herdr](/docs/worktrees/#herdr-integration) pane or an [Orca](/docs/worktrees/#orca-integration) terminal, the child opens in a new tab of that host, which takes focus. Caudra saves the child and starts `caudra --session <id>` in the tab, so the child runs in a Caudra of its own. Herdr labels the tab with the child's title, and Orca titles the terminal with it. The parent stays open in the pane it was in.

Remote and sandbox sessions, and sessions in an [ephemeral](#ephemeral-sessions) store, still open the child as a tab of the current Caudra, because a separate Caudra cannot load them. So does every fork outside Herdr and Orca. When the host cannot open the tab or start Caudra in it, the child opens in the current Caudra and a warning names the host's error.

The new Caudra starts with only `--session` and the environment of the host's shell. Command-line options of the current process, such as `--model` or `--no-plugins`, do not carry over. Neither does a `CAUDRA_NAMESPACE` set for the current process alone, and the new Caudra then looks for the child in another store.

## Managed tool outputs

Retained tool output belongs to one session and is stored compressed in the session database, `caudra.db`. An output ID can be read or searched only from its owning session. Retained outputs expire only through [retention](#retention).

Each retained output is capped at 32 MiB. Deleting or trimming a session deletes its retained outputs in the same transaction. A fork copies the outputs referenced by its selected ancestor path and reachable subagent histories into the child session as part of the child's first save, and keeps their opaque IDs there. If an output cannot be copied, the fork is not saved.

An output that nothing in its session's conversation, subagent transcripts, or rewind archives refers to, such as one saved by a turn that was cancelled before it recorded the call, is deleted by the [sweep](#retention) seven days after it was saved.

Earlier versions kept outputs as files under `tool-output/` in the state directory. The upgrade to schema 41 imports them into the database and removes the directory afterwards. Files it cannot import, such as symbolic links, files over the cap, text that is not UTF-8, or outputs of sessions that no longer exist or were trimmed, are skipped and deleted with the directory.

## Fetched PDFs

A PDF that [`webfetch`](/docs/tools/#webfetch) attaches for a model that reads PDFs goes into the media store under `media/` in the state directory, as an image does. The saved session keeps its URL, file name, page count, and a reference to the stored file, so a resumed or forked session attaches it again. A PDF saved before the media store existed, or one whose file is gone, reaches the model as a note with those details, and the model can fetch the PDF again to read it.

## Size ceiling

Opening a session hydrates all of it at once: the conversation, every rich tool output record, and every subagent transcript. A rich record this build cannot read, such as the card of a tool that no longer exists, is skipped, and that call shows the text the model received. The next save drops the skipped records. `storage.max_eager_load_mb` caps what Caudra will hydrate that way, at 1024 MB by default. A session above the cap refuses to open and names both ways out of it.

The figure measured is the sum of uncompressed payload sizes, which is a proxy for the work of loading rather than for disk or memory. Compression usually puts the file itself at a fraction of that number.

Saving carries no such cap, so a long session can grow past one that is set too low. The storage writer warns once when a session reaches 80 percent of the ceiling, while there is still room to act. Trim that session, fork it to carry the useful part forward, or raise the ceiling. `CAUDRA_MAX_EAGER_LOAD_MB` raises it for a single run, which is the quickest way to reach a session that already refuses to open.

Payloads are stored with zstd compression. A save that only adds to a session writes just the new rows, and a load spreads decompression and parsing across CPU cores. The transcript re-lays out only the messages near the viewport, so scrolling stays responsive in a long session.

## Retention

Sessions have two tiers. A **full** session keeps everything: the conversation, rich tool output records, retained tool outputs, rewind archives, and its file change records. A **transcript** session keeps the conversation, subagent transcripts, usage, model, mode, drafts, queue, and permission rules, and can still be resumed. It cannot revert files to its earlier messages, has no `tool_output` access to old outputs, and renders old tool calls from their model-facing text. Small structured records such as todo lists stay.

Trimming moves a session from full to transcript. Forgetting deletes it. A trimmed session that runs again becomes full for its new work and is trimmed again later.

Policies use the vocabulary of `restic forget`. A session is kept when any rule matches:

| Rule | Keeps |
|------|-------|
| `keep_last = N` | the N most recently active sessions |
| `keep_hourly`, `keep_daily`, `keep_weekly`, `keep_monthly`, `keep_yearly = N` | for the last N periods that contain sessions, the newest session of each |
| `keep_within = "90d"` | every session active within the duration |
| `keep_within_hourly` ... `keep_within_yearly = "7d"` | one session per period within the duration |

Activity is the later of the last write and the last open. Calendar rules use natural boundaries in the local time zone: hours on the hour, days at midnight, ISO weeks from Monday. Durations are a sequence of `y`, `m`, `d`, and `h` parts, for example `2y5m7d3h`. `w` is not accepted, so write `7d`.

The policy is evaluated per working directory by default, so one busy project cannot starve another project of its kept sessions. Pinned sessions, sessions open in any Caudra process, sessions with a pending revert, and sessions with activity in the future are always kept.

Both policies start empty, so Caudra keeps every session until you ask it to do otherwise:

```toml
[storage.retention]
group_by = "directory"
sweep_interval_hours = 24
trim = {}
forget = {}
```

To keep the twenty most recently active sessions of every directory in full and strip the artifacts of anything older than ninety days, set `trim = { keep_last = 20, keep_within = "90d" }`. To delete sessions after two years, set `forget = { keep_within = "2y" }`. Set `sweep_interval_hours = 0` to run retention only through the CLI.

The sweep runs on a background thread once per interval while the TUI is open. It trims, forgets, and then prunes. Pruning runs due cleanup jobs and removes orphaned artifact directories, unreferenced tool outputs, and image and PDF files that no saved session, archive, or backup refers to, once they are seven days old. It also releases the file change records of deleted sessions older than seven days, trims each change store to its size budget, checkpoints the write-ahead log, and returns free pages to the filesystem. With the policies left empty the sweep only prunes, which reclaims space and leaves session data alone. Every step is transactional or idempotent, so an interrupted sweep leaves nothing inconsistent.

A schema migration prunes as its last step. Rewriting rows puts the pages they occupied on the free list, so an upgrade that skipped this could leave the file larger than the data it holds until the next sweep came due.

`caudra storage trim --dry-run` and `caudra storage forget --dry-run` print the plan with the reason each session is kept. `caudra storage sessions` lists sessions with their tier. `caudra storage pin <ID>` keeps a session regardless of policy. See [CLI](/docs/cli/#caudra-storage) for every flag.

Images and PDFs are stored once in the media store, however many sessions refer to them. The Rows and Artifacts sizes that `caudra storage sessions` and the plans show leave them out, and `caudra storage stats` counts them as `media_files` and `media_bytes`. Trimming keeps the files the conversation refers to. After a trim or a forget, prune removes each file the session no longer refers to once no other session, archive, or database [backup](/docs/configuration/#backups) refers to it and the file is seven days old. Caudra never deletes backups, so `caudra storage prune` reports the media that only backups keep.

Retention never removes spending records. What a session cost is written to a separate ledger that no session owns, so `caudra storage usage` still answers after the sessions are gone. See [Lifetime spend](/docs/token-economy/#lifetime-spend).

## Search past sessions

`Ctrl+F` opens the search on the current chat. `/search [words]` opens it on this project's past sessions with the words already typed, and `/search chat` or `/search all` opens it on This chat or All projects instead. One modal holds three tabs, and `Tab` or `Shift+Tab` moves between them while keeping what you typed. `Alt+1` to `Alt+3` jump straight to a tab.

| Tab | Searches | Matching |
|-----|----------|----------|
| This chat | The open transcript as it is drawn | Fuzzy, live. The transcript scrolls behind the modal to the selected match, and `Esc` puts it back |
| Project | Saved sessions of this checkout and its linked worktrees, or of the remote workspace | Whole words, ranked by relevance |
| All projects | Every saved session on this machine | Whole words, ranked by relevance |

The two history tabs list each match with its session, project, and age, and a preview pane shows the selected item in full with its neighbours. The preview is dropped when the terminal is too narrow for both panes. `Shift+↑` and `Shift+↓` scroll the preview, and the wheel or the scrollbar scrolls whichever pane the pointer is over without moving the selection. Dragging over text selects and copies it within the pane the drag started in. On every tab, the end of the query row shows the selected match and how many are listed, with `+` while another page can still load.

Words can carry filters: `kind:user`, `kind:tool_result`, `tool:shell`, `since:7d`, `since:12h`, `until:2026-10-01`. A filter that does not parse stays a search word, and a quoted phrase is matched as a phrase. `Ctrl+S` switches between best and newest first.

With a [decision endpoint](/docs/providers/#decision-endpoints) active and the `history_search` feature set to `enforce`, a query you stop typing for a moment is reranked, as [Decisions and reranking](/docs/code/#decisions-and-reranking) describes for the `code` tool. Keyword results show first, and the reranked list replaces them with the selection kept on the same match. Matches the engine judged unrelated are hidden and counted on the status line. `Ctrl+R` turns reranking off for keyword order and on again.

`Enter` goes to the match:

- In this session, the transcript scrolls to the item and marks it until the next key. An item the transcript does not draw, such as a compacted one, lands on the nearest message before it. A match inside a task opens that task's transcript.
- In another session, Caudra opens it, moving to its directory as [`/cd`](#moving-sessions-to-another-directory) would when it works elsewhere, and then scrolls to the item. Inside Herdr or Orca a session in another checkout resumes in its own pane, without the scroll.

An [ephemeral session](#ephemeral-sessions) can still search its own chat, and its history tabs say why they are empty.

## Search index

The `code` tool's [`history` module](/docs/code/#search-past-conversations) and the [history search](#search-past-sessions) find stored conversations through a full-text index in `caudra.db`. The index holds which words each item contains, without a copy of the text. Forgetting a session removes its index rows with it. Trimming leaves the conversation, so a trimmed session stays searchable.

The index fills lazily. While the TUI is open, a background thread indexes saved sessions, newest first, in short transactions that never hold a session save back for long, and then checks for new history every 30 seconds. Each search also indexes what changed in its own scope for up to 1.5 seconds before it runs, which is how headless and ACP sessions keep up. An ephemeral session is never indexed.

## What the state directory holds

`/storage` shows what uses the disk space. A proportional bar splits the state directory between the session database, file change records, archives, and the images and PDFs in the media store, and a legend gives each part its exact size. The session database also holds retained tool outputs. Below it, the database section reports file and write-ahead log sizes, free pages that a prune would reclaim, and the session and item counts behind them.

The change record section lists the stores largest first, one per workspace directory, with their size, object count, records, holding sessions, open records, and pending reverts. A store whose directory is gone, or that no session works in any more, shows its key instead. A store that no existing session holds is marked as orphaned rather than hidden. `/storage all` lists every store instead of the largest few, and the footer command toggles between them. When file revert is unavailable for the current session, the modal says why.

Measuring walks the stores on disk, so the modal opens immediately and fills in when the walk finishes. The same figures are available without the TUI from `caudra storage stats` and `caudra storage snapshots`.

Recording keeps each store near its [size budget](#limits) on its own. To reclaim more, trim the sessions that use a store: `caudra storage trim <ID>`. Trimming releases the session's local file change records and drops its retained tool outputs, rewind archives, the journals and timelines of its workflow runs, and the firings, actions, and script versions of its [automations](/docs/automations/#storage). The conversation stays and can still be resumed. The automations keep their bindings and state. Records that another session still holds, such as a fork, stay in the store, and the rest are deleted. Pinned sessions are refused and a session open in another process is skipped, so the command is safe to run while Caudra is running. Add `--dry-run` to see the session and its artifact size first.

## Conversation revert

A conversation revert changes the active head rather than deleting items. Selecting a user prompt lands before that prompt and restores it to the composer. Other item types are inclusive.

Sending a prompt after revert creates a new branch from that point. The abandoned branch remains stored. Unrevert is available until new work commits the new branch.

`Esc Esc` with no session work left uses the same conversation-only mechanism through the rewind picker. If tasks or workflows are still active, it stops that work instead.

## File revert

File revert undoes the file changes that this session's tool calls made after the chosen message, newest first. Files that no record names stay as they are, including your own edits. If the agent edits `a.rs` and `b.rs` and you then edit `c.rs`, reverting to the prompt that started the agent's turn restores `a.rs` and `b.rs` and leaves `c.rs` alone.

The chosen message sets the boundary as in a [conversation revert](#conversation-revert). A user prompt reverts the changes of its own turn too, and any other item keeps the changes made up to it. A message that compaction rewrote counts from its original. Caudra refuses a file revert at a rewritten message whose original it cannot find.

The first **Revert files** or **Revert both** only previews. It counts the files the revert would create, replace, and delete, and the later calls that ran without a record and keep their changes. Repeat the same action to run it. Any other revert, an unrevert, or a new turn drops the preview. After a new turn, the repeated action is refused, and the next one previews again.

Before writing anything, the revert checks every path it would touch. A path is a conflict when the file changed since it was recorded (`changed`), when another change landed between two of the records (`interleaved`), or when a record could not store it (`unrecorded`). One conflict aborts the whole revert, conversation half included, and the notice lists the conflicts by kind and path. **Revert conversation** still works.

Caudra also refuses a file revert, and names the reason, when the records it needs were dropped to keep the store within its [size budget](#limits), when calls of this session are still changing files, or when an earlier file revert did not finish.

A session's records reach back only to the point where its current store took over. That point moves forward when recording comes back on after being off, including after a local `--print`, SDK, or ACP run, and when the session moves to another directory or remote workspace. A session saved by an older version starts at its first load. A fork starts where its parent does. A file revert to a message before that point is refused.

**Unrevert** puts the reverted files back, then moves the conversation head back. Reverts made one after another stack, and Unrevert undoes all of them. A file that changed since the revert is a conflict, and then nothing is unreverted. New work in the session keeps the reverted files as they are and ends unrevert.

If Caudra stops during a file revert, the store works out from the records and the files how far it got the next time it opens. The session keeps that revert pending: Unrevert puts back what it changed, and new work keeps the files as they are. A revert that finished after Caudra stopped is adopted with a notice, and the conversation stays where it was. A call that was still running when Caudra stopped counts as a call without a record.

Records are not migrated from the workspace snapshots of earlier versions. A file revert that an older version left pending is cleared when its session loads, with a notice, and can no longer be unreverted. If Caudra stopped during that revert, some files may be partly restored. `caudra storage prune` and the TUI sweep delete the old `session-snapshots/` and `workspace-snapshots/` directories.

File revert covers regular files and symbolic links in the session directory. It cannot reverse running processes, databases, network calls, Git branches or index state, nested repository state, or changes outside the session directory. `/cd` changes the process workspace for every live session and is blocked while any session is busy or has a pending revert.

A remote session records on the Workcell host. See [Remote workspaces](/docs/remote-workspaces/#file-revert) for what differs.

### Recording

The TUI records every session. `--print`, the SDK, and ACP record only on a remote workspace. Locally they record nothing.

Before a tool call that may change files, Caudra records what the call can change. After the call it records the same scope again and keeps only what changed, with the content before and after. A call that changes nothing leaves no record.

| Call | What its record covers |
| --- | --- |
| File tools | The paths they write |
| Shell lines that only read, such as `git status`, `rg`, or `ls` | Nothing |
| Shell lines whose writes are all literal paths | The paths that `rm`, `mv`, `cp`, `touch`, `mkdir`, `ln`, `tee`, and `sed -i` change, and the targets of output redirects |
| Other shell lines and plugin tools | The whole session directory |
| [`code`](/docs/code/) runs | The whole session directory, from the first server call that may change files to the end of the run |
| `code` runs that call no server, or only `history`, decision helpers, and tools a recognised server marks read-only, as in plan mode and read-only agents | Nothing |

A glob, a variable, a heredoc, an unlisted option, or any other program sends a shell line to the whole directory. `cp` and `ln` record only the destination, and `mv` or `cp` into a directory records that whole directory. Paths outside the session directory are not recorded. Your own edits, including `!` commands from the composer, get no record of their own.

A whole-directory record cannot tell who made a change. An edit that you or another program make while such a call runs counts as that call's change, and a file revert undoes it. Long background shell commands widen this window.

When a record cannot be made, the reason decides what happens. If the store refuses it, for example because the record would pass a [limit](#limits), the store is full, or the workspace keeps no change records, the call runs without a record. Caudra shows the reason once, and later previews count the call. If the store is busy, the connection to a remote host is lost, or another error occurs, Caudra blocks the call and names the reason, so no change runs without its record. A local store that fails to open with a transient error blocks calls until a later call opens it.

Records are stored in the Git object format under the Caudra state directory, in `workspace-changes/<workspace-hash>/`. Each workspace has one store, shared by every session that works there. Every new record trims the store back to `max_bytes_mb`, dropping the oldest records first, whichever session made them.

Records never include the Caudra state directory. A session whose directory contains the stores, such as one started in your home directory, records nothing, and Caudra says so once.

### Disable change recording

Run `caudra --no-snapshots` to turn change recording off for one process. The flag applies to local and remote workspaces, including TUI, `--print`, SDK, and ACP sessions.

For a persistent setting, add this to your `caudra.toml`:

```toml
[storage.snapshots]
enabled = false
```

`--no-snapshots` overrides the configured value without saving it. Remote sessions read this setting from the client user configuration, not from the remote project.

File revert is unavailable while recording is off. Conversation revert still works. Records already made stay in the store, but a file revert cannot reach back past the point where recording comes back on. An existing file revert can still be unreverted.

### Limits

A whole-directory record walks the session directory. The walk applies the `.gitignore` file of each directory, whether or not the workspace is a Git repository, and does not read `.git/info/exclude` or the global Git ignore file. It stores symbolic links as links and never follows them. It leaves out nested repositories, special files such as sockets and devices, and other filesystems. A path that a call names is recorded even when `.gitignore` ignores it. Records never hold `.git`, `.ssh`, `.workcell`, `.env`, `.npmrc`, `.pypirc`, or `.netrc` at the top of the session directory. A change to anything left out is not recorded, and a revert leaves it alone.

Each whole-directory record walks the tree twice, before and after its call, and reads again only the files that changed.

| Setting | Default | Effect |
| --- | --- | --- |
| `storage.snapshots.enabled` | `true` | `false` turns change recording off |
| `storage.snapshots.max_bytes_mb` | `512` | The most file data one record may cover, and the size each workspace store is trimmed to |
| `storage.snapshots.max_files` | `50000` | The most files one record may cover |
| `storage.snapshots.max_file_bytes_mb` | `100` | Larger files are not stored |

A record that would cover more is refused, and its call runs without a record. Every covered file counts, changed or not. In a session directory over these limits, only file tools and shell lines with literal paths are recorded, and a named directory over them, such as the target of `rm -r`, is refused too. A file over `max_file_bytes_mb` is not stored. When a call changes one, a revert across that call stops with an `unrecorded` conflict.

A value above what the store accepts is lowered to it. Locally that is the default, and a remote host may accept less. Zero is rejected when the configuration loads.

Records keep only the executable bit of a file, as Git does. A reverted file keeps its other permission bits, and a recreated file gets default permissions from your umask. Each file is replaced atomically, but a revert of several files is not atomic as a whole.
