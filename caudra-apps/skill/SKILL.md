---
name: caudra-app-dev
description: Write, test, publish, and debug Caudra apps, the TypeScript tools with durable state that the `code` tool calls as `await <app>.<tool>(input)`. Use when the user wants a rule, a tracker, or an integration kept in code rather than in a prompt.
---

# Writing Caudra apps

This guide covers everything needed to write an app. You do not need the user docs as well.

## 1. What an app is

An app is a directory with one `app.ts` and, optionally, `tests/*.json` and a web UI under `ui/` (section 7). `app.ts` exports a `meta` header that names the app and its tools, then one async function per tool. Once published, each tool is a method of the app's namespace in the `code` tool:

```js
const { count } = await standup.add_note({ text: "ship the release" });
```

A tool takes one input object, checked against its JSON Schema before the tool runs, and returns a JSON value. It keeps durable key-value state in `ctx.state`, and it may call the HTTP origins its header declares, with secrets the host adds for it, and the user's connections to services such as Jira or GitHub, with tokens the host adds for it. Every call runs in a fresh isolate on the app's published revision and is recorded in the app's run log.

Write an app when a rule should apply the same way every time: a checklist with limits, a tracker that refuses duplicates, or an API wrapper that always sends the right headers. Code enforces the rule, so the model cannot skip it. For a one-off computation, a `code` snippet is enough.

A hook belongs to one session and acts only while that session is open. An app runs with no session open, or has a UI or webhook.

For a reminder or check that only this session needs while it is open, write a hook instead (the `caudra-hooks` skill).

## 2. The workflow

Draft, check, test, publish, then call:

1. Start from a directory. For a new app, write `app.ts` into a new directory under the scratch directory. To change a published app, `const { dir, revision } = await apps.checkout("standup")` writes its active revision into a fresh scratch directory. Keep `revision` for the publish in step 5. `apps.checkout("pstack/benny")` or `apps.checkout("pstack/watch_pr")` writes an app pstack ships, and `revision` is then the active revision of the installed app of that name, or `null`. Its pstack page says what to add to the header before you publish it.
2. `await apps.validate(dir)` parses the header, type-checks `app.ts` against the `ctx` declarations below, and parses every test. It returns `{ ok, meta, diagnostics }`. Each diagnostic names its file, line and column.
3. `await apps.test(dir)` runs every `tests/*.json` case offline with scripted HTTP and connection answers and a fixed clock. It returns `{ passed, failed, results }`, where each result lists its failures.
4. `await apps.try(dir, "notes", {})` runs one read-only tool of the draft for real. It asks the user first, and it records nothing. It reads the installed app's state only when the draft has the installed app's name and could be published under it. Otherwise it starts from an empty state. A try never gets secret values or reaches a connection, so a request that needs either throws a `"refused"` error.
5. `await apps.publish(dir, { expected: revision })` publishes the draft if `revision` is still the active one. Without `expected`, publish expects the revision active when the call is made. Use `null` for an app that was never published. It refuses a draft that does not validate. The prompt shows the name, the previous and new revisions, a diff of `app.ts`, and what the new revision may reach that the old one could not. A new origin, secret, or tool, a tool that may now write or delete, a new role, service, or write method under `uses.connections`, a new or changed trigger, or a new or wider `uses.sessions.cwd` directory, a new `uses.sessions.message` name, or a new `on_commission_finished` handler shows in the prompt. Publishing follows the user's permission rules like any other write: YOLO, Auto, autopilot, and an allow rule that names the app skip the prompt, and a deny rule refuses the publish. A rollback asks the same way. Publishing also binds each role to a connection, as section 4 describes.
6. Call the tools: `await standup.notes({})`. Read the run log with `await apps.logs("standup")`.

`apps.list()` shows every installed app with its active revision, tools, capabilities, and whether a builtin module or an MCP server shadows its name. `apps.rollback(name, revision)` makes an earlier revision active again, and `apps.call(name, tool, input)` calls a tool by name, which reaches a shadowed app too.

Each tool call asks permission as `app:<app>.<tool>` until the user allows it. A tool marked `read_only` may run in plan mode and in read-only sessions. Publishing, rolling back, and calling other tools may not.

A snippet calls each app at the revision it saw when it started. If the app is published again or rolled back while the snippet runs, or before a resumed snippet continues, the call fails without running.

## 3. The header

`meta` must be the first statement of `app.ts`. It is read without running the file, so it holds literals only: strings, numbers, booleans, arrays and objects, with no variables, calls, or template strings.

```ts
export const meta = {
  name: "standup",
  description: "Keeps today's standup notes.",
  tools: {
    add_note: {
      description: "Adds a note to today's standup.",
      input: { type: "object", properties: { text: { type: "string" } }, required: ["text"] },
      output: { type: "object", properties: { count: { type: "integer" } } },
    },
  },
  uses: { http: ["https://status.example.com"], secrets: ["STATUS_TOKEN"] },
};
```

- `name`: `^[a-z][a-z0-9_]{0,31}$`. It becomes the namespace, so it cannot be the name of a builtin module such as `history` or `apps`, a JavaScript global, or a connected MCP server. Publish refuses such a name.
- `description`: what the app is for, at most 1024 bytes.
- `tools`: at most 32. Each key is the tool's name, a JavaScript identifier that does not start with `__`, and `app.ts` must export an async function of that name. Each tool has:
  - `description`: what it does and what it refuses. Its first sentence is the line the model sees beside the tool's signature.
  - `input`: a JSON Schema whose `type` is `"object"`. The method's TypeScript signature is generated from it, and the host checks every input against it before the tool runs. Set `additionalProperties: false` to catch misspelled keys.
  - `output` (optional): a JSON Schema the result must match. A result that does not match fails the call.
  - `read_only` (optional, default `false`): the tool never writes state and sends only GET and HEAD requests. The engine enforces both.
  - `destructive` (optional, default `false`): the tool deletes or overwrites something that cannot be recovered.
- `uses.http`: origins such as `"https://api.example.com"`, at most 16. HTTPS, or plain HTTP for `localhost`, names under `.localhost`, and loopback or private IP addresses. A request to any other origin fails.
- `uses.secrets`: names such as `"GITHUB_TOKEN"` (`[A-Z_][A-Z0-9_]*`), at most 16. A tool can send a declared secret in a header but can never read its value.
- `uses.connections`: roles, at most 16, each a connection to a service the user connected on the Integrations page of the web UI. The key is the role's name, a lowercase identifier the tools use. The value is the service, one of `"github"`, `"gitlab"`, `"gitea"`, `"forgejo"`, `"codeberg"` or `"jira"`, or `{ service, write }`, where `write` lists the methods besides GET and HEAD the role may send, such as `["POST"]`.
- `triggers` (optional): what runs a handler without a chat, at most 16, under `caudra serve` only. See Triggers in section 4.
- `uses.sessions` (optional): `{ cwd: ["/home/alice"], message: ["@ci-watch"] }`, with at least one of the two. `cwd` lists the absolute directories a trigger's handler may open agent sessions in with `ctx.sessions.commission`. `message` lists the messaging names, each with its `@`, of the sessions `ctx.sessions.message` may write to. Publishing binds each name to the session that holds it then, and fails for a name no open session holds. The publish prompt shows the directories and each bound session, and marks a new or wider directory, a new name, or a binding that moves to another session. `true` is refused.
- `uses.notify` (optional, default `false`): `true` lets trigger handlers call `ctx.notify`. The publish prompt marks it when you add it.
- `uses.decisions` (optional, default `false`): `true` lets tools and handlers call `ctx.decisions`. The publish prompt marks it with the engine's host, or `(not configured)`.
- `uses.models` (optional, default `false`): `true` lets tools and handlers call `ctx.models`, which costs what the model costs. The publish prompt marks it when you add it.
- `uses.embeddings` (optional, default `false`): `true` lets tools and handlers call `ctx.embeddings`. The publish prompt marks it with the endpoint's host, or `(not configured)`.
- `uses.mcp` (optional): roles, each one of the user's MCP servers: `{ tracker: { server: "linear", tools: ["list_issues", "create_issue"] } }`. The key is the role's name. `server` is the server's name in the user's global mcp.toml or hub, and defaults to the role's name. `tools` lists the tools the role may call, at least one. A project's `.caudra/mcp.toml` never counts.
- `state_version` (optional, default `0`): see section 6.

`uses.apps` is reserved for a later release and is refused for now.

## 4. Tools and `ctx`

Every tool is `export async function <name>(input, ctx)`. `app.ts` has no imports, and the runtime has the ES2022 built-ins with no Node or browser API: no filesystem, `fetch`, timers or sleep. Helpers and constants beside the tools are fine.

```ts
interface AppContext {
  state: AppState;
  http(request: HttpRequest): Promise<HttpResponse>;
  /** The roles in `meta.uses.connections`. */
  connections: Record<string, Connection>;
  /** Trigger handlers only. */
  sessions: AppSessions;
  /** Trigger handlers only: pushes `text` to the user's devices. */
  notify(text: string, options?: { title?: string }): Promise<{ status: "queued" | "off" }>;
  /** Needs `uses.decisions`: the user's decision engine. */
  decisions: AppDecisions;
  /** Needs `uses.models`: one question to one model, answered as an object. */
  models: AppModels;
  /** Needs `uses.embeddings`: the user's embedding endpoint. */
  embeddings: AppEmbeddings;
  /** The roles in `meta.uses.mcp`. */
  mcp: Record<string, McpServer>;
  log(...parts: unknown[]): void;
  /** Unix milliseconds. */
  now(): number;
}
```

Throw an `Error` to refuse a call. Its message reaches the caller, so say what was wrong and what would be accepted. When the tool throws, none of its state writes apply.

Read the time with `ctx.now()`, never `Date.now()`, and build dates from it: `new Date(ctx.now())`. Tests set that clock, so a tool that reads it stays testable.

`ctx.log(...)` adds a line to the call's log, at most 100 lines and 64 KiB per call.

### State

```ts
interface AppState {
  get<T = any>(key: string): Promise<T | undefined>;
  entry<T = any>(key: string): Promise<StateEntry<T> | undefined>;
  put(key: string, value: unknown, options?: { expect?: StateExpect }): Promise<void>;
  delete(key: string, options?: { expect?: StateExpect }): Promise<void>;
  /** Entries whose keys start with `prefix`, in key order: 100 by default, at most 1000. */
  list<T = any>(prefix: string, options?: { after?: string; limit?: number }): Promise<StateEntry<T>[]>;
  batch(ops: StateOp[]): Promise<void>;
}
```

State belongs to the app, not to a session, and lasts across revisions. A call's writes apply together when it returns, and its own reads see them. If another call changed a key this call read, the call fails with a conflict and none of its writes apply. Pass `expect: "any"` to write regardless, `"absent"` to create only, or a revision number from `entry()` to update only that revision. `batch` applies every operation or none.

Keep keys short and structured, such as `notes/2026-01-01`, so `list(prefix)` can page through them. An app keeps at most 16 MiB by default.

### HTTP

```ts
interface HttpRequest {
  method?: "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE";
  url: string;
  query?: Record<string, string | number | boolean>;
  headers?: Record<string, string>;
  json?: unknown;
  body?: string;
  /** A secret from `meta.uses.secrets`, sent as `Authorization: Bearer <value>`. */
  bearer?: string;
  /** Header names, each with the secret from `meta.uses.secrets` it carries. */
  secret_headers?: Record<string, string>;
  /** Seconds, at most 30. */
  timeout?: number;
}

interface HttpResponse {
  status: number;
  headers: Record<string, string>;
  text: string;
  json?: any;
}
```

`ctx.http` sends once with no retries and follows no redirects to another origin. Any status comes back as a response, so check `status` yourself. A failed request throws an `AppError` whose `kind` is `"timeout"`, `"transport"`, `"refused"` or `"unavailable"`, which a tool may catch. Loopback and private addresses, `localhost` included, are refused unless the user sets `[apps] allow_private_network = true`. A URL with a user name or password in it is refused. Response bodies past 1 MiB are cut.

Secrets come from the session's secrets (`request_secret`), then `[agent.shell_env] set`, then the environment Caudra started in. When one is unset, the request throws a `"refused"` error that names it. Ask the user to save it with `request_secret`. The host replaces each secret value a call sent with `[secret:NAME]` in the call's result, error, logs and effects, and in the response headers and bodies the tool reads, including the value written as a JSON string. It matches the exact value only, so never return a secret, encoded or not.

### Connections

```ts
interface Connection {
  request(
    method: "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE",
    path: string,
    options?: { query?: Record<string, string | number | boolean>; headers?: Record<string, string>; json?: unknown; body?: string; timeout?: number },
  ): Promise<HttpResponse>;
  /** One issue, with its description and comments. */
  issue(key: string, options?: { repo?: string }): Promise<IssueDetail>;
  /** Open issues assigned to the user for an empty query, else issues matching it. */
  search(query: string, options?: { cursor?: string; repo?: string }): Promise<{ items: Issue[]; next_cursor: string | null }>;
}
```

`ctx.connections.tracker.issue("PROJ-7")` and `search(query)` read an issue tracker and answer in the same shape for every service. On GitHub and GitLab, pass the repository: `issue("12", { repo: "octo/hello" })`, `search("", { repo: "group/project" })`. On Gitea, Forgejo and Codeberg, `repo` is optional and a key such as `octo/hello#12` names it. Jira takes no `repo`.

`request` calls the service's REST API with the connection's token, which the tool never sees. Its `path` is relative to the API root and unencoded: `issue/PROJ-7/comment` on Jira (root `/rest/api/3`), `repos/octo/hello/issues` on GitHub. A path holding `..`, `%`, `?`, a scheme or an empty segment stops the call. Put query parameters in `query`; `sudo` and `_method` stop the call. Only these headers may be set: `accept`, `content-type`, `if-match`, `if-none-match`, `if-modified-since`, `if-unmodified-since`, `x-github-api-version` and `x-atlassian-token`. Any other header stops the call. A redirect out of the API root fails the request.

The API root bounds what a role reaches. Jira's `/rest/agile/1.0` lies outside `rest/api/3`, and GitHub Enterprise's GraphQL lies outside `/api/v3`. On github.com, GraphQL queries are POSTs to the REST root, so a role granted POST can also send mutations. A response past 1 MiB fails with a catchable error, where `ctx.http` would cut the body. Connection requests are never answered from a cache.

Publishing binds each role to one of the user's connections of its service. With one, the publish uses it. With several, the publish fails and lists them by id and label, and you publish again naming one: `apps.publish(dir, { connections: { tracker: "<id or label>" } })`. With none, the publish fails, and the user must connect the service on the Integrations page first. A role keeps its connection while its service stays the same. `apps.bind(name, role, connection)` moves a role to another connection and asks the user as a publish does.

Every role may send GET and HEAD. Caudra treats them as reads, so a service whose GET or HEAD changes data is outside what a grant controls. A role sends another method only when `write` lists it and the user granted it at publish. A read-only tool sends only GET and HEAD. Any other request stops the call before it is sent, and no `catch` hides that. The token is hidden as `[secret:connection:<role>]` everywhere the tool and the run log see. A failed connection call throws an `AppError`, with `kind` `"not_found"` for an unknown issue.

A call through a connection that was removed, or that now signs in as another user than the one the role was bound to, throws a `"refused"` error before anything is sent: ask the user to bind the role again with `apps.bind`, or publish again. `apps.bind` binds for the revision its prompt shows and fails once the app was published again since.

A connection call that runs out of time or is cancelled before it was sent throws a catchable `"timeout"`. A method other than GET or HEAD that may already have reached the service ends the call with the error kind `unknown_outcome`, which no `catch` hides, and its effect records `"outcome": "unknown"`. Never retry it blindly: read the service first.

### MCP servers

```ts
interface McpServer {
  /** Arguments must be an object. `timeout` is in seconds, at most 30. */
  call(tool: string, args?: Record<string, unknown>, options?: { timeout?: number }): Promise<McpResult>;
}

interface McpResult {
  text: string;
  structured?: unknown;
  /** The server says the tool failed. */
  is_error: boolean;
  /** The answer was over 1 MiB and was cut. */
  truncated?: boolean;
}
```

Publishing binds each role to its server, starts it to list its tools, and fails while the server is missing or disabled, does not list a declared tool, or lists one the user's global `disabled_tools`, `allowed_tools` or deny rules keep from every agent. Name another server with `apps.publish(dir, { mcp: { tracker: "<server>" } })`. Each tool is granted as a write unless a server Caudra recognises marks it `readOnlyHint` or the user vouched for it as read-only in /permissions. A server a hub lends is never recognised. The prompt marks each write with a `*`: `+ mcp tracker -> linear (list_issues, create_issue*)`. A read-only tool calls only tools granted as reads. A run makes at most 32 calls.

A call through a server whose definition changed since the grant, or a tool granted as a read that the server now marks as a write, throws a `"refused"` error before anything is sent: publish again, or rebind with `apps.bind(name, role, "<server>")`. A server that was removed, is disabled, needs a sign-in on the MCP page, or did not start throws `"unavailable"` or `"refused"`. A write that times out or loses its server after it was sent ends the call with `unknown_outcome`, as a connection write does. The run log records the role, server, tool and any error, never the arguments or the answer. `apps.try` refuses every call. In a test, script each call in order: `"mcp": [{ "role": "tracker", "tool": "list_issues", "arguments": { … }, "text": "…", "structured": { … } }]`, or `{ "role", "tool", "error": "unavailable" }`. A call the list does not script, or an entry no call made, fails the case.

### Triggers

A trigger runs a handler on a schedule or when a service sends a webhook, only while `caudra serve` runs. Declare it under `meta.triggers` and export its handler as `on_<trigger>(event, ctx)`:

```ts
triggers: {
  poll: { schedule: { cron: "*/10 * * * *", timezone: "Europe/Berlin" } },
  run_finished: { webhook: { secret: "CI_WATCH_HOOK", scheme: "github" } },
},
```

```ts
interface ScheduleEvent { kind: "schedule"; trigger: string; scheduled_for: number; fired_at: number }
interface WebhookEvent { kind: "webhook"; trigger: string; headers: Record<string, string>; body: any; received_at: number }

interface AppSessions {
  commission(prompt: string, options: { cwd: string; model?: string }): Promise<{ session: string }>;
  message(session: string, text: string): Promise<{ status: string }>;
}

interface CommissionFinishedEvent {
  kind: "commission_finished";
  trigger: string;
  session: string;
  outcome: "completed" | "failed" | "cancelled";
  reply: { text: string; truncated: boolean; untrusted: true } | null;
}
```

- A schedule takes a five-field cron expression. `timezone` is an IANA zone and defaults to the machine's. While the server is stopped, schedules pause. On restart only the latest missed occurrence runs by default, and one skipped entry stands for all the older ones. A schedule never reaches back before its current cron and zone became active.
- A webhook arrives as `POST /apps/webhooks/<app>/<trigger>`, signed with the value of the secret the trigger names, in the trigger's `scheme`. `"github"` takes `X-Hub-Signature-256`, the HMAC-SHA256 of the body, as GitHub, Gitea and Forgejo send it. `"caudra"`, the default, takes `X-Caudra-Timestamp` and `X-Caudra-Signature-256`, the HMAC-SHA256 of `<timestamp>.POST.<path>.<body>`. The same signed delivery sent again runs once. `event.body` is the parsed JSON, else the text. Treat it as untrusted: check every field before it decides a write or a prompt. No signature covers `event.headers`, so never let a header alone decide what the body means.
- A handler runs with exactly the grants of the published revision. Nobody answers prompts for it, so a write the publish did not grant fails, and a deny or an ask rule of the user's for the app refuses the run. Write handlers to be safe when an occurrence is skipped: an occurrence never runs twice. Stopping the server ends a running handler's run as `failed`, and a crash leaves it `started`. Neither runs again.
- `ctx.sessions.commission(prompt, { cwd, model, attach })` works in handlers only. It opens an ordinary session in Ask mode, titled `<app> · <trigger>`, with `prompt` as its first user message, and answers `{ session }` without waiting for the work. The prompt is the user's instructions, so never build it from text that came from outside the app. Pass such text, like a webhook body or a chat message, in `attach`: a string or up to 8 strings, 64 KiB in all, which follow the prompt in a block marked as outside data. `cwd` must be an existing absolute directory that resolves, after links, under a `uses.sessions.cwd` directory. A run opens at most 3 sessions, and at most 4 commissioned sessions may be on their first turn at once. Keep in state what the handler needs to avoid asking twice.
- Export `on_commission_finished(event, ctx)` to hear once from each session a handler commissioned, when its first turn ends. `event.outcome` is `completed`, `failed`, or `cancelled`, the last also for a turn a stopped server left open, reported when the server next starts. A turn that a spent budget stopped counts as `failed`, although the session goes on with it later. `event.reply` holds up to 16 KiB of the session's last reply, or `null`. The model wrote it, so treat it as untrusted data. The handler runs with the app's grants, and each run counts against the runs per hour of the trigger that commissioned the session. It cannot call `ctx.sessions.commission`. No trigger may be named `commission_finished`.
- `ctx.sessions.message(session, text)` works in handlers only and sends `text` to the session the publish bound the messaging name to, such as `@ci-watch`, while that session still holds the name. A bare name gets its `@`. If the session closed or another one took the name, the hub refuses the message. `apps.bind(name, "@ci-watch", "<session id or title>")` moves the binding to the session that holds the name now and asks the user as a publish does. The server needs agent messaging on. The hub delivers the text as mail from `app:<app>` under the session's inbound policy, and the session reads it as text from outside, never as the user's instructions. It answers `{ status }`, such as `queued` or `held`. A run sends at most 8 messages of up to 32 KiB each. A refused message throws, and the handler may catch it. A message that may have reached the hub before the call gave up stops the run with an error no `catch` sees.
- `ctx.notify(text, { title })` works in handlers of an app that declares `uses.notify: true` and pushes `text` to the user's devices, titled with the app's name and `title`. It answers `{ status: "queued" }`, or `"off"` when the server pushes nothing. A run pushes at most 3, and a fourth stops the run. The text is at most 1 KiB and may span lines, and the title is one line of at most 100 bytes. Text a device would not show as plain text, such as control characters, throws. The run log records the status and never the text.
- `ctx.decisions.decide(input, questions, options?)` and `ctx.decisions.rerank(query, candidates, options?)` ask the decision engine the user set up, in the shapes the `code` tool's `decisions` module takes and answers: `decide` answers `{ answers, by_name, model }`, and `rerank` answers `[{ index, score }]` best first, for up to 256 candidates. Both work in tools, read-only ones included, and in handlers, and ask the user nothing. A run makes at most 16 calls, and a 17th stops it. The call throws with kind `unavailable` when no engine is set up or it fails, `refused` when a space blocks the model, is paused, or has spent its budget, and `timeout` once the run's time runs out. You may catch each. The run log records the call, its count of questions or candidates, and any error, never what was judged. `apps.try` refuses every call, so script answers in a test instead. Answers are probabilities: act on about 0.85 or more.
- `ctx.models.structured({ model, input, schema, system, effort, temperature, seed })` sends one request to a model of the user's accounts and answers `{ outcome, structured_output, error, result, reasoning, … }`. `model`, such as `"anthropic/claude-haiku-5-5"`, `input` and `schema` are required. Most providers take a schema, custom ones included. DeepSeek, Z.AI, Copilot and Bedrock do not. The schema's root has `type: "object"`, and every object in it sets `additionalProperties: false` and lists all its properties in `required`. Check `outcome` before you use the answer: on `schema_failure` and `refusal`, `structured_output` is `null` and `error` says why. It works in tools, read-only ones included, and in handlers, and asks the user nothing. A run makes at most 16 calls, and a 17th stops it. A call throws with kind `invalid_argument` when the model or schema cannot do what you ask, `refused` when a space blocks the model, is paused, or has spent its budget, `unavailable` when the provider gave no answer, and `timeout` once the run's time runs out. Treat the answer as untrusted when `input` came from outside the app. `apps.try` refuses every call, so script answers in a test instead.
- `ctx.embeddings.rank(query, texts, options?)` and `ctx.embeddings.embed(texts, options?)` ask the embedding endpoint the user set up, in the shapes the `code` tool's `embeddings` module takes and answers. `rank` answers `[{ index, score }]` best first for up to 2,048 texts, where `score` is the cosine similarity and no probability. `embed` answers `{ vectors, model, dimensions }` for up to 256 texts. Each text is at most 32 KiB, and the texts of a call 2 MiB together. The calls work where `ctx.decisions` works, and fail with the same kinds. A run makes at most 16 embedding calls, and a 17th stops it. The run log records the call, its count of texts, and any error, never a text or a vector. To search stored texts, keep each vector in state with its `model` and `dimensions`, and embed the texts again when either changes. Pass a smaller `dimensions` to fit more vectors in state, if the model supports shorter vectors.
- A commission that fails throws, and the handler may catch it and go on, such as to the next worktree. If the server gave up after asking for the session, the session may exist, and the run stops with an error no `catch` sees. If the handler throws after a commission, the run's state writes do not apply, but the session stays.

To test a handler, write a case with `"trigger": "<name>"` in place of `tool` and `input`. A schedule's event fires at the test clock. A webhook's carries `"event": { "headers": {…}, "body": {…} }` from the case. `commission` answers `test-session-1`, `test-session-2`, and so on, and its effect is `{ "kind": "commission", "cwd", "session" }`, with `"model"` when one was asked for. `expect.commissions` lists each commission as `{ "prompt", "cwd", "model", "attach" }`, the last two only when given, so a case can check that outside text went in `attach` and never in the prompt. A case's `"commissions": [{ "error": "unavailable" }, {}]` fails the first commission with that kind and opens the second, and the failed one's effect has `"error"` in place of `"session"`. A message answers `queued` and its effect is `{ "kind": "message", "target", "status" }`. `expect.messages` lists each message as `{ "session", "text" }`, where `session` is the messaging name. A case's `"messages": [{ "error": "unavailable" }, { "status": "held" }]` scripts the answers in order. A notification answers `queued`, its effect is `{ "kind": "notify", "status" }`, and `expect.notifications` lists each as `{ "text", "title" }`. Tests never reach the engine: a case's `"decisions": [{ "answer": { … } }, { "error": "unavailable" }]` answers each `ctx.decisions` call in order, and its effect is `{ "kind": "decision", "call": "decide", "items" }`. A call past the list, or an answer no call asked for, fails the case. A case's `"models": [{ "answer": { … } }, { "error": "unavailable" }]` answers each `ctx.models` call the same way, and its effect is `{ "kind": "model", "model" }`. `"embeddings"` scripts `ctx.embeddings` calls the same way, with the effect `{ "kind": "embedding", "call": "rank", "items" }`. A case with `"trigger": "commission_finished"` runs `on_commission_finished` with `"event": { "trigger", "session", "outcome", "reply" }`, where `reply` is the reply's text. An `outcome` other than `completed`, `failed`, or `cancelled` fails the case.

### Limits

Each call gets 30 seconds of wall time, 64 MiB of memory and 1000 `ctx` calls by default. The user can change these under `[apps]` in `caudra.toml`. A call past a limit fails with an error that names it.

## 5. Tests

Each `tests/<case>.json` runs one call offline:

```json
{
  "tool": "add_note",
  "input": { "text": "  ship the release  " },
  "state": { "notes/2026-01-01": [{ "text": "review the plan", "at": 1767225000000 }] },
  "expect": {
    "result": { "count": 2 },
    "effects": [],
    "state": {
      "notes/2026-01-01": [
        { "text": "review the plan", "at": 1767225000000 },
        { "text": "ship the release", "at": 1767225600000 }
      ]
    }
  }
}
```

- `tool` and `input`: the call. `input` defaults to `{}`, and it is checked against the tool's schema as a real call is.
- `state`: the keys the app holds before the call.
- `http`: the requests the call must send, in order, each with its scripted answer: `{ "request": { "method": "GET", "url": "https://…?a=1" }, "response": { "status": 200, "json": {…} } }`. A response has `status` (default 200), `headers`, and `json` or `text`. An unscripted request fails the case, and so does a scripted one the call never sends.
- `expect.result`: the exact result. `expect.error`: text the error must contain, for a call that must fail. Give one or the other.
- `connections`: the connection calls the call must make, in order, each with its scripted answer: `{ "role": "tracker", "request": { "method": "POST", "path": "issue/PROJ-7/comment" }, "response": { "status": 201, "json": {…} } }`. Script `issue` and `search` as `"request": { "issue": "PROJ-7" }` and `"request": { "search": "" }`, with the data they return as `json`. Each role is bound to a connection named after the role, with every method its `write` lists granted.
- `expect.effects`: the exact list of requests the call made, as `{ "kind": "http", "method", "origin", "path", "status" }`, and connection calls as `{ "kind": "connection", "role", "connection", "method", "path", "status" }`, or with `"operation": "issue"` or `"search"` in place of `path` and `status`.
- `expect.state`: keys and their values after the call; `null` means the key must be absent.

The clock reads 2026-01-01T00:00:00Z (`1767225600000`), and a secret `NAME` reads `test-secret-NAME`. Tests never touch the network or real secrets.

Write a test for each rule a tool enforces, including each refusal, and one for each HTTP path and connection call.

## 6. Changing a published app

Check out the active revision, edit, validate, test, then publish. The new revision keeps the app's state. When a new revision changes the shape of stored values, raise `state_version` and make the tools read both shapes, or migrate keys as they are read. A revision may raise the state version but never lower it, and a rollback only reaches revisions with the state version the app's state has now.

The revision digest covers every file in the directory, so publishing the active revision again changes nothing.

## 7. A UI

An app may also have a web UI that `caudra serve` shows in a tab of its web page. The UI is a React component that reaches the app only through the app's own tools.

### Files

`ui/index.tsx` default-exports the component. Other `.ts` and `.tsx` modules may sit beside it under `ui/`. A UI module imports only `react`, `react/jsx-runtime`, `@caudra/app-ui`, and its own modules by relative paths ending in `.js`: `import { NoteList } from "./note-list.js"` loads `ui/note-list.tsx`. Do not import `react-dom`: the frame mounts the component.

Publishing compiles each file to JavaScript, and `apps.validate` reports the problems with their line and column. Compiling checks syntax and imports, not types. The skill page `caudra-app-dev/app-ui.d.ts` holds the TypeScript declarations of `@caudra/app-ui` and `window.caudra`. Load it when you need a component's exact props. A UI may hold 64 files of up to 128 KiB each, and 512 KiB together.

```tsx
// ui/index.tsx
import { Button, Stack, Text, useTool } from "@caudra/app-ui";
import { NoteList, type Note } from "./note-list.js";

export default function Standup() {
  const { data, error, reload } = useTool<Note[]>("notes", {});
  return (
    <Stack gap={4} className="p-4">
      <Text variant="heading">Today's standup</Text>
      {error ? <Text variant="muted">{error.message}</Text> : <NoteList notes={data ?? null} />}
      <Button variant="outline" onClick={reload}>Refresh</Button>
    </Stack>
  );
}
```

### Calling tools

- `window.caudra.call(tool, input)` runs one of the app's tools on the published revision and resolves to its value. It rejects with a `ToolError` whose `kind` is the tool's error kind from section 9, `input` for input against the schema, `state` for a state refusal, `denied` when the user declined, `busy` with more than 16 calls in flight, or `unavailable` when the app changed or the server could not be reached. Input may be up to 256 KiB of JSON.
- `useTool(tool, input)` calls a tool when the component mounts, again whenever the app's state changes, from any session or page, and on `reload()`. It returns `{ data, error, loading, reload }`. Use it for read-only tools.
- `window.caudra.subscribe(listener)` hears `"state"` when the app's state changed and `"theme"` when the page switched between light and dark. It returns the function that stops listening. `window.caudra.theme` and `useTheme()` give the current theme.

A tool that is not `read_only` asks the user first, in a dialog that the page draws over the frame: **Allow once**, **Always allow for this app**, or **Decline**. A remembered approval ends when the tool's declaration, the app's `uses`, the code in `app.ts`, or the connections bound to its roles change. A revision that changes only `ui/` keeps it. The user's `code` permission rules apply too. A rule that denies the call refuses it with `denied`. A rule that allows it still shows the dialog. Write the UI so that a declined call leaves it usable.

The UI runs in a sandboxed frame with an origin of its own. It cannot fetch from the network, use cookies or `localStorage`, read Caudra's storage or credentials, or reach the page around it, so keep data in `ctx.state` and read it through a tool. It can navigate its own frame, but the page then stops answering it until the user reloads the UI, so never navigate away. Uncaught errors appear in an error panel in the app's tab, where the user can reload the UI.

A `<form>` works only when its `onSubmit` handler calls `event.preventDefault()` and then does the work, usually a `window.caudra.call`. The frame refuses to submit a form to a URL, including the default submit to the frame's own address, and the error panel says so. `alert`, `confirm`, and `prompt` do nothing in the frame. `confirm` returns `false`, `prompt` returns `null`, and the error panel names the call. Show messages and questions in the UI instead. The error panel also names a network request or a resource load that the frame's policy blocked.

A call from the UI has no session, so a secret it sends comes from `[agent.shell_env] set` in the user's global config, else from the environment `caudra serve` started in.

### Components

`@caudra/app-ui` exports components drawn in the page's theme. Each takes the props of the element it renders and adds the classes in `className`:

- Layout: `Stack` (a column, `gap` 0 to 8), `Row` (`gap`, `align`, `justify`, `wrap`), `Separator`.
- Text: `Text` (`variant` `body`, `muted`, `small`, `title`, `heading`, or `code`, and `as` for the element), `Badge` (`variant`), `Label`.
- Actions and forms: `Button` (`variant` `default`, `secondary`, `outline`, `ghost`, `destructive`, or `link`, and `size`), `Input`, `Textarea`, `Select`, `Checkbox`. `Button` defaults to `type="button"`, so the button that submits a `<form>` needs `type="submit"`.
- Containers: `Card`, `CardHeader`, `CardTitle`, `CardDescription`, `CardContent`, `CardFooter`, `Alert` (`variant`, `title`).
- Tables: `Table`, `TableHeader`, `TableBody`, `TableRow`, `TableHead`, `TableCell`.
- Feedback: `Spinner` (`label`), `ErrorBoundary` (`fallback`, `onError`).
- Helpers: `cx` joins class names, skipping empty ones: `cx("p-2", done && "line-through")`. `useTool`, `useTheme`, and `ToolError` are described above.

### Classes

The frame's stylesheet holds the classes below and no others, so any other class has no effect. Colours follow the page's light or dark theme.

```text
# Display
block inline-block inline flex inline-flex grid hidden contents

# Flex and grid
flex-row flex-col flex-wrap flex-1 flex-none shrink-0 grow items-start items-center items-end items-stretch items-baseline justify-start justify-center justify-end justify-between self-start self-center self-end grid-cols-1 grid-cols-2 grid-cols-3 grid-cols-4 grid-cols-5 grid-cols-6 grid-cols-[auto_1fr] col-span-2 col-span-3 col-span-full gap-0 gap-0.5 gap-1 gap-1.5 gap-2 gap-3 gap-4 gap-5 gap-6 gap-8 gap-10 gap-12 gap-16 gap-x-2 gap-x-4 gap-y-2 gap-y-4

# Spacing
p-0 p-0.5 p-1 p-1.5 p-2 p-3 p-4 p-5 p-6 p-8 p-10 p-12 p-16 px-0 px-0.5 px-1 px-1.5 px-2 px-3 px-4 px-5 px-6 px-8 px-10 px-12 px-16 py-0 py-0.5 py-1 py-1.5 py-2 py-3 py-4 py-5 py-6 py-8 py-10 py-12 py-16 pt-0 pt-0.5 pt-1 pt-1.5 pt-2 pt-3 pt-4 pt-5 pt-6 pt-8 pt-10 pt-12 pt-16 pb-0 pb-0.5 pb-1 pb-1.5 pb-2 pb-3 pb-4 pb-5 pb-6 pb-8 pb-10 pb-12 pb-16 m-0 m-1 m-2 m-4 m-6 m-8 mx-0 mx-1 mx-2 mx-4 mx-6 mx-8 my-0 my-1 my-2 my-4 my-6 my-8 mt-0 mt-1 mt-2 mt-4 mt-6 mt-8 mb-0 mb-1 mb-2 mb-4 mb-6 mb-8 mx-auto ml-auto space-y-1 space-y-2 space-y-4

# Size
w-full w-fit w-auto h-full h-fit min-h-0 min-w-0 min-h-dvh max-w-sm max-w-md max-w-lg max-w-xl max-w-2xl max-w-3xl max-w-4xl max-w-full size-3 size-4 size-5 size-6 size-8 w-8 w-12 w-16 w-24 w-32 w-48 w-64 h-8 h-12 h-16 h-24 h-32 h-48 h-64 max-h-64 max-h-96

# Text
text-xs text-sm text-base text-lg text-xl text-2xl text-3xl font-normal font-medium font-semibold font-bold font-mono italic underline line-through uppercase capitalize tabular-nums text-left text-center text-right truncate break-words break-all whitespace-nowrap whitespace-pre-wrap leading-none leading-tight leading-snug leading-relaxed tracking-tight tracking-wide line-clamp-1 line-clamp-2 line-clamp-3

# Colour
text-background text-foreground text-card text-card-foreground text-muted text-muted-foreground text-primary text-primary-foreground text-secondary text-secondary-foreground text-accent text-accent-foreground text-destructive bg-background bg-foreground bg-card bg-muted bg-primary bg-secondary bg-accent bg-destructive bg-muted/50 bg-primary/10 bg-destructive/10 bg-accent/50 bg-transparent text-chart-1 text-chart-2 text-chart-3 text-chart-4 text-chart-5 bg-chart-1 bg-chart-2 bg-chart-3 bg-chart-4 bg-chart-5

# Borders and effects
border border-0 border-t border-b border-l border-r border-2 border-dashed border-border border-input border-primary border-destructive rounded rounded-sm rounded-md rounded-lg rounded-xl rounded-full divide-y divide-border shadow-sm shadow-md opacity-50 opacity-70 ring-1 ring-border

# Overflow and position
overflow-auto overflow-hidden overflow-x-auto overflow-y-auto relative absolute sticky top-0 bottom-0 inset-0 z-10 isolate

# Interaction
cursor-pointer select-none pointer-events-none hover:bg-muted hover:bg-accent hover:text-foreground hover:underline transition-colors animate-spin animate-pulse

# Responsive
sm:block sm:hidden sm:flex sm:grid sm:flex-row sm:flex-col sm:grid-cols-2 sm:grid-cols-3 sm:grid-cols-4 sm:col-span-2 sm:w-auto sm:w-1/2 sm:w-1/3 sm:p-6 sm:px-6 sm:gap-6 sm:text-base sm:text-lg md:block md:hidden md:flex md:grid md:flex-row md:flex-col md:grid-cols-2 md:grid-cols-3 md:grid-cols-4 md:col-span-2 md:w-auto md:w-1/2 md:w-1/3 md:p-6 md:px-6 md:gap-6 md:text-base md:text-lg lg:block lg:hidden lg:flex lg:grid lg:flex-row lg:flex-col lg:grid-cols-2 lg:grid-cols-3 lg:grid-cols-4 lg:col-span-2 lg:w-auto lg:w-1/2 lg:w-1/3 lg:p-6 lg:px-6 lg:gap-6 lg:text-base lg:text-lg
```

`sm:`, `md:`, and `lg:` apply from 640, 768, and 1024 pixels wide.

### Showing the UI

`await apps.open(name)` opens the app's UI in a tab of every web page connected to this session, in front only where the page shows this session, and returns `{ opened, url }`: how many pages it asked, and the address of the app's own page on the running `caudra serve`. `url` is absent while no server runs. Give the user the `url` when `opened` is `0`. The user can also open the UI from the **Apps** list in the web page's sidebar. A new revision replaces an open UI with the new one.

## 8. Example

The `standup` app keeps today's notes, refuses a note already taken today, and reads a status page:

```ts
export const meta = {
  name: "standup",
  description: "Keeps today's standup notes and reads the team's status page.",
  tools: {
    add_note: {
      description: "Adds a note to today's standup. Refuses a note already taken today.",
      input: {
        type: "object",
        properties: { text: { type: "string", minLength: 1, maxLength: 280 } },
        required: ["text"],
        additionalProperties: false,
      },
      output: {
        type: "object",
        properties: { count: { type: "integer" } },
        required: ["count"],
      },
    },
    notes: {
      description: "Lists today's notes.",
      input: { type: "object", additionalProperties: false },
      read_only: true,
    },
    status: {
      description: "Reads the status page and says whether every service is up.",
      input: { type: "object", additionalProperties: false },
      read_only: true,
    },
  },
  uses: { http: ["https://status.example.com"] },
};

const MAX_NOTES = 20;

type Note = { text: string; at: number };

function todayKey(ctx: AppContext): string {
  return `notes/${new Date(ctx.now()).toISOString().slice(0, 10)}`;
}

export async function add_note(input: { text: string }, ctx: AppContext) {
  const key = todayKey(ctx);
  const notes = (await ctx.state.get<Note[]>(key)) ?? [];
  const text = input.text.trim();
  if (notes.some((note) => note.text === text)) {
    throw new Error(`today already has the note "${text}"`);
  }
  if (notes.length >= MAX_NOTES) {
    throw new Error(`today already has ${MAX_NOTES} notes`);
  }
  notes.push({ text, at: ctx.now() });
  await ctx.state.put(key, notes);
  ctx.log("added", text);
  return { count: notes.length };
}

export async function notes(_input: {}, ctx: AppContext) {
  return (await ctx.state.get<Note[]>(todayKey(ctx))) ?? [];
}

export async function status(_input: {}, ctx: AppContext) {
  const response = await ctx.http({
    url: "https://status.example.com/api/summary",
    query: { format: "json" },
  });
  if (response.status !== 200) {
    throw new Error(`the status page answered ${response.status}`);
  }
  const services: { name: string; up: boolean }[] = response.json.services;
  return {
    up: services.every((service) => service.up),
    down: services.filter((service) => !service.up).map((service) => service.name),
  };
}
```

The test in section 5 is its `tests/add_note.json`.

## 9. Debugging

- `apps.validate` reports header and type errors with their line and column. Fix those first.
- A failed call throws an `Error` whose message gives the error's kind and its line in `app.ts` when known. The kinds are `script` (the tool threw), `output` (the result is too large or against its schema), `capability` (an origin or secret the header does not declare), `read_only` (a read-only tool wrote state or sent a non-GET request), `limit`, `cancelled`, `unknown_outcome` (a write through a connection, a commission, or a message may have taken effect before its timeout or cancellation) and `internal`.
- `apps.logs(name)` lists the app's runs, newest first: tool, revision, status, the requests made, and the outcome. A run still marked `started` is either still running or stopped before it finished. Its state writes did not apply, but the HTTP requests it sent may already have changed something upstream. Check the upstream service before calling the tool again. Caudra never retries it for you.
- When a tool works in `apps.try` but fails when called, compare revisions in `apps.list()`: the call runs the published revision, not the draft.
