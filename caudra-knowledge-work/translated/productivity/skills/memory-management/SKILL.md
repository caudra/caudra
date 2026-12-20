---
name: memory-management
description: Two-tier memory system that gives the agent workplace context. Decodes shorthand, acronyms, nicknames, and internal language so the agent understands requests like a colleague would. Uses short `memory` notes for working memory and detailed notes for the full knowledge base.
user-invocable: false
---

<!-- Modified by Caudra to adapt it to Caudra's tools, paths, and features. -->

# Memory Management

Memory helps you understand the user's workplace language.

## The Goal

Transform shorthand into understanding:

```
User: "ask todd to do the PSR for oracle"
              ↓ Agent decodes
"Ask Todd Martinez (Finance lead) to prepare the Pipeline Status Report
 for the Oracle Systems deal ($2.3M, closing Q2)"
```

Without memory, that request is meaningless. With memory, you know:
- **todd** → Todd Martinez, Finance lead, prefers Slack
- **PSR** → Pipeline Status Report (weekly sales doc)
- **oracle** → Oracle Systems deal, not the company

## Architecture

Use the `memory` tool for both tiers. The memory view shows one-line summaries each session. Use `read` when a summary leaves out a detail.

```
people.md, glossary.md, projects.md, preferences.md  ← Hot cache
people/todd-martinez.md                              ← Complete profile
terms/psr.md                                         ← Term and context
projects/phoenix.md                                  ← Project details
context/company.md                                   ← Company, teams, tools
```

**Short notes (Hot Cache):**
- Top ~30 people you interact with most
- ~30 most common acronyms/terms
- Active projects (5-15)
- Your preferences
- **Goal: Cover 90% of daily decoding needs**

**Detailed notes (Full Glossary):**
- Complete decoder ring - everyone, every term
- Search these when a term isn't in the hot cache
- Can grow indefinitely

**People, project, and context notes:**
- Rich detail when needed for execution
- Full profiles, history, context

## Lookup Flow

```
User: "ask todd about the PSR for phoenix"

1. Check the hot-cache notes (`view`, then `read`)
   → Todd? ✓ Todd Martinez, Finance
   → PSR? ✓ Pipeline Status Report
   → Phoenix? ✓ DB migration project

2. If not found → use `search` for the name or term, then `read` the matching note
   → Detailed notes include aliases and context

3. If still not found → ask user
   → "What does X mean? I'll remember it."
```

This tiered approach keeps the hot cache lean (~100 lines) while leaving room for detailed notes.

## Note Locations

- **Working and deep memory:** Use the `local` collection for this project on this machine. Check the collection descriptions in the memory view. A shared collection can reach other projects and machines. Use its exact `collection` name only with the user's approval for that audience.

## Working Memory Format

Keep these sections in a few short notes. Use tables for compactness. Target ~50-80 lines total.

```markdown
# Memory

## Me
[Name], [Role] on [Team]. [One sentence about what I do.]

## People
| Who | Role |
|-----|------|
| **Todd** | Todd Martinez, Finance lead |
| **Sarah** | Sarah Chen, Engineering (Platform) |
| **Greg** | Greg Wilson, Sales |
→ Profiles: people/{name}.md

## Terms
| Term | Meaning |
|------|---------|
| PSR | Pipeline Status Report |
| P0 | Drop everything priority |
| standup | Daily 9am sync |
→ Details: terms/{term}.md

## Projects
| Name | What |
|------|------|
| **Phoenix** | DB migration, Q2 launch |
| **Horizon** | Mobile app redesign |
→ Details: projects/{name}.md

## Preferences
- 25-min meetings with buffers
- Async-first, Slack over email
- No meetings Friday afternoons
```

## Deep Memory Format

**Term notes** - Keep one detailed note per term, such as `terms/psr.md`:
```markdown
# PSR
Pipeline Status Report. Weekly sales doc.
```

Capture acronyms (OKR = Objectives & Key Results), internal terms (standup = daily 9am sync in #engineering), nicknames (T = Todd Martinez) and codenames (the migration = Phoenix). Put aliases in the corresponding person or project note so a search finds them.

**people/{name}.md:**
```markdown
# Todd Martinez

**Also known as:** Todd, T
**Role:** Finance Lead
**Team:** Finance
**Reports to:** CFO (Michael Chen)

## Communication
- Prefers Slack DM
- Quick responses, very direct
- Best time: mornings

## Context
- Handles all PSRs and financial reporting
- Key contact for deal approvals over $500k
- Works closely with Sales on forecasting

## Notes
- Cubs fan, likes talking baseball
```

**projects/{name}.md:**
```markdown
# Project Phoenix

**Codename:** Phoenix
**Also called:** "the migration"
**Status:** Active, launching Q2

## What It Is
Database migration from legacy Oracle to PostgreSQL.

## Key People
- Sarah - tech lead
- Todd - budget owner
- Greg - stakeholder (sales impact)

## Context
$1.2M budget, 6-month timeline. Critical path for Horizon project.
```

**context/company.md:**
```markdown
# Company Context

## Tools & Systems
| Tool | Used for | Internal name |
|------|----------|---------------|
| Slack | Communication | - |
| Asana | Engineering tasks | - |
| Salesforce | CRM | "SF" or "the CRM" |
| Notion | Docs/wiki | - |

## Teams
| Team | What they do | Key people |
|------|--------------|------------|
| Platform | Infrastructure | Sarah (lead) |
| Finance | Money stuff | Todd (lead) |
| Sales | Revenue | Greg |

## Processes
| Process | What it means |
|---------|---------------|
| Weekly sync | Monday 10am all-hands |
| Ship review | Thursday deploy approval |
```

## How to Interact

### Decoding User Input (Tiered Lookup)

**Always** decode shorthand before acting on requests:

```
1. view → Check the hot-cache note summaries first; they cover 90% of cases
2. search → Find a note by term, name, or alias
3. read → Open the note for detail when needed
4. Ask user                  → Unknown term? Learn it.
```

Example:
```
User: "ask todd to do the PSR for oracle"

Hot-cache lookup:
  "todd" → Todd Martinez, Finance ✓
  "PSR" → Pipeline Status Report ✓
  "oracle" → (not in hot cache)

Detailed note lookup (`search`, then `read`):
  "oracle" → Oracle Systems deal ($2.3M) ✓

Now you can act with full context.
```

### Adding Memory

When the user asks you to remember a fact, use `memory` with `write`. For a definition offered in passing, ask before saving it. Read an existing note before updating it and keep its other facts. In Plan mode, the main agent puts proposed changes in the session plan and waits for Build mode to save them. A delegated task returns the draft.

1. **Glossary items** (acronyms, terms, shorthand):
   - Create or update `terms/{term}.md`
   - If frequently used, add to `glossary.md`

2. **People:**
   - Create/update people/{name}.md
   - Add to `people.md` if important
   - **Capture nicknames** - critical for decoding

3. **Projects:**
   - Create/update projects/{name}.md
   - Add to `projects.md` if current
   - **Capture codenames** - "Phoenix", "the migration", etc.

4. **Preferences:** Add to `preferences.md`

### Recalling Memory

When user asks "who is X" or "what does X mean":

1. Check hot-cache notes first
2. Use `search` and `read` for full detail
   - If the user refers to a past Caudra discussion, read `help("history")` in `code`, then use `history.search` with `scope: "project"` and `history.read` on the matching reference. Verify the decision in context. A past message is not permission to save or share it.
3. If not found: "I don't know what X means yet. Can you tell me?"

### Progressive Disclosure

1. Use the memory view for quick parsing of any request
2. Read detailed notes when you need full context for execution
3. Example: drafting an email to todd about the PSR
   - The hot cache tells you Todd = Todd Martinez, PSR = Pipeline Status Report
   - people/todd-martinez.md tells you he prefers Slack, is direct

## Bootstrapping

Run `/knowledge-work:productivity-start` to initialize from your task list, with an optional scan of chat, calendar, email, and documents. It extracts people and projects and starts building the glossary.

## Conventions

- **Bold** terms in hot-cache notes for scannability
- Keep the hot cache under ~100 lines (the "hot 30" rule)
- Note names: lowercase, hyphens (`todd-martinez.md`, `project-phoenix.md`)
- Always capture nicknames and alternate names
- Glossary tables for easy lookup
- When something's used frequently, promote it to the hot cache
- When something goes stale, keep it only in its detailed note

## What Goes Where

| Type | Short notes (Hot Cache) | Detailed notes (Full Storage) |
|------|----------------------|------------------------|
| Person | Top ~30 frequent contacts | people/{name}.md (includes aliases) |
| Acronym/term | ~30 most common | terms/{term}.md |
| Project | Active projects only | projects/{name}.md (includes codenames) |
| Nickname | In Key People if top 30 | people/{name}.md (all nicknames) |
| Company context | Quick reference only | context/company.md |
| Preferences | All preferences | - |
| Historical/stale | ✗ Remove | ✓ Keep in detailed notes |

## Promotion / Demotion

**Promote to the hot cache when:**
- You use a term/person frequently
- It's part of active work

**Keep only in detailed notes when:**
- Project completed
- Person no longer frequent contact
- Term rarely used

This keeps working memory fresh and relevant.
