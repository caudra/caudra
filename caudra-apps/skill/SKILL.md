---
name: caudra-app-dev
description: Write, test, publish, and debug Caudra apps, the TypeScript tools with durable state that the `code` tool calls as `await <app>.<tool>(input)`. Use when the user wants a rule, a tracker, or an integration kept in code rather than in a prompt.
---

# Writing Caudra apps

This guide covers everything needed to write an app. You do not need the user docs as well.

## 1. What an app is

An app is a directory with one `app.ts` and, optionally, `tests/*.json`. `app.ts` exports a `meta` header that names the app and its tools, then one async function per tool. Once published, each tool is a method of the app's namespace in the `code` tool:

```js
const { count } = await standup.add_note({ text: "ship the release" });
```

A tool takes one input object, checked against its JSON Schema before the tool runs, and returns a JSON value. It keeps durable key-value state in `ctx.state`, and it may call the HTTP origins its header declares, with secrets the host adds for it, and the user's connections to services such as Jira or GitHub, with tokens the host adds for it. Every call runs in a fresh isolate on the app's published revision and is recorded in the app's run log.

Write an app when a rule should apply the same way every time: a checklist with limits, a tracker that refuses duplicates, or an API wrapper that always sends the right headers. Code enforces the rule, so the model cannot skip it. For a one-off computation, a `code` snippet is enough.

Apps need `[experimental] apps = true` in the global `caudra.toml`. While it is off, the `apps` namespace throws and says so.

## 2. The workflow

Draft, check, test, publish, then call:

1. Start from a directory. For a new app, write `app.ts` into a new directory under the scratch directory. To change a published app, `const { dir, revision } = await apps.checkout("standup")` writes its active revision into a fresh scratch directory. Keep `revision` for the publish in step 5.
2. `await apps.validate(dir)` parses the header, type-checks `app.ts` against the `ctx` declarations below, and parses every test. It returns `{ ok, meta, diagnostics }`. Each diagnostic names its file, line and column.
3. `await apps.test(dir)` runs every `tests/*.json` case offline with scripted HTTP and connection answers and a fixed clock. It returns `{ passed, failed, results }`, where each result lists its failures.
4. `await apps.try(dir, "notes", {})` runs one read-only tool of the draft for real. It asks the user first, and it records nothing. It reads the installed app's state only when the draft has the installed app's name and could be published under it. Otherwise it starts from an empty state. A try never gets secret values or reaches a connection, so a request that needs either throws a `"refused"` error.
5. `await apps.publish(dir, { expected: revision })` publishes the draft if `revision` is still the active one. Without `expected`, publish expects the revision active when the call is made. Use `null` for an app that was never published. It refuses a draft that does not validate. The prompt shows the name, the previous and new revisions, a diff of `app.ts`, and what the new revision may reach that the old one could not. A new origin, secret, or tool, a tool that may now write or delete, or a new role, service, or write method under `uses.connections` makes the prompt appear even when the user's permission rules allow the call. A rollback to a revision that may reach more asks the same way. Publishing also binds each role to a connection, as section 4 describes.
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

Publishing binds each role to one of the user's connections of its service. With one, the publish uses it. With several, the publish fails and lists them by id and label, and you publish again naming one: `apps.publish(dir, { connections: { tracker: "<id or label>" } })`. With none, the publish fails, and the user must connect the service on the Integrations page first. A role keeps its connection while its service stays the same. `apps.bind(name, role, connection)` moves a role to another connection and always asks the user.

Every role may send GET and HEAD. Caudra treats them as reads, so a service whose GET or HEAD changes data is outside what a grant controls. A role sends another method only when `write` lists it and the user granted it at publish. A read-only tool sends only GET and HEAD. Any other request stops the call before it is sent, and no `catch` hides that. The token is hidden as `[secret:connection:<role>]` everywhere the tool and the run log see. A failed connection call throws an `AppError`, with `kind` `"not_found"` for an unknown issue.

A call through a connection that was removed, or that now signs in as another user than the one the role was bound to, throws a `"refused"` error before anything is sent: ask the user to bind the role again with `apps.bind`, or publish again. `apps.bind` binds for the revision its prompt shows and fails once the app was published again since.

A connection call that runs out of time or is cancelled before it was sent throws a catchable `"timeout"`. A method other than GET or HEAD that may already have reached the service ends the call with the error kind `unknown_outcome`, which no `catch` hides, and its effect records `"outcome": "unknown"`. Never retry it blindly: read the service first.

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

## 7. Example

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

## 8. Debugging

- `apps.validate` reports header and type errors with their line and column. Fix those first.
- A failed call throws an `Error` whose message gives the error's kind and its line in `app.ts` when known. The kinds are `script` (the tool threw), `output` (the result is too large or against its schema), `capability` (an origin or secret the header does not declare), `read_only` (a read-only tool wrote state or sent a non-GET request), `limit`, `cancelled`, `unknown_outcome` (a write through a connection may have reached the service before its timeout or cancellation) and `internal`.
- `apps.logs(name)` lists the app's runs, newest first: tool, revision, status, the requests made, and the outcome. A run still marked `started` is either still running or stopped before it finished. Its state writes did not apply, but the HTTP requests it sent may already have changed something upstream. Check the upstream service before calling the tool again. Caudra never retries it for you.
- When a tool works in `apps.try` but fails when called, compare revisions in `apps.list()`: the call runs the published revision, not the draft.
