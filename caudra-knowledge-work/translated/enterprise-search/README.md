<!-- Modified by Caudra to adapt it to Caudra's tools, paths, and features. -->

# Enterprise Search

Search across all your company's tools in one place — email, chat, documents, and wikis — without switching between apps.

---

## How It Works

One query searches all your connected tools simultaneously. The agent decomposes your question, runs targeted searches across every source, and synthesizes the results into a single coherent answer with source attribution.

```
You: "What did we decide about the API redesign?"
              ↓ Agent searches
Chat: #engineering thread from Tuesday with the decision
Email: Follow-up email from Sarah with the spec
Cloud storage: Updated API design doc (modified yesterday)
              ↓ Agent synthesizes
"The team decided on Tuesday to go with REST over GraphQL.
 Sarah sent the updated spec Thursday. The design doc
 reflects the final approach."
```

No tab switching. No remembering which tool has what. Ask the question, get the answer.

---

## What It Searches

> For tool categories and examples, see [CONNECTORS.md](CONNECTORS.md). Check which tools are available as `knowledge-work/caudra/tools.md` describes.

Connect any combination of sources. The more you connect, the more complete your answers.

| Source | What it finds |
|--------|---------------|
| **Chat** | Messages, threads, channels, DMs |
| **Email** | Emails, attachments, conversations |
| **Cloud storage** | Docs, sheets, slides, PDFs |
| **Wiki / Knowledge Base** | Internal documentation, runbooks |
| **Project Management** | Tasks, issues, epics, milestones |
| **CRM** | Accounts, contacts, opportunities |
| **Ticketing** | Support tickets, customer issues |

Choose the account and project to search. Caudra can use saved Jira and forge connections, MCP tools or files you provide. For your own tasks or earlier Caudra discussions, specify the board or project history.

---

## Commands

| Command | What it does |
|---------|--------------|
| `/knowledge-work:enterprise-search-search` | Search across all connected sources in one query |
| `/knowledge-work:enterprise-search-digest` | Generate a daily or weekly digest of activity across all sources |

### Search

```
/knowledge-work:enterprise-search-search what's the status of Project Aurora?
/knowledge-work:enterprise-search-search from:sarah about:budget after:2025-01-01
/knowledge-work:enterprise-search-search decisions made in #product this week
```

Supports filters: `from:`, `in:`, `after:`, `before:`, `type:` — applied intelligently across each source's native query syntax.

### Digest

```
/knowledge-work:enterprise-search-digest --daily      # What happened today across all sources
/knowledge-work:enterprise-search-digest --weekly     # Weekly rollup grouped by project/topic
```

Highlights action items, decisions, and mentions of you. Groups activity by topic so you can skim what matters.

---

## Skills

Three skills power the search experience:

**Search Strategy** (`knowledge-work/enterprise-search/search-strategy`) — Query decomposition and source-specific translation. Breaks your natural language question into targeted searches per source, handles ambiguity, and falls back gracefully when sources are unavailable.

**Source Management** (`knowledge-work/enterprise-search/source-management`) checks available sources, helps you connect tools, sets search priorities and handles rate limits.

**Knowledge Synthesis** (`knowledge-work/enterprise-search/knowledge-synthesis`) — Combines results from multiple sources into coherent answers. Deduplicates cross-source information, attributes sources, scores confidence based on freshness and authority, and summarizes large result sets.

---

## Example Workflows

### Finding a decision

```
You: /knowledge-work:enterprise-search-search when did we decide to switch to Postgres?

Agent searches:
  Chat → #engineering, #infrastructure for "postgres" "switch" "decision"
  Email → threads with "postgres" in subject
  Cloud storage → docs mentioning database migration

Result: "The decision was made March 3 in #infrastructure (link).
         Sarah's email on March 4 confirmed the timeline.
         The migration plan doc was updated March 5."
```

### Catching up after time off

```
You: /knowledge-work:enterprise-search-digest --weekly

Agent scans:
  Chat → channels you're in, DMs, mentions
  Email → inbox activity
  Cloud storage → docs shared with you or modified

Result: Grouped summary by project with action items
        flagged and decisions highlighted.
```

### Finding an expert

```
You: /knowledge-work:enterprise-search-search who knows about our Kubernetes setup?

Agent searches:
  Chat → messages about Kubernetes, k8s, clusters
  Cloud storage → docs authored about infrastructure
  Wiki → runbooks and architecture docs

Result: "Based on message history and doc authorship,
         Alex and Priya are your go-to people for k8s.
         Here's the main runbook (link)."
```

---

## Getting Started

1. Set `knowledge_work = true` under `[plugins.skill]` in `caudra.toml`.
2. Search across everything: `/knowledge-work:enterprise-search-search [your question here]`
3. Get a digest: `/knowledge-work:enterprise-search-digest --daily`

See `knowledge-work/caudra/tools.md` for setup. Choose sources relevant to the question, such as a wiki for policy or a tracker for current status.

---

## Philosophy

Knowledge workers spend hours every week hunting for information scattered across tools. The answer exists somewhere — in a Slack thread, an email chain, a doc, a wiki page — but finding it means searching each tool individually, cross-referencing results, and hoping you checked the right place.

Enterprise Search treats all your tools as one searchable knowledge base. One query, all sources, synthesized results. Your company's knowledge shouldn't be locked in silos. Search everything at once.
