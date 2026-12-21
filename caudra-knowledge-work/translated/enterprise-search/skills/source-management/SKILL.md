---
name: source-management
description: Identifies searchable sources, helps users connect tools, ranks sources by query type and handles rate limits.
user-invocable: false
---

<!-- Modified by Caudra to adapt it to Caudra's tools, paths, and features. -->

# Source Management

> For tool categories and examples, see [CONNECTORS.md](../../CONNECTORS.md). Check which tools are available as `knowledge-work/caudra/tools.md` describes.

Knows what sources are available, helps connect new ones, and manages how sources are queried.

## Checking Available Sources

Match the question to the user's account, workspace and project before reading records. In `code`, check `integrations.list()` for saved Jira and forge connections and `mcp.search` for tools on MCP servers. If two connections cover the same records, use the one the user selected or ask which to use. Never retry a refused search through another connection.

| Source | Key capabilities |
|--------|-----------------|
| **Chat** | Search messages, read channels and threads |
| **Email** | Search messages, read individual emails |
| **Cloud storage** | Search files, fetch document contents |
| **Project tracker** | Search tasks, typeahead search |
| **CRM** | Query records (accounts, contacts, opportunities) |
| **Knowledge base** | Semantic search, keyword search |

Verify the tool can search the requested records. Report unavailable sources separately from searches that found no matches. When the user supplies project files, use `docs.read` for Office documents, `pdf.text` for PDF pages and `sheet.read` for workbook ranges. Keep source locations for citations.

## Guiding Users to Connect Sources

When a user searches but has few or no sources connected:

```
You currently have [N] source(s) connected: [list].

You can provide an export or connect a source that covers the missing records:
- Chat — messages, threads, channels
- Email — emails, conversations, attachments
- Cloud storage — docs, sheets, slides
- Project tracker — tasks, projects, milestones
- CRM — accounts, contacts, opportunities
- Knowledge base — wiki pages, knowledge base articles
```

When a user asks about a specific tool that is not connected:

For Jira or a supported forge, point them to Integrations in the web UI. For a tool available through MCP, use the setup steps in `knowledge-work/caudra/tools.md`.

## Source Priority Ordering

Different query types benefit from searching certain sources first. Use these priorities to weight results, not to skip sources:

### By Query Type

**Decision queries** ("What did we decide..."):
```
1. Chat (conversations where decisions happen)
2. Email (decision confirmations, announcements)
3. Cloud storage (meeting notes, decision logs)
4. Wiki (if decisions are documented)
5. Task tracker (if decisions are captured in tasks)
```

**Status queries** ("What's the status of..."):
```
1. Task tracker (project tracker — authoritative status)
2. Chat (real-time discussion)
3. Cloud storage (status docs, reports)
4. Email (status update emails)
5. Wiki (project pages)
```

**Document queries** ("Where's the doc for..."):
```
1. Cloud storage (primary doc storage)
2. Wiki / knowledge base (knowledge base)
3. Email (docs shared via email)
4. Chat (docs shared in channels)
5. Task tracker (docs linked to tasks)
```

**People queries** ("Who works on..." / "Who knows about..."):
```
1. Chat (message authors, channel members)
2. Task tracker (task assignees)
3. Cloud storage (doc authors, collaborators)
4. CRM (account owners, contacts)
5. Email (email participants)
```

**Factual/Policy queries** ("What's our policy on..."):
```
1. Wiki / knowledge base (official documentation)
2. Cloud storage (policy docs, handbooks)
3. Email (policy announcements)
4. Chat (policy discussions)
```

### Default Priority (General Queries)

When query type is unclear:
```
1. Chat (highest volume, most real-time)
2. Email (formal communications)
3. Cloud storage (documents and files)
4. Wiki / knowledge base (structured knowledge)
5. Task tracker (work items)
6. CRM (customer data)
```

## Rate Limiting Awareness

Check each service for rate limits:

### Detection

Rate limit responses typically appear as:
- HTTP 429 responses
- Error messages mentioning "rate limit", "too many requests", or "quota exceeded"
- Throttled or delayed responses

### Handling

When a source is rate limited:

1. **Do not retry immediately** — respect the limit
2. **Continue with other sources** — do not block the entire search
3. **Inform the user**:
```
Note: [Source] is temporarily rate limited. Results below are from
[other sources]. You can retry in a few minutes to include [source].
```
4. **For digests** — if rate limited mid-scan, note which time range was covered before the limit hit

### Prevention

- Avoid unnecessary API calls — check if the source is likely to have relevant results before querying
- Use targeted queries over broad scans when possible
- For digests, batch requests where the API supports it
- Cache awareness: if a search was just run, avoid re-running the same query immediately

## Source Health

Track source availability during a session:

```
Source Status:
  Chat:             ✓ Available
  Email:            ✓ Available
  Cloud storage:    ✓ Available
  Project tracker:  ✗ Not connected
  CRM:              ✗ Not connected
  Knowledge base:   ⚠ Rate limited (retry in 2 min)
```

When reporting search results, include which sources were searched so the user knows the scope of the answer.

## Adding Custom Sources

Check the source's search and read operations, supported filters and pagination. Test with a narrow query in the chosen project. Adding a connection does not expand the scope of a scheduled digest.
