---
title: "MCP (Model Context Protocol)"
description: "External tool servers over stdio or HTTP."
---

Caudra connects to external tool servers over MCP using stdio or HTTP.

A stdio server runs locally without a sandbox. Tool permissions control calls after startup. They cannot confine the server process.

## Configure MCP servers {#configuration}

Add each server under `[mcp.NAME]` in `mcp.toml`.

| Scope | File | References |
| --- | --- | --- |
| Global | `~/.config/caudra/mcp.toml` | `{env:NAME}` reads your [environment or global `.env`](/docs/configuration/#environment-variables). `{file:PATH}` reads a [file](/docs/configuration/#values-from-files). Both keep tokens out of `mcp.toml`. |
| Project | `.caudra/mcp.toml` | A single environment or file reference prevents the whole file from loading. A project server replaces a global server of the same name. |

Keep the tokens of a project's stdio servers in `.caudra/.env`, which Git should ignore. Each of these servers gets all variables in it, and no other server gets any. A value under `environment` in `mcp.toml` wins.

The TUI [applies edits](/docs/configuration/#add-an-mcp-server) while it runs. The model sees new tools in its next [server list](#the-server-list).

- Caudra starts new servers, even the first one, and stops removed or disabled servers. It restarts servers with changed definitions and keeps other connections open.
- If a file fails to load, Caudra keeps its last working servers and shows the error in `/mcp`.
- A changed project server that needs [review](#project-server-trust) waits in `/mcp`. Select `[review MCP]` in the status bar to open it.

### Stdio

Set `command` to the program and its arguments for a local MCP server.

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

Set `url` to the remote MCP endpoint and `headers` to any headers it requires.

```toml
[mcp.analytics]
url = "https://mcp.example.com/mcp"
headers = { Authorization = "Bearer {env:ANALYTICS_TOKEN}" }
```

If Caudra cannot get an [OAuth](#oauth) client automatically, supply a static client:

```toml
[mcp.acme]
url = "https://mcp.acme.example.com/mcp"
oauth = { client_id = "acme-client", client_secret = "s3cret", callback_port = 3118, callback_path = "/callback", callback_hostname = "localhost" }
```

### MCP server options {#all-options}

Each `[mcp.NAME]` table takes either `command` for stdio or `url` for HTTP.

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

Start `mcp.toml` with `version = 2`. See [Config file versions](/docs/configuration/#config-file-versions).

- Without `version`, Caudra reads the file as version 1 and upgrades it on load. The upgrade comments out the retired top-level `defer_tools` and per-server `always_load` keys.
- If the version is too new, Caudra shows an error and starts no servers from that file.

## Code mode

The model calls MCP tools from JavaScript or TypeScript in [`code`](/docs/code/), the same tool it uses for computation and history search.

```ts
const issues = await github.list_issues({ owner: "caudra", repo: "caudra" });
return issues.filter((issue) => issue.comments > 10).map((issue) => issue.title);
```

A snippet can filter, join, or summarise 500 issues down to three lines. Only printed and returned values reach the model on success.

- `code` stays available in every session, including plan mode and sessions without servers.
- MCP tool definitions stay out of model requests, so a server that ships more than 100 tools costs no definition tokens. Connecting, reconnecting, failing, or changing tools leaves the definitions and system prompt unchanged. This protects the [prompt cache](/docs/configuration/#the-prompt-cache) against a full-price reread of the conversation.

### The server list

The model sees available tools in a `# MCP servers` [reminder](/docs/context/#what-caudra-writes-on-your-behalf) in the conversation. See [an example](/docs/configuration/#add-an-mcp-server).

| Part | Contents |
| --- | --- |
| Header | Tool count when connected, `connecting`, `awaiting trust`, `needs login`, or `failed` with the error. |
| [Instructions](#server-instructions) | The server's guidance below its header. |
| Tools | One TypeScript signature per line with the first sentence of the description. |
| Coverage | The list says whether it is complete. For a header like `showing 40 of 117 tools`, use `mcp.search()` to find the rest. |

The list targets about 2,000 tokens. Every server keeps its header and instructions. Servers share the remaining space so a large server cannot crowd others out.

- Caudra repeats the list only when its text changes or after compaction. When you disable the last server, a reminder tells the model to disregard the list.
- Each agent has its own list. `agent.disabled_tools` and [profile](/docs/system-prompts/#choose-tool-availability) settings of `disabled` hide tools and block calls.
- [Read-only agents](/docs/permissions/#read-only-agents) see read-only tools from [recognised servers](#recognised-servers) and tools you [vouch for](/docs/permissions/#vouching-for-plugin-and-mcp-tools).
- In plan mode the main agent keeps its full list. Caudra refuses disallowed calls when they run.

### Calling tools

In `code`, call an MCP tool with `await server.tool({ ... })` and one object of arguments. Calls start immediately, so `Promise.all` runs independent calls together.

```ts
const [issue, pulls] = await Promise.all([
  github.get_issue({ owner: "caudra", repo: "caudra", issue_number: 42 }),
  github.list_pull_requests({ owner: "caudra", repo: "caudra" }),
]);
return { title: issue.title, open_pulls: pulls.length };
```

A run allows up to 8 simultaneous calls and 100 total. Use `help("github")` to list one server's tools and signatures.

| Function | What it returns |
|---|---|
| `await mcp.search(query, { server, limit, offset })` | The connected tools that match `query`, best first, with their exact signatures and full descriptions. It finds tools the list leaves out. `limit` defaults to 10 and goes up to 50 |
| `await mcp.servers()` | Every enabled server, with its state, tool count, and whether it offers resources |
| `await mcp.resources(server)` | The [resources](#resources) and resource templates a server offers |
| `await mcp.read_resource(server, uri)` | The contents of one resource |

A snippet is the body of an async function. The [JavaScript runtime](/docs/code/#the-javascript-runtime) has no file system, network, or timers.

### MCP results and errors {#results-and-errors}

Caudra [type-checks](/docs/code/#type-checking) snippets against the input schemas of all reachable tools before making any calls.

- An unknown tool or a missing, extra, or mistyped argument stops the run with a line and column number.
- An output schema gives the result a type too.

| Server response | What the snippet receives |
| --- | --- |
| `structuredContent` | The structured value, in preference to text |
| Text | A parsed JSON object or array, otherwise the text itself |
| Multiple content blocks without `structuredContent` | A list |
| Image or audio block | An object with type, MIME type, and size. The media data stays out of the model request. |
| Server error, disconnected server, or result over 8 MiB | `Error` |
| You decline, plan mode or a read-only agent blocks the call, or the tool is disabled | `PermissionError` |

A snippet can catch either exception and continue. Stopping the turn cancels the run and outstanding calls. Earlier calls keep their effects.

When a run fails, the model sees the reason and every call with its outcome. Names match the snippet, such as `my_server.get_sum`, so the model can check before repeating a call.

### Decisions and reranking

With an active [decision endpoint](/docs/providers/#decision-endpoints), a snippet can judge server results before the model sees them. `decisions.decide()` gives typed answers about one item. `decisions.rerank()` keeps relevant candidates, best first.

```ts
const issues = await github.list_issues({ owner: "caudra", repo: "caudra", state: "open" });
const titles = issues.map((issue) => issue.title);
const ranked = await decisions.rerank("crashes when saving a file", titles, { threshold: 0.5, top_k: 10 });
return ranked.map((entry) => issues[entry.index].number);
```

Both [decision helpers](/docs/code/#decisions-and-reranking) belong to `code` and work without MCP servers.

### Variables between runs

A snippet's variables last one run. To fetch once and filter later, save the result with [`store(key, value)`](/docs/code/#variables-between-runs) and retrieve it with `load(key)`.

### Where snippets run

Snippets [run locally](/docs/code/#where-snippets-run) and wait for servers still making their first connection. Each server call gets the same permission check as a direct call.

### Servers with a code mode of their own

Some MCP servers take code as input, so the model writes a snippet that generates another snippet. To expose plain tools instead, edit the URL yourself.

| Server | Append to the URL |
| --- | --- |
| Cloudflare at `mcp.cloudflare.com` | `?codemode=false` |
| [Executor](#executor) | `?mode=passthrough` for tools including `search` and `invoke` |

### Sessions from earlier versions

Sessions from before code mode resume and send messages as before. Calls using `server__tool` fail with a message that directs the model to `code`.

## Naming and namespacing

Use the configured server name and original MCP tool name in [permission rules](/docs/permissions/rules/#mcp-tool-calls), `agent.disabled_tools`, and profiles, as in `github.list_issues`.

Server names allow ASCII letters, digits, and hyphens. Dots and built-in tool names are invalid. In `code`, servers are namespaces and tools are methods. The [server list](#the-server-list) and `mcp.search()` show the names to call.

| Name in `code` | Rule | Example |
| --- | --- | --- |
| Server or tool | Replace each character outside ASCII letters, digits, and `_` with `_`. Prefix a leading digit with `_`. | `my-server` becomes `my_server` |
| Server named after a JavaScript or TypeScript keyword | Append `_`. | `class_`, `delete_` |
| Server named after a global, helper, former helper, or module | Append `_` for names such as `JSON`, `Math`, `help`, `store`, `load`, `console`, `search`, `rerank`, `history`, or `image`. | `history_` |
| Tool named after a keyword | Keep the keyword. | `github.delete` |
| Names that become identical | Add `_2`, then `_3` in name order, regardless of connection order. | `get_sum_2` |

By default, generic MCP approvals cover only the exact input. Review shows the complete validated JSON. Approval applies to the configured server, tool definition, and current connection. Reconnecting or changing the tool definition invalidates that approval even if the name stays the same.

## Results in the transcript

The `code` card shows a numbered snippet with TypeScript highlighting, then a live `server › tool` row per call. Rows show status and use permission names, so `my_server.get_sum` appears as `my-server › get-sum`. Printed output, the return value, and any reason the snippet stopped appear below.

Open a row to inspect the call. The card keeps up to 64 KiB of the result. The snippet receives the full result regardless of the view.

| Card detail | What appears |
| --- | --- |
| Header | `server › tool` with short arguments, result size, and estimated tokens, such as `JSON · 128 lines · ~3.2k tokens`. A server-supplied title replaces the tool name. |
| Progress | Server updates beside the label, such as `3/10 · indexing`. |
| Code | Numbered, highlighted code above the result. Caudra shows `code`, `script`, `source`, `program`, `sql`, `command`, or `cmd`, otherwise the longest multiline string. The key or text determines the language. |
| Other arguments | Below the code, with multiline strings as plain text under their names. |
| Result blocks | Indented, coloured JSON for a complete object or array, Markdown for other text, and labelled rows with type and size for images, audio, and resources. |
| [Server questions](#server-questions) | Each question, answer, and who answered. |
| Server marks an error | A failed card. The call throws `Error` with the server's text. |
| Output schema mismatch | A warning on the card and in the log. The call succeeds. |

MCP cards open with all arguments and results, without a row limit, even for read-only calls. They stay open after newer calls.

- In the auto `/view`, click to fold a card to its header or reopen it. [Recognised servers](#recognised-servers) also open in full as rows of `code` and `batch` cards.
- Compact view and `ui.always_collapsed` fold cards and rows to one line.
- [Executor](#executor) and [Home Assistant](#home-assistant) have custom cards. These and cards with `structuredContent` missing from the text offer `click for raw`.
- Raw view opens JSON objects and arrays as trees. Click a `{` or `[` row to fold or open it. Other text appears verbatim, followed by `structuredContent` under its name.
- Choose `click for the card` to switch back. Changing `/view` preserves the choice.

### Long calls

`timeout` sets how long an MCP call can go without a response. Each progress update restarts the wait, up to 10 times `timeout` for the whole call. The wait pauses while a question needs your answer.

| Event | Result |
| --- | --- |
| You stop the run | Caudra cancels the call and tells the server. |
| Connection drops during a list, a read, or a tool marked read-only or idempotent | Caudra retries once. |
| Connection drops during another tool call | Caudra avoids repeating the effect and reports `connection lost; the call's outcome is unknown`. |

When the server announces changes to tools, prompts, or resources, Caudra refreshes the lists, up to 64 pages each. The model gets updates in its next [server list](#the-server-list). Caudra skips tools whose input schema uses `$ref` to another document and logs the reason.

## Server questions

An MCP server can ask for input during a tool call. This is called elicitation. The question form shows the server name and message.

| Request | How to answer |
| --- | --- |
| Form | Enter text, a number, yes or no, or one or more choices. Defaults appear automatically. You can skip optional fields. Caudra checks length, range, and formats such as email, URI, date, and date-time before you review and submit. |
| Link | Check the full address and highlighted host. Caudra warns about lookalike characters. Only `Open in browser` opens the address, for example to sign in. Caudra never fetches it. |

Submit to accept, press `F3` to decline, or press `Esc` to tell the server you cancelled. The form closes if the server withdraws the question or the call ends. Stopping the run cancels the call too.

| Session | Who answers |
|---|---|
| TUI | You, including questions from a subagent's call |
| ACP | The client, when it supports form or URL elicitation. Otherwise Caudra declines |
| Print and SDK | Nobody. Caudra tells the server it cannot ask, and declines a question from a server on the older protocol |

[Autopilot](/docs/autopilot/) can answer forms, but only from the main agent's calls. You can always answer first. The following requests wait for you:

- Links and [Executor](#executor) questions.
- Forms without fields or with a field that resembles a password, token, API key, or other credential.
- Forms where autopilot's answer breaks the server's limits. Caudra never sends that answer.

## Server instructions

Each server can provide up to 4096 bytes of guidance in the [server list](#the-server-list). Caudra cuts longer instructions and updates the list when a server connects or changes its instructions, leaving the system prompt intact.

## Recognised servers

Caudra recognises servers by the names they report on connection. Any server can claim a name, so [your rules](/docs/permissions/rules/#mcp-tool-calls) still apply.

- Only tools the recognised server marks read-only gain access in plan mode and [read-only agents](/docs/permissions/#read-only-agents).
- In Ask mode these tools still prompt at low risk. You can always allow the tool with any arguments.
- To grant the same read access to an unrecognised server's tools, [vouch for them](/docs/permissions/#vouching-for-plugin-and-mcp-tools) in your global `permissions.toml`.

### Executor

Executor runs code against connected services. Its card shows the code above the result, an error, or the action awaiting approval. Logs appear dimmed and fold after eight lines.

| Approval mode | What happens |
| --- | --- |
| Native (recommended) | Add `?elicitation_mode=native` to the URL. Executor asks you a [server question](#server-questions) directly. Autopilot never answers it. |
| Model (default) | Executor pauses and asks the model to call `resume`. Accepting always prompts you with the pending action, even with an allow rule, in Auto mode, or under autopilot. Normal rules apply to declining and cancelling. |

```toml
[mcp.executor]
url = "https://mcp.executor.sh/mcp?elicitation_mode=native"
```

`/mcp` suggests native approval in model mode. It also suggests `?mode=passthrough` when absent. This option replaces Executor's code tool with four plain tools that snippets can call directly:

| Tool | What it does |
|---|---|
| `integrations` | Lists your connected accounts |
| `skills` | Lists or reads Executor's guides |
| `search` | Finds a service's tools, with their IDs and input schemas |
| `invoke` | Calls one tool by its ID |

Caudra asks before `invoke` as for other MCP calls.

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

- Intent cards show Home Assistant's reply and which devices succeeded or failed.
- `GetLiveContext` lists exposed entities by name, domain, state, and area. Home Assistant marks it read-only, so it works in plan mode.
- A `domain` of `lock`, `alarm_control_panel`, `cover`, or `valve` always prompts, even with an allow rule, in Auto mode, or under autopilot. Only [YOLO mode](/docs/permissions/#yolo-mode) skips the prompt. Calls without `domain` follow normal rules.

## Project server trust

Startup trust controls whether a project server can start, independently of permission to call its tools.

```mermaid
flowchart TD
  Server{Project transport?} -->|Stdio| Review[Require trust in /mcp]
  Server -->|HTTP endpoint| DNS{DNS succeeds?}
  DNS -->|No| Wait[Await trust until DNS succeeds]
  DNS -->|Yes| Secure{HTTPS without URL credentials?}
  Secure -->|No| Review
  Secure -->|Yes| Address{Only public addresses?}
  Address -->|Yes| Start[Connect without review]
  Address -->|No| Review
```

Global and ACP-provided runtime servers have startup trust. For a project server, any private or reserved address requires review, including `localhost` and names ending in `.localhost`. Until DNS succeeds, Caudra cannot connect or save trust.

Open `/mcp` to check the command or URL, config source, and environment or header names. Values stay hidden. Variables from `.caudra/.env` have a line of their own.

| Key | Action |
| --- | --- |
| `o` | Connect once for this process. |
| `p` | Trust this exact configuration and server name for this project. |
| `r` | Reject and disable the server. |

For `p` and `r`, confirm with `Enter` or `y`, or cancel with `Esc`.

- Changes to the command, arguments, environment, URL, headers, or OAuth client require fresh review for servers that need trust.
- A new variable in `.caudra/.env` requires fresh review too. A new value for a variable that you reviewed does not, so a renewed token never asks again.
- Some variables, such as `PATH` and `NODE_OPTIONS`, decide what a server runs. Their new values need no review either, so trust such a server only in a repository whose later changes you trust too.
- The reviewed addresses stay fixed for this process. Later DNS changes cannot redirect the connection to a private network.
- MCP and OAuth HTTP requests reject redirects. Private OAuth endpoints must share the reviewed MCP origin.
- Print, SDK, and ACP sessions fail when startup review is pending. Review the configuration in the TUI with `/mcp`, then retry.

## Turn MCP servers on or off {#runtime-toggling}

Open `/mcp` and press `Enter` on a server to change `enabled` in the global or project file that defines it. A [managing hub](/docs/serve/nodes/#manage-a-node) can also [edit global servers on the web](#manage-servers-from-the-web).

- A row such as `stdio · 12 tools via code as my_server` gives the [namespace](#naming-and-namespacing) after `as` when it differs from the server name.
- Select a running server to see its reported name and version, protocol version, support for resources, completions and list changes, and the first lines of its [instructions](#server-instructions). A [recognised server](#recognised-servers) shows its kind beside its name.

## MCP server status {#status}

`/mcp` reports each server separately, so a failed server leaves the others available.

| Row detail | Meaning or next step |
| --- | --- |
| `connecting…` | Wait for startup. |
| `via code` | Tools are available. A running server without tools or prompts shows `no capabilities`. |
| `awaiting trust · review below` | No connection yet. [Review the server](#project-server-trust). |
| `disabled` | Off in config or in the UI. |
| `error: <message>` | The server failed. Check the displayed error. |
| `needs auth` | Run `caudra mcp auth <server-name>`. |
| `refused access · details below` | Signed in, but the server refused access. Check [account permissions](#oauth). |

## OAuth

For HTTP servers that require OAuth, Caudra opens your browser to sign in. Other servers keep working. Tokens refresh automatically. Changing the server URL requires another sign-in.

```bash
caudra mcp auth <server-name>     # manually trigger auth
caudra mcp logout <server-name>   # remove stored tokens
```

`caudra mcp auth` tests your saved sign-in and lets you sign in again if the server rejects it. You can then switch accounts. If the server still refuses access, the command fails and `/mcp` shows `refused access · details below` instead of prompting again. Check account permissions, such as administrator access for [Home Assistant](#home-assistant) at `/api/mcp`.

Authorization servers must support S256 PKCE. Plain HTTP works only on loopback or the MCP origin, such as `http://homeassistant.local:8123`.

| Client in order of preference | Requirements |
| --- | --- |
| Static client | Takes precedence when configured. A server that offers neither of the last two options, or cannot reach caudra.ai, needs one. Register your own app on its platform and set it as `oauth` in the server table or as a `[mcp.NAME.oauth]` table. |
| Saved client | Caudra reuses the client from the previous sign-in with the same authorization server and redirect URI. |
| Client ID metadata document | The server must support this option and reach `https://caudra.ai/oauth/client-metadata.json`. The registered port is `19876`. If busy, another port works only if the server accepts any loopback port. |
| Dynamic registration | Last option when offered. Each server gets its own redirect path, `/mcp/oauth/callback/<id>`. |

<!-- caudra-docgen:mcp-oauth -->

| Field | Type | Default | Max | Description |
|-------|------|---------|-----|-------------|
| `client_id` | string | required | - | The client ID of the app you registered with the server |
| `client_secret` | string | unset | - | The client secret, for a confidential client. It is stored as plain text unless the global file reads it with `{env:NAME}` from your environment or with `{file:PATH}` from a file |
| `callback_port` | integer | unset | 65535 | Pin the loopback port of the redirect URI, so you can register the URI in advance. Unset tries the default port, then any free port, so the URI can change between runs |
| `callback_path` | string | `/mcp/oauth/callback` | - | The path of the redirect URI. It must start with `/` |
| `callback_hostname` | string | `127.0.0.1` | - | The host name of the redirect URI, such as `localhost` when the server registered that form. The listener still binds to 127.0.0.1 |

<!-- /caudra-docgen:mcp-oauth -->

For an exact registered redirect URI, pin `callback_port`. Match the registered path and host with `callback_path` and `callback_hostname`, for example `/callback` and `localhost`.

### Headless machines

On a machine without a browser, such as a dev server over SSH, sign in to an MCP server with a browser on another machine.

1. Run `caudra mcp auth <server-name>` on the headless machine.
2. Open the printed URL on your laptop and sign in.
3. When the browser fails to load `http://127.0.0.1:19876/...`, copy the full address from the address bar.
4. Paste it into the terminal. The scheme, host, port, and path must match the redirect URI exactly, including any trailing slash. The query alone fails.

## Manage servers from the web

The [`MCP` tab](/docs/serve/node-settings/#node-mcp-servers) edits global `mcp.toml` on the [web server](/docs/serve/) machine or any [managed node](/docs/serve/nodes/#manage-a-node). Sessions on that machine apply changes immediately.

A stdio command runs as your user without review because the server is global.

| Control | Action |
| --- | --- |
| `Add server` | Enter a remote URL or a command to run on the machine. |
| Server switch | Turn the server on or off. |
| Server menu | Choose `Edit`, `Reconnect`, `Sign in`, `Sign in again`, `Sign out`, or `Remove` as available. |

Header values, variables, and client secrets go to the machine and never return to the page. Project servers and servers lent by a hub appear read-only.

### Sign in from the web

The `MCP` tab lets you sign in to remote servers while keeping tokens on the machine.

- A server with its own `Authorization` header offers no `Sign in`.
- If the URL includes a username, password, query, `{env:NAME}`, or `{file:PATH}`, the page directs you to run `caudra mcp auth <server-name>` on the machine instead. This keeps private addresses out of the browser.

Only paste the address from a sign-in you started. Static clients and metadata documents can share a redirect URI across servers.

1. Choose `Sign in`, then `Open the sign-in page`.
2. Sign in on the new tab. The redirect to `127.0.0.1` can fail to load.
3. Copy the full address. Match the start shown in the dialog exactly, including scheme, host, port, path, and any trailing slash. Dynamic registration adds a server ID to `/mcp/oauth/callback/<id>`.
4. Paste the address into `Address you landed on` and choose `Finish sign-in`. The query alone fails.

Choose `Start again` if the sign-in expired, the code was already used, or the server changed during sign-in.

## Servers from a hub

A [web hub](/docs/serve/hub/#hub-mcp-servers) can lend remote servers from its global `mcp.toml` to [managed nodes](/docs/serve/nodes/#manage-a-node). Add the server and sign in once, then choose nodes on `MCP servers`.

### What a hub lends

A hub can lend a server with an `http` or `https` URL and a host. The URL must omit usernames, passwords, queries, and fragments.

| Sign-in | Requirements |
| --- | --- |
| None | A server that registers its own client counts as unsigned until the hub signs in. Sign in before lending it if it needs OAuth. |
| Headers | Up to 16 literal or referenced values. No OAuth, transport headers such as `Host` or `Content-Length`, invalid HTTP values, or headers too large to send together. |
| OAuth | A static `oauth` client or a saved hub sign-in. All assigned nodes share the hub's sign-in. |

The hub reads `{env:NAME}` from its `caudra serve` environment, then the `.env` beside global `mcp.toml`. `{file:PATH}` reads a file. A reference reads nothing when the variable is unset or the file is missing, unreadable, or larger than 1 MiB.

| Reference | What changes on a node |
| --- | --- |
| Header | The hub reads it again each time a node asks for the value, so a changed variable or file reaches nodes without a restart. The value passes the same checks as a literal one. When the reference reads nothing, the hub lends nothing for that server, and `MCP servers` names the header without showing its value. |
| URL | The hub reads it again and sends nodes the new URL. Nodes drop the server and take it back at the new URL under the usual checks. When the reference reads nothing, the hub keeps the server to itself until it does. |

For a referenced URL, `MCP servers` shows the reference as written. The node receives the address but never displays or logs it.

- The node's `MCP` tab says `Address hidden by the hub`. Errors show only HTTP status and known JSON-RPC codes because server text can expose the address.
- An always-allow rule uses the hub's identifier for the address.

`MCP servers` explains why a server stays on the hub. A stdio server runs only where configured. Add it separately on each node's `MCP` tab.

`enabled` controls only the hub's own sessions. Even when off, the hub lends the server to assigned nodes and handles sign-in and renewal. For nodes only, open `Manage nodes…`, clear `This hub`, and select the nodes.

### Lent servers on a node

A node can use up to 8 servers from its hub and connects directly to each server with the credentials the hub lends.

```mermaid
flowchart TD
  Hub[Hub] -->|Server address| Node[Managed node]
  Hub -->|Headers or access token| Node
  Node -->|MCP calls| Server[Remote server]
  Hub -->|OAuth sign-in and renewal| Auth[Authorization server]
```

Sessions use the hub's names alongside their own servers. Lent settings stay in memory, outside the node's `mcp.toml` and state directory.

| Event | What happens |
| --- | --- |
| Link drops | All sessions stop lent servers until the link returns. |
| Assignment ends, node is revoked, or management moves to another hub | The node drops the affected servers. |
| Hub refuses credentials | The node sends nothing to the server. While the hub is signed out, sessions on the node show the server as failed and say that the hub is signed out. |
| OAuth token expires or the server turns it away | The node asks the hub for a new access token. Only the hub holds the refresh token and renews the sign-in. |
| Hub signs out | The hub deletes its tokens and nodes drop access tokens. The provider still accepts unexpired tokens. To end access sooner, revoke Caudra in your provider account. |

Set `allow_private` on the server in the hub's `mcp.toml`. The hub's own sessions ignore it.

| Setting | Connections from nodes |
| --- | --- |
| `false` (default) | Public HTTPS addresses only. The node refuses routes through a proxy because it cannot check the address the proxy resolves. |
| `true` | Also permits plain HTTP, loopback, private and link-local addresses, and proxies. The node still refuses a server that uses lent credentials over plain HTTP through a proxy, because the proxy could read them. |

Name conflicts and permissions:

- The node's global server wins over a lent server. `Manage nodes…` and the node's `MCP` tab show the conflict. Rename either server to lend it.
- A lent server takes precedence over a project server. `/mcp` names the project file in the error.
- A lent server never counts as a [recognised server](#recognised-servers). Its read-only markings grant no access in plan mode or read-only agents.

## Resources

MCP resources are documents, records, files, or other context you can mention as `@server:uri`, such as `@docs:guide://install`.

1. Type `@` to see titled resources and templates from running servers beside project files. Caudra lists them when each server connects.
2. Select a resource or a template such as `repo://{owner}/{name}/issues`. A template inserts its fixed prefix. Servers that offer completions add suggestions for the part you are typing.
3. Send your message. Caudra reads the resource and inserts it before the message like a [mentioned file](/docs/context/#mention-a-file-with).

- A mention needs a running server and a listed URI or template match. Otherwise it stays plain text. A resource wins over a file with the same spelling.
- Inline text shares the per-turn file mention budget. Caudra cuts excess text with a note. Vision models receive images directly. Other content becomes a line with type and size.
- The model can [list and read resources in `code`](#calling-tools), including in plan mode and [read-only agents](/docs/permissions/#read-only-agents). Reads ask first. You can always allow reads from that server for the conversation, project, or all projects.

## Prompts

MCP prompts are reusable message templates available as `/server:prompt-name` in the command palette. Type `/` to filter.

```
/github:create-pr           # no arguments
/analytics:report monthly   # one argument
/review:code src tests      # multiple, positional
```

| Input | Result |
| --- | --- |
| Missing required argument | A usage hint appears. |
| Typing an argument | If the server supports completions, Caudra sends the arguments so far and shows up to 100 suggestions. |
| `Up` or `Down` | Move through suggestions. |
| `Tab` | Accept a suggestion. |
| `Enter` | Run the command as typed. |

Caudra fetches prompts when a server starts or reconnects. To fetch them again, edit the server in `mcp.toml` or turn it off and on in `/mcp`, which restarts it.

Prompt messages keep text, embedded text resources, and images. Vision models receive images in user messages directly. Other content appears as a line with type and size.

## Protocol versions

Caudra supports MCP `2026-07-28` and the older protocol versions `2025-11-25` and `2025-06-18`. Caudra uses the newer protocol when the server supports it and the older one otherwise. The choice lasts for the connection, so a server that upgrades gets the newer protocol the next time Caudra connects.

Caudra does not advertise support for these features:

| Feature | What Caudra does |
|---|---|
| Roots | Refuses the request |
| Sampling | Refuses the request |
| Logging | Writes the server's log messages to `caudra.log` at debug level |
| HTTP+SSE transport (`2024-11-05`) | Not supported. Use a server's Streamable HTTP endpoint |
| Dynamic client registration | Used only when an authorization server offers no other way to get a client (see [OAuth](#oauth)) |
