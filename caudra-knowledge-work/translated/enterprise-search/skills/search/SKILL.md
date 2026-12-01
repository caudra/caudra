---
name: search
description: Search across all connected sources in one query. Trigger with "find that doc about...", "what did we decide on...", "where was the conversation about...", or when looking for a decision, document, or discussion that could live in chat, email, cloud storage, or a project tracker.
argument-hint: "<query>"
---

# Search Command

> For tool categories and examples, see [CONNECTORS.md](../../CONNECTORS.md). Check which servers are connected as `knowledge-work/caudra/tools.md` describes.

Search across all connected MCP sources in a single query. Decompose the user's question, run parallel searches, and synthesize results.

## Instructions

### 1. Check Available Sources

Before searching, determine which MCP servers are available. Every source is an MCP server, a namespace in the `code` tool: read the `# MCP servers` list, or call `await mcp.servers()`, and find a search tool it leaves out with `await mcp.search("<what you need>")` (`knowledge-work/caudra/tools.md`). Common sources:

- **Chat** — chat platform tools
- **Email** — email tools
- **Cloud storage** — cloud storage tools
- **Project tracker** — project tracking tools
- **CRM** — CRM tools
- **Knowledge base** — knowledge base tools

If no MCP servers are connected:
```
To search across your tools, you'll need to connect at least one source.
Add a chat, email, cloud storage, or other server to your MCP config
(~/.config/caudra/mcp.toml, or the project's .caudra/mcp.toml).
/mcp shows each server's state.

Supported sources: chat, email, cloud storage, project tracker, CRM, knowledge base,
and any other service with an MCP server.
```

### 2. Parse the User's Query

Analyze the search query to understand:

- **Intent**: What is the user looking for? (a decision, a document, a person, a status update, a conversation)
- **Entities**: People, projects, teams, tools mentioned
- **Time constraints**: Recency signals ("this week", "last month", specific dates)
- **Source hints**: References to specific tools ("in chat", "that email", "the doc")
- **Filters**: Extract explicit filters from the query:
  - `from:` — Filter by sender/author
  - `in:` — Filter by channel, folder, or location
  - `after:` — Only results after this date
  - `before:` — Only results before this date
  - `type:` — Filter by content type (message, email, doc, thread, file)

### 3. Decompose into Sub-Queries

For each available source, create a targeted sub-query using that source's native search syntax. `await help("<server>")` in `code` lists a server's tools and their arguments:

**Chat:**
- Use the chat server's search and read tools
- Translate filters: `from:` maps to sender, `in:` maps to channel/room, dates map to time range filters
- Use natural language queries for semantic search when appropriate
- Use keyword queries for exact matches

**Email:**
- Use the email server's search tools
- Translate filters: `from:` maps to sender, dates map to time range filters
- Map `type:` to attachment filters or subject-line searches as appropriate

**Cloud storage:**
- Use the cloud storage server's file search tools
- Translate to file query syntax: name contains, full text contains, modified date, file type
- Consider both file names and content

**Project tracker:**
- Use the project tracker server's task search or typeahead tools
- Map to task text search, assignee filters, date filters, project filters

**CRM:**
- Use the CRM server's query tools
- Search across Account, Contact, Opportunity, and other relevant objects

**Knowledge base:**
- Use semantic search for conceptual questions
- Use keyword search for exact matches

### 4. Execute Searches in Parallel

Run all sub-queries simultaneously across available sources: one `code` snippet that starts every source's search together under `Promise.allSettled`. Do not wait for one source before searching another. Filter and trim the results inside the snippet, and return only what you need.

For each source:
- Execute the translated query
- Capture results with metadata (timestamps, authors, links, source type)
- Note any sources that fail or return errors, including a refused call (a `PermissionError`) — do not let one failure block others

### 5. Rank and Deduplicate Results

**Deduplication:**
- Identify the same information appearing across sources (e.g., a decision discussed in chat AND confirmed via email)
- Group related results together rather than showing duplicates
- Prefer the most authoritative or complete version

**Ranking factors:**
- **Relevance**: How well does the result match the query intent?
- **Freshness**: More recent results rank higher for status/decision queries
- **Authority**: Official docs > wiki > chat messages for factual questions; conversations > docs for "what did we discuss" queries
- **Completeness**: Results with more context rank higher

### 6. Present Unified Results

Format the response as a synthesized answer, not a raw list of results:

**For factual/decision queries:**
```
[Direct answer to the question]

Sources:
- [Source 1: brief description] (chat, #channel, date)
- [Source 2: brief description] (email, from person, date)
- [Source 3: brief description] (cloud storage, doc name, last modified)
```

**For exploratory queries ("what do we know about X"):**
```
[Synthesized summary combining information from all sources]

Found across:
- Chat: X relevant messages in Y channels
- Email: X relevant threads
- Cloud storage: X related documents
- [Other sources as applicable]

Key sources:
- [Most important source with link/reference]
- [Second most important source]
```

**For "find" queries (looking for a specific thing):**
```
[The thing they're looking for, with direct reference]

Also found:
- [Related items from other sources]
```

### 7. Handle Edge Cases

**Ambiguous queries:**
If the query could mean multiple things, ask one clarifying question before searching:
```
"API redesign" could refer to a few things. Are you looking for:
1. The REST API v2 redesign (Project Aurora)
2. The internal SDK API changes
3. Something else?
```

**No results:**
```
I couldn't find anything matching "[query]" across [list of sources searched].

Try:
- Broader terms (e.g., "database" instead of "PostgreSQL migration")
- Different time range (currently searching [time range])
- Checking if the relevant source is connected (currently searching: [sources])
```

**Partial results (some sources failed):**
```
[Results from successful sources]

Note: I couldn't reach [failed source(s)] during this search.
Results above are from [successful sources] only.
```

## Notes

- Always search multiple sources in parallel — never sequentially
- Synthesize results into answers, do not just list raw search results
- Include source attribution so users can dig deeper
- Respect the user's filter syntax and apply it appropriately per source
- When a query mentions a specific person, search for their messages/docs/mentions across all sources
- For time-sensitive queries, prioritize recency in ranking
- If only one source is connected, still provide useful results from that source
