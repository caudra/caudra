---
name: start
description: Initialize the productivity system and offer the dashboard. Use when setting up these skills for the first time, bootstrapping working memory from your existing task list, or decoding the shorthand (nicknames, acronyms, project codenames) you use in your todos.
---

<!-- Modified by Caudra to adapt it to Caudra's tools, paths, and features. -->

# Start Command

> For tool categories and examples, see [CONNECTORS.md](../../CONNECTORS.md). Check which tools are available as `knowledge-work/caudra/tools.md` describes.

Initialize the task and memory systems, then offer the task dashboard.

## Instructions

### 1. Check What Exists

Check the project for `TASKS.md` (task list) and `dashboard.html` (task board). Use `memory` with `view` and `search` to check for existing workplace notes, including people, terms, and projects.

### 2. Create What's Missing

In Plan mode, put the intended changes in the session plan and wait for Build mode before writing.

**If `TASKS.md` doesn't exist:** Load `knowledge-work/productivity/task-management` with the `skill` tool and use its standard template. Place the file in the current working directory.

**If `dashboard.html` doesn't exist and the user wants the dashboard:** Load `knowledge-work/productivity/dashboard.html` with the `skill` tool and write it beside `TASKS.md` with `file_write`.

**If there are no workplace notes yet:** Begin the memory bootstrap workflow below.

### 3. Open the Dashboard

If the user wants the dashboard, give them its path: "Open `dashboard.html` in your browser, then select `TASKS.md`." The board reads the task file, not `memory` tool notes.

### 4. Orient the User

If everything was already initialized:
```
Your tasks and memory are both loaded.
- /knowledge-work:productivity-update to sync tasks and check memory
- /knowledge-work:productivity-update --comprehensive for a deep scan of all activity
```

If memory hasn't been bootstrapped yet, continue to step 5.

### 5. Bootstrap Memory (First Run Only)

Only do this if there are no workplace notes yet.

The best source of workplace language is the user's actual task list. Real tasks = real shorthand.

**Ask the user:**
```
Where do you keep your todos or task list? This could be:
- A local file (e.g., TASKS.md, todo.txt)
- An app (e.g. Asana, Linear, Jira, Notion, Todoist)
- A notes file

I'll use your tasks to learn your workplace shorthand.
```

**Once you have access to the task list:**

For each task item, analyze it for potential shorthand:
- Names that might be nicknames
- Acronyms or abbreviations
- Project references or codenames
- Internal terms or jargon

**For each item, decode it interactively:**

```
Task: "Send PSR to Todd re: Phoenix blockers"

I see some terms I want to make sure I understand:

1. **PSR** - What does this stand for?
2. **Todd** - Who is Todd? (full name, role)
3. **Phoenix** - Is this a project codename? What's it about?
```

Continue through each task, asking only about terms you haven't already decoded.

### 6. Optional Comprehensive Scan

After task list decoding, offer:
```
Do you want me to do a comprehensive scan of your messages, emails, and documents?
This takes longer but builds much richer context about the people, projects, and terms in your work.

Or we can stick with what we have and add context later.
```

**If they choose comprehensive scan:**

Gather data only from the accounts and sources the user agreed to scan:
- **Chat:** Recent messages, channels, DMs
- **Email:** Sent messages, recipients
- **Documents:** Recent docs, collaborators
- **Calendar:** Meetings, attendees

Build a braindump of people, projects, and terms found. Present findings grouped by confidence:
- **Ready to add** (high confidence) — offer to add directly
- **Needs clarification** — ask the user
- **Low frequency / unclear** — note for later

### 7. Write Memory Notes

Load `knowledge-work/productivity/memory-management` with the `skill` tool. Save confirmed facts with `memory` (`write`) in `local` by default. Use a named shared collection only if the user approves that audience.

**Working memory** (spread these sections across a few short notes, ~50-80 lines total):
```markdown
# Memory

## Me
[Name], [Role] on [Team].

## People
| Who | Role |
|-----|------|
| **[Nickname]** | [Full Name], [role] |

## Terms
| Term | Meaning |
|------|---------|
| [acronym] | [expansion] |

## Projects
| Name | What |
|------|------|
| **[Codename]** | [description] |

## Preferences
- [preferences discovered]
```

**Detailed notes** (one per person, project, or term):
- `terms/{term}.md`: acronyms and internal terms
- `people/{name}.md`: individual profiles, including nicknames
- `projects/{name}.md`: project details, including codenames
- `context/company.md`: teams, tools, processes

### 8. Report Results

```
Productivity system ready: TASKS.md (X items); memory: X people, X terms, X projects.
Dashboard: dashboard.html (if requested).
Use /knowledge-work:productivity-update to keep things current (add --comprehensive for a deep scan).
```

## Notes

- If memory is already initialized, skip the bootstrap and offer the dashboard
- Nicknames are critical — always capture how people are actually referred to
- If a source isn't available, skip it and note the gap
- Memory grows organically through natural conversation after bootstrap
