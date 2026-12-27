---
title: "Code"
description: "Run JavaScript and TypeScript snippets to compute and access past conversations, MCP servers, images, and the decision engine through modules."
---

The `code` tool runs JavaScript and TypeScript in every session. The model can use [modules](#modules) to search [past conversations](#search-past-conversations), call [MCP servers](/docs/mcp/#code-mode), or ask the [decision engine](#decisions-and-reranking) to rank results. A snippet can filter hundreds of matches before returning three to the model.

```ts
const { hits } = await history.search("flaky retry test", { since: "2026-09-01" });
return hits.slice(0, 3).map((hit) => [hit.when, hit.title, hit.snippet]);
```

Connecting a server, signing in, switching decision endpoints, or entering plan mode leaves the [prompt cache](/docs/configuration/#the-prompt-cache) intact. See [tool parameters](/docs/tools/#code) and [permissions](#permissions).

## Snippets

A snippet is the body of an async function. Caudra [checks its types](#type-checking) before it runs. The model receives the `return` value and printed output.

Use `await` anywhere in the snippet and `Promise.all` for independent calls:

```ts
const [here, everywhere] = await Promise.all([
  history.search("sqlite pin", { limit: 5 }),
  history.search("sqlite pin", { scope: "all", limit: 5 }),
]);
return [here.hits.length, everywhere.hits.length];
```

Calls follow these rules:

- A call starts even without `await`. Up to 8 run at once. Later calls wait.
- `return` fixes the result. The run waits for outstanding calls, but their answers cannot change that value. If `timeoutSec` expires during this wait, Caudra keeps the result and stops those calls.
- One run allows 100 calls excluding `help()`, including calls before a [restart](#runs-that-caudra-stopped). The extra call throws `call_limit` where the snippet made it, so the snippet can [store](#variables-between-runs) what it gathered and continue in another run.

Values pass between Caudra and the snippet as JSON.

| Value | Rule |
| --- | --- |
| Integer above 2^53 - 1 | Arrives as a decimal string to preserve precision |
| `BigInt` argument | Convert with `String()` or `Number()` before calling |
| Promise or function anywhere in arguments or stored values | `TypeError` names the argument or key. Check for a missing `await` |
| Promise or function inside a returned value | A Promise fails the run. Caudra omits a function |
| `console.log` | First 256 KiB |
| `console.error` and `console.warn` | First 256 KiB combined |

When Caudra cuts printed output, it tells the model to print less or return a summary.

### Errors

A failed module call throws an `Error`, and a refused call throws a `PermissionError`. A snippet can catch either and continue. Earlier calls keep their effects.

| `code` | The call |
|---|---|
| `denied` | Was refused by a permission rule, a prompt, plan mode, or a read-only agent |
| `cancelled` | Was stopped before it finished |
| `timeout` | Ran past its [`withTimeout()`](#run-time) limit or the tool's own timeout |
| `not_found` | Names a tool, member, server, or item that does not exist |
| `invalid_input` | Has arguments the module or tool rejects |
| `interrupted` | Was running when Caudra stopped, and a [resumed run](#runs-that-caudra-stopped) could not safely make it again |
| `call_limit` | Is past the run's 100 calls |
| `too_large` | Got an answer of more than 8 MiB |
| `unavailable` | Uses a module the session cannot reach now, such as one that needs a sign-in, or a server that a resumed run started with and that is gone |
| `read_first` | Needs its [reference](#modules) read first. The error carries the reference, and repeating the call runs it |
| `other` | Failed for any other reason |

`HostError` declares `code` and `suggestions`. For an unknown tool, server, or `help` topic, `suggestions` lists similar names. Runtime errors such as a `TypeError` for a Promise argument lack `code`.

```ts
try {
  return await github.search_issues({ q: "flaky retry test" });
} catch (error) {
  if ((error as HostError).code !== "timeout") throw error;
  return "GitHub timed out";
}
```

How errors reach the model:

- An uncaught exception ends the run. The model gets the name, code, message, and suggestions.
- A rejection with no `await` or handler leaves the run going. After the result or error, the model gets the name, code, and message for up to 32 rejections and a count of the rest. The card counts rejections and shows the first.

## Modules

A module groups async calls that reach outside the runtime. Use `await` with the required arguments in order, then one options object, as in `await history.search("flaky test", { scope: "all" })`.

| Module | Calls |
|---|---|
| `history` | `search`, `read`, `sessions`: [past conversations](#search-past-conversations) |
| `board` | `list`, `read`, `create`, `update`, `move`, `link`, `unlink`: the repository's [board](/docs/board/#agents) |
| `mcp` | `search`, `servers`, `resources`, `read_resource`. Each MCP server is also a namespace of its own, such as `github` |
| `messaging` | `sessions`, `send`, `publish`, `read`, `work` and the `*_work` calls, `commission`, `commissions` and the `*_commission` calls: [agent messaging](/docs/messaging/) |
| `decisions` | `decide`, `rerank`: [judgements from the decision engine](#decisions-and-reranking) |
| `models` | `structured`: [one question to one model](#structured-model-calls), answered as an object that matches your schema |
| `embeddings` | `rank`, `embed`: [similarity of meaning](#embeddings) from the embedding endpoint |
| `image` | `generate`: a raster image, as [Image generation](#image-generation) describes |
| `render` | `svg`, `chart`, `table`, `html`, `screenshot`: SVG illustrations, charts, tables, and HTML pages shown in the chat, as [The render module](/docs/serve/previews/#the-render-module) describes |
| `sheet` | `create`, `open`, `write`, `set`, `format`, `read`: `.xlsx` workbooks |
| `drawing` | `create`, `read`, `add`, `update`, `delete`, `slides`, `diff`, `render`, `export`: Excalidraw `.excalidraw` drawings and slide decks, as the [`slide-decks` skill](/docs/skills/#slide-decks) teaches |
| `graph` | `create`, `find`, `neighbors`, `paths`, `query`, `patch`, `propose`, `review`, and more: [graph documents](#graphs) |
| `typst` | `check`, `compile`, `preview`, `templates`, `new`: Typst documents compiled to PDF, PNG, or SVG, as [Typst](#typst) describes |
| `pdf` | `info`, `text`, `render`, `images`, `diff`: [PDF files](#pdf) |
| `docs` | `read`, `info`, `convert`: [Office files](#docs) |
| `host` | `environment`: the capabilities of the machine that runs commands |
| `hooks` | `arm`, `list`, `disarm`, `history`: [hooks](/docs/hooks/) this session runs on its events and schedules |
| `apps` | `list`, `checkout`, `validate`, `test`, `try`, `publish`, `rollback`, `logs`, `call`: [apps](/docs/apps/). Each published app is also a namespace of its own, such as `standup` |
| `browser` | `open`, `observe`, `perform`, `read`, `run`, and more: the [built-in browser](/docs/serve/browser/) |
| `computer` | `create`, `exec`, `terminal`, `send`, `open`, `read`, `write`, and more: Linux [computers](/docs/computers/) that `caudra serve` runs |
| `integrations` | `list`, `request`, `issue`, `search`: your saved [integration connections](/docs/integrations/#agent-access) |
| `pstack` | `log`, `check_plan`, `worktree_audit`, `watch_pr`, `orch`, `statechart`: [pstack's scripts](#pstack-scripts), only while the pstack skill is on |

The `code` description gives each module's purpose and when to use it. Snippets have `help` alongside [`withTimeout`](#run-time), `store`, `load`, and `console`. Print or return the help text to read it, for example `return await help("history")`.

| Call | Reference |
| --- | --- |
| `await help()` | All modules, availability, and reasons for missing access |
| `await help("history")` | Module page with every signature |
| `await help("image.generate")` | One call in full |
| `await help("github")` | MCP server tools and signatures |

Access rules:

- Unavailable modules keep their names. Calls throw `unavailable` with a fix, such as signing in or enabling a tool group.
- The description marks calls that require their reference first, including `history.search`, `history.read`, and `image.generate`. Read `help` for the module or call to run it on the first attempt. Unmarked calls skip this check.
- Otherwise the first attempt throws `read_first` with the reference, without running, prompting, adding a transcript row, or spending money. Repeat the call to run it.
- After compaction, resume, or a fork, read the reference again. Each subagent must read its own references.

## Run time

`timeoutSec` covers elapsed time for the whole `code` run, including calls. Press `Esc` to stop immediately, even before the first call.

| Limit | Value |
| --- | --- |
| `timeoutSec` | 1 to 3600 seconds, default 120. Allow enough time for long calls such as `pstack.watch_pr` |
| Computation | About a billion operations |
| Memory | 256 MiB |
| Arguments of outstanding calls | 64 MiB total |

Waiting for calls uses neither computation nor runtime memory. Excessive recursion or reaching a limit stops the run immediately with a message naming the limit. On timeout, the model sees the timeout and call rows remain, but printed output is lost and the [store](#variables-between-runs) stays unchanged.

`withTimeout(seconds, start)` invokes `start` immediately and returns its result. A covered call that exceeds its limit stops with `timeout`. Other calls and the run can continue.

```ts
const found = await withTimeout(10, () => github.search_issues({ q: "flaky retry test" })).catch(
  (error: HostError) => {
    if (error.code !== "timeout") throw error;
    return null;
  },
);
```

Rules for `withTimeout`:

- Use a positive number of seconds, including fractions like `0.5`. Nested limits use the smaller value. The run deadline always applies.
- Only calls made before the first `await` in `start` get this limit. Starting none before that point throws `TypeError`.
- Each call's time starts after permission approval. A [resumed run](#runs-that-caudra-stopped) keeps earlier `timeout` errors without repeating those calls. A wait that a resumed run takes up again, such as a [commission wait](#runs-that-caudra-stopped), gets its whole `withTimeout` limit again from the resume.

## Variables between runs

Variables last one run. Use `store()` and `load()` to reuse a result in a later snippet.

```ts
const page = await history.search("release checklist", { scope: "all", limit: 50 });
store("checklist", page.hits);
return page.hits.length;
```

A later run loads it instead of searching again:

```ts
const hits = load<{ title: string; ref: string }[]>("checklist") ?? [];
return hits.filter((hit) => hit.title.includes("preview")).map((hit) => hit.ref);
```

| Operation | Effect |
| --- | --- |
| `store(key, value)` | Keep a JSON value under a string key, up to 256 keys and 1 MiB total |
| `store(key, undefined)` | Remove the key |
| `load(key)` | Read the value, including changes earlier in this run, or `undefined` if absent. The type defaults to `any`. Specify one with `load<string[]>(key)` |
| `reset: true` | Start the run with an empty store |

Store lifetime:

- Each agent and subagent has a separate store. Only a run that returns saves changes. Errors, timeouts, and stops leave earlier values intact.
- Saved sessions keep values across restarts. Unsaved sessions such as `--ephemeral` lose them on exit. The result reports lost values.
- Rewinding restores the store from the latest finished run still in the conversation. A fork starts empty.

## Runs that Caudra stopped

After a crash or kill, reopening a saved session resumes an interrupted snippet without repeating finished calls.

```mermaid
flowchart TD
  A{Call finished?} -->|yes| B[Use recorded answer]
  A -->|no| C{Commission wait recorded?}
  C -->|yes| D[Resume the same wait]
  C -->|no| E{Safe to repeat?}
  E -->|yes| F[Repeat the call]
  E -->|no| G[Throw interrupted]
```

The original card shows an interruption. The snippet restarts with the same clock, random values, and store. The card shows progress such as `replaying 3 of 7` until normal execution resumes. The model receives the result as a conversation report, on the next load if Caudra stops again before delivery.

Resume rules:

- The original `timeoutSec` includes downtime. An expired deadline, unreadable run history, or a subagent run leaves the run interrupted and the store unchanged.
- The original modules and MCP servers stay in scope. New servers are undefined. Removed or rebound servers throw `unavailable`. An `mcp.*` helper naming a new, removed, or rebound server also throws `unavailable`.
- Repeatable reads include `history.search`, `help`, `mcp.search`, `host.environment`, and MCP tools marked read-only by their server. For other unfinished calls without a recorded wait, `interrupted` appears at `await`.

`messaging.commission(target, text, { wait: true })` requests work and waits for its outcome. A recorded commission resumes without a new request or approval. Its row reads `messaging.commission(...), resumed`. If Caudra stopped before recording it, the resumed call throws `interrupted` and requests nothing. `messaging.commissions()` shows whether the hub got the first request. A [`withTimeout()`](#run-time) around the call limits only the wait, and the commission goes on when the wait times out or the run is stopped.

## The JavaScript runtime

Snippets use ES2022 built-ins such as `JSON`, `Math`, `Date`, `Map`, `Set`, `RegExp`, and `Promise`.

- Node.js and browser APIs are unavailable, including `require`, `import`, `fetch`, `setTimeout`, and `Intl`.
- `Date.now()` and `new Date()` start at the run's start time in UTC and advance only on a call's answer. A snippet cannot sleep or advance time by looping.
- Each run has its own `Math.random()` sequence. A [resumed run](#runs-that-caudra-stopped) sees the same times and random values.

### Type checking

Caudra checks JavaScript and TypeScript against available module and MCP signatures before any call runs. Type annotations are optional.

- Checks cover arguments, options, and declared result types. Misspelt calls, missing arguments, or incorrect option types stop the snippet. The model sees each error's line and column.
- Python snippets fail with one line explaining how to use JavaScript.

## Where snippets run

Snippets run locally as your user, inside Caudra on the machine with your MCP servers and saved history. The runtime provides no operating-system boundary.

- Each run starts fresh. A failure or limit ends only that run.
- Snippets have no direct file, network, subprocess, or environment access. External access goes through [permission checks](#permissions).
- Each agent runs one snippet at a time. For parallel work, [start multiple calls](#snippets) in one snippet.
- Unlike tools that can start during streaming, `code` waits for the complete model response. Retried or abandoned responses leave no running snippet.

## In the transcript

A `code` card shows the numbered snippet with TypeScript highlighting, elapsed time like a `shell` card, and the final duration.

| Header | Meaning |
| --- | --- |
| `initializing runtime`, `loading checker` | First run in this process and first type check, respectively |
| `type-checking`, `stripping types`, `running` | Checking, preparing, or executing the snippet |
| `waiting on 2 calls` | Calls still outstanding |
| `replaying 3 of 7` | [Resuming interrupted work](#runs-that-caudra-stopped) |

Rows appear as the snippet runs. Each call shows its status beside a label like `history › search` or `github › list_issues`. Printed output, the return value, and any reason for stopping follow the calls. The model reads printed output as text.

| Row | What you see |
| --- | --- |
| Module call | Click for the call's card. [Built-in tools](#tools-reached-from-code) show their usual cards, such as the `image.generate` thumbnail |
| [Home Assistant](/docs/mcp/#home-assistant), [Executor](/docs/mcp/#executor), or a call whose answer alone makes up the output tree, such as `return await host.environment()` | Card opens automatically. Click to fold |
| Returned object or array, or one printed alone or on its own line with `console.log` | Folded tree such as `▸ {…} 7 keys`. Click the first row to open or fold the whole tree, or a `{` or `[` row for one part |
| [MCP raw view](/docs/mcp/#results-in-the-transcript) | Object or array tree starts open |
| Other output such as `console.log(hits.length)` or a formatted line | Long text scrolls within [`ui.scroll_card_lines`](/docs/configuration/#ui) rows. With trees, the card shows even expanded trees in full and limits only long text |

A running task card lists subagent steps newest last. A row like `code 3 calls` shows up to 8 newest calls beneath it, each as written with its status, for example `history.search("flaky test", { scope: "all" })`. With no calls, the card shows a single-line snippet in full or the first statement and line count of a longer one.

## Search past conversations

The `history` module searches saved conversations on this machine, including compacted items and subagent transcripts. The model can find an earlier decision, a working command, or the last session that mentioned a bug.

```ts
const found = await history.search("why we pinned the sqlite version", { scope: "all" });
return await history.read(found.hits[0].ref, { around: 2 });
```

### Functions

Use `history.search()` to find matches, `history.read()` to inspect one, and `history.sessions()` to list conversations. [Read the reference](#modules) before searching or reading.

| Function | What it returns |
|---|---|
| `await history.search(query, { scope, kinds, tools, since, until, sort, rerank, limit, offset })` | `{ hits, ranking, judged_unrelated, more, unindexed_sessions, note }` |
| `await history.read(ref, { offset, limit, around })` | One item's full text, from byte `offset` (0 by default) and up to `limit` bytes (8000 by default), with up to `around` neighbouring items on each side (0 by default) |
| `await history.sessions({ scope, title, limit, offset })` | Sessions in scope, most recently updated first, each with `session`, `title`, `project`, `updated`, `items`, and `subagent_items`. `title` keeps sessions whose title contains it, in any letter case. `limit` defaults to 20 and stops at 100 |

`history.search()` takes a free-text query followed by optional settings.

| Argument | Meaning |
| --- | --- |
| `query` | Matches words separately and `"a quoted phrase"` as a unit. Only the first 16 words or phrases count |
| `scope` | [Sessions to search](#scopes), default `"project"` |
| `kinds` | Keep `user`, `assistant`, `summary` (compaction summary), `reasoning`, `tool_call`, or `tool_result` |
| `tools` | Keep calls and results of named tools, such as `["shell"]` |
| `since`, `until` | ISO date or datetime, such as `2026-10-16` or `2026-10-16T09:30:00Z`. Times without offsets use UTC |
| `sort: "newest"` | Order by time instead of relevance |
| `rerank: false` | Skip [reranking](#ranking) for this call |
| `limit`, `offset` | Page size and starting position. Default size 10 after reranking, 20 otherwise. Maximum 50 |

Each hit includes `session`, `title`, `project`, `when` (UTC), `kind`, `tool`, `score`, and these fields:

- `ref` identifies the item. Pass it unchanged to `read()`.
- `agent` names the subagent or is `null` for the main conversation.
- `snippet` shows up to 320 bytes around the closest group of matches, marked `«match»`.

`read()` returns `text` in pages of up to 64 KiB with `offset`, `total_bytes`, and `next_offset`. Each of `before` and `after` previews up to 20 items of 200 bytes each.

### Scopes

`scope` selects the sessions for history searches and lists.

| `scope` | Searches |
|---|---|
| `"session"` | This conversation, with its compacted parts and subagents |
| `"project"` | Every session of this project: its main checkout and its linked worktrees |
| `"all"` | Every stored session on this machine |
| A path | The project at that path, with its checkout and linked worktrees. A relative path starts at the current project directory |

For items shared by a fork and its parent, search returns one copy from the most recently updated session.

### What is indexed

The [history index](/docs/sessions/#search-index) covers saved conversations in your [state directory](/docs/configuration/#directory-layout). Snippets and `read()` show the saved text.

| Item | Indexed text |
|---|---|
| Your messages | The text, without the `<system-reminder>` blocks Caudra adds. Reminders Caudra injected on their own are left out |
| Assistant text | The text. A compaction summary is a `summary` |
| Reasoning | The text, unless the provider redacted it |
| Tool calls | The tool name and the string values of its input, up to 4 KiB |
| Tool results | The first 12 KiB and the last 4 KiB of the result text |

Search matches word forms and ignores accents. For example, `retrying` finds `retry` and `café` finds `cafe`.

Before each query, Caudra indexes what changed in the query's scope for up to 1.5 seconds. `unindexed_sessions` counts what is still not indexed, which a later query finds. The first search over a large history can report unindexed sessions while the TUI's background indexing catches up.

### Ranking

`history.search()` returns keyword matches unless an active [decision endpoint](/docs/providers/#decision-endpoints) reranks them.

| `ranking` | Order | `score` |
| --- | --- | --- |
| `"keyword"` | All words first, then partial matches. Your messages and summaries come first, then assistant text, reasoning, tool calls, and results | `null` |
| `"reranked"` | Most relevant first. `sort: "newest"` keeps time order | Probability of relevance |

Set `history_search` to `"enforce"` for reranking:

```toml
[decisions.features]
history_search = "enforce"
```

Reranking limits and results:

- The engine judges up to 64 keyword matches, at most 8 per session across sessions. `sort: "newest"` selects the newest 64.
- It receives the query and each match's kind, tool, date, session title, and redacted excerpt of up to 600 bytes. The request waits up to one [`rerank_timeout_ms`](/docs/configuration/#decisions) per 16 matches, so a full pool waits up to four times that setting.
- `judged_unrelated` counts matches below `thresholds.relevance_floor`. `more` means more kept matches remain. If the engine rejects all matches, `hits` is empty and `note` suggests another query or `rerank: false`.
- Failure or timeout restores keyword order with an explanation in `note`. In `shadow` mode the engine still judges matches for the [decision log](/docs/permissions/auto-mode/#decision-log), but results stay in keyword order.

The card summarises the result, for example `reranked 64 keyword matches, kept 12, showing 10` or `keyword order: 20 of 143`.

### Privacy and permissions

History results can expose tokens printed by tools. Only excerpts sent for [reranking](#ranking) get redacted.

- The current project includes its checkout and linked worktrees. `/cd` changes the current project. Reads here need no approval.
- Another project, `scope: "all"`, and `read()` of another project's item ask first. Without someone to answer, a rule must allow the read.
- The prompt names the session or project and shows the call as written, such as `history.read("…", { limit: 5000 })`. Choices `2` and `3` remember access to that project's history or all projects, beyond one call. See [Session history](/docs/permissions/#session-history).
- History calls work in [plan mode](/docs/permissions/#plan-mode) and for [read-only agents](/docs/permissions/#read-only-agents). Unsaved sessions such as `--ephemeral` have no searchable history. Each call throws an `Error`.

## MCP servers

Each enabled MCP server is a namespace, and each of its tools is an async method of that namespace that takes one object of arguments:

```ts
const issues = await github.list_issues({ owner: "caudra", repo: "caudra" });
return issues.filter((issue) => issue.comments > 10).map((issue) => issue.title);
```

The model learns the servers and their tools from a `# MCP servers` reminder, and `mcp.search()` finds the tools the reminder leaves out. [Code mode](/docs/mcp/#code-mode) covers the server list, calls, results, resources, and naming. A server named after a module, such as `history`, gets a trailing `_`: `history_`.

## Decisions and reranking

An active [decision endpoint](/docs/providers/#decision-endpoints) lets snippets judge, filter, sort, or branch on data from history or a server before returning results to the model.

```ts
const issues = await github.list_issues({ owner: "caudra", repo: "caudra", state: "open" });
const titles = issues.map((issue) => issue.title);
const ranked = await decisions.rerank("crashes when saving a file", titles, { threshold: 0.5, top_k: 10 });
return ranked.map((entry) => issues[entry.index].number);
```

| Function | What it returns |
|---|---|
| `await decisions.decide(input, questions, { model, timeout_ms })` | `{ model, answers, by_name }`: typed answers about `input` |
| `await decisions.rerank(query, candidates, { threshold, top_k, model, timeout_ms })` | `[{ index, score }]`: the candidates relevant to `query`, best first |

The `# MCP servers` reminder describes both calls whenever an endpoint is active, even without servers. Without an endpoint, calls throw an `Error` naming `/decisions model`.

For `decide()`:

- Use one call per item with all its questions. Give each OpenAI Decisions question (`predicate`, `choice`, or `score`) a `name`. Each question gets one answer for the entire `input`. Read it by name, for example `result.by_name.urgent.probability`.
- Keep JSON input within 1,500 bytes. Include only fields under review and name them in the questions, for example "Does `body` report a crash?"
- For edge cases, give `instructions` as `{"question": "...", "focus": "what counts and what does not"}`. Give each choice or level a distinct `description`.
- Act on predicates at about 0.85 or higher. Below 0.6 the result is a guess.
- A call waits up to [`timeout_ms`](/docs/configuration/#decisions) from the configuration. A local engine answers overlapping calls one at a time, so a snippet that runs many calls with `Promise.all` passes a larger `timeout_ms`.

For `rerank()`:

- Describe the need in `query`. Send up to 256 strings or small objects with short labels and summaries. An empty list returns `[]` without a request.
- `index` points to the original candidate. `score` gives its relevance probability. `threshold` drops lower scores and `top_k` caps the count.
- Candidates go out up to 64 to a request, with up to 4 requests at once. Each request waits up to one [`rerank_timeout_ms`](/docs/configuration/#decisions) per 16 candidates it holds, unless the call passes a shorter `timeout_ms`.

Both calls work in plan mode without approval. Answers never grant permission. The optional [decision log](/docs/permissions/auto-mode/#decision-log) records calls under `code`.

- Invalid arguments or questions throw `TypeError` or `RangeError` before sending.
- An unreachable engine, timeout, refusal, or invalid answer throws `Error`. One failed request fails the entire `rerank()`.

| Card row | Full view |
| --- | --- |
| `decide()` | Verdicts such as `severity high 82.4% · parser_bug yes 91.0%`. Each question has a bar per option and highlights the likeliest one. Below 60%, the winner appears as uncertain beside the runner-up |
| `rerank()` | Count kept and best candidate, followed by kept labels and scores, best first |

Both rows open in full. Click the footer to switch to the returned JSON or back. Selecting any part of either view copies all the JSON. The [web UI](/docs/serve/chat/) shows the same results without the JSON view.

## Structured model calls

`models.structured` sends one request to a model of your provider accounts and returns an object that matches a JSON Schema. Use it to label, grade, or extract data that a snippet gathered.

```ts
const answer = await models.structured({
  model: "anthropic/claude-haiku-5-5",
  system: "Label the issue.",
  input: { title: issue.title, body: issue.body },
  schema: {
    type: "object",
    properties: { label: { type: "string", enum: ["bug", "feature", "question"] } },
    required: ["label"],
    additionalProperties: false,
  },
});
return answer.structured_output?.label ?? answer.error;
```

| Option | Value |
| --- | --- |
| `input` | Required. The user message. Caudra sends a string as it is and any other value as JSON. |
| `schema` | Required. The [schema](/docs/headless/structured/#schemas) of the answer. |
| `model` | `provider/model`. Defaults to the session's model. |
| `system` | The system prompt. The request has none without it. |
| `effort` | An [effort level](/docs/headless/structured/#effort-and-thinking) the model has. Defaults to the session's thinking. |
| `temperature`, `seed` | Sent where the [provider has the setting](/docs/headless/structured/#provider-support), otherwise an error |

The answer has an `outcome` of `ok`, `schema_failure`, or `refusal`. It also has `structured_output`, `reasoning`, and the other fields of an [output row](/docs/headless/structured/#output-rows). For `schema_failure` and `refusal`, `structured_output` is `null` and `error` says why.

- The model gets no tools, no conversation, and no instructions beyond `system`.
- Calls need no approval and work in plan mode. Only models that both [`allowed_models`](/docs/configuration/#provider) and the [space](/docs/spaces/limits/#limit-models-and-effort) of the session permit work.
- Up to 8 calls run at once in one Caudra process, across all snippets and apps. Further calls wait for a free place.
- A snippet stops at its `timeoutSec`, 120 by default. Raise it for a high effort level or many calls.
- The spend counts toward the session and appears in [`/usage`](/docs/token-economy/#lifetime-spend) under `structured`.
- A model or schema that cannot do what the call asks throws an `Error` before anything is sent.

## Embeddings

An active [embedding endpoint](/docs/providers/#embedding-endpoints) lets snippets compare many texts by meaning. Without one, calls throw an `Error` naming `caudra auth login --embedding`.

| Call | Returns |
| --- | --- |
| `await embeddings.rank(query, texts, { top_k, dimensions, timeout_ms })` | `[{ index, score }]`: the texts closest to `query`, best first |
| `await embeddings.embed(texts, { role, dimensions, timeout_ms })` | `{ vectors, model, dimensions }`: one vector per text, in order |

Use `rank()` to shortlist more texts than `rerank()` takes, then judge the shortlist:

```ts
const top = await embeddings.rank("crashes at startup", titles, { top_k: 100 });
const kept = await decisions.rerank("reports of a crash at startup", top.map((hit) => titles[hit.index]), { threshold: 0.6 });
return kept.map((hit) => titles[top[hit.index].index]);
```

- `score` is the cosine similarity with the query, from -1 to 1. It is not a probability, and its scale differs per model, so keep the best few with `top_k` instead of cutting at a fixed score.
- `rank()` compares the vectors outside the snippet and returns only the scores.
- `embed()` returns vectors of length 1, rounded to six decimals. The dot product of two vectors is their cosine similarity. Vectors of different models or widths cannot be compared.
- `role` is `"query"` or `"document"`, for vectors that serve a search. `rank()` sets both itself. Leave `role` out to compare the texts with each other, for example to find duplicates. [Queries and documents](/docs/providers/#queries-and-documents) lists the models that use it.
- `dimensions` asks for [shorter vectors](/docs/providers/#shorter-vectors) in this call.

| Limit | Value |
| --- | --- |
| Texts per call | 2,048 for `rank()`, 256 for `embed()` |
| Size | 32 KiB per text, 2 MiB per call |
| Requests | Up to 64 texts or 32 KiB each, 4 at once |
| `timeout_ms` | 30,000 for each request by default |

An empty list returns an empty result without a request. A blank or oversized text throws a `RangeError` naming its index. One failed request fails the entire call.

Both calls work in plan mode without approval, and send the texts to the endpoint's server. The [space](/docs/spaces/limits/#limit-models-and-effort) of the session has to allow the model. [`/usage`](/docs/token-economy/#lifetime-spend) lists their spend under `embedding`. The card shows the ten best texts with their scores for `rank()`, and the count, width, and model for `embed()`.

## Tools reached from `code`

The model calls these built-in tools only through modules. A direct call, even in `batch`, fails with the module call to use.

| Call | Runs the tool |
|---|---|
| `await image.generate(prompt, out, { quality, size, images, aspect_ratio, seed })` | `image_generate` |
| `await render.<action>(...)` | `html_render` |
| `await sheet.<action>(...)` | `sheet` |
| `await drawing.<action>(...)` | `drawing` |
| `await graph.<action>(...)` | `graph` |
| `await typst.<action>(...)` | `typst` |
| `await pdf.<action>(...)` | `pdf` |
| `await docs.<action>(...)` | `docs` |
| `await host.environment()` | `execution_environment` |
| `await browser.<action>(...)` | `browser` |
| `await computer.<action>(...)` | `computer` |
| `await messaging.sessions()` | `list_sessions` |
| `await messaging.send(target, text, { reply_to })` | `send_message` |
| `await messaging.publish(text, { topic, broadcast })` | `publish_message` |
| `await messaging.read({ topic, broadcast })` | `read_topic` |
| `await messaging.work()`, `messaging.<action>_work(work, ...)` | `work_assignment` |
| `await messaging.commission(target, text, { key, deadline, wait })`, `messaging.<action>_commission(commission, ...)` | `commission` |

Each tool keeps its permission rules, [tool group](/docs/system-prompts/#tool-groups), plan and read-only checks, change records, [usage](/docs/context/#inspect-the-active-window) under its own name, and card. Snippets get objects such as a saved image's `path`, peer responses, or the command host's facts and available commands from `host.environment()`.

### Image generation

`image.generate()` uses the image model selected on the `Images` page of `/model`. Without a selection or [`[images] model`](/docs/configuration/#images), Caudra uses the first backend you are signed in to. See [Image endpoints](/docs/providers/#image-endpoints) for sign-in and prices and `help("image.generate")` for sizes, quality, and reference images.

| Result | Meaning |
| --- | --- |
| `path` | One saved PNG. Check this path because Caudra never overwrites a local file |
| `model` | `<backend>/<model>` in the card header |
| `cost` | US dollars in the header, or `null` for a subscription or unknown price. Counts toward run budgets and [`/usage`](/docs/token-economy/#lifetime-spend) under `image` |

### Typst

The `typst` module works with Typst 0.15.1 documents in the project.

| Call | Result |
| --- | --- |
| `typst.check(path)` | Compile without writing files |
| `typst.compile(path)` | PDF beside the main file. `{ format: "png" }` or `{ format: "svg" }` writes one file per page |
| `typst.preview(path, { pages })` | Up to 8 page images for the model after the `code` result |
| `typst.templates()` | List built-in, user, and project [templates](/docs/documents/#templates). Requires permission to list project templates |
| `typst.new(path, { template })` | Create from a template without overwriting files. Requires permission to read user or project template files and write new files |

`check`, `compile`, and `preview` compile the whole document and return `errors` and `warnings` with file, line, and column.

- Each compilation has 60 seconds and 2 GiB. Reading the main file and writing `compile` output use normal file permissions.
- Documents read only project files. Uncached Typst Universe packages require download approval for `packages.typst.org`. Plan and read-only modes prevent downloads.
- Built-in fonts are New Computer Modern, Libertinus Serif, and DejaVu Sans Mono. System, user, and project `fonts/` fonts also work.

The [typst skill](/docs/skills/#typst) provides syntax and common templates. [Documents](/docs/documents/) covers packages and web preview.

### PDF

The `pdf` module reads PDF files in the project. A PDF that needs a password cannot be read. Positions are in points from the top left corner of the page.

| Call | Result |
| --- | --- |
| `pdf.info(path)` | Page count, metadata, bookmarks, and each page's size, fonts, and `scanned` hint |
| `pdf.text(path, { pages, positions, blocks })` | Text in drawing order per page. `positions` adds boxes for runs of consecutive glyphs on one baseline. One line can have multiple runs. `blocks` adds paragraphs and headings with font, size, bold, and italic |
| `pdf.render(path, { pages, ppi })` | Up to 8 page images for the model after the `code` result. Writes nothing. Pages count toward the 20 images per run |
| `pdf.images(path, { page, out })` | Extract page images into `out` without overwriting files. Each image needs write permission. Plan mode refuses this call |
| `pdf.diff(a, b, { pages })` | Pair pages by text and report word changes, changed boxes, and the share of area changed per differing pair |

Each call has 60 seconds and 2 GiB and requires read permission for each PDF. See `help("pdf")` for results and [Documents](/docs/documents/#read-and-compare-pdfs) for example requests.

### Docs

The `docs` module reads project files from Word (`.docx`, `.doc`), PowerPoint (`.pptx`, `.ppt`), and Excel (`.xlsx`, `.xls`). The format comes from the file's contents, so a misnamed file still reads. A document that needs a password cannot be read.

| Call | Result |
| --- | --- |
| `docs.read(path, { format })` | `{ text, format, cut }` in `"markdown"` or `"text"`, up to 2 MiB. `.docx` tracked changes and comments use [CriticMarkup](/docs/documents/#tracked-changes-and-comments) |
| `docs.info(path)` | Format, page, slide or sheet count, title, author, and dates. For `.docx`, counts of comments, insertions, deletions, and formatting changes |
| `docs.convert(path, { to, out })` | Write `"markdown"` or `"pdf"` beside the original or to `out` in the project. Requires write permission and never overwrites files. Plan mode refuses conversion |

Each call has 60 seconds and 2 GiB and requires read permission. See `help("docs")` for results.

### Graphs

The `graph` module reads and writes `.cgraph` documents of objects, links, claims, sources, and notes.

| Path | Location |
| --- | --- |
| Any project path ending in `.cgraph` | In the project. Git shows a changed record on its own line |
| `private:<name>.cgraph` | In the project's private folder in Caudra's state directory, outside the repository |

| Call or option | Effect |
| --- | --- |
| `graph.create(path, { preset })` | Start with the schema for `blank`, `research` (web research), or `software` (dependencies) |
| `graph.open(path)` | Get a handle for later calls |
| `schema`, `get`, `find`, `neighbors`, `paths`, `evidence`, `claims`, `facts` | Read up to 200 items per page with `total` and `truncated` |
| `query` | Run one read-only GQL statement |
| `view` | `valid_at` selects facts true at that time. `known_at` selects what the file recorded by then. `include_proposed` includes proposals |
| `patch` | Write against a named version. A changed file or schema violation prevents the write. Schema errors explain the fix |
| `propose`, `queue`, `review` | Write objects, links, and claims as `proposed`, list pending entries, and review them. Normal reads omit proposals until acceptance |
| `resolve` | Identify an object only for a unique match by label, alias, or identifier |
| `validate`, `diff` | List file problems or compare versions record by record |

An active [decision endpoint](/docs/providers/#decision-endpoints) suggests a judgement beside each new proposal, such as whether a quotation supports a claim. Suggestions never accept or reject entries.

Limits and permissions:

- A file holds up to 20 MB. Loading has 60 seconds. Each graph gets up to 1 GiB, with 2 GiB shared across open graphs. An idle graph closes after 10 minutes.
- Reads use file read permissions. `create`, `patch`, `propose`, and `review` require write permission and fail in plan mode.

Each card names the file, counts its contents, and lists changes. Open project graphs in the web UI's [graph tab](/docs/serve/files/#graph-documents). `help("graph")` lists record shapes and results.

## pstack scripts

Enabling the [pstack skill](/docs/skills/#pstack) makes its scripts available locally without Bun or Bash. Pass command-line arguments as strings. Each call returns `{ code, stdout, stderr }`. A nonzero `code` is a script result the snippet can handle, such as a failed plan check.

```ts
const checked = await pstack.check_plan("plans/feature.md");
return checked.code === 0 ? "plan passes" : checked.stdout;
```

| Call | Based on | Does |
|---|---|---|
| `pstack.log(logfile, phase, decision, why, evidence, result)` | `log.sh` | Appends one tab-separated row to a work log, writing the header first |
| `pstack.check_plan(plan_md)` | `check-plan.mjs` (0.15.30) | Checks a plan's structure and its verification boxes. `pstack.check_plan("--plan")` checks the [session plan](/docs/permissions/#plan-mode) instead, the one the `plan` tool writes |
| `pstack.worktree_audit("-b", "origin/main", repo)` | `worktree-audit.sh` | Fetches the base branch, best effort, then lists every worktree with its branch state. `LAST_CHAT` names the newest Caudra session that worked there |
| `pstack.watch_pr("--pr", "123", "--status-only")` | `watch-pr` | Reports a pull request's checks and reviews through the GitHub CLI, `gh`. Without `--status-only` it polls until a verdict, so give the run a `timeoutSec` that covers the wait |
| `pstack.orch("--store", dir, ...)` | `orch.ts` (0.15.30) | Reads and writes existing orchestration stores. Every call names its store |
| `pstack.statechart("Pay.tla")` | `statechart.ts` | Checks a TLA+ spec with `tla-checker`. Writes `chart.mmd` and `report.md` in `Pay-chart` beside the spec. Choose a new or empty directory with `--out`. Use `--config` for a configuration file and `--view` for labels. |

For existing projects, `pstack.statechart("from-spec", "Pay.tla")` still uses `Pay.map.mjs` and draws a Mermaid chart per bug in `Pay-statechart`. The JavaScript mapping cannot import modules. `from-chart` builds and checks a TLA+ skeleton from an agreed chart. `compare` diffs charts. Caudra does not run Lean or export PNGs from this command.

Script options and limits:

- `pstack.watch_pr("--help")`, `pstack.orch("--help")`, and `pstack.statechart("--help")` list all options.
- Long calls show their latest line on the card. `timeoutSec` ends outstanding calls, including a polling `watch_pr`. To release the turn, ask the agent for a [hook](/docs/hooks/) that checks the pull request on a `schedule` event.
- `git` and `gh` run without prompts, with Caudra's [proxy](/docs/cli/#network-proxies) and [shell environment](/docs/cli/#shell-host-configuration), including variables forwarded by `/env` or `[agent.shell_env]`.
- A `gh auth login` saved in the config file works directly. For token or keyring sign-in, forward `GH_TOKEN`, `GITHUB_TOKEN`, or required variables such as `DBUS_SESSION_BUS_ADDRESS` with `/env` or `[agent.shell_env] pass`. Sign-in failures appear at the end of `stderr`.
- `ORCH_STORE` and `ORCH_REPO` come only from Caudra's environment, never the project `.env`.

## Permissions

Starting `code` needs no prompt by default. Caudra reviews each call separately because only calls can reach outside the runtime.

| Call | Review |
|---|---|
| An MCP tool | By its `server.tool` name, under the [MCP rules](/docs/permissions/rules/#mcp-tool-calls) |
| `read_resource()` | Asks, scoped to the server and URI. `resources()` never asks |
| `history` in the current project | Allowed |
| `history` in another project, or `scope: "all"` | Asks, as [Privacy and permissions](#privacy-and-permissions) describes |
| `decisions.decide()`, `decisions.rerank()` | Allowed |
| `models.structured()` | Allowed |
| `embeddings.rank()`, `embeddings.embed()` | Allowed |
| `image`, `render`, `sheet`, `drawing`, `graph`, `typst`, `pdf`, `docs`, `host`, `browser` | Under the rules of the tool the call runs, such as `image_generate`. The prompt shows the call as the snippet made it |
| `pstack.log()`, an `orch` command that changes the store, `statechart` with a `.tla` file, `from-spec` or `from-chart` | Asks, scoped to `pstack:<script>`, naming the log file, store directory, or the input and output paths, so file rules and protected paths apply. Plan mode refuses them because they write files |
| `pstack.check_plan()`, `pstack.worktree_audit()`, `pstack.watch_pr()`, `statechart`'s help and `compare`, `orch`'s help and read-only commands such as `unit list`, `gate list`, and `frontier show` | Asks, scoped to `pstack:<script>`, naming the file or store a call reads. Plan mode allows them. `worktree_audit` still fetches the base branch |
| `integrations.request()`, `integrations.issue()`, `integrations.search()` | Asks, scoped to `integration:<service>:<label>`, as [Agent access](/docs/integrations/#agent-access) describes. Plan mode allows reads only. `integrations.list()` never asks |
| An app's tool, or `apps.call()` | Asks, scoped to `app:<app>.<tool>`, as [app permissions](/docs/apps/#permissions) describe |
| `apps.try()`, `apps.publish()`, `apps.rollback()` | Asks, scoped to `apps.try:<app>.<tool>`, `apps.publish:<app>`, or `apps.rollback:<app>`. The publish prompt shows the capability changes |
| `apps.list()`, `apps.checkout()`, `apps.validate()`, `apps.test()`, `apps.logs()` | Allowed. A draft outside the project's read roots is refused |
| `help()`, `mcp.search()`, `mcp.servers()` | Allowed |

A deny rule for `code` itself blocks every run. `code` cannot be disabled with `disabled_tools` or a profile, because the modules live in it. Turn off a module's [tool group](/docs/system-prompts/#tool-groups) instead.
