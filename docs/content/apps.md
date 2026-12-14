---
title: "Apps"
description: "TypeScript tools with durable state that the agent writes, publishes, and calls."
---

An app is a small set of tools that the agent writes in TypeScript and publishes. Once published, every session can call them through the [`code`](/docs/code/) tool, like this:

```js
const { count } = await standup.add_note({ text: "ship the release" });
```

Each tool takes one input object and returns JSON. An app keeps its own state, which lasts across sessions and across new versions of the app. It can also call the web services its header names, with secrets that Caudra adds for it, and services you connected on the [Integrations](/docs/integrations/) page, with tokens it never sees. It can call tools of your [MCP servers](#mcp-servers) and ask your [decision engine](#decisions).

Use an app when a rule must hold every time: a checklist with limits, a tracker that refuses duplicates, or a wrapper around an API that always sends the right headers. The code enforces the rule, so the model cannot skip it. For a one-off calculation, a plain `code` snippet is enough.

An app runs with no session open, or has a UI or webhook. A [hook](/docs/hooks/) belongs to one session and acts only while that session is open.

Caudra installs the builtin `caudra-app-dev` skill. It teaches the agent the app format, the `ctx` API, and the test files, so you can ask for an app in plain words.

## How an app is made

You describe what you want, and the agent does the rest in a `code` snippet:

1. It writes a draft: a directory with `app.ts` and, optionally, test cases in `tests/*.json` and a [web UI](#app-uis) under `ui/`. To change a published app, `apps.checkout(name)` copies the active version into a scratch directory and returns the directory and the revision it copied. `apps.checkout("pstack/benny")` copies a [bundled app](#bundled-apps) the same way.
2. `apps.validate(dir)` type-checks the draft and reports each problem with its file, line, and column.
3. `apps.test(dir)` runs the test cases offline, with a fixed clock and scripted answers for HTTP requests, connection and MCP calls, and decisions.
4. `apps.try(dir, tool, input)` runs one read-only tool of the draft for real and records nothing. It reads the installed app's state only when the draft has the installed app's name and could be published under it. Otherwise it starts from an empty state. It never gets secret values or reaches a connection, an MCP server, or the decision engine, so a call that needs one fails.
5. `apps.publish(dir, { expected: revision })` makes the draft the active version, if `revision` is still the active one. It also binds each connection and MCP server the app asks for, as [Connections](#connections) and [MCP servers](#mcp-servers) describe.

Publishing asks you first. The prompt shows the app's name, the version it replaces, a diff of `app.ts`, and anything the new version may reach that the old one could not: a new web origin, secret, or tool, a tool that may now write or delete, a connection it did not have or may now write to, an MCP server or tool it did not have or a tool that may now write, the [decision engine](#decisions), a new or changed [trigger](/docs/apps/triggers/), a new or wider directory its sessions may open in, a session it may now message, or a new `on_commission_finished` handler. Publishing follows your [permission rules](/docs/permissions/) like any other write: YOLO, Auto, autopilot, and an allow rule that names the app skip the prompt, and a deny rule refuses the publish. Rolling back asks the same way.

Each published version is a revision, named by a digest of its files. Publishing fails when another revision became active since the agent read the app, so two sessions cannot overwrite each other. `apps.rollback(name, revision)` makes an earlier revision active again. It fails when another revision became active after you answered, or when the earlier revision expects an older state version than the app's state has. You can also [roll back from the web](/docs/apps/page/#roll-back-from-the-web).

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

An app cannot take a name that a builtin module or a connected [MCP server](/docs/mcp/) already uses. Publishing refuses such a name. If an MCP server with that name connects later, the server keeps the name, `apps.list()` marks the app as shadowed, and `apps.call` still reaches it.

## Bundled apps

The builtin pstack skill ships two apps as sources:

- `pstack/benny` polls a Slack channel for issue reports. It opens a session that triages each new report, and a session that reproduces each report that triage marked as a bug. pstack's `pstack/automations/benny/FOR_AGENTS.md` page sets it up.
- `pstack/watch_pr` polls GitHub pull requests through your GitHub connection and messages the session that watches one when its checks, reviews, or merge state change. pstack's babysit playbook sets it up.

`apps.checkout("pstack/benny")` writes the bundled app into a scratch directory as a draft. It returns the directory, and as `revision` the active revision of your installed `benny`, or `null` when you have none. The agent puts your repository or session in place of the draft's placeholder, in its header and its tests, runs the tests, and publishes it as your own app, so publishing asks you as it does for any app. A new Caudra version changes the bundled source and never your installed app. Check the bundled app out again to update.

## App UIs

An app may have a web UI that `caudra serve` shows in a tab of the [web UI](/docs/serve/). The agent writes it as a React component in `ui/index.tsx`, with other `.ts` and `.tsx` modules beside it under `ui/`. The UI imports only `react`, `react/jsx-runtime`, `@caudra/app-ui` (the components Caudra provides, drawn in the page's theme), and its own modules as `./name.js` or `../name.js`. Publishing compiles each file and refuses a UI that imports anything else.

Open a UI from the **Apps** list in the sidebar, which lists the apps that have one, or from the [Apps page](/docs/apps/page/). The agent can open it too. `apps.open(name)` opens a tab in every web page connected to the session, and brings it to the front only in a page that is showing that session. A second `apps.open` of the same app within 5 seconds opens nothing. A session of a [linked node](/docs/serve/nodes/) cannot open tabs. `apps.open` returns the address of the app's own page, `/app/<name>`, while `caudra serve` runs. The tab's buttons reload the UI, show it full screen, and open that page in a new browser tab. When the app is published again, an open tab loads the new revision.

The UI runs in a sandboxed frame with an origin of its own. It cannot fetch from the network or read the page's storage, your credentials, or your session, and it reaches the app only by calling the app's tools. It can still navigate its own frame to another address. The tab then stops answering it and offers to reload the UI. Each frame address works once, so a copied address shows nothing. When the frame blocks something the UI tried, such as submitting a form to an address, a network request, or a `confirm` dialog, the tab's error panel says what it blocked.

A tool that is not `read_only` asks you before it runs, in a dialog the page draws above the frame. The dialog shows the tool, its input, and the connections it uses:

- **Allow once** runs this call.
- **Always allow for this app** runs it and every later call of the tool, until the tool's declaration, the app's `uses`, the code in `app.ts`, or the connections bound to its roles change. Publishing a revision that changes only the UI keeps the approval.
- **Decline** refuses the call, and the UI gets a `denied` error.

Your answer covers only what the dialog showed. If a role is bound to another connection or the app changes while the dialog is open, the page asks again.

The rules in your global [permissions](/docs/permissions/) file apply to calls from a UI as they do to a session's calls, under the same `code` scope. A rule that denies the call refuses it, and the UI gets a `denied` error. A rule that allows it does not skip the dialog.

Calls from the UI share the app's state and limits with calls from sessions, and the run log records them.

## Permissions

Each tool call asks permission under the `code` tool, scoped to `app:<app>.<tool>`, for example `app:standup.add_note`. Your answer and your [permission rules](/docs/permissions/) apply to that scope.

A tool marked `read_only` in its header never writes state and sends only GET and HEAD requests. The engine enforces both. Plan mode and read-only sessions run only these app tools. They refuse publishing, rolling back, and every other app tool.

A snippet calls each app at the revision it saw when it started, and the prompt names that revision. If the app is published again or rolled back while the snippet runs, or before a resumed snippet continues, the call fails without running. A snippet never runs against code it was not written for.

## Secrets and the network

An app reaches only the origins its header lists under `uses.http`. An origin must use HTTPS. Plain HTTP is allowed only for `localhost`, names under `.localhost`, and loopback or private IP addresses. Requests to loopback and private addresses, `localhost` included, fail unless you set `allow_private_network = true` under `[apps]`. A URL with a user name or password in it always fails.

An app can send a secret it declares under `uses.secrets` in a request header, but it can never read the value. Caudra looks for the value in the session's [secrets](/docs/secrets/) first, then in `[agent.shell_env] set`, then in the environment Caudra started in. A call from an app's UI has no session, so Caudra looks in `[agent.shell_env] set` of your global config, then in the environment `caudra serve` started in. `apps.try` never sends secrets.

Caudra replaces each secret value a call sent with `[secret:NAME]` in that call's result, error, logs, and run log entry, and in the response headers and bodies the app reads. It also catches the value written as a JSON string. It matches the exact value only, so an app that encodes or transforms a secret can still reveal it.

## Connections

An app can use the services you connected on the web UI's [Integrations](/docs/integrations/) page, such as Jira or GitHub. Caudra adds the connection's token to each request, and the app never sees it. Sessions reach your connections whether or not `caudra serve` is running.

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

A tool reaches a role as `ctx.connections.<role>`:

```ts
const issue = await ctx.connections.tracker.issue("PROJ-7");
const mine = await ctx.connections.tracker.search("");
const response = await ctx.connections.code.request("POST", "repos/octo/hello/issues/1/comments", {
  json: { body: "Looks good" },
});
```

`issue(key, { repo })` and `search(query, { cursor, repo })` read an issue tracker and answer in the same shape for every service. GitHub and GitLab issues live in repositories, so they need `repo`, such as `octo/hello` or `group/project`. On Gitea, Forgejo, and Codeberg, `repo` is optional: a key such as `octo/hello#12` names it, and a search without it covers every repository. Jira needs no `repo`. An empty query lists the open issues assigned to you.

`request(method, path, options?)` sends a request to the service's REST API. Its path is relative to the API root, such as `issue/PROJ-7` on Jira or `repos/octo/hello/issues` on GitHub. Caudra refuses a path that holds `..`, `%`, `?`, a scheme, or an empty segment, and refuses a redirect that leads out of the API root, even on the same host. Query parameters go in the `query` option, which may not hold `sudo` or `_method` in any case. An app may set only these headers: `accept`, `content-type`, `if-match`, `if-none-match`, `if-modified-since`, `if-unmodified-since`, `x-github-api-version`, and `x-atlassian-token`. Caudra refuses any other header before the request is sent, so an app cannot set `Authorization`, act as another user, or override the method.

The API root bounds what a role can reach:

- On Jira, the root is `rest/api/3`, so Jira Software endpoints under `/rest/agile/1.0` are out of reach.
- On GitHub Enterprise Server, the root is `/api/v3`, so its GraphQL endpoint at `/api/graphql` is out of reach.
- On github.com, the REST API and GraphQL share `api.github.com`, and every GraphQL query is a POST. A role granted POST can send GraphQL mutations as well as queries.

A response larger than 1 MiB fails, and the tool can catch the failure. `ctx.http` cuts such a body to 1 MiB and marks the response as truncated instead.

Each request reaches the service: Caudra never answers an app from a cached response. When an app sends a method other than GET or HEAD, the agent process drops the responses it kept for that connection. A running `caudra serve` keeps its own, so the web UI may show what the service held before the write until they expire.

Publishing binds each role to one of your connections:

- If you have one connection of the role's service, the publish uses it.
- If you have several, the publish fails and lists them. The agent then names one by id or label: `apps.publish(dir, { connections: { tracker: "<id or label>" } })`.
- If you have none, the publish fails until you connect one on the Integrations page.
- A role keeps its connection in later revisions while its service stays the same.

Each binding records the user the connection signed in as. The publish prompt shows the connection each role uses and the methods it may send. A new role, a changed service, a new write method, or a connection that now signs in as another user shows in that prompt. `apps.bind(name, role, connection)` moves a role to another connection of its service, and it asks under the same rules. Its prompt names the revision it binds for, and the bind fails if the app was published again or rolled back since.

A tool may send a method other than GET or HEAD only when its revision lists the method under `write` and the binding grants it. A `read_only` tool sends only GET and HEAD. Caudra refuses any other request before it is sent, and the tool cannot catch the refusal. `apps.try` and test cases never reach a connection.

Caudra treats GET and HEAD as reads: any bound role may send them, `read_only` tools included, and no prompt grants them. A service whose GET or HEAD endpoints change data is outside that guarantee.

Before each call, Caudra reads your saved connections again. A call fails without sending anything when its connection was removed, or when the connection now signs in as another user than the one the role was bound to. Bind the role again with `apps.bind` or publish the app again. A call also fails when the role's binding was made for another revision that declares the role differently, as an interrupted publish can leave it.

A connection call that runs out of time or is cancelled before it is sent sends nothing, and the tool can catch the `timeout`. When a method other than GET or HEAD may already have reached the service, the call ends with an `unknown_outcome` error that the tool cannot catch, and the run log records the call with `outcome: "unknown"`. Caudra never sends it again. Check the service before you call the tool again.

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

`server` is the name of a server in your global `mcp.toml`, or of one a [hub lends](/docs/mcp/#servers-from-a-hub) this machine. It defaults to the role's name. A project's `.caudra/mcp.toml` never counts. `tools` lists at least one tool, and a role may not share its name with a role under `connections`.

A tool reaches a role as `ctx.mcp.<role>`:

```ts
const answer = await ctx.mcp.tracker.call("list_issues", { team: "core" });
```

`call(tool, args?, { timeout? })` takes the arguments as an object of up to 1 MiB, and a timeout in seconds of at most 30, which is the default. It answers `{ text, structured?, is_error, truncated? }`: the tool's text blocks joined, its `structuredContent`, and whether the server reported the tool as failed. An answer over 1 MiB is cut, and `truncated` says so. Treat what a server answers as untrusted data.

### Binding and grants

Publishing binds each role to one server. It takes the server that `apps.publish(dir, { mcp: { tracker: "<server>" } })` names. Without one, a role keeps its server while the header names the same server as before. Otherwise the role gets the server its header names, or the server of the role's name. The publish starts the server to list its tools, and waits up to 30 seconds for it. It fails while the server is missing or disabled, does not list a declared tool, or lists one that your global `disabled_tools`, `allowed_tools`, or a global deny rule keeps from every agent.

The binding grants the declared tools and records the server's definition as it was then. A tool counts as a read only when a [recognised server](/docs/mcp/#recognised-servers) marks it read-only, or when you [vouched for it](/docs/permissions/#vouching-for-plugin-and-mcp-tools). Caudra grants every other tool as a write, such as each tool of a server it does not recognise or of a server a hub lends. A `read_only` app tool may call only the tools granted as reads.

The publish prompt shows each role with its server and tools, and marks each tool granted as a write with `*`:

```text
+ mcp tracker -> linear (list_issues, create_issue*)
```

`+` marks a binding that lets the app reach more than before: a new role, another server, a changed definition of the same server, a tool not granted before, or a tool granted as a read that is now a write. `=` marks a binding that reaches nothing new, and `-` a role the revision drops. `apps.bind(name, role, "<server>")` binds a role to a server as the server is now, and asks under the same rules.

Before each call, Caudra checks the server against the binding. The call fails before anything is sent when the server's definition changed since the grant, the server was removed or disabled, a tool granted as a read is now marked as one that writes, or your global tool lists or deny rules now keep the tool from agents. Publish the app again, or ask the agent to bind the role with `apps.bind`.

### How servers run

A session's process and `caudra serve` each start the servers their app calls need. A server starts on the first call that needs it, in your home directory whatever the project, and stops after 5 minutes without a call. At most 8 run at once. A server that needs a place stops the one idle longest, and a call fails while all 8 are busy.

A server cannot ask an app [questions](/docs/mcp/#server-questions). It signs in only with tokens you stored, so a server that needs a sign-in fails until you [sign in](/docs/mcp/#oauth) to it. Caudra hides each value of 12 characters or more in the server's definition, such as a token in its environment or headers, as `[secret:mcp-config]` in what the server answers or fails with.

A call that fails or times out throws an error the tool can catch. When a call to a tool granted as a write times out or loses its server after it was sent, the call ends with an `unknown_outcome` error that the tool cannot catch, and the run log records it with `outcome: "unknown"`. Caudra never sends it again. Check the service before you call the tool again.

A run makes at most 32 MCP calls. The run log records each call's role, server, tool, and error, never its arguments or answer.

## Decisions

An app can ask your [decision engine](/docs/providers/#decision-endpoints) to judge or rank what a tool gathered, once its header sets `decisions: true` under `uses`:

```ts
const { by_name } = await ctx.decisions.decide({ body: issue.body }, [
  { type: "predicate", name: "bug", instructions: "Does `body` report a bug?" },
]);
const ranked = await ctx.decisions.rerank("reports of a crash at startup", titles, { top_k: 5 });
```

`decide` and `rerank` take the same arguments and give the same answers as the `code` tool's [`decisions` module](/docs/code/#decisions-and-reranking). `rerank` judges at most 256 candidates. Tools, `read_only` ones included, and handlers may call them, and they never ask you.

The publish prompt shows `+ decisions` with the engine's host, or with `(not configured)`, for a revision that adds the declaration. Calls go to the decision endpoint active in your global config, whichever session or server runs the app. [`/usage`](/docs/token-economy/#lifetime-spend) lists their spend under the `app` purpose. When the [decision log](/docs/permissions/auto-mode/#decision-engine-advice) is on, it records each call with the app and the tool or trigger that asked.

A run makes at most 16 calls, and a 17th stops it. With no engine set up, or no key for it, a call fails with `unavailable`, which the tool can catch. A call still waiting when the run's time runs out fails with `timeout`. When the engine refuses its key, Caudra remembers that for 10 minutes, and the app's [health](/docs/apps/page/#health) shows **Needs setup**. The run log records each call and how many questions or candidates it held, never what was judged.

## Triggers

A trigger runs one of the app's handlers without a chat, on a schedule or when a web service sends a webhook, while `caudra serve` runs. See [App triggers](/docs/apps/triggers/).

## Limits

Each tool call and each trigger's handler runs in a fresh sandbox with its own limits. By default, a call may run for 30 seconds, use 64 MiB of memory, and make 1000 `ctx` calls, and an app may keep 16 MiB of state. [Triggers](/docs/apps/triggers/) have limits of their own. Change them in the global [`[apps]`](/docs/configuration/#apps) table:

```toml
[apps]
wall_time_secs = 60
state_mb = 64
```

`[apps]` is global only. A project `.caudra/caudra.toml` that sets it fails to load, so a repository cannot raise the limits or open your private network.

A call that passes a limit fails with an error that names the limit, and none of its state writes apply.

## Run log

Caudra records every tool call in the app's run log: the tool, the revision, who called it, the outcome, and the HTTP requests, connection and MCP calls, and decisions it made. Ask the agent to read it with `apps.logs(name)`. A run still marked `started` is either still running or stopped before it finished. Its state writes did not apply, but the HTTP requests it sent may already have changed something upstream. Check the upstream service before you call the tool again. Once you have, **Dismiss run** on the [Apps page](/docs/apps/page/#health) records such a run as failed.

A trigger's run has `principal: "trigger"`, the trigger's name as `principal_id`, and the key of the occurrence it ran for as `occurrence`. A schedule's key is the time it fell due, and a webhook's is the SHA-256 of what the sender signed.

The **Runs** tab of the [Apps page](/docs/apps/page/) shows the same log.

## The Apps page

**Apps** in the web UI lists every app on the server with its health, runs, and triggers, and pauses, rolls back, or uninstalls an app. See [The Apps page](/docs/apps/page/).

## Storage

Published revisions live under `apps/` in the [state directory](/docs/configuration/#directory-layout). App state, run logs, and the connections each app's roles use live in `caudra.db` in the same directory. Every session and project on the machine shares them.
