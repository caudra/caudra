---
title: "Memory"
description: "Notes the agent keeps across sessions, the collections that hold them in one project or across many, the summary view of them in the system prompt, the /memory inspector, and the Memory page."
---

The agent saves what it learns about a project as notes through the `memory` tool. Later sessions in the project start with a summary view of those notes, limited to 32 KiB. Recent notes get one line each, and older notes share summary lines that cover more notes as they age. When a line is relevant to its task, the model opens it to read what it summarizes.

## Notes and the journal

Each project note is a Markdown file with the current text, and the journal keeps every version.

| Item | Location |
|------|----------|
| Note files | `…/state/caudra/projects/<project-id>/memories/` |
| State directory | `~/.local/state/caudra/` on Linux and macOS, `%APPDATA%\caudra\` on Windows. See [Directory layout](/docs/configuration/#directory-layout) |

- Every write and every delete appends a journal entry. Entries are numbered from 0 in the order they happened. You never need to prune them.
- Caudra reads edits made outside the tool, in an editor or the [workbench](/docs/workbench/#plans-memory-notes-and-prompt-drafts), at the next turn. A new or changed file appends a note entry, and a removed file appends a delete entry.
- The first time Caudra opens a project's journal, it imports the existing notes whole, oldest first by modification time.
- Removing a project's `memories/` directory clears its journal at the next turn. Deleting the project's state directory therefore clears everything Caudra kept for the project.

### Note names

Caudra stores note names and folders in lowercase, so two spellings never share one file on Windows and macOS.

- Writing `Ops/Release.md` creates or updates `ops/release.md`. The receipt shows the stored name.
- After an update, Caudra renames existing notes and folders the next time it scans each collection.
- If `release.md` already exists, Caudra keeps it and renames `Release.md` to `release-2.md`, then `release-3.md` if needed.
- The journal records the old name as deleted and the new name as a separate note. Earlier versions stay under the old name.

## The summary tree

The [inspector](#the-inspector) shows how the summary lines in the view group journal entries into a tree.

- Each line covers one entry or a pair of adjacent lines. If the text fits in 512 bytes, Caudra keeps it word for word without a model call.
- A line's address is `id+n`, for the `n` entries starting at entry `id`. For example, `368+8` covers entries 368 to 375. Use `zoom` to open it into `368+4` and `372+4`.

This example has eight entries and a view of four lines. Entry 7 is not summarized yet:

```mermaid
flowchart TD
  N0_8("0+8<br/>not built")
  N0_4[["0+4<br/>view"]]
  N4_4("4+4<br/>not built")
  N0_2["0+2"]
  N2_2["2+2"]
  N4_2[["4+2<br/>view"]]
  N6_2("6+2<br/>merges next")
  N0_1["0+1"]
  N1_1["1+1"]
  N2_1["2+1"]
  N3_1["3+1"]
  N4_1["4+1"]
  N5_1["5+1"]
  N6_1[["6+1<br/>view"]]
  N7_1[["7+1<br/>pending"]]
  N0_8 -.-> N0_4 & N4_4
  N4_4 -.-> N4_2 & N6_2
  N6_2 -.-> N6_1 & N7_1
  N0_4 --> N0_2 & N2_2
  N0_2 --> N0_1 & N1_1
  N2_2 --> N2_1 & N3_1
  N4_2 --> N4_1 & N5_1
```

Double borders mark the four view lines, including the pending entry `7+1`. Elsewhere, square corners mark completed lines and round corners with dotted edges mark unwritten lines. Once entry 7 has a summary, `6+1` and `7+1` can merge into `6+2`.

### Stale lines

The `Memory` model refreshes stale summaries of multiple entries after notes change. The new summary marks replaced, deleted, or retired notes, for example `flaky-tests: retired`. A single entry keeps its original line because the next version gets its own.

## The view

The view is the block of summary lines that the main session's system prompt carries inside `<memory>` tags.

| Property | Value |
|----------|-------|
| Size | At most 32 KiB of lines, about 8k tokens |
| Order | Oldest first |
| Line | `id+n\|text`, with the newlines of the text turned into spaces |
| Entry not summarized yet | Its name and first heading after `(not summarized yet)` |
| Project with no notes | Explains what notes are for and when to write one, and gives an example note |

A shortened example, with invented notes:

```
<memory>
0+32|release-process: tag from main only after make ci passes. ci-cache: the key includes Cargo.lock. …
32+32|workbench-tabs: restored once per run and per checkout. …
...
544+2|serve-socket: a second `caudra serve` reaches the running one over the state directory's socket. …
546+1|note scratch-dirs.md # Scratch dirs  Each project gets its own TMPDIR under the scratch root.
547+1|(not summarized yet) note flaky-tests.md: Flaky tests
</memory>
```

When summaries are pending, for example during the first import, only the newest lines that fit appear in the view. The first line tells you how many older entries are missing until their summaries are ready. `memory search` still finds those notes.

## Zoom and search

The [`memory` tool](/docs/tools/#memory) works on the journal and the note files:

| Command | Arguments | Does |
|---------|-----------|------|
| `view` | | Shows the live view, built from the journal as it is now |
| `zoom` | `id`, `n` | Opens line `id+n` into the two lines it was made from. With `n` = 1 it returns the entry whole, and whether that version is current, rewritten, deleted, or forgotten |
| `search` | `query` | Searches current notes by word and returns up to 10 matches. A word in the name counts more than one in the body |
| `read` | `path` | Returns a note's current text |
| `write` | `path`, `content` | Writes a whole note and appends an entry |
| `delete` | `path` | Deletes a note and appends a delete entry |

- `view`, `zoom`, `search`, and `read` need no approval. `write` and `delete` go through the normal [permission checks](/docs/permissions/#plan-mode), and their receipts name the number of the entry they appended.
- In the transcript, a view or zoom card draws each line beside its address, in a column like a file's line numbers. A search card names each note with its heading and the line that matched, with the searched words marked. Click a hit to open the note in the [workbench](/docs/workbench/#plans-memory-notes-and-prompt-drafts).
- `read` and `zoom` return the text the journal holds. A note imported from an earlier release comes without the YAML frontmatter that held its tags, while its file keeps it.
- To refresh a note, rewrite it under its existing name. The write appends it again and moves it to the detailed, recent end of the view.
- Delete notes that are wrong. Old notes need no pruning because they fold into summaries. A deleted note keeps its earlier versions in the journal, where `zoom` still reaches them.
- Sessions saved by this version that hold the new kinds of `memory` result, such as a view or search hits, cannot be opened by older Caudra builds.

## Who wrote a note and how it is used

Each journal entry records who wrote it, and Caudra counts how each current note is used.

| Written by | Entry records |
|------------|---------------|
| The `memory` tool | The model that wrote it, and the history item of the `write` call as its evidence. When a subagent wrote it, the item is in the subagent's own conversation |
| The [learner](/docs/learning/) | The learner's model and the history items it drew the note from |
| An edit outside Caudra, or an import | Neither |

Caudra counts uses this way:

- Each recall counts every note its reminder names.
- A `read`, or a `zoom` with `n` = 1 on the note's newest entry, counts as a read once per session. Reading the note again in the same session adds nothing, even after Caudra restarts.

These actions affect the writer, the evidence, and the counts:

- A [move](/docs/memory/global/#moving-a-note) keeps all three.
- A delete hides the counts. Undoing the delete brings them back, and a new note written under its name starts from zero.
- [Forgetting](#forget) a note drops its counts, and the writer and evidence of every version.

The [inspector](#the-inspector) shows all of it.

## Dreams and cue words

A [dream](/docs/learning/#dreams) rereads a few notes beside the history that bears on them, and can revise, merge, retire, or confirm them.

- Retiring a note deletes it with the origin `dream:<run>`. The note leaves the view and recall, and the journal keeps its versions for `zoom`. Reverting the dream in `/learn` brings the note back.
- A note that starts with `# Problem` is a [problem record](/docs/learning/#problem-records): a recommendation, a hypothesis, and one line per attempt at a fix. Caudra checks that shape whenever the learner or a dream writes such a note.
- A dream can give a note cue words that a later request would use but the note does not. `search` and recall match them like words in the note's name.
- Cue words are never stored in the note file. A move keeps them, deleting the note hides them like its counts, and forgetting it drops them.

## The topic index

The topic index is an optional block at the head of the view. Each row names a kind of task, what a request for it looks like, and the notes that task needs:

```
index|releasing: cut a release, bump the version and publish the crates -> release.md, changelog.md
```

When the view no longer fits a line per entry, [dreams](/docs/learning/#dreams) can index the project's own notes. The index takes space from the summary lines.

| Limit | Value |
|-------|-------|
| Rows | At most 16 |
| Notes per row | Up to 4 |
| Size | Up to 4 KiB of the view |

- A dream that rereads collection notes leaves the index alone, so their text never reaches it.
- Caudra leaves out a row over a note that changed while the dream ran.
- A row goes stale when a note it names changes later. A stale row leaves the view and recall until a dream writes the index again.
- A stale row or enough frequently read notes for a first index can trigger a dream.
- Undoing a dream in `/learn` drops the rows it wrote.

Recall reads the index too:

- With the `memory_index` [decision feature](/docs/configuration/#reranking), the engine judges every current row and picks up to 3 for the request, each scored at or above `index_confidence`, 0.6 by default.
- When the feature is off or the engine fails, recall uses rows that share words with the request.
- [`memory_recall`](#relevance-from-the-decision-engine) considers notes from those rows alongside word matches.
- The rows in the view change only when the view is taken again. Recall reads the current rows at each request, so it can use rows a dream wrote mid-session.

The index is off by default:

```toml
[memory]
index = true
```

In a test on a synthetic project, the index improved recall even with word matching alone. Letting the engine pick rows gave the best results but added a call to each recall and increased the wait.

## When the view changes

Caudra captures the view in the system prompt when the session starts and again at each [rebuild](/docs/configuration/#when-caudra-rebuilds), such as after a compaction or when the working directory changes. Between rebuilds the view stays unchanged, so writing a note never invalidates the conversation the provider has cached.

The `# Memory updated` [reminder](/docs/context/#what-caudra-writes-on-your-behalf) lists recent changes from other sessions and edits outside the tool. Each row gives the address, kind, note name, and first heading:

```
- 548+1 note flaky-tests.md: Flaky tests
```

- The model can zoom into a row with `n` = 1 to read the entry whole.
- At the next rebuild the view includes those entries, and the reminder is withdrawn.
- Subagents get the `memory` tool without the view.

## Global memory

Shared collections hold notes that reach beyond one project, such as your own habits, and can sync between machines through a hub. See [Global memory](/docs/memory/global/).

Once you use [spaces](/docs/spaces/), agents see only the notes and collections that their space holds or that you shared with it. [Collections and spaces](/docs/memory/global/#collections-and-spaces) lists the commands.

## Reminders to save notes

While a project has few notes, these events can prompt a `# Save what you learned` reminder:

- A shell command that failed earlier in the turn now passes.
- The turn's first edit follows a long search.
- You corrected the agent or stated a rule for the project. This needs the `memory_nudge` decision feature.
- The context window is nearly full before [compaction](/docs/context/#when-the-window-fills).

The reminder names the event and how many notes the project has. The model then saves a note or carries on. Reminders become less frequent as the project gains notes.

- A project gets at most 3 reminders a day across all its sessions, and a turn gets at most one.
- A session that wrote or deleted a note gets no more.
- A request that already carries a [recall](#relevance-from-the-decision-engine) gets no reminder, so one request never mentions memory twice.
- Reminders stop permanently once the agent regularly saves notes without prompting. Notes the [learner](/docs/learning/) writes do not count.
- Only the main session in build mode gets reminders, and only when it has the `memory` tool. Subagents, plan mode, `--print` runs, and the learner never do.

To turn reminders off:

```toml
[agent]
memory_nudges = false
```

The `memory_nudge` decision feature is off by default. While the session can still get a reminder, it asks the [decision engine](/docs/providers/#decision-endpoints) whether each new message corrects the agent or states a rule for later sessions. It sends redacted excerpts of the message and the agent's preceding reply.

| Mode | Effect |
|------|--------|
| `advise` | Adds a reminder to the turn's next request if the score reaches `routing_confidence` |
| `shadow` | Records the answer only |

## Relevance from the decision engine

These [decision features](/docs/configuration/#reranking) help the agent find relevant notes. They are on by default with an active [decision endpoint](/docs/providers/#decision-endpoints) and send it note names, headings, and redacted excerpts. With the optional [topic index](#the-topic-index), `memory_index` also sends topics, cues, and note names to select rows.

| Feature | Mode | Effect |
|---------|------|--------|
| `memory_search` | `enforce` | `search` shows word matches at or above `relevance_floor`, most relevant first. A notice names the matches it left out, and `read` still opens any of them |
| `memory_recall` | `advise` | A reminder names up to 3 notes that the engine scores at or above `recall_confidence`. It runs at each new user message, when a todo step starts, when a goal check finds the goal unmet, and after compaction. A note is named once per conversation, and the agent reads it before relying on it |
| `memory_duplicates` | `advise` | After `write` creates a note under a new name, the receipt names existing notes that may cover the same topic and suggests rewriting one of them instead |

Recall matches unread notes against your message and the current work. It includes the current and pending todos, the request before a short message such as "commit this", and, after a failed goal check, the goal and the evaluator's reason. A word also matches other forms, so "resizing" finds "resize".

At a new message, recall runs before the turn starts, alongside skill and `code` module suggestions, within `timeout_ms`. A chip at the right edge of your message counts the wait. Click the chip to see which notes recall named, and the notes that came closest with their scores against `recall_confidence`.

- When a step starts, the chip goes on the todo card that started it.
- Automatic recalls show the reason: `step started`, `goal unmet`, or `after compaction`.
- Subagents recall too, from the notes their `memory` tool reads, although their prompt has no view. The [learner](/docs/learning/) never recalls.
- Duplicate advice never blocks or changes a write.
- When the engine fails, times out, or refuses, search shows its word matches as before, and recall and duplicate advice add nothing.

## Summaries and spend

The `Memory` model job writes summaries using the session model unless you bind another model. To spend less, bind `Memory` to `Fast` or a cheaper model in `/model`. See [Model jobs](/docs/providers/#model-jobs).

- When you switch the `Chat` model or change a binding in `/model`, the new choice applies to the next line. A line in progress finishes on the original model.
- Other Caudra processes that are already running see a binding change only after they restart.
- If Caudra cannot resolve the `Memory` binding or load its model, summaries pause until the next switch or session. Caudra retries temporary failures such as rate limits automatically.
- Summaries are written while a TUI, SDK, or [ACP](/docs/acp/) session runs. A one-shot `--print` run reads the view and writes notes, and leaves the summaries to the next long-running session.
- Several Caudra processes can work on one project at once without writing a line twice.
- In `/usage`, the session that runs the summaries counts their spend under the summarizing model. The lifetime view lists it under `memory`, as does `caudra storage usage --group-by purpose`. See [Lifetime spend](/docs/token-economy/#lifetime-spend).

Summarizing is on by default. To stop it:

```toml
[agent]
summarize_memory = false
```

New notes then show in the view by their name and first heading, as not summarized yet, and `memory search` still finds them. Once their lines pass 32 KiB, the view keeps the newest lines that fit, as [The view](#the-view) describes.

## The inspector

`/memory` opens an inspector of the current notes and summary tree. It starts on the project's `local` notes, and `g` steps through the [shared collections](/docs/memory/global/) the session sees, then back to `local`. The title names the scope on screen.

The header shows:

- The number of entries and of view lines.
- A gauge of the bytes the view uses, out of 32 KiB, or 10 KiB for a shared collection.
- The number of lines being summarized and of lines still pending.
- `summarizing off` when `summarize_memory` is false.

The outline lists the view in the order the model reads it. Each line expands one level at a time into the two lines it was made from, down to the notes. A mark in front of each line gives its state:

| Mark | State |
|------|-------|
| `●` | Summarized by the model |
| `○` | Kept word for word |
| `◌` | Not summarized yet |
| A spinner | A summary is being written |

- The bar after each address grows with the line's level, so a line covering 8 entries has a longer bar than one covering 2.
- A note that was rewritten or deleted later is dimmed, with the entry that replaced it, such as `→ 547`.
- While summaries are pending or being written, the inspector updates on its own.

The detail pane sits beside the outline on a wide terminal and below it on a narrow one. For the selected line it shows, in order:

1. The range of entries, the dates, the size out of 512 B, and the model that wrote it, or `verbatim`.
2. A sentence that places the line in the tree. For a view line it says what the line merges with next or what it waits for. For a line below the view it names the view line that holds it and the zoom that opens it.
3. On a single entry, who wrote it, the model that wrote it, the history it cites, and whether it is still the newest entry of its name. On a note's newest entry, the [recalls and reads](#who-wrote-a-note-and-how-it-is-used), with when a session last read it.
4. The line's text.
5. A drawing of the tree around the selection, with at most 7 boxes. A view line has a double border, a line still waiting for its text has a dotted edge into it, and the selected line sits between `‹` and `›`. With `mermaid = "off"` under [`[ui]`](/docs/configuration/#ui), the drawing uses the outline's tree lines instead.

On the project's notes, `s` switches between two modes:

| Mode | Shows |
|------|-------|
| `Live view` | The current view |
| `This session` | The view captured in this session's system prompt, followed by the entries added since. Each is marked `reminder` when it reached the model through the reminder, or `written here` when this session wrote it. Before the session's first turn it says that no request has been prepared yet |

The inspector takes these keys:

| Key | Action |
|-----|--------|
| `↑` `↓` `PgUp` `PgDn` `Home` `End` | Move |
| `→` | Expand the line, then step into its first child |
| `←` | Collapse the line, then step to its parent |
| `Enter` | Expand or collapse. On a note, open it in the [workbench](/docs/workbench/#plans-memory-notes-and-prompt-drafts) |
| `/` | Search the notes. `Enter` on a hit reveals it in the outline |
| `m` | Jump to the next pair to merge |
| `s` | Switch between `Live view` and `This session`. Project notes only |
| `g` | Show the next scope: `local`, then each shared collection |
| `y` | Copy the line text, or the note |
| `t` | [Move](/docs/memory/global/#moving-a-note) the note to another scope. Press twice. `Tab` between the presses aims at the next scope. Only on the newest entry of a note |
| `d` | Delete the note. Press twice. Only on the newest entry of a note |
| `x` | [Forget](#forget) the note. Press twice, after a warning. Only on the newest entry of a note |
| `Esc` | Clear the search, then close |

A revealed hit shows the zoom path from the view down to the note, such as `4 zooms from the view: 368+8 › 372+4 › 374+2 › 375+1`. The agent takes the same path with `zoom` to read that note whole.

With the mouse, a click selects a row, and a click on a chevron expands or collapses it. The wheel scrolls the pane under the pointer. A click on a key in the footer runs it, except the arrows.

## Forget

Forgetting erases a note from the note files and the journal, which otherwise keeps every version, so it removes a secret that a note held. Press `x` in the [inspector](#the-inspector), then press it again after the warning. The model has no command for it.

| Forgetting removes | Forgetting keeps |
|--------------------|------------------|
| The note file, and the text of every version of the note in the journal, in each collection the note passed through | A session transcript that read the note |
| Every summary line that covers the note's first version or any later entry, because the model could have read the note while writing any of them. The summarizer writes those lines again without it | A view that a running session captured earlier |
| What `/learn` keeps of the note: the learned changes to it, which could bring it back, and the transcripts of the runs that wrote it and of every dream over its project or collection | |

A dream still running over that project or collection when you forget the note saves no transcript and changes nothing.
