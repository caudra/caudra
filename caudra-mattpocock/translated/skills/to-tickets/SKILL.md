---
name: to-tickets
description: Break a plan, spec, or the current conversation into a set of tracer-bullet tickets, each declaring its blocking edges, published to the configured tracker (edges as text in one file per ticket locally, or native blocking links on a real tracker).
disable-model-invocation: true
---

# To Tickets

Break a plan, spec, or conversation into a set of **tickets**: tracer-bullet vertical slices, each declaring the tickets that **block** it.

[the issue tracker](../../caudra/issue-tracker.md) page says where to publish, and how in Plan mode.

## Process

### 1. Gather context

Work from whatever is already in the conversation context. If the user passes a reference (a spec path, an issue number or URL) as an argument, fetch it and read its full body and comments.

If necessary decisions are missing, use targeted history recovery in `code`: read `help("history")` first, then `await history.search(query, { scope: "session" })` (or `scope: "project"` for related sessions), and `await history.read(hit.ref, { around: 2 })` for relevant returned hits. Read current source artifacts too: history is not current file or tracker truth.

### 2. Explore the codebase (optional)

If you have not already explored the codebase, do so to understand the current state of the code. Ticket titles and descriptions should use the project's domain glossary vocabulary, and respect ADRs in the area you're touching. When available, use `source_code_context` to locate the code the work touches and `source_code_refs` to size a change's blast radius from its callers; otherwise use `file_glob`, `file_grep`, and `file_read`. Graph counts are lower bounds, not proof that no other caller exists.

Look for opportunities to prefactor the code to make the implementation easier. "Make the change easy, then make the easy change."

### 3. Draft vertical slices

Break the work into **tracer bullet** tickets.

<vertical-slice-rules>

- Each slice cuts a narrow but COMPLETE path through every layer (schema, API, UI, tests): vertical, NOT a horizontal slice of one layer
- A completed slice is demoable or verifiable on its own
- Each slice is sized to fit in a single fresh context window
- Any prefactoring tickets should come first

</vertical-slice-rules>

Give each ticket its **blocking edges**: the other tickets that must complete before it can start. A ticket with no blockers can start immediately.

**Wide refactors are the exception to vertical slicing.** A **wide refactor** is one mechanical change (rename a column, retype a shared symbol) whose **blast radius** fans across the whole codebase, so a single edit breaks thousands of call sites at once and no vertical slice can land green. Don't force it into a tracer bullet; sequence it as **expand–contract**. First expand: add the new form beside the old so nothing breaks. Then migrate the call sites over in batches sized by blast radius (per package, per directory), each batch its own ticket blocked by the expand, keeping CI green batch to batch because the old form still exists. Finally contract: delete the old form once no caller remains, in a ticket blocked by every migrate batch. When even the batches can't stay green alone, keep the sequence but let them share an integration branch that all block a final integrate-and-verify ticket; green is promised only there.

### 4. Quiz the user

Present the proposed breakdown as a numbered list. For each ticket, show:

- **Title**: short descriptive name
- **Blocked by**: which other tickets (if any) must complete first
- **What it delivers**: the end-to-end behaviour this ticket makes work

Ask the user using `question` when available with an answer channel; otherwise present these questions in plain text. Deferred, skipped, dismissed, or unanswered questions remain unresolved and do not authorize dependent work or publication.

- Does the granularity feel right? (too coarse / too fine)
- Are the blocking edges correct: does each ticket only depend on tickets that genuinely gate it?
- Should any tickets be merged or split further?

Iterate until the user approves the breakdown.

### 5. Publish the tickets to the configured tracker

Publish the approved tickets using the tracker page's authorization and transport rules. In Plan mode, the main agent reads the session plan and merges ticket drafts while preserving unrelated sections; a task returns drafts instead. Before authorized Build-mode publication, reread the latest approved draft and existing destination to avoid stale or duplicate tickets. **How** depends on the project's tracker; the tickets are the same either way, only the shape of the blocking edges changes:

- **Local files** → write one file per ticket under `.scratch/<feature-slug>/issues/<NN>-<slug>.md`, numbered from `01` in dependency order (blockers first). Each file's "Blocked by" lists the numbers/titles it depends on. Use the per-ticket file template below: one ticket per file, never a single combined file.
- **The board** → create one card per ticket in dependency order (blockers first), with the issue template below as its description and the blockers' card ids in "Blocked by".
- **A real issue tracker (GitHub, GitLab, Jira, Linear, …)** → publish one issue per ticket in dependency order (blockers first) so each ticket's blocking edges can reference real identifiers. Use native blocking and parent/child relationships where the available transport supports them and they are authorized; otherwise name blockers in "Blocked by" and reference the source issue in the child's body. Apply the project's label for agent-ready work if it names one; the tickets are agent-grabbable by construction.

Explain the implementation **frontier**: any ticket whose blockers are all done. For a purely linear chain that means top to bottom. Publishing tickets is not permission to implement them, commit, or push.

Leave the parent issue's content and state unchanged; attach child relationships only when supported and authorized. Report created ticket IDs/paths and verified blocking edges, separating drafts and failed or pending publications from completed ones. On a partial failure, reconcile existing tickets before retrying.

<local-ticket-template>

# <NN>: <Ticket title>

**What to build:** the end-to-end behaviour this ticket makes work, from the user's perspective, not a layer-by-layer implementation list.

**Blocked by:** the numbers/titles of the tickets that gate this one, or "None (can start immediately)".

**Status:** ready-for-agent

- [ ] Acceptance criterion 1
- [ ] Acceptance criterion 2

</local-ticket-template>

<issue-template>

## Parent (optional)

The parent issue's title followed by its reference on the tracker.

## What to build

The end-to-end behaviour this ticket makes work, from the user's perspective, not layer-by-layer implementation.

## Acceptance criteria

- [ ] Criterion 1
- [ ] Criterion 2

## Blocked by

- A reference to each blocking ticket, or "None (can start immediately)". Omit this section when blockers were set as native edges.

</issue-template>

In either form, avoid specific file paths or code snippets: they go stale fast. Exception: if a prototype produced a snippet that encodes a decision more precisely than prose can (state machine, reducer, schema, type shape), inline it and note briefly that it came from a prototype. Trim to the decision-rich parts, not a working demo, just the important bits.
