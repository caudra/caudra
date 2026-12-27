---
title: "Commands"
description: "The / palette, sessions, toggles, custom commands."
---

Type `/` in the composer to open the command palette.

`Tab` completes the command up to the cursor and keeps the remaining draft as arguments. `Ctrl+Z` undoes completion.

### Cycling with Tab

`Tab` completes slash commands like the fish shell.

- One match completes the command. Multiple matches with a longer common prefix fill that prefix.
- Otherwise `Tab` inserts the highlighted row and cycles on repeat. `Shift+Tab`, `Up`, and `Down` also cycle. Moving first with `Up` or `Down` selects the starting row.
- `Enter` keeps the row without running it. Typing continues from it. `Esc` restores your original text.

### Arguments

The palette shows dimmed arguments beside each command.

- `<name>` is required, `[name]` is optional, and `a|b` lists choices. Typing a letter reveals verbs such as `/goal clear` and `/stash pop`. `/goal-c` also finds `/goal clear`.
- After a space, the first row highlights the current argument in bold. Rows describe subcommands, levels, task IDs, hooks, pages, and directories. Free text shows a dimmed placeholder. The composer previews the remaining value or argument name after the cursor.
- [`Tab`](#cycling-with-tab) completes values. `Up` and `Down` move and `Esc` closes. `Ctrl+P` shows the same rows below its argument field.
- `Enter` runs accepted values and free text as typed. For fixed choices, an invalid value uses the highlighted match, so `/thinking hg` runs `/thinking high`. Without a match, usage appears and the draft stays.

## Built-in commands

`Main only` commands affect the main turn or history. In [task chats](#tasks) they appear dimmed and report their scope instead of running.

Commands with an `Experiment` entry require that global `[experimental]` switch in `caudra.toml`. Typing a disabled command names the [required switch](/docs/configuration/#experimental-features).

The TUI offers every command below. The [web UI](/docs/serve/composer/#commands-and-mentions) and the mobile app offer `/compact`, `/continue`, and `/cd` from this list, and other [ACP clients](/docs/acp/#slash-commands) offer `/compact` and `/continue`.

| Command | Arguments | Description | Scope | Experiment |
|---------|-----------|-------------|-------|------------|
| `/link` | `[status\|on\|off\|private\|public\|pause\|resume\|<invitation>]` | Control this TUI's links, or pair with an invitation |  |  |
| `/links` |  | List this machine's paired hubs |  |  |
| `/attach` | `[address]` | Open a session another node runs in a tab |  |  |
| `/detach` |  | Close this remote tab, leaving its session running |  |  |
| `/watch` | `[guide\|interrupt\|cancel\|<commission>]` | Watch a commission's assignee read-only, or steer the commission this tab watches |  |  |
| `/move-to-server` | `[now]` | Hand this session to caudra serve and keep it open here as a remote tab |  |  |
| `/compact` |  | Summarize and compact conversation history | Main only |  |
| `/continue` |  | Resume an interrupted turn without adding a message | Main only |  |
| `/new` |  | Start a new session |  |  |
| `/incognito` |  | Open a read-only chat that disappears when you close its tab | Main only |  |
| `/help` |  | Show keybindings |  |  |
| `/usage` |  | Show token usage breakdown |  |  |
| `/context` | `[all]` | Inspect active context window usage |  |  |
| `/storage` | `[all]` | Inspect what the state directory holds |  |  |
| `/computers` |  | List this machine's computers and read the sessions kept from them |  |  |
| `/space` |  | Show your spaces and what they spent, and pause or resume them |  |  |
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
| `/peers` |  | Browse live local messaging peers | Main only |  |
| `/messages` | `[help\|approve\|reject\|inbound]` | Review held peer messages and manage this session's inbound policy | Main only |  |
| `/topics` | `[help\|subscribe\|unsubscribe\|broadcast]` | Browse peer topic messages, or change this session's topic subscriptions | Main only |  |
| `/groups` | `[help\|join\|leave\|retry\|pause\|cancel]` | List consumer groups and this session's work, join or leave a group, or retry, pause, or cancel a work item | Main only |  |
| `/hooks` | `[arm\|disarm]` | List this session's hooks, pause them, or arm and disarm one | Main only |  |
| `/sessions` | `[move\|migrate]` | Browse and switch sessions, or move them to another directory |  |  |
| `/rename` | `<title>` | Rename the current session |  |  |
| `/fork` |  | Fork the session into a new one at its latest message | Main only |  |
| `/model` | `[next\|refresh\|images]` | Switch the chat's model (a task's own in a task), assign job models, pick the image model, or check for a newer model list |  |  |
| `/providers` |  | Choose which account of the model's provider requests go to | Main only |  |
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
| `/init-lua` | `[trust\|revoke]` | Show whether the project init.lua runs, or trust or revoke its exact files |  | `lua_plugins` |
| `/restart` |  | Start Caudra again on these sessions with the same flags, such as on a new build |  |  |
| `/workbench` |  | Open the file explorer, editor and source control view |  |  |
| `/pair-phone` |  | Show a QR code to sign the mobile app in |  |  |
| `/web` |  | Open the web UI in your browser |  |  |

## Resuming after an interruption

`/continue` resumes the existing conversation without a new user message after `Esc Esc` cancels a turn or after a normal finish.

- After an interrupted tool call, work resumes from its result. After a partial reply, the transcript shows a short automatic continuation request.
- Busy or empty sessions explain why nothing resumed.
- For a subagent, a `task` call with `task_id` and no `prompt` continues its existing messages.

## Model jobs

`/model` opens `Jobs` and the model list, where selecting a model changes `Chat`.

`/goal model` opens `Goal` directly. [Providers](/docs/providers/#model-jobs) covers controls, assignments, defaults, and markers.

## Sessions

`/new` starts a session while the previous one continues working.

- `/sessions` shows `working`, `needs input`, or `idle` for each session. The status bar reports completion and input requests from background sessions.
- `/rename` changes the current name. `/fork` copies the session like [`Fork here`](/docs/sessions/#message-actions) on the last message.
- In the picker, `Ctrl+N` creates, `Ctrl+R` renames, and `Ctrl+D` deletes. Deleting the current session opens a replacement.

## Stash

`/stash` or `Ctrl+X s` saves an unsent draft and clears the composer.

The stash shares up to 50 drafts across sessions and projects, including images and `[Pasted N lines]` chips. To send prompts automatically, use the [queue](/docs/queue/).

- `/stash pop` or `Ctrl+X p` restores the newest entry. Stash any current draft before restoring.
- `/stash list` shows each entry's directory and age. `Enter` restores and removes the entry only into an empty composer. Press `Ctrl+D` twice to delete without restoring.

## Tasks

Each `task` subagent has a separate chat that survives session reloads.

| Control | Action |
| --- | --- |
| `/tasks`, `Ctrl+X a`, the task count above the input, or a task call in the main chat | Open the picker and preview any transcript, including `Main`. |
| `/tasks list` | Open or refresh the picker. Type letters to filter. |
| `/tasks status <task_id>` | Select a task and show details. Shell IDs open [Shell commands](#shell-commands). |
| `Enter` or click a row | Open the chat. On `waiting for your answer`, `Enter` opens the [deferred question](/docs/sessions/background-tasks/#deferred-questions). |
| `Esc`, `[< Main]` | Restore focus with `Esc` or click `[< Main]` to return to the main chat. |
| `/tasks background <task_id>` or `Ctrl+L` | Move an eligible task to the [background](/docs/sessions/background-tasks/) without restarting. |
| `/tasks cancel <task_id>` or `Ctrl+K` | Cancel the selected run. |

Inspection stays local without prompts or transcript messages. `Main` and finished tasks lack execution controls. Background rows keep `bg` beside the state or spinner after completion.

- Use returned [task IDs](/docs/sessions/background-tasks/#task-and-output-ids) unchanged. Descriptions produce IDs such as `tsk_implement-active-footer-chips`. Duplicates add `-2`, `-3`, and so on without changing labels. Shell IDs use safe command labels such as `tsk_shell-cargo-test` or `tsk_shell`.
- Older IDs still work for inspection, control, and continuation. A later `task` call can continue a transcript with `task_id`.
- Click a streaming task call to read the assignment as it grows. Once the task starts, press `Enter` in its composer to queue guidance for the next turn boundary. Pending guidance stays visible above the input until read.

The task composer supports `/` for the palette, `Ctrl+S` for file paths, `Ctrl+X e` for the [workbench](/docs/workbench/#plans-memory-notes-and-prompt-drafts), and `Ctrl+V` for images.

- `/project:` and `/user:` commands expand into task guidance. `/context`, `/tools`, `/skills`, `/queue`, `/review`, stash commands, `/btw`, and `/catchup` follow the focused task.
- Return to `Main` for `/compact`, `/continue`, `/system-prompt`, `/projection`, `/extract`, `/goal` commands, and MCP prompts. Main-only commands appear dimmed and explain their scope.

### Models and reasoning

When you request a model or thinking level, the main agent sets `model` or `thinking` on its `task` call.

For example, "ask opus and sol to review this change" starts both tasks in one turn. "Review this with fable at high thinking" also sets the effort.

- `model` accepts `provider/model` or short names such as `opus`, `sonnet 5.5`, and `gpt-6.1-sol`. `allowed_models` and `excluded_models` apply as in `/model`.
- [Favorites](/docs/providers/#model-jobs) take priority over newer matches. Otherwise `opus` selects the newest eligible match, such as `claude-opus-5-5`, and `opus 4` selects `claude-opus-4-8`. `qwen` matches `qwen3.8-27b`. Fine-tunes use their own names.
- Caudra checks known and current models first. Without a match, it queries live catalogs for up to 15 seconds. No match returns suggestions.
- Provider ties favor a provider the session uses, including ties between favorites. Unresolved ties list both providers. Ambiguous names such as `claude` fail and list matching Haiku, Opus, and Sonnet models.
- `thinking` accepts `off` or `minimal` through `max` and uses the nearest supported level.

Explicit choices override profile `subagent_model` and `subagent_thinking`. Automatic routing respects selected models. Results name the model and effort, and continuations reject changes to either argument. `agent.task_model_choice = false` removes both arguments and leaves the `Subagent` job or profile selection in control.

When `model` is available, a [`# Model favorites` reminder](/docs/context/#what-caudra-writes-on-your-behalf) lists favorites newest first with their `caudra models` marker (`Small`, `Fast`, or `Best`), assigned jobs, and thinking levels:

```
- `anthropic/claude-opus-5-5`: lane Best; jobs Chat, Subagent; thinking low–max, never off
```

Starring or unstarring a model in `/model` updates the list with your next message. A change made in another Caudra window reaches this session after a restart.

### Switch models while work runs

`/model`, `/thinking`, and their footer controls change the visible chat, including a running main turn or a single task.

- In the task picker, `Ctrl+T` opens models for the selected task or `Main`. Finished tasks use the selection on continuation.
- An active request finishes on its original model. The next request uses the new model and rebuilds the prompt cache. After a provider move, the conversation returns to your selection.
- Requests waiting for retries, rate limits, or exhausted provider accounts go out at once on the new model, so a task stuck until a quota resets continues on another provider. The [account card](/docs/accounts/#in-the-tui) offers `Use another model…` for the same case.

The [message menu](/docs/sessions/#message-actions) identifies each reply's model. Live and restored transcripts mark changes between replies with rows such as `Model: anthropic/claude-opus-5-5 → openai/gpt-6.1-sol` or `Thinking: high → low`. Provider moves have their own row. Older messages without model details show none.

## Shell commands

`/shells` lists this session's foreground and background `shell` calls by the main agent and subagents, excluding `!` and `!!`.

- Running commands appear oldest first, then finished commands newest first. Click the shell count above the input to select the oldest running command. Type letters to filter.
- Rows highlight the first command line and show elapsed time, `bg` for background work, and any running [ETA](/docs/configuration/#agent), such as `ETA ~40s · 12.3s`.
- Press `Enter` or click for the full command, owner, directory, timeout, ETA, elapsed time, exit status, and live output. Commands over 8 KiB lack highlighting. Output escapes terminal controls and stays plain text.
- `Esc` leaves details. Another `Esc` closes without stopping commands.
- `Ctrl+K` in either view stops only the selected command. `cancelling` stays until the owner gets cancellation and partial output. Other work continues.

Background jobs also accept `/tasks cancel <task_id>`. Moving past the [foreground limit](/docs/sessions/background-tasks/#execution-policies) keeps one row. Shell jobs cannot resume or move to the background manually. [Shell history](/docs/sessions/background-tasks/#shell-history) keeps finished commands across reloads and identifies interrupted ones.

## Completion goals

`/goal <condition>` continues work until the conversation shows that the condition holds.

One condition of up to 4,000 characters applies per session. A new condition replaces it.

- After each work turn, a separate model evaluates the transcript without tools or changes to history. Worker compaction can continue. Queued input takes priority. Background agents and shell commands must finish and the main agent must process their results before the automatic check.
- A met goal clears. An unmet goal adds hidden guidance and starts another turn. An impossible goal clears with the evaluator's reason.
- `/goal model` opens the [`Goal` assignment](#model-jobs), which follows `Fast` by default.
- `/goal` or the active footer indicator opens `Status` with the condition, evaluator, elapsed time, checks, spend, latest reason, and continuation limit. `Left`, `Right`, `-`, and `+` adjust the session limit.

### The goal log

`/goal log` opens `Log` with goals and checks grouped newest first.

- Each goal shows its condition, start, evaluation count, elapsed time, spend, and outcome: `active`, `met`, `impossible`, `cleared`, `replaced` by another goal, or `error`.
- Each check shows its time, number, status, duration, model, cost, and opening reason. Applied verdicts show `met`, `not met`, or `impossible`. Other statuses follow.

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

Details give start and end times, the verdict and outcome, full reason or error, tokens, and cost. A session retains 200 goals and 2,000 checks. Deleting a session removes its log. Forks start empty.

- `/goal clear` stops early. `stop`, `off`, `reset`, `none`, and `cancel` also work regardless of case.
- Resume restores active and completed status, condition, checks, spend, elapsed time, latest reason, and transcript rows for unmet checks, failures, and endings. `/new` clears them. A resumed goal waits for your next turn unless it has a scheduled check, which runs at once when already due.
- Unattended work still needs rules or YOLO permitting the tools. [Lifetime spend](/docs/token-economy/#lifetime-spend) records `goal` against the evaluator provider.
- Each query allows 16 automatic continuations by default. Set 0 through 100 per session. At that cap or the turn limit, control returns with the goal active. The panel separates this run's continuations from total checks. Send a message to resume.
- Evaluator errors leave the goal active. Authentication, billing, context-limit, and unavailable-model errors clear it when retrying cannot recover.
- Three turns in a row without progress pause work with the goal active until your next message. A turn makes no progress when the evaluator sees nothing new, the turn repeats an earlier one exactly, or the agent stops to ask you something. Remote progress counts once tool output shows it.
- When the goal waits on something outside the session that changes by itself, such as CI or a deploy, Caudra ends the run and checks the goal again later, for about 2 hours, before it pauses as above. Progress resets the waits. Your message ends a wait early. A question to you never counts as such a wait.

One-shot headless mode accepts the same form:

```bash
caudra --print --prompt '/goal tests pass and cargo clippy is clean'
```

Headless runs wait for background agents. Impossible goals, evaluator failures, and continuation or turn limits return errors.

[SDK streams](/docs/headless/sdk/#goals) set and monitor goals through control requests instead of `/goal` prompts. Each check and outcome produces a `goal` system message.

## Context window

`/context` estimates the active chat's window by model, category, compaction reserve, and remaining space.

`Main` and tasks have separate prompts, tools, and transcripts. A restored task gets request details when continued. Counts reflect what the provider receives, including short output IDs for eligible older results.

| Command | Report |
| --- | --- |
| `/context all` | Adds individual built-in tools, MCP tools, profiles, memory, and skills. |
| `/projection` | Shows the [provider request](/docs/context/#provider-request-projection) with prompt, tools, and messages. `r` switches to JSON. |
| `/tools` | Shows [availability](/docs/tools/), reasons, and built-in token costs, including disabled tools. `Via code` lists built-in modules such as `image_generate` above MCP. Both show `via code` or `off` with reasons such as missing sign-in. |
| `g` in `/tools` | Cycles [activity](/docs/token-economy/#what-the-tools-cost) by session, project, and lifetime with calls, error classes, estimated result tokens, and elapsed time per tool. |
| `/skills` | Reads [skill directories](/docs/skills/#where-skills-live) on open, even before a request. Shows files, scope, loaded status, and directory precedence. |

- `/tools` previews the [selected mode](/docs/context/#inspect-the-active-window) while `Main` is idle. During work it shows the active mode. Tasks show their own state.
- Reports leave memory and skill bodies unloaded. Counts include the [memory view](/docs/memory/#the-view), skill names and descriptions when present, and bodies once loaded. MCP tools count as one `code` definition. `# MCP servers` counts with the conversation.

`/usage` totals provider-reported tokens and priced spend for completed calls. Project totals include repository worktrees. Global totals cover [lifetime spend](/docs/token-economy/#lifetime-spend).

- Each scope groups by model, purpose, and provider when several served it. `hit` shows [cache hit rate](/docs/token-economy/#cache-hit-rate). The session view counts purposes per turn, including `chat` for conversation and `title`, `goal`, `compaction`, and `memory` for other work. See [Context](/docs/context/) for request contents.
- Subscription clients share a quota endpoint with stricter rate limits than chat. `/usage` timestamps figures. If refused, it retains them and counts down until `/usage` or `Ctrl+R` can retry. Click the time to refresh immediately.

## Docs

`/docs` opens the manual bundled with your Caudra release, starting at the grouped contents and later returning to your last position.

| Command or control | Action |
| --- | --- |
| `/docs permissions`, `/docs permissions#plan-mode` | Open a page or section. Copied site links such as `https://caudra.ai/docs/...` work too. |
| `/docs shell timeout` or `/` | Search all pages. Any text that is not an address starts a search. |
| `Enter`, `F3`, `Shift+F3` | Open a result with highlights, then move forward or backward through matches. `Esc` returns to the page and saves the query for `/`. |
| `Tab`, `Shift+Tab`, `Enter` | Select visible links and follow them. External links open in your browser. |
| `Backspace` or `[`, then `]` | Go back or forward. |
| `n`, `p` | Jump to the next or previous heading. |
| `c` | Show contents on narrow terminals. Type to filter pages and use `Tab` or `Esc` to return. |

Search requires every word within a section, ignores case, and matches parts of words. Misspellings of at least five letters also match nearby spellings. Heading matches come first.

- At about 110 columns or wider, contents stay beside the page and mark the current section. Click contents, results, or links to open them. Hover to see the page and section or external URL below. Drag to copy [Markdown](/docs/markdown/#copying).
- Most modals open relevant docs above them with `?` or `F1`. `Esc` returns to the modal. In the keybindings list `F1` closes the list. `/changelog` links open over release notes.
- The agent reads the same manual through [`caudra-docs`](/docs/skills/#caudra-docs).

## Logs

`/logs` shows the current run's structured log and follows new records.

| Key | Action |
| --- | --- |
| `f` | Pause or resume updates. Scrolling up pauses and jumping to the end resumes. |
| `l` | Cycle the minimum level, like clicking the footer level. |
| `Enter` | Expand all fields, spans, and raw JSON. |
| `y`, `Y` | Copy the displayed record or stored line respectively. |
| `w` | Wrap wide records. Arrows pan and `Home` returns to the start. Arrow hints appear only for hidden content. |
| `Tab` | Filter by the most specific available ID: tool call, request, then session. Edit or clear the result. A missing ID produces a notice. |
| `/` | Filter by space-separated terms. |

Each term must match a subsequence in the message, target, level, or an individual field or span value. `tolcal` matches `tool_call`. `provider retry` requires both terms. The footer reports whether the backward search reached the oldest rotated file or the scan limit.

Unreadable lines such as panic traces remain visible as raw errors. Logging prompts and tool input requires [opt-in](/docs/telemetry/#what-does-not). `caudra logs` shows the same records outside the terminal UI. See [Logging](/docs/logging/) for files, rotation, and levels.

## Requirements

`/extract` lists the session's current requirements, including those from before compaction.

The [`Extract` job](/docs/providers/#model-jobs) follows `Fast` unless assigned in `/model`. It reads your messages, `question` answers, and the replies they address, keeping the start and end of long replies. Context explains requests like `fix this too`. Bare steering such as `go`, `yes`, and `commit this` drops out.

- Later instructions win. A `(was: …)` note records useful earlier values. Long sessions carry the previous extraction forward.
- A side window streams the list below the input count and model name. Completion shows duration, context, requests, output tokens, and cost. The request stays out of history and bills under `extract`.
- `y`, `Ctrl+Y`, or `Copy` copies the selection or current output. Drag and release to copy a passage. `Ctrl+C` stops and keeps partial output. `Enter`, `Space`, `Esc`, or `Close` closes the window.

Each manual or automatic main-session compaction refreshes `# User requirements` from the full transcript. Failed or empty extractions preserve the previous section. `agent.compaction_requirements = false` disables it. Subagents omit this section.

## Modes and toggles

Session controls change permissions, model settings, and transcript display.

### Permission and model toggles

`/yolo` skips permission prompts while deny rules still apply. The session keeps the toggle on resume. `--yolo` sets only the initial value and `always_yolo = true` sets the default. A [space](/docs/spaces/#permission-mode-of-a-space) can set another default for its sessions.

`/thinking` accepts `off`, `adaptive`, `minimal` through `max`, or a numeric token budget. `always_thinking` overrides the level saved across restarts. The status bar shows the resolved level, abbreviated to two letters such as `[xh]` for `xhigh` on narrow screens, or every budget digit. Task footers show the task model's level including profile overrides.

`/fast` trades a higher token price for faster answers on Anthropic Opus and every GPT-6 and GPT-5.6 model. Subscriptions exclude it, and unsupported models ignore it. `always_fast = true` enables it by default.

### Transcript layouts

`/view` cycles transcript layouts and remembers your choice across restarts.

| Layout | Tool cards |
| --- | --- |
| Expanded (default) | Each call gets a card. |
| Auto | The newest card stays open until another arrives. Like expanded, writes and edits stay open. |
| Compact | Every call folds, including writes. `batch` keeps a row for each child. |

- Click to open or close any card. Manually opened cards stay open as the transcript grows. Folded rows summarize hits, counts, or state.
- [`ui.always_collapsed`](/docs/configuration/#ui) lists defaults that stay folded until clicked in every layout. `file_read` also matches `mcp_File_read`. `memory_read`, `plan_read`, and `task_control_read` leave writes, starts, and controls open outside compact mode.
- `ui.tool_output_lines` limits ordinary cards. Click to see all output and again to restore the limit. Writes never scroll in a window. New files and `memory` writes appear in full. Only long edit, patch, or overwrite diffs shorten, and raising the limit can show more.
- `shell`, `code`, and `task` show `ui.scroll_card_lines` rows. Click inside to scroll with the wheel or drag the right bar. The footer counts rows above and below. While running, it names the followed edge. Scrolling up pauses following and clicking the footer resumes it.
- Outside compact mode, `task` and `batch` keep child rows and show bodies for changes. Other children fold until clicked. Only one body level opens automatically. Nested batches keep each child's status and clock visible.

### Plan and build modes

`Tab` in the input toggles `Plan` and `Build`. `Plan` permits writes only to the plan file.

- Sessions start in `Plan` unless [`ui.default_mode`](/docs/configuration/#ui) is `build`. Sessions started from the web UI or the app follow the same setting. Resume restores the last mode. `/new` keeps an idle tab's mode and uses the default beside a busy session.
- Your next message applies the switch. Until then the status bar shows `[PLAN→BUILD]` or `[P→B]` when space is short.
- Each mode recalls its last model. `[claude-opus-5→claude-sonnet-5]` includes providers only when they differ. Assigning `Plan` in `/model` replaces this swap.
- Only the first switch adds `plan`. Later switches on the same model [preserve the cache](/docs/configuration/#switch-to-plan-mode).

### Reload and restart

`/reload` rereads config, reruns enabled `init.lua` scripts, and reloads plugins. If tool definitions or the system prompt change, the next request [rereads the conversation at full price](/docs/configuration/#when-caudra-rebuilds). Most edits [reload automatically](/docs/configuration/#hot-reload). Changing `experimental.lua_plugins` requires `/restart`.

`/restart` interrupts all sessions and reopens their tabs. `agent.resume_interrupted` controls resumption. `--ephemeral` refuses restarts.

- Startup flags such as `--yolo` and `--no-plugins` persist. First-session flags such as `--prompt` and `--model` do not.
- Caudra runs the updated binary at the original path, or the first `caudra` on `PATH` when started by name. If `--version` fails or takes over 5 seconds, sessions reopen with a warning explaining why.

### Incognito chat

`/incognito` opens a new [read-only tab](/docs/sessions/#incognito-sessions) in the current project. It starts without the current conversation. Closing the tab discards its messages and draft. Usage counts under `incognito`.

### Side questions with `/btw`

`/btw` opens a read-only side conversation about the current chat without adding messages to its history.

- `F2` with no modal opens or restores the thread, even for a finished task. It leaves the composer draft alone and reads the conversation when you send. Restored tasks from before a restart use the main prompt.
- The model can read, search, and index files, use `source_code_context` and `source_code_refs`, search and fetch web pages, run read-only shell commands, load skills, and view images. It can inspect tasks, memory, and the plan. `code` allows reads such as `history`, decision helpers, and [read-only MCP calls](/docs/permissions/#read-only-agents). Writes, task cancellation, and guidance fail.
- [Permission prompts](/docs/permissions/) appear above the open window, including prompts from other chats. Approval runs the call. Denial fails only that call.
- After 60 tool calls per question, including each host call in `code`, Caudra refuses more and requests an answer. Two further responses with calls or more than 200,000 additional tokens stop the question with an error. A completed answer over the token limit still appears.
- The thread reuses the [prompt cache](/docs/configuration/#the-prompt-cache). Tools see the current workspace. [`/usage`](/docs/token-economy/#lifetime-spend) records spend under `btw`.

Two fixed rows identify read-only access and the point marked in the transcript. `Forks main when you send` changes to `Forked from main` with context use and model. Later work adds `main has moved on since`. Task chats name the task instead.

The window streams thinking and tool cards. Click a card to expand or fold it. While waiting, the window shows elapsed time and available prefill progress. Each answer shows duration, last request context counted once, request count, output tokens, and available cost.

| Control | Effect in `/btw` |
| --- | --- |
| `Enter` or `Send a follow-up` | Send or queue behind a streaming answer. Empty `Enter` closes. |
| `Shift+Enter` | Add a line. The field grows with the draft and uses [text editing keys](/docs/keybindings/#text-fields). Click a long paste chip or press `Enter` on it to edit. |
| `@`, `#`, `Ctrl+V` | Complete a file or commit or attach a clipboard image. Pasted image paths work too. Attachments go with the question. |
| `↑` on the first line, `↓` on the last | Recall earlier questions. |
| `PageUp`, `PageDown` | Scroll an oversized draft, otherwise the thread. |
| Drag and release | Copy selected thread or draft text. |
| `Ctrl+Y` | Copy the selection or whole answer. |
| `Ctrl+C` | Copy selected thread or field text. Otherwise clear the draft (`Ctrl+Z` restores it), stop a streaming answer if empty, or close when idle. |
| `Stop` | Like `Ctrl+C` during streaming, keeps the thread and returns a queued question to the field. |
| `/new`, `Ctrl+L`, `Clear` | Forget this thread and start another. |
| `Esc`, `Close` | Close the window. |

Type `/` for commands. `/catchup` summarizes in this thread. Custom and skill commands send their text as questions. Other known commands report that they cannot run here. Unknown lines go unchanged.

Closing preserves one thread per chat, including unsent and queued questions, until cleared or the session changes. Threads never save to disk. `/btw`, `/catchup`, and `F2` reopen answers with previous tool calls and results.

- Closing during streaming lets the answer finish. The status bar reports completion. A new question in that chat waits in the field. Opening `/btw` in another chat stops the stream.
- Closing during a permission prompt withdraws it and stops the answer. The model never sees the stopped part.
- If the chat advances, a notice appears under the answer. The next question uses the updated conversation and quotes the last 10 questions and answers without tool calls. The transcript marker moves.

On a waiting `Plan complete` or question form, `F2` or `Ask /btw` opens clarification. `Esc` returns without changing selections. The plan form uses the chat thread. A question uses its owner's conversation and keeps a separate clarification thread until submission, dismissal, or cancellation. Returning to a question stops a streaming clarification.

`Ctrl+S`, `/summarize`, or the footer action requests a summary. `Ctrl+U` or the resulting control uses it without sending or submitting. Chat and plan actions require an answer first.

| Opened from | Action | Result |
| --- | --- | --- |
| Chat | `Summarize for chat` | `Use in chat` appends a self-contained message in your voice to the draft and closes the window. |
| Question | `Suggest an answer` | `Apply to form` selects options, fills text, adds the reason for each answer to the note, and returns to review when available. Caudra validates against the questions and options and retries once in the thread. After another mismatch, the window reports it and `Ctrl+Y` copies the answer. MCP forms and secret prompts exclude suggestions. |
| `Plan complete` | `Refine plan` | `Use` hides the form like `Refine plan` and adds revision instructions to the composer. |

### Catch up with `/catchup`

`/catchup` summarizes the conversation in `/btw` without adding history. It starts with the goal and current status, then covers anything awaiting you, ongoing and completed work, decisions, and open questions. Empty categories stay hidden. Narrow the scope with `/catchup the migration`, then follow up or copy as in `/btw`.

### Requirements, memory, and learning

`/extract` lists the session's [requirements](#requirements).

`/memory` shows the model's [memory view](/docs/memory/#the-inspector), the summaries under each line, and notes. `Enter` opens a note for reading or editing in the [workbench](/docs/workbench/#plans-memory-notes-and-prompt-drafts).

`/learn` shows [learning runs and dreams](/docs/learning/) newest first beside their changes and omissions.

- `↑` and `↓` select runs. `←` and `→` select changes. `f` filters all runs, learner runs, or dreams.
- `n` starts learning and `d` starts a dream. `u` [reverts the selected change](/docs/learning/#reviewing-what-it-learned). `p` pauses or resumes project learning.

## Custom commands

Each nonempty Markdown file in a commands directory defines a slash command.

### Discovery and priority

Caudra reads the first existing command directory at each level.

1. User: check `~/.config/caudra/commands/`, `~/.claude/commands/`, then `~/.config/opencode/commands/`.
2. Project: at each directory from the working directory up to the nearest `.git` root, check `.caudra/commands/`, `.claude/commands/`, then `.opencode/commands/`.

Compatibility directories preserve commands from Claude and OpenCode. Even an empty Caudra directory excludes sibling alternatives and their unique commands.

Caudra reads only `name`, `description`, and `argument-hint` from other agents' metadata. Only `$ARGUMENTS` expands. OpenCode positional parameters, shell injection, and `@file` references stay literal.

The filename stem or metadata `name` determines conflicts. Project commands override user commands and the repository root overrides nested directories. The palette shows the winner as `/project:<name>` or `/user:<name>`.

Managed machines list [hub library](/docs/skills/#hub-library) commands as `/hub:<name>` alongside local commands. `/user:review` and `/hub:review` can coexist. Sync replaces local edits to hub copies.

Enabled skill packs keep separate prefixes, so your commands cannot replace theirs.

| Pack | Commands |
| --- | --- |
| [pstack](/docs/skills/#pstack) | `/pstack:<name>` for directly runnable skills. `/pstack:poteto-mode fix the flaky test` asks the agent to load and follow `pstack/poteto-mode`. |
| [mattpocock](/docs/skills/#mattpocock) | `/mattpocock:<name>` |
| [emil](/docs/skills/#emil) | `/emil:<name>` |
| [knowledge-work](/docs/skills/#knowledge-work) | `/knowledge-work:<area>-<skill>`, such as `/knowledge-work:sales-call-prep` |

[`--no-commands`](/docs/cli/) skips these command sources.

### Metadata

Optional metadata between `---` lines at the start of a command file sets `name`, `description`, and `argument-hint`.

```markdown
---
description: Review code for issues
argument-hint: <file>
---
Review $ARGUMENTS and suggest improvements.
```

### Arguments

`$ARGUMENTS` expands to the text after the command name. Either that placeholder or `argument-hint` marks a command as accepting arguments.

For example, `/project:review main.rs` replaces `$ARGUMENTS` with `main.rs`.

## Aliasing commands

With [experimental Lua plugins](/docs/configuration/#experimental-features) enabled, `caudra.api.run_command` in `init.lua` runs a slash command as if you typed it.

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

The palette keeps both names. Aliases work for built-ins, plugin commands, and MCP prompts. See [`caudra.api.run_command`](/docs/lua-api/#caudra-api-run_command) for matching and errors or [`caudra.ui.action`](/docs/lua-api/#caudra-ui-action) for keybindings.

Related: [CLI](/docs/cli/) for shell flags and subcommands, [Skills](/docs/skills/) for on-demand playbooks.