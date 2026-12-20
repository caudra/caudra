<!-- Modified by Caudra to adapt it to Caudra's tools, paths, and features. -->

# Productivity

Manage tasks, workplace memory, and a visual task board in Caudra.

## Installation

Set `knowledge_work = true` under `[plugins.skill]` in `caudra.toml`.

## What It Does

These skills give the agent a persistent understanding of your work:

- **Task management** — A markdown task list (`TASKS.md`) that the agent reads, writes, and executes against. Add tasks naturally, and the agent tracks status, triages stale items, and syncs with external tools.
- **Workplace memory** — A two-tier memory system that teaches the agent your shorthand, people, projects, and terminology. Say "ask todd to do the PSR for oracle" and the agent knows exactly who, what, and which deal.
- **Visual dashboard** — Open the local `dashboard.html` and select `TASKS.md`. Changes made in the board or the task file stay in sync.

## Commands

| Command | What it does |
|---------|--------------|
| `/knowledge-work:productivity-start` | Initialize tasks and memory, offer the dashboard |
| `/knowledge-work:productivity-update` | Triage stale items, check memory for gaps, sync from external tools if applicable |
| `/knowledge-work:productivity-update --comprehensive` | Deep scan email, calendar, chat — flag missed todos and suggest new memories |

## Skills

| Skill | Description |
|-------|-------------|
| `knowledge-work/productivity/memory-management` | Two-tier memory system — short `memory` notes for working memory, detailed notes for individual people, projects, and terms |
| `knowledge-work/productivity/task-management` | Markdown-based task tracking using a shared TASKS.md file |

## Example Workflows

### Getting Started

```
You: /knowledge-work:productivity-start

Agent: [Creates TASKS.md and offers the dashboard]
        [If you want it, writes dashboard.html beside TASKS.md and gives you its path]
        [Asks about your role, team, and current priorities to seed memory]
```

### Adding Tasks Naturally

```
You: I need to review the budget proposal for Sarah by Friday,
     draft the Q2 roadmap after syncing with Greg, and follow up
     on the API spec from the Platform team

Agent: [Adds all three tasks to TASKS.md with context]
        [Dashboard updates automatically]
```

### Morning Sync

```
You: /knowledge-work:productivity-update --comprehensive

Agent: [Scans email, calendar, and chat for new action items]
        [Flags: "Budget proposal review is due tomorrow — still open"]
        [Suggests: "New person mentioned in 3 threads: Jamie Park,
         Design Lead — add to memory?"]
        [Updates stale tasks and fills memory gaps]
```

### Workplace Shorthand

Once memory is populated, the agent decodes your shorthand:

```
You: ask todd to do the PSR for oracle

Agent: "Ask Todd Martinez (Finance lead) to prepare the Pipeline
         Status Report for the Oracle Systems deal ($2.3M, closing Q2)"
```

No clarifying questions. No round trips.

## Data Sources

> For tool categories and examples, see [CONNECTORS.md](CONNECTORS.md). Check which tools are available as `knowledge-work/caudra/tools.md` describes.

Choose the task source for this project. The local dashboard edits `TASKS.md`. It does not sync with Caudra's repository board, external trackers or memory notes.

**Example tools:**
- Chat (Slack) for team context and message scanning
- Email and calendar (Microsoft 365) for action item discovery
- Knowledge base (Notion) for reference documents
- Project tracker (Asana, Linear, Atlassian, monday.com, ClickUp) for task syncing
- Office suite (Microsoft 365) for documents

**Additional options:**
- See [CONNECTORS.md](CONNECTORS.md) for alternative tools in each category
