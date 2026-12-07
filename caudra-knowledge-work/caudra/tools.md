# The user's tools in Caudra

The knowledge-work skills name a kind of tool (the CRM, email, the calendar, chat, the data warehouse) rather than a product. In Caudra, each of those tools is an MCP server the user added to their MCP config. A skill works with whichever server of that kind is connected, and with files when none is.

## What is connected

The `# MCP servers` reminder in the conversation lists every server with its state and tools. `await mcp.servers()` in the `code` tool returns the same list, and `await mcp.search("<what you need>")` finds a tool the list leaves out. A server that reads `needs login`, `awaiting trust`, or `failed` is not connected: tell the user what its state says, and work without it.

Before a skill's first real step, make one cheap read on each server it needs, such as the signed-in user or one record. Use what answers. When two servers answer for the same job, such as two mail servers, follow the skill's rule for choosing, and otherwise ask the user once with `question`.

## Calling a tool

Each server is a namespace in the `code` tool, and each tool is an async method that takes one object of arguments:

```ts
const deals = await hubspot.search_deals({ query: "Acme" });
return deals.results.map((deal) => ({ name: deal.name, stage: deal.stage }));
```

`await help("<server>")` lists a server's tools with their signatures. Independent calls run together under `Promise.all`. Filter and summarise inside the snippet, and return only what the skill needs. Names in the list and in `mcp.search()` are the ones to call.

A snippet has no timers or sleep. To wait for a slow job, such as an export or a render, end the snippet, wait with `sleep` in `shell`, and poll again in a new snippet.

## Permissions

Caudra's permission rules decide whether each tool call runs, asks the user, or is refused. A rule names a tool as `<server>.<tool>`. A refused call throws a `PermissionError` in the snippet. Treat a refusal as the user's or their admin's decision: keep reading, quote the refusal, turn the change into a checklist or paste-ready text the user can apply, and never retry it or reach for another tool to make it. Never add a restriction the permission rules do not impose, and never refuse an action the user asked for on the skill's own authority.

A validation or field error on a call that was allowed is that error, not a refusal. Report it as such.

## No server for a kind of tool

Say plainly which kinds of tool were used and which were not. A file the user gives is a complete input: a file attached to the conversation is already in it, and a path the user names is read with `file_read`, or with `sheet.open` and `sheet.read` in `code` for an `.xlsx` workbook. For another format, check the commands this machine has with `await host.environment()` in `code` and convert it through `shell`. Read what the user gave before asking for anything, use the file's own column headers, and ask once for anything still missing.

## Adding a server

When the user wants a tool connected, load `caudra-docs/mcp` with the `skill` tool for the config format. A server is an `[mcp.<name>]` table in `~/.config/caudra/mcp.toml` for every project, or in the project's `.caudra/mcp.toml`. Caudra opens the browser when a server needs an OAuth login, and `caudra mcp auth <name>` signs in again. `/mcp` shows each server's state, and a project's new server waits there until the user reviews it. The terminal UI starts a server added to either file while it runs, and the server appears in the next `# MCP servers` list.

## Links in what you show

Link only to a web address a tool returned for that item, or to its ID in that tool's own URL scheme on a host the tool returned for that kind of item. Never build a host from an email address or tenant name, and never guess a URL.

## Runs nobody watches

A run that a hook or an app starts on a schedule (`knowledge-work/caudra/schedules.md`) has no one to ask. It takes only the actions the user set the schedule up to take, within what the permission rules allow. Everything else it finds becomes a proposal in its output.
