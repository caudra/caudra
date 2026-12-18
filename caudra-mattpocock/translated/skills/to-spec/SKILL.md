---
name: to-spec
description: "Turn the current conversation into a spec and publish it to the project issue tracker: no interview, just synthesis of what you've already discussed."
disable-model-invocation: true
---

This skill takes the current conversation context, the relevant current session plan where available, and codebase understanding and produces a spec. Do NOT interview the user; just synthesize what you already know. Read the current plan with `plan` before using it; recovered history is not its current contents.

[the issue tracker](../../caudra/issue-tracker.md) page says where to publish, and how in Plan mode.

## Process

1. Explore the repo to understand the current state of the codebase, if you haven't already. Use the project's domain glossary vocabulary throughout the spec, and respect any ADRs in the area you're touching. If prior decisions are missing from context, recover them with targeted history queries in `code`: read `help("history")`, use `await history.search(query, { scope: "session" })` (or `scope: "project"` for related sessions), then `await history.read(hit.ref, { around: 2 })` on relevant returned hits. Verify current behavior against files; history is not current file truth. Mark unresolved assumptions rather than inventing decisions.

2. Sketch out the seams at which you're going to test the feature. Existing seams should be preferred to new ones. Use the highest seam possible. If new seams are needed, propose them at the highest point you can. The fewer seams across the codebase, the better - the ideal number is one. When available, use `source_code_context` to locate the behaviour and `source_code_refs` to see the callers and existing tests at a candidate seam; otherwise use `file_glob`, `file_grep`, and `file_read`. Graph counts are lower bounds, not proof that no other caller or test exists.

Check with the user that these seams match their expectations, using `question` when available with an answer channel; otherwise present the question in plain text. Deferred, skipped, dismissed, or unanswered questions remain unresolved and do not authorize dependent work or publication.

3. Write the spec using the template below, then follow the tracker page's draft and publication gates. In Plan mode, the main agent reads the session plan and merges the draft without replacing unrelated sections; a task returns its draft instead. Before authorized Build-mode publication, reread the latest draft and destination. Apply the project's label for agent-ready work if it names one - no need for additional triage. Report a saved draft separately from a successfully published spec, with its path or confirmed issue identifier. Publication does not authorize implementation, commits, or pushes.

The tracker copy is Markdown, and a simple diagram in it is a Mermaid block. When the user asks for the spec as an RFC or proposal to circulate or print, load the `typst` skill and typeset the same sections. When they want an editable architecture diagram beside it, draw it with the `drawing` module of `code` after reading `help("drawing")`. Either one is a file written in Build mode.

<spec-template>

## Problem Statement

The problem that the user is facing, from the user's perspective.

## Solution

The solution to the problem, from the user's perspective.

## User Stories

A LONG, numbered list of user stories. Each user story should be in the format of:

1. As an <actor>, I want a <feature>, so that <benefit>

<user-story-example>
1. As a mobile bank customer, I want to see balance on my accounts, so that I can make better informed decisions about my spending
</user-story-example>

This list of user stories should be extremely extensive and cover all aspects of the feature.

## Implementation Decisions

A list of implementation decisions that were made. This can include:

- The modules that will be built/modified
- The interfaces of those modules that will be modified
- Technical clarifications from the developer
- Architectural decisions
- Schema changes
- API contracts
- Specific interactions

Do NOT include specific file paths or code snippets. They may end up being outdated very quickly.

Exception: if a prototype produced a snippet that encodes a decision more precisely than prose can (state machine, reducer, schema, type shape), inline it within the relevant decision and note briefly that it came from a prototype. Trim to the decision-rich parts, not a working demo, just the important bits.

## Testing Decisions

A list of testing decisions that were made. Include:

- A description of what makes a good test (only test external behavior, not implementation details)
- Which modules will be tested
- Prior art for the tests (i.e. similar types of tests in the codebase)

## Out of Scope

A description of the things that are out of scope for this spec.

## Further Notes

Any further notes about the feature.

</spec-template>
