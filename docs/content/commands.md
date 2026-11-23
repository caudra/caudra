---
title: "Commands"
description: "The / palette, sessions, toggles, custom commands."
---

Type `/` in the input box to open the command palette. `Tab` completes the command word, up to the cursor, and keeps the rest of the draft, so a `/` typed in front of a written prompt makes the prompt the command's arguments. `Ctrl+Z` takes a completion back.

### Cycling with Tab

`Tab` completes as the fish shell does. When one row matches, `Tab` takes it. When every row starts with more than you typed, `Tab` fills in the shared part. Otherwise `Tab` puts the highlighted row in the draft, and each further `Tab` replaces it with the next row. `Shift+Tab`, `Up`, and `Down` step through the rows the same way. `Enter` keeps the row in the draft without running it, `Esc` puts back what you typed, and typing anything else keeps the row and goes on from there. If you move the highlight with `Up` or `Down` before the first `Tab`, `Tab` starts from that row.

### Arguments

Each row shows the arguments its command takes, dimmed, as in the Arguments column below: `<name>` must be given, `[name]` may be left out, and `a|b` lists the words a slot accepts. A verb such as `/goal clear` or `/stash pop` has a row of its own once you type a letter, and a dash finds it too, so `/goal-c` reaches `/goal clear`.

After the command and a space, the palette lists what the slot under the cursor takes, with a description for each: subcommands, levels, task ids, workflow runs, automations, docs pages, and directories. The first row repeats the signature with the current slot in bold. A slot that takes free text shows its name as a dimmed placeholder, and the composer shows the rest of the highlighted value, or the slot name, after the cursor.

`Tab` completes the value as it completes a command, see [Cycling with Tab](#cycling-with-tab). `Up` and `Down` move, and `Esc` closes the list. `Enter` runs a word the slot accepts as typed. On a slot with a fixed set of words, `Enter` on any other word runs the highlighted one, so a typo such as `/thinking hg` runs `/thinking high`. When nothing matches, the draft stays and the usage line is shown. Free text always runs as typed. The `Ctrl+P` command modal shows the same rows and the same list under its argument field.

## Built-in commands

Commands marked Main only act on the main session's turn or history. They stay listed while a task transcript is open, drawn dimmed, and report their scope rather than running. See [Tasks](#tasks).

A command with an Experiment entry exists only while that switch is on under `[experimental]` in the global `caudra.toml`. Typing it while the switch is off names the switch instead. See [Experimental features](/docs/configuration/#experimental-features).

| Command | Arguments | Description | Scope | Experiment |
|---------|-----------|-------------|-------|------------|
| `/link` | `[status\|on\|off\|private\|public\|pause\|resume\|<invitation>]` | Control this TUI's links, or pair with an invitation |  | `serve` |
| `/links` |  | List this machine's paired hubs |  | `serve` |
| `/attach` | `[address]` | Open a session another node runs in a tab |  | `serve` |
| `/detach` |  | Close this remote tab, leaving its session running |  | `serve` |
| `/watch` | `[guide\|interrupt\|cancel\|<commission>]` | Watch a commission's assignee read-only, or steer the commission this tab watches |  | `serve` |
| `/move-to-server` | `[now]` | Hand this session to caudra serve and keep it open here as a remote tab |  | `serve` |
| `/compact` |  | Summarize and compact conversation history | Main only |  |
| `/continue` |  | Resume an interrupted turn without adding a message | Main only |  |
| `/new` |  | Start a new session |  |  |
| `/help` |  | Show keybindings |  |  |
| `/usage` |  | Show token usage breakdown |  |  |
| `/context` | `[all]` | Inspect active context window usage |  |  |
| `/storage` | `[all]` | Inspect what the state directory holds |  |  |
| `/logs` |  | Browse the structured log |  |  |
| `/docs` | `[page]` | Read Caudra's documentation, or search it |  |  |
| `/search` | `[chat\|project\|all\|<words>]` | Search this chat, this project's past sessions, or every project's |  |  |
| `/changelog` | `[all]` | Show what's new in Caudra, or every release with `all` |  |  |
| `/tools` |  | Show which tools the model can reach |  |  |
| `/skills` |  | Show the skills the model can load and where they come from |  |  |
| `/queue` |  | Inspect and edit queued prompts |  |  |
| `/stash` | `[pop\|list]` | Park the current prompt draft for later, or restore or browse stashed ones |  |  |
| `/update` | `[dismiss]` | Install the release the update banner names, then restart |  |  |
| `/memory` |  | Inspect project memory: the view, its summary tree, and the notes |  |  |
| `/learn` |  | Review what continual learning changed, revert it, or pause it |  |  |
| `/tasks` | `[list\|status\|background\|cancel]` | Browse tasks and steer running subagents |  |  |
| `/shells` |  | Browse shell commands and stop running ones |  |  |
| `/peers` |  | Browse live local messaging peers (experimental) | Main only | `agent_messaging` |
| `/messages` | `[help\|approve\|reject\|inbound]` | Review held peer messages and manage this session's inbound policy | Main only | `agent_messaging` |
| `/topics` | `[help\|subscribe\|unsubscribe\|broadcast]` | Browse peer topic messages, or change this session's topic subscriptions | Main only | `agent_messaging` |
| `/groups` | `[help\|join\|leave\|retry\|pause\|cancel]` | List consumer groups and this session's work, join or leave a group, or retry, pause, or cancel a work item | Main only | `agent_messaging` |
| `/workflows` |  | Browse, trust, and launch workflows | Main only | `workflows` |
| `/workflow` | `[runs\|pause\|resume\|stop\|<name>] [args]` | Start a workflow, or list, pause, resume, and stop runs | Main only | `workflows` |
| `/deep-research` | `<query>` | Research a question with the deep-research workflow | Main only | `workflows` |
| `/review-changes` | `<scope>` | Review a change from independent angles with the review-changes workflow | Main only | `workflows` |
| `/root-cause` | `<failure>` | Diagnose a failure with the root-cause workflow | Main only | `workflows` |
| `/automations` | `[arm\|disarm]` | Inspect, trust, and pause automations, or arm and disarm one | Main only | `automations` |
| `/sessions` | `[move\|migrate]` | Browse and switch sessions, or move them to another directory |  |  |
| `/rename` | `<title>` | Rename the current session |  |  |
| `/fork` |  | Fork the session into a new one at its latest message | Main only |  |
| `/model` | `[next\|refresh\|images]` | Switch the chat's model (a task's own in a task), assign job models, pick the image model, or check for a newer model list |  |  |
| `/accounts` |  | Choose which account of the model's provider requests go to | Main only |  |
| `/system-prompt` |  | Inspect the system prompt and switch profile | Main only |  |
| `/projection` |  | Inspect the conversation as the provider receives it | Main only |  |
| `/review` |  | Review the last reply passage by passage |  |  |
| `/theme` |  | Switch color theme |  |  |
| `/view` |  | Cycle transcript: auto / compact / expanded |  |  |
| `/mcp` |  | Configure MCP servers |  |  |
| `/env` |  | View environment variables and choose which reach shell commands |  |  |
| `/secrets` |  | Save, replace, move and delete the secrets shell commands receive |  |  |
| `/settings` |  | Choose web search backends, webfetch's user agent and private targets, and pstack's model roles, and change plain settings in the global caudra.toml |  |  |
| `/permissions` | `[discover]` | Inspect active conversation permission rules |  |  |
| `/login` |  | Authenticate with an LLM provider |  |  |
| `/cd` | `[directory]` | Change working directory |  |  |
| `/worktree` | `[new\|close\|remove]` | Open, create, close or remove git worktrees of this repository | Main only |  |
| `/btw` | `[question]` | Ask a side question, with follow-ups (read-only tools, nothing enters history). Bare /btw opens the window like F2 |  |  |
| `/catchup` | `[focus]` | Bring yourself back up to speed on this session or the focused task (a /btw, nothing enters history) |  |  |
| `/extract` |  | List the requirements the session has gathered so far (Extract model, copyable, no history pollution) | Main only |  |
| `/goal` | `[clear\|model\|log\|<condition>]` | Work until a completion condition is met | Main only |  |
| `/autopilot` | `[off\|model\|log\|<goal>]` | Keep the session moving: answer prompts, questions, and plans for you | Main only |  |
| `/auto` |  | Toggle Auto permissions (skip unmatched prompts, keep safeguards) |  |  |
| `/decisions` | `[model\|next]` | Inspect decision engine status and recent decisions, or switch endpoints |  |  |
| `/yolo` |  | Toggle YOLO mode (skip all permission prompts) |  |  |
| `/thinking` | `[level]` | Set reasoning (off, adaptive/provider default, effort, or token budget) |  |  |
| `/fast` |  | Toggle fast mode (models that sell a fast tier) |  |  |
| `/exit` |  | Exit the application |  |  |
| `/reload` |  | Reload plugins and config |  |  |
| `/workbench` |  | Open the file explorer, editor and source control view |  |  |
| `/remote` | `[status\|pending\|reconnect\|reconcile\|acknowledge]` | Remote status, pending operations, reconnect, reconcile or explicit acknowledgement | Main only | `remote_workcell` or `sandboxes` |
| `/sandbox` | `[instances\|profiles\|images\|providers\|reconcile-network]` | Manage live sandboxes, profiles, images and providers; explicit reviewed actions, Doctor and recovery |  | `sandboxes` |
| `/pair-phone` |  | Show a QR code to sign the mobile app in |  |  |

## Resuming after an interruption

`Esc Esc` cancels the running turn. `/continue` picks the work back up without adding a message of your own, so the model reads the history it was already working from instead of a fresh instruction.

What Caudra sends depends on where the turn stopped. A turn cancelled inside a tool call resumes from that tool result, the same point the loop would have carried on from. A reply cancelled part way through has no such point, so Caudra adds one short line asking the model to continue, drawn in the transcript as an injected message rather than as something you wrote.

`/continue` also works after a turn that ended normally, which is how you ask for more work without writing a prompt. It reports why it did nothing when the session is busy or when the session has no history yet.

Subagents resume the same way. A `task` call that passes a `task_id` may omit `prompt`, which continues that subagent from its existing messages with nothing new to act on.

## Model jobs

`/model` opens a Jobs overview and model list. Selecting a model there changes Chat. `/goal model` opens the Goal assignment page directly.

See [Providers](/docs/providers/#model-jobs) for the jobs, picker controls, assignments, automatic resolution, and supply markers.

## Sessions

Sessions run concurrently. `/new` starts a fresh session while the old one keeps working in the background, and `/sessions` shows the live status of each (working, needs input, idle) so you can jump between them. When a background session finishes or needs input, Caudra flashes a note in the status bar. `/rename` renames the current session, and `/fork` copies it into a new one, the same as [**Fork here**](/docs/sessions/#message-actions) on its latest message. In the session picker, `Ctrl+N` / `Ctrl+R` / `Ctrl+D` create, rename, and delete. Deleting the current session opens a new one in its place.

## Stash

A prompt you are not ready to send does not have to block the composer. `/stash` (`Ctrl+X s`) moves the draft out of the way, `/stash pop` (`Ctrl+X p`) brings the newest one back, and `/stash list` opens the full list.

The stash keeps the whole composer, so pasted text keeps its `[Pasted N lines]` pill and attached images come back with the draft. Entries are stored in the `input.stash` row of Caudra's SQLite state database, capped at 50, and shared across every session and project. That makes the stash a way to carry a prompt from one project to another. Each entry records the directory it came from, and the list shows that name next to its age.

`/stash pop` and the list both refuse to restore into a composer that already holds a draft. Stash the current one first, then restore. In the list, `Enter` restores an entry and removes it, and `Ctrl+D` twice deletes without restoring.

Stashing is for drafts you do not want to send yet. To line up prompts Caudra should send on its own, use the queue instead. See [Queue and Steering](/docs/queue/).

## Tasks

Each `task` subagent has a separate transcript. Open the task picker with `/tasks` or `Ctrl+X a`, click the task count above the input, or click a task call in the main chat. Click `[< Main]` in a task's status bar to return. The picker also lists Main and supports previewing every transcript.

`/tasks list` opens or refreshes the picker. `/tasks status <task_id>` opens it with that task selected and its details visible. Press Enter or click an agent row to open its chat. Workflow agents are listed too, and one without a transcript opens its run in the workflow inspector. An open [deferred question](/docs/sessions/#deferred-questions) shows `waiting for your answer`, and Enter opens its form. Escape restores the original focus. Inspection stays local and does not send a model prompt or add transcript messages. Shell commands have their own modal, described in [Shell commands](#shell-commands). `/tasks status` with a shell ID opens that modal instead.

`/tasks background <task_id>` lets a foreground agent task continue asynchronously without restarting it. `/tasks cancel <task_id>` cancels that invocation. The picker offers `Ctrl+L` to promote and `Ctrl+K` to cancel an eligible selected task. Ordinary letters filter the list. Main and finished tasks have no execution controls. See [background tasks](/docs/sessions/#background-tasks) for execution policies, delivery, and shutdown behavior.

Background rows show a right-aligned `bg` indicator beside the state or spinner, including after completion. New task IDs come from the description, such as `tsk_implement-active-footer-chips`, with `-2`, `-3`, and later suffixes for collisions. Display labels stay unchanged. Shell jobs use safe command labels such as `tsk_shell-cargo-test`, falling back to `tsk_shell`. Use the returned ID unchanged. Older IDs remain valid for inspection, control, and continuation. See [task and output IDs](/docs/sessions/#task-and-output-ids) for naming and compatibility.

A task's chat opens while the model is still writing its brief. Click the streaming call to read the assignment as it grows. Guidance becomes available when the subagent starts.

An input box appears while the focused task is running. Press Enter to queue guidance for its next turn boundary. Pending guidance stays visible above the input until the subagent consumes it. Task transcripts survive session reloads, and later `task` calls can continue one by passing its `task_id`.

The input box stays when a background task the main chat started fails or is cancelled, including by a stop. Press Enter to continue the task from its saved transcript with your message. It keeps its task ID.

That input box is a full composer. Typing `/` opens the palette, `Ctrl+S` inserts a file path, `Ctrl+X e` edits the draft in the [workbench](/docs/workbench/#plans-memory-notes-and-prompt-drafts), and `Ctrl+V` attaches an image to the guidance. A custom `/project:` or `/user:` command expands its template and steers the focused task rather than the main session.

Commands that reach the main session's turn or history have no task equivalent, so `/compact`, `/continue`, `/model`, `/system-prompt`, `/projection`, `/extract`, the `/goal` family, the workflow commands, and MCP prompts are drawn dimmed and report their scope when run. Return to Main to use them. `/context`, `/tools`, `/skills`, `/queue`, `/review`, and the stash commands already follow the focused transcript, and `/btw` and `/catchup` ask about the focused task's conversation instead of the main one.

### Models and reasoning

Ask for a model by name and the main agent sets the `model` of its `task` call. For example, "ask opus and sol to review this change" starts one task per model in the same turn, so several models can take one request side by side without a workflow. "Review this with fable at high thinking" sets `thinking` as well.

`model` takes an exact `provider/model` name or a short name such as `opus`, `sonnet 5.5`, or `gpt-6.1-sol`. A short name looks among your [favorite models](/docs/providers/#model-jobs) first. When it matches one of them, the task runs on that favorite even when a newer model or another provider matches too, so `sonnet` runs on the Sonnet you starred. When it matches two favorites on different providers, the one on a provider the session already uses wins. Otherwise a short name resolves to the newest matching model you can use, so `opus` picks `claude-opus-5-5` and `opus 4` picks `claude-opus-4-8`. A numbered word answers to its family name too, so `qwen` finds `qwen3.8-27b` rather than one of its fine-tuned variants, which answer to their own names. Caudra first searches the models it knows without a network call, including the ones the session runs on, and asks your providers for their live model lists only when that finds nothing, for up to 15 seconds. When two providers serve a match, a provider the session already uses wins, and otherwise the call fails and names both. A name that fits several different models equally well, such as `claude` for `claude-haiku-5-5`, `claude-opus-5-5` and `claude-sonnet-5-5`, fails and lists them. A name that matches nothing fails and suggests close models. `allowed_models` and `excluded_models` limit the choice as they limit `/model`. `thinking` takes `off` or an effort level from `minimal` to `max`, and snaps to the nearest level the model supports.

A model or level set on the call wins over the profile's `subagent_model` and `subagent_thinking`, and passive subagent routing never moves a task whose model was chosen. Every result reports the model and thinking level the task ran on. A continuation keeps both, and passing a different value fails. The main agent sets them only when you ask. Set `agent.task_model_choice = false` to remove both arguments, so tasks run on the Subagent model or a profile's pin.

While the main agent can set `model`, a `# Model favorites` [reminder](/docs/context/#what-caudra-writes-on-your-behalf) lists your favorites, newest first. Each line names the model, its lane from `caudra models` (Small, Fast, or Best), the jobs you bound to it, and the thinking levels it takes, so the agent can read the names you use against them:

```
- `anthropic/claude-opus-5-5`: lane Best; jobs Chat, Subagent; thinking low–max, never off
```

Starring or unstarring a model in `/model` updates the list with your next message. A change made in another Caudra window reaches this session after a restart.

### Switch models while work runs

`/model` and `/thinking` act on the chat on screen. In the main chat, a model or level picked while a turn runs reaches that turn. In a task chat, the pick moves only that task, whether it is running or finished. Clicking the model or thinking chip in the footer does the same. In the task picker, `Ctrl+T` opens the model list for the selected task, or for Main.

The request in flight finishes on the model it started with, and the next request goes to the new one. A request that waits for a retry, a rate limit, or a spent account stops waiting and goes out at once. So a task stuck until a quota resets can continue on another provider: open it, pick another model, and it resumes. The [spent-account card](/docs/accounts/) offers **Use another model…** for the same case. A finished task keeps the pick and uses it when it is continued. A picked model becomes the one the conversation returns to after a provider move, and the next request rebuilds the prompt cache on it.

Each reply records the model and thinking level that wrote it. Where they change between two messages, a row such as `Model: anthropic/claude-opus-5-5 → openai/gpt-6.1-sol` or `Thinking: high → low` marks the place, live and in a restored session. A provider move has its own row, so no second row follows it. Messages saved before Caudra recorded the model show no row. The [message menu](/docs/sessions/#message-actions) names the model of each message.

## Shell commands

`/shells` opens the shell modal. It lists the `shell` calls that the main agent, subagents, and workflow agents made in this session, in the foreground or the background. Running commands come first, oldest first, and finished ones follow, newest first. Each row shows the first line of its command, highlighted as shell code. Background rows show the same `bg` indicator as tasks. A running row shows how long the command has run, after its [ETA](/docs/configuration/#agent) when it has one, such as `ETA ~40s · 12.3s`. A finished row ends with how long the command took. Click the shell count above the input to open the modal on the oldest running command. Commands you run with `!` or `!!` are not listed.

Press Enter or click a row to see the whole command with its owner, working directory, timeout, ETA while it runs, elapsed time, exit status, and output. A command longer than 8 KiB is shown without highlighting. Output appears as the command wrote it, with terminal control sequences escaped and no Markdown rendering. Output of a running command updates in place. Ordinary letters filter the list. Escape leaves the details, and a second Escape closes the modal without stopping anything.

`Ctrl+K` stops the selected running command, from the list or its details. Only that call is cancelled. The row shows `cancelling` until the command settles. Its owner receives a cancelled result with the output so far, and the rest of its work continues. Background shell jobs also accept `/tasks cancel <task_id>`. A command that moved to the background at the [foreground limit](/docs/sessions/#execution-policies) stays one row. Shell jobs cannot be promoted by hand or resumed.

Finished commands stay listed after a reload. See [shell history](/docs/sessions/#shell-history) for what a session keeps and how commands cut short by a crash appear.

## Workflows

Workflows are experimental. The commands here exist only with `workflows = true` under [`[experimental]`](/docs/configuration/#experimental-features).

A workflow is a script that launches subagents in phases, keeps a journal, and can be paused and resumed. Each session runs one workflow runtime. Runs continue after a normal main-turn completion. `Esc Esc` stops the main turn, background tasks, and workflows, and suppresses automatic completion turns. A run belongs to the session that started it and stays with that session when you switch to another.

New workflow run IDs use three words from the plan-name word lists after a `run_` prefix, such as `run_neat-wanted-cowbird`. A collision adds a numeric suffix. Existing run IDs remain valid, and resuming a run keeps its original ID.

`/workflows` opens the catalog: every script from the built-ins, the project's `.caudra/workflows/`, and your user config, with the ones that failed to parse listed under it. A project or user script runs only after its content digest has been trusted. `Enter` on an untrusted entry shows the digest and asks you to confirm it, and a script that changes on disk needs trusting again. `Enter` on a trusted entry fills the composer with `/workflow <name> ` so you can add the arguments.

`/workflow <name> [--agent-budget N] [args]` starts a run. Arguments written as a JSON object are handed to the script as they are. Any other text becomes its `query` and `objective`. `--agent-budget` caps how many agents the run may admit. Starting an untrusted script reports it and points you at `/workflows`. `/deep-research <query>` is `/workflow deep-research <query>`.

`/workflow` alone, or `/workflow runs`, opens the runs picker. Each run lists its phase, agents admitted, tokens used, and the agents it launched, with their state. Press `p` to pause the selected run, `r` to resume it, and `x` to stop it. `Enter` on an agent row opens that agent's transcript, the same view the [task picker](#tasks) gives. The same controls take a name from the command line: `/workflow pause <run>`, `/workflow resume <run>`, and `/workflow stop <run>`, where `<run>` is the display name shown in the picker or the run id.

The status bar shows `[wf:N]` while N runs are working, and `[wf:N+M]` once M runs are paused or out of budget and waiting on you.

A run that finishes, fails, pauses, or runs out of budget leaves a notice. When the main chat is ready, Caudra starts a turn carrying pending notices so the model can act on them. Other background work can continue. The notice names the run and its status, then the `report` string of its result or the whole result when there is none, the scratch file path when the script wrote one, and the pause message or error. Reports are cut at 8 KiB. A run revision is acknowledged after its observation is durably saved in the main history. The [headless surface](/docs/headless/#completion-context) uses the same receipt rule.

Closing Caudra interrupts every active run, and an interrupted run is over. Pause a run you mean to pick up later: resuming a paused run replays its journal and continues from the last committed phase, and work an agent had started but not committed runs again. The model reaches the same runtime through the [`workflow` module](/docs/code/#tools-reached-from-code) of the `code` tool.

## Completion goals

`/goal <condition>` asks Caudra to keep working until the conversation contains evidence that the condition is met. One goal can be active per session, and a new condition replaces the current one. Conditions are limited to 4,000 characters.

At the end of each natural work turn, a separate model call evaluates the condition against a private copy of the transcript. Background tasks, shell commands, workflows, and their result delivery must settle first. The main agent processes their results before the turn is complete. Queued user input takes priority over a goal check. The evaluator has no tools and its messages do not enter the conversation. A met goal clears itself. An unmet goal adds hidden guidance and starts another work turn. An impossible goal stops with the evaluator's reason and clears itself.

Run `/goal model` to open the Goal assignment page directly. Left unbound, Goal follows Fast. See [Model jobs](#model-jobs) for other assignments and failure behavior.

Run `/goal` without arguments to open the status panel. Its Status tab shows the condition, evaluator, elapsed time, evaluation count, spend, latest reason, and automatic-continuation limit. Use Left and Right or `-` and `+` to adjust the limit for the current session. The footer shows a compact indicator while a goal is active, and clicking that indicator opens the panel.

### The goal log

`/goal log` opens the panel's Log tab, which lists every goal the session set and every check of it, newest first. Each goal heads its own group with its condition, when it was set, how it ended (`active`, `met`, `impossible`, `cleared`, `replaced` by a new goal, or `error`), its evaluation count, elapsed time, and spend. Each check shows when it ran, its number, its status, how long it took, the evaluator model, its cost, and the start of its reason. The status is `met`, `not met`, or `impossible` for a verdict that took effect, and otherwise one of these:

| Status | Meaning |
|---|---|
| `reconsidered` | The evaluator called the goal impossible, a second opinion disagreed, and work continued |
| `failed` | The evaluator call failed. A failed call to the bound evaluator before Caudra falls back to the chat model is logged too |
| `skipped` | The [goal prescreen](/docs/configuration/#decisions) judged the goal unlikely to pass and skipped the check |
| `deferred` | Work or queued input arrived during the check, so its verdict waits for a check-in |
| `stale` | The goal was cleared or replaced while the check ran |

| Key | Action |
|---|---|
| `f` | Cycle the filter: all, verdicts, failures, then skipped and discarded |
| `y` | Copy the selected entry as text |
| Enter | Jump to the entry's row in the transcript. A narrow panel opens its detail first |
| Left / Right | Focus the list or the entry's detail |
| Tab / `1`-`2` | Switch between Status and Log |

The detail shows the check's start and end times, the evaluator's own verdict, what became of it, the full reason or error, and its tokens and cost. The transcript rows for checks that were not met, failed checks, and a goal's end come back when you resume. A session keeps its last 200 goals and 2,000 checks. The log goes when the session is deleted, and a fork starts without one.

Use `/goal clear` to stop early. `stop`, `off`, `reset`, `none`, and `cancel` are accepted in its place, without regard to case.

Goal state belongs to the session. An active goal survives resume with its condition, evaluation count, spend, elapsed time, and latest reason, and completed status survives too, while `/new` clears them. A resumed goal is status rather than a trigger: it waits for your next message and is evaluated at the end of that turn. Normal permissions still apply, so unattended goals need rules or YOLO mode that already permit the required tools.

Evaluator spend is recorded under the `goal` purpose in the lifetime ledger, billed to whichever provider served the evaluator. See [Lifetime spend](/docs/token-economy/#lifetime-spend).

Caudra defers evaluation while tracked background agents are running and starts a hidden check-in after they finish. Worker compaction can still run, but evaluator calls never compact or alter history.

Sixteen automatic continuations are allowed in one query by default. The `/goal` panel accepts a session-only limit from 0 through 100. When that safety cap or the configured turn limit is reached, Caudra returns control with the goal still active and reports this-run continuations separately from total evaluations. Send another message to resume. Evaluator errors also leave the goal active. Authentication, billing, context-limit, and unavailable-model errors clear it when retrying cannot recover.

A run also stops when its goal makes no progress for three turns in a row: the evaluator saw nothing new, a turn repeated an earlier one exactly, or the agent stopped to ask you something. Progress is read from the conversation, so work on a remote system counts once a tool result shows it. The goal stays active, and a message from you resumes it.

When the evaluator sees the goal waiting on something outside the session that changes by itself, such as a CI run or a deploy, the run ends instead and the goal is checked again later: after a minute, then twice as long each time, up to 30 minutes, for eight waits (about two hours). A turn that moves the goal resets the waits. After the eighth wait, the goal stalls as above. Waiting on you never counts as waiting: a question to you still counts toward the stall at once. A message from you ends the wait early. The wait is saved with the session, so a resumed session checks the goal when the wait is over, or right away if it already is.

One-shot headless mode accepts the same form:

```bash
caudra --print --prompt '/goal tests pass and cargo clippy is clean'
```

Headless mode waits for tracked background agents before evaluating. An impossible condition, evaluator failure, continuation cap, or turn limit produces an error result.

An SDK stream session sets and watches its goal through control requests rather than a `/goal` prompt, and reports each evaluation and outcome as a `goal` system message. See [Goals](/docs/headless/#goals) in Headless Mode.

## Context window

`/context` opens a compact summary of the active context window. Main and each task have separate prompts, tools, and transcripts. The command reports Main when Main is open, or the selected task when its transcript is open. It never adds those windows together. A task restored after restart has no request snapshot until the task is continued.

The summary shows the active model and window, estimated tokens by category, the compaction reserve, and remaining space. `/context all` adds item-level built-in tool, MCP tool, profile, memory, and skill inventories. Both views use the active provider's request projection, so eligible old retained tool results count as compact output-ID markers rather than their full canonical text.

`/projection` shows what `/context` counts: the system prompt, the tools, and every message as the provider receives it, with `r` switching to the JSON body the active provider would send. See [Provider request projection](/docs/context/#provider-request-projection).

`/tools` lists every built-in and MCP tool with its state and the rule behind that state, including tools turned off by configuration. A built-in shows its token cost. Built-ins reached through a `code` module, such as `image_generate`, are listed under `Via code` above MCP with their module, and show `via code`, or `off` with the reason, such as a missing login or configuration. An MCP tool shows `via code` or `off`, because only the `code` tool's own definition reaches the request. It previews the selected mode while Main is idle and shows the committed execution mode during an active turn. A task view uses that task's own snapshot. See [Inspect the active window](/docs/context/#inspect-the-active-window) for pending-mode behavior and [Tools](/docs/tools/) for availability rules. `g` cycles the modal through recorded activity for the session, the project, and everything ever run, with call counts, error classes, estimated result tokens, and wall clock per tool. See [Token Economy](/docs/token-economy/#what-the-tools-cost).

`/skills` does the same for skills. It lists each skill with its file, its scope, and whether its body is already in the window, then every candidate directory with the state directory precedence gave it. It reads the disk when it opens, so it works before the first request. See [Skills](/docs/skills/#where-skills-live).

Token counts are estimates. Memory and skill bodies stay on demand, and opening either report does not load them. The [memory view](/docs/memory/#the-view) and the skill name and description list count when present. Bodies count after the agent loads them. MCP tools count as the one `code` definition, and the `# MCP servers` reminder counts with the conversation that carries it.

`/usage` is the cumulative view. It totals provider-reported tokens and priced spend for completed calls across the session, and its global view shows lifetime spend. Both scopes break the work down per model, per purpose, and per provider once more than one served it, with a `hit` column for [cache hit rate](/docs/token-economy/#cache-hit-rate). A purpose says why Caudra called the model: `chat` is the conversation, and the rest, such as `title`, `goal`, `compaction`, or `memory`, is work Caudra did on your behalf. The session view counts purposes for turns. See [Context](/docs/context/) for how requests are assembled and [Token Economy](/docs/token-economy/#lifetime-spend) for the spending ledger.

Subscription quota comes from the provider's usage endpoint, which every client on the account shares and which rate-limits far sooner than chat. `/usage` marks the figures with the time they were fetched. If a refresh is refused, it keeps the last figures and counts down the provider's retry window. Until the window ends, opening `/usage` or pressing `Ctrl+R` makes no request. Click the time to refresh anyway.

## Docs

`/docs` opens this manual inside Caudra, as it was when your binary was built. The first time, it shows the contents, grouped as on the docs home page. After that it reopens where you left it. `/docs permissions` opens a page, and `/docs permissions#plan-mode` opens one section. Every form the site uses works, so a copied `https://caudra.ai/docs/...` link does too. Any other text, such as `/docs shell timeout`, opens a search for those words.

Press `/` to search every page. A section matches when it contains every word, ignoring case and matching inside longer words, and a misspelt word of five or more letters also matches the closest words in the docs. Sections with the words in their heading come first. `Enter` opens a result with the words highlighted, and `F3` and `Shift+F3` move between the highlights. `Esc` returns to the page and keeps the query for the next `/`.

`Tab` and `Shift+Tab` select a link on screen, and `Enter` follows it. A link to another page opens here, and a link out of the docs opens in your browser. `Backspace` or `[` goes back, and `]` goes forward again. `n` and `p` jump to the next or previous heading. A click follows a link or opens a contents row or a result. A drag over the page copies the [Markdown source](/docs/markdown/#copying) of what it covers, as in the transcript. While the pointer is on a link, the bottom row shows where it goes: the page and section for a link into the docs, or the address of any other link.

Most modals carry a `?` at the right of their top border. A click on it, or `F1` while the modal is open, opens the section about that modal above it, and `Esc` closes the docs and returns to the modal. In the keybindings list, `F1` closes the list instead. A link from `/changelog` into the docs also opens above the release notes.

On a terminal about 110 columns wide or more, the contents stay beside the page and mark the page and section you are reading. On a narrower one, `c` shows the contents in place of the page. Typing there filters the pages, and `Tab` or `Esc` returns to the page. The agent reads the same pages through the [`caudra-docs` skill](/docs/skills/#caudra-docs).

## Logs

`/logs` opens the structured log Caudra writes for every run. It reads only the rows on screen plus a small buffer, so the modal opens at the same speed on a 5 KB file and a 5 MB one.

New records arrive while the modal is open. Press `f` to pause that and read a fixed view, then `f` again to resume. Scrolling up pauses on its own, and jumping to the end resumes.

Press `l` to cycle the minimum level, or click the level in the footer. Press `Enter` to expand the selected record into every field, its spans, and the raw JSON, `y` to copy the record as shown, and `Y` to copy the stored line.

A record is drawn with every field it has, so a wide one runs past the right margin. Press `w` to wrap it onto as many rows as it needs, or use the arrow keys to pan across it and `Home` to come back. The hint row offers the arrows only while something is out there to reach, so their absence means the record already fits.

Press `Tab` to keep only the records sharing the selected one's narrowest id, which is its tool call, then its request, then its session. That id lands in the filter field, so it can be widened or cleared like anything else typed there. A record carrying no id says so rather than filtering to nothing.

Press `/` to filter. Each term matches as a subsequence, so `tolcal` finds `tool_call`, and a term is compared against the message, the target, the level, and each field and span value on its own. Space separates terms, and a record has to match all of them, so `provider retry` finds a retry from the provider. Filtering reads backward through the rotated files, and the footer says when it reached the oldest one or stopped at the scan limit.

A line the parser cannot read, such as a panic backtrace, is shown as it was written and treated as an error so a filter never hides it.

Prompt text and tool input are not written to the log unless you opt in. See [Telemetry](/docs/telemetry/#what-does-not). Run `caudra logs` for the same records outside the TUI, and see [Logging](/docs/logging/) for the file, its rotation, and the level.

## Requirements

`/extract` reads every message you wrote in the session, every answer you gave to a `question` call, and the reply you were answering each time, so a `fix this too` or an `ignore docker` resolves to what it meant. A long reply is cut to its beginning and end. Bare steering such as `go`, `yes`, and `commit this` is left out, and the Extract model turns the rest into the list of requirements they add up to. It reads across compactions, so a constraint stated at the start still makes the list after the summary replaced that turn. Later messages win: a changed number, name, or approach appears once, as the current position, with a `(was: …)` note when the earlier one is worth knowing. On a session too long for the model's window, the list carries the previous extraction forward. The list streams into a side window as it is written, under a line that counts what it read and names the model once the request starts. When it finishes, a line under it gives the time, context, request count, output tokens, and cost, as under a `/btw` answer. Press `y` or `Ctrl+Y`, or click `Copy`, to copy what has arrived so far, or the passage you selected. Drag over the list to select a passage, and releasing the mouse button copies it. `Ctrl+C` stops the extraction and keeps what streamed. `Enter`, `Space`, `Esc`, or `Close` closes the window. The request never enters the session's history and bills under the `extract` purpose.

The same extraction runs beside every automatic or manual compaction of the main session and lands in the summary as a `# User requirements` section, so the model keeps working from your terms after the turns that stated them are gone. The summary model is told to leave that section alone and the extractor writes it fresh each time, from the whole transcript. When the extraction fails or finds nothing, the section from the previous summary is carried forward. Set `agent.compaction_requirements = false` to compact without it. Subagents summarize their own transcripts without a requirements section.

Extract is a [model job](/docs/providers/#model-jobs) and follows Fast unless bound in `/model`.

## Modes and toggles

- **`/yolo`**: skip permission prompts for this session (deny rules still apply). The toggle survives a resume, and `--yolo` only sets the starting value. Config: `always_yolo = true`.
- **`/thinking`**: extended thinking. Optional arg: `off`, `adaptive`, an effort level (`minimal` … `max`), or a token budget number. The level is remembered across restarts. Config: `always_thinking` overrides the remembered level. The status bar names the level it resolved to, shortened to its first two letters on a narrow terminal (`[xh]` for `xhigh`). A token budget keeps every digit. A task footer names the level that task runs at, which its own model resolved and a system prompt profile may have overridden. The setting behind the chip belongs to the session, so on a task the chip is a label rather than a control.
- **`/fast`**: fast mode, a premium tier that answers quicker for more per token. Anthropic Opus sells one, and so does every GPT-6 and GPT-5.6 model. Ignored on a model without one, and unavailable on a subscription. Config: `always_fast = true`.
- **`/view`**: cycle the transcript through expanded, auto, and compact. Expanded is the default when no saved choice exists and gives each call its own card. Saved choices are respected across restarts. In auto, every card falls back to a single row except the newest one, which stays open until a newer card replaces it. In auto and expanded only calls that changed nothing can be hidden, so writes and edits stay open, though you can still click one shut in any mode, expanded included. Compact applies to every tool: every call folds to a single row, writes and edits included, and a click opens the one you want. `batch` is the one exception, because its body is the list of calls it made, and a folded row would hide all of them. Its children fold instead, each to its own row. Tools named in `ui.always_collapsed` stay a single row in every mode until you click them, which suits the lookups whose first line is already the answer. By default these are the file reads, globs, greps, and indexes, `webfetch`, `source_code_context`, `source_code_refs`, the `history` searches, reads, and session lists, `tool_output`, `skill`, `execution_environment`, `list_sessions`, `read_topic`, and `automation`, plus `memory_read`, `plan_read`, `workflow_read`, and `task_control_read`, which cover the reading calls of `memory`, `plan`, `workflow`, and `task_control` and leave their writes, starts, and controls open. A folded row says what the call found, such as a search's hits, a list's count, or a run's state. A server-qualified name matches too, so `file_read` also covers `mcp_File_read`. An open card shows as much of its body as `ui.tool_output_lines` allows for that tool, clicking shows all of it, and clicking again puts it back. A card you opened yourself stays open as the transcript grows. `shell`, `code`, and `task` are drawn differently: their body is a fixed window of `ui.scroll_card_lines` rows that follows the newest output, with a footer reporting how much sits above and below. Click inside a window to give it the wheel, or drag the bar in its last column. While the call is still running the footer names the edge it is pinned to, scrolling up pauses it and says so, and clicking that footer sends it back to the tail. Once the call has answered there is no tail left to follow, so the footer reports only how much sits either side. A write is never windowed, and a write that created a file is never abridged either, since its body is that file. Neither is a `memory` write, since its body is the note it stored. A diff, such as an edit, a patch, or an overwrite, is drawn whole until it runs long, because a diff is already only the part that changed, so `ui.tool_output_lines` bounds one only where it is raised past that point. Outside compact, `task` and `batch` keep their child rows throughout, and each child answers the same question its own card would: a child that changed something draws its body the way its own card would draw it, and every other child folds to its row until you click it. Nesting goes one body deep. A batch inside a subagent keeps a row per child, with its status and its clock, but folds its bodies away until you open one, so work arriving at the bottom of a tree cannot keep resizing everything above it.
- **Plan / build**: not a slash command. Press `Tab` in the input to toggle plan mode (plan-file writes only). Caudra opens in plan mode, or in build mode when [`ui.default_mode`](/docs/configuration/#ui) is `build`. A resumed session reopens in the mode it was left in. `/new` in an idle tab keeps that tab's mode, and a `/new` that opens a second session beside a busy one starts in the default. A toggle reaches the agent with your next message, so until you send one the status bar shows the pending switch as `[PLAN→BUILD]`. It abbreviates this to `[P→B]` when those columns preserve more useful footer detail. Each mode remembers the model it was last used with, so the toggle asks for that one too and the bar names the pair as `[claude-opus-5→claude-sonnet-5]`, keeping the provider only when the two differ there. Binding the Plan job in `/model` decides what a plan run uses on its own, and turns the swap off. Only the first switch to plan changes the tool definitions, by adding the `plan` tool. A later switch that keeps the model keeps the prompt cache, see [Switch to plan mode](/docs/configuration/#switch-to-plan-mode).
- **`/reload`**: read every config file again, run `init.lua` again, and rebuild plugins without leaving the app. It also rebuilds the tool definitions and system prompt the model sees from the current configuration. When they changed, the next request reads the whole conversation at full price, see [When Caudra rebuilds](/docs/configuration/#when-caudra-rebuilds). Most edits apply without it, see [Hot reload](/docs/configuration/#hot-reload). The `[experimental]` switches apply from startup, so changing them needs a restart.
- **`/btw`**: a side question over the conversation so far, with follow-ups in the same thread. The model answers with read-only tools. It can read, search, and index files, call `source_code_context` and `source_code_refs`, search and fetch the web, run read-only shell commands, load skills, and view images. It can list tasks and check their status, read memory notes, and read the plan the conversation works on. Its `code` snippets reach only the calls that read, such as `history`, the decision helpers, and the MCP tools a [read-only agent](/docs/permissions/#read-only-agents) may call. Caudra refuses any call that would change a file or other state, such as cancelling or guiding a task. Each call follows your [permission rules](/docs/permissions/), and its prompt shows above the `/btw` window. Approving runs the call. Denying fails only that call, and the answer goes on. A prompt from the main chat or a task also shows above the window, which stays open. A question may make 60 tool calls, where each host call in a `code` snippet counts as one. After that, Caudra refuses its calls and tells the model to answer from what it has. A question stops with an error if the model keeps calling tools for two more responses, or after more than 200,000 tokens beyond the conversation it reads. An answer that finishes past the token limit still shows. The request carries the conversation's own system prompt and tool definitions, so it still reads the [prompt cache](/docs/configuration/#the-prompt-cache). Tools read the workspace as it is now, which can differ from what the conversation saw. Spend shows under the `btw` purpose in [`/usage`](/docs/token-economy/#lifetime-spend).

  The answer streams into a side window that draws tool cards and thinking as the transcript does. Two rows at the top of the window stay in place as the thread scrolls. The first says the window is a side conversation with read-only tools. The second says where the thread forks from the conversation it reads. Before the first question it reads `Forks main when you send`. After it, it reads `Forked from main`, followed by that conversation's context use, as the status bar shows it, and the model. Once the conversation has moved on, it adds `main has moved on since`. In a task's chat the rows name the task instead of `main`. Click a card to open or fold it. The window reports elapsed time while it waits, and how much of the prompt has been prefilled when the provider says. Under each answer it shows how long the answer took, the context the last request sent, how many requests the answer made, the tokens it wrote, and the cost when the model has a price. The context figure counts once, since every request resends the conversation. Type under it and press `Enter` or click `Send a follow-up` to ask the next question, which is queued if the previous answer is still streaming. `Enter` with nothing typed closes the window. The follow-up field edits like the composer, with the keys under [Text Fields](/docs/keybindings/#text-fields). `Shift+Enter` starts a new line, and the field grows with the draft. A long paste folds into a chip, and clicking it or pressing `Enter` on it opens the paste editor. `@` completes a file and `#` a commit, and `Ctrl+V` or a pasted image path attaches an image. The files, commits, and images go to the model with the question. `↑` on the first line and `↓` on the last bring back the thread's earlier questions. `PageUp` and `PageDown` scroll the draft when it is taller than the field, and the thread otherwise. Drag over the thread or the draft to select a passage, and releasing the mouse button copies it as the transcript copies. `Ctrl+Y` copies the selection, or the whole answer when nothing is selected. `Ctrl+C` copies the selection, or the text selected in the field. With nothing selected it clears a draft, which `Ctrl+Z` brings back. With the field empty it stops a streaming answer and keeps the thread, and a question queued behind that answer goes back to the follow-up field. Otherwise it closes the window. Type `/` in the follow-up field for the commands that run there. `/new` forgets the thread and starts a new one, as `Ctrl+L` does. `/catchup` asks for a summary in the same thread. A custom command or a skill command sends its text as the question. Any other command says it does not run in `/btw`, and a line that names no command is sent as written. `Esc` or `Close` closes. Nothing enters history, and a marker in the transcript shows where the thread's view of the conversation ends.

  Closing keeps the thread in memory, one per chat, until you clear it or the session changes. Nothing is saved to disk. `/btw`, `/catchup`, or `F2` reopens it with its earlier answers, and the next question continues the same cached thread, with the earlier tool calls and their results. Closing while an answer streams leaves it running. It finishes into the kept thread, and the status bar says when it does, so press `F2` in that chat to read it. A new `/btw` in that chat waits in the follow-up field until the answer finishes, and a `/btw` in another chat stops it. Closing while the answer waits on a permission prompt stops it and withdraws the prompt, and the model never sees the stopped part. If the conversation moved on since the last answer, the window says so under that answer. The next question then reads the conversation as it stands, with the thread's last 10 questions and answers quoted ahead of it without their tool calls, and the transcript marker moves to the new cutoff. Press `Ctrl+L` or click `Clear` to forget the thread and start an empty one.

  In a task's chat, `/btw` reads that task's conversation and continues its cached prompt. A task that ran before Caudra restarted is read with the main session's prompt instead.

  Press `F2` in a chat, with no modal open, to reopen the chat's kept `/btw` thread, or to open an empty one and type the question there. It reads the conversation when you send it, not when the window opens, and leaves the composer's draft alone. In a task's chat, including a finished one, it asks about that task. If you close it with a question typed but not sent, or with a follow-up still queued, the next `F2` brings the text back until the session changes.

  While the Plan complete form is waiting, press `F2` or click `Ask /btw` to ask in the chat's `/btw` thread. `Esc` returns to the form, which keeps its selection.

  While a question form is waiting, press `F2` or click `Ask /btw` to clarify its choices. A question from a task or subagent is clarified over that task's conversation. `Esc` returns to the unchanged form and stops any streaming side response. Reopening restores the clarification thread until the form is submitted, dismissed, or cancelled.
- **`/catchup`**: a `/btw` that brings you back up to speed when you have lost track of the session, after time away or while running several at once. The answer opens with the goal and where things stand, then lists what needs you, what the agent is doing now, what is done, what was decided, and what is still open, leaving out any that are empty. Add a few words after the command, such as `/catchup the migration`, to narrow it. Follow-ups and copying work as in `/btw`, and nothing enters history.
- **`/extract`**: list every requirement the session has gathered so far. See [Requirements](#requirements).
- **`/memory`**: open the memory inspector: the view the model reads, the summary tree under each of its lines, and the notes. `Enter` on a note opens it in the [workbench](/docs/workbench/#plans-memory-notes-and-prompt-drafts) to read or edit. See [Memory](/docs/memory/#the-inspector) for its marks, modes, and keys.
- **`/learn`**: open the learning inspector: the project's [continual learning](/docs/learning/) runs, newest first, with what each changed and dropped. `↑`/`↓` pick a run and `←`/`→` a change in it. `n` runs now, `u` reverts the selected change, and `p` pauses or resumes learning for the project. See [Reviewing what it learned](/docs/learning/#reviewing-what-it-learned).

## Custom commands

You can define your own slash commands as Markdown files. Empty files are skipped.

### Discovery and priority

Your commands come from two places, and each place reads exactly one directory:

1. User: the first of `~/.config/caudra/commands/`, `~/.claude/commands/`, `~/.config/opencode/commands/` that exists
2. Project: walking from the current working directory up to the nearest `.git` root, at each level the first of `.caudra/commands/`, `.claude/commands/`, `.opencode/commands/` that exists

The `.claude` and `.opencode` directories are there so commands you already wrote for other agents keep working. A compatibility directory next to a `.caudra/commands/` is never read, even for a name only it defines. An empty `~/.config/caudra/commands/` counts as existing, so it switches the compatibility directories off.

A command written for another agent loads as-is. Caudra reads `name`, `description` and `argument-hint` from the frontmatter and ignores the rest, and it substitutes `$ARGUMENTS` only, so OpenCode positional parameters, shell injection and `@file` references stay literal text.

Levels still combine. Later sources override earlier ones when the command **name** matches (the stem of the file, or `name` in frontmatter). Because the walk goes cwd → … → git root, a command at the **repository root overrides** the same name found only under a nested cwd. Project commands override user commands. Palette names are `/project:<name>` or `/user:<name>` depending on which scope won.

With the [pstack skill](/docs/skills/#pstack) on, the palette also lists a `/pstack:<name>` command for each pstack skill you run directly. `/pstack:poteto-mode fix the flaky test` tells the agent to load `pstack/poteto-mode` and follow it for that request. The [mattpocock skill](/docs/skills/#mattpocock) and the [emil skill](/docs/skills/#emil) add a `/mattpocock:<name>` or `/emil:<name>` command for each of their skills the same way. Their own prefix keeps them apart, so a command of yours with the same name never replaces one.

Skip all of the above with `--no-commands` (see [CLI](/docs/cli/)).

### Metadata

You can add optional metadata at the top of the file between `---` lines to set `name`, `description`, and `argument-hint`:

```markdown
---
description: Review code for issues
argument-hint: <file>
---
Review $ARGUMENTS and suggest improvements.
```

### Arguments

Use `$ARGUMENTS` in the command body. It gets replaced with whatever you type after the command name. The command is treated as accepting args if the body contains `$ARGUMENTS` or you set `argument-hint`.

For example, `/project:review main.rs` replaces `$ARGUMENTS` with `main.rs`.

## Aliasing commands

To give a command another name, turn on [Lua plugins](/docs/configuration/#experimental-features). `caudra.api.run_command` runs any slash command exactly as typing it would, so an alias is a one-line handler in your `init.lua` instead of a reimplementation.

```lua
-- ~/.config/caudra/init.lua
local aliases = {
    { name = "/clear", target = "/new", description = "Alias for /new" },
    { name = "/resume", target = "/sessions", description = "Alias for /sessions" },
}

for _, alias in ipairs(aliases) do
    caudra.api.register_command({
        name = alias.name,
        description = alias.description,
        handler = function()
            local ok, err = caudra.api.run_command(alias.target)
            if not ok then
                caudra.ui.flash("could not run " .. alias.target .. ": " .. err)
            end
        end,
    })
end
```

Both names stay in the palette, because an alias adds a name without renaming or hiding the original. It works for any command listed above, plus plugin commands and MCP prompts. See [`caudra.api.run_command`](/docs/lua-api/#caudra-api-run_command) for matching and error handling, or [`caudra.ui.action`](/docs/lua-api/#caudra-ui-action) to bind a key instead of a name.

Related: [CLI](/docs/cli/) for shell flags and subcommands, [Skills](/docs/skills/) for on-demand playbooks.