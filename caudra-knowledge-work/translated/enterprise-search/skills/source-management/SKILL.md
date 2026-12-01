---
name: source-management
description: Manages connected MCP sources for enterprise search. Detects available sources, guides users to connect new ones, handles source priority ordering, and manages rate limiting awareness.
user-invocable: false
---

# Source Management

> For tool categories and examples, see [CONNECTORS.md](../../CONNECTORS.md). Check which servers are connected as `knowledge-work/caudra/tools.md` describes.

Knows what sources are available, helps connect new ones, and manages how sources are queried.

## Checking Available Sources

Determine which MCP servers are connected: read the `# MCP servers` list, or call `await mcp.servers()` in the `code` tool (`knowledge-work/caudra/tools.md`). Each source is a server, a namespace of tools in `code`:

| Source | Key capabilities |
|--------|-----------------|
| **Chat** | Search messages, read channels and threads |
| **Email** | Search messages, read individual emails |
| **Cloud storage** | Search files, fetch document contents |
| **Project tracker** | Search tasks, typeahead search |
| **CRM** | Query records (accounts, contacts, opportunities) |
| **Knowledge base** | Semantic search, keyword search |

If the list shows the server as connected, the source is searchable. A server that reads `needs login`, `awaiting trust`, or `failed` is not connected: tell the user what its state says.

## Guiding Users to Connect Sources

When a user searches but has few or no sources connected:

```
You currently have [N] source(s) connected: [list].

To expand your search, you can add MCP servers for more sources to your MCP config
(~/.config/caudra/mcp.toml, or the project's .caudra/mcp.toml):
- Chat — messages, threads, channels
- Email — emails, conversations, attachments
- Cloud storage — docs, sheets, slides
- Project tracker — tasks, projects, milestones
- CRM — accounts, contacts, opportunities
- Knowledge base — wiki pages, knowledge base articles

The more sources you connect, the more complete your search results.
```

When a user asks about a specific tool that is not connected:

```
[Tool name] isn't currently connected. To add it:
1. Add an [mcp.<name>] table for the [tool] MCP server to your MCP config
   (~/.config/caudra/mcp.toml, or the project's .caudra/mcp.toml)
2. Sign in when Caudra opens the browser (caudra mcp auth <name> signs in again)
3. Check its state with /mcp

Once connected, it will be automatically included in future searches.
```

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

MCP sources may have rate limits. Handle them gracefully:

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

The enterprise search skills work with any source that has an MCP server. As new MCP servers become available, they can be added to the user's MCP config: `~/.config/caudra/mcp.toml`, or the project's `.caudra/mcp.toml`. The search and digest skills will automatically detect and include new sources based on the connected servers.

To add a new source:
1. Add an `[mcp.<name>]` table for the server to the MCP config (load `caudra-docs/mcp` with the `skill` tool for the format)
2. Sign in if required: Caudra opens the browser for an OAuth login, and `caudra mcp auth <name>` signs in again. A project's new server waits in `/mcp` until the user reviews it
3. The source will be included in subsequent searches automatically
