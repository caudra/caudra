---
title: "Apps"
description: "TypeScript tools with durable state that the agent writes, publishes, and calls (experimental)."
---

An app is a small set of tools that the agent writes in TypeScript and publishes. Once published, every session can call them through the [`code`](/docs/code/) tool, like this:

```js
const { count } = await standup.add_note({ text: "ship the release" });
```

Each tool takes one input object and returns JSON. An app keeps its own state, which lasts across sessions and across new versions of the app. It can also call the web services its header names, with secrets that Caudra adds for it, and services you connected on the [Integrations](/docs/integrations/) page, with tokens it never sees. It can call tools of your [MCP servers](#mcp-servers) and ask your [decision engine](#decisions).

Use an app when a rule must hold every time: a checklist with limits, a tracker that refuses duplicates, or a wrapper around an API that always sends the right headers. The code enforces the rule, so the model cannot skip it. For a one-off calculation, a plain `code` snippet is enough.

An app runs with no session open, or has a UI or webhook. A [hook](/docs/hooks/) belongs to one session and acts only while that session is open.

Apps are experimental and off by default.

## Turn them on

Set `apps = true` under `[experimental]` in the global `caudra.toml`, then restart Caudra:

```toml
[experimental]
apps = true
```

While the switch is off, the `code` tool's `apps` module throws an error that says how to turn it on, and no app namespace exists. Turning the switch off keeps every published app and its state.

While apps are on, Caudra installs the builtin `caudra-app-dev` skill. It teaches the agent the app format, the `ctx` API, and the test files, so you can ask for an app in plain words.

## How an app is made

You describe what you want, and the agent does the rest in a `code` snippet:

1. It writes a draft: a directory with `app.ts` and, optionally, test cases in `tests/*.json` and a [web UI](#app-uis) under `ui/`. To change a published app, `apps.checkout(name)` copies the active version into a scratch directory and returns the directory and the revision it copied. `apps.checkout("pstack/benny")` copies a [bundled app](#bundled-apps) the same way.
2. `apps.validate(dir)` type-checks the draft and reports each problem with its file, line, and column.
3. `apps.test(dir)` runs the test cases offline, with a fixed clock and scripted answers for HTTP requests, connection and MCP calls, and decisions.
4. `apps.try(dir, tool, input)` runs one read-only tool of the draft for real and records nothing. It reads the installed app's state only when the draft has the installed app's name and could be published under it. Otherwise it starts from an empty state. It never gets secret values or reaches a connection, an MCP server, or the decision engine, so a call that needs one fails.
5. `apps.publish(dir, { expected: revision })` makes the draft the active version, if `revision` is still the active one. It also binds each connection and MCP server the app asks for, as [Connections](#connections) and [MCP servers](#mcp-servers) describe.

Publishing asks you first. The prompt shows the app's name, the version it replaces, a diff of `app.ts`, and anything the new version may reach that the old one could not: a new web origin, secret, or tool, a tool that may now write or delete, a connection it did not have or may now write to, an MCP server or tool it did not have or a tool that may now write, the [decision engine](#decisions), a new or changed [trigger](#triggers), a new or wider directory its sessions may open in, a session it may now message, or a new `on_commission_finished` handler. Publishing follows your [permission rules](/docs/permissions/) like any other write: YOLO, Auto, autopilot, and an allow rule that names the app skip the prompt, and a deny rule refuses the publish. Rolling back asks the same way.

Each published version is a revision, named by a digest of its files. Publishing fails when another revision became active since the agent read the app, so two sessions cannot overwrite each other. `apps.rollback(name, revision)` makes an earlier revision active again. It fails when another revision became active after you answered, or when the earlier revision expects an older state version than the app's state has. You can also [roll back from the web](#roll-back-from-the-web).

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

Open a UI from the **Apps** list in the sidebar, which lists the apps that have one, or from the [Apps page](#the-apps-page). The agent can open it too. `apps.open(name)` opens a tab in every web page connected to the session, and brings it to the front only in a page that is showing that session. A second `apps.open` of the same app within 5 seconds opens nothing. A session of a [linked node](/docs/serve/#linked-processes-experimental) cannot open tabs. `apps.open` returns the address of the app's own page, `/app/<name>`, while `caudra serve` runs. The tab's buttons reload the UI, show it full screen, and open that page in a new browser tab. When the app is published again, an open tab loads the new revision.

The UI runs in a sandboxed frame with an origin of its own. It cannot fetch from the network or read the page's storage, your credentials, or your session, and it reaches the app only by calling the app's tools. It can still navigate its own frame to another address. The tab then stops answering it and offers to reload the UI. Each frame address works once, so a copied address shows nothing. When the frame blocks something the UI tried, such as submitting a form to an address, a network request, or a `confirm` dialog, the tab's error panel says what it blocked.

A tool that is not `read_only` asks you before it runs, in a dialog the page draws above the frame. The dialog shows the tool, its input, and the connections it uses:

- **Allow once** runs this call.
- **Always allow for this app** runs it and every later call of the tool, until the tool's declaration, the app's `uses`, the code in `app.ts`, or the connections bound to its roles change. Publishing a revision that changes only the UI keeps the approval.
- **Decline** refuses the call, and the UI gets a `denied` error.

Your answer covers only what the dialog showed. If a role is bound to another connection or the app changes while the dialog is open, the page asks again.

The rules in your global [permissions](/docs/permissions/) file apply to calls from a UI as they do to a session's calls, under the same `code` scope. A rule that denies the call refuses it, and the UI gets a `denied` error. A rule that allows it does not skip the dialog.

Calls from the UI share the app's state and limits with calls from sessions, and the run log records them. While `experimental.apps` is off, the server answers the apps routes with 404 and the sidebar shows no apps.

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

The publish prompt shows `+ decisions` with the engine's host, or with `(not configured)`, for a revision that adds the declaration. Calls go to the decision endpoint active in your global config, whichever session or server runs the app. [`/usage`](/docs/token-economy/#lifetime-spend) lists their spend under the `app` purpose. When the [decision log](/docs/permissions/#decision-engine-advice) is on, it records each call with the app and the tool or trigger that asked.

A run makes at most 16 calls, and a 17th stops it. With no engine set up, or no key for it, a call fails with `unavailable`, which the tool can catch. A call still waiting when the run's time runs out fails with `timeout`. When the engine refuses its key, Caudra remembers that for 10 minutes, and the app's [health](#health) shows **Needs setup**. The run log records each call and how many questions or candidates it held, never what was judged.

## Triggers

A trigger runs one of the app's handlers without a chat, on a schedule or when a web service sends a webhook. Triggers run only while [`caudra serve`](/docs/serve/) runs with `experimental.apps` on. A session alone never runs them. The server reads `experimental.apps` when it starts, so restart `caudra serve` after you turn it on or off. The [Apps page](#pause-triggers) pauses and resumes each trigger.

The header declares each trigger, and `app.ts` exports its handler as `on_<trigger>`:

```ts
export const meta = {
  // name, description, tools, uses
  triggers: {
    poll: { schedule: { cron: "*/10 * * * *", timezone: "Europe/Berlin" } },
    run_finished: { webhook: { secret: "CI_WATCH_HOOK", scheme: "github" } },
  },
};

export async function on_poll(event: ScheduleEvent, ctx: AppContext) {}
export async function on_run_finished(event: WebhookEvent, ctx: AppContext) {}
```

A schedule takes a five-field cron expression. `timezone` is an IANA time zone and defaults to the machine's. `apps.validate` refuses a trigger without its handler, and a handler without its trigger. A test case names a `trigger` in place of a `tool` to run the handler offline: a schedule's event fires at the test clock, and a webhook's carries the case's `event.headers` and `event.body`.

A handler runs as the trigger, with the connections and write methods that you approved when the app was published. Nobody is there to answer a prompt, so a write the publish did not grant is refused. A deny or an ask rule for the app in your global [permissions](/docs/permissions/) file refuses the whole run, timer and webhook runs alike, because no one can answer the ask. The run log records each refusal and the rule that caused it.

### Schedules

Caudra records each occurrence of a schedule once. While `caudra serve` is stopped, schedules pause. When it starts again, the latest missed occurrence runs. Caudra records the one before it as skipped, and that one entry stands for every older missed occurrence. `trigger_catch_up` under `[apps]` sets how many of the latest missed occurrences run, from 1 to 24. The server-wide count applies to every app. A [hook](/docs/hooks/#events) sets `catch_up` on each schedule instead, to fire the latest missed time or skip it. When runs took so long that occurrences fell behind while the server ran, the skipped entry says so.

A schedule never reaches back before its current definition became active. Publishing a changed cron expression or time zone, or rolling back to a revision with another, starts counting from then.

A trigger starts at most 60 runs in any rolling hour. Caudra records further occurrences of a schedule as limited without running them, and further webhook deliveries get `429 Too Many Requests` with nothing recorded, so the sender can deliver them again later. `trigger_runs_per_hour` under `[apps]` changes the limit.

Caudra never runs an occurrence twice. Stopping `caudra serve` stops a running handler, and its run ends `failed`. If the server crashes while a handler runs, the run stays `started` in the run log and never runs again. Either way, its state writes did not apply, but its requests may already have reached a service. A connection write whose outcome is unknown is never sent again either. Check the service before you run the handler's work by hand.

An occurrence runs only while its trigger is defined as it was when Caudra recorded it. If you publish a revision that names another secret or scheme for the trigger, or removes it, Caudra skips the deliveries still waiting.

### Webhooks

A service delivers a webhook with `POST /apps/webhooks/<app>/<trigger>` on the server's address, such as `http://localhost:4000/apps/webhooks/ci_watch/run_finished`. The route needs no device credential, because the trigger's secret signs each delivery. The service must reach the server, through [Connect](/docs/connect/) or a host that `allowed_hosts` in [`[serve]`](/docs/serve/#ports-and-addresses) lists.

The trigger names a secret. Caudra looks up its value in `[agent.shell_env] set` of your global config, then in the environment `caudra serve` started in. A delivery is signed one of two ways:

The trigger's `scheme` says how a delivery is signed, and the trigger takes no other:

- `scheme: "github"`, for GitHub, Gitea, and Forgejo: the sender signs the body and sends `X-Hub-Signature-256: sha256=<hex>`, the HMAC-SHA256 of the body. Set the webhook's secret in the service to the secret's value.
- `scheme: "caudra"`, the default, for any other sender: it sends its unix time in seconds as `X-Caudra-Timestamp`, and `X-Caudra-Signature-256: sha256=<hex>`, the HMAC-SHA256 of `<timestamp>.<method>.<path>.<body>`, where the method is `POST` and the path is the webhook's, such as `/apps/webhooks/ci_watch/run_finished`. Caudra refuses a timestamp more than 5 minutes from its own clock, and a signature made for another webhook.

To send a `caudra` delivery by hand:

```sh
body='{"conclusion":"failure"}'
path=/apps/webhooks/ci_watch/run_finished
timestamp=$(date +%s)
signature=$(printf '%s.POST.%s.%s' "$timestamp" "$path" "$body" | openssl dgst -sha256 -hmac "$CI_WATCH_HOOK" -r | cut -d' ' -f1)
curl -X POST "http://localhost:4000$path" \
  -H 'Content-Type: application/json' \
  -H "X-Caudra-Timestamp: $timestamp" \
  -H "X-Caudra-Signature-256: sha256=$signature" \
  --data "$body"
```

To send a `github` delivery by hand:

```sh
body='{"action":"completed"}'
signature=$(printf '%s' "$body" | openssl dgst -sha256 -hmac "$CI_WATCH_HOOK" -r | cut -d' ' -f1)
curl -X POST http://localhost:4000/apps/webhooks/ci_watch/run_finished \
  -H 'Content-Type: application/json' \
  -H 'X-GitHub-Event: workflow_run' \
  -H "X-Hub-Signature-256: sha256=$signature" \
  --data "$body"
```

The server answers `202 Accepted` with `{"occurrence": "<key>"}` once it recorded the delivery. The key is the SHA-256 of what the sender signed, so the same delivery sent again runs once, and its answer adds `"duplicate": true`, even when the trigger has used up its runs for the hour. A delivery to a [paused](#pause-triggers) trigger gets `202 Accepted` with `"paused": true` and never runs. Those deliveries count against the runs for the hour too, so past the limit a paused trigger answers `429 Too Many Requests` as well. With the `github` scheme, two deliveries with byte-identical bodies count as one. A body over 256 KiB gets `413 Payload Too Large`. One webhook takes at most 120 deliveries a minute, and the server checks at most 8 at once. Past either limit, a delivery gets `429 Too Many Requests` or `503 Service Unavailable` with `Retry-After`. A delivery that verified but that Caudra could not record gets `503 Service Unavailable`. Every other delivery the server turns away gets the same `404 Not Found`: an unknown app or trigger, a schedule trigger, apps turned off, an unset secret, a missing or wrong signature, a stale timestamp, or the other scheme's headers.

The handler's event holds the body, parsed as JSON when it is JSON, the time the server received it, and only these headers: `content-type`, `user-agent`, and the event and delivery headers of GitHub, Gitea, Forgejo, GitLab, and Caudra. No signature covers these headers, so check the body before you act on a header such as `X-GitHub-Event`. Treat the body as untrusted input too. Anyone who holds the secret can send any body, and the handler decides what it may cause.

### Sessions from a trigger

A handler can ask for an agent session to do the work:

```ts
export const meta = {
  // name, description, tools, triggers
  uses: { sessions: { cwd: ["/home/alice"] } },
};

const { session } = await ctx.sessions.commission("Merge main into this worktree and run make check.", {
  cwd: "/home/alice/app-feature",
  model: "anthropic/claude-sonnet-4-5",
  attach: event.body.head_commit.message,
});
```

`uses.sessions.cwd` lists the absolute directories the app's sessions may open in. The publish prompt shows them and marks a new or wider directory. Only a handler under `caudra serve` may call `commission`. A tool's call is refused. The session is an ordinary session of the server, listed in the web UI and titled `<app> · <trigger>`. Its first user message is the prompt. It runs in Ask mode whatever your default mode, so every call that needs approval waits for you in the web UI, and a page you open later still shows the question.

Put text that came from outside the app, such as a webhook body or a chat message, in `attach`, never in the prompt. `attach` takes a string or up to 8 strings, 64 KiB in all. Caudra adds them after the prompt in a block that tells the model they are data from outside, and escapes them so no attached text can close that block.

`cwd` must be an existing directory, because Caudra creates none. Caudra follows its links and opens the session in the resolved path, which must lie under one of the listed directories. `model` is optional. A model the server cannot use refuses the call with the reason. The handler gets the session's id as soon as the prompt went in, without waiting for the work. [`on_commission_finished`](#when-a-commissioned-turn-ends) learns how the first turn ended. A session that opened but never took its prompt is deleted. Caudra records each commission before the session gets its prompt, and deletes a session whose commission it could not record. So `on_commission_finished` hears from every session that took a prompt, as `cancelled` when the server stopped first.

If the server stops, or the run's time runs out, after Caudra asked for the session, the session may exist without the handler learning its id. The run then stops with an error the handler cannot catch. If a handler throws after a commission, the run's state writes do not apply, but the session stays. Keep what the handler needs to avoid asking twice in state written before the commission, or check for the session's work before you ask again.

A run opens at most 3 sessions. At most 4 commissioned sessions across all apps may be on their first turn at once. A session stops counting once its first turn ends or waits for your answer. A commission past either limit fails, and the run log records the failure.

### When a commissioned turn ends

An app that exports `on_commission_finished` hears once from each session one of its handlers commissioned, when that session's first turn ends:

```ts
export async function on_commission_finished(event: CommissionFinishedEvent, ctx: AppContext) {
  if (event.outcome !== "completed") {
    await ctx.notify(`The ${event.trigger} session ended ${event.outcome}.`);
  }
}
```

The event holds the trigger whose handler commissioned the session, the session's id, and the `outcome`: `completed`, `failed`, or `cancelled`. A turn you stop ends `cancelled`, and so does a turn that `caudra serve` stopped before it ended, when the server next starts. `reply` holds the text of the session's last reply, up to 16 KiB and marked `truncated` past that, or `null` when it wrote none. The model wrote that text, so treat it as untrusted data. `commission_finished` is a reserved name that no trigger may take. The handler runs with the app's grants, under `caudra serve` only. Each run counts against the runs per hour of the trigger that commissioned the session, and past that limit the event is dropped as `limited`. The handler cannot commission another session: open sessions from a schedule or webhook trigger. Publishing a revision that adds the handler asks you.

### Messages to a session

A handler can send text into a session that is already open:

```ts
export const meta = {
  // name, description, tools, triggers
  uses: { sessions: { message: ["@ci-watch"] } },
};

const { status } = await ctx.sessions.message("@ci-watch", "Run 42 failed on main.");
```

`uses.sessions.message` lists the [messaging names](/docs/messaging/#messaging-names) of the sessions the app may write to. Publishing binds each name to the session that holds it then, and the publish prompt shows that session's title and id. A name no open session holds fails the publish, so open that session first. The binding stays while no session holds the name. When another session holds it at a later publish, the binding moves to that session, and the publish prompt shows the move.

Messages go only to the bound session, and only while it still holds the name. If the session closed or another session took the name, the hub refuses the message. `apps.bind(name, "@ci-watch", "<session id or title>")` moves the binding to the session that holds the name now, and it asks as a publish does. Only a handler under `caudra serve` may send, and the server needs [agent messaging](/docs/messaging/) on. The hub delivers the text as mail from `app:<app>`, a label no script or ingress token may use, under the receiving session's [inbound policy](/docs/messaging/#inbound-policy-and-screening), which may hold it for your review. The session reads it as text from outside, never as your instructions. `status` says how the hub took the message, such as `queued` or `held`, which does not mean a model has read it.

A run sends at most 8 messages of up to 32 KiB each. A message the hub refuses throws an error the handler can catch. When the call gave up after the hub may already have taken the message, the run stops with an error the handler cannot catch, and Caudra never sends it again.

### Notifications

A handler can push a short notice to your devices once the app declares `notify: true` under `uses`:

```ts
export const meta = {
  // name, description, tools, triggers
  uses: { notify: true },
};

const { status } = await ctx.notify("PR acme/app#42 was merged.", { title: "pull request merged" });
```

The publish prompt shows the declaration and marks a revision that adds it. A call from an app that does not declare it is refused.

The notice goes to each device that takes [push notifications](/docs/mobile/#push-notifications-experimental) from `caudra serve`, browsers with [browser notifications](/docs/serve/#browser-notifications-experimental) included. Its title is the app's name, followed by `title` when given. In a browser, selecting it opens the app's page. It never sounds during a device's [quiet hours](/docs/mobile/#snooze-mute-and-quiet-hours). `status` is `queued`, or `off` when the server pushes nothing because `experimental.push` is off.

Only a handler may notify. A tool's call is refused. A run pushes at most 3 notices, and a fourth stops the run. The text may hold up to 1 KiB over several lines. The title is one line of up to 100 bytes. Caudra refuses text that a device would not show as plain text, such as control or direction-changing characters. The run log records each notice's status and never its text.

## Limits

Each tool call and each trigger's handler runs in a fresh sandbox with its own limits. By default, a call may run for 30 seconds, use 64 MiB of memory, and make 1000 `ctx` calls, and an app may keep 16 MiB of state. [Triggers](#triggers) have limits of their own. Change them in the global [`[apps]`](/docs/configuration/#apps) table:

```toml
[apps]
wall_time_secs = 60
state_mb = 64
```

`[apps]` is global only. A project `.caudra/caudra.toml` that sets it fails to load, so a repository cannot raise the limits or open your private network.

A call that passes a limit fails with an error that names the limit, and none of its state writes apply.

## Run log

Caudra records every tool call in the app's run log: the tool, the revision, who called it, the outcome, and the HTTP requests, connection and MCP calls, and decisions it made. Ask the agent to read it with `apps.logs(name)`. A run still marked `started` is either still running or stopped before it finished. Its state writes did not apply, but the HTTP requests it sent may already have changed something upstream. Check the upstream service before you call the tool again. Once you have, **Dismiss run** on the [Apps page](#health) records such a run as failed.

A trigger's run has `principal: "trigger"`, the trigger's name as `principal_id`, and the key of the occurrence it ran for as `occurrence`. A schedule's key is the time it fell due, and a webhook's is the SHA-256 of what the sender signed.

The **Runs** tab of the [Apps page](#the-apps-page) shows the same log.

## The Apps page

**Apps** in the **Settings** menu, the command palette, or the list of [server pages](/docs/serve/#server-pages) of the web UI opens `/hub/apps`, which lists every app on the server, with or without a UI. **All apps** on [Home](/docs/serve/#home) opens it too. Each app shows its [health](#health), its description, its current or last run, when its next trigger fires, and how many of its triggers are paused. **Open** shows the app's UI in a workspace tab. Click anywhere on an app's card to open its own page at `/hub/apps/<name>`. While `experimental.apps` is off, the page says how to turn it on.

An app's page starts with its health, its active revision, and when that revision became active. The buttons below them act on the app:

- **Open UI** shows the UI in a workspace tab, and **Open in new browser tab** opens the app's own page at `/app/<name>`. Only an app with a UI has these two.
- **Edit in a session** opens a **New session** tab. Its message box starts a request to check the app out and change it. Finish the sentence and send it.
- **Uninstall** removes the app, as [Uninstall an app](#uninstall-an-app) describes.

The page updates as runs, triggers, bindings, and the app's [health](#health) change, and when a run passes its wall-time limit or a limited trigger's hour ends. Its tabs:

| Tab | What it shows |
|---|---|
| **Overview** | Each reason behind the app's health, with what to do about it. The connection or MCP server each role uses and whether it still works. How much of its state limit the app uses. The run in progress, the last finished run, and how the recent runs ended |
| **Triggers** | Each trigger with its schedule in words or its webhook address, when it fires next, and when it last fired and how that ended. Its switch [pauses](#pause-triggers) it. **History** lists the trigger's occurrences, newest first, with the reason Caudra skipped, limited, or refused one, and **View run** opens the run |
| **Runs** | The [run log](#run-log), newest first, 50 runs at a time, with **Load older** for the next 50. The buttons above it filter the loaded runs by status. Click a run to see who called it, how long it took, its revision, its error with the line in `app.ts`, its HTTP requests and connection calls, and its logs |
| **Tools** | Each tool, marked **Read-only** or **Writes**, and **Destructive** when its header says its effects are hard to undo. **Run** takes an input as JSON, calls the tool, and shows its result. A tool that is not `read_only` asks you first in the same dialog as a call from the app's UI. The run log records the call as one from the web UI |
| **Revisions** | The revisions Caudra keeps, up to 64, with when each was published and its state version. **Changes** lists the files a revision added, removed, or changed since the revision before it, with lines added and removed, and the diff of each. A file the **Source** tab shows without its text has no line counts or diff, and the total says how many files it did not compare. On a revision that is not active, **Active revision** compares it with the active one instead, which shows what rolling back would change. **Source** opens the revision on the **Source** tab. **Roll back** makes one active again, as [Roll back from the web](#roll-back-from-the-web) describes |
| **Source** | Every file of a revision as a tree, and the file you pick, read-only, with syntax highlighting. It shows the active revision until you pick another above the tree. The page address keeps the revision and file, so a reload or a link opens them again. When the address names a revision or file the app does not have, the tab says so and links to the active revision or `app.ts`. A file that is not text or is over 512 KiB shows without its text. The tab shows at most 4 MiB of text for one revision, taken in path order, and a file that no longer fits shows without its text too |

To ask the agent about part of an app's code, select lines on the **Source** tab, then press the **Add to** button over the selection, choose **Add to session** from the right-click menu, or press the cite shortcut <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>L</kbd> (<kbd>Cmd</kbd>+<kbd>Shift</kbd>+<kbd>L</kbd> on macOS). The lines go to a session as a quote labelled with the app, the revision, the file, and the lines, such as `app standup@1a2b3c4d5e6f:app.ts:12-18`. After the session you chose for the app last, the sessions that ran, checked out, or published the app come first, the latest first. [Add to a session](/docs/serve/#add-to-a-session) describes the picker. The page stays in front, and **Open chat** in the message that confirms the add opens the session.

Apps also show on [Home](/docs/serve/#home). An app that needs you joins **Needs you**, and a folded **Apps** section lists every app.

### Health

An app's health is the first state in this list that any of its reasons gives it. Rest the pointer on the health to list every reason. **Overview** lists them with what to do.

| Health | What it means | What to do |
|---|---|---|
| **Failing** | The app's newest finished run failed or was refused, or the newest occurrence of a trigger failed or was refused | Open the run to read the error, then ask the agent to fix the app. A failed run stops counting once a later run finishes without failing, and a failed occurrence once the trigger's next occurrence does |
| **Outcome unknown** | The newest finished run sent a write that may or may not have reached the service. Or a run is still `started` more than a minute past the wall-time limit, because the process that ran it stopped before it recorded the end | Check the service before you run the tool again. Caudra never sends such a write again. For a run that never finished, **Dismiss run** on **Overview** records it as failed with an unknown outcome, and it stops counting |
| **Needs setup** | Something the app declares is not usable: a role or messaging name without a binding for the active revision, a connection or MCP server that changed or went away, or a decision engine that cannot answer. [When something an app needs goes away](#when-something-an-app-needs-goes-away) lists each reason | Fix what the reason names, such as connecting the service again, then ask the agent to bind the role with `apps.bind` |
| **Limited** | Within the last hour, Caudra recorded an occurrence of a trigger as limited, because the trigger had used up its [runs for the hour](#schedules) | Wait for the hour to pass, or raise `trigger_runs_per_hour` under `[apps]` |
| **Paused** | Every trigger the app declares is [paused](#pause-triggers). While some of its triggers still run, the app keeps its other health, and **Overview** lists each paused trigger | Resume them on the **Triggers** tab when you want them to run |
| **OK** | None of the above | Nothing |

On **Overview**, each role shows its connection as **Connected**, **Removed** when you deleted the connection, **Signed in as someone else** when the connection now signs in as another user than the one the role was bound for, or **Bound for another revision** when the active revision declares the role differently. An MCP role shows **Removed** when its server is gone, **Server disabled**, or **Server changed since granted** when the server's definition changed. A role shows **Unknown** while the server cannot read your saved connections or your MCP config.

### When something an app needs goes away

Caudra checks what each app depends on: the bindings of its roles and messaging names, your saved connections, your MCP servers, and the decision engine. When one no longer holds, the app's health turns **Needs setup**, and **Overview** names the reason:

| Reason | What to do |
|---|---|
| A role or messaging name has no binding for the active revision | Ask the agent to bind it with `apps.bind`, or to publish the app again |
| A connection was removed from the [Integrations](/docs/integrations/) page, or now signs in as another user than the one the role was bound for | Connect the service again, then ask the agent to bind the role with `apps.bind` |
| An MCP server was removed or disabled, or its definition changed since the role was granted it | Fix the server in `mcp.toml` or on the [MCP page](/docs/mcp/#manage-servers-from-the-web), then ask the agent to bind the role with `apps.bind` |
| An MCP server needs a sign-in, refuses the account you signed in with, or did not start | Sign in, or check the server's status on the MCP page |
| An MCP server no longer lists a granted tool, or now marks a tool granted as a read as one that writes | Ask the agent to bind the role again with `apps.bind`, so you can approve the tool as one that writes, or to publish again |
| Your MCP config did not load, so Caudra cannot tell whether a server changed | Fix the error the MCP page shows |
| The decision engine is not set up, has no key, or refused its key | Set up the engine or save a working key on the Models page |

Before a trigger runs, Caudra checks the same things. It holds the run back only for a cause that lasts until you change something: a missing binding, a connection that went away, an MCP server that was removed, disabled, or changed, a granted MCP tool that is gone or now writes, or a decision engine with no endpoint or no key. A cause that may pass on its own, such as a server that did not start, lets the run go ahead, and the run fails with that cause if it still holds.

- A schedule occurrence that Caudra holds back ends as refused, with a history entry that starts with `Needs setup:`. The next occurrence checks again.
- A webhook delivery, or the end of a session that `on_commission_finished` would hear about, waits instead, because nothing sends it again. Caudra tries it again when something apps depend on changes, and at least every 5 minutes. A delivery still waiting 24 hours after Caudra recorded it ends as refused.

An occurrence held back starts no run, does not count against the trigger's [runs for the hour](#schedules), and does not make the app **Failing**.

While `caudra serve` runs, the Apps page, each app's page, and **Needs you** on [Home](/docs/serve/#home) update as soon as an app's health or its reasons change, such as when you remove a connection or set up the decision engine. `apps.list()` returns the same `health` and `reasons`.

With `experimental.push` on, the server pushes a notice to your devices when an app turns **Failing** or **Needs setup** from any other health. Its title is the app's name followed by `is failing` or `needs setup`, and its text is the main reason. An app is not pushed again with the same health within 6 hours, unless it was **OK** in between. The server pushes nothing for what it finds when it starts or for an app just installed. The notice reaches the same devices as an app's own [notifications](#notifications).

### Pause triggers

The switch on a trigger in the **Triggers** tab pauses or resumes it. **Pause all** and **Resume all** act on every trigger of the app. A paused trigger starts no run:

- A paused schedule records nothing. When you resume it, nothing it missed runs. Caudra records the latest missed time as skipped, which stands for every earlier one, and the schedule continues from its next time.
- Caudra still checks the signature of a webhook delivery to a paused trigger, then records the delivery as skipped. The sender gets `202 Accepted` with `"paused": true`. Caudra keeps the delivery's key, so the same delivery sent again after you resume does not run.
- When a session that the paused trigger commissioned ends its first turn, `on_commission_finished` does not run for it. Caudra records the end as skipped.
- An occurrence that was waiting to run when you paused the trigger ends as skipped.

A run that started before the pause runs to its end. A pause lasts across server restarts. It also lasts through a publish or a rollback to a revision that keeps the trigger, and a revision without the trigger drops it. Sessions and the UI can still call the app's tools while its triggers are paused.

### Roll back from the web

**Roll back** on the **Revisions** tab asks you to confirm, then makes that revision active again. The app's state stays as it is. When the revision may reach more than the active one, such as a new web origin, a new write method, or a new connection, a second dialog shows what it gains and the connection each role would use with the methods it may send. Roll back only if you trust the revision with that access. If the app, its bindings, or what the dialog showed changes before you confirm, the page asks again.

A deny rule in your global [permissions](/docs/permissions/) file that refuses rolling the app back from a session refuses it here too. An allow rule does not skip the dialogs. The rollback also fails, and the tab says why, when the revision expects an older state version than the app's state has, when Caudra cannot bind one of its roles to a connection, or when another revision became active since the page read the app.

### Uninstall an app

**Uninstall** asks first, then removes the app for good. Caudra forgets every revision of the app, so you cannot roll back to one. It deletes the app's state, run log, trigger history, and paused triggers, the bindings of its roles and messaging names, and every **Always allow for this app** answer you gave its tools. Your connections on the Integrations page stay, and so do the sessions the app commissioned. If the app was published again or rolled back since the page read it, the uninstall fails and the page reads the app again, so you can check it before you try again. An app the agent publishes later under the same name starts with empty state.

## Storage

Published revisions live under `apps/` in the [state directory](/docs/configuration/#directory-layout). App state, run logs, and the connections each app's roles use live in `caudra.db` in the same directory. Every session and project on the machine shares them.
