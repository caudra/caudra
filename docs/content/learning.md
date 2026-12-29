---
title: "Continual learning"
description: "How Caudra learns from your conversations in the background, where it writes what it learned, and how to review, revert, or turn it off."
---

Caudra's background learner reviews your corrections, interrupted answers, refused calls, and repeated preferences. It records lasting information in your instruction files and the project's [memory](/docs/memory/) for later sessions to use.

The learner works outside your conversation. Running sessions see an [instruction file change](/docs/context/#instruction-files) notice or a [memory update](/docs/memory/#when-the-view-changes). Open [`/learn`](#reviewing-what-it-learned) to review changes, including [skill drafts](#skill-drafts) that need your approval.

## When it runs

The learner runs while an interactive TUI, SDK, or ACP session is idle. Press `n` in `/learn` to run it without waiting for more messages or the next scheduled run.

- Caudra counts messages you type across the project's sessions. Messages sent by hooks, autopilot, or another session do not count.
- Learning starts sooner in a project without [memory notes](/docs/memory/) and runs more often when there is history left to review.
- Each project gets up to 8 learner runs a day, excluding `skipped` runs and [dreams](#dreams).
- Only one Caudra process learns a project at a time.
- `--print` runs and ephemeral sessions never learn.
- When you use [spaces](/docs/spaces/), only sessions in the space that holds the project learn, and nothing learns while that space is paused. The learner and dreams read only the sessions of that space.
- The first run in a project reads the last 7 days. Each later run reads from where the last one stopped.
- The learner reads the [search index](/docs/sessions/#search-index) and does not run while saved messages are still missing from it. A run you request then appears as `skipped` in `/learn` with the reason. The next run starts at the same point. Caudra leaves out saved messages that it cannot read.
- Learning works in any folder, including one of notes, documents, or research that is not a git repository. The checks that read git apply only in a repository.

## What it reads

The learner starts from a digest of the project's conversations since its last run. Each item in the digest carries a history reference and is one of these:

| Item | Holds |
|------|-------|
| Exchange | A message you typed and the answer you replied to |
| Correction | An exchange where you cut the answer off or refused a call |
| Discovery | A failed tool call and a successful call of the same tool later that turn, with short excerpts of both calls and the error |
| Compaction summary | The summary Caudra wrote when it compacted a conversation |

Caudra redacts the digest before the model sees it. You can read the items in time order in the [run transcript](#reviewing-what-it-learned).

The main session already writes memory notes as it works, so the learner looks for what it missed: a correction nobody wrote down, a fix that took several attempts, a preference you repeated.

### The pre-screen

With an active [decision endpoint](/docs/providers/#decision-endpoints), `learning_salience` sends redacted excerpts to the engine to identify routine items before the learner starts.

- An item is routine when its probability of being routine is at or above `thresholds.routing_confidence`.
- An item without a score stays in the digest.
- `/usage` shows the pre-screen's spend under the `decision` purpose.

| Mode | Effect |
|------|--------|
| `enforce`, the default | Caudra leaves routine items out of the digest. When every item is routine, Caudra records the run as `skipped` without calling the learner, and the next run starts after this history |
| `advise` | Caudra keeps every item and only logs what it would have left out |

### The run

The learner is a read-only subagent on the `Learn` model job. It checks each finding against the project's history, memory, and instruction files before reporting it.

- It searches history with `history.search` and `history.read` in [`code`](/docs/code/), looking for the same fact in another session and for later history that contradicts it.
- It reads the project with `file_read`, `file_glob`, `file_grep`, and `file_index`, and looks code up with `source_code_context` and `source_code_refs`, to see where a file or name lives now.
- From a linked git worktree or a subdirectory, it reads the project's main checkout, the one its runs are stored under.
- It has no tool that writes, runs a command, or reaches the web, and no MCP server.
- Whatever your permission mode or rules allow, Caudra refuses its reads of protected files such as `.env` and of anything outside the project, the repository's other checkouts, scratch, and the project's plans and notes.
- Its history access stays in the current project, so a fact from another project can never reach a committed file.
- Caudra keeps the conversation as a [run transcript](#reviewing-what-it-learned), separate from session history. Later runs cannot search it.

When a learner run or [dream](#dreams) runs low on time or exhausts its tool or token allowance, Caudra asks for a final report without tools. A run that times out changes nothing.

## Where it writes

The learner reports its findings, and Caudra checks every item before it writes anything. The model never writes a file.

| Target | File | What goes there |
| --- | --- | --- |
| `project` | The project's instruction file, `AGENTS.md` unless another one is already loaded | Conventions and facts true for anyone working on the project |
| `local` | `AGENTS.local.md` beside it | Facts about your machine or setup in this project |
| `global` | `~/.config/caudra/AGENTS.md` | Your own preferences, in every project. Only sessions in the space `General` write it, and only while `General` sees the memory collection `default` |
| `memory` | [Memory](/docs/memory/) notes | Detail too long or narrow for an always-loaded file |

In a linked git worktree, the project and local files are the worktree's own, which its sessions load.

Where a space allows [file changes only in projects](/docs/spaces/limits/#allow-file-changes-only-in-projects), the learner writes to instruction files only inside a project of the space. It can still write memory notes.

Each memory note names its [collection](/docs/memory/global/): `local`, the project's own memory and the default, or a shared collection the session sees.

- The learner picks the collection whose description and rules fit the note, and keeps facts about this machine in `local`.
- It writes to shared collections only while both `global` and `memory` are on.
- It cannot read a shared collection's notes, so it only adds notes there, and Caudra drops a note whose name the collection already holds.
- It writes nothing to a collection whose folder is missing, or to one that belongs to another [space](/docs/memory/global/#collections-and-spaces).

When at least 3 notes of one run belong together and no collection fits them, the learner can create a shared collection for them. It gives the collection a name, a description, what belongs in it, and optionally what it excludes and whether it is sensitive.

- Caudra drops a new collection that fewer than 3 of the run's notes go to, that lacks a description or `belongs`, or that holds text that looks like a secret.
- A new collection is shown everywhere. When its notes hold only in this project, it targets the folder's [project](/docs/projects/) instead, and Caudra cannot create it in a folder that belongs to no project.
- When Caudra cannot create it, for example because the name is taken or the machine already keeps 32 shared collections, its notes go to `local`. Caudra then drops a note whose name `local` already holds.
- A node that [syncs memory with a hub](/docs/memory/global/#when-a-share-starts-or-stops) asks the hub to create the collection too.

In each instruction file, the learner owns one block between two markers. It never edits text outside them:

```markdown
<!-- caudra:learned -->
## Learned workspace facts

- Run tests with cargo nextest, never cargo test
<!-- /caudra:learned -->
```

Caudra applies these rules:

- A block holds at most 12 bullets. Each is one line of at most 240 bytes.
- Every new or changed bullet and every note cites history references from this project.
- A bullet in the committed project file needs evidence from at least two sessions.
- In a [space](/docs/spaces/), agents read the block of the global `AGENTS.md` only when they see the [`default` collection](/docs/memory/global/#collections-and-spaces). The text you wrote in that file reaches every space.
- Caudra refuses text that looks like a secret or contains a block marker.
- A note is at most 4 KiB.
- A file is created only when the learner has something to write to it.
- Before it writes `AGENTS.local.md`, Caudra adds the file to the `.gitignore` beside it, creating `.gitignore` if there is none, even outside a git repository. It skips this when git already ignores the file. The line stays when you revert a change, and `/learn` does not list it.

Caudra drops an item that breaks a rule, records the reason, and applies the remaining items. Before each write, it compares the file with the copy the learner was shown. If you changed the file meanwhile, Caudra leaves it alone and reads that history again on the next run.

The learner can also report a memory note that later history contradicts, with the references that show it. Caudra records the report with the run and changes nothing. It drops a report about a note that does not exist.

Memory notes the learner writes are journaled with the origin `learner:<run>`, so the [`/memory` inspector](/docs/memory/#the-inspector) shows where they came from.

### Problem records

A problem record is a memory note that shows later sessions which fixes people have tried for a recurring problem:

```text
# Problem: upload_resumes resets its connection
Current recommendation: bind each test server to port 0.
Hypothesis: two tests share port 8080.

## Attempts
- 2026-11-01 · <reference> · retry loop · resets are transient · passes · still fails · CI
- 2026-11-02 · <reference> · longer startup wait · server binds late · prediction not recorded · still fails · CI
```

- Each attempt line has seven fields separated by ` · `: date, history reference, change, rationale, predicted result, observed result, and context.
- When the history never said what an attempt was expected to do, the line says `prediction not recorded`.
- Caudra drops a note that starts with `# Problem` unless the recommendation comes first, then the hypothesis, then at least one complete attempt under `## Attempts`.
- Plain lines under `## Attempts` summarize older attempts, which is how a record stays under the 4 KiB note limit.
- A [dream](#dreams) keeps the same shape when it rewrites a record, and merges two records about one root cause into one that keeps every attempt.

## Dreams

A dream is a learning run that rereads a few existing memory notes beside the history that bears on them, and repairs the notes that no longer hold. It rereads the project's notes and the notes of each [shared collection](/docs/memory/global/) the session sees.

- A dream can move notes into a shared collection even if another project recently reviewed that collection.
- A node leaves a collection it [syncs from a hub](/docs/memory/global/#sync-through-a-hub-experimental) to the hub, which alone dreams over it. The node only moves the project's own notes into it.

### When a dream runs

Caudra checks for notes to review while the session is idle and after a learner run changes memory.

- Press `d` in `/learn` to request a dream without waiting for an idle session or a learner run. Dreams wait while learning is paused. The daily limit is 128 dreams per project.
- Automatic dreams can run back to back while notes remain on the worklist. A due learner run goes first. Starting a turn holds the next dream until the session is idle again.
- If there are no notes to review and the [topic index](/docs/memory/#the-topic-index) needs no update, Caudra skips the model call. A dream you requested then appears as `skipped` in `/learn`.
- If history lookups fail and notes remain unresolved, `/learn` shows `deferred`. Those notes stay on the worklist. Press `d` to try again without waiting for the next automatic dream.

Caudra looks for notes to review for these reasons:

- A learner run, or the `memory_still_true` check, found later history that contradicts it.
- It shares most of its name and words with other notes, which come with it as possible duplicates.
- Something it names is gone: a path, a `make` target, a branch, or a commit it calls unpushed that is now on the main branch.
- It records a status that needs confirmation, such as a commit, a version, or a plan.
- Recall repeatedly named it but no session read it.
- It is new and no dream has reviewed it yet.

Caudra checks branches and commits in the local Git repository without fetching. If a check fails, it looks for the names in tracked files. Outside a repository, Caudra skips those checks and that search.

While a [decision endpoint](/docs/providers/#decision-endpoints) is active, three [decision features](/docs/configuration/#reranking) refine the worklist. `/usage` shows their spend under the `decision` purpose.

| Feature | Default mode | Effect |
|---------|--------------|--------|
| `memory_still_true` | `advise`, which only logs what it finds | Asks whether what you said most recently about each note read since the last dream contradicts it |
| `memory_volatility` | `enforce` | Takes the notes it judges stable off the worklist, and does not ask about a note again until it changes |
| `memory_duplicates` | `advise` | Tells the dreamer how two possible duplicates relate |

### What a dream changes

The `Dream` model job uses the [learner's read-only tools](#the-run) to propose changes. Caudra checks each operation before applying it:

| Operation | Effect |
| --- | --- |
| `revise` | Rewrites a note whole |
| `merge` | Folds several notes into one and retires the others |
| `retire` | Deletes a note that no longer holds or that another note covers |
| `confirm` | Records that the note still holds, without changing it |
| `keywords` | Gives a note [cue words](/docs/memory/#dreams-and-cue-words) |
| `index` | Rewrites the project's [topic index](/docs/memory/#the-topic-index) |
| `move` | Moves a note to another collection, keeping its text and history |
| `create_collection` | Creates a shared collection for at least 3 notes the same dream moves into it |
| `edit_collection` | Rewrites what a collection says it is for, or marks it sensitive |
| `retire_collection` | Deletes a collection the dream's moves left empty |

Each operation needs evidence:

- `retire` and `confirm` cite history references from this project. `revise` cites them too, unless a check of what the note names failed.
- A `revise` or `confirm` may cite a file instead, as `file:<path>` or `file:<path>:<line>`. A `retire` never rests on a file.
- In a git repository the file must be one git tracks. In another folder it must be a file inside the project that the dreamer may read, so never a protected file such as `.env` or a link out of the folder.
- `merge` joins only notes the worklist found as one group of possible duplicates, and none that `memory_duplicates` judged distinct.

Caudra applies each operation whole or not at all, so a merge writes the kept note and deletes the others together or changes nothing.

- If a note changed after the dream read it, even in its file on disk, or you forgot it, Caudra leaves the operation out and counts it as conflicted.
- An operation that fails is counted as failed, and the others still apply.
- A note the dreamer could not settle stays as it is, and `/learn` lists it as `unresolved` among the dropped items.

Some changes wait in `/learn` as `proposed` until you accept or reject them:

- A `revise`, `merge`, or `retire` that changes a note you wrote or edited outside Caudra, or one brought back by undoing a dream.
- A `revise` or `merge` that removes a substantial part of the notes' wording, excluding status lines such as commits or versions.
- A `revise` that cites only files and adds, drops, or rewords what the note says about git, such as a commit called unpushed, a branch, or work called merged. A file shows that something exists, never whether it was committed, pushed, or merged.

Notes Caudra [imported](/docs/memory/#notes-and-the-journal) when it first opened the journal change at once like any other, and `/learn` reverts those changes the same way.

Notes a dream writes or retires are journaled with the origin `dream:<run>`. A retired note is a delete in the journal, so `zoom` still reaches its earlier versions. A dream's spend is recorded under the `learning` purpose.

### Collections

A dream checks that each note it rereads sits in the collection whose description and rules fit it, and keeps facts about this machine in `local`.

- It moves only notes it reread.
- When at least 3 of them belong together and no collection fits them, it can create a shared collection and move them into it in the same run, under the rules the learner follows.
- It can rewrite a collection's description, `belongs`, and `excludes`, and mark it sensitive. It never clears `sensitive` or changes where a collection shows.
- It retires a collection only when its own moves left it empty, and never `default`.

In a regular dream, a move or collection change waits in `/learn` as `proposed` in these cases:

- You edited one of its collections on the [`Memory` page](/docs/memory/global/#the-memory-page) since a dream last reviewed that collection.
- It moves a note from a sensitive collection into one that is not.

A [placement review](/docs/memory/global/#placement-reviews) moves notes automatically when you create a collection or save its rules. Each destination's audience applies.

Reverting a dream moves its notes back and restores its collections:

- A collection the dream created goes once it is empty again.
- An edited one gets its earlier text back and stays sensitive.
- A retired one comes back empty.

## Skill drafts

When the learner or a dream finds a procedure that worked in at least three sessions, such as cutting a release or bringing up a dev database, it can draft a [skill](/docs/skills/) for it. A draft is only a proposal that `/learn` shows as `proposed`, and nothing reaches a skills directory until you accept it.

| Key in `/learn` | On a draft |
|-----------------|------------|
| `a` | Writes the draft to `<name>/SKILL.md` in the project's skills directory: the first of `.caudra/skills`, `.claude/skills`, `.opencode/skills`, and `.agents/skills` that exists, or `.caudra/skills` |
| `x` | Rejects it. Nothing is written, and a later run does not propose a new skill of that name again |
| `u` | Reverts an accepted draft while the file still holds what the draft wrote. It puts back the earlier version, or deletes a new skill |

Caudra drops a draft when:

- It cites fewer than three sessions of this project.
- Its name holds anything but lowercase letters, digits, and dashes.
- It has no one-line description, or is over 8 KiB.
- It looks like it holds a secret.
- It takes the name of a skill that no accepted draft wrote.
- A draft or removal of the same skill already waits for review.

When later history shows a flaw in a skill an accepted draft wrote, a run may propose a corrected version under the same name. `/learn` shows this patch as `~ skill patched`. Accepting it applies only while the file still holds what the patch was made from.

When later history shows such a skill is wrong or obsolete, a run may propose removing it, shown as `- skill removed`:

- Like a draft, a removal cites three sessions, and the run says why in its summary.
- A run never proposes removing a skill that no accepted draft wrote.
- Accepting it deletes the skill only while the file still holds what the last accepted draft or patch wrote.
- Rejecting it deletes nothing, and no run proposes that removal again until the skill changes.
- Reverting an accepted removal with `u` puts the skill back while nothing else took its path.

`U` never reverts a skill draft, patch, or removal.

While a [decision endpoint](/docs/providers/#decision-endpoints) is active, the `skill_candidate` [decision feature](/docs/configuration/#reranking) judges each draft before it is proposed. In `enforce`, the default, Caudra drops a draft judged to hold a fact, a status, or a one-off fix rather than steps to repeat. In `advise`, it only logs the judgement. It does not judge removals, because you accepted the skill as a procedure when you accepted its draft.

## Reviewing what it learned

When a run changes something, the status bar says so briefly, and SDK clients receive a `learning_notice` system message. `/learn` lists the project's runs and what each one changed.

- Runs are listed newest first, one row each. A row shows when the run started, `learn` for a learner run or `dream` for a dream, and the outcome. A dream that changed notes reads `dreamed`, and a run that changed nothing reads `no changes`.
- The header counts the learner runs and dreams of the past day against their daily caps.

The selected run's detail sits beside the list, or under it in a narrow terminal. It shows, in order:

1. The model, the tokens, and how long the run took.
2. The summary.
3. A count line with the items proposed, applied, already written, conflicted because the file changed, and screened out by the pre-screen, a dream's failed operations, the proposals awaiting review, and the dropped items by kind.
4. The run's changes. The selected note change shows as a unified diff. A dream's changes carry the number of their operation, such as `op 2`, because a merge changes several notes at once.
5. Each dropped item with its reason.

| Key | Action |
| --- | --- |
| `↑` / `↓` | Select a run |
| `←` / `→` | Select a change in that run |
| `t` / `Enter` | Open the selected run's transcript |
| `f` | Show all runs, only learner runs, or only dreams |
| `n` | Run the learner now, ignoring the message count and the spacing between runs |
| `d` | Dream now, without waiting for the session to go idle |
| `u` | Revert the selected change, or the whole dream operation it belongs to |
| `U` | Revert every operation of the selected dream run, leaving skills alone |
| `a` / `x` | Accept or reject the selected proposed dream operation, skill draft, or skill removal |
| `p` | Pause or resume learning for this project |

A revert restores a block or note only while it still holds what the run wrote:

- A note the run created is deleted, and a note a dream retired comes back.
- A dream operation reverts whole or not at all, and so does a whole dream run. If a later change touched any note the run changed, `U` reverts nothing.
- Reverting a `confirm` puts back when the note was last found true.
- Notes a revert writes or brings back are journaled with the origin `revert:<run>`.
- Accepting a proposal applies it only while its notes still hold what the dream read.
- Changes to the committed project file also show in git and the [workbench](/docs/workbench/), so you can review them before you commit.

The transcript shows the learner's conversation: the digest it was given, its `history` calls, and its report.

- A run in progress in this session updates live.
- Drag over the transcript to select a passage, and releasing the mouse button copies it. `Esc` goes back to the list.
- Caudra keeps the transcripts of each project's last 20 runs, so finished runs open from any session.
- Transcripts are never indexed for `history.search`.

## Configuration

Learning is on by default. Turn it off, or narrow where it writes, in `caudra.toml`:

```toml
[agent]
continual_learning = false
learning_targets = ["local", "global", "memory"]
```

A project's `.caudra/caudra.toml` can turn learning off for that project or narrow its targets. It cannot turn learning on. See [Configuration](/docs/configuration/) for every key.

| Model job | Follows until you bind it in `/model` |
|-----------|---------------------------------------|
| `Learn`, for the learner | Your chat model |
| `Dream`, for dreams | `Learn` |

The spend of both is recorded under the `learning` purpose in `/usage`. See [Model jobs](/docs/providers/#model-jobs).
