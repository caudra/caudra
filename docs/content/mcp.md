---
title: "MCP (Model Context Protocol)"
description: "External tool servers over stdio or HTTP."
---

Caudra connects to external tool servers over MCP using stdio or HTTP.

An external stdio server is an unsandboxed local process. Per-tool permissions control MCP calls after startup. They cannot confine the server process itself.

## Configuration

Add servers under `[mcp.*]` in your MCP config:

- Global servers go in `~/.config/caudra/mcp.toml`.
- Project servers go in `.caudra/mcp.toml`. A project server replaces a global server with the same name.

The TUI applies edits to either file while it runs. It starts new servers, including the first one when Caudra started with none. It stops removed or disabled ones, and restarts a server whose definition changed. Servers you did not touch keep their connection. If a file fails to load, Caudra keeps the servers it last loaded from that file and shows the error in `/mcp`. A changed project server that needs review waits in `/mcp`, and a `[review MCP]` chip in the status bar opens it. The model sees the new tools in its next [server list](#the-server-list). See [Add an MCP server](/docs/configuration/#add-an-mcp-server).

### Stdio

```toml
[mcp.filesystem]
command = ["npx", "-y", "@modelcontextprotocol/server-filesystem", "/tmp"]

[mcp.github]
command = ["gh", "mcp-server"]
environment = { GITHUB_PERSONAL_ACCESS_TOKEN = "{env:GITHUB_TOKEN}" }
timeout = 10000
enabled = false
```

### HTTP

```toml
[mcp.analytics]
url = "https://mcp.example.com/mcp"
headers = { Authorization = "Bearer {env:ANALYTICS_TOKEN}" }
```

In the global `mcp.toml`, `{env:NAME}` takes a value from your environment or the global `.env`, and `{file:PATH}` takes one from a file, so the token stays out of `mcp.toml`. A project `mcp.toml` cannot read the environment or files, and Caudra loads none of its servers while it holds a reference. See [Environment variables](/docs/configuration/#environment-variables) and [Values from files](/docs/configuration/#values-from-files).

Caudra gets an OAuth client from most servers on its own (see [OAuth](#oauth)). If it cannot get one, give Caudra a static client:

```toml
[mcp.acme]
url = "https://mcp.acme.example.com/mcp"
oauth = { client_id = "acme-client", client_secret = "s3cret", callback_port = 3118, callback_path = "/callback", callback_hostname = "localhost" }
```

### All options

<!-- caudra-docgen:mcp-server-fields -->

| Field | Type | Default | Min | Max | Description |
|-------|------|---------|-----|-----|-------------|
| `enabled` | bool | `true` | - | - | Start the server. `/mcp` sets this key when it turns a server on or off |
| `timeout` | integer | `30000` | 1 | 300000 | Milliseconds to wait for each response from the server |
| `command` | string[] | required | - | - | Stdio servers: the program and its arguments. It must not be empty. When `url` is also set, `command` wins |
| `environment` | table | `{}` | - | - | Stdio servers: environment variables for the server process, such as `{ GITHUB_TOKEN = "{env:GITHUB_TOKEN}" }`. In the global file, `{env:NAME}` reads a value from your environment and `{file:PATH}` reads a file. Other values are stored as plain text |
| `url` | string | required | - | - | HTTP servers: the server URL. It must start with `http://` or `https://` |
| `headers` | table | `{}` | - | - | HTTP servers: headers sent with every request, such as `{ Authorization = "Bearer {env:GITHUB_TOKEN}" }`. In the global file, `{env:NAME}` reads a value from your environment and `{file:PATH}` reads a file. Other values are stored as plain text |
| `oauth` | table | unset | - | - | HTTP servers: a static OAuth client, for a server Caudra cannot get a client from on its own |
| `allow_private` | bool | `false` | - | - | HTTP servers on a hub: let the nodes the hub lends this server to reach it over plain HTTP or at a loopback, private, or link-local address. Sessions on the hub itself ignore it |

`caudra config example mcp` prints every `mcp.toml` key with its default, all commented out. [Reference configs](/docs/reference-configs/#mcp-toml) shows the same text.

<!-- /caudra-docgen:mcp-server-fields -->

Set either `command` for stdio or `url` for HTTP.

The file starts with `version = 2`. A file without it counts as version 1, which Caudra upgrades as it reads it. When the version is newer than this build reads, no server in the file starts and Caudra shows the error. See [Config file versions](/docs/configuration/#config-file-versions).

Earlier versions read a top-level `defer_tools` key and a per-server `always_load` key. MCP tools now load nothing up front (see [Code mode](#code-mode)), so the upgrade to version 2 comments out either key.

## Code mode

Tool definitions cost tokens on every request, and a server can ship more than 100 tools when a task needs three. Changing the definitions costs more because providers cache a request from its start. If the tool array changes when a server connects or a tool loads, the provider reads the whole conversation again at full price.

Caudra keeps MCP tool definitions out of model requests. The model reaches your servers by writing JavaScript or TypeScript in the [`code`](/docs/code/) tool, the same fixed tool it uses for computation and history search:

```ts
const issues = await github.list_issues({ owner: "caudra", repo: "caudra" });
return issues.filter((issue) => issue.comments > 10).map((issue) => issue.title);
```

`code` is declared in every session, with or without servers. A server that connects, reconnects, fails, or changes its tools never changes the tool definitions or the system prompt, and plan mode keeps `code` too. See [The prompt cache](/docs/configuration/#the-prompt-cache).

A snippet can filter, join, and summarise results before the model reads anything. Only what it prints and the value it returns come back, so a list of 500 issues can come back as three lines.

### The server list

The model learns what it can call from a `# MCP servers` [reminder](/docs/context/#what-caudra-writes-on-your-behalf) in the conversation. [Add an MCP server](/docs/configuration/#add-an-mcp-server) shows one.

Each server has a header line with its state: connected with its tool count, `connecting`, `awaiting trust`, `needs login`, or `failed` with the error. The server's [instructions](#server-instructions) follow its header. Then come its tools, one line each, as a TypeScript signature with the first sentence of the tool's description.

The list aims to stay within about 2,000 tokens. Every server keeps its header and instructions, and the tool lines share the rest. Servers take turns adding their cheapest remaining tool, so one large server cannot push the others out. The list says whether it is complete. When it is not, a header reads like `showing 40 of 117 tools`, and the model finds the rest with `mcp.search()`.

Caudra sends the list again only when its text changes, such as when a server connects or its tools change, and after compaction. When no server is enabled any more, a short reminder tells the model to disregard the list.

Each agent gets its own list. Tools that `agent.disabled_tools` or a profile turns off are left out. A [read-only agent](/docs/permissions/#read-only-agents) sees only the read-only tools of [recognised servers](#recognised-servers) and the tools you [vouch for](/docs/permissions/#vouching-for-plugin-and-mcp-tools). In plan mode the main agent keeps its whole list, and a call that plan mode does not allow is refused when it runs.

A [system prompt profile](/docs/system-prompts/#choose-tool-availability) can make an MCP tool `disabled`, which leaves it out of the list and refuses its calls.

### Calling tools

Each server is a namespace, and each of its tools is an async method of that namespace. Call a tool with one object of arguments and `await` the result. A call starts when the snippet makes it, so independent calls run together under `Promise.all`:

```ts
const [issue, pulls] = await Promise.all([
  github.get_issue({ owner: "caudra", repo: "caudra", issue_number: 42 }),
  github.list_pull_requests({ owner: "caudra", repo: "caudra" }),
]);
return { title: issue.title, open_pulls: pulls.length };
```

Up to 8 calls run at once, and one run makes at most 100. Alongside the server namespaces, the `mcp` module provides four calls. Use `help("github")` to list one server's tools with their signatures:

| Function | What it returns |
|---|---|
| `await mcp.search(query, { server, limit, offset })` | The connected tools that match `query`, best first, with their exact signatures and full descriptions. It finds tools the list leaves out. `limit` defaults to 10 and goes up to 50 |
| `await mcp.servers()` | Every enabled server, with its state, tool count, and whether it offers resources |
| `await mcp.resources(server)` | The [resources](#resources) and resource templates a server offers |
| `await mcp.read_resource(server, uri)` | The contents of one resource |

Snippets are the body of an async function, run on a JavaScript runtime with no file system, network, or timers. [The JavaScript runtime](/docs/code/#the-javascript-runtime) describes what it offers.

### Results and errors

A tool returns its `structuredContent` when it has one. Otherwise it returns its text, parsed when the text is a JSON object or array, and a list when there are several content blocks. An image or audio block comes back as an object with its type, MIME type, and size. The model never receives the image or audio data itself.

A failed call throws an `Error`: the server reported an error, the server is not connected, or the result is larger than 8 MiB. A refused call throws a `PermissionError`: you declined it, plan mode or a read-only agent does not allow it, or the tool is disabled. A snippet can catch either and carry on.

Before a snippet runs, Caudra [type-checks](/docs/code/#type-checking) it against the input schema of every tool the session can reach. A misspelt tool, a missing argument, an argument the tool does not take, or one of the wrong type stops the snippet before any call is made. The error includes the line and column. A tool whose server declares an output schema has a typed result too.

Calls that ran before a failure keep their effects. When a run fails, the model reads why, followed by every server call the run made and how each ended, so it can check before it repeats one. The list names each call as the snippet wrote it, such as `my_server.get_sum`. Stopping the turn cancels the run and the calls it has in flight.

### Decisions and reranking

With a [decision endpoint](/docs/providers/#decision-endpoints) active, a snippet can judge what a server returned before any of it reaches the model. `decisions.decide()` gives typed answers about one item, and `decisions.rerank()` keeps the candidates relevant to a query, best first:

```ts
const issues = await github.list_issues({ owner: "caudra", repo: "caudra", state: "open" });
const titles = issues.map((issue) => issue.title);
const ranked = await decisions.rerank("crashes when saving a file", titles, { threshold: 0.5, top_k: 10 });
return ranked.map((entry) => issues[entry.index].number);
```

Both belong to the `code` tool rather than to MCP, and work without any server. [Decisions and reranking](/docs/code/#decisions-and-reranking) describes their arguments, limits, and rows on the card.

### Variables between runs

Variables last for one run. A snippet that fetches once and filters in later runs keeps the result with `store(key, value)` and reads it back with `load(key)`. See [Variables between runs](/docs/code/#variables-between-runs).

### Where snippets run

Snippets always run on this machine, because this Caudra process holds the connections to your MCP servers, even when the session's other tools run on a [remote Workcell](/docs/remote-workspaces/). Each server call passes the same permission check as a direct call would. [Where snippets run](/docs/code/#where-snippets-run) covers the runtime and its limits.

A run that starts while servers are still making their first connection waits for them, so every server that comes up is in reach.

### Servers with a code mode of their own

Some servers wrap their tools in a code tool of their own. Inside `code`, the model would then write a snippet that writes code for the server. Ask such a server for its plain tools when it offers them:

- **Cloudflare**: add `?codemode=false` to the URL of Cloudflare's MCP server at `mcp.cloudflare.com`.
- **Executor**: add `?mode=passthrough` to get its search and invoke tools (see [Executor](#executor)).

Caudra does not change a server's URL for you.

### Sessions from earlier versions

A conversation from before code mode resumes and sends as before. When the model calls an MCP tool by its old `server__tool` name, the call fails with an error that points it to `code`.

## Naming and namespacing

Server names are ASCII letters, digits, and hyphens, with no dots, and cannot be the name of a built-in tool. Permission rules, `agent.disabled_tools`, and profiles name a tool as `server.tool`, with the server's configured name and the tool's own MCP name, such as `github.list_issues`.

In `code`, a server is a namespace and its tools are its methods. Each character other than an ASCII letter, digit, or `_` becomes `_`, so the `my-server` server is `my_server`, and a name that starts with a digit gets a leading `_`. A server name that is a JavaScript or TypeScript keyword gets a trailing `_`, such as `class_`. A namespace also gets a trailing `_` when it would hide a JavaScript global such as `JSON` or `Math`, a name earlier versions used such as `search` or `rerank`, `help`, `store`, `load`, `console`, or a module of the `code` tool such as `history` or `image`. So a server named `delete` is `delete_`. A tool keeps its name as a method even when it is a keyword, as in `github.delete`. When two names come out the same, the later one in name order gets `_2`, then `_3`, so names stay the same whatever order servers connect in. The server list and `mcp.search()` always show the names to call.

See [Permissions](/docs/permissions/#mcp-tool-calls) for MCP call review and remembered decisions.

Tool-call approval binds to the configured server authority, the discovered tool contract, and one transport snapshot. Reconnects and contract changes cannot inherit an approval by reusing the same display name.

Generic MCP approvals are exact-input by default. The permission review shows the complete validated JSON rather than a truncated preview.

## Results in the transcript

A `code` card shows the snippet, numbered and highlighted as TypeScript. Below it comes a row for each server call the snippet made, labelled `server › tool` with its status, then what the snippet printed, the value it returned, and why it stopped when it did not finish. The rows fill in while the snippet runs. A row uses the names permission prompts and rules use, so the snippet's `my_server.get_sum` call is the `my-server › get-sum` row.

Open a call's row to see that call's own card, which the rest of this section describes. A call's card keeps up to 64 KiB of the result, and the snippet receives all of it.

A call's card is labelled `server › tool`, with short arguments beside the label. The header also shows the size of the result and an estimate of the tokens the model reads from it, such as `JSON · 128 lines · ~3.2k tokens`.

When a call runs code, the card shows that code above the result, numbered and highlighted like the snippet on a `code` card. Caudra takes the string under `code`, `script`, `source`, `program`, `sql`, `command`, or `cmd`, or else the longest multi-line string. The key or the text decides the language. Below the code come the remaining arguments. A multi-line string among them is shown as plain text under its name.

An MCP card opens with all its arguments and results visible, with no row budget, whether or not the call is read-only. It stays open after newer calls. In the auto `/view`, a click folds it to its header and the next opens it in full. The compact view and `ui.always_collapsed` still fold it to one row.

As a row of a `code` card or a `batch` card, a call to a [recognised server](#recognised-servers) also opens whole. A click on the row folds it and the next opens it again. The compact view and `ui.always_collapsed` fold it, as they fold its own card.

Each block of the result is drawn by its type. A text block that is a whole JSON object or array is indented and coloured. Other text is rendered as markdown. Images, audio, and resources become labelled rows with their type and size. What the snippet receives does not depend on what the card shows, and the model never receives image or audio data.

A card can also show raw data when its normal view leaves out part of the result. This applies to custom cards from [recognised servers](#recognised-servers) and cards whose `structuredContent` is not repeated in a text block. Such a card ends with a `click for raw` row. The raw view shows each JSON object or array as an open tree. Click any `{` or `[` row to fold or open that part. Other text appears exactly as the server wrote it, followed by the `structuredContent` under its name. Click `click for the card` to switch back. Changing the `/view` keeps the choice.

When the server gives a tool a title, the label shows the title in place of the tool name. While a call runs, the progress the server reports shows beside the label, such as `3/10 · indexing`. A result the server marks as an error draws the card as failed, and the call throws an `Error` with the server's error text.

A card also lists the questions the server asked during the call (see [Server questions](#server-questions)), with each answer and who gave it. When a structured result does not match the output schema the tool declared, the card says so. The call still succeeds, and the log records the mismatch.

[Executor](#executor) and [Home Assistant](#home-assistant) results get cards of their own.

### Long calls

`timeout` is how long Caudra waits without hearing from the server. Each progress report restarts the wait, up to ten times `timeout` for the whole call. The wait pauses while a server question waits for your answer.

Stopping the run cancels the call, and Caudra tells the server. When the connection drops during a call, Caudra sends a list or read request once more, and the same goes for a tool the server marks read-only or idempotent. Any other tool call fails with `connection lost; the call's outcome is unknown`, because sending it again could repeat its effect.

When a server announces that its tools, prompts, or resources changed, Caudra lists them again, and the model sees the change in its next [server list](#the-server-list). Lists are read page by page, up to 64 pages each. A tool whose input schema points to a schema in another document with `$ref` is left out, and the log says why.

## Server questions

A server can ask you for input in the middle of a tool call. The MCP spec calls this elicitation. Caudra shows the request in the question form, headed by the server's name and its message.

- **Forms** ask for typed fields: text with length limits or an email, URI, date, or date-time format, numbers in a range, yes or no, one choice, or several choices. Defaults are filled in, and optional fields can be skipped. Caudra checks each answer against the server's limits before it sends anything, and you review the answers before they go.
- **Links** ask you to open an address, for example to sign in to another service. The form shows the full address with its host highlighted, and it warns when the host uses lookalike characters. Caudra opens the address in your browser only after you choose `Open in browser`, and it never fetches the address itself.

Submitting accepts the request, `F3` declines it, and `Esc` dismisses it, which tells the server you cancelled. Stopping the run cancels the call too. When the server withdraws a question, or the call ends first, the form closes.

| Session | Who answers |
|---|---|
| TUI | You, including questions from a subagent's call |
| ACP | The client, when it supports form or URL elicitation. Otherwise Caudra declines |
| Print and SDK | Nobody. Caudra tells the server it cannot ask, and declines a question from a server on the older protocol |

While [autopilot](/docs/autopilot/) is engaged, it may answer a form for you. It answers only forms from the main agent's calls. It never answers a link, a form from [Executor](#executor), a form with no fields, or a form with a field that looks like a credential, such as a password, token, or API key. An answer that breaks the server's limits is never sent, and the form waits for you. You can always answer first.

## Server instructions

A server can describe how its tools should be used. Caudra puts each server's instructions under its header in the [server list](#the-server-list), and cuts each server's text at 4096 bytes. A server that connects later, or whose instructions change, updates the list, and the system prompt stays as it was.

## Recognised servers

Caudra recognises some servers by the name they report when they connect. A recognised server's tools that the server marks read-only work in plan mode and in [read-only agents](/docs/permissions/#read-only-agents). They still ask in Ask mode, at low risk, and the prompt offers to always allow the tool with any arguments. See [MCP tool calls](/docs/permissions/#mcp-tool-calls).

Any server could report one of these names. A server that does gains only its read-only tools in plan mode, and they still go through your rules.

For a server Caudra does not recognise, you can [vouch for its tools](/docs/permissions/#vouching-for-plugin-and-mcp-tools) in your global `permissions.toml` so they work in plan mode and in read-only agents.

### Executor

Executor runs code that calls your connected services. Its card shows how a run ended: completed with its result, an error, or waiting for approval with what the run is waiting for. Logs are dimmed and folded after eight lines, and the code sits above the result as on other code cards.

Some calls in a run need approval first, and Executor asks for it in one of two ways:

- **Native mode** (recommended). Add `?elicitation_mode=native` to the server URL. Executor asks you directly through a [server question](#server-questions). Autopilot never answers these questions.
- **Model mode**, the default. Executor pauses the run and tells the model, which approves it with the `resume` tool. A `resume` call that accepts always asks you, even with an allow rule, in Auto mode, and under autopilot. The prompt shows what the paused run is waiting for. Declining or cancelling follows your normal rules.

```toml
[mcp.executor]
url = "https://mcp.executor.sh/mcp?elicitation_mode=native"
```

`/mcp` shows the same advice for an Executor server in model mode.

Executor's own tool takes code, so through [code mode](#code-mode) the model writes a snippet that sends code to Executor. Add `?mode=passthrough` to the URL to get four plain tools in its place:

| Tool | What it does |
|---|---|
| `integrations` | Lists your connected accounts |
| `skills` | Lists or reads Executor's guides |
| `search` | Finds a service's tools, with their IDs and input schemas |
| `invoke` | Calls one tool by its ID |

The model can then call them from a snippet like any other server's tools. Caudra asks before an `invoke` as it does for any MCP tool call. `/mcp` suggests this option for an Executor server whose URL lacks it.

```toml
[mcp.executor]
url = "https://mcp.executor.sh/mcp?mode=passthrough"
```

### Home Assistant

Home Assistant serves MCP on two endpoints:

| Endpoint | Tools | Account |
|---|---|---|
| `/api/mcp/assist` | The Assist API: intents and live context | Any user |
| `/api/mcp` | The LLM APIs chosen in the integration | Administrator, when the integration requires one |

```toml
[mcp.home]
url = "http://homeassistant.local:8123/api/mcp/assist"
```

An intent's card shows Home Assistant's reply, the devices it acted on, and the ones that failed. `GetLiveContext` shows the exposed entities as a table of name, domain, state, and area. Home Assistant marks `GetLiveContext` read-only, so it works in plan mode.

A call whose `domain` argument names `lock`, `alarm_control_panel`, `cover`, or `valve` always asks, even with an allow rule, in Auto mode, and under autopilot. Only [YOLO mode](/docs/permissions/#yolo-mode) runs it without asking. Calls without a `domain` follow your normal rules.

## Project server trust

Caudra separates server startup trust from tool-call permissions.

Project stdio servers do not start until you review them. Project HTTP servers also wait for plaintext HTTP, URL credentials, failed DNS resolution, or any resolved private or reserved address. A trust decision cannot start or persist until DNS succeeds. Public HTTPS addresses connect normally. Caudra pins the reviewed DNS result for the process, so a later DNS answer cannot redirect that connection into a private network. Global user configuration and ACP-provided runtime servers are trusted for startup.

Open `/mcp` to review a server waiting for trust. The picker shows the command or URL, config source, and environment or header names. Values remain hidden.

| Key | Action |
|---|---|
| `o` | Connect once for this process |
| `p` | Confirm trust for this exact configuration and project |
| `r` | Confirm rejection and disable the server |

Persistent trust is stored in the user state directory using the canonical project, server name, and SHA-256 configuration digest. Changing the command, arguments, environment, URL, headers, or OAuth client configuration requires review again. The digest covers values after `{env:NAME}` and `{file:PATH}` references expand, so a global server that needs review, such as a local stdio server in a remote workspace, asks again when a variable or file it reads changes.

MCP and OAuth HTTP requests do not follow redirects. OAuth discovery and token endpoints are resolved and pinned too. A private OAuth endpoint is accepted only on the reviewed MCP origin.

Print, SDK, and ACP sessions fail with an actionable error when project startup trust is still pending. Review the exact configuration in the TUI with `/mcp`, then retry the non-interactive client.

## Runtime toggling

Open the MCP picker with `/mcp` to turn servers on or off. Caudra saves changes to the project or global config file that defined the server.

A [hub that manages](/docs/serve/#manage-a-node) the machine can change the servers of its global `mcp.toml` from the web too. See [Manage servers from the web](#manage-servers-from-the-web).

A running server's row reads like `stdio · 12 tools via code as my_server`. The model reaches its tools through the `code` tool, and `as` names the [namespace](#naming-and-namespacing) to call when it differs from the server name.

Select a running server to see what it reported when it connected: its name and version, the protocol version, the features it offers (resources, completions, and list changes), and the first lines of its [instructions](#server-instructions). A [recognised server](#recognised-servers) shows its kind beside its name.

## Status

| Status | Meaning |
|--------|---------|
| Connecting | Waiting for the server to come up |
| Running | Tools available |
| AwaitingTrust | No connection attempted. Review with `/mcp` |
| Disabled | Off in config or toggled off in UI |
| Failed | Error shown in UI |
| NeedsAuth | Waiting for OAuth (see below) |
| Refused | Signed in, but the server refused access (see [OAuth](#oauth)) |

If one server fails, the rest still work.

## OAuth

Some HTTP servers need auth. When that happens, Caudra opens your browser to log in. Other servers keep working while you authenticate. Tokens refresh on their own. If you change the server URL, you log in again.

```bash
caudra mcp auth <server-name>     # manually trigger auth
caudra mcp logout <server-name>   # remove stored tokens
```

`caudra mcp auth` checks that the server accepts the stored sign-in, and signs in again when it does not, so you can switch accounts. A server can also turn a valid account away, as Home Assistant's `/api/mcp` does for a user who is not an administrator. When a fresh sign-in is still refused, the command fails, and `/mcp` shows the server as Refused instead of asking you to sign in again.

Before the login, Caudra asks the server where its authorization server is and finds that server's metadata, as the MCP authorization spec describes. Metadata that names a different issuer than the one asked for is rejected, and so is a server that does not support S256 PKCE. Authorization servers may use plain HTTP only on loopback or on the MCP server's own origin, such as a home server at `http://homeassistant.local:8123`.

Caudra then picks the OAuth client in this order:

1. The static client you set as `oauth` for the server.
2. The client this authorization server gave Caudra at the last login.
3. Caudra's client metadata document at `https://caudra.ai/oauth/client-metadata.json`, when the server supports client ID metadata documents. The server fetches that file to check the redirect URI, so it must be able to reach caudra.ai. The file lists the callback port 19876. When that port is busy, Caudra listens on another, which only servers that allow any loopback port accept.
4. A new client from dynamic client registration, when the server offers it. Its redirect URI has a path of its own for each server, `/mcp/oauth/callback/<id>`, where the ID comes from the server's name and URL. The next login reuses this client while the redirect URI stays the same.

The redirect must name the issuer the login started with. Caudra compares the `iss` parameter to the issuer exactly, so `https://auth.example.com` and `https://auth.example.com/` differ. When the authorization server advertises `iss`, a redirect without it is refused. Many MCP authorization servers send no `iss`. With those, a code pasted into another server's login fails the exact path match when the client came from dynamic registration. Logins through Caudra's client metadata document or a static client share one redirect URI, so there only the login's own `state` ties a code to its server.

A server that offers neither, or that cannot reach caudra.ai, needs a client you registered yourself, such as your own app on its platform. Add it as `oauth` in the server table, or as a `[mcp.NAME.oauth]` table:

<!-- caudra-docgen:mcp-oauth -->

| Field | Type | Default | Max | Description |
|-------|------|---------|-----|-------------|
| `client_id` | string | required | - | The client ID of the app you registered with the server |
| `client_secret` | string | unset | - | The client secret, for a confidential client. It is stored as plain text unless the global file reads it with `{env:NAME}` from your environment or with `{file:PATH}` from a file |
| `callback_port` | integer | unset | 65535 | Pin the loopback port of the redirect URI, so you can register the URI in advance. Unset tries the default port, then any free port, so the URI can change between runs |
| `callback_path` | string | `/mcp/oauth/callback` | - | The path of the redirect URI. It must start with `/` |
| `callback_hostname` | string | `127.0.0.1` | - | The host name of the redirect URI, such as `localhost` when the server registered that form. The listener still binds to 127.0.0.1 |

<!-- /caudra-docgen:mcp-oauth -->

Set `callback_port` when the server only accepts exact redirect URIs. Otherwise Caudra falls back to its default port, then to any free port, so the redirect URI changes between runs. Set `callback_path` when the server registered a different path, such as `/callback`. Set `callback_hostname` to `localhost` when the server registered the hostname instead of the IP address. The listener still binds to 127.0.0.1.

### Headless machines

On a machine without a browser, such as a dev server over SSH, run `caudra mcp auth <server-name>`. Caudra prints the login URL. Open it on your laptop and log in. The browser opens a `http://127.0.0.1:19876/...` page that fails to load. Copy that full URL from the address bar and paste it into the terminal to finish the login. The query alone is refused. The scheme, host, port, and path must match the redirect URI exactly, including any trailing slash.

## Manage servers from the web

With the experimental [web server](/docs/serve/), a machine's **MCP** tab lists the servers of its global `mcp.toml` and changes them. It works on the server's own machine and on each node the server [manages](/docs/serve/#manage-a-node). **Add** takes a remote server by its URL, or a command the machine runs. Each server's menu holds **Edit**, **Turn on** or **Turn off**, **Reconnect**, **Sign in** or **Sign out**, and **Remove**. The sessions that run on the machine apply each change at once. Header values, variables, and client secrets go to the machine and never come back to the page. The tab also shows the servers a hub lends the machine and the servers of its projects, which it never changes. [Node MCP servers](/docs/serve/#node-mcp-servers) describes the tab and its API.

A stdio server added from the web runs its command on the machine as your user. Outside a remote workspace, it starts without review, as any global server does.

### Sign in from the web

**Sign in** on a remote server opens a dialog. **Open the sign-in page** opens the authorization server's page in a new tab. After you sign in there, it sends the browser to the redirect URI, an address on `127.0.0.1` that usually fails to load. Copy the full address from the address bar, paste it into **Address you landed on**, and choose **Finish sign-in**. The dialog shows how the address starts.

The scheme, host, port, and path must match the redirect URI exactly, and a trailing slash counts. With a client from dynamic client registration, the path ends in the server's own ID, as in `/mcp/oauth/callback/<id>`. The query alone is refused. The tokens stay on the machine. When the sign-in expired, used its code already, or the server changed since it began, choose **Start again**.

Paste only the address from a sign-in you started. As on a [headless machine](#headless-machines), a sign-in through Caudra's client metadata document or a static client shares one redirect URI with other servers, so only the sign-in's own `state` ties a pasted code to its server.

A server that sends its own `Authorization` header offers no **Sign in**. For a server whose URL holds a user name, password, or query, or reads `{env:NAME}` or `{file:PATH}`, run `caudra mcp auth` on the machine instead. A sign-in from the browser would show the address that a reference reads, so the page says to run the command in place of **Sign in**.

## Servers from a hub

A hub can lend remote servers from its own global `mcp.toml` to the nodes it [manages](/docs/serve/#manage-a-node), so you add a server and sign in to it once. Choose the nodes on the hub's **MCP servers** page, as [Hub MCP servers](/docs/serve/#hub-mcp-servers) describes. Lending is part of the experimental web server.

### What a hub lends

A hub lends a remote HTTP server whose URL has `http` or `https`, a host, and no user name, password, query, or fragment. Lending works for a server with any of these sign-ins:

- None.
- Up to 16 headers, whose values are written out or read `{env:NAME}` or `{file:PATH}`.
- OAuth. The hub signs in once, and every node that gets the server uses that one sign-in.

The hub reads a header's `{env:NAME}` or `{file:PATH}` again each time a node asks for the value. `{env:NAME}` reads the environment of the `caudra serve` process on the hub, then the `.env` beside the hub's global `mcp.toml`. Change the variable or the file, and each node gets the new value the next time it asks, within 15 minutes. When a reference reads nothing, because the variable is not set or the file is missing, unreadable, or larger than 1 MiB, the hub lends nothing for the server. Its **MCP servers** page names the header and never shows the value. A value read this way must pass the same checks as one written out.

A URL can read `{env:NAME}` or `{file:PATH}` too. The hub reads it again about every 15 seconds and sends each node the URL it read. The node connects to it with the same checks as any lent server, but never shows it or writes it to a log, and its **MCP** tab says **Address hidden by the hub**. An error from such a server shows only its HTTP status and a known JSON-RPC code, never the server's own words, which could repeat the address. An **always allow** for one of its tools names the hub's mark of the address, never the address itself. The hub's **MCP servers** page shows the URL as `mcp.toml` writes it. When the variable or the file changes, nodes drop the server and take it back at the new URL. When the reference reads nothing, the hub keeps the server to itself until it does.

The hub keeps these servers to itself, and its **MCP servers** page says why:

- A stdio server. Its command runs only on the machine whose `mcp.toml` holds it. Add it on each node's **MCP** tab instead.
- A server whose URL reads `{env:NAME}` or `{file:PATH}` that the hub cannot read now.
- A server that sends headers and signs in with OAuth too.
- A server with a header that the MCP transport sets itself, such as `Host` or `Content-Length`, a header value that HTTP cannot carry, or headers too long for one link message.

`enabled` in the hub's `mcp.toml` says only whether the hub's own sessions run a server. The hub lends a server that is off to every node it is assigned to, and signs in to it and renews that sign-in as for one that is on. To use a server only on nodes, turn it off for the hub and assign it to the nodes. In **Manage nodes…**, clear **This hub** and check the nodes.

A server counts as signing in with OAuth when it has a static `oauth` client or the hub holds a sign-in for it. A server that registers its own client counts as one with no sign-in until the hub signs in to it, so sign in on the hub before you lend it.

### Lent servers on a node

A node holds what the hub lends in memory only, never in its own `mcp.toml` or state directory. Its sessions run each lent server beside their own, under the name the hub gives it, while the node's link to the hub is up. When the link drops, every session stops the hub's servers, and they start again when the link returns. The node drops a server when you take it off the node, revoke the node, or the node hands management to another hub. A node takes at most 8 servers from a hub.

The node sends to a server that signs in only with a credential the hub lends it over the link, and sends nothing while the hub refuses one. It holds header values for up to 15 minutes, then asks again. For OAuth, the hub lends an access token and never its refresh token, and only the hub renews the sign-in. The node stops sending an access token shortly before it expires. When the server turns a token away, the node asks the hub for a new one once. While the hub is signed out of a server, sessions on its nodes show the server as Failed and say that the hub is signed out.

Signing the hub out of a server deletes the hub's tokens, and its nodes drop the access tokens they hold. Caudra revokes nothing at the provider, so an access token a node got stays valid there until it expires. To cut off access sooner, revoke Caudra's access in your account at the provider.

A node sends to a lent server only at a public address, over HTTPS, and without a proxy. Set `allow_private = true` on the server in the hub's `mcp.toml` to let nodes reach it over plain HTTP, at a loopback, private, or link-local address, or through a proxy. Without it, a node whose proxy settings route the server through a proxy refuses the server, because the proxy looks up the host again where the node cannot check the address. A node refuses a server that signs in with what the hub lends over plain HTTP through a proxy even with `allow_private`, because the proxy could read the credential. Sessions on the hub itself ignore `allow_private`.

When a lent server has the name of a server in the node's global `mcp.toml`, the node refuses the lent one and keeps its own. The hub's **Manage nodes…** dialog and the node's **MCP** tab say so. Rename one of the two to lend it. A project server with the name of a lent server does not run. The lent server runs in its place, and `/mcp` shows an error that names the project file.

A lent server never counts as a [recognised server](#recognised-servers), whatever name it reports, so the tools it marks read-only gain nothing in plan mode or read-only agents.

## Resources

A server can offer resources: documents, records, files, and other context to read rather than call. Caudra lists the resources and resource templates of each server that offers them when it connects. A template, such as `repo://{owner}/{name}/issues`, describes a family of URIs.

Mention a resource in a message as `@server:uri`, for example `@docs:guide://install`. Typing `@` lists the resources and templates of running servers beside your project's files, each with its title. Choosing a template types its fixed start. When the server offers completions, its suggestions for the part you are typing join the list. Caudra waits until you pause typing for 150 ms before it asks.

A mention resolves only when its server is running and the URI is one the server listed or one a template describes. Anything else stays plain text, as a path that does not exist does. When a resource mention and a file have the same spelling, the resource wins.

When you send the message, Caudra reads the resource and adds it ahead of your message, the way it adds a [mentioned file](/docs/context/#mention-a-file-with): text inline, and an image as a real image when the model supports vision. Anything else becomes a line with its type and size. Resource text shares the per-turn budget of mentioned files, and text past it is cut with a note.

The model reads resources from a snippet in [`code`](#calling-tools): `await mcp.resources(server)` lists the resources and templates a server offers, and `await mcp.read_resource(server, uri)` reads one. `mcp.servers()` says which servers offer any. Reading works in plan mode and in [read-only agents](/docs/permissions/#read-only-agents). It asks first, and the prompt offers to always allow reads from that server for the conversation, the project, or every project.

## Prompts

MCP servers can expose prompts (reusable message templates). Caudra shows them as slash commands in the command palette: `/server:prompt-name`. Type `/` to filter.

```
/github:create-pr           # no arguments
/analytics:report monthly   # one argument
/review:code src tests      # multiple, positional
```

Skip a required argument and Caudra shows a usage hint. Prompts are fetched when a server starts or reconnects. Editing the server in `mcp.toml` restarts it, and so does turning it off and on in `/mcp`.

When the server offers completions, typing an argument shows the server's suggestions for it, up to 100. Caudra asks once you pause typing for 150 ms, and sends the arguments you already typed with the question. `Up` and `Down` move through the suggestions, `Tab` takes one, and `Enter` runs the command as typed.

A prompt's messages keep their text, their embedded text resources, and their images. An image in a message from you reaches the model as a real image when the model supports vision. Other content becomes a line with its type and size.

## Protocol versions

Caudra supports MCP `2026-07-28` and the older protocol that starts with `initialize` (`2025-11-25` and `2025-06-18`), so servers built on either work. When it connects, Caudra asks the server which versions it supports. If the server does not answer, Caudra uses the older protocol. The choice lasts for the connection, so a server that upgrades gets the newer protocol the next time Caudra connects.

Some parts of MCP are deprecated or have no use in Caudra, and Caudra never tells a server it supports them:

| Feature | What Caudra does |
|---|---|
| Roots | Refuses the request |
| Sampling | Refuses the request |
| Logging | Writes the server's log messages to `caudra.log` at debug level |
| HTTP+SSE transport (`2024-11-05`) | Not supported. Use a server's Streamable HTTP endpoint |
| Dynamic client registration | Used only when an authorization server offers no other way to get a client (see [OAuth](#oauth)) |
