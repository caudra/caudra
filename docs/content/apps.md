---
title: "Apps"
description: "TypeScript tools with durable state that the agent writes, publishes, and calls."
---

An app is a set of tools that the agent writes in TypeScript and publishes. Every session can then call them through the [`code`](/docs/code/) tool:

```js
const { count } = await standup.add_note({ text: "ship the release" });
```

Each tool takes one input object and returns JSON. An app can do the following:

- Keep state that lasts across sessions and across new versions of the app.
- Call the web services its header names, with [secrets](#secrets-and-the-network) that Caudra adds for it.
- Call services you connected on the [`Integrations`](/docs/integrations/) page, with tokens it never sees.
- Call tools of your [MCP servers](#mcp-servers) and ask your [decision engine](#decisions) or [embedding endpoint](#embeddings).
- Ask a [model](#models) of your provider accounts for an answer that matches a schema.

Pick the tool that fits the job:

| Use | When |
| --- | --- |
| A plain `code` snippet | A one-off calculation |
| An app | A rule must hold every time, such as a checklist with limits, a tracker that refuses duplicates, or an API wrapper that always sends the right headers. The code enforces the rule, so the model cannot skip it. An app also runs with no session open, and can have a UI or a webhook. |
| A [hook](/docs/hooks/) | The work belongs to one session and acts only while that session is open |

Caudra installs the builtin `caudra-app-dev` skill. It teaches the agent the app format, the `ctx` API, and the test files, so you can ask for an app in plain words.

## How an app is made

You describe the app, and the agent builds, checks, and publishes it in a `code` snippet.

1. The agent writes a draft: a directory with `app.ts`, optional test cases in `tests/*.json`, and an optional [web UI](#app-uis) under `ui/`. To change a published app, `apps.checkout(name)` copies the active version into a scratch directory and returns the directory and the revision it copied. It copies a [bundled app](#bundled-apps) the same way.
2. `apps.validate(dir)` type-checks the draft and reports each problem with its file, line, and column.
3. `apps.test(dir)` runs the test cases offline, with a fixed clock and scripted answers for HTTP requests, connection and MCP calls, decisions, embeddings, and model calls.
4. `apps.try(dir, tool, input)` runs one read-only tool of the draft for real and records nothing.
5. `apps.publish(dir, { expected: revision })` makes the draft the active version if `revision` is still the active one. It also binds the [connections](#connections) and [MCP servers](#mcp-servers) the app asks for.

`apps.try` has these limits:

- It reads the installed app's state only when the draft has the installed app's name and could be published under it. Otherwise it starts from an empty state.
- It never gets secret values or reaches a connection, an MCP server, the decision engine, the embedding endpoint, or a model, so a call that needs one fails.

### Approve a publish

Caudra checks permission before publishing an app. The prompt shows the app's name, the version it replaces, a diff of `app.ts`, and any new access:

- a new web origin, secret, or tool
- a tool that may now write or delete
- a connection it did not have, or may now write to
- an MCP server or tool it did not have, or a tool that may now write
- the [decision engine](#decisions) or the [embedding endpoint](#embeddings)
- the [models](#models) of your provider accounts
- a new or changed [trigger](/docs/apps/triggers/)
- a new or wider directory its sessions may open in
- a session it may now message
- a new `on_commission_finished` handler

Publishing follows your [permission rules](/docs/permissions/) like any other write. YOLO, Auto, autopilot, and an allow rule that names the app skip the prompt, and a deny rule refuses the publish. Rolling back asks the same way.

### Revisions and rollback

Each published version is a revision, named by a digest of its files.

- Publishing fails when another revision became active since the agent read the app, so two sessions cannot overwrite each other.
- `apps.rollback(name, revision)` makes an earlier revision active again. It fails when another revision became active after you answered, or when the earlier revision expects an older state version than the app's state has.
- You can also [roll back from the web](/docs/apps/page/#roll-back-from-the-web).

## Call an app

Each published app is a namespace in the `code` tool, named after the app. Its tools are async methods with TypeScript types generated from their input schemas, so the agent sees what each tool accepts.

The management namespace `apps` has these calls:

| Call | What it does |
|---|---|
| `apps.list()` | The installed apps, with their revisions, tools, and what they may reach |
| `apps.checkout(name, revision?)` | Copies a revision, or a [bundled app](#bundled-apps), into a scratch directory to edit |
| `apps.validate(dir)` | Type-checks a draft |
| `apps.test(dir)` | Runs a draft's test cases offline |
| `apps.try(dir, tool, input?)` | Runs a read-only tool of a draft once, recording nothing |
| `apps.publish(dir, { expected?, connections?, mcp? })` | Makes a draft the active revision |
| `apps.rollback(name, revision)` | Makes an earlier revision active again |
| `apps.bind(name, role, connection)` | Moves a role to another connection of its service, an MCP role to a server as the server is now, or a messaging name to the session that holds it now |
| `apps.logs(name, { limit?, before? })` | The app's runs, newest first |
| `apps.call(name, tool, input?)` | Calls a tool by name |
| `apps.open(name)` | Opens the app's UI in the web pages connected to the session |

An app cannot take a name that a builtin module or a connected [MCP server](/docs/mcp/) already uses, and publishing refuses such a name. If an MCP server with the app's name connects later, the server keeps the name. `apps.list()` then marks the app as shadowed, and `apps.call` still reaches it.

## Bundled apps

The builtin pstack skill ships two apps as sources:

| App | What it does | Set up by |
| --- | --- | --- |
| `pstack/benny` | Polls a Slack channel for issue reports. It opens a session that triages each new report, and a session that reproduces each report that triage marked as a bug. | pstack's `pstack/automations/benny/FOR_AGENTS.md` page |
| `pstack/watch_pr` | Polls GitHub pull requests through your GitHub connection. It messages the session that watches a pull request when its checks, reviews, or merge state change. | pstack's babysit playbook |

To install a bundled app, the agent follows these steps:

1. `apps.checkout("pstack/benny")` writes the bundled app into a scratch directory as a draft. It returns the directory, and as `revision` the active revision of your installed `benny`, or `null` when you have none.
2. The agent puts your repository or session in place of the draft's placeholder, in its header and its tests.
3. The agent runs the tests and publishes the draft as your own app. Publishing asks you as it does for any app.

A new Caudra version changes the bundled source and never your installed app. To update, check the bundled app out again.

## App UIs

An app may have a web UI that `caudra serve` shows in a tab of the [web UI](/docs/serve/). The agent writes it as a React component in `ui/index.tsx`, with other `.ts` and `.tsx` modules beside it under `ui/`. The UI may import only these modules:

- `react` and `react/jsx-runtime`
- `@caudra/app-ui`, the components Caudra provides, drawn in the page's theme
- its own modules, as `./name.js` or `../name.js`

Publishing compiles each file and refuses a UI that imports anything else.

### Open an app UI

Open an app from `Apps` on [Home](/docs/serve/web-ui/#home) or the [Apps page](/docs/apps/page/). The `Apps` button at the foot of the sidebar lists apps with a UI and apps that need attention, including those in inner spaces. An app that needs attention opens on its own page.

The agent opens a UI with `apps.open(name)`:

- `apps.open` opens a tab in every web page connected to the session. It brings the tab to the front only in a page that shows that session.
- A second `apps.open` of the same app within 5 seconds opens nothing.
- A session of a [linked node](/docs/serve/nodes/) cannot open tabs.
- While `caudra serve` runs, `apps.open` returns the address of the app's own page, `/app/<name>`.

The tab's buttons reload the UI, show it full screen, and open that page in a new browser tab. When the app is published again, an open tab loads the new revision.

### What an app UI can reach

The UI runs in a sandboxed browser frame with an origin of its own. It cannot fetch from the network or read the page's storage, your credentials, or your session. It reaches the app only by calling the app's tools.

- The UI can navigate its own frame to another address. The tab then stops answering it and offers to reload the UI.
- Each frame address works once, so a copied address shows nothing.
- When the frame blocks something the UI tried, such as a form submission to an address, a network request, or a `confirm` dialog, the tab's error panel says what it blocked.

### Approve calls from an app UI

A tool that is not `read_only` asks you before it runs, in a dialog the page draws above the frame. The dialog shows the tool, its input, and the connections it uses.

| Answer | Effect |
| --- | --- |
| `Allow once` | Runs this call. |
| `Always allow for this app` | Runs this call and every later call of the tool, until the tool's declaration, the app's `uses`, the code in `app.ts`, or the connections bound to its roles change. A revision that changes only the UI keeps the approval. |
| `Decline` | Refuses the call, and the UI gets a `denied` error. |

- Your answer covers only what the dialog showed. If a role is bound to another connection or the app changes while the dialog is open, the page asks again.
- The rules in your global [permissions](/docs/permissions/) file apply to calls from a UI under the same `code` scope as a session's calls. A deny rule refuses the call with a `denied` error. An allow rule does not skip the dialog.
- Calls from the UI share the app's state and limits with calls from sessions, and the run log records them.

## Permissions

Each app tool call asks permission under the `code` tool, scoped to `app:<app>.<tool>`, such as `app:standup.add_note`. Your answer and your [permission rules](/docs/permissions/) apply to that scope.

- A tool marked `read_only` in its header never writes state and sends only GET and HEAD requests. Caudra enforces both.
- Plan mode and read-only sessions run only `read_only` app tools. They refuse publishing, rolling back, and every other app tool.
- A snippet calls each app at the revision it saw when it started, and the prompt names that revision. If the app is published again or rolled back while the snippet runs, or before a resumed snippet continues, the call fails without running.

## Apps and spaces

Every app belongs to one [space](/docs/spaces/), the one of the agent that published it first. Agents of other spaces do not know of it until you share it.

| The agent works in | What it may do with the app |
| --- | --- |
| The space of the app | Everything: call, change, publish, roll back and bind it |
| A space the app is shared with | Call it, open its UI, check out its source and read its logs |
| A space the app is shared with for reading | Check out its source and read its logs |
| Any other space | Nothing. An app published there under the same name is refused because the name is taken. |

- A call keeps to the [limits](/docs/spaces/limits/) of the app's space and to those of the caller. The caller's space pays for it.
- An app uses the secrets of its own space, whoever calls it.
- The app's UI, triggers and webhooks run in the app's space. A session that a trigger starts works there too, and opens only in a folder that the space may use.
- `caudra space share app <name> <space>` shares an app, and `caudra space move app <name> <space>` moves it. Move or share the secrets of the app too, because it no longer finds those that stay in the old space.

## Secrets and the network

An app reaches only the origins its header lists under `uses.http`.

- An origin must use HTTPS. Plain HTTP is allowed only for `localhost`, names under `.localhost`, and loopback or private IP addresses.
- Requests to loopback and private addresses, `localhost` included, fail unless you set `allow_private_network = true` under `[apps]`.
- A URL with a user name or password in it always fails.

An app can send a secret it declares under `uses.secrets` in a request header, but it can never read the value. Caudra looks up the value in this order:

| Caller | Where Caudra looks |
| --- | --- |
| A session | The session's [secrets](/docs/secrets/) if it works in the app's space, then `[agent.shell_env] set` and the secrets remembered there, then the environment Caudra started in |
| The app's UI and its triggers | `[agent.shell_env] set` of your global config and the secrets of the app's space, then the environment `caudra serve` started in |
| `apps.try` | Nowhere. It never sends secrets. |

Caudra replaces each secret value a call sent with `[secret:NAME]` in that call's result, error, logs, and run log entry, and in the response headers and bodies the app reads. It also catches the value written as a JSON string. It matches the exact value only, so an app that encodes or transforms a secret can still reveal it.

## Connections

An app can use the services you connected on the web UI's [Integrations](/docs/integrations/) page, such as Jira or GitHub. Caudra adds the connection's token to each request, and the app never sees it. Sessions reach your connections whether or not `caudra serve` runs.

The app's header names each connection it needs as a role, with the service the role expects:

```ts
uses: {
  connections: {
    tracker: "jira",
    code: { service: "github", write: ["POST"] },
  },
},
```

Every role may send GET and HEAD requests. A role may also send the methods it lists under `write`, once you allow them when the app is published.

### Call a connection

A tool reaches a role as `ctx.connections.<role>`:

```ts
const issue = await ctx.connections.tracker.issue("PROJ-7");
const mine = await ctx.connections.tracker.search("");
const response = await ctx.connections.code.request("POST", "repos/octo/hello/issues/1/comments", {
  json: { body: "Looks good" },
});
```

| Method | What it does |
| --- | --- |
| `issue(key, { repo })` | Reads one issue from an issue tracker |
| `search(query, { cursor, repo })` | Searches an issue tracker. An empty query lists the open issues assigned to you. |
| `request(method, path, options?)` | Sends a request to the service's REST API |

`issue` and `search` answer in the same shape for every service. Their `repo` option depends on the service:

| Service | `repo` |
| --- | --- |
| GitHub, GitLab | Required, such as `octo/hello` or `group/project` |
| Gitea, Forgejo, Codeberg | Optional. A key such as `octo/hello#12` names the repository, and a search without `repo` covers every repository. |
| Jira | Not used |

`request` follows these rules:

- The path is relative to the API root, such as `issue/PROJ-7` on Jira or `repos/octo/hello/issues` on GitHub.
- Caudra refuses a path that holds `..`, `%`, `?`, a scheme, or an empty segment. It also refuses a redirect that leads out of the API root, even on the same host.
- Query parameters go in the `query` option, which may not hold `sudo` or `_method` in any case.
- An app may set only these headers: `accept`, `content-type`, `if-match`, `if-none-match`, `if-modified-since`, `if-unmodified-since`, `x-github-api-version`, and `x-atlassian-token`. Caudra refuses any other header before sending, so an app cannot set `Authorization`, act as another user, or override the method.
- A response larger than 1 MiB fails, and the tool can catch the failure. `ctx.http` instead cuts such a body to 1 MiB and marks the response as truncated.
- Caudra never answers an app from a cached response. After an app writes, the web UI of a running `caudra serve` may show what the service held before the write until its cache expires.

The API root bounds what a role can reach:

| Service | API root | Effect |
| --- | --- | --- |
| Jira | `rest/api/3` | Jira Software endpoints under `/rest/agile/1.0` are out of reach. |
| GitHub Enterprise Server | `/api/v3` | The GraphQL endpoint at `/api/graphql` is out of reach. |
| github.com | `api.github.com`, which the REST API and GraphQL share | Every GraphQL query is a POST, so a role granted POST can send GraphQL mutations as well as queries. |

### Bind a role to a connection

Publishing binds each role to one of your connections:

- If you have one connection of the role's service, the publish uses it.
- If you have several, the publish fails and lists them. The agent then names one by id or label: `apps.publish(dir, { connections: { tracker: "<id or label>" } })`.
- If you have none, the publish fails until you connect one on the `Integrations` page.
- A role keeps its connection in later revisions while its service stays the same.

Each binding records the user the connection signed in as. The publish prompt shows the connection each role uses and the methods it may send. It flags a new role, a changed service, a new write method, or a connection that now signs in as another user.

`apps.bind(name, role, connection)` moves a role to another connection of its service, and asks under the same rules. Its prompt names the revision it binds for, and the bind fails if the app was published again or rolled back since.

### Reads and writes through a connection

Caudra treats GET and HEAD as reads and every other method as a write.

- Any bound role may send GET and HEAD, `read_only` tools included, and no prompt grants them. A service whose GET or HEAD endpoints change data is outside that guarantee.
- A tool may send a write method only when its revision lists the method under `write` and the binding grants it. A `read_only` tool never sends one.
- Caudra refuses any other request before sending it, and the tool cannot catch the refusal.
- `apps.try` and test cases never reach a connection.

### Failed connection calls

Caudra checks the saved connection on every call and sends nothing in these cases:

- The connection was removed.
- The connection now signs in as another user than the one the role was bound to.
- The role's binding was made for another revision that declares the role differently, as an interrupted publish can leave it.

To fix these, bind the role again with `apps.bind` or publish the app again.

- A call that runs out of time or is cancelled before sending sends nothing, and the tool can catch the `timeout`.
- When a write may already have reached the service, the call ends with an `unknown_outcome` error that the tool cannot catch. The run log records the call with `outcome: "unknown"`, and Caudra never sends it again. Check the service before you call the tool again.

Caudra hides the token as it hides a secret, as `[secret:connection:<role>]`. The run log records each connection call with its role, the connection, the method, the path without its query, and the status.

## MCP servers

An app can call the tools of your [MCP servers](/docs/mcp/). The header names each server it needs as a role, with the tools the role calls:

```ts
uses: {
  mcp: {
    tracker: { server: "linear", tools: ["list_issues", "create_issue"] },
  },
},
```

- `server` is the name of a server in your global `mcp.toml`, or of one a [hub lends](/docs/mcp/#servers-from-a-hub) this machine. It defaults to the role's name. A project's `.caudra/mcp.toml` never counts.
- `tools` lists at least one tool.
- A role may not share its name with a role under `connections`.

A tool reaches a role as `ctx.mcp.<role>`:

```ts
const answer = await ctx.mcp.tracker.call("list_issues", { team: "core" });
```

`call(tool, args?, { timeout? })` takes these arguments and gives this answer:

| Part | Details |
| --- | --- |
| `args` | An object of up to 1 MiB |
| `timeout` | Seconds, at most 30, which is the default |
| Answer | `{ text, structured?, is_error, truncated? }`: the tool's text blocks joined, its `structuredContent`, and whether the server reported the tool as failed. An answer over 1 MiB is cut, and `truncated` says so. |

Treat what a server answers as untrusted data.

### Binding and grants

Publishing binds each MCP role to one server, chosen in this order:

```mermaid
flowchart TD
  A{mcp option names a server?} -->|yes| B[That server]
  A -->|no| C{Header names the same server as before?}
  C -->|yes| D[Keep the bound server]
  C -->|no| E[Server the header names, else the role's name]
```

Use `apps.publish(dir, { mcp: { tracker: "<server>" } })` to override the header. Otherwise the role keeps its binding until the declared server changes. New or changed roles default to the declared server or, if omitted, the role's name.

Publishing starts the server to list its tools and waits up to 30 seconds. It fails when the server is in one of these states:

- missing or disabled
- does not list a declared tool
- lists a declared tool that your global `disabled_tools`, `allowed_tools`, or a global deny rule keeps from every agent

The binding grants the declared tools and records the server's definition as it was then. Caudra grants a tool as a read only when a [recognised server](/docs/mcp/#recognised-servers) marks it read-only, or when you [vouched for it](/docs/permissions/#vouching-for-plugin-and-mcp-tools). Every other tool is granted as a write, such as each tool of a server Caudra does not recognise or of a server a hub lends. A `read_only` app tool may call only the tools granted as reads.

The publish prompt shows each role with its server and tools:

```text
+ mcp tracker -> linear (list_issues, create_issue*)
```

| Mark | Meaning |
| --- | --- |
| `+` | The binding lets the app reach more than before: a new role, another server, a changed definition of the same server, a tool not granted before, or a tool granted as a read that is now a write |
| `=` | The binding reaches nothing new |
| `-` | The revision drops the role |
| `*` after a tool | The tool is granted as a write |

`apps.bind(name, role, "<server>")` binds a role to a server as the server is now, and asks under the same rules.

Before each call, Caudra checks the server against the binding. The call fails before anything is sent in these cases:

- The server's definition changed since the grant.
- The server was removed or disabled.
- A tool granted as a read is now marked as one that writes.
- Your global tool lists or deny rules now keep the tool from agents.

To fix these, publish the app again, or ask the agent to bind the role with `apps.bind`.

### How servers run

A session and `caudra serve` each start the MCP servers their app calls need.

| Limit | Value |
| --- | --- |
| Start | On the first call that needs the server, in your home directory whatever the project |
| Stop | After 5 minutes without a call |
| Servers running at once | 8. A server that needs a place stops the one idle longest, and a call fails while all 8 are busy. |
| MCP calls per run | 32 |

- A server cannot ask an app [questions](/docs/mcp/#server-questions).
- A server signs in only with tokens you stored, so a server that needs a sign-in fails until you [sign in](/docs/mcp/#oauth) to it.
- Caudra hides each value of 12 characters or more in the server's definition, such as a token in its environment or headers, as `[secret:mcp-config]` in what the server answers or fails with.
- A call that fails or times out throws an error the tool can catch. When a call to a tool granted as a write times out or loses its server after it was sent, the call ends with an `unknown_outcome` error that the tool cannot catch. The run log records it with `outcome: "unknown"`, and Caudra never sends it again. Check the service before you call the tool again.
- The run log records each call's role, server, tool, and error, never its arguments or answer.

## Decisions

An app can ask your [decision engine](/docs/providers/#decision-endpoints) to judge or rank what a tool gathered, once its header sets `decisions: true` under `uses`:

```ts
const { by_name } = await ctx.decisions.decide({ body: issue.body }, [
  { type: "predicate", name: "bug", instructions: "Does `body` report a bug?" },
]);
const ranked = await ctx.decisions.rerank("reports of a crash at startup", titles, { top_k: 5 });
```

`decide` and `rerank` take the same arguments and give the same answers as the `code` tool's [`decisions` module](/docs/code/#decisions-and-reranking). Tools, `read_only` ones included, and handlers may call them, and they never ask you.

- Calls go to the decision endpoint active in your global config, whichever session or server runs the app.
- The publish prompt shows `+ decisions` with the engine's host, or with `(not configured)`, for a revision that adds the declaration.
- [`/usage`](/docs/token-economy/#lifetime-spend) lists their spend under the `app` purpose.
- When the [decision log](/docs/permissions/auto-mode/#decision-log) is on, it records each call with the app and the tool or trigger that asked.
- The run log records each call and how many questions or candidates it held, never what was judged.

| Limit or error | What happens |
| --- | --- |
| `rerank` candidates | At most 256 |
| Calls per run | At most 16. A 17th call stops the run. |
| No engine set up, or no key for it | The call fails with `unavailable`, which the tool can catch. |
| A [space](/docs/spaces/limits/) blocks the model, is paused, or has spent its budget | The call fails with `refused`. |
| The run's time runs out while a call waits | The call fails with `timeout`. |
| The engine refuses its key | Caudra remembers the refusal for 10 minutes, and the app's [health](/docs/apps/page/#health) shows `Needs setup`. |

## Models

An app can ask a model of your provider accounts one question and get an object that matches a schema, once its header sets `models: true` under `uses`:

```ts
const answer = await ctx.models.structured({
  model: "anthropic/claude-haiku-5-5",
  system: "Label the issue.",
  input: issue.body,
  schema: LABEL_SCHEMA,
});
```

The call takes the same options and gives the same answer as the `code` tool's [`models.structured`](/docs/code/#structured-model-calls), except that `model` is required. Tools, `read_only` ones included, and handlers may call it, and it never asks you.

- The publish prompt shows `+ models of your accounts` for a revision that adds the declaration.
- [`/usage`](/docs/token-economy/#lifetime-spend) lists the spend under the `app` purpose.
- The run log records the model and any error, never the question or the answer.

| Limit or error | What happens |
| --- | --- |
| Calls per run | At most 16. A 17th call stops the run. |
| Calls at once | 8 in one Caudra process, shared with snippets. Further calls wait. |
| The model or schema cannot do what the call asks | The call fails with `invalid_argument`, and nothing is sent. |
| A [space](/docs/spaces/limits/) blocks the model, is paused, or has spent its budget | The call fails with `refused`, and nothing is sent. |
| The provider gives no answer | The call fails with `unavailable`. |
| The run's time runs out | The call fails with `timeout`. A run has 30 seconds by default, so raise [`wall_time_secs`](#limits) for a high effort level. |

A tool can catch `invalid_argument`, `refused`, `unavailable`, and `timeout`.

## Embeddings

An app can ask your [embedding endpoint](/docs/providers/#embedding-endpoints) to rank texts by meaning or turn them into vectors, once its header sets `embeddings: true` under `uses`:

```ts
const top = await ctx.embeddings.rank("crash at startup", titles, { top_k: 20 });
const { vectors, model, dimensions } = await ctx.embeddings.embed(titles, { role: "document" });
```

`rank` and `embed` take the same arguments, give the same answers, and have the same size limits as the `code` tool's [`embeddings` module](/docs/code/#embeddings). They work where `ctx.decisions` works and never ask you.

- Calls go to the embedding endpoint active on the machine that runs the app.
- The publish prompt shows `+ embeddings` with the endpoint's host, or with `(not configured)`, for a revision that adds the declaration.
- [`/usage`](/docs/token-economy/#lifetime-spend) lists their spend under the `app` purpose.
- The run log records each call and how many texts it held, never a text or a vector.
- An app that stores vectors should keep their `model` and `dimensions` too, and embed the texts again when either changes.

A run makes at most 16 embedding calls, and a 17th stops it. A missing endpoint or key, a refused key, a timeout, and a limit of a space behave as they do for [decisions](#decisions).

## Triggers

A trigger runs one of the app's handlers without a chat, on a schedule or when a web service sends a webhook, while `caudra serve` runs. See [App triggers](/docs/apps/triggers/).

## Limits

Each tool call and each trigger's handler runs in a fresh runtime with its own limits. Change them in the global [`[apps]`](/docs/configuration/#apps) table. [Triggers](/docs/apps/triggers/) have limits of their own.

| Limit | Default | Key |
| --- | --- | --- |
| Run time of one call | 30 seconds | `wall_time_secs` |
| Memory of one call | 64 MiB | `memory_mb` |
| `ctx` calls in one call | 1000 | `host_calls` |
| State one app keeps | 16 MiB | `state_mb` |

```toml
[apps]
wall_time_secs = 60
state_mb = 64
```

- `[apps]` is global only. A project `.caudra/caudra.toml` that sets it fails to load, so a repository cannot raise the limits or open your private network.
- A call that passes a limit fails with an error that names the limit, and none of its state writes apply.

## Run log

Caudra records every tool call in the app's run log: the tool, the revision, who called it, the outcome, and the HTTP requests, connection and MCP calls, decisions, embedding calls, and model calls it made. Ask the agent to read it with `apps.logs(name)`, or open the `Runs` tab of the [Apps page](/docs/apps/page/).

A run still marked `started` is either still running or stopped before it finished. Its state writes did not apply, but the HTTP requests it sent may already have changed something upstream. Check the upstream service before you call the tool again. After that, `Dismiss run` on the [Apps page](/docs/apps/page/#health) records the run as failed.

A trigger's run has these fields:

| Field | Value |
| --- | --- |
| `principal` | `"trigger"` |
| `principal_id` | The trigger's name |
| `occurrence` | The key of the occurrence it ran for. A schedule's key is the time it fell due, and a webhook's is the SHA-256 of what the sender signed. |

## The Apps page

`Apps` in the web UI lists every app on the server with its health, runs, and triggers, and pauses, rolls back, or uninstalls an app. See [The Apps page](/docs/apps/page/).

## Storage

All sessions and projects on the machine share the [state directory](/docs/configuration/#directory-layout). `apps/` holds published revisions. `caudra.db` holds app state, run logs, and each role's connection binding.
