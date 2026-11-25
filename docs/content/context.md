---
title: "Context"
description: "What enters the model's context and when, and where to put project knowledge."
---

Everything the model knows about your project passes through one context window. Each token adds to the cost and the material the model must process. This page explains what Caudra loads, when it loads it, and where to put project knowledge.

## Inspect the active window

`/context` shows a compact snapshot of the context Caudra would send for the transcript currently open. Clicking the token counter in the status bar opens the same view. Main has one context. Each task has its own system prompt, tool set, and transcript, so opening a task and running `/context` reports that task alone. Return to Main to inspect Main. A task restored after restart has no request snapshot until the task is continued.

The summary shows the active model and window size, estimated tokens grouped by source, the compaction reserve, and the space available before automatic compaction. Once a call has been billed it also shows the size the provider measured, which is the figure the status bar draws and the one automatic compaction decides on. `/context all` adds item-level built-in tool, MCP tool, profile, memory, and skill inventories. Opening either view does not add its report to the transcript.

`/tools` lists every built-in and MCP tool with its state, token cost, and the rule behind that state. Tools turned off by configuration appear only in this inventory and cost no context.

While Main is idle, the inventory previews the selected Plan or Build mode for the next user message. During an active turn, including a permission wait, it shows the committed execution mode and labels a different composer selection as pending. A task view uses that task's own snapshot. Queued messages and automatic continuations retain their captured or committed mode, so the idle preview does not change their tools or permissions. Once Main settles with no background work left, the selected mode becomes the execution mode. Opening `/tools` does not create a plan, load a tool, or change execution mode.

The `plan` tool needs a session plan, which a session gets the first time it enters Plan. Without one, its row explains `requires a session plan`. With one, the selected profile or global restrictions can still disable it. Preview token estimates belong to the labelled tool inventory and do not replace the `/context` request snapshot.

Press `g` to leave the inventory for what those tools have actually done, counted per session, per project, and across every run. See [Token Economy](/docs/token-economy/#what-the-tools-cost).

The per-source breakdown is an estimate. Caudra counts text and images locally with one tokenizer, which is exact only for the GPT-4o and GPT-5 families, and scales the count by what it has [learned about the model's own tokenizer](/docs/token-economy/#watching-it-work) from what the provider billed. The total a provider bills for the same request can still differ. The measured line and the status bar carry the provider's own count instead, extended by a local estimate of whatever arrived after it.

`/context` shows current capacity. `/usage` shows cumulative spend:

| Command | Scope | Numbers |
|---------|-------|---------|
| `/context` | One snapshot of the active Main or task window | Local estimates for the next projected request |
| `/usage` | Completed calls accumulated across the current session | Provider-reported tokens and priced spend, with a global view for lifetime spend |

Repeated requests increase `/usage` even when the current `/context` total stays flat. See [Token Economy](/docs/token-economy/#lifetime-spend) for the spending ledger.

`/projection` shows the request that `/context` counts: the system prompt, the tools, and the history as the provider receives them. It covers Main only. See [Inspect the projection](#inspect-the-projection).

## What loads when

```
session start (paid every request)   on demand (paid when used)
──────────────────────────────────   ─────────────────────────────────
effective system prompt              file contents   file_read / file_index / file_grep
tool definitions                     skill bodies    skill tool
instruction files (AGENTS.md, ...)   memory notes    memory tool
memory view (up to 32 KiB)           subdir rules    first file_read there
skill names + descriptions           MCP tool defs   mcp.search()
                                     module pages    help() in code
MCP server list (about 2k tokens)
```

The left column is the fixed overhead of every request. A selected [system prompt profile](/docs/system-prompts/) changes the effective system prompt and its overhead. A skill contributes one description line. Memory contributes a [view of its notes](/docs/memory/#the-view) capped at 32 KiB. Your MCP servers contribute a [server list](/docs/mcp/#the-server-list) of about 2,000 tokens, which the `code` tool reaches. The bodies stay on disk until the agent asks.

The `/context` views report what currently contributes without loading deferred material to size it. MCP servers contribute their server list, and a tool's full description arrives only when `mcp.search()` returns it. A `code` module's full reference arrives only when `help()` returns it. Memory contributes its view and skills contribute their names and descriptions. A note or a skill body enters the transcript only when its tool reads it. These loads belong to the Main or task context that requested them.

## Mention a file with @

Typing `@` in the composer opens a path completion popup drawn from the same project walk as the file picker, so it honours your ignore rules and skips `.git`. Arrow keys move through the list, Enter selects a path, Tab opens a directory, and Esc closes the popup. You can also type the path yourself. Moving the pointer over a row highlights it, the wheel scrolls the list, and a click selects the row or opens a directory as `Tab` does. A file chosen in the file picker (`Ctrl+S`) is inserted as a mention too.

A mention names a file, and optionally a line range:

| Written | Sent to the model |
|---------|-------------------|
| `@src/main.rs` | The whole file |
| `@src/main.rs:L42` | Line 42 |
| `@src/main.rs:L42-L88` | Lines 42 to 88 |
| `@src/` | A listing of the directory |
| `@docs/spec.pdf` | The PDF, attached to your message |
| `@"my notes.md"` | Quote a path that contains spaces |

At send time Caudra reads each mentioned file and puts the contents in the request ahead of your message, so the model has them without spending a turn on `file_read`. The reading goes through `file_read` itself, so truncation limits, binary detection and line numbering match what the model sees when it calls the tool. An image lands as a real image when the model supports vision. A file that is missing, binary or past the per-turn budget is reported to the model as a short note rather than silently omitted.

Caudra attaches a mentioned PDF to your message, so a model that reads PDFs reads the file itself. Any other model gets a note with the file's name and page count. Caudra attaches the whole file even when the mention names lines, and attaches a file you mention twice only once. A file counts as a PDF when its name ends in `.pdf` and it has a PDF header. Caudra reads a `.pdf` file without that header the way it reads any other file. The PDFs in one message may total 16 MiB, and their pages must fit what the model reads in one request. A PDF past either limit reaches the model as a note. In a [remote workspace](/docs/remote-workspaces/), Caudra reads a mentioned PDF like any other file and does not attach it.

The transcript keeps the short `@src/main.rs:L42-L88` you typed. Contents are read once, when you send, so a later turn sees what the file said at that moment.

A mention only resolves when the path exists in your working directory. That is what keeps `@dataclass`, `@media` and an email address from being treated as files.

Caudra records a whole-file mention as a read, so a later edit is blocked if the file changed in between. A line range is not recorded, because seeing part of a file is not enough to edit the rest of it safely.

A mention is highlighted when you hover over it, like a paste label. Click it to open the file in the [workbench](/docs/workbench/), scrolled to the lines it names, with the explorer expanded to it and the row selected. `Ctrl+X Enter` in the workbench sends the file and the selected lines to the composer as a mention.

A mention you already sent stays clickable in the transcript. Hovering one puts the path in the status bar, the way a hovered link does, and clicking it opens the same workbench view. Only mentions in your own messages are clickable. A path the model writes with an `@` stays as text. A mention wrapped in emphasis, a code span, or link text also stays as text because its displayed form differs from the path you typed.

## Mention a commit with #

Typing `#` opens a completion popup over the project's recent log. The fuzzy match runs across the hash, the subject, and the author together, so `#login` finds the commit that fixed login and `#ada` finds the ones Ada wrote. The keys and the pointer behave as they do in the file popup. Picking a row writes the abbreviated hash into your message.

Typing `#` also requests the log. Caudra re-reads it each time the popup opens, so commits made during the session appear without restarting or changing directory. The read happens off the drawing thread, so the popup opens immediately. It shows a spinner the first time. On later openings it shows the previous log window until the new one arrives.

At send time Caudra reads the commit and puts it in the request ahead of your message:

```xml
<commit hash="a1b2c3d" author="Ada Lovelace <ada@example.com>" date="2024-03-11T09:41:02Z">
<subject>Fix login crash on empty session</subject>
<message>
The guard read the session before the store had it...
</message>
<files>
M src/auth.rs
A src/guard.rs
</files>
</commit>
```

The file list carries the same letters git uses: `A` added, `D` deleted, `M` modified, `R` renamed, `C` copied, `T` type changed, `U` unmerged. Diff text is not included. Ask for the parts you want and the model will run `git show` itself, which keeps a large commit from filling the window.

A `#` resolves only when the hash names a commit in the loaded log window, and the check runs against that list rather than the repository. So a `#` in prose costs nothing, and `# Heading`, `#1234` and a CSS colour such as `#a1b2c3` stay text. The hash itself must be 7 to 40 hex characters. Symbolic revisions like `HEAD~3`, branch names, tags, and ranges are not mentions, because they mean different things on different days.

Before the first window arrives, a full 40-character hash resolves without a log-window check. It is unlikely to occur by accident, and Caudra can look it up when you send the message. An abbreviation waits for the window. In a project with no repository, every `#` stays text.

Mentioned files and mentioned commits share one budget per turn, so a message carrying both cannot send more than a message carrying either. A commit past the budget, or one the log no longer holds, is reported to the model as a short note rather than dropped in silence.

A sent hash stays clickable in the transcript. Hovering one puts the commit subject, author, and date in the status bar. Clicking it opens [source control](/docs/workbench/) in the workbench with the cursor on that commit. Only hashes in your own messages are clickable. A hash the model quotes back stays as text.

In a [remote workspace](/docs/remote-workspaces/) or a [sandbox](/docs/sandboxes/), `#` works the same way. The popup uses the log that source control already read from the workspace rather than reading a repository on your machine. The same read supplies both the popup and the source control pane in one round trip. Caudra fetches the commit itself from the workspace when you send.

## Instruction files

At session start Caudra walks from the project git root down to the working directory. If there is no `.git` root, it checks only the working directory. In each directory it loads the first project instruction file it finds in this order:

| Order | File |
|------|------|
| 1 | `AGENTS.md` |
| 2 | `CLAUDE.md` |
| 3 | `.github/copilot-instructions.md` |
| 4 | `COPILOT.md` |
| 5 | `.cursorrules` |
| 6 | `.windsurfrules` |
| 7 | `.clinerules` |
| 8 | `CONVENTIONS.md` |
| 9 | `GEMINI.md` |
| 10 | `CODING_AGENT.md` |

After the match it always loads `AGENTS.local.md` from the same directory if present. Use that file for your own rules and keep it gitignored. Closer directories win on conflicts. Finally, Caudra loads the global `~/.config/caudra/AGENTS.md` for preferences that apply across projects.

```
~/repo/AGENTS.md           loaded (root)
~/repo/AGENTS.local.md     loaded (yours, gitignored)
~/repo/api/CLAUDE.md       loaded when cwd is ~/repo/api, wins over root
~/repo/web/AGENTS.md       not loaded yet...
~/.config/caudra/AGENTS.md   loaded (global)
```

Caudra loads `web/AGENTS.md` the first time `file_read` opens a file under that subdirectory. The same rule applies to any subdirectory whose instructions have not been loaded. Monorepo rules can stay next to the code they govern without adding to context until the agent works there.

Each file arrives in the system prompt wrapped in a tag naming where it came from, so your rules cannot be mistaken for Caudra's own and a file that opens with a heading cannot read as a new prompt section:

```
<instructions scope="project" path="/home/you/repo/AGENTS.md">
...
</instructions>
```

`scope` is `project`, `local`, or `global`.

Editing one of these files mid-session takes effect on your next message. The system prompt keeps the text it was built with, because rewriting it would invalidate the whole cached prefix on every save. The change reaches the model as a diff against that text instead. A session that started with no instruction files has nothing in its prompt for a diff to patch, so the first file to appear arrives whole. The system prompt takes the files in at the next rebuild, such as after a compaction or a model switch. See [When Caudra rebuilds](/docs/configuration/#when-caudra-rebuilds).

Putting a file back the way it was withdraws the announcement rather than leaving it standing. Deleting a file that appeared does the same, and so does a rebuild while an announcement is outstanding. In each case the model is told to go back to following the system prompt as written.

Put coding conventions, repo quirks, and off-limits directories in these files. Keep them short, for the reason the next section gives.

### In a sandbox

A [remote workspace](/docs/remote-workspaces/) or [managed sandbox](/docs/sandboxes/) session has two filesystems. The workspace holds the project the model works on. Your own machine holds the checkout you launched Caudra from. Caudra reads instruction files from both.

The workspace goes first, walked with the same table and the same one-per-directory rule as above. Your machine goes second, walked the same way again. `~/.config/caudra/AGENTS.md` comes last, and it always comes from your machine, because a workspace has no copy of it.

Most files arrive twice, since the host checkout usually seeded the workspace. Caudra compares the text of each host file against every workspace file, ignoring trailing whitespace, and drops the ones that already arrived. The comparison is on content rather than path, because two filesystems have no reason to agree on where a file sits.

Caudra keeps host files whose content differs from every workspace file. A common example is `AGENTS.local.md`. If you keep it gitignored as recommended above, transfers exclude it from the workspace. When a host file differs from its workspace copy, you will see both versions.

Blocks carry one extra attribute in these sessions:

```
<instructions scope="local" origin="host" path="/home/you/repo/AGENTS.local.md">
...
</instructions>
```

`origin` is `workspace` for a file the workspace supplied and `host` for one read from your machine. Local sessions have a single filesystem, so they omit the attribute and their prompts stay byte-identical across upgrades.

Read the `host` blocks with that difference in mind. Your global file describes your machine, so a rule about an installed toolchain, an absolute path, or a local binary may not hold inside the workspace. The same caution applies to any host project file, especially when you started Caudra in a directory unrelated to the workspace you attached to. Nothing checks that the two are the same project.

A declared workspace file Caudra does not recognise is skipped, and the session warns you with its path. The rest of the project context still loads. The exception is `.caudra/permissions.toml`, which fails the session outright when it does not validate, since running without the restrictions a project asked for is worse than not running.

Paths the host cannot read are skipped the same way, whether a directory it cannot list or an instruction file it cannot open. The warning names each one. Files inside an unreadable directory are missing from the context, because the host never saw them. The permission file is the exception again. The session fails when the host cannot read `.caudra` or `.caudra/permissions.toml`, and also when it cannot list the workspace root.

## What Caudra writes on your behalf

Part of what the model reads was written by Caudra rather than typed by you. These messages carry your role, because that is the only role a provider accepts for them, and each one is wrapped in a `<system-reminder>` tag so the model can tell it apart from something you asked for.

| Injected | Sent |
|----------|------|
| Environment | At session start, and again whenever the date, working directory, or model changes |
| Mode announcement | On the first message after you switch between plan and build |
| Instruction change | On the first message after you edit or create an instruction file, and again to withdraw that when you put the file back |
| Memory update | On the first message after a note changes outside this session, and again to withdraw that once the [memory view](/docs/memory/#when-the-view-changes) is taken again |
| Configuration change | On the first message after a config edit changes the tools or the system prompt the model was given, and again to withdraw that once they match again. See [What the model is told](/docs/configuration/#what-the-model-is-told) |
| Goal check-in | While a goal is running, to report progress against it |
| Continuation | After a nudge or a compaction, to say what the model should pick up |
| Background work | Before an already-scheduled main request when a task changes state or the configured response interval expires, and after successful compaction of a session with background work |
| Open todo items | When the main agent is about to hand control back while its todo list has pending or in-progress items and no background work is running, at most once per run |
| Starting a todo list | After a tool round, once per request, when the main agent has made `todo_nudge_edits` changes across files or `todo_nudge_rounds` rounds of tool calls without a todo list |
| Stalled work | After a compaction, when a request has gone through `work_nudge_compactions` compactions with no work started |
| Long-running shell | Every `shell_wait_nudge_minutes` while a background shell runs, to the agent waiting on it |
| Save what you learned | After a recovered command, a long search ending in an edit, a correction, or near compaction, while the project has few [memory notes](/docs/memory/#reminders-to-save-notes) |
| Autopilot | When [autopilot](/docs/autopilot/) engages, and again to withdraw that when it ends |
| Model favorites | On the first message once the main agent can choose a task's model and you have [favorite models](/docs/commands/#models-and-reasoning), again when they or the jobs bound to them change, and once to withdraw them when none apply |

These runtime snapshots arrive as messages, keeping the cached system prefix stable. Most are sent only when their content changes. Background-work snapshots can also repeat at a configured interval or after compaction.

The position of a reminder depends on whether another copy exists. Caudra appends standing reminders, such as the environment, a mode announcement, or an instruction change, after the message they apply to. Rewinding that message also removes the reminder because Caudra sends it again on the next turn. One-shot notices include a finished background task, the output of a `/!` command, and an MCP prompt's predefined exchange. Caudra appends them before the message so a rewind preserves them. They happened before the message, and the transcript holds their only copy.

Compaction keeps standing reminders in force. When the summarized turns hold the latest block of a kind and the turns kept after the summary hold none, Caudra restates that block after them. A planning turn that compacts midway keeps its plan rules, and switching to build afterwards is still announced.

Each one appears in the transcript as a dim row folded to its heading. Click the row to read the exact text the model was sent, and click again to fold it back. Mentioned file contents are the exception: the model gets them, and the transcript shows the `@path` you typed rather than the body behind it.

Set `ui.show_reminders = false` to keep the transcript to the conversation alone. The messages still reach the model.

Rows about what the decision engine changed are a separate kind. The model never sees them, and `ui.show_decisions` controls them. See [Decision rows in the transcript](/docs/permissions/#decision-rows-in-the-transcript).

### Background-work awareness

Caudra keeps the main agent aware of delegated work with a compact snapshot of background tasks and its own asynchronous shell jobs. It includes readable IDs, short assignments, current states, and counts for entries that do not fit. Child agents receive owner-scoped command state. Their shell jobs are not repeated as independent main-agent assignments. Snapshots read runtime state without polling tools or consuming result notifications.

Periodic refresh is disabled by default (`0`). To opt in, a conservative starting interval is 32 parent response groups:

```toml
[agent]
background_reminder_turns = 32
```

The interval counts parent response groups committed to history. A response with several tool calls counts once, as does a committed partial or reasoning-only response. Child responses, compaction summaries, and retries without a committed response do not advance the count. Set `0` to disable periodic refresh. State-change and successful post-compaction refresh remain enabled.

These snapshots accompany requests the main agent was already going to make. They do not wake an idle chat, poll on a timer, or override Stop. The [long-running shell](#long-running-background-shells) reminder is the one reminder that can start a turn. Actual task reports and outcomes retain their [automatic continuation behavior](/docs/sessions/#background-tasks).

Compaction preserves a Delegated work section with assignments, scope, expected results, and the parent's next steps. After summarization, Caudra reads runtime state again so a child that finished during compaction is not described as still running. Summary status is last observed. The host snapshot supplies current execution state, while attributed reports supply results. When nothing remains active, a clearing snapshot does not claim that the user's overall request is complete.

### Open todo items

When the main agent ends its answer while its todo list still has pending or in-progress items, Caudra holds the handoff once and sends a reminder. The reminder repeats the whole list as last recorded, including completed and cancelled items. It asks the model to check each open item against the work, correct the list with `todo_write`, and continue any work it can do now. Blocked items, items waiting on you, and background work may stay open. After one more answer, control returns to you whatever the list says.

Caudra checks the list before a queued next prompt starts and before an automatic `/goal` check, so both come after the model has answered the reminder. While a background task or shell job is still running, the answer hands control back without a reminder. That work wakes the main agent when it reports, and the run it starts is checked when it ends with nothing left running. Work that ends without a report, such as work you stop, leaves no reminder behind.

The reminder adds at most one request per run, whether you or a background report started it. Subagents never receive it. Runs that are cancelled, fail, or reach the turn limit end as they would without it. A resumed session reads its last list back from the stored transcript, including across compaction.

To turn it off:

```toml
[agent]
todo_reminder = false
```

### Starting a todo list

A todo list shows you the progress on a request that takes several steps, and compaction keeps it. Most models write one unprompted, but some start editing and never do. Once the work on a request grows past a few steps with no list, Caudra adds a reminder after the latest tool results. It asks the model to write the list if more than one step remains, or to give its answer if only that is left.

The reminder goes in when either count is reached since your latest message:

| Setting | Default | Counts |
|---------|---------|--------|
| `todo_nudge_edits` | `3` | Successful file writes, edits, and patches, and tasks that do not run in plan mode, once they reach at least two files |
| `todo_nudge_rounds` | `8` | Responses that called tools, whatever the tools did. Parallel calls and a `batch` count once |

It goes in at most once per request, and never once the model has called `todo_write` for the request, even with an empty list, or while the list still has open items. Subagents never get it, and neither does read-only mode or a session whose plan is saved. Caudra adds it to a request the model was already going to make, so it never reopens a finished answer. When another reminder went into the same request, it waits for the next tool round.

With a [decision endpoint](/docs/providers/#decision-endpoints), the `todo_nudge` feature judges at the start of each turn whether your message asks for work of several steps. It runs in `shadow` by default and only records its score. In `advise`, a score at or above `decisions.thresholds.todo_nudge` lets the reminder go in after one change.

To turn either count off, set it to `0`:

```toml
[agent]
todo_nudge_edits = 0
todo_nudge_rounds = 0
```

### Stalled work after compaction

A model that thinks at length can keep investigating until the window fills, compact, and start investigating again. Each compaction replaces what it gathered with a summary, so the loop can run for a long time without progress. When a request reaches its second compaction with no work started, Caudra adds a reminder right after the compaction and asks the model to act on what it knows.

What counts as work depends on the mode:

| Mode | Counts as work | The reminder asks for |
|------|----------------------------|-----------------------|
| Build | A file write, edit, or patch, including one inside a batch. Also a task that does not run in plan mode | The first change, or delegation of it. If no change is needed, the answer. If the model is blocked, a specific question |
| Plan | Writing the plan, or asking a question | The plan with its assumptions marked, or the question that blocks it |
| Read-only task | Nothing | A report of what the task found and what it has not verified |

A failed attempt still counts as work. Shell commands never count, so an agent that edits through the shell can still get the reminder. The count starts again at each message you send, and at the message with which [autopilot](/docs/autopilot/#plans) approves a plan. It applies to subagents as well as the main agent. The reminder repeats after every later compaction, with the current count, until work starts. A `/compact` you run while the session is idle does not count.

Set the number of compactions, or `0` to turn the reminder off:

```toml
[agent]
work_nudge_compactions = 3
```

### Long-running background shells

A command can hang: it waits for input nobody gives, for a lock, or for a server that never answers. A background shell does not hold up the turn, so the agent waiting on it may not notice until the command reaches its `timeoutSec` deadline. Every 30 minutes a background shell runs, Caudra asks the agent waiting on it whether waiting longer is still necessary.

The reminder gives the command, how long it has run, its estimate and timeout, and the last 20 lines of its output, filtered like a final result. When the output has not changed since the previous reminder, it says so. The agent then keeps waiting, cancels the command with `task_control` and fixes the cause, or checks on it first.

The reminder reaches the agent the same way a shell result does:

- A main agent that ended its turn is woken for it while the session is idle. A session waiting on your answer, or one whose automatic continuation you stopped, is woken once it can be again.
- A subagent waiting on its own shell gets the reminder and continues.
- A reminder nobody has read yet is updated in place, so one reminder waits at most. It is dropped once the command ends.

The intervals count from the start of the command, including a command that [moved to the background](/docs/sessions/#execution-policies) at the foreground limit. Commands that run in the foreground are never asked about. Each reminder costs one model request.

Set the interval in minutes, or `0` to turn the reminder off:

```toml
[agent]
shell_wait_nudge_minutes = 60
```

## Four places to put knowledge

All four end up in context, but at different times and prices:

| | Loaded | Costs | Good for |
|---|--------|-------|----------|
| `AGENTS.md` | every session | every request | short rules: conventions, build commands, no-go areas |
| [Skills](/docs/skills/) | when the agent picks one | a description line until then | long playbooks: release process, plugin authoring |
| [Memory](/docs/memory/) | a summary view every session, a whole note on demand | the view, up to 32 KiB, on every request | gotchas the agent learns while working |
| [Commands](/docs/commands/) | when you type `/name` | nothing until invoked | prompts you keep retyping |

When `AGENTS.md` grows past a screen, consider putting new material in a skill. `AGENTS.md` adds tokens to every request. A skill body adds tokens only in sessions that load it.

## Provider request projection

The request for each turn carries a projection of the session history: a copy adapted to the model and provider the request goes to. Five steps build it.

1. **Old-result pruning.** A successful tool result that Caudra [retained](/docs/token-economy/#smaller-results), from before your last two messages, becomes a marker naming its output ID, so the model can still read or search the full result with `tool_output`. The newest of those results stay whole until the next one would take them past 40,000 tokens, and pruning starts only once the rest add up to more than 20,000. Results from `tool_output` and `skill` are never pruned. The step needs `tool_output` in the request's tools, because the marker points there.
2. **Foreign-reasoning lowering.** Reasoning goes back as reasoning only to the provider, model, and API that produced it, and only when it is complete. Otherwise it is sent as plain text, and redacted reasoning and signatures are dropped, because only the provider that issued them can use them.
3. **Empty-turn filler.** An assistant turn with no text and no tool call, such as one that only reasoned, is sent with the text `(empty)`, since providers reject an empty turn. When a model stalls on empty replies, only the latest empty turn and the recovery prompt after it are sent, so the model does not take a run of them as the pattern to follow.
4. **Tool-pair repair.** Providers reject a tool call without its result and a result without its call. A result whose call is missing is dropped, and a call whose result is missing is answered with the error `[Tool result not available]`.
5. **Image fallback.** For a model without image input, each image becomes a note saying it was omitted. Switching back to a vision model sends the images again.

Each change exists only in the request. The stored session history stays intact, so the next request is projected from the original again. Compaction is separate and can rewrite the live log as described below.

The live request, `/context`, and `/btw` all use this projection. `/context` counts it rather than the raw transcript, so its message total can be smaller than the on-disk log, and changing the active model or provider can change the projection.

### Inspect the projection

`/projection` shows the conversation as the provider receives it: the system prompt, the tools, and the history after these five steps. It covers Main only. The modal takes a snapshot when it opens and holds still while you read, so reopen it to see a newer request.

The Projection view lays the request out in sections. `SYSTEM` holds the system prompt. `TOOLS` holds each tool offered in full: its name, its description as written, and its input schema and other fields as JSON. Each message follows as `#1 USER`, `#2 ASSISTANT`, and so on, with its text as written and its markdown syntax visible. Labels mark each `thinking`, `redacted thinking`, `tool_use`, `tool_result`, and `image` block, and an image shows its media type and size in place of the pixels. Dim tags on a message header, such as `synthetic` or `compaction summary`, record what Caudra knows about the message and never sends.

`n` and `p` jump to the next and previous section. Drag to select a passage, and releasing the mouse button copies it. Press `Ctrl+A` to select the whole view. With a selection standing, `y` and `Ctrl+C` copy it. With nothing selected, `y` copies the whole view as unwrapped text without the bars in the margin, and `Ctrl+C` closes the modal.

Press `r` for the Wire view, the JSON body the active provider would send for the same messages, and `r` again to go back. The title shows the method and URL. Headers are left out, and credentials travel only in headers, so no key or token appears. Caudra builds the body with the same code as the real request, using only the credentials and caches it already holds. When those are not enough yet, the view says why: Copilot, for example, learns its API endpoint from the first message you send.

The body is pretty-printed for reading rather than byte-identical to the one sent. Long lines run past the edge rather than wrapping, and `Shift+Left` and `Shift+Right` pan across them as in any [wide modal](/docs/keybindings/#focus). A long base64 string, such as image data or encrypted reasoning, is shortened on screen to its size, and `y` copies the body with every string whole.

Opened while tool calls are still running, both views leave the last assistant turn's calls open, without the placeholder results that repair would add. The Wire body then carries those calls with no results. Each view ends with a note that their results join the next request.

A view taller than 65,535 rows keeps its newest rows behind a notice that the earlier ones are left out. `Ctrl+A` then selects only the rows kept. With nothing selected, `y` still copies everything.

## When the window fills

Long sessions eventually approach the model's context limit. Caudra reserves a slice of the window (`agent.compaction_buffer`) and before running out it summarizes everything that came before the most recent turns. Those recent turns carry over word for word, up to a quarter of the usable window and at most 15,000 tokens, so the work in flight keeps its exact detail. The cut always lands on one of your messages, which keeps every tool call paired with its result. When a session compacts more than once, the earlier summary is folded into the new one rather than summarized again. `/context` shows this compaction reserve separately from occupied context. The reserve is held capacity rather than content or spend. `/compact` triggers compaction early, and `agent.compaction_instructions` steers what the summary keeps.

A main-session summary ends with a `# User requirements` section: the list of what you asked for, drawn by the Extract model from every message you wrote, every question you answered, and the reply each message was answering, across the whole transcript rather than only the turns being summarized. It runs beside the summary rather than inside it, so it costs no extra wait, and a failed extraction carries the previous summary's section forward. `/extract` shows the same list on demand, and `agent.compaction_requirements = false` turns the section off. See [Requirements](/docs/commands/#requirements).

The default reserve is 20%, because for most models the context window is the total the prompt and the response share, so the slice has to fit a whole reply. When the model may reply with more than that, the reserve grows to its output allowance, up to half the window, so compaction fires before the provider refuses a prompt that leaves no room for the reply. Where the window is an input budget instead and the output allowance sits on top of it, as with the wide Claude windows, the OpenAI Coding Plan models and the prompt limits Copilot reports, the reserve only absorbs estimation drift and drops to 10%. Setting `agent.compaction_buffer` yourself overrides both percentages, and on a shared window it still grows to the output allowance.

The reserve moves the point where compaction fires below the window, so the status bar counter names both: `300.1k/372k (81%/90%)` reads as 81% of the window in use and compaction at 90%. Exact multiples omit the empty decimal. When its row has room, a gauge in front of the counter draws the same pair as `▕████████░│▏`, filled to the share in use with a tick in the cell where compaction fires. Both turn amber once the border is behind you. A narrow terminal drops the gauge first, then the border, then the counts, then the figure itself. `/context` names the same pair on its `Used` and `Measured` lines, showing tenths when they are nonzero.

Compaction replaces the summarized turns in the session's stored history with the summary and keeps the preserved ones after it. The dropped turns are not lost: before the rewrite, Caudra writes the whole session as it stood to `sessions/archive/<session-id>/<n>.jsonl` in the [state directory](/docs/configuration/#directory-layout). It keeps the newest three per session, and at most 32 MB of them. The names count up, so the highest number is the newest.

An archive is a JSON Lines file, so `jq` or an editor reads it as it is. Caudra keeps sessions in `caudra.db` and does not open an archive as a session. Images and PDFs in an archive are references into `media/` in the state directory, named by the SHA-256 of their bytes, and prune keeps every file an archive refers to. To keep those files with an archive you copy elsewhere, copy the `media/` directory too.

The model can still find what a summary left out. In the `code` tool, `history.search(query, scope="session")` searches the whole stored conversation, compacted turns and subagent transcripts included, and `history.read()` returns an item in full. See [Search past conversations](/docs/code/#search-past-conversations).

`CAUDRA_DISABLE_AUTOCOMPACT=1` turns off the automatic compaction. A manual `/compact` still compacts.

See [Token Economy](/docs/token-economy/) for token costs and savings, and [Configuration](/docs/configuration/) for the available settings.
