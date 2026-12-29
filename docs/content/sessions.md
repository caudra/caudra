---
title: "Sessions, forks, and revert"
description: "Resume, fork, search, move, and clean up sessions, and revert chat or file changes."
---

A session is one conversation with Caudra. Caudra saves it in the session database, `caudra.db`, so you can resume, fork, search, move, or revert it later.

## Session lifecycle

Caudra saves a session once it holds something worth keeping. One Caudra runtime owns the session while it is open, and retention can trim or forget it once it is closed.

```mermaid
stateDiagram-v2
  state "Open, not saved" as unsaved
  state "Open" as open
  state "Closed" as closed
  state "Interrupted" as interrupted
  state "Trimmed to transcript" as trimmed
  [*] --> unsaved : start Caudra
  unsaved --> [*] : quit
  unsaved --> open : prompt, draft, or queued message
  open --> closed : exit
  open --> interrupted : crash, kill, or quit mid-turn
  interrupted --> open : reopen
  closed --> open : reopen
  closed --> trimmed : trim
  trimmed --> open : reopen
  closed --> [*] : forget
  trimmed --> [*] : forget
```

These sections cover the states in detail:

- [Active sessions](#active-sessions) covers when Caudra saves a session and which process owns it.
- [Resuming after a restart](#resuming-after-a-restart) covers work that a crash, a kill, or a quit cut off.
- [Retention](#retention) covers trimming and forgetting.

## Session history and the head

Caudra stores a conversation as parent-linked items, and the session head selects the active path through them. User prompts, assistant text, reasoning, tool calls, and tool results are separate items.

```mermaid
stateDiagram-v2
  state "Head on the newest item" as newest
  state "Head moved back" as reverted
  [*] --> newest
  newest --> newest : new item
  newest --> reverted : revert
  reverted --> reverted : revert again
  reverted --> newest : unrevert or new prompt
```

Moving the head deletes nothing. The abandoned path stays stored for `Unrevert` and for later forks. A new prompt after a revert starts a new branch from the head, as [Conversation revert](/docs/sessions/revert/#conversation-revert) describes. Forking leaves the head where it is and gives the child session a path of its own, as [Fork boundaries](#fork-boundaries) describes.

## Active sessions

An active session is a session that a Caudra runtime has open. One runtime can own a session ID at a time.

- Opening a session that another Caudra process owns fails before the agent starts or executes tools.
- Sessions with different IDs can run together, including background tabs in one TUI.
- Caudra releases ownership on normal exit, process termination, or a crash. A running process that has stopped responding still owns its session.
- You can still fork an active session, because the child gets a new ID.
- Caudra records a session once it holds something worth keeping, such as a prompt, a typed draft, or a queued message. Starting Caudra and quitting leaves no session behind, so the picker and `caudra --continue` skip it.
- A session that ran under [autopilot](/docs/autopilot/#resume) resumes engaged, with the budget it has used. So does a session that [moved](#moving-sessions-to-another-directory) to another directory.

On Linux and macOS, a browser signed in to the web server can move a session that a TUI holds to the server, as [Move a session to the server](/docs/serve/composer/#take-over-a-session) describes. While the server holds the session, `caudra --session <id>` reports the session in use. Other programs that hold a session, such as `caudra acp`, cannot be asked to let go of it.

## Agent messaging {#cross-session-messaging}

Sessions and persistent agents on your linked machines can message each other and commission work. Scripts and webhooks can message them too. See [Agent messaging](/docs/messaging/).

## Background tasks

Tasks and shell commands can return an admission receipt while work continues, and the session delivers their reports and results to the agent that owns the work. See [Background tasks](/docs/sessions/background-tasks/).

## Resuming after a restart

When Caudra stops while a session is working, the next open of that session picks the work back up. A crash, a kill, and quitting mid-turn all count. Reopen the session with `caudra -c`, `caudra --session <id>`, or the session picker.

Caudra resumes this work:

- The main turn, when one was running. It continues from its saved transcript.
- Every agent task the main chat started, foreground or background. Each task keeps its task ID and continues from the transcript it saved while it ran. A task that ran in the foreground resumes in the background, and its result arrives as a report.

Caudra does not rerun shell commands or repeat questions. A shell command that was running when Caudra stopped gets a result that names the command and its directory and says its outcome is unknown. Processes the command detached may still be running.

Edge cases:

- A task that cannot restart, for example because its [space](/docs/spaces/limits/) now blocks the `task` tool, sends the main chat a report that says why.
- A task that had finished, but whose result an earlier version lost to a busy database, is delivered once from its saved transcript.
- Automatic wakes that the lost result stopped are turned back on. Wakes you stopped yourself stay stopped.

### The resume reminder

Each resumed agent first reads a reminder titled "Resumed after interruption". The reminder lists what was cut off and asks the agent to check what the interrupted work changed, such as files, git status, and detached processes, before it carries on.

- A task's reminder lists its own interrupted jobs, which the task continues itself.
- When the main chat had already ended its turn and was waiting on tasks, the main chat reads its reminder with the first report a resumed task sends.

In the TUI, the main chat's reminder shows as one row that names what resumed, for example `Resumed after interruption: main turn, 2 tasks`. Click the row to read the full reminder the agent got.

- The row shows even when `[ui] show_reminders` is off.
- With `[ui] show_reminders` on, the default, an `[Interrupted: Caudra shut down]` row above it marks where the shutdown cut the turn off.
- Both rows stay after you reopen the session.
- Press `Esc` to stop the resumed turn like any other turn.

### `[agent] resume_interrupted`

`[agent] resume_interrupted` in `caudra.toml` sets what reopening a session does with interrupted work. The same setting decides whether a turn that a [paused space](/docs/spaces/#pause-a-space) or a [spent budget](/docs/spaces/limits/#set-a-budget) stopped goes on by itself.

| Value | Behavior |
| --- | --- |
| `auto` (default) | Resume at once. |
| `ask` | Show what was interrupted. `/continue` resumes it, and a new prompt leaves it. |
| `off` | Show what was interrupted. The main chat reads the reminder with its next turn. |

`auto` asks instead of resuming when a check finds a reason to wait.

```mermaid
flowchart TD
  A[Session reopens with interrupted work] --> B{Anything to resume?}
  B -->|no| T[Show what was interrupted]
  B -->|yes| C{resume_interrupted}
  C -->|off| T
  C -->|ask| K[Show it and offer /continue]
  C -->|auto| D{Same resume crashed before?}
  D -->|yes| K
  D -->|no| E{Stopped more than resume_max_age_hours ago?}
  E -->|yes| K
  E -->|no| F{Automatic wakes suppressed?}
  F -->|yes| K
  F -->|no| R[Resume at once]
```

- There is something to resume when a main turn or an agent task was running, or when the main chat was waiting on background work. Otherwise Caudra only shows what was interrupted, whatever the setting.
- The crash check stops a crash loop. When a resume of the same work already crashed once, Caudra asks before it tries again.
- `resume_max_age_hours` defaults to `24`.

### Resume in ACP and headless runs

ACP clients get the same task resume when they load a session. The main turn waits for the next prompt, which carries the reminder. The `session/load` response lists what was cut off in `_meta.caudra.interrupted`:

| Field | Holds |
| --- | --- |
| `main` | Whether a turn was running |
| `tasks` | The task IDs of the agent tasks the main chat started |
| `resumed` | Whether those tasks restarted and the next run resumes the turn |

Headless `caudra -p -c` shows the reminder to the model with the prompt and resumes nothing.

## When a model refuses to answer

A provider can decline a request that its safety checks flag, even in the middle of a reply. The turn then ends, and the chat shows `The model refused to answer` with the provider's reason if it gave one. The row is still there after you reopen the session, unless you went on with `/continue`.

- Caudra leaves the refusal and the unfinished reply out of later requests. The web UI and the Android app show the unfinished text until you open the session again.
- Subagents and background commands keep running, and their results still reach the chat.
- A subagent that is refused fails, and the agent that started it reads the reason.
- With a [completion goal](/docs/commands/#completion-goals) set, Caudra keeps working on the goal and stops after five refusals in a row.

The model often refuses the same conversation again. You can continue in one of two ways:

- Switch to another model with `/model` and send `/continue`. The new model goes on where the turn stopped.
- [Revert the conversation](/docs/sessions/revert/#conversation-revert) to your last prompt and reword it.

## Titles

Caudra names a new session from its first prompt at once, then asks the Title job for a better name.

1. Caudra trims the first prompt to 100 characters at a word boundary and uses it as the title, so the session picker can find the session before the first reply arrives.
2. While the turn runs, the Title job asks its resolved model for a better name and replaces the trimmed text in place.

Rules:

- The title request runs apart from the turn and never delays a reply. A failure or timeout leaves the trimmed title in place.
- Caudra generates a title once per session, on the first prompt only.
- When the Title job has no binding of its own, it follows the Fast job. Choose its assignment from the `Title` row in `/model`, as [Model jobs](/docs/providers/#model-jobs) describes.
- Caudra never overwrites a title you set yourself. Renaming through the session picker, the Lua API, a fork, or the [web server's API](/docs/serve/api/#pin-archive-and-rename) marks the title as yours, and Caudra drops a generated name that arrives afterwards.
- Set `agent.generate_titles = false` to keep the trimmed prompt and skip the request.

### Tab names

Caudra sets the terminal window title to the title of the focused session. Most terminals, and [Orca](/docs/worktrees/#orca-integration), show the window title on the tab until you name the tab yourself.

- Caudra updates the window title when the session gets a new title or you switch to another session.
- A session without a title yet leaves the previous window title in place.
- On exit, a terminal with a title stack gets back the title it had before Caudra started.
- Once a plugin sets the window title with `caudra.ui.set_window_title`, Caudra stops setting it for the rest of the run.

[Herdr](/docs/worktrees/#herdr-integration) labels a tab with its number rather than with the window title of the program in it. Inside a Herdr pane, Caudra leaves the window title alone and names the Herdr tab instead:

- Caudra renames the tab to the session title while the tab still shows its number.
- When the session title changes, Caudra renames the tab again if the tab still shows the title Caudra gave it. A name you gave the tab stays.
- Herdr cannot give a tab its number back, so the tab keeps the last title after Caudra exits.
- A later Caudra in that tab treats a tab named after its own session as its own, as happens after Herdr restores the pane.

## Pinned and archived sessions

Pinned sessions stay at the top of the session picker, and archived sessions stay in it with a mark.

- The session picker lists pinned sessions right after the current one, in their pin order, and marks them `pinned` before their age, such as `pinned · 1h`.
- The picker marks archived sessions `archived`.
- [`caudra storage pin <ID>`](/docs/cli/subcommands/#caudra-storage) pins a session and places it after the other pinned sessions.
- The [web server](/docs/serve/api/#pin-archive-and-rename) pins, orders, archives, and renames sessions too, and its sidebar leaves archived sessions out. The TUI reads the same `caudra.db`, so what a browser changes shows the next time the picker opens.
- [Retention](#retention) always keeps a pinned session.

## Search past sessions

The search modal finds text in the open chat, in this project's saved sessions, or in every saved session on this machine. One modal holds the three tabs.

| Tab | Searches | Matching |
| --- | --- | --- |
| `This chat` | The open transcript as it is drawn | Fuzzy, live. The transcript scrolls behind the modal to the selected match, and `Esc` puts it back |
| `Project` | Saved sessions of this checkout and its linked worktrees | Whole words, ranked by relevance |
| `All projects` | Every saved session on this machine | Whole words, ranked by relevance |

| Key or command | Action |
| --- | --- |
| `Ctrl+F` | Open the search on `This chat` |
| `/search [words]` | Open the search on `Project`, with the words already typed |
| `/search chat`, `/search all` | Open the search on `This chat` or `All projects` |
| `Tab`, `Shift+Tab` | Move between tabs and keep the query |
| `Alt+1` to `Alt+3` | Jump to a tab |
| `Shift+↑`, `Shift+↓` | Scroll the preview |
| `Ctrl+S` | Switch between best and newest first |
| `Ctrl+R` | Turn reranking off for keyword order, and on again |
| `Enter` | Go to the selected match |

The `Project` and `All projects` tabs list each match with its session, project, and age. A preview pane shows the selected item in full with its neighbours.

- The modal drops the preview when the terminal is too narrow for both panes.
- The wheel or the scrollbar scrolls the pane under the pointer without moving the selection.
- Dragging over text selects and copies it within the pane where the drag started.
- On every tab, the end of the query row shows the selected match and how many are listed, with `+` while another page can still load.

Words can carry filters: `kind:user`, `kind:tool_result`, `tool:shell`, `since:7d`, `since:12h`, `until:2026-10-01`. A filter that does not parse stays a search word. A quoted phrase matches as a phrase.

With a [decision endpoint](/docs/providers/#decision-endpoints) active and the `history_search` feature set to `enforce`, Caudra reranks a query once you stop typing for a moment, as [Decisions and reranking](/docs/code/#decisions-and-reranking) describes for the `code` tool. Keyword results show first, and the reranked list replaces them with the selection kept on the same match. Matches the engine judged unrelated are hidden and counted on the status line. Once you have a second [space](/docs/spaces/), Caudra reranks a query only while every match is from the space of the open session.

`Enter` goes to the match:

- In this session, the transcript scrolls to the item and marks it until the next key. An item the transcript does not draw, such as a compacted one, lands on the nearest message before it. A match inside a task opens that task's transcript.
- In another session, Caudra opens that session, moving to its directory as [`/cd`](#moving-sessions-to-another-directory) would when it works elsewhere, and then scrolls to the item. Inside Herdr or Orca, a session in another checkout resumes in its own pane, without the scroll.

An [ephemeral session](#ephemeral-sessions) can still search its own chat, and its history tabs say why they are empty.

## Search index

The search index is what the [history search](#search-past-sessions) and the `code` tool's [`history` module](/docs/code/#search-past-conversations) use to find stored conversations.

- A saved session becomes searchable shortly after it is saved, in the TUI, headless, and ACP sessions alike.
- Forgetting a session removes it from the index.
- A trimmed session keeps its conversation, so it stays searchable.
- An ephemeral session is never indexed.

## Message actions

Message Actions is the menu for one message in the transcript. Click `⋮` in the gutter beside a prompt, a reply, reasoning, or a tool call to open it. Right-clicking the message also works when the terminal forwards the click. Clicks in the message body still select text, expand reasoning, and interact with tool output.

The top of the menu shows details of the message:

- The first line says when the message was sent, or when the tool call started, with its date when that was not today.
- A tool call that ended a model request also shows the request's tokens and cost, such as `136k↑ 872↓ $0.055`. Usage shows only for requests made since the session was opened. Card headers show neither the time nor the usage.
- For a reply, reasoning, or tool call, the next line names the model that wrote it and the thinking level its request carried, such as `anthropic/claude-opus-5-5 · thinking high`. A model without thinking levels shows only its name. Messages saved before Caudra recorded the model have no model line. See [Switch models while work runs](/docs/commands/#switch-models-while-work-runs) for the rows that mark a change.

In the main chat, the menu offers these actions:

| Action | Effect |
| --- | --- |
| `Fork here` | Creates and focuses a new session. Inside Herdr or Orca it opens in a new tab there, as [Forks in Herdr and Orca](#forks-in-herdr-and-orca) describes |
| `Revert both` | Moves the conversation head and reverts the file changes recorded after the message |
| `Revert conversation` | Moves only the conversation head |
| `Revert files` | Reverts only the recorded file changes |
| `Unrevert` | Puts back the head and the files from before the revert |

Rules:

- `Revert both` and `Revert files` appear only when a [file revert](/docs/sessions/revert/#file-revert) can run from that message. Otherwise the menu title says why.
- Revert and unrevert require every live session in the workspace to be idle. Active shell commands and subagents also block them.
- Forking never starts a model request.
- A message from the turn that is still running shows its details at once, and its actions once the turn is saved.
- A subagent's transcript has the same `⋮` on its messages, with the details and no actions, because fork and revert work from the main chat.

### Fork without the menu

`/fork` forks the current session without Message Actions.

- When the session is idle, the child gets the whole conversation, including a last prompt that got no answer.
- While a turn is running, `/fork` forks at the prompt that started the turn. The child stops before that prompt and gets it in its composer, and the running turn carries on in the parent.
- A prompt you send to steer the turn counts as a new prompt, so the fork stops before it.
- With no message to fork at, `/fork` says `Nothing to fork yet`.

## Fork boundaries

The item you fork at decides where the child session's history ends and what its composer holds.

| Selected item | New session history | Composer |
| --- | --- | --- |
| User prompt | Stops before the prompt | Prompt text and images restored for editing |
| Assistant text | Includes the selected text item | Empty |
| Reasoning | Includes the selected reasoning item | Empty |
| Completed tool | Includes the call and result | Empty |
| Incomplete tool call | Includes the call, and history repair supplies an unavailable result | Empty |

The child copies some of the parent's state and starts the rest clean:

| Part | In the child |
| --- | --- |
| Session ID | New |
| Title | Such as `Original title (fork #1)` |
| Conversation | The selected ancestor path |
| Tool outputs and subagent histories | Those the selected path reaches, copied |
| Model and execution settings | Copied, including the permission mode (Ask, Auto, or YOLO). The mode stays with the child when it opens in another tab or moves to another worktree |
| [File change records](/docs/sessions/revert/#file-revert) | The parent's records, without copies of file data, so the child can revert files too |
| [Plan](/docs/tools/#plan) | A copy of its own, ready to implement if the parent's was. If the copy fails, the child starts without a plan and Caudra shows a warning |
| Usage totals, goals, queues, pending revert state, and conversation permission rules | Start clean |
| [Hooks](/docs/hooks/#storage) | Start clean. The child copies none of their registrations, args, state, or firings |
| [Autopilot](/docs/autopilot/) | Disengaged, with an empty decision log |

Subtasks differ from forks you create. Subtasks share the root conversation's permission rules. Resuming that root restores its rules, and `/new` starts a clean root.

Forking does not restore files. The child uses the same working directory and sees its current contents. To make the workspace match an older conversation point, use a revert action first.

### Forks in Herdr and Orca

Inside a [Herdr](/docs/worktrees/#herdr-integration) pane or an [Orca](/docs/worktrees/#orca-integration) terminal, a fork opens in a new tab of that host, which takes focus. Outside them, the child opens as a tab of the current Caudra.

```mermaid
flowchart TD
  A[Fork] --> B{Inside Herdr or Orca?}
  B -->|no| C[Tab of the current Caudra]
  B -->|yes| D{Ephemeral store?}
  D -->|yes| C
  D -->|no| E{Host opens the tab and starts Caudra?}
  E -->|yes| F[New host tab running its own Caudra]
  E -->|no| G[Tab of the current Caudra, with a warning]
```

A separate Caudra cannot load a session from an [ephemeral](#ephemeral-sessions) store, so those forks stay in the current Caudra. When the host cannot open the tab or start Caudra in it, the child opens in the current Caudra and a warning names the host's error.

In a new host tab, Caudra saves the child and starts `caudra --session <id>` there. Herdr labels the tab with the child's title, and Orca titles the terminal with it. The parent stays open in its pane.

Limits of the new Caudra:

- It starts with only `--session` and the environment of the host's shell.
- Command-line options of the current process, such as `--model` or `--no-plugins`, do not carry over.
- A `CAUDRA_NAMESPACE` set for the current process alone does not carry over either, and the new Caudra then looks for the child in another store.

## Conversation revert

A conversation revert moves the active [session head](#session-history-and-the-head) back to an earlier message without deleting anything. See [Conversation and file revert](/docs/sessions/revert/).

## File revert

File revert undoes the file changes that this session's tool calls made after the chosen message. See [Conversation and file revert](/docs/sessions/revert/#file-revert).

## Moving sessions to another directory

`/sessions migrate [dir]` moves every saved local session whose stored working directory is exactly one source directory to the destination `dir`. The source directory may already be gone. `/sessions move [dir]` moves only the current session.

1. Run `/sessions migrate [dir]`. Leave out `dir` to pick the destination in step 3.
2. Choose the source directory. The picker starts on the current session's directory.
3. Choose a destination directory, unless `dir` named one.
4. Review the confirmation, then apply the move.

The move does this:

- Keeps session IDs and conversations.
- Detaches active source plans and approvals.
- Interrupts the session's waiting [hook](/docs/hooks/#storage) firings. Its hooks stay armed.
- Leaves files where they are. File changes made before the move can no longer be reverted.

These block a move:

- A running hook firing.
- A pending revert of a moving session.
- A pending [file revert](/docs/sessions/revert/#file-revert) of another session in the source directory.

Another session's conversation revert does not block a move, and pending reverts of sessions already in the destination never do.

### Historical project usage

The bulk confirmation has an `Include historical project usage` option, checked by default, that moves the source directory's spending records to the destination.

- Turn it off to leave lifetime project attribution unchanged.
- When it is on, the move reattributes all usage recorded for that exact source directory, including deleted sessions and ephemeral runs. It covers every model, purpose, and payer category, but leaves out child directories with a different recorded working directory.
- Usage buckets that overlap with the destination are added together, and existing destination spend stays.
- The completion message reports usage buckets moved and merged, or an empty source ledger, separately from sessions moved.

A single-session move with `/sessions move` keeps that session's own counters and leaves the shared lifetime usage ledger attributed to its recorded project. The ledger cannot identify one session's contribution, so a single-session move does not offer the option.

Before you rename a whole project:

1. Stop other Caudra processes that use the source directory, including ephemeral runs.
2. Run the move. Caudra drains the usage writes of the runtime you run it from before it commits the move, and aborts if that drain fails.

Only ledger rows present when the move commits are reattributed. There is no permanent redirect, so new work started at the old directory records usage there again.

### Other checkouts of a repository

Checkouts of one git repository share memory notes and plans, and `/sessions` lists the sessions of every checkout.

- `/sessions` lists the sessions of the repository's other checkouts below those of the current directory, one section per checkout. Opening one takes you to its checkout.
- A session left in a worktree that was removed moves back to a remaining checkout the next time Caudra starts in the repository or `/sessions` opens.
- A session moved by `/worktree`, or moved back from a removed worktree, keeps its plan.

See [Worktrees](/docs/worktrees/) for `/worktree` and the rules for moving back.

## Incognito sessions

Incognito starts a fresh, read-only chat without adding a session to your history. Run `caudra --incognito`, type `/incognito` to open a new terminal tab, or choose `Incognito` in `New session` on web or mobile.

The model gets project instructions and existing memory. It can read files, look up past sessions and use read-only tools. It cannot change files, save memories or start background jobs. It works in the [space](/docs/spaces/) that a new session in the same folder gets, and follows the limits and the budget of that space. With `/incognito`, that is the space of the tab you open it from. Each follow-up includes the earlier turns of this chat. On web, those turns include each tool call and its result, and follow-ups reuse the [prompt cache](/docs/configuration/#the-prompt-cache). The terminal sends the completed questions and answers only. No other tab supplies its conversation.

On web and in the Android app, an incognito chat shows thinking, tool calls and the answer as they stream, the same way a saved session does. The terminal shows thinking above the answer, along with the names of the tools the model uses. If the provider reports how much of the prompt it has read, the chat shows a progress bar and the read rate until the response starts. On web, a violet tab, header and composer border mark it as incognito. Some providers send the whole answer text in one piece at the end, in incognito and saved sessions alike. The ChatGPT subscription backend for OpenAI models does this, so thinking is the only part that streams there.

An incognito chat answers at the effort a new session would use. On web, the composer's `Effort` picker changes it for the next turn. On Android, [`Controls`](/docs/mobile/#start-a-session) sets the model and effort. `Permissions` switches between `Ask` and `YOLO`. In `YOLO`, each tool call runs without a prompt, and switching during an answer also allows the prompt that is waiting. YOLO covers only the read-only tools an incognito chat has. Those include reading files outside the project, web search and web fetch, so text in a file the model reads could make it send what it read to a website without asking. A linked node whose permission cap is lower than YOLO does not offer it.

In the terminal, `F6` switches tabs, `Ctrl+N` opens another incognito chat, `Esc` stops the answer, `Ctrl+Y` copies it and `Ctrl+W` discards the chat. `/model provider/model` changes the model for this tab.

`/incognito` can use read-only MCP tools on servers already running for the project. Incognito does not start MCP servers. If a plugin guard needs to inspect a tool call, Caudra refuses the call without sending its input to the plugin.

Switching tabs keeps the chat in memory. A disconnect stops the current answer without resending the question. Closing the chat, signing out, reloading the page or exiting the client discards the chat and its draft. There is no resume or recovery.

The [usage ledger](/docs/token-economy/#lifetime-spend) counts tokens and cost under `incognito`, including the project, model and provider account. Your provider receives the messages and its retention policy applies.

Use [ephemeral sessions](#ephemeral-sessions) if you need to edit files and can keep session data on disk until exit.

## Ephemeral sessions

An ephemeral session leaves no session record behind. Run `caudra --ephemeral` for one, or set `storage.ephemeral = true` to make it the default.

Caudra creates a private temporary state root under `XDG_RUNTIME_DIR` or the [scratch directory](/docs/configuration/#directory-layout), and removes it when it exits, whether the run succeeded or ended with an error. A forced process kill can leave the temporary root for the operating system to clean up.

| Location | Holds |
| --- | --- |
| Temporary state root | Session rows, tool outputs, file change records, input history, and stashed prompts |
| Normal persistent locations | Credentials, configuration, trust, model preferences, plans, memory notes, logs, and project and global permission decisions |
| Persistent [usage ledger](/docs/token-economy/#lifetime-spend) | What the run spends, labelled as ephemeral, so an ephemeral run stays visible in your spending totals |

Ephemeral mode starts with an empty session store, so saved sessions and the persisted tab layout are unavailable during that run.

## Managed tool outputs

A retained tool output belongs to one session and is stored in the session database, `caudra.db`. An output ID can be read or searched only from its owning session.

- Each retained output is capped at 32 MiB.
- Retained outputs expire only through [retention](#retention).
- Deleting or trimming a session deletes its retained outputs.
- A fork copies the outputs that its conversation and subagent histories refer to, so `tool_output` works in the child. If an output cannot be copied, the fork is not saved.

## Fetched PDFs

A PDF that [`webfetch`](/docs/tools/#webfetch) attaches for a model that reads PDFs is saved under `media/` in the state directory, as an image is. A resumed or forked session attaches the PDF again.

When the saved file is gone, the model gets a note with the PDF's URL, file name, and page count instead, and can fetch the PDF again to read it.

## Size ceiling

`storage.max_eager_load_mb` caps the size of a session that Caudra loads all at once, at 1024 MB by default. The terminal UI loads a session that way: the conversation, every tool card, and every subagent transcript. So does a fork.

- The web UI, editors that connect over ACP, and headless runs load tool cards and subagent transcripts when they need them. They open a session of any size.
- A session above the cap refuses to open in the terminal UI. Open it in the web UI, raise `storage.max_eager_load_mb`, or run `caudra storage trim <ID>` to drop the session's large tool outputs and rewind archives.
- Forking a session above the cap can fail with the same error, also in the web UI.
- `CAUDRA_MAX_EAGER_LOAD_MB` raises the cap for a single run, which is the quickest way to reach a session that already refuses to open.
- A tool card this version cannot show, such as the card of a tool that no longer exists, shows the text the model received instead.
- The cap counts the session's uncompressed size, which is usually several times its size on disk.

Saving has no cap, so a long session can grow past a ceiling that is set too low. Caudra warns once when a session reaches 80 percent of the ceiling. Then trim the session, fork it to carry the useful part forward, or raise the ceiling.

In the TUI, a resumed session opens on its latest messages and builds earlier ones as you scroll up. A task's transcript is built the first time you open it.

## Retention

Retention decides which sessions keep everything, which keep only their transcript, and which Caudra deletes. Trimming moves a session from the full tier to the transcript tier, and forgetting deletes it.

```mermaid
stateDiagram-v2
  state "Full" as full
  state "Transcript" as transcript
  [*] --> full
  full --> transcript : trim
  transcript --> full : runs again
  full --> [*] : forget
  transcript --> [*] : forget
```

| Tier | Keeps | Loses |
| --- | --- | --- |
| Full | Everything: the conversation, rich tool output records, retained tool outputs, rewind archives, and its file change records | Nothing |
| Transcript | The conversation, subagent transcripts, usage, model, mode, drafts, queue, permission rules, and small structured records such as todo lists. The session can still be resumed | File revert to its earlier messages, and `tool_output` access to old outputs. Old tool calls render from their model-facing text |

A trimmed session that runs again becomes full for its new work and is trimmed again later.

### Retention rules

Retention policies use the vocabulary of `restic forget`. A session is kept when any rule matches.

| Rule | Keeps |
| --- | --- |
| `keep_last = N` | The N most recently active sessions |
| `keep_hourly`, `keep_daily`, `keep_weekly`, `keep_monthly`, `keep_yearly = N` | For the last N periods that contain sessions, the newest session of each |
| `keep_within = "90d"` | Every session active within the duration |
| `keep_within_hourly` ... `keep_within_yearly = "7d"` | One session per period within the duration |

- Activity is the later of the last write and the last open.
- Calendar rules use natural boundaries in the local time zone: hours on the hour, days at midnight, ISO weeks from Monday.
- Durations are a sequence of `y`, `m`, `d`, and `h` parts, for example `2y5m7d3h`. `w` is not accepted, so write `7d`.
- Caudra evaluates the policy per working directory by default, so one busy project cannot starve another project of its kept sessions.
- Caudra always keeps pinned sessions, sessions open in any Caudra process, sessions with a pending revert, and sessions with activity in the future.

Both policies start empty, so Caudra keeps every session until you set a policy in the global `caudra.toml`:

```toml
[storage.retention]
group_by = "directory"
sweep_interval_hours = 24
trim = {}
forget = {}
```

Examples:

- To keep the twenty most recently active sessions of every directory in full and strip the artifacts of anything older than ninety days, set `trim = { keep_last = 20, keep_within = "90d" }`.
- To delete sessions after two years, set `forget = { keep_within = "2y" }`.
- To run retention only through the CLI, set `sweep_interval_hours = 0`.

### Retention sweep

The sweep applies the retention policies once per interval while the TUI is open. It runs these steps in order:

1. Trim.
2. Forget.
3. Prune. Pruning deletes tool outputs, images, PDFs, and file change records that no session, archive, or backup uses any more, once they are seven days old, and returns the free space to the disk.

With the policies left empty, the sweep only prunes, which reclaims space and leaves session data alone. A sweep that is cut off leaves your sessions intact, and the next sweep finishes the work.

### Retention commands

| Command | Does |
| --- | --- |
| `caudra storage trim --dry-run` | Prints the trim plan with the reason each session is kept |
| `caudra storage forget --dry-run` | Prints the forget plan with the reason each session is kept |
| `caudra storage sessions` | Lists sessions with their tier |
| `caudra storage pin <ID>` | Keeps a session regardless of policy |

See [CLI](/docs/cli/subcommands/#caudra-storage) for every flag.

### Media and spending under retention

Images and PDFs are stored once in the media store, however many sessions refer to them.

- The Rows and Artifacts sizes that `caudra storage sessions` and the plans show leave media out. `caudra storage stats` counts it as `media_files` and `media_bytes`.
- Trimming keeps the files the conversation refers to.
- After a trim or a forget, prune removes each file the session no longer refers to, once no other session, archive, or database [backup](/docs/configuration/#backups) refers to it and the file is seven days old.
- Caudra never deletes backups, so `caudra storage prune` reports the media that only backups keep.

Retention never removes spending records. What a session cost is written to a separate ledger that no session owns, so `caudra storage usage` still answers after the sessions are gone. See [Lifetime spend](/docs/token-economy/#lifetime-spend).

## What the state directory holds

`/storage` shows what uses disk space in the state directory. The modal opens at once and fills in the sizes when measuring finishes.

- A proportional bar splits the state directory between the session database, file change records, archives, and the images and PDFs in the media store. A legend gives each part its exact size. The session database also holds retained tool outputs.
- The database section shows the database size, the space a prune would reclaim, and the session and item counts behind them.
- The change record section lists the stores largest first, one per workspace directory, with their size, object count, records, holding sessions, open records, and pending reverts.
- A store whose directory is gone, or that no session works in any more, shows its key instead.
- A store that no existing session holds is marked as orphaned rather than hidden.
- `/storage all` lists every store instead of the largest few, and the footer command toggles between them.
- When file revert is unavailable for the current session, the modal says why.

`caudra storage stats` and `caudra storage snapshots` give the same figures without the TUI.

Recording keeps each store near its [size budget](/docs/sessions/revert/#limits) on its own. To reclaim more, trim the sessions that use a store with `caudra storage trim <ID>`. Add `--dry-run` to see the session and its artifact size first.

- Trimming releases the session's local file change records and drops its retained tool outputs, rewind archives, and the firings and actions of its [hooks](/docs/hooks/#storage).
- The conversation stays and can still be resumed. The hooks keep their registrations and state.
- Records that another session still holds, such as a fork, stay in the store, and the rest are deleted.
- Pinned sessions are refused, and a session open in another process is skipped, so the command is safe to run while Caudra is running.
