---
title: "Global memory"
description: "Shared memory collections that reach every project, the Memory page, and sync through a hub."
---

Caudra groups [memory notes](/docs/memory/) into collections. The `local` collection stays on this machine and never syncs. Use shared collections for notes that apply across projects, such as your preferences or team conventions.

| Collection | Folder in the state directory | Shown in |
|------------|-------------------------------|----------|
| `local` | The project's `memories/`, as [Memory](/docs/memory/#notes-and-the-journal) describes | Its own project |
| `default` | `global/default/memories/` | Every project. It always exists, and its description is "Your own preferences and habits that hold in every project" |
| Any other shared collection | `global/<name>/memories/` | The projects its [targets](#what-a-collection-says) name, or every project |

Once you use [spaces](/docs/spaces/), a collection reaches only sessions in spaces that hold it or were given it, as [Collections and spaces](#collections-and-spaces) describes.

These rules apply to shared collections:

- Each one has a journal and summary tree of its own.
- A name has 1 to 64 lowercase letters, digits, and `-`. `local` is reserved.
- A machine refuses to create another shared collection once it holds 32.
- A folder you create under `global/` with a valid name becomes a collection shown everywhere.
- Caudra never follows symbolic links to read or write notes. A linked note counts as deleted in the journal, and a linked collection folder counts as missing.
- While a collection's folder is missing, its notes stay out of the view and recall, the view says that the folder is missing, and the journal keeps every entry. The notes come back with the folder.

## What a collection says

Each collection describes itself, so the agent, the learner, and dreams can tell where a note belongs:

| Field | Meaning |
|-------|---------|
| `description` | What the collection is for, up to 1 KiB. The catalog in the view shows its first line |
| `belongs` | What belongs in it, up to 2 KiB |
| `excludes` | What stays out of it, up to 2 KiB |
| `sensitive` | Shows the collection only in folders whose project you bound yourself |
| `everywhere` | Shows the collection in every project. Otherwise `targets` says where |
| `targets` | Up to 64 [projects](/docs/projects/) the collection shows in, each a project id such as `prj_…` with an optional folder inside the project |

- A `local` collection takes only `description`, `belongs`, and `excludes`.
- The learner and dreams fill these fields in when they create or refine a collection.
- You edit them on the [`Memory` page](#the-memory-page), and only you can clear `sensitive`.

## Which collections a session sees

A session sees its project's `local` collection first, then the shared collections that pass these checks:

```mermaid
flowchart TD
  C[Shared collection] --> P{Held by the session's space or shared with it?}
  P -->|no| H[Not seen]
  P -->|yes| U{Hidden from this hub's sessions?}
  U -->|yes| H
  U -->|no| S{Sensitive?}
  S -->|yes| B{You bound the folder to its project?}
  B -->|no| H
  B -->|yes| E
  S -->|no| E{Shown everywhere?}
  E -->|yes| V[Seen]
  E -->|no| T{A target covers the folder?}
  T -->|yes| V
  T -->|no| H
```

- Collections a target covers come first, the most specific target first, then those shown everywhere.
- A target with a folder covers that folder and every folder inside it, matched by whole folder names. `services/` covers `services/billing/` and leaves out `services-old/`.
- Bind a folder with `caudra project bind` or on the `Projects` page. An [automatic binding](/docs/projects/) does not show a sensitive collection.
- A collection is hidden from a hub's sessions when you clear `This hub` in `Manage nodes` on the [`Memory` page](#manage-collections-and-notes).
- A session looks up its folder's project when it starts. In a folder that belongs to no project, it sees `local` and the shared collections shown everywhere that are not sensitive.

The [view](/docs/memory/#the-view) opens with a catalog showing each collection's name, kind (`local` or `shared`), note count, and first line of its description. The catalog marks a collection `read-only` when the session may not change its notes. It counts any collections that do not fit. The `local` lines come first, followed by shared lines inside `<memory collection="<name>">` tags. Even when a collection's lines do not fit, the agent can search its notes.

The `memory` tool and the decision engine work across the collections the session sees:

- Every `memory` command accepts a visible `collection`. The default is `local` except for `search`. If the collection is not visible, the tool refuses it and lists the visible ones.
- The agent may write to and delete from every collection the session sees, except those marked `read-only`. `view` also lists the catalog.
- A `search` without `collection` covers every collection the session sees, and a `search` with `collection` stays in that collection.
- Search hits, duplicate advice, and recall rows name the collection of a note outside `local`.
- Recall pools the notes of every collection the session sees. When a local note and a shared note have the same name, recall names the local note.
- Entries that other sessions add to a shared collection reach the model through the `# Memory updated` reminder, as rows that start with `[<name>]`.

## Collections and spaces

Every shared collection belongs to one [space](/docs/spaces/), and other spaces see it only while you share it with them. `default` and all collections you had before you created a space belong to `General`.

| To | Run |
|----|-----|
| Move a collection to another space | `caudra space move memory house-style Acme` |
| Let another space read its notes | `caudra space share memory house-style Acme` |
| Let another space change its notes too | `caudra space share memory house-style Acme --use` |
| Stop sharing it | `caudra space share memory house-style Acme --stop` |

- `everywhere` and `targets` choose among the projects of the spaces that see the collection.
- When you move a project to another space, a collection that shows only in that project moves with it. A collection that shows in several projects moves once all of them are in the same other space. One that shows everywhere stays, and so does one that is [synced from a hub](#sync-through-a-hub-experimental). Caudra names every collection that the agents of the project no longer see, so that you can share it.
- A project's `local` notes are seen in the space that holds the project and in the spaces you shared the project with. The notes of a folder without a project are seen in `General`. Inside a folder that you bound, they are seen where the project of that folder is.
- To an agent, a collection of another space looks the same as one that does not exist. Names are unique across all spaces, so a new collection cannot take a name that another space uses.
- When you move a collection or stop sharing it, a running session loses it at its next call.
- When you share a collection, running sessions can use it with the `memory` tool from their next call on. Their memory view lists it once they start again or compact.
- A collection that the [learner or a dream](/docs/learning/) creates belongs to the space of its session.
- A new collection belongs to the open space in the web UI or to `General` if you create its folder under `global/` from the command line.

## Where a note belongs

The `memory_placement` decision feature checks every `memory` write against the collections the session sees and says whether the note belongs in another one. It is on in `advise` by default once a [decision endpoint](/docs/providers/#decision-endpoints) is active. A session with only the `local` collection asks nothing.

| Mode | When the engine picks another collection at `routing_confidence` or above |
|------|---------------------------------------------------------------------------|
| `advise` | Writes the note, and the receipt names the collection the engine picked |
| `enforce` | Refuses the write and names the collection the engine picked, when the collection written to has an `excludes` rule. Otherwise writes the note and names the pick as `advise` does |

The feature sends the project's directory name, the collection written to, each collection's name, `description`, `belongs`, and `excludes`, and the note's name and a redacted excerpt. A collection with an empty description gets a built-in one.

## How the learner and dreams organise collections

The [learner](/docs/learning/#where-it-writes) and [dreams](/docs/learning/#collections) file notes in the collection whose description and rules fit them.

- The learner can create a shared collection for at least 3 notes of one run.
- A dream rereads shared collections beside the project's notes. It can move notes between collections, create a collection for notes it moves together, describe a collection better, and retire one it emptied.
- A collection that either one creates is shown everywhere. When its notes hold only in this project, it targets the project instead.
- Each collection records who created it, and the `Memory` page shows it.
- In a [space](/docs/spaces/), both work only on projects and collections that belong to that space. They leave everything that is shared with it unchanged.

## Moving a note

You move a note between `local` and a shared collection, or between two shared collections, from the [inspector](/docs/memory/#the-inspector) or the [`Memory` page](#the-memory-page). Dreams move notes too.

- A move writes the note into the target and deletes it from the source in one step, so a failed move changes neither.
- A move is refused when the target already holds a note of that name.
- When you start a move in the inspector, `memory_placement` suggests a destination and shows its confidence. Press `t` again to move the note to the selected collection.
- If you see `this machine only (AGENTS.local.md)`, edit that file yourself.

## The Memory page

Open `Memory` in the [web UI sidebar](/docs/serve/web-ui/#layout) to check what the learner and dreams saved. `New collection` uses the [open space](/docs/spaces/web/). If you chose `All spaces`, the form asks for `Space`.

The hub opens `Collections` at `/hub/memory` across spaces. In one space, `Project notes` lists notes for projects in or shared with that space. A [managed node](/docs/serve/nodes/#manage-a-node) opens `Project notes` at `/nodes/<id>/memory`.

To check a project's notes on another machine, choose `All spaces` first if you use spaces. Open `Project notes` and choose the machine under `Viewing`. The tab stays open. Switching machines while reading a note opens the other machine's list of collections. It does not change which nodes sync a collection.

| Page | Shows | Edits |
|------|-------|-------|
| `Project notes` | Each project's collection on the selected machine, with its note count and estimated tokens. Projects with the same name get numbers | The project's rules and notes on this machine only. Local notes never sync |
| `Collections` | Each collection's note count, estimated tokens, projects, creator, and the nodes that sync it | Collections and notes, as [Manage collections and notes](#manage-collections-and-notes) describes. Choose `This hub` to create, delete, or share a collection |
| A collection's page | Its rules, the state of its latest placement review, its notes with their estimated tokens, and its recent activity | What the collection says, with `Edit`. When saving would show existing notes to more projects, the form says which ones before you save |
| A note's page | The note | The note |

### Search the Memory page

The search field on `Memory`, collection and note pages, and `Activity` searches both tabs on the selected machine. In one space, it searches only that space's projects and collections, including those shared with it. Each result says `Project notes` or `Collections`. Under `All spaces` on the hub it also names the space.

Search marks matches in a collection's name, description, and rules, and in a note's name, headings, and text.

| Key | Action |
|-----|--------|
| `/` | Focus the search field when no text field has the keyboard |
| `Up` `Down` | Pick a result |
| `Enter` | Open the result |
| `Escape` | Close the results |

- When more results match than it shows, it says so, and more words narrow the search.
- On a collection's page, the filter above the notes matches their names at once and adds the notes whose text matches, with the matching line under each name.
- On a node that runs an older Caudra, the search field goes away after the first search, and the filter then matches names, writers, and models only.

### Targets on the Memory page

The hub's `Memory` page lists the hub's [projects](/docs/projects/), and a node's `Memory` tab lists that node's projects. Pick a project for each target and add a folder if needed.

- Caudra refuses a new target whose project the machine does not know.
- Targets show each project by its name, and a project merged into another by the name of the one it joined.
- Two projects with the same name show the first line of their descriptions, or a number when that does not tell them apart.
- A saved target stays when its project goes away. The page shows it as `Unknown project` so you can remove it.
- When the page cannot read the machine's projects, targets show `Project name unavailable`. The page keeps them as they are and says so until you reload it.

### Placement reviews

A placement review checks whether existing notes belong in a collection or should move out of it. Creating a collection or saving changes to its rules starts one, and `Review note placement` starts one at any time.

- A review runs in the default checkout. When several checkouts see the collection, the page asks you to pick one. When no checkout sees it, no review can run.
- A review started under changed rules replaces one that is still queued or running.
- A queued review waits for an idle session in that checkout with learning and shared memory enabled. The page shows its progress, and when it finishes, the page reads the notes and their activity again.
- The dreamer reads the notes alongside the descriptions and rules of that project's visible collections. For a new collection it sees the initial rules, and for an edited one it sees what changed since the last completed review.
- A review moves notes without asking for approval on each note, and never rewrites or deletes them. A move uses the destination's saved audience, even when more nodes or projects can see it. You own the nodes and choose which projects and nodes can see each collection.
- For older reviews, the `proposed` count shows moves the review suggested without applying them.

### Activity

`Activity` on the hub's `Memory` page lists the latest note changes at `/hub/memory?view=activity`, newest first and grouped by day. If you have several spaces, choose `All spaces` to see it. Each entry names the note, what happened to it, when, and who made the change: a placement review, a dream run, the learner, a session, or you, with the model that wrote it.

- `Action` keeps one kind of change, such as moves, and `By` keeps one writer.
- A collection's page and a node's `Memory` tab show the same list for their own notes.
- `Show more` loads older entries.
- A collection that no longer exists shows its name followed by `(deleted)`. After a collection is deleted, notes moved out of it show as created in their new collection.

### Manage collections and notes

The hub's [`Memory` page](#the-memory-page) lets you manage shared collections and their notes:

- Use a collection's row menu to [move or share it with another space](/docs/spaces/web/#move-or-share-what-a-space-holds). Sharing with another space is separate from syncing with another machine.
- Delete a shared collection other than `default`. Choose whether its notes move to another collection or go with it. A destination lists the notes it already holds under the same names and the nodes that gain or lose access, and a local destination names the project on this machine. If notes collide, change, or remain in the source, the collection stays.
- Select notes and move or delete them together, or move one note from its row or its page. Picking a target lists the notes it already holds, which stay where they are, and the nodes that gain or lose the notes. The filter finds notes by name, writer, model, or text.
- Choose the nodes that sync a shared collection with `Manage nodes`, as [Sync through a hub](#sync-through-a-hub-experimental) describes. The dialog lists the nodes each save adds and removes. For `default`, it warns that each node you add sends the notes of its own `default` to the hub.

The first row of `Manage nodes`, `This hub`, sets whether the hub's own sessions see the collection:

- Clear it, and each session on the hub stops seeing the collection at its next turn. The page then marks the collection `Hidden from this hub's sessions`. The hub still keeps the collection and syncs it to its nodes.
- Check it again, and sessions that start or compact after that see the collection.

On a node, `Synced from hub` marks a collection the node mirrors. You can edit its notes on the node if the node allows changes. Those edits sync. Only the hub can change the collection's rules.

## Sync through a hub (experimental)

A [hub](/docs/serve/nodes/) can keep a collection in step with the nodes paired with it. This is experimental. Update the hub and its nodes together, because memory sync pauses between versions that disagree about lowercase [note names](/docs/memory/#note-names).

The hub decides what each node syncs. Once the hub shares a collection with a node, from the [API](/docs/serve/api/) or the [`Memory` page](#the-memory-page), the node mirrors it the next time it links, without asking first. To list what syncs, run:

```bash
caudra memory collections
```

On the hub, it lists each shared collection with the nodes it is shared with. On a node, it lists each mirrored collection with its hub.

Sync needs `memory` on both ends:

- The node's [link limits](/docs/serve/nodes/#link-limits) must serve `memory`, which they do by default.
- The node must hold the [`memory` scope](/docs/serve/nodes/#node-scopes) on the hub.
- A `services` list without `memory` syncs nothing.

### What syncs

The hub and its nodes sync notes by name, and the hub controls the collection's rules.

| Syncs | Never syncs |
|-------|-------------|
| The notes of collections the hub shares with the node | Project memory |
| Forgets | Journals and summary trees |
| The [fields](#what-a-collection-says) of each shared collection, from the hub to the node only | Transcripts and access counts |

- The hub sends a collection's fields again whenever they change on the hub. A node takes them as they are and never sends changes to them back.
- Sharing `default` includes the notes already in `default` on the node. If `default` belongs to another [space](/docs/spaces/) on the hub, the node keeps its own notes to itself, and `caudra memory collections` there shows `name_taken`. Once its `default` folder holds no files, hidden ones included, the node takes the hub's the next time it links. A node on a version without spaces sends its notes anyway, so update it before you share such a `default`.
- Other collections created on the node stay separate unless this hub acknowledged their create request. Sharing a collection of the same name does not overwrite local rules or upload local notes. This also protects folders you created under `global/`.
- A machine cannot share a collection it mirrors from a hub.
- A node keeps a shared collection in the [space](/docs/spaces/) it has on the hub. On a node that does not follow the hub's spaces, the collection belongs to `General`.
- Browsers and phones read the hub's collections through its [API](/docs/serve/api/) and keep no copy.
- Only the hub [dreams](/docs/learning/#dreams) over a synced collection.

### When a share starts or stops

A node asks its hub to share each new collection it creates. For a collection outside `General`, it asks only the hub that manages it.

The node writes the notes at once. If offline, it sends the request when it next links.

| Hub response | Result |
|--------------|--------|
| Accepts | The hub uses the node's description and rules and shares the collection with that node only |
| Name taken or 32 collections already on the hub | The collection and notes stay on the node. The node never asks again. `caudra memory collections` shows the reason |
| Target project unknown | `caudra memory collections` shows `unknown_project`. The node retries as projects sync or when it next links |

When the hub stops sharing a collection with a node, the node deletes its copy: the notes, the folder, the journal, and queued edits. Pending Forgets still go to the hub. A node that was offline discards the old copy when it next links, even if the hub shared the collection again in the meantime.

A node that the hub revokes gets no more changes, and the hub refuses its writes. The node keeps its copy.

### Edits and conflicts

The first edit of a note version to reach the hub wins.

- When two machines edit the same version, every machine that syncs the collection gets the other edit as `<name>.conflict-<node>-<time>.md`. Caudra shortens long names and node labels. If it cannot find a free name, the edit waits for a later sync.
- An offline node sends queued changes when it reconnects.
- Changes made in the linked Caudra process or the hub's server sync right away. Edits in other programs or Caudra processes sync on the next scan.
- The hub stops memory sync if the node reports more than 65,536 notes or 16 MiB of note names in total.
- The [inspector](/docs/memory/#the-inspector) shows a note the sync wrote as written on another machine.

### Deletes, links, and file limits

Only a delete made through Caudra travels to the other machines: by the `memory` tool, the inspector, a dream, or a revert. A note file that goes missing in another way comes back from the hub.

- While the folder of a collection is missing, for example while its drive is unmounted, the node deletes nothing and sends nothing for it.
- A collection whose folder is reached through a symbolic link does not sync. Inside the folder, the sync never reads or writes through a symbolic link.
- When a node deletes its copy of a collection, it removes a symbolic link inside the folder, not what the link points to.
- On Windows, a junction counts as a symbolic link. The sync leaves alone a note whose name Windows reserves, such as `CON.md`, ends in a dot or a space, or holds a backslash, which other systems allow in a name.
- A note larger than 1 MiB stays on its machine.
- The sync leaves alone a note file it cannot read, such as one that is too large or not text, a symbolic link or a folder in its place, or one that a change is still writing. It counts that file neither as there nor as deleted.

### Forget across machines

[Forget](/docs/memory/#forget) on any machine forgets the note on every machine that syncs the collection, journal entries included.

- A node that was offline at the time applies the Forget when it next syncs the collection, and drops its queued edits of the forgotten note.
- After a crash, an interrupted Forget completes if the requesting machine still syncs the collection.
- When the hub refuses a node's Forget, for example because the collection's folder is missing on the hub, the node keeps the Forget and sends it again later, until the hub takes it.
- A note written again under the same name after a Forget is a new note and syncs as one. So is a note of that name that a node wrote itself and never had from the hub. The node keeps it and sends it to the hub.

A note moved between collections on the hub reaches each node as a delete in the source and a new note in the target. A node that syncs only the source sees the delete. When the hub recorded the move, forgetting the moved note erases its history through the move in each source collection. Nodes that sync a source apply that erasure without deleting a later note of the same name.

### Restoring the hub from a backup

Caudra does not support restoring the hub's state directory from a backup. The restored hub can disagree with its nodes about which changes have synced. Notes forgotten after the backup return on the hub.
