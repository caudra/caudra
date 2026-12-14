---
title: "Memory"
description: "Notes the agent keeps across sessions, the collections that hold them in one project or across many, the summary view of them in the system prompt, the /memory inspector, and the Memory page."
---

The agent saves what it learns about a project as notes through the `memory` tool. Later sessions in the project start with a summary view of those notes. A project can collect hundreds of notes, so the view is limited to 32 KiB. Recent notes have one line each. Older notes share summary lines, with each line covering more notes as they age. When a line is relevant to its task, the model opens it to read what it summarizes.

## Notes and the journal

Each note is a Markdown file under the state directory, scoped per project:

`…/state/caudra/projects/<project-id>/memories/`

The state directory is `~/.local/state/caudra/` on Linux and macOS and `%APPDATA%\caudra\` on Windows. See [Directory layout](/docs/configuration/#directory-layout).

Caudra also keeps a journal of the notes in its global SQLite state database. Every write and every delete appends an entry, numbered from 0 in the order they happened. You do not need to prune entries by hand. The files hold the current text of each note. The journal holds every version each note has had.

Caudra reads edits made outside the tool, in an editor or the [workbench](/docs/workbench/#plans-memory-notes-and-prompt-drafts), at the next turn. A new or changed file appends a note entry, and a removed file appends a delete entry.

The first time Caudra opens a project's journal, it imports the existing notes, oldest first by modification time. The import keeps every note whole.

Removing a project's `memories/` directory clears its journal at the next turn, so deleting the project's state directory still clears everything Caudra kept for the project.

### Note names

Caudra stores note names and folders in lowercase. Writing `Ops/Release.md` creates or updates `ops/release.md`. The receipt shows the stored name. This keeps two spellings from sharing one file on Windows and macOS.

After an update, Caudra renames existing notes and folders the next time it scans each collection. If `release.md` already exists, Caudra keeps it and renames `Release.md` to `release-2.md`, then `release-3.md` if needed. The journal records the old name as deleted and the new name as a separate note. Earlier versions stay under the old name.

## The summary tree

The Memory model builds a binary tree of one-line summaries over the journal, in the background. It first compresses each entry into a line of at most 512 bytes. Then it merges adjacent lines in pairs: two lines become one line covering both, two of those become one covering four, and so on up. An entry or a pair of lines short enough to fit in 512 bytes is kept word for word, with no model call.

Each line has an address, `id+n`, for the `n` entries starting at entry `id`. `n` is always a power of two and `id` is a multiple of it, so `368+8` covers entries 368 to 375 and was merged from `368+4` and `372+4`.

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

Double borders mark the four lines in the view, and the label on `7+1` says its summary is still pending. Of the other lines, square corners mark those already written, and round corners with dotted edges mark those not written yet. `6+1` and `7+1` are the only pair of sibling lines in the view, so they are the next to merge, into `6+2`. That line can be written once entry 7 is summarized, and `4+4` and `0+8` can follow it.

### Stale lines

A summary line over 2 or more entries goes stale once half or more of them were rewritten, deleted or retired by an entry the line's writer did not know of. A line over one entry never goes stale, because the next version has a line of its own. When nothing else waits to be summarized, Caudra drops up to 2 stale lines of the view at a time, the most stale first, together with the lines merged from them that are stale by the same rule, and the Memory model writes them again. It drops at most 8 stale view lines an hour. The new line names each note a later entry replaced, deleted or retired, with what became of it, such as `flaky-tests: retired`, and gives the rest of its space to what still holds.

## The view

The main session's system prompt carries the view: at most 32 KiB of lines, about 8k tokens, oldest first, inside `<memory>` tags. A line reads `id+n|text`, with the newlines of its text turned into spaces. An entry not summarized yet shows its name and first heading after `(not summarized yet)`. A shortened example, with invented notes:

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

Each new entry appends a line of its own. While the lines add up to more than 32 KiB, the pair of sibling lines that ended longest ago merges into its parent line. Age counts in multiples of the pair's own size, so a pair of 16-entry lines goes first only once it ended 16 times as long ago as a pair of single entries. A pair merges only once its parent line is written, and a merged line is never split again.

While a project has no notes, the view explains what notes are for and when to write one, and gives an example note.

While summaries are still being written, during the first import for example, the lines can add up to more than 32 KiB. The view then keeps only the newest lines that fit. Its first line says how many of the oldest entries are left out until their summaries are written, and that `memory search` finds them.

## Zoom and search

The [`memory` tool](/docs/tools/#memory) works on the journal and the note files:

| Command | Arguments | Does |
|---------|-----------|------|
| `view` | | Shows the live view, built from the journal as it is now |
| `zoom` | `id`, `n` | Opens line `id+n` into the two lines it was made from. With `n` = 1 it returns the entry whole, and whether that version is current, rewritten, deleted, or forgotten |
| `search` | `query` | Searches the current notes by word. A match in a note's name counts more than one in its body, and the newer note wins a tie. Returns the top 10 |
| `read` | `path` | Returns a note's current text |
| `write` | `path`, `content` | Writes a whole note and appends an entry |
| `delete` | `path` | Deletes a note and appends a delete entry |

`view`, `zoom`, `search`, and `read` need no approval. `write` and `delete` go through the normal [permission checks](/docs/permissions/#plan-mode). A receipt from either names the number of the entry it appended.

In the transcript, a view or zoom card draws each line beside its address, in a column like a file's line numbers. A search card names each note with its heading and the line that matched, with the searched words marked. Click a hit to open the note in the [workbench](/docs/workbench/#plans-memory-notes-and-prompt-drafts).

`read` and `zoom` return the text the journal holds. A note imported from an earlier release comes without the YAML frontmatter that held its tags, while its file keeps it.

To refresh a note, rewrite it under its existing name. This appends it again and moves it to the detailed, recent end of the view. Delete notes that are wrong. Old notes need no pruning because they fold into summaries. A deleted note keeps its earlier versions in the journal, where `zoom` still reaches them.

Sessions saved by this version that hold the new kinds of `memory` result, such as a view or search hits, cannot be opened by older Caudra builds.

## Who wrote a note and how it is used

An entry that the `memory` tool writes records the model that wrote it. It also records the history item of the `write` call as its evidence, in the subagent's own conversation when a subagent wrote it. An entry from the [learner](/docs/learning/) records the learner's model and the history items it drew the note from. An edit made outside Caudra and an imported note record neither.

Caudra also counts how each current note is used:

- Each recall counts every note its reminder names.
- A `read`, or a `zoom` with `n` = 1 on the note's newest entry, counts as a read once per session. Reading the note again in the same session adds nothing, even after Caudra restarts.

A [move](#moving-a-note) keeps the note's writer, evidence and counts. A deleted note's counts are kept out of sight, so undoing the delete brings them back, and a new note written under its name starts from zero. [Forgetting](#forget) a note drops its counts, and the writer and evidence of every version. The [inspector](#the-inspector) shows all of it.

## Dreams and cue words

A [dream](/docs/learning/#dreams) rereads a few notes beside the history that bears on them, and can revise, merge, retire or confirm them. Retiring a note deletes it with the origin `dream:<run>`. The note leaves the view and recall, and the journal keeps its versions for `zoom`. Reverting the dream in `/learn` brings the note back.

A note that starts with `# Problem` is a [problem record](/docs/learning/#problem-records): a recommendation, a hypothesis, and one line per attempt at a fix. Caudra checks that shape whenever the learner or a dream writes such a note.

A dream can also give a note up to 8 cue words, which are words a later request would use but the note does not. `search` and recall count a cue word like a word of the note's name, so a request that uses one finds the note. Cue words live in the state database beside the journal, never in the note file. A move keeps them. Deleting the note hides them like its counts, and forgetting it drops them.

## The topic index

A project whose view no longer fits a line per entry can keep a topic index at the head of the view. Each row names a kind of task, what a request for it looks like, and up to 4 notes that task needs:

```
index|releasing: cut a release, bump the version and publish the crates -> release.md, changelog.md
```

[Dreams](/docs/learning/#dreams) write the index from the project's own notes. A row may name only a note read in at least 2 sessions, or one that a current row already names. A dream that rereads collection notes leaves the index alone, so their text never reaches it. The index holds at most 16 rows and 4 KiB, and at most half the view. Its bytes come out of the view's 32 KiB, so the summary lines fold into the room left. Caudra binds each row to the version of each note the dream was shown, and leaves out a row over a note that changed while the dream ran. A row goes stale when a note it names changes later. A stale row leaves the view and recall until a dream writes the index again. A stale row, or 3 notes ready for a first index, is enough reason for a dream once a day. Undoing a dream in `/learn` drops the rows it wrote.

Recall reads the index too. With the `memory_index` [decision feature](/docs/configuration/#reranking), the engine judges every current row and picks up to 3 for the request, each scored at or above `index_confidence`, 0.5 by default. When the feature is off or the engine fails, recall takes the 3 rows that share the most words with the request instead. The notes of the rows taken join the notes recall weighs, ahead of the word matches, and `memory_recall` then judges each note as usual. The rows in the view change only when the view is taken again, but recall reads the current rows at each request, so it can use rows a dream wrote mid-session.

The index is off by default:

```toml
[memory]
index = true
```

We measured recall on a synthetic project of 32 notes. One dream wrote 10 rows from 43 earlier sessions, and we scored 23 new requests on the notes each one needed. Recall without the index scored nDCG@3 0.615. With rows taken by shared words, as when `memory_index` is off, it scored 0.633, and with the rows the engine picked, 0.758. No setting named a note that a request did not need. The engine's pick adds a call to each recall, which took the median recall from 0.5 to 1.8 seconds.

## When the view changes

Caudra captures the view in the system prompt when the session starts and again at each [rebuild](/docs/configuration/#when-caudra-rebuilds), such as after a compaction or when the working directory changes. Between rebuilds, the view stays unchanged. Writing a note never changes the system prompt mid-session, so the conversation the provider has cached stays valid.

Entries written elsewhere, by other sessions or by edits outside the tool, reach the model as a `# Memory updated` [reminder](/docs/context/#what-caudra-writes-on-your-behalf) instead. It lists one row per entry, with the address, the kind, the note's name, and its first heading:

```
- 548+1 note flaky-tests.md: Flaky tests
```

The model can zoom into a row with `n` = 1 to read the entry whole. At the next rebuild the view includes those entries, and the reminder is withdrawn.

Subagents get the `memory` tool without the view.

## Global memory

Some notes hold beyond one project, such as your own habits or the conventions of every repository at work. Caudra keeps every note in a collection. A project's own notes, which the sections above describe, form its `local` collection, which stays on this machine and never syncs. Shared collections hold the notes that reach further. Each one is a folder of notes with a journal and summary tree of its own, at `global/<name>/memories/` in the state directory.

The `default` shared collection always exists and shows in every project. Its description is "Your own preferences and habits that hold in every project". A shared collection's name has 1 to 64 lowercase letters, digits and `-`, and `local` is reserved. A machine refuses to create another shared collection once it holds 32. A folder you create under `global/` with a valid name becomes a collection shown everywhere.

The collections live in the state directory, and Caudra reads and writes their notes through no symbolic link: a note file that is a link counts as deleted, and a collection folder reached through a link counts as missing. While a collection's folder is missing, its notes stay out of the view and recall, the view says that the folder is missing, and the journal keeps every entry. The notes come back with the folder.

### What a collection says

Each collection describes itself, so the agent, the learner and dreams can tell where a note belongs:

| Field | Meaning |
|-------|---------|
| `description` | What the collection is for, up to 1 KiB. The catalog in the view shows its first line |
| `belongs` | What belongs in it, up to 2 KiB |
| `excludes` | What stays out of it, up to 2 KiB |
| `sensitive` | Shows the collection only in folders whose project you bound yourself |
| `everywhere` | Shows the collection in every project. Otherwise `targets` says where |
| `targets` | Up to 64 [projects](/docs/projects/) the collection shows in, each a project id such as `prj_…` with an optional folder inside the project |

A `local` collection takes only a description, `belongs` and `excludes`. The learner and dreams fill these fields in when they create or refine a collection. You edit them on the [Memory page](#the-memory-page), and only you can clear `sensitive`.

### Which collections a session sees

A session sees its project's `local` collection first. Then come the shared collections with a target that covers its folder, the most specific target first, then those shown everywhere. A target with a folder covers that folder and every folder inside it, matched by whole folder names, so `services/` covers `services/billing/` and leaves out `services-old/`. A sensitive collection shows only in a folder you bound to its project yourself, with `caudra project bind` or on the Projects page, as [Projects](/docs/projects/) describes. A binding that Caudra made on its own is not enough. A shared collection that a hub [stopped using](#the-memory-page) shows in no session on that hub.

A session looks up its folder's project when it starts. A session in a folder that belongs to no project sees `local` and the shared collections shown everywhere that are not sensitive.

The view opens with a catalog of the collections the session sees, in at most 2 KiB. Each row gives a collection's name, its kind (`local` or `shared`), how many notes it holds, and the first line of its description. The project's lines follow and keep at least 20 KiB of the 32 KiB. The shared collections' lines come last, each inside `<memory collection="<name>">` tags, and split the remaining 10 KiB in the order the session sees them. A collection passes the room it does not use to the next one, and the room the last one leaves goes to the project's lines. A collection that does not fit in its room shows no lines.

Every `memory` command takes `collection`, which is `local` by default or the name of a collection the session sees. The agent may write to and delete from every collection the session sees. `view` also lists the catalog. The tool refuses a collection the session does not see and lists the ones it does. Entries that other sessions add to a shared collection reach the model through the `# Memory updated` reminder, as rows that start with `[<name>]`.

The decision engine reads the notes of every collection the session sees. A `search` without `collection` covers all of them, and a `search` with `collection` stays in that collection. Search hits, duplicate advice and recall rows name the collection of a note outside `local`. Recall pools the notes of every collection the session sees. When a local note and a shared note have the same name, recall names the local note.

### Where a note belongs

Every `memory` write asks the `memory_placement` decision feature which collection the note belongs in: `local` or one of the shared collections the session sees. The engine reads each collection's description, `belongs` and `excludes`. A collection with an empty description gets a built-in one. The feature sends the project's directory name, the collection written to, each collection's name, description, `belongs` and `excludes`, and the note's name and a redacted excerpt. It is on in `advise` by default once a [decision endpoint](/docs/providers/#decision-endpoints) is active.

- `advise` writes the note. When the engine picks another collection at `routing_confidence` or above, the receipt names it.
- `enforce` refuses the write instead when the collection written to has an `excludes` rule and the engine picks another collection at `routing_confidence` or above. The refusal names the collection the engine picked. Otherwise it writes the note and names the pick as `advise` does.

A session with only the `local` collection asks nothing.

### How the learner and dreams organise collections

The [learner](/docs/learning/#where-it-writes) files each note it writes in the collection whose description and rules fit it, and it can create a shared collection for at least 3 notes of one run. A [dream](/docs/learning/#collections) rereads shared collections beside the project's notes. It can move notes between collections, create a collection for notes it moves together, describe a collection better, and retire one it emptied. A collection that either one creates is shown everywhere. When its notes hold only in this project, it targets the project instead. Each collection records who created it, and the Memory page shows it.

### Moving a note

You move a note between `local` and a shared collection, or between two shared collections, from the [inspector](#the-inspector) or the [Memory page](#the-memory-page). Dreams move notes too. A move writes the note into the target and deletes it from the source as one journal step, so a failed move changes neither. A move is refused when the target already holds a note of that name.

When you start a move in the inspector, the `memory_placement` decision feature suggests where the note belongs: `local`, this machine only, or one of the collections the session sees. The suggestion and its confidence show beside the move, and only your second press moves the note. "This machine only" means the note belongs in `AGENTS.local.md`, which you edit yourself.

### The Memory page

The [web UI](/docs/serve/web-ui/#server-pages) of `caudra serve` has a **Memory** page at `/hub/memory`. Use it to check what the learner and dreams filed and to correct it. It lists the shared collections with their notes, an estimate of the tokens the notes take in a prompt, the projects each one shows in, who created it, and the nodes that sync it. Each project's `local` collection follows under the project's name, numbered when two projects have the same name. A collection's page edits what it says and lists its notes with their estimated tokens, and a note's page edits the note.

The search field at the top of the Memory page, a collection's page, a note's page, and Activity finds collections and notes as you type. It matches a collection's name, description and rules, and a note's name, headings and text, and marks the matched words. Press `/` to focus it when no text field has the keyboard, Up and Down to pick a result, Enter to open it, and Escape to close the results. When more results match than it shows, it says so, and more words narrow the search. On a collection's page, the filter above the notes matches their names at once and adds the notes whose text matches, with the matching line under each name. On a node that runs an older Caudra, the search field goes away after the first search, and the filter then matches names, writers and models only.

The hub's Memory page lists the hub's [projects](/docs/projects/). A node's Memory tab lists that node's projects. Pick a project for each target and add a folder if needed. Caudra refuses a new target whose project the machine does not know. Targets show each project by its name, and a project merged into another by the name of the one it joined. Two projects with the same name show the first line of their descriptions, or a number when that does not tell them apart. A saved target stays when its project goes away. The page shows it as **Unknown project** so you can remove it. When the page cannot read the machine's projects, targets show **Project name unavailable**, and the page keeps them as they are and says so until you reload it.

A collection's page shows its rules, the state of its latest placement review, its notes, and its recent activity. **Edit** opens the rules. When saving would show existing notes to more projects, the form says which ones before you save.

Creating a collection or saving changes to its rules starts a placement review on its own, and **Review note placement** starts one at any time. A review checks whether existing notes belong in this collection or should move out of it. It runs in the default checkout. When several checkouts see it, the page asks you to pick one. When no checkout sees it, no review can run. A review started under changed rules replaces one that is still queued or running. A queued review waits for an idle session in that checkout with learning and shared memory enabled. The page shows its progress, and when it finishes, the page reads the notes and their activity again.

The dreamer reads notes in batches alongside the descriptions and rules of that project's visible collections. A new collection comes with its initial rules. For an edited collection the dreamer sees what changed since the last completed review. The review moves notes automatically without rewriting or deleting them. You own the nodes and choose which projects and nodes can see each collection. A move uses the destination's saved audience without asking for approval on each note, even when more nodes or projects can see it. For older reviews, the **proposed** count shows moves the review suggested without applying them.

**Activity**, at `/hub/memory?view=activity`, lists the latest note changes, newest first and grouped by day. Each entry names the note, what happened to it, when, and who made the change: a placement review, a dream run, the learner, a session, or you, with the model that wrote it. **Action** keeps one kind of change, such as moves, and **By** keeps one writer. A collection's page and a node's Memory tab show the same list for their own notes. **Show more** loads older entries. A collection that no longer exists shows its name followed by `(deleted)`. After a collection is deleted, notes moved out of it show as created in their new collection.

On the hub's page you can also:

- Delete a shared collection other than `default`. Choose whether its notes move to another collection or go with it. A destination lists the notes it already holds under the same names and the nodes that gain or lose access, and a local destination names the project on this machine. If notes collide, change, or remain in the source, the collection stays.
- Select notes and move or delete them together, or move one note from its row or its page. Picking a target lists the notes it already holds, which stay where they are, and the nodes that gain or lose the notes. The filter finds notes by name, writer, model, or text.
- Choose the nodes that sync a shared collection with **Manage nodes**, as [Sync through a hub](#sync-through-a-hub-experimental) describes. The dialog lists the nodes each save adds and removes. For `default`, it warns that each node you add sends the notes of its own `default` to the hub. Its first row, **This hub**, sets whether the hub's own sessions see the collection. Clear it, and each session on the hub stops seeing the collection at its next turn. Check it again, and sessions that start or compact after that see it. The page then marks the collection **Hidden from this hub's sessions**. The hub still keeps the collection and syncs it to its nodes.

A node that the server [manages](/docs/serve/nodes/#manage-a-node) has a Memory tab at `/nodes/<id>/memory`. It edits the node's collections and notes, but does not create, delete or share collections. A collection that the node mirrors from its hub is marked **Synced from hub**: its notes can change there and sync, and only the hub changes what the collection says.

### Sync through a hub (experimental)

Update the hub and its nodes together. Memory sync pauses between versions that disagree about lowercase [note names](#note-names).

A [hub](/docs/serve/nodes/) can keep a collection in step with the nodes paired with it. This is experimental. The hub decides what each node syncs. Once the hub shares a collection with a node, from the [API](/docs/serve/api/) or the [Memory page](#the-memory-page), the node mirrors it the next time it links, without asking first. To list what syncs, run:

```bash
caudra memory collections
```

On the hub, it lists each shared collection with the nodes it is shared with. On a node, it lists each mirrored collection with its hub.

The hub sends each node the [fields](#what-a-collection-says) of every collection it shares with that node, and sends them again whenever they change on the hub. A node takes them as they are and never sends changes to them back.

Sharing `default` includes the notes already in `default` on the node. Other collections created on the node stay separate unless this hub acknowledges their create request. Sharing a collection of the same name does not overwrite local rules or upload local notes. This also protects folders you created under `global/`.

When the hub stops sharing a collection with a node, the node deletes its copy: the notes, the folder, the journal, and queued edits. Pending Forgets still go to the hub. A node that was offline discards the old copy when it next links, even if the hub shared the collection again in the meantime. A machine cannot share a collection it mirrors from a hub.

A collection a node creates goes to its hub. The node writes the collection's notes at once and asks the hub to create it, on the next link when it is offline. The hub creates it with the node's description and rules, and shares it with that node only. The hub refuses when it already has a collection of that name or holds its limit of 32 collections. The node then keeps the collection and its notes on that machine only, and never asks again. `caudra memory collections` lists such a collection with the reason.

If the hub does not know a target project yet, `caudra memory collections` shows `unknown_project`. The node keeps the request and retries as projects sync or when it next links.

The node's [link limits](/docs/serve/nodes/#link-limits) also need to serve `memory`, which they do by default, and the hub's [`memory` scope](/docs/serve/nodes/#node-scopes). A `services` list without `memory` syncs nothing.

The files are the truth. Each machine keeps its own journal and summary tree, and only note files travel, matched by name. The hub numbers every change to a collection, Forgets included, and each edit names the version it started from. When two machines edit the same version, the first edit to reach the hub wins the note, and the other becomes a sibling note named `<name>.conflict-<node>-<time>.md`, which every machine gets. The sibling's name shortens a long note name or node label. When 64 such names are taken, the edit waits for a later sync. The [inspector](#the-inspector) shows a note the sync wrote as written on another machine.

A node that cannot reach the hub queues its changes in its state directory and sends them once it links again. On each link, the node queues what changed in its folder and tells the hub, in pages of up to 1,024 notes and about 1 MiB of names, which version of each note it holds and which Forget of it it applied. The hub closes the memory channel when the lists it is still receiving run past 65,536 notes or 16 MiB of names in all. It answers with the Forgets the node has not applied, then the deletes, then the notes that changed, and the node sends its queue after that. The node sends one change of a note at a time and waits for its answer before it sends the next. When an answer from the hub is lost, the node sends the change again, and the hub gives it the same answer without applying it twice. The hub keeps each answer until the node says it has it.

A change made through the Caudra process that links to the hub, or through the hub's own server, syncs right away. The sync finds a change made in another program or another Caudra process on its next scan, every 30 seconds while the link is up.

Only a delete made through Caudra, by the `memory` tool, the inspector, a dream, or a revert, travels to the other machines. A note file that goes missing in another way comes back from the hub. While the folder of a collection is missing, for example while its drive is unmounted, the node deletes nothing and sends nothing for it. A collection whose folder is reached through a symbolic link does not sync. Inside the folder, the sync reads, writes, and deletes each note through folders it opened without following a link, so it never reads or writes through a symbolic link there. When a node deletes its copy of a collection, it removes a symbolic link inside the folder, not what the link points to. On Windows, a junction counts as a symbolic link, and the sync leaves alone a note whose name Windows reserves, such as `CON.md`, ends in a dot or a space, or holds a backslash, which other systems allow in a name. A note larger than 1 MiB stays on its machine. A note file the sync cannot read, such as one that is too large or not text, a symbolic link or a folder in its place, or one that a change is still writing, counts neither as there nor as deleted, so the sync leaves it alone.

[Forget](#forget) on any machine forgets the note on every machine that syncs the collection, journal entries included. A node that was offline at the time applies the Forget when it next syncs the collection, and drops its queued edits of the forgotten note. A note moved between collections on the hub reaches each node as a delete in the source and a new note in the target, and a node that syncs only the source sees the delete. When the hub recorded the move, forgetting the moved note erases its history through the move in each source collection. Nodes that sync a source apply that erasure without deleting a later note of the same name. A note written again under the same name after a Forget is a new note and syncs as one. So is a note of that name that a node wrote itself and never had from the hub: the node keeps it and sends it to the hub. A Forget that a crash cut short finishes before the sync reads the collection again, as long as the machine that asked for it still syncs the collection. When the hub refuses a node's Forget, for example because the collection's folder is missing on the hub, the node keeps the Forget and sends it again later, until the hub takes it.

A node that the hub revokes gets no more changes, and the hub refuses its writes. The node keeps its copy.

Browsers and phones read the hub's collections through its [API](/docs/serve/api/) and keep no copy. Project memory, journals, summary trees, transcripts, and access counts never sync. Only the hub [dreams](/docs/learning/#dreams) over a synced collection.

Restoring the hub's state directory from a backup is not supported. The restored hub numbers new changes from versions its nodes already hold, and a note forgotten after the backup comes back on the hub.

## Reminders to save notes

Models seldom write the first notes in a project on their own. While a project has few notes, the main session gets a one-time `# Save what you learned` reminder right after one of these events:

- A shell command that failed earlier in the turn now passes.
- The turn's first edit comes after at least 8 reads and searches.
- You corrected the agent or stated a rule for the project. This needs the `memory_nudge` decision feature, described below.
- The context is within the last tenth of the window before [compaction](/docs/context/#when-the-window-fills).

The reminder names the event and how many notes the project has. The model then saves a note or carries on.

Reminders become less frequent as the project gains notes:

| Notes in the project | Responses since the last reminder | Reminders per session | After a long search |
|----------------------|-----------------------------------|-----------------------|---------------------|
| 0 | 10 | 3 | Yes |
| 1 to 4 | 20 | 2 | Yes |
| 5 to 14 | 20 | 1 | No |
| 15 or more | Never | 0 | No |

A project gets at most 3 reminders a day across all its sessions, and a turn gets at most one. A session that wrote or deleted a note gets no more. A request that already carries a [recall](#relevance-from-the-decision-engine) gets no reminder, so one request never mentions memory twice.

Reminders stop permanently once the agent saves notes without them. This happens when 2 of the project's 3 newest sessions wrote a note more than 5 responses after the last reminder. Notes the [learner](/docs/learning/) writes do not count.

Only the main session in build mode gets reminders, and only when it has the `memory` tool. Subagents, plan mode, `--print` runs, and the learner never do. To turn them off:

```toml
[agent]
memory_nudges = false
```

The `memory_nudge` decision feature is off by default and supports `shadow` and `advise`. At each new message you send, if the session is still eligible for a reminder, it asks the [decision engine](/docs/providers/#decision-endpoints) whether the message corrects the agent or states a rule a later session should follow. It sends redacted excerpts of the message and of the agent's preceding reply. In `advise`, an answer at or above `routing_confidence` adds the reminder to the turn's next request. `shadow` only records the answer.

## Relevance from the decision engine

Three [decision features](/docs/configuration/#reranking) can judge which notes matter, and a fourth, `memory_index`, picks rows of the [topic index](#the-topic-index). Each is on by default once a [decision endpoint](/docs/providers/#decision-endpoints) is active. They send note names, headings, and redacted excerpts of up to 400 bytes to that engine.

| Feature | Mode | Effect |
|---------|------|--------|
| `memory_search` | `enforce` | `search` takes up to 64 word matches and shows the ones the engine scores at or above `relevance_floor`, most relevant first, up to 10. A notice names the matches it left out, and `read` still opens any of them |
| `memory_recall` | `advise` | A reminder names up to 3 notes that the engine scores at or above `recall_confidence`. It runs at each new user message, when a todo step starts, when a goal check finds the goal unmet, and after compaction. A note is named once per conversation, and the agent reads it before relying on it |
| `memory_duplicates` | `advise` | After `write` creates a note under a new name, the receipt names existing notes that may cover the same topic and suggests rewriting one of them instead |

Recall judges the message together with what the session is working on: the todo in progress, up to 3 open todos, the request before a short one such as "commit this", and, after a goal check, the goal and the evaluator's reason. It weighs the 16 notes that share the most significant words with all of these. A rare word counts for more than a common one, a word matches its other forms, so "resizing" finds "resize", and notes the conversation already read are left out. At a new message, recall runs before the turn starts, alongside skill and `code` module suggestions, within `timeout_ms`, and a chip at the right edge of your message counts the wait. Click the chip to see which notes recall named, and the notes that came closest with their scores against `recall_confidence`. A recall when a step starts or a goal check fails comes at least 5 model requests after the previous one. When a step starts, the chip goes on the todo card that started it. A recall Caudra starts on its own names why in its line, such as `memory_recall · step started · no notes`, `goal unmet`, or `after compaction`.

Subagents recall too, from the notes their `memory` tool reads, although their prompt has no view. The [learner](/docs/learning/) never recalls. A write is never blocked or changed by duplicate advice. When the engine fails, times out, or refuses, search shows its word matches as before and the other two add nothing.

## Summaries and spend

The summaries come from the Memory model job. When unbound, it uses the model running the session, as compaction does, because a summary line represents its notes for months. A stronger model costs several times more per line than a Fast one. To spend less, bind Memory to Fast or to an exact model in `/model`, as [Model jobs](/docs/providers/#model-jobs) describes. Caudra chooses the model again each time you switch the Chat model or change a binding in `/model`. The next line uses the new choice, while a line being written finishes on the model it started with. Other Caudra processes that are already running see a binding change only after they restart. When a Memory binding cannot be resolved or its model cannot be loaded, summaries pause until the next switch or the next session.

Summaries are written while a TUI, SDK, or [ACP](/docs/acp/) session runs, two at a time. A one-shot `--print` run reads the view and writes notes, and leaves the summaries to the next long-running session.

In `/usage`, the session that runs the summaries counts their spend under the summarizing model, and the lifetime view lists it under `memory`, as does `caudra storage usage --group-by purpose`. See [Lifetime spend](/docs/token-economy/#lifetime-spend).

Several Caudra processes can work on one project at once. They share the summarizing through leases, so no line is written twice. If a model call fails for a temporary reason, such as a rate limit, Caudra retries the line 10 seconds later.

Summarizing is on by default. To stop it:

```toml
[agent]
summarize_memory = false
```

New notes then show in the view by their name and first heading, as not summarized yet, and `memory search` still finds them. Once their lines pass 32 KiB, the view keeps the newest lines that fit, as [The view](#the-view) describes.

## The inspector

`/memory` opens an inspector of the current notes and summary tree. It starts on the project's `local` notes, and `g` steps through the [shared collections](#global-memory) the session sees, then back to `local`. The title names the scope on screen.

The header counts the entries and the lines of the view, draws a gauge of the bytes the view uses out of 32 KiB, or 10 KiB for a shared collection, and counts the lines being summarized and those still pending. It shows `summarizing off` when `summarize_memory` is false. While a view line waits for its summary, or a summary is being written, the inspector reads the journal again every 2 seconds.

The outline lists the view in the order the model reads it. Each line expands one level at a time into the two lines it was made from, down to the notes. A mark in front of each line gives its state:

| Mark | State |
|------|-------|
| `●` | Summarized by the model |
| `○` | Kept word for word |
| `◌` | Not summarized yet |
| A spinner | A summary is being written |

The bar after each address grows with the line's level, so a line covering 8 entries has a longer bar than one covering 2. A note that was rewritten or deleted later is dimmed, with the entry that replaced it, such as `→ 547`.

The detail pane sits beside the outline on a wide terminal and below it on a narrow one. For the selected line it shows the range of entries, the dates, the size out of 512 B, and the model that wrote it, or `verbatim`. A sentence places the line in the mechanism. For a view line it says what the line merges with next or what it waits for. For a line below the view it names the view line that holds it and the zoom that opens it. On a single entry, the pane then says who wrote it, the model that wrote it, the history it cites, and whether it is still the newest entry of its name. On a note's newest entry it also counts the [recalls and reads](#who-wrote-a-note-and-how-it-is-used), with when a session last read it. The line's text follows, then a small drawing of the tree around the selection, with at most 7 boxes. In the drawing a view line has a double border, a line still waiting for its text has a dotted edge into it, and the selected line sits between `‹` and `›`. With `mermaid = "off"` under [`[ui]`](/docs/configuration/#ui), the drawing uses the outline's tree lines instead.

On the project's notes, `s` switches between two modes:

| Mode | Shows |
|------|-------|
| Live | The current view |
| This session | The view captured in this session's system prompt, followed by the entries added since. Each is marked `reminder` when it reached the model through the reminder, or `written here` when this session wrote it. Before the session's first turn it says that no request has been prepared yet |

The inspector takes these keys:

| Key | Action |
|-----|--------|
| `↑` `↓` `PgUp` `PgDn` `Home` `End` | Move |
| `→` | Expand the line, then step into its first child |
| `←` | Collapse the line, then step to its parent |
| `Enter` | Expand or collapse. On a note, open it in the [workbench](/docs/workbench/#plans-memory-notes-and-prompt-drafts) |
| `/` | Search the notes. `Enter` on a hit reveals it in the outline |
| `m` | Jump to the next pair to merge |
| `s` | Switch between Live and This session. Project notes only |
| `g` | Show the next scope: `local`, then each shared collection |
| `y` | Copy the line text, or the note |
| `t` | [Move](#moving-a-note) the note to another scope. Press twice. `Tab` between the presses aims at the next scope. Only on the newest entry of a note |
| `d` | Delete the note. Press twice. Only on the newest entry of a note |
| `x` | [Forget](#forget) the note. Press twice, after a warning. Only on the newest entry of a note |
| `Esc` | Clear the search, then close |

A revealed hit shows the zoom path from the view down to the note, such as `4 zooms from the view: 368+8 › 372+4 › 374+2 › 375+1`. The agent takes the same path with `zoom` to read that note whole.

A click selects a row, and a click on a chevron expands or collapses it. The wheel scrolls the pane under the pointer. A click on a key in the footer runs it, except the arrows.

## Forget

`x` in the inspector forgets a note, after a warning and a second press. The model has no command for it.

Forgetting blanks the text of every version of the note in the journal and removes the note file. A note that moved between collections is forgotten in each collection it passed through. It also drops every summary line that covers the note's first version or any later entry, because the model could have read the note while writing any of them. The summarizer then writes those lines again without it.

The journal otherwise keeps every version of every note, so forgetting removes a secret from the notes and journal. It also drops what `/learn` keeps of the note: the learned changes to it, which could bring it back, and the transcripts of the runs that wrote it and of every dream over its project or collection. A dream still running over that project or collection saves no transcript and changes nothing. A session transcript that read the note keeps its copy, and so does a view that a running session captured earlier.
