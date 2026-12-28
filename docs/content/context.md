---
title: "Context"
description: "What enters the model's context and when, and where to put project knowledge."
---

The context window holds what the model can use in one request. Each token takes space and adds to the cost.

## Inspect the active window

Run `/context` or click the status bar token counter to see what Caudra would send for the open transcript. Neither `/context` view adds its report to the conversation.

| Command | What it shows |
| --- | --- |
| `/context` | Active model, window size, estimated tokens by source, compaction reserve, and space left before [automatic compaction](#when-the-window-fills) |
| `/context all` | The summary plus individual built-in tools, MCP tools, profiles, memory, and skills |
| [`/projection`](#inspect-the-projection) | The system prompt, tools, and history that `/context` counts for `Main` |
| [`/usage`](/docs/token-economy/#lifetime-spend) | Provider-reported tokens and priced spend for completed calls in the session, project, or lifetime. Repeated requests add to spend even when `/context` stays flat. |

Each task has its own system prompt, tools, and transcript. Open a task to inspect its window. After a restart, continue a restored task to get a new snapshot. Return to `Main` to inspect the main conversation.

[Estimates by source](/docs/token-economy/#watching-it-work) can differ from billed totals. After the first billed call, `Measured` shows the provider's count plus an estimate for newer material. The status bar and automatic compaction use this figure.

### Preview tools by mode

`/tools` lists every built-in and MCP tool, its state, and the rule behind it. Built-ins show a token cost. MCP tools show `via code` or `off`. Tools disabled in configuration appear only in the inventory and cost no context.

| Open transcript | Mode that `/tools` shows |
| --- | --- |
| `Main` idle | The selected `Plan` or `Build` mode for your next message |
| `Main` during a turn, including permission waits | The execution mode for that turn. A different composer selection appears as pending. |
| Task | The task's own snapshot |

- Queued messages and automatic continuations keep their original modes, tools, and permissions. The selected mode takes effect when `Main` finishes with no background work left.
- `requires a session plan` means the session has not yet entered `Plan`. Once it has a plan, profile or global rules can still disable `plan`.
- Previewing tools leaves the `/context` snapshot and execution mode unchanged. It neither creates a plan nor loads a tool.
- Press `g` to see [recorded tool activity](/docs/token-economy/#what-the-tools-cost) by session, project, and across all runs.

## What loads when

Every request pays for the starting context. Material loaded on demand enters only the `Main` or task transcript that requested it. `/context` counts what is present without loading anything else.

| Source | In the starting context | Added on demand |
| --- | --- | --- |
| System prompt | The selected [profile](/docs/system-prompts/) determines the prompt and its cost | |
| Tools | Tool definitions | Full `code` module references through `help()` |
| Files | [Instruction files](#instruction-files) | File contents, outlines, or matches through `file_read`, `file_index`, or `file_grep`. The first `file_read` in a subdirectory adds its rules. |
| Skills | Name and one description line per skill | Skill body through `skill` |
| Memory | [Note view](/docs/memory/#the-view), up to 32 KiB | Full notes through `memory` |
| MCP | [Server list](/docs/mcp/#the-server-list), about 2,000 tokens | Tool descriptions through `mcp.search()` in `code` |

## Mention a file with @

Type `@` in the composer to attach a file or directory without spending a turn on `file_read`. Type the path yourself or pick a suggestion. The popup and the `Ctrl+S` file picker both insert mentions, respect ignore rules, and skip `.git`.

| Action | Key or pointer |
| --- | --- |
| Browse paths | Arrow keys, hover to highlight, or scroll with the wheel |
| Select a path | `Enter` or click a file |
| Open a directory | `Tab` or click the directory |
| Close the popup | `Esc` |

| Written | Sent to the model |
|---------|-------------------|
| `@src/main.rs` | The whole file |
| `@src/main.rs:L42` | Line 42 |
| `@src/main.rs:L42-L88` | Lines 42 to 88 |
| `@src/` | A listing of the directory |
| `@docs/spec.pdf` | The PDF, attached to your message |
| `@"my notes.md"` | Quote a path that contains spaces |

A path must exist in the working directory to resolve. Otherwise text such as `@dataclass`, `@media`, or an email address stays text.

Caudra reads the contents once, when you send the message, and puts them in the request before your message. Later turns see the file as it was at that moment. The transcript keeps the short mention.

- Text follows `file_read` limits, binary detection, and line numbering.
- A whole-file mention counts as a read, so a later edit is blocked if the file changed in between. A line range does not count as a read.
- Vision models receive images. Missing files, binary files, and files over the [shared mention budget](#mention-a-commit-with) get short notes.
- A `.pdf` with a PDF header attaches in full, even with a line range. Repeated mentions attach it once. Without the header, normal file rules apply.
- PDFs can total 16 MiB per message and must fit the model's page limit per request. Over-limit PDFs get notes. Models without PDF support get the file name and page count.

Hover over a mention to highlight it. In the transcript, the status bar shows its path. Click to open the [workbench](/docs/workbench/) at the named lines with the file selected in the expanded explorer. In the workbench, `Ctrl+X Enter` sends the file and selected lines to the composer as a mention.

Only plain mentions in your own messages are clickable. Model replies, emphasis, code spans, and link text keep the path as text.

## Mention a commit with #

Type `#` in the composer to search recent commits by hash, subject, or author. For example, `#login` matches a login fix and `#ada` finds Ada's commits. Use the [file popup controls](#mention-a-file-with) to insert an abbreviated hash.

The popup refreshes the log each time it opens. The first load shows a spinner. Later loads show the previous results until the new ones arrive.

| Input | When it resolves |
| --- | --- |
| 7 to 40 hexadecimal characters after `#` | The hash matches a commit in the loaded log. Before the first load, only a full 40-character hash works. |
| `# Heading`, `#1234`, `#a1b2c3`, `HEAD~3`, branches, tags, or ranges | Always plain text |
| Any `#` outside a repository | Always plain text |

At send time, Caudra puts the commit before your message:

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

The file list uses git status letters: `A` added, `D` deleted, `M` modified, `R` renamed, `C` copied, `T` type changed, and `U` unmerged. The diff is not included. To see part of it, ask the model to run `git show` for that part.

File and commit mentions share 96 KiB of inline content per turn. If the commit is no longer available or the budget runs out, the model gets a short note. For `not inlined: this turn's mention budget was already spent`, send the mention in another message.

Hover over a sent hash to see the subject, author, and date in the status bar. Click to select the commit in [workbench source control](/docs/workbench/). Only hashes in your own messages are clickable. A hash the model quotes stays text.

## Instruction files

Caudra loads project instructions at session start, from the git root down to the working directory. Outside git, it checks only the working directory. Each directory contributes the first matching file in this order:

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

- In each directory, Caudra also loads `AGENTS.local.md` if present. Keep this file gitignored for personal rules. Closer directories take precedence.
- Caudra loads `~/.config/caudra/AGENTS.md` last for global preferences.
- The first `file_read` under another subdirectory loads any missing instructions there. In a monorepo, keep rules near the code they govern.

For example, with `~/repo/api` as the working directory:

```
~/repo/AGENTS.md           loaded (root)
~/repo/AGENTS.local.md     loaded (yours, gitignored)
~/repo/api/CLAUDE.md       loaded when cwd is ~/repo/api, wins over root
~/repo/web/AGENTS.md       not loaded yet...
~/.config/caudra/AGENTS.md   loaded (global)
```

Each instruction block in the system prompt identifies its path and `scope` (`project`, `local`, or `global`):

```
<instructions scope="project" path="/home/you/repo/AGENTS.md">
...
</instructions>
```

Edits take effect on your next message. To preserve the prompt cache, Caudra sends changes separately until the next [rebuild](/docs/configuration/#when-caudra-rebuilds).

| Change | What the model receives |
| --- | --- |
| Edit an instruction file | A diff against the system prompt |
| Add the first file to a session that started without instructions | The whole file |
| Restore the original text or delete a newly added file | A notice to follow the system prompt again |
| Rebuild, for example after compaction or a model switch | Current instructions in the prompt and withdrawal of any outstanding notice |

## What Caudra writes on your behalf

Caudra appends `<system-reminder>` messages to keep the cached system prompt stable. They usually appear only when something changes.

With ChatGPT sign-in on GPT-6.2 and GPT-6.3, Caudra sends its own mode changes and task restrictions as developer messages. Other reminders use your role, including updates from project files, memory, and other agents. On other providers, all reminders use your role.

| Reminder | When it arrives |
| --- | --- |
| Environment | Session start and changes to date, working directory, or model |
| Mode | First message after switching between `Plan` and `Build` |
| [Space](/docs/spaces/limits/#what-an-agent-sees) | First message in a space other than `General`, or in `General` with limits, and after the space or its limits change |
| [Instructions](#instruction-files) | First message after an edit or addition, with a withdrawal if you undo it |
| [Memory](/docs/memory/#when-the-view-changes) | First message after an external note change, with a withdrawal when the view refreshes |
| [Configuration](/docs/configuration/#what-the-model-is-told) | First message after an edit changes tools or the system prompt, with a withdrawal when they match again |
| Goal progress | While a goal runs |
| Continuation | After a nudge or compaction, to say where to resume |
| [Background work](#background-work-awareness) | Task state changes, the configured interval, or successful compaction with background work |
| [Open todos](#open-todo-items) | Before the main agent hands control back with unfinished items |
| [Todo list](#what-compaction-keeps) | After compaction, unless the preserved turns already show the current list |
| [Starting a list](#starting-a-todo-list) | After a tool round when work reaches a threshold without a list |
| [Stalled work](#stalled-work-after-compaction) | After repeated compactions without starting work |
| [Long-running shell](#long-running-background-shells) | At the configured interval, to the waiting agent |
| [Save a memory note](/docs/memory/#reminders-to-save-notes) | With few project notes, after a recovered command, a long search ending in an edit, a correction, or near compaction |
| [Autopilot](/docs/autopilot/) | When it engages and when it ends |
| [Favorite models](/docs/commands/#models-and-reasoning) | First message when the main agent can choose a task model and you have favorites. Updates follow changes to favorites or their jobs, with a withdrawal when none apply. |

A dim transcript row shows the heading. Click to read the exact text sent to the model, then click again to fold it. Mentioned file contents stay behind `@path`.

| Setting | Effect |
| --- | --- |
| `ui.show_reminders = false` | Hide reminders in the transcript. The model still receives them. |
| `ui.show_decisions` | Control [decision rows](/docs/permissions/auto-mode/#decision-rows-in-the-transcript), which the model never sees. |

Rewind and compaction treat notices differently:

- Standing reminders such as environment, mode, and instruction changes follow your message. Rewinding removes them until the next turn. Compaction restates the latest reminder if the summary replaced it, so plan rules and later mode changes still apply.
- One-time notices precede your message and survive rewind. Examples include completed tasks, `/!` output, and an MCP prompt's predefined exchange.

### Background-work awareness

The main agent sees background tasks and its own shell jobs, with IDs, short assignments, states, and counts of omitted entries. Subagents see their own commands. Their jobs do not appear as separate main assignments.

`agent.background_reminder_turns` defaults to `0`. State changes and successful compactions still refresh the snapshot. To refresh every 32 parent responses as well:

```toml
[agent]
background_reminder_turns = 32
```

- Each recorded parent response counts once, even with several tools, partial output, or reasoning alone. Child responses, summaries, and retries without a recorded response do not count.
- Snapshots accompany scheduled requests. They never wake idle chats or override `Stop`. Only [long-running shell reminders](#long-running-background-shells) can start a turn. [Reports and outcomes](/docs/sessions/background-tasks/) still trigger automatic continuation.
- After compaction, `Delegated work` gives the assignments, scope, expected results, next steps, and last observed status. The new snapshot shows current state, including work finished during compaction. Reports supply results. An empty snapshot means no active work, not that the request is complete.

### Open todo items

Before handing control back, the main agent gets at most one extra request per run to review pending or in-progress items.

```mermaid
flowchart TD
  A{Already reminded?} -->|Yes| B[Skip reminder]
  A -->|No| C{Background work running?}
  C -->|Yes| B
  C -->|No| D{Open items?}
  D -->|No| B
  D -->|Yes| E[Review list and answer again]
```

The reminder repeats the whole list, including completed and cancelled items. It asks the agent to check progress, correct the list with `todo_write`, and continue available work. Blocked items, work waiting on you, and background work can stay open. After one more answer, control returns to you whatever the list says.

- The check precedes queued prompts and automatic `/goal` checks. While background work runs, control returns without a reminder. A report starts a new run with its own check. Work that stops without a report triggers no reminder.
- Subagents, sessions with a saved plan, and agents without `todo_write` skip the check. Cancellation, failure, and the turn limit end the run as usual.
- Resuming restores the latest list, even after compaction.

To disable the reminder:

```toml
[agent]
todo_reminder = false
```

### Starting a todo list

A todo list shows progress across steps and survives compaction. If the main agent works without one, Caudra asks it to write a list when multiple steps remain or answer if only the reply remains.

Either threshold since your latest message triggers the reminder after a tool round:

| Setting | Default | Counts |
|---------|---------|--------|
| `todo_nudge_edits` | `3` | Successful file writes, edits, and patches, and tasks that do not run in plan mode, once they reach at least two files |
| `todo_nudge_rounds` | `8` | Responses that called tools, whatever the tools did. Parallel calls and a `batch` count once |

- Caudra adds the reminder to a scheduled request at most once per user request. If another reminder takes that turn, it waits until the next tool round. It never reopens an answer.
- Open items or any `todo_write` call for this request, even with an empty list, suppress the reminder. Subagents, read-only mode, and sessions with a saved plan skip it.
- With a [decision endpoint](/docs/providers/#decision-endpoints), `todo_nudge` scores whether each turn asks for multiple steps. The default `shadow` mode only records scores. In `advise`, a score at or above `decisions.thresholds.todo_nudge` allows a reminder after one change.

Set either threshold to `0` to disable it:

```toml
[agent]
todo_nudge_edits = 0
todo_nudge_rounds = 0
```

### Stalled work after compaction

By default, the second compaction without work on a request prompts the agent to act on what it knows. The reminder repeats with the current count after each later compaction until work starts.

| Mode | Counts as work | The reminder asks for |
|------|----------------------------|-----------------------|
| Build | A file write, edit, or patch, including one inside a batch. Also a task that does not run in plan mode | The first change, or delegation of it. If no change is needed, the answer. If the model is blocked, a specific question |
| Plan | Writing the plan, or asking a question | The plan with its assumptions marked, or the question that blocks it |
| Read-only task | Nothing | A report of what the task found and what it has not verified |

- Failed attempts count. Shell commands never count, even when they edit files.
- The count applies to the main agent and subagents. Each message you send and each [autopilot plan approval](/docs/autopilot/#plans) resets it.
- An idle `/compact` does not count.

Set the threshold in compactions, or use `0` to disable the reminder:

```toml
[agent]
work_nudge_compactions = 3
```

### Long-running background shells

Every 30 minutes by default, Caudra asks the waiting agent whether to keep waiting for a background command. A command waiting for input, a lock, or a server can otherwise go unnoticed until its `timeoutSec` deadline.

The reminder shows the command, elapsed time, estimate, timeout, and last 20 output lines filtered like a final result. It flags unchanged output. The agent can wait, check the command, or cancel it with `task_control` and fix the cause.

| Condition | What happens |
| --- | --- |
| Main session idle | The reminder starts a turn, like a result. |
| Waiting for your answer or automatic continuation stopped | The reminder waits until continuation is possible. |
| Subagent waiting on its own shell | The subagent receives the reminder and continues. |
| Previous reminder unread | One updated reminder waits until read or the command ends. |
| [Command moved to the background](/docs/sessions/background-tasks/#execution-policies) | The interval counts from command start. Foreground commands get no reminders. |

Each reminder costs one model request. Set the interval in minutes, or `0` to disable it:

```toml
[agent]
shell_wait_nudge_minutes = 60
```

## Four places to put knowledge

Choose where to keep project knowledge by how often the model needs it.

| | Loaded | Costs | Good for |
|---|--------|-------|----------|
| `AGENTS.md` | every session | every request | short rules: conventions, build commands, no-go areas |
| [Skills](/docs/skills/) | when the agent picks one | a description line until then | long playbooks: release process, plugin authoring |
| [Memory](/docs/memory/) | a summary view every session, a whole note on demand | the view, up to 32 KiB, on every request | gotchas the agent learns while working |
| [Commands](/docs/commands/) | when you type `/name` | nothing until invoked | prompts you keep retyping |

If `AGENTS.md` exceeds a screen, consider a skill for new material.

## Provider request projection

A projection adapts the conversation to the active model and provider for each request. The live request, `/btw`, and `/context` use this version. Its message count can be smaller than the transcript's. Switching models or providers changes what goes into the request without changing saved history.

| In the conversation | In the request |
| --- | --- |
| Older [retained results](/docs/token-economy/#retrieve-a-long-result) | An output ID replaces each pruned result. The model can read or search it with `tool_output`. |
| Complete reasoning for the original provider, model, and API | Reasoning |
| Other reasoning | Plain text without redacted reasoning or signatures |
| Assistant turn without text or tool calls | `(empty)`. After repeated empty replies, only the last empty turn and its recovery prompt remain. |
| Tool result without a call | Omitted |
| Tool call without a result | `[Tool result not available]` |
| Image sent to a model without vision | An omission note. Switching back to a vision model restores the images. |

Pruning requires `tool_output` in the request:

- Only successful retained results before your last two messages qualify. `tool_output` and `skill` results stay intact.
- The newest qualifying results stay whole until another would exceed 40,000 tokens. Caudra prunes the rest only if they total more than 20,000 tokens.

[Compaction](#when-the-window-fills) changes the live history separately.

### Inspect the projection

`/projection` shows the request as the provider receives it: the system prompt, the tools, and the history after [projection](#provider-request-projection). It covers `Main` only and takes a snapshot when it opens, so reopen it to see a newer request.

| Section in `Projection` | Contents |
| --- | --- |
| `SYSTEM` | System prompt |
| `TOOLS` | Each offered tool's name, full description, input schema, and other JSON fields |
| `#1 USER`, `#2 ASSISTANT`, and later messages | Original text with Markdown visible. Labels identify `thinking`, `redacted thinking`, `tool_use`, `tool_result`, and `image` blocks. Images show media type and size. |
| Dim header tags such as `synthetic` and `compaction summary` | Information Caudra keeps out of the request |

`Wire` shows the JSON body the active provider would send for the same messages, with the method and URL in the title. It omits headers, so no key or token appears. If the body is unavailable, the view explains why. For example, Copilot needs your first message to determine its endpoint.

The JSON is formatted for reading. Long lines do not wrap. Large base64 strings such as images or encrypted reasoning show their size on screen.

| Control | Action |
| --- | --- |
| `r` | Switch between `Projection` and `Wire` |
| `n`, `p` | Next or previous section |
| `Shift+Left`, `Shift+Right` | [Scroll sideways](/docs/keybindings/#focus) |
| Drag and release | Select and copy a passage |
| `Ctrl+A` | Select the whole displayed view |
| `y` or `Ctrl+C` with a selection | Copy the selection |
| `y` without a selection | Copy everything, including full strings, without wrapping or margin bars |
| `Ctrl+C` without a selection | Close the modal |

Both views leave running calls in the latest assistant turn open without placeholder results. A note explains that the results join the next request. Above 65,535 rows, a notice precedes the newest rows. `Ctrl+A` selects only those rows, but `y` without a selection still copies everything.

## When the window fills

Before the context window fills, Caudra replaces older turns with a summary and keeps recent turns word for word. The reserve shown in `/context` sets the compaction point without adding content or spend.

| Window | Default reserve |
| --- | --- |
| Prompt and reply share the window | 20%. The reserve grows to fit the model's output allowance, up to half the window. |
| Output allowance separate from input, as with wide Claude windows, OpenAI Coding Plan models, and Copilot prompt limits | 10% |

| Control | Effect |
| --- | --- |
| `agent.compaction_buffer` | Override either default. A shared window still reserves room for output. |
| `/compact` | Summarize early, even with automatic compaction off. |
| `CAUDRA_DISABLE_AUTOCOMPACT=1` | Disable automatic compaction. |
| `agent.compaction_instructions` | Specify what the summary should keep. |
| `agent.compaction_requirements = false` | Omit the requirements section. |

In the status bar, `300.1k/372k (81%/90%)` means 81% used and compaction at 90%. The gauge `▕████████░│▏` fills to current usage and marks the threshold with a tick. Both turn amber past the threshold.

- As space shrinks, the bar drops the gauge, threshold, counts, then the remaining figure.
- `/context` shows both percentages on `Used` and `Measured`. Counts and percentages omit zero tenths.

### What compaction keeps

Compaction preserves recent turns starting at one of your messages, up to a quarter of the usable window and at most 15,000 tokens. The usable window is the chat model's context window without the [reserve](#when-the-window-fills). Tool calls stay with their results.

A summary replaces the older turns and any earlier summary. Its maximum size is a sixteenth of the usable window, at least 2,000 and at most 10,000 tokens, so it does not grow with each compaction. The maximum is lower if the model that writes the summary cannot output that many tokens. Caudra tells the model this maximum, and keeps the whole summary if the model exceeds it.

- When space is short, the summary leaves out finished work first, then details that a file, a commit, or a note already holds. It names that file, commit, or note instead.
- The model must keep the goal, your instructions, open work, and next steps.
- To keep other details through many compactions, have the agent write them to a file or a [memory note](/docs/memory/).
- The todo list is not part of the summary. If the list has open items, Caudra adds it after the summary as a reminder, unless the preserved turns already show it.

The main session summary ends with `# User requirements`, the list of what you asked for. This list does not count toward the maximum. The Extract model uses all your messages, answers to questions, and the replies you responded to across the whole transcript. If extraction fails, the previous list carries over. Run [`/extract`](/docs/commands/#requirements) to see the list on demand.

When the chat model also handles compaction and supports prompt caching, compaction sends the conversation as the last chat request did, so it is billed at the cache-read rate. Otherwise the summary uses a shorter request without tools, with image placeholders and shorter older results. The shorter request also applies if the full conversation does not fit or produces no summary.

### Find earlier turns

The model can still find what a summary left out. In `code`, `const { hits } = await history.search(query, { scope: "session" })` searches the [stored conversation](/docs/code/#search-past-conversations), including compacted turns and subagent transcripts. `await history.read(hits[0].ref)` returns a hit in full.

Before compaction replaces turns, Caudra archives the session under `sessions/archive/<session-id>/<n>.jsonl` in the [state directory](/docs/configuration/#directory-layout).

- Caudra keeps the newest 3 archives per session, up to 32 MB. The highest number is newest.
- Read an archive with `jq` or an editor. Caudra cannot open it as a session.
- An archive refers to its images and PDFs in `media/` in the state directory rather than holding them. Pruning keeps every file an archive refers to. To keep them with an archive you copy elsewhere, copy `media/` too.

See [Token Economy](/docs/token-economy/) for costs and savings and [Configuration](/docs/configuration/) for settings.
