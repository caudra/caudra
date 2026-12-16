---
title: "Sessions, forks, and revert"
description: "Fork conversation points and revert chat or file changes."
---

Caudra stores conversation history as parent-linked items. User prompts, assistant text, reasoning, tool calls, and tool results are separate items. A session head selects the active path through those items. Moving the head keeps the abandoned path available for unrevert and later forks.

A session that ran under [autopilot](/docs/autopilot/#resume) resumes engaged, with the budget it has used, and so does one that [moved](#moving-sessions-to-another-directory) to another directory.

## Active sessions

One Caudra runtime can own a session ID at a time. Opening that session from
another Caudra process fails before the agent starts or executes tools. Sessions
with different IDs can run together, including background tabs in one TUI.

Caudra releases ownership on normal exit, process termination, or a crash. A
running process that has stopped responding still owns its session. You can
still fork an active session, because the child gets a new ID.

On Linux and macOS, while the
[web server](/docs/serve/composer/#take-over-a-session) runs, a browser signed in to it
can move a session that a TUI holds to the server. The TUI saves the session,
closes its tab with a notice, and stops the session there. The server then opens
it at once, so `caudra --session <id>`
then reports the session in use. When no browser opens the session within a
minute, the server closes it again, and the TUI can open it. Unsaved workbench
edits, and a workspace change under way, keep the session in
the TUI, even when they start while the TUI saves the session. Other programs
that hold a session, such as `caudra acp`, cannot be asked to let go of it.

A session is recorded once it holds something worth keeping, such as a prompt, a
typed draft, or a queued message. Starting Caudra and quitting leaves no session
behind, so the picker and `caudra --continue` skip it.

## Agent messaging {#cross-session-messaging}

Sessions and persistent agents on your linked machines can message each other and commission work. Scripts and webhooks can message them too. See [Agent messaging](/docs/messaging/).

## Background tasks

Tasks and shell commands can return an admission receipt while work continues, and the session delivers their reports and results to the agent that owns the work. See [Background tasks](/docs/sessions/background-tasks/).

## Resuming after a restart

When Caudra stops while a session is working, the next open picks the work back up. A crash, a kill, and quitting mid-turn all count. Reopen the session with `caudra -c`, `caudra --session <id>`, or the session picker.

What resumes:

- The main turn, when one was running. It continues from its saved transcript.
- Every agent task the main chat started, foreground or background. Each task keeps its task ID and continues from the transcript it saved while it ran, at most one second old. A task that ran in the foreground resumes in the background, and its result arrives as a report.

A task that had finished, but whose result was lost to a busy database before this release, is delivered once from its saved transcript. Automatic wakes stopped by that failure are turned back on. Wakes you stopped yourself stay stopped.

Caudra does not rerun shell commands or repeat questions. A command that was running when Caudra stopped gets a result that names the command and its directory and says its outcome is unknown. Processes it detached may still be running.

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

The move keeps session IDs and conversations, and detaches active source plans and approvals. A running [hook](/docs/hooks/#storage) firing blocks the move. So does a pending revert of a moving session, or a pending [file revert](/docs/sessions/revert/#file-revert) of another session in the source directory. Another session's conversation revert does not block it, and pending reverts of sessions already in the destination never do. The move interrupts the session's waiting hook firings, and its hooks stay armed. Files are not moved, and file changes made before the move can no longer be reverted. If moving live tabs requires a project environment reload, Caudra exits after committing and asks you to run `caudra --continue` from the destination.

### Other checkouts of a repository

Checkouts of one git repository share memory notes and plans. `/sessions` lists the sessions of the repository's other checkouts below those of the current directory, one section per checkout, and opening one takes you to its checkout. A session left in a worktree that was removed moves back to a remaining checkout the next time Caudra starts in the repository or `/sessions` opens. A session moved by `/worktree`, or moved back from a removed worktree, keeps its plan. See [Worktrees](/docs/worktrees/) for `/worktree` and the rules for moving back.

## Ephemeral sessions

Run `caudra --ephemeral` for a session that leaves no session record behind. Set `storage.ephemeral = true` to make this the default.

Caudra creates a private temporary state root under `XDG_RUNTIME_DIR` or the [scratch directory](/docs/configuration/#directory-layout). Session rows, tool outputs, file change records, input history, and stashed prompts use that root. Caudra removes it when it exits, whether the run succeeded or ended with an error. A forced process kill can leave the temporary root for the operating system to clean up.

Credentials, configuration, trust, model preferences, plans, memory notes, and logs keep their normal persistent locations. Project and global permission decisions remain durable. Ephemeral mode starts with an empty session store, so saved sessions and the persisted tab layout are unavailable during that run.

What the run spends is still recorded in the persistent [usage ledger](/docs/token-economy/#lifetime-spend), labelled as ephemeral, so an ephemeral run stays visible in your spending totals.

## Titles

A new session is named from its first prompt right away, trimmed to 100 characters at a word boundary, so it is findable in the session picker before the first reply arrives.

While the turn runs, the Title job asks its resolved model for a better name and replaces the trimmed text in place. When Title has no binding of its own, it follows the Fast job. That request runs apart from the turn. It never delays a reply, and a failure or timeout leaves the trimmed title in place. It happens once per session, on the first prompt only.

Caudra never overwrites a title you set yourself. Renaming through the session picker, the Lua API, a fork, or the [web server's API](/docs/serve/api/#pin-archive-and-rename) marks the title as yours, and a generated name arriving afterwards is dropped.

Choose its assignment from the Title row in `/model`, described in [Providers](/docs/providers/#model-jobs). Set `agent.generate_titles = false` to keep the trimmed prompt and skip the request.

### Tab names

Caudra sets the terminal window title to the title of the focused session. It updates the window title when the session gets a new title or you switch to another session. Most terminals, and [Orca](/docs/worktrees/#orca-integration), show the window title on the tab until you name the tab yourself. A session without a title yet leaves the previous window title in place. On exit, a terminal with a title stack gets back the title it had before Caudra started. Once a plugin sets the window title with `caudra.ui.set_window_title`, Caudra stops setting it for the rest of the run.

[Herdr](/docs/worktrees/#herdr-integration) labels a tab with its number rather than with the window title of the program in it, so Caudra leaves the window title alone there. Inside a Herdr pane, Caudra renames the tab to the session title while the tab still shows its number. When the session title changes, Caudra renames the tab again if it still shows the title Caudra gave it. A name you gave the tab stays. Herdr cannot give a tab its number back, so the tab keeps the last title after Caudra exits. A later Caudra in that tab treats a tab named after its own session as its own, as after Herdr restores the pane.

## Pinned and archived sessions

The session picker lists pinned sessions right after the current one, in their pin order, and marks them `pinned` before their age, such as `pinned · 1h`. Archived sessions stay in the picker, marked `archived`. Pin a session with [`caudra storage pin <ID>`](/docs/cli/subcommands/#caudra-storage), which places it after the other pinned sessions. The [web server](/docs/serve/api/#pin-archive-and-rename) pins, orders, archives, and renames sessions too, and its sidebar leaves archived sessions out. The TUI reads the same `caudra.db`, so what a browser changes shows the next time the picker opens. A pinned session is always kept by [retention](#retention).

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

**Revert both** and **Revert files** appear only when a [file revert](/docs/sessions/revert/#file-revert) can run from that message. Otherwise the menu title says why. Revert and unrevert require every live session in the workspace to be idle. Active shell commands and subagents also block them. Forking never starts a model request.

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

The child receives a new session ID and a title such as `Original title (fork #1)`. It copies the selected ancestor path, reachable tool outputs and subagent histories, and model and execution settings, including the current permission mode (Ask, Auto, or YOLO). That mode stays with the child when it opens in another tab or moves to another worktree. It also holds the parent's [file change records](/docs/sessions/revert/#file-revert), so the child can revert files too, and it copies no file data. It gets its own copy of the parent's [plan](/docs/tools/#plan), ready to implement if the parent's was. If that copy fails, the child starts without a plan and Caudra shows a warning. Usage totals, goals, queues, pending revert state, and conversation permission rules start clean. So do [hooks](/docs/hooks/#storage). The child copies none of their registrations, args, state, or firings. [Autopilot](/docs/autopilot/) starts disengaged in the child, with an empty decision log.

Subtasks are different from user-created forks. They share the root conversation's permission rules. Resuming that root restores its rules, while `/new` starts a clean root.

Forking does not restore files. The child uses the same working directory and sees its current contents. Use a revert action first when the workspace must match an older conversation point.

### Forks in Herdr and Orca

Inside a [Herdr](/docs/worktrees/#herdr-integration) pane or an [Orca](/docs/worktrees/#orca-integration) terminal, the child opens in a new tab of that host, which takes focus. Caudra saves the child and starts `caudra --session <id>` in the tab, so the child runs in a Caudra of its own. Herdr labels the tab with the child's title, and Orca titles the terminal with it. The parent stays open in the pane it was in.

Sessions in an [ephemeral](#ephemeral-sessions) store still open the child as a tab of the current Caudra, because a separate Caudra cannot load them. So does every fork outside Herdr and Orca. When the host cannot open the tab or start Caudra in it, the child opens in the current Caudra and a warning names the host's error.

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

Payloads are stored with zstd compression. A save that only adds to a session writes just the new rows, and a load spreads decompression and parsing across CPU cores. The transcript re-lays out only the messages near the viewport, so scrolling stays responsive in a long session. A resumed session opens on its latest messages and builds earlier ones as you scroll up, and a task's transcript is built the first time you open it.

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

`caudra storage trim --dry-run` and `caudra storage forget --dry-run` print the plan with the reason each session is kept. `caudra storage sessions` lists sessions with their tier. `caudra storage pin <ID>` keeps a session regardless of policy. See [CLI](/docs/cli/subcommands/#caudra-storage) for every flag.

Images and PDFs are stored once in the media store, however many sessions refer to them. The Rows and Artifacts sizes that `caudra storage sessions` and the plans show leave them out, and `caudra storage stats` counts them as `media_files` and `media_bytes`. Trimming keeps the files the conversation refers to. After a trim or a forget, prune removes each file the session no longer refers to once no other session, archive, or database [backup](/docs/configuration/#backups) refers to it and the file is seven days old. Caudra never deletes backups, so `caudra storage prune` reports the media that only backups keep.

Retention never removes spending records. What a session cost is written to a separate ledger that no session owns, so `caudra storage usage` still answers after the sessions are gone. See [Lifetime spend](/docs/token-economy/#lifetime-spend).

## Search past sessions

`Ctrl+F` opens the search on the current chat. `/search [words]` opens it on this project's past sessions with the words already typed, and `/search chat` or `/search all` opens it on This chat or All projects instead. One modal holds three tabs, and `Tab` or `Shift+Tab` moves between them while keeping what you typed. `Alt+1` to `Alt+3` jump straight to a tab.

| Tab | Searches | Matching |
|-----|----------|----------|
| This chat | The open transcript as it is drawn | Fuzzy, live. The transcript scrolls behind the modal to the selected match, and `Esc` puts it back |
| Project | Saved sessions of this checkout and its linked worktrees | Whole words, ranked by relevance |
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

Recording keeps each store near its [size budget](/docs/sessions/revert/#limits) on its own. To reclaim more, trim the sessions that use a store: `caudra storage trim <ID>`. Trimming releases the session's local file change records and drops its retained tool outputs, rewind archives, and the firings and actions of its [hooks](/docs/hooks/#storage). The conversation stays and can still be resumed. The hooks keep their registrations and state. Records that another session still holds, such as a fork, stay in the store, and the rest are deleted. Pinned sessions are refused and a session open in another process is skipped, so the command is safe to run while Caudra is running. Add `--dry-run` to see the session and its artifact size first.

## Conversation revert

A conversation revert moves the active head back to an earlier message without deleting anything. See [Conversation and file revert](/docs/sessions/revert/).

## File revert

File revert undoes the file changes that this session's tool calls made after the chosen message. See [Conversation and file revert](/docs/sessions/revert/#file-revert).
