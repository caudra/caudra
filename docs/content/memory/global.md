---
title: "Global memory"
description: "Shared memory collections that reach every project, the Memory page, and sync through a hub."
---

Some notes hold beyond one project, such as your own habits or the conventions of every repository at work. Caudra keeps every note in a collection. A project's own notes, which the sections above describe, form its `local` collection, which stays on this machine and never syncs. Shared collections hold the notes that reach further. Each one is a folder of notes with a journal and summary tree of its own, at `global/<name>/memories/` in the state directory.

The `default` shared collection always exists and shows in every project. Its description is "Your own preferences and habits that hold in every project". A shared collection's name has 1 to 64 lowercase letters, digits and `-`, and `local` is reserved. A machine refuses to create another shared collection once it holds 32. A folder you create under `global/` with a valid name becomes a collection shown everywhere.

The collections live in the state directory, and Caudra reads and writes their notes through no symbolic link: a note file that is a link counts as deleted, and a collection folder reached through a link counts as missing. While a collection's folder is missing, its notes stay out of the view and recall, the view says that the folder is missing, and the journal keeps every entry. The notes come back with the folder.

## What a collection says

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

## Which collections a session sees

A session sees its project's `local` collection first. Then come the shared collections with a target that covers its folder, the most specific target first, then those shown everywhere. A target with a folder covers that folder and every folder inside it, matched by whole folder names, so `services/` covers `services/billing/` and leaves out `services-old/`. A sensitive collection shows only in a folder you bound to its project yourself, with `caudra project bind` or on the Projects page, as [Projects](/docs/projects/) describes. A binding that Caudra made on its own is not enough. A shared collection that a hub [stopped using](#the-memory-page) shows in no session on that hub.

A session looks up its folder's project when it starts. A session in a folder that belongs to no project sees `local` and the shared collections shown everywhere that are not sensitive.

The view opens with a catalog of the collections the session sees, in at most 2 KiB. Each row gives a collection's name, its kind (`local` or `shared`), how many notes it holds, and the first line of its description. The project's lines follow and keep at least 20 KiB of the 32 KiB. The shared collections' lines come last, each inside `<memory collection="<name>">` tags, and split the remaining 10 KiB in the order the session sees them. A collection passes the room it does not use to the next one, and the room the last one leaves goes to the project's lines. A collection that does not fit in its room shows no lines.

Every `memory` command takes `collection`, which is `local` by default or the name of a collection the session sees. The agent may write to and delete from every collection the session sees. `view` also lists the catalog. The tool refuses a collection the session does not see and lists the ones it does. Entries that other sessions add to a shared collection reach the model through the `# Memory updated` reminder, as rows that start with `[<name>]`.

The decision engine reads the notes of every collection the session sees. A `search` without `collection` covers all of them, and a `search` with `collection` stays in that collection. Search hits, duplicate advice and recall rows name the collection of a note outside `local`. Recall pools the notes of every collection the session sees. When a local note and a shared note have the same name, recall names the local note.

## Where a note belongs

Every `memory` write asks the `memory_placement` decision feature which collection the note belongs in: `local` or one of the shared collections the session sees. The engine reads each collection's description, `belongs` and `excludes`. A collection with an empty description gets a built-in one. The feature sends the project's directory name, the collection written to, each collection's name, description, `belongs` and `excludes`, and the note's name and a redacted excerpt. It is on in `advise` by default once a [decision endpoint](/docs/providers/#decision-endpoints) is active.

- `advise` writes the note. When the engine picks another collection at `routing_confidence` or above, the receipt names it.
- `enforce` refuses the write instead when the collection written to has an `excludes` rule and the engine picks another collection at `routing_confidence` or above. The refusal names the collection the engine picked. Otherwise it writes the note and names the pick as `advise` does.

A session with only the `local` collection asks nothing.

## How the learner and dreams organise collections

The [learner](/docs/learning/#where-it-writes) files each note it writes in the collection whose description and rules fit it, and it can create a shared collection for at least 3 notes of one run. A [dream](/docs/learning/#collections) rereads shared collections beside the project's notes. It can move notes between collections, create a collection for notes it moves together, describe a collection better, and retire one it emptied. A collection that either one creates is shown everywhere. When its notes hold only in this project, it targets the project instead. Each collection records who created it, and the Memory page shows it.

## Moving a note

You move a note between `local` and a shared collection, or between two shared collections, from the [inspector](/docs/memory/#the-inspector) or the [Memory page](#the-memory-page). Dreams move notes too. A move writes the note into the target and deletes it from the source as one journal step, so a failed move changes neither. A move is refused when the target already holds a note of that name.

When you start a move in the inspector, the `memory_placement` decision feature suggests where the note belongs: `local`, this machine only, or one of the collections the session sees. The suggestion and its confidence show beside the move, and only your second press moves the note. "This machine only" means the note belongs in `AGENTS.local.md`, which you edit yourself.

## The Memory page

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

## Sync through a hub (experimental)

Update the hub and its nodes together. Memory sync pauses between versions that disagree about lowercase [note names](/docs/memory/#note-names).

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

The files are the truth. Each machine keeps its own journal and summary tree, and only note files travel, matched by name. The hub numbers every change to a collection, Forgets included, and each edit names the version it started from. When two machines edit the same version, the first edit to reach the hub wins the note, and the other becomes a sibling note named `<name>.conflict-<node>-<time>.md`, which every machine gets. The sibling's name shortens a long note name or node label. When 64 such names are taken, the edit waits for a later sync. The [inspector](/docs/memory/#the-inspector) shows a note the sync wrote as written on another machine.

A node that cannot reach the hub queues its changes in its state directory and sends them once it links again. On each link, the node queues what changed in its folder and tells the hub, in pages of up to 1,024 notes and about 1 MiB of names, which version of each note it holds and which Forget of it it applied. The hub closes the memory channel when the lists it is still receiving run past 65,536 notes or 16 MiB of names in all. It answers with the Forgets the node has not applied, then the deletes, then the notes that changed, and the node sends its queue after that. The node sends one change of a note at a time and waits for its answer before it sends the next. When an answer from the hub is lost, the node sends the change again, and the hub gives it the same answer without applying it twice. The hub keeps each answer until the node says it has it.

A change made through the Caudra process that links to the hub, or through the hub's own server, syncs right away. The sync finds a change made in another program or another Caudra process on its next scan, every 30 seconds while the link is up.

Only a delete made through Caudra, by the `memory` tool, the inspector, a dream, or a revert, travels to the other machines. A note file that goes missing in another way comes back from the hub. While the folder of a collection is missing, for example while its drive is unmounted, the node deletes nothing and sends nothing for it. A collection whose folder is reached through a symbolic link does not sync. Inside the folder, the sync reads, writes, and deletes each note through folders it opened without following a link, so it never reads or writes through a symbolic link there. When a node deletes its copy of a collection, it removes a symbolic link inside the folder, not what the link points to. On Windows, a junction counts as a symbolic link, and the sync leaves alone a note whose name Windows reserves, such as `CON.md`, ends in a dot or a space, or holds a backslash, which other systems allow in a name. A note larger than 1 MiB stays on its machine. A note file the sync cannot read, such as one that is too large or not text, a symbolic link or a folder in its place, or one that a change is still writing, counts neither as there nor as deleted, so the sync leaves it alone.

[Forget](/docs/memory/#forget) on any machine forgets the note on every machine that syncs the collection, journal entries included. A node that was offline at the time applies the Forget when it next syncs the collection, and drops its queued edits of the forgotten note. A note moved between collections on the hub reaches each node as a delete in the source and a new note in the target, and a node that syncs only the source sees the delete. When the hub recorded the move, forgetting the moved note erases its history through the move in each source collection. Nodes that sync a source apply that erasure without deleting a later note of the same name. A note written again under the same name after a Forget is a new note and syncs as one. So is a note of that name that a node wrote itself and never had from the hub: the node keeps it and sends it to the hub. A Forget that a crash cut short finishes before the sync reads the collection again, as long as the machine that asked for it still syncs the collection. When the hub refuses a node's Forget, for example because the collection's folder is missing on the hub, the node keeps the Forget and sends it again later, until the hub takes it.

A node that the hub revokes gets no more changes, and the hub refuses its writes. The node keeps its copy.

Browsers and phones read the hub's collections through its [API](/docs/serve/api/) and keep no copy. Project memory, journals, summary trees, transcripts, and access counts never sync. Only the hub [dreams](/docs/learning/#dreams) over a synced collection.

Restoring the hub's state directory from a backup is not supported. The restored hub numbers new changes from versions its nodes already hold, and a note forgotten after the backup comes back on the hub.
