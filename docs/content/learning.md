---
title: "Continual learning"
description: "How Caudra learns from your conversations in the background, where it writes what it learned, and how to review, revert, or turn it off."
---

Caudra's background learner reviews your corrections, interrupted answers, refused calls, and repeated preferences. It records lasting information in your instruction files and the project's [memory](/docs/memory/) for later sessions to use.

The learner never takes a turn of your conversation, and nothing it reads or writes enters the context of the session it runs beside. Running sessions see an instruction file change as the usual [instructions changed](/docs/context/#instruction-files) notice, and a new note as a memory update.

## When it runs

Each interactive session (the TUI, the SDK and ACP) runs a learner for its project. It runs when all of these conditions hold:

- At least 10 messages you typed have arrived since the last run, across every session in the project. Messages from hooks, autopilot, and other sessions do not count.
- At least 2 hours have passed since the last run. When the last run had more history than it could read, the next one can start after 10 minutes.
- The session has been idle for a minute, so the learner does not compete with a turn for rate limits.

While a project has no [memory notes](/docs/memory/), its first 2 runs of the day need only 3 typed messages and 10 minutes since the last run. The notes from these runs are available to later sessions.

The learner runs at most 8 times a day in a project, not counting `skipped` runs. [Dreams](#dreams) do not count toward these 8. A lease in the state database keeps two Caudra processes from learning the same project at once. `--print` runs and ephemeral sessions never learn.

The first run in a project reads the last 7 days. Each later run reads from where the last one stopped.

Learning works in any folder, including one of notes, documents or research that is not a git repository. The checks that read git apply only in a repository.

## What it reads

The learner starts from a digest of the project's conversations since its last run. Each item in the digest carries a history reference and is one of these:

- An exchange: a message you typed and the answer you replied to.
- A correction: an exchange where you cut the answer off or refused a call.
- A discovery: a tool call that failed and a later call of the same tool in that turn that worked, with short excerpts of both calls and the error. A turn contributes at most 3.
- The summary Caudra wrote when it compacted a conversation.

Caudra redacts the digest before the model sees it. The digest holds at most 48 KiB. When the history is longer, the oldest items fill the first half, and corrections, then discoveries, then plain exchanges fill the rest. After the [pre-screen](#the-pre-screen), the items it scored highest go first instead. The items stay in time order, and the next run starts from the oldest item left out.

The main session already writes memory notes as it works, so the learner looks for what it missed: a correction nobody wrote down, a fix that took several attempts, a preference you repeated.

### The pre-screen

While a [decision endpoint](/docs/providers/#decision-endpoints) is active, the `learning_salience` decision feature scores the first 128 items of each run before the learner starts, from routine to worth keeping. It sends redacted excerpts of each item. An item is routine when its probability of being routine is at or above `thresholds.routing_confidence`. The pre-screen stops after 3 minutes, or once 3 items in a row get no answer. An item without a score stays in the digest.

In `enforce`, the default, Caudra leaves routine items out of the digest. When every item is routine, Caudra records the run as `skipped` without calling the learner, and the next run starts after this history. In `advise`, Caudra keeps every item and only logs what it would have left out. `/usage` shows the pre-screen's spend under the `decision` purpose.

### The run

The learner is a read-only subagent on the **Learn** model job. It checks each candidate against the project's history with `history.search` and `history.read` in [`code`](/docs/code/), looking for the same fact in another session and for later history that contradicts it. It also checks what memory and the instruction files already say. To see where a file or name lives now, it reads the project with `file_read`, `file_glob`, `file_grep` and `file_index`, and looks code up with `source_code_context` and `source_code_refs`. From a linked git worktree or a subdirectory, it reads the project's main checkout, the one its runs are stored under. It has no tool that writes, runs a command or reaches the web, and no MCP server. Whatever your permission mode or rules allow, Caudra refuses its reads of protected files such as `.env` and of anything outside the project, the repository's other checkouts, scratch, and the project's plans and notes. Caudra holds its history access to the current project, so a fact from another project can never reach a committed file. Caudra keeps the learner's own conversation in memory only, and later runs never read it.

A learner run can make 80 tool calls. Reads of project files and code count separately, up to 30 per run. The run has a budget of 300,000 tokens and 20 minutes. Caudra refuses a call past either call allowance. When the calls or tokens run out, after the fourth refused call, or after 17 minutes, the learner gets one last turn of up to 3 minutes, without tools, to report what it found. The report names the last digest item the learner finished reviewing, and the next run starts after that item. If the report names none, the next run starts after the items in the first half of the digest. A run still going after 20 minutes stops and changes nothing.

## Where it writes

The learner reports its findings, and Caudra checks every item before it writes anything. The model never writes a file.

| Target | File | What goes there |
| --- | --- | --- |
| `project` | The project's instruction file, `AGENTS.md` unless another one is already loaded | Conventions and facts true for anyone working on the project |
| `local` | `AGENTS.local.md` beside it | Facts about your machine or setup in this project |
| `global` | `~/.config/caudra/AGENTS.md` | Your own preferences, in every project |
| `memory` | [Memory](/docs/memory/) notes | Detail too long or narrow for an always-loaded file |

Each memory note names its [collection](/docs/memory/global/): `local`, the project's own memory and the default, or a shared collection the session sees. The learner picks the collection whose description and rules fit the note, and keeps facts about this machine in `local`. It writes to shared collections only while both `global` and `memory` are on. It cannot read a shared collection's notes, so it only adds notes there, and Caudra drops a note whose name the collection already holds. It writes nothing to a collection whose folder is missing.

When at least 3 notes of one run belong together and no collection fits them, the learner can create a shared collection for them. It gives the collection a name, a description, what belongs in it, and optionally what it excludes and whether it is sensitive. Caudra drops a new collection that fewer than 3 of the run's notes go to, that lacks a description or `belongs`, or that holds text that looks like a secret. A new collection is shown everywhere. When its notes hold only in this project, it targets the folder's [project](/docs/projects/) instead, and Caudra cannot create it in a folder that belongs to no project. When Caudra cannot create it, for example because the name is taken or the machine already keeps 32 shared collections, its notes go to `local`, and Caudra drops a note whose name `local` already holds. On a node that [syncs memory with a hub](/docs/memory/global/#sync-through-a-hub-experimental), the hub creates the collection too.

In a linked git worktree, the project and local files are the worktree's own, which its sessions load.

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
- Caudra refuses text that looks like a secret or contains a block marker.
- A note is at most 4 KiB.
- A file is created only when the learner has something to write to it.
- Before it writes `AGENTS.local.md`, Caudra adds the file to the `.gitignore` beside it, creating `.gitignore` if there is none, even outside a git repository. It skips this when git already ignores the file. The line stays when you revert a change, and `/learn` does not list it.

The learner can also report a memory note that later history contradicts, with the references that show it. Caudra records the report with the run and changes nothing. It drops a report about a note that does not exist.

Caudra drops an item that breaks a rule, records the reason, and applies the remaining items. Before each write, it compares the file with the copy the learner was shown. If you changed the file meanwhile, Caudra leaves it alone and reads that history again on the next run.

Memory notes the learner writes are journaled with the origin `learner:<run>`, so the [`/memory` inspector](/docs/memory/#the-inspector) shows where they came from.

### Problem records

When the history shows a problem coming back after fixes that did not hold, the learner keeps it as one memory note, a problem record, so the next session starts from what was already tried:

```text
# Problem: upload_resumes resets its connection
Current recommendation: bind each test server to port 0.
Hypothesis: two tests share port 8080.

## Attempts
- 2026-11-01 · <reference> · retry loop · resets are transient · passes · still fails · CI
- 2026-11-02 · <reference> · longer startup wait · server binds late · prediction not recorded · still fails · CI
```

Each attempt line has seven fields separated by ` · `: date, history reference, change, rationale, predicted result, observed result, and context. When the history never said what an attempt was expected to do, the line says `prediction not recorded`. Caudra drops a note that starts with `# Problem` unless the recommendation comes first, then the hypothesis, then at least one complete attempt under `## Attempts`. Plain lines under `## Attempts` summarize older attempts, which is how a record stays under the 4 KiB note limit. A [dream](#dreams) keeps the same shape when it rewrites a record, and merges two records about one root cause into one that keeps every attempt.

## Dreams

A dream is a learning run that rereads a few existing memory notes beside the history that bears on them, and repairs the notes that no longer hold. It rereads the project's notes and the notes of each [shared collection](/docs/memory/global/) the session sees, at most once a day per collection across all projects. Notes can still move into a collection that another dream took in the last day. A node leaves a collection it [syncs from a hub](/docs/memory/global/#sync-through-a-hub-experimental) to the hub, which alone dreams over it, and only moves the project's own notes into it.

### When a dream runs

Caudra looks for a dream after a learner run that changed memory, and otherwise at most every 2 hours while a session runs a learner. Both checks wait until the session has been idle for a minute. Press `d` in `/learn` to start a dream at once, without a learner run first. Dreams wait while learning is paused.

Caudra first builds a worklist without a model. A note goes on it when one of these is true:

- A learner run, or the `memory_still_true` check below, found later history that contradicts it.
- It shares most of its name and words with other notes, which come with it as possible duplicates.
- Something it names is gone: a path, a `make` target, a branch, or a commit it calls unpushed that is now on the main branch.
- It records a status that goes stale, such as a commit, a version or a plan, and nobody confirmed it for 30 days.
- Recall named it at least 5 times and nothing ever read it.
- It is new and no dream has reread it yet. The 2 older notes nearest it come with it.

A dream rereads at most 6 notes and skips notes another dream is working on. Contradicted notes come first, and the other reasons take turns. A new note that a dream had no room for stays on the worklist until a dream rereads it. A contradicted one stays until a dream rereads it or the note changes, for up to 30 days. A note a dream reread rests for 2 weeks unless it changes or is contradicted. The checks of what a note names read the local git repository and never fetch. When one fails, Caudra also searches the files git tracks for the code names the note gives, such as `report_session_growth`, and tells the dreamer where each is defined now, where it appears, or that it appears nowhere. In a folder that is not a git repository, Caudra skips the branch and commit checks and this search. When the worklist is empty, no dream runs and no model is called, unless the [topic index](/docs/memory/#the-topic-index) needs writing. A dream you start with `d` on an empty worklist calls no model either, and `/learn` lists it as `skipped`. A dream for the index alone runs at most once a day.

When a dream leaves notes on the worklist, the next one starts right away, until the worklist is empty. A due learner run goes first, and a turn you start holds the next dream until the session has been idle for a minute. Dreams stop following each other when one fails, rereads no note or cannot record which notes it reread, and after 128 dreams in a day. Caudra then looks again 2 hours later, or sooner after a learner run that changed memory. A dream whose history lookups failed on Caudra's side, for example on a locked database or a result that could not be screened, ends as `deferred`. The notes it left unresolved stay on the worklist, and no dream starts for 15 minutes unless you start one with `d`.

While a [decision endpoint](/docs/providers/#decision-endpoints) is active, three [decision features](/docs/configuration/#reranking) refine the worklist. `memory_still_true` asks whether what you said most recently about each note read since the last dream contradicts it. `memory_volatility` takes off the worklist the notes it judges stable, and does not ask about a note again until it changes. By default `memory_still_true` is in `advise`, so it only logs what it finds, and `memory_volatility` is in `enforce`. `memory_duplicates` tells the dreamer how two possible duplicates relate. `/usage` shows this spend under the `decision` purpose.

### What a dream changes

The dreamer runs on the **Dream** model job. It reports at most 12 operations, and Caudra checks each one before it applies it:

| Operation | Effect |
| --- | --- |
| `revise` | Rewrites a note whole |
| `merge` | Folds several notes into one and retires the others |
| `retire` | Deletes a note that no longer holds or that another note covers |
| `confirm` | Records that the note still holds, without changing it |
| `keywords` | Gives a note up to 8 [cue words](/docs/memory/#dreams-and-cue-words) |
| `index` | Rewrites the project's [topic index](/docs/memory/#the-topic-index) |
| `move` | Moves a note to another collection, keeping its text and history |
| `create_collection` | Creates a shared collection for at least 3 notes the same dream moves into it |
| `edit_collection` | Rewrites what a collection says it is for, or marks it sensitive |
| `retire_collection` | Deletes a collection the dream's moves left empty |

`retire` and `confirm` cite history references from this project. `revise` cites them too, unless a check of what the note names failed. A `revise` or `confirm` may cite a file instead, as `file:<path>` or `file:<path>:<line>`, but a `retire` never rests on a file. In a git repository the file must be one git tracks. In another folder it must be a file inside the project that the dreamer may read, so never a protected file such as `.env` or a link out of the folder. `merge` joins only notes the worklist found as one group of possible duplicates, and none that `memory_duplicates` judged distinct. Caudra applies each operation whole, as one journal step, so a merge writes the kept note and deletes the others together or changes nothing. If a note changed after the dream read it, even in its file on disk, or you forgot it, Caudra leaves the operation out and counts it as conflicted. An operation that fails is counted as failed, and the others still apply. A note the dreamer could not settle stays as it is, and `/learn` lists it as `unresolved` among the dropped items. If the dreamer leaves a new or volatile note unresolved before any history lookup answered, Caudra sends it back once to look the note up, then takes its next report.

A `revise`, `merge` or `retire` that changes a note you wrote or edited outside Caudra, or one brought back by undoing a dream, is only proposed. `/learn` shows it as `proposed` until you accept or reject it. So is a `revise` or `merge` that drops at least 12 of the distinct words its notes held, and more than a quarter of them. Lines that record a status, such as a commit or a version, do not count. A `revise` that cites only files is proposed too when it adds, drops or rewords what the note says about git, such as a commit called unpushed, a branch, or work called merged. A file shows that something exists, never whether it was committed, pushed or merged. Notes Caudra [imported](/docs/memory/) when it first opened the journal change at once like any other, and `/learn` reverts those changes the same way.

Notes a dream writes or retires are journaled with the origin `dream:<run>`. A retired note is a delete in the journal, so `zoom` still reaches its earlier versions.

The dreamer has the learner's read-only tools. A dream may make 18 calls, counting each `code` snippet and each `history` call inside one, and 20 reads of project files and code, and use 150,000 tokens. It has the same 20-minute limit as a learner run, and its spend is recorded under the `learning` purpose.

### Collections

A dream checks that each note it rereads sits in the collection whose description and rules fit it, and keeps facts about this machine in `local`. It moves only notes it reread. When at least 3 of them belong together and no collection fits them, it can create a shared collection and move them into it in the same run, under the rules the learner follows. A dream can rewrite a collection's description, `belongs` and `excludes`, and mark it sensitive. It never clears `sensitive` or changes where a collection shows. It retires a collection only when its own moves left it empty, and never `default`.

In a regular dream, a move or collection change waits in `/learn` as `proposed` when you edited one of its collections on the [Memory page](/docs/memory/global/#the-memory-page) since a dream last took that collection. So does a move from a sensitive collection into one that is not. A placement review, which the Memory page starts after you create a collection or save its rules, moves notes automatically within the audience configured for each destination.

Reverting a dream moves its notes back and restores its collections: a collection the dream created goes once it is empty again, an edited one gets its earlier text back and stays sensitive, and a retired one comes back empty.

## Skill drafts

When the learner or a dream finds a procedure that worked in at least three sessions, such as cutting a release or bringing up a dev database, it can draft a [skill](/docs/skills/) for it. A draft is only a proposal. `/learn` shows it as `proposed`, and nothing reaches a skills directory until you accept it with `a`. Accepting writes the draft to `<name>/SKILL.md` in the project's skills directory: the first of `.caudra/skills`, `.claude/skills`, `.opencode/skills` and `.agents/skills` that exists, or `.caudra/skills`. Rejecting it with `x` writes nothing, and a later run does not propose a new skill of that name again.

Caudra drops a draft when:

- It cites fewer than three sessions of this project.
- Its name holds anything but lowercase letters, digits and dashes.
- It has no one-line description, or is over 8 KiB.
- It looks like it holds a secret.
- It takes the name of a skill that no accepted draft wrote.
- A draft or removal of the same skill already waits for review.

When later history shows a flaw in a skill an accepted draft wrote, a run may propose a corrected version under the same name. `/learn` shows this patch as `~ skill patched`. Accepting it applies only while the file still holds what the patch was made from. Reverting an accepted draft with `u` puts back the earlier version, or deletes a new skill, while the file still holds what the draft wrote.

When later history shows such a skill is wrong or obsolete, a run may propose removing it. Like a draft, a removal cites three sessions, and the run says why in its summary. A run never proposes removing a skill that no accepted draft wrote. `/learn` shows the removal as `- skill removed`. Accepting it deletes the skill only while the file still holds what the last accepted draft or patch wrote. Rejecting it deletes nothing, and no run proposes that removal again until the skill changes. Reverting an accepted removal with `u` puts the skill back while nothing else took its path.

`U` never reverts a skill draft, patch or removal.

While a [decision endpoint](/docs/providers/#decision-endpoints) is active, the `skill_candidate` [decision feature](/docs/configuration/#reranking) judges each draft before it is proposed. In `enforce`, the default, Caudra drops a draft judged to hold a fact, a status or a one-off fix rather than steps to repeat. In `advise`, it only logs the judgement. It does not judge removals, because you accepted the skill as a procedure when you accepted its draft.

## Reviewing what it learned

When a run changes something, the status bar says so briefly. SDK clients receive a `learning_notice` system message.

`/learn` lists the project's runs, newest first, one row each. A row shows when the run started, `learn` for a learner run or `dream` for a dream, and the outcome. A dream that changed notes reads `dreamed`, and a run that changed nothing reads `no changes`. The header counts the learner runs and dreams of the past day against their daily caps.

The selected run's detail sits beside the list, or under it in a narrow terminal. It shows the model, the tokens and how long the run took, then the summary. A count line follows with the items proposed, applied, already written, conflicted because the file changed, and screened out by the pre-screen, a dream's failed operations, the proposals awaiting review, and the dropped items by kind. The run's changes come next, then each dropped item with its reason.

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
| `a` / `x` | Accept or reject the selected proposed dream operation, skill draft or skill removal |
| `p` | Pause or resume learning for this project |

The selected note change shows as a unified diff. A dream's changes carry the number of their operation, such as `op 2`, because a merge changes several notes at once.

A revert restores a block or note only while it still holds what the run wrote. A note the run created is deleted, and a note a dream retired comes back. A dream operation reverts whole, as one journal step, or not at all, and so does a whole dream run: if a later change touched any note the run changed, `U` reverts nothing. Reverting a `confirm` puts back when the note was last found true. Notes a revert writes or brings back are journaled with the origin `revert:<run>`. Accepting a proposal applies it only while its notes still hold what the dream read. Changes to the committed project file also show in git and the [workbench](/docs/workbench/), so you can review them before you commit.

The transcript shows the learner's conversation: the digest it was given, its `history` calls, and its report. A run in progress in this session updates live. Drag over the transcript to select a passage, and releasing the mouse button copies it. `Esc` goes back to the list. Caudra keeps the transcripts of each project's last 20 runs, compressed, so finished runs open from any session. Transcripts are never indexed for `history.search`.

## Configuration

Learning is on by default. Turn it off, or narrow where it writes, in `caudra.toml`:

```toml
[agent]
continual_learning = false
learning_targets = ["local", "global", "memory"]
```

A project's `.caudra/caudra.toml` can turn learning off for that project or narrow its targets. It cannot turn learning on. See [Configuration](/docs/configuration/) for every key.

The learner runs on the **Learn** model job, which follows your chat model until you bind it to another in `/model`. Dreams run on the **Dream** job, which follows Learn until you bind it. Their spend is recorded under the `learning` purpose in `/usage`. See [Model jobs](/docs/providers/#model-jobs).
