---
name: task-management
description: Simple task management using a shared TASKS.md file. Reference this when the user asks about their tasks, wants to add/complete tasks, or needs help tracking commitments.
user-invocable: false
---

<!-- Modified by Caudra to adapt it to Caudra's tools, paths, and features. -->

# Task Management

These skills track tasks in a `TASKS.md` file that both you and the user can edit. If the user means a Caudra card, use `board` in `code` for this repository instead. Ask if the destination is unclear. Never mirror changes between the two without approval. Move finished cards to review and leave Done to the user unless asked.

## File Location

For file-based tasks, use `TASKS.md` in the current working directory. In Plan mode, the main agent records intended changes in the session plan and waits for Build mode before writing. A delegated task returns its draft instead.

- If it exists, read/write to it
- If it doesn't exist, create it with the template below

## Dashboard Setup (First Run)

A visual dashboard is available for managing tasks. **On first interaction with tasks:**

1. Check if `dashboard.html` exists beside `TASKS.md`.
2. If not, offer the dashboard. If the user wants it, load `knowledge-work/productivity/dashboard.html` with the `skill` tool and write it beside `TASKS.md` with `file_write`.
3. Give the user its path. Tell them to open it and select `TASKS.md`, or run `/knowledge-work:productivity-start` to set up the full system.

The task board:
- Reads and writes to the same `TASKS.md` file
- Auto-saves changes
- Watches for external changes (syncs when you edit via CLI)
- Supports drag-and-drop reordering of tasks and sections

## Format & Template

When creating a new TASKS.md, use this exact template (without example tasks):

```markdown
# Tasks

## Active

## Waiting On

## Someday

## Done
```

Task format:
- `- [ ] **Task title** - context, for whom, due date`
- Sub-bullets for additional details
- Completed: `- [x]`, then the task title between pairs of tildes for strikethrough, then `(date)`

## How to Interact

**When user asks "what's on my plate" / "my tasks":**
- Read TASKS.md
- Summarize Active and Waiting On sections
- Highlight anything overdue or urgent

**When user says "add a task" / "remind me to":**
- Add to Active section with `- [ ] **Task**` format
- Include context if provided (who it's for, due date)

**When user says "done with X" / "finished X":**
- Find the task
- Change `[ ]` to `[x]`
- Add strikethrough by placing two tildes on each side of the task title
- Add completion date
- Move to Done section

**When user asks "what am I waiting on":**
- Read the Waiting On section
- Note how long each item has been waiting

## Conventions

- **Bold** the task title for scannability
- Include "for [person]" when it's a commitment to someone
- Include "due [date]" for deadlines
- Include "since [date]" for waiting items
- Sub-bullets for additional context
- Keep Done section for ~1 week, then clear old items

## Extracting Tasks

When summarizing meetings or conversations, offer to add extracted tasks:
- Commitments the user made ("I'll send that over")
- Action items assigned to them
- Follow-ups mentioned

Ask before adding - don't auto-add without confirmation.
