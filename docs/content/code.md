---
title: "Code"
description: "Run JavaScript and TypeScript snippets to compute and access past conversations, MCP servers, images, and the decision engine through modules."
---

The model has one tool for running JavaScript and TypeScript, `code`. A snippet computes, reshapes data, and reaches what the session connects it to through [modules](#modules): the [stored history](#search-past-conversations) of your conversations, your [MCP servers](/docs/mcp/#code-mode), [image generation and the host description](#tools-reached-from-code), the session's [hooks](/docs/hooks/), and the [decision engine](#decisions-and-reranking). It filters and summarises before anything reaches the model, so a search over hundreds of results can come back as three lines.

```ts
const { hits } = await history.search("flaky retry test", { since: "2026-09-01" });
return hits.slice(0, 3).map((hit) => [hit.when, hit.title, hit.snippet]);
```

`code` is offered in every session and cannot be turned off. Its definition never changes, so connecting a server, signing in, switching decision endpoints, or switching to plan mode leaves the [prompt cache](/docs/configuration/#the-prompt-cache) intact. The [Tools](/docs/tools/#code) page lists its parameters.

## Snippets

A snippet is the body of an async function. `return` gives the result, and the model receives it together with anything the snippet printed with `console.log` or `console.error`. `await` works anywhere in the snippet. Caudra [type-checks](#type-checking) every snippet before it runs.

A snippet that calls nothing outside the runtime runs without a permission prompt. Each call it makes to a module is [reviewed on its own](#permissions).

A call starts when the snippet makes it, whether or not the snippet awaits it. A run that returns before its calls finish waits for them before it ends. The returned value is captured when the snippet returns, so a call that finishes later cannot change it. If `timeoutSec` passes first, the run keeps what it returned and stops the calls still running. Run independent calls together with `Promise.all`:

```ts
const [here, everywhere] = await Promise.all([
  history.search("sqlite pin", { limit: 5 }),
  history.search("sqlite pin", { scope: "all", limit: 5 }),
]);
return [here.hits.length, everywhere.hits.length];
```

Up to 8 calls run at once, and later ones wait their turn. One run makes at most 100 calls, excluding `help()`. A call beyond that limit throws an `Error` with the code `call_limit` where it was made, so the snippet can keep what it gathered with [`store()`](#variables-between-runs) and continue in the next run. A [resumed run](#runs-that-caudra-stopped) counts the calls it made before Caudra stopped, so a resume never raises the limit.

Values cross between the snippet and Caudra as JSON. An integer above 2^53 - 1, which a JavaScript number cannot hold exactly, arrives as a decimal string. A call refuses a `BigInt` argument, so convert it with `String()` or `Number()` first. A call and `store()` also refuse a Promise or a function anywhere in the values they take, with a `TypeError` that names the argument or key. A Promise there usually means a missing `await`. A Promise in the returned value fails the run, and a function there is left out.

A run keeps the first 256 KiB that the snippet prints with `console.log` and the first 256 KiB of `console.error` and `console.warn`. When the snippet prints more, Caudra cuts the rest, and the model reads that the output was cut and that it should print less or return a summary.

### Errors

A failed call throws an `Error` and a refused one a `PermissionError`. The snippet can catch either and continue. Calls that ran before a failure keep their effects.

The error's `code` says why the call failed:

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

When the snippet names a tool, server, or `help` topic that does not exist, `suggestions` lists the names it may have meant. The `HostError` type declares `code` and `suggestions`. An error the runtime throws on its own, such as the `TypeError` for a Promise argument, has no `code`:

```ts
try {
  return await github.search_issues({ q: "flaky retry test" });
} catch (error) {
  if ((error as HostError).code !== "timeout") throw error;
  return "GitHub timed out";
}
```

A snippet that does not catch an error ends with it, and the model reads the error's name, code, message, and suggestions.

A promise that rejects while nothing awaits or catches it, such as a call the snippet started and never awaited, does not end the run. The model reads these rejections after the result, or after a failed run's error, each with its error's name, code, and message. It reads up to 32 and a count of the rest. The card counts them and shows the first.

## Modules

A module is a namespace of async calls that reach beyond the runtime. `await` each call.

| Module | Calls |
|---|---|
| `history` | `search`, `read`, `sessions`: [past conversations](#search-past-conversations) |
| `board` | `list`, `read`, `create`, `update`, `move`, `link`, `unlink`: the repository's [board](/docs/board/#agents) |
| `mcp` | `search`, `servers`, `resources`, `read_resource`. Each MCP server is also a namespace of its own, such as `github` |
| `messaging` | `sessions`, `send`, `publish`, `read`, `work` and the `*_work` calls, `commission`, `commissions` and the `*_commission` calls: [agent messaging](/docs/messaging/), experimental |
| `decisions` | `decide`, `rerank`: [judgements from the decision engine](#decisions-and-reranking) |
| `image` | `generate`: a raster image, as [Image generation](#image-generation) describes |
| `render` | `html`, `screenshot`: an HTML page shown in the chat, as [HTML previews](/docs/serve/#media-and-html-previews-experimental) describes |
| `sheet` | `create`, `open`, `write`, `set`, `format`, `read`: `.xlsx` workbooks, computed by IronCalc |
| `drawing` | `create`, `read`, `add`, `update`, `delete`, `slides`, `diff`, `render`, `export`: Excalidraw `.excalidraw` drawings and slide decks, as the [`slide-decks` skill](/docs/skills/#slide-decks) teaches |
| `graph` | `create`, `find`, `neighbors`, `paths`, `query`, `patch`, `propose`, `review`, and more: [graph documents](#graphs), experimental |
| `typst` | `check`, `compile`, `preview`, `templates`, `new`: Typst documents compiled to PDF, PNG, or SVG, as [Typst](#typst) describes |
| `host` | `environment`: the capabilities of the machine that runs commands |
| `hooks` | `arm`, `list`, `disarm`, `history`: [hooks](/docs/hooks/) this session runs on its events and schedules, experimental |
| `apps` | `list`, `checkout`, `validate`, `test`, `try`, `publish`, `rollback`, `logs`, `call`: [apps](/docs/apps/), experimental. Each published app is also a namespace of its own, such as `standup` |
| `browser` | `open`, `observe`, `perform`, `read`, `run`, and more: the [built-in browser](/docs/serve/#built-in-browser-experimental) |
| `integrations` | `list`, `request`, `issue`, `search`: your saved [integration connections](/docs/integrations/#agent-access) |
| `pstack` | `log`, `check_plan`, `worktree_audit`, `watch_pr`, `orch`, `statechart`: [pstack's scripts](#pstack-scripts), only while the pstack skill is on |

A call takes its required arguments in order, then one object of options, as in `history.search("flaky test", { scope: "all" })`.

`help` is available alongside [`withTimeout`](#run-time), `store`, `load`, and `console`. The `code` description has one line per module that names what the module is for and the words that call for it. `help` returns how to use it as text when the model needs it:

- `await help()` lists every module, and whether this session can reach it now.
- `await help("history")` returns a module's page with every call's signature.
- `await help("image.generate")` returns one call's full reference.
- `await help("github")` returns an MCP server's tools and their signatures.

The snippet returns or prints the page to read it, as in `return await help("history")`.

A module the session cannot reach still exists, so snippets use the same names in every session. Its calls throw an `Error` with the code `unavailable` and the fix, such as signing in or enabling a tool group, and `help()` lists the same reason.

Some calls require the model to read their reference first, including `history.search`, `history.read`, and `image.generate`. The `code` description marks them. Without that reference, the first such call in a conversation does not run. It throws an `Error` with the code `read_first` carrying the full reference, with no transcript row, prompt, or spend. Repeating the call then runs it. Reading `help` for the call or its module first lets the first call run at once. After a compaction, or in a resumed or forked session, the next call asks again because the reference is no longer in the context. A subagent keeps its own record. Calls without this mark run without a reference check.

## Run time

A run stops after `timeoutSec` seconds, 120 by default and at most 3600, counted on the wall clock across computation and calls. The model raises it for long-running calls, such as a `pstack.watch_pr` call that polls a pull request. A run that times out keeps the rows of the calls it made but loses its printed output. The [store](#variables-between-runs) keeps the values from before the run, and the model reads that it ran past `timeoutSec`.

`withTimeout(seconds, start)` gives single calls a shorter limit. It calls `start` at once and returns what `start` returns. A call that `start` makes is cancelled when it runs longer than `seconds`, and it throws an `Error` with the code `timeout`. Calls outside `start` keep running, and so does the run:

```ts
const found = await withTimeout(10, () => github.search_issues({ q: "flaky retry test" })).catch(
  (error: HostError) => {
    if (error.code !== "timeout") throw error;
    return null;
  },
);
```

The limit covers only the calls `start` makes before its first `await`. A call it makes after an `await` has no limit, and a `start` that makes no call before its first `await` throws a `TypeError`. `seconds` can be a fraction such as `0.5`, and it must be greater than 0. A `withTimeout` inside another gives its calls the smaller limit, and no limit goes past the run's `timeoutSec`.

Each call's time starts when Caudra lets the call through, so a permission prompt does not use it up. A call that timed out before Caudra stopped keeps its `timeout` error in a resumed run and is not made again. A wait that a resumed run takes up again, such as a [commission wait](#runs-that-caudra-stopped), gets its whole limit again from the resume.

Inside the runtime, a run may compute for about a billion operations and use 256 MiB of memory. Waiting for a call uses neither. The arguments of calls that have not returned yet may take 64 MiB in all. A run that reaches a limit, or recurses too deeply, stops with a message that names the limit, so a runaway loop ends without waiting for `timeoutSec`. `Esc` stops a run at once, even one that computes before its first call.

## Variables between runs

Variables last for one run. To carry a value to a later run, the snippet stores it:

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

`store(key, value)` keeps a JSON value under a string key, and storing `undefined` removes the key. `load(key)` returns the value, or `undefined` when the key holds nothing. Its type is `any` unless the snippet names one, as in `load<string[]>(key)`. `load` sees what the same run stored before it. The store holds up to 256 keys and 1 MiB in all.

A run saves its stored values for later runs only when it returns. A run that throws, times out, or is stopped leaves the store unchanged.

The main agent and each subagent have their own store. In a saved session it lives in the session database, so it outlasts a restart of Caudra. Each run starts from the store of the newest finished run whose call is still in the conversation, so rewinding the conversation drops what later runs stored. A forked conversation starts with an empty store. In a session that is not saved, such as an `--ephemeral` one, the store lives in memory and ends with the process. The model can pass `reset: true` to start a run with an empty store. When stored values are lost, the result says so.

## Runs that Caudra stopped

Caudra writes each call a snippet makes to the session database before it makes the call, and the answer when it arrives. When Caudra stops during a run, such as on a crash or a kill, the next load of the session resumes the run from that journal:

1. The snippet runs again from the start, with the same random seed, clock, and store.
2. The run sees the modules and MCP servers it started with. A server connected since then is not defined in the run. A call to a server removed or rebound since then throws an `Error` with the code `unavailable`, as does an `mcp.*` helper call that names such a server or one connected since.
3. Each call that had finished gets its recorded answer and is not made again.
4. A call that was still running is made again only when it is safe to repeat: a read such as `history.search`, `help`, `mcp.search`, `host.environment`, or an MCP tool its server marks read-only. Any other call throws an `Error` with the code `interrupted`, where the snippet awaits it.
5. After the last recorded answer, the run continues as a normal run.

The card of the original call shows it as interrupted, and the resumed run's result reaches the model as a report in the conversation. If Caudra stops again before the report arrives, the next load of the session delivers it. While recorded answers are fed back, the card notes `replaying 3 of 7`.

Some calls start work that goes on outside the run and then wait for it. `messaging.commission(target, text, { wait: true })` requests a commission and waits for its outcome. Caudra records the commission before the snippet goes on. A resumed run does not request it again or ask for permission. It waits on the same commission, and the call's row reads `messaging.commission(...), resumed`. When Caudra stopped before it recorded the commission, the resumed call throws an `Error` with the code `interrupted` and requests nothing. `messaging.commissions()` shows whether the hub got the first request. A [`withTimeout()`](#run-time) around the call limits only the wait. When the wait times out or the run is stopped, the commission goes on.

Caudra does not resume a run whose `timeoutSec` deadline passed while it was stopped, a run whose journal it cannot read, or a subagent's run. Such a run ends as interrupted and leaves the store as it found it. A resumed run keeps its deadline, so the time Caudra was stopped counts toward its `timeoutSec`.

## The JavaScript runtime

Snippets run on QuickJS, compiled to WebAssembly and built into Caudra. The language is ES2022 with its standard built-ins, such as `JSON`, `Math`, `Date`, `Map`, `Set`, `RegExp`, and `Promise`. There is no Node.js or browser API: no `require`, `import`, `fetch`, `setTimeout`, `Intl`, file system, or network.

A snippet cannot sleep or wait for time to pass.

`Date.now()` and `new Date()` read a clock that starts at the time the run started and moves forward only when a call's answer arrives. A loop that reads the clock never sees it advance. The time zone is UTC. `Math.random()` is seeded for each run. Caudra records the seed and the time each answer arrived, so a [resumed run](#runs-that-caudra-stopped) sees the same values.

### Type checking

Before a snippet runs, Caudra checks it as TypeScript against declarations of every module and MCP server the session reaches: each call's arguments, its options, and its result where the module or server describes it. A misspelt call, a missing argument, or an option of the wrong type stops the snippet before any call is made, and the model reads each error with its line and column. Type annotations are optional, so plain JavaScript passes when its calls match.

A snippet written in Python does not run. The model reads one line on how to write it in JavaScript.

## Where snippets run

Snippets always run on this machine, where your MCP servers and your stored history are.

> **Note**
>
> **Snippets run in a WebAssembly runtime inside the Caudra process.** The runtime has no file system, network, subprocess, or environment access. A snippet reaches the outside only through the calls Caudra answers, and each call passes a permission check. Each run starts in a fresh runtime, and a run that reaches a limit or fails inside the runtime ends only itself. The runtime is not an operating-system boundary: it runs inside Caudra, as your user.

Each agent runs one snippet at a time. To run work in parallel, the model starts several calls in one snippet. A `code` call also waits until the model's response is complete before it starts, even when other tools start while the response streams. A response that is retried or abandoned therefore cannot leave a snippet running.

## In the transcript

A `code` card shows the snippet, numbered and highlighted as TypeScript. Like a `shell` card, its header counts the time while the snippet runs and then shows how long the run took. While the snippet runs, the header also notes what the run is doing: `initializing runtime` the first time in a process, `loading checker` the first time a snippet is checked, `type-checking`, `stripping types`, `running`, `waiting on 2 calls`, or `replaying 3 of 7` in a [resumed run](#runs-that-caudra-stopped).

Below the snippet comes a row for each call the snippet made, labelled like `history › search` or `github › list_issues` with its status, then what the snippet printed, the value it returned, and why it stopped when it did not finish. The rows fill in while the snippet runs. A [Home Assistant](/docs/mcp/#home-assistant) or [Executor](/docs/mcp/#executor) row shows its call's card without a click, and a click folds it. Opening any other row shows that call's own card. A row for a [tool reached from `code`](#tools-reached-from-code) opens to the card the tool draws on its own, such as the image thumbnail of `image.generate`.

An object or an array that the snippet returned, or printed with `console.log` on a line of its own or as all it printed, shows as a folded tree: one row such as `▸ {…} 7 keys`. A click on that row opens the whole tree, a click on any `{` or `[` row inside folds or opens that part, and a click on the first row folds the tree again. The [raw view](/docs/mcp/#results-in-the-transcript) of an MCP call's card draws an object or an array the same way, open. Any other output, such as `console.log(hits.length)` or a formatted line, shows as text. When the tree is only what a call answered, such as `return await host.environment()`, that call's card also shows without a click, and a click folds it. The model still reads everything the snippet printed, as text. Output that runs long scrolls in a window of [`ui.scroll_card_lines`](/docs/configuration/#ui) rows, like a `shell` card. When the output holds a tree, the card instead draws it whole, opened trees included, and holds back only long text. MCP call cards are described in [Results in the transcript](/docs/mcp/#results-in-the-transcript).

A running task card lists each step its subagent has taken, newest last. A subagent's `code` run shows there as the calls it makes: `code 3 calls`, with the 8 newest beneath it, each written as the snippet made it, such as `history.search("flaky test", { scope: "all" })`, and marked by its status. A run that makes no calls shows its snippet instead: a one-line snippet shows that line, and a longer one shows its first statement and how many lines it has.

## Search past conversations

The `history` module searches the conversations stored on this machine: what you wrote, what the model answered and reasoned, the tools it called, and what they returned. It includes the parts of a conversation that compaction removed from view, and the transcripts of its subagents. The model uses it to find an earlier decision, a command that worked, or the session where a bug was last seen.

```ts
const found = await history.search("why we pinned the sqlite version", { scope: "all" });
return await history.read(found.hits[0].ref, { around: 2 });
```

### Functions

| Function | What it returns |
|---|---|
| `await history.search(query, { scope, kinds, tools, since, until, sort, rerank, limit, offset })` | `{ hits, ranking, judged_unrelated, more, unindexed_sessions, note }` |
| `await history.read(ref, { offset, limit, around })` | One item's full text, from byte `offset` (0 by default) and up to `limit` bytes (8000 by default), with up to `around` neighbouring items on each side (0 by default) |
| `await history.sessions({ scope, title, limit, offset })` | Sessions in scope, most recently updated first, each with `session`, `title`, `project`, `updated`, `items`, and `subagent_items`. `title` keeps sessions whose title contains it, in any letter case. `limit` defaults to 20 and stops at 100 |

All `search()` options are optional. Its arguments are:

- `query` is free text. Each word is matched on its own, and `"a quoted phrase"` is matched whole. Only the first 16 words or phrases count.
- `scope` picks the sessions to search, `"project"` by default, as [Scopes](#scopes) lists.
- `kinds` keeps only `user`, `assistant`, `summary`, `reasoning`, `tool_call`, or `tool_result` items. A `summary` is a compaction summary.
- `tools` keeps only calls and results of the named tools, such as `["shell"]`.
- `since` and `until` take an ISO date or datetime, such as `2026-10-16` or `2026-10-16T09:30:00Z`. A time without an offset is UTC.
- `sort: "newest"` orders matches by time instead of relevance.
- `rerank: false` skips [reranking](#ranking) for this call.
- `limit` defaults to 10 after reranking and 20 without, and stops at 50. `offset` pages through the rest.

Each hit has `ref`, `session`, `title`, `project`, `when`, `kind`, `tool`, `agent`, `snippet`, and `score`. `ref` is an opaque string to pass to `read()`. `agent` names the subagent whose transcript holds the item, and is `null` for the main conversation. `snippet` is up to 320 bytes around the densest cluster of matched words, each match marked as `«match»`. `when` is UTC.

`read()` returns the item's `text` with `offset`, `total_bytes`, and `next_offset` for the next page, up to 64 KiB at a time. `before` and `after` preview up to 20 neighbouring items each, 200 bytes apiece.

### Scopes

| `scope` | Searches |
|---|---|
| `"session"` | This conversation, with its compacted parts and subagents |
| `"project"` | Every session of this project: its main checkout and its linked worktrees |
| `"all"` | Every stored session on this machine |
| A path | The project at that path, with its checkout and linked worktrees. A relative path starts at the current project directory |

A conversation that was forked appears in both sessions. Search keeps each item once, from the session updated most recently.

### What is indexed

Search runs on a full-text [index](/docs/sessions/#search-index) in the session database, `caudra.db` in your [state directory](/docs/configuration/#directory-layout). The index stores no copy of the text, so snippets and `read()` come from the stored conversation itself.

| Item | Indexed text |
|---|---|
| Your messages | The text, without the `<system-reminder>` blocks Caudra adds. Reminders Caudra injected on their own are left out |
| Assistant text | The text. A compaction summary is a `summary` |
| Reasoning | The text, unless the provider redacted it |
| Tool calls | The tool name and the string values of its input, up to 4 KiB |
| Tool results | The first 12 KiB and the last 4 KiB of the result text |

Words are stemmed and accents are folded, so `retrying` finds `retry` and `café` finds `cafe`.

Before each query, Caudra indexes what changed in the query's scope for up to 1.5 seconds. What is still not indexed after that counts in `unindexed_sessions`, and a later query finds it. The first search over a large history can therefore report unindexed sessions while the TUI's background indexing catches up.

### Ranking

Without reranking, matches come back in keyword order. Items that contain every word come first, and items that contain some of them fill any shortfall. Within each tier, the BM25 score orders them, weighted by kind: your messages and compaction summaries count most, then assistant text, reasoning, tool calls, and tool results. `score` is that weighted BM25 score, and `ranking` is `"keyword"`.

With a [decision endpoint](/docs/providers/#decision-endpoints) active and the `history_search` feature set to `enforce`, Caudra reranks:

1. Keyword search picks a pool of up to 64 matches, at most 8 from any one session when the scope spans sessions. With `sort: "newest"`, the pool is the 64 newest matches.
2. The engine judges each match against the query: does this excerpt help answer it? The whole pool goes in one request, so the engine reads the query once. The request waits up to one [`rerank_timeout_ms`](/docs/configuration/#decisions) for every 16 matches, so a full pool waits up to four budgets.
3. Matches below `thresholds.relevance_floor` are dropped. The rest come back best first, or in time order with `sort: "newest"`, 10 to a page by default.

After reranking, `ranking` is `"reranked"`, `score` is the probability of relevance, `judged_unrelated` counts the dropped matches, and `more` says whether kept matches remain in the pool. When every match was judged unrelated, `hits` is empty and `note` suggests a new query or `rerank: false`.

The engine receives the query and, for each match, its kind, tool, date, session title, and an excerpt of up to 600 bytes, redacted and cut before it is sent. When the engine fails or times out, the search returns keyword order and `note` says so. In `shadow` the engine is still asked and its answer goes to the [decision log](/docs/permissions/#decision-engine-advice), and the search returns keyword order.

```toml
[decisions.features]
history_search = "enforce"
```

The card's row summarises what happened, such as `reranked 64 keyword matches, kept 12, showing 10` or `keyword order: 20 of 143`.

### Privacy and permissions

The current project's history needs no approval: its checkout and linked worktrees. `/cd` moves the current project with it. Another project and `scope: "all"` ask first, and so does a `read()` of an item from another project. The prompt shows the call as the snippet made it, such as `history.read("…", { limit: 5000 })`, and what it reads: which session, or which project's history it searches. Choices 2 and 3 remember reading that project's history, or the history of all projects, rather than the one call. [Session history](/docs/permissions/#session-history) lists the rules.

History calls only read, so they work in [plan mode](/docs/permissions/#plan-mode) and in [read-only agents](/docs/permissions/#read-only-agents). Where no one can answer a prompt, a read of another project's history is denied unless a rule allows it. A session that is not saved, such as an `--ephemeral` one, has no history to search, and every call throws an `Error`.

> **Note**
>
> **Results are not redacted.** A tool result that printed a token can come back in a snippet or a `read()`. Other projects ask first for this reason. Only the excerpts sent to the decision engine for reranking are redacted.

## MCP servers

Each enabled MCP server is a namespace, and each of its tools is an async method of that namespace that takes one object of arguments:

```ts
const issues = await github.list_issues({ owner: "caudra", repo: "caudra" });
return issues.filter((issue) => issue.comments > 10).map((issue) => issue.title);
```

The model learns the servers and their tools from a `# MCP servers` reminder, and `mcp.search()` finds the tools the reminder leaves out. [Code mode](/docs/mcp/#code-mode) covers the server list, calls, results, resources, and naming. A server named after a module, such as `history`, gets a trailing `_`: `history_`.

## Decisions and reranking

With a [decision endpoint](/docs/providers/#decision-endpoints) active, the `decisions` module answers `decisions.decide()` and `decisions.rerank()`. They work on what a snippet gathered: a snippet calls a server or searches history, then judges, filters, or sorts the result before any of it reaches the model, or branches on a judgement without another round trip.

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

`decide()` takes a list of `predicate`, `choice`, and `score` questions in the shape of OpenAI Decisions, each with a `name`. `input` is the state the questions are about, and it must stay within 1,500 bytes as JSON. Read an answer by its question's name, as in `result.by_name.urgent.probability`.

`rerank()` judges up to 256 candidates, each a string or a small object. `index` is a candidate's position in `candidates`, and `score` is the probability that it is relevant. `threshold` drops candidates below it, and `top_k` keeps at most that many. Candidates go out 64 to a request, with up to 4 requests at once. Each request waits up to one [`rerank_timeout_ms`](/docs/configuration/#decisions) for every 16 candidates it holds, like Caudra's own reranking, unless the call passes a shorter `timeout_ms`. A `decide()` call waits up to `timeout_ms` from the configuration. An empty list returns `[]` without a request.

The model learns how to use both from the `# MCP servers` reminder, which describes them while an endpoint is active, with or without servers. Without an endpoint, a call throws an `Error` that names `/decisions model`.

The reminder also tells the model how to get reliable answers, following the habits of Caudra's own question sets:

- Keep `input` to the fields the questions judge, and name the field in each question: "Does `body` report a crash?".
- Write `instructions` as a map when a question has edge cases: `{"question": "...", "focus": "what counts and what does not"}`.
- Give each choice and level a `description` that sets it apart from the others.
- Write the rerank `query` as the need rather than keywords, and send each candidate as a short label and summary. `index` maps back to the full item.
- Act on a predicate at about 0.85 or more. Below 0.6 the answer is a guess.
- Judge one item per call. `decide()` answers each question once for the whole `input`, so a list of items gets one call per item, with every question about that item in the call. A local engine answers overlapping calls one at a time, and each call waits only `timeout_ms`, so a snippet that runs many calls with `Promise.all` passes a larger `timeout_ms`.

A call needs no approval and works in plan mode, since it only reads. A malformed question or argument throws a `TypeError` or a `RangeError` before anything is sent. An unreachable engine, a timeout, a refusal, or an invalid answer throws an `Error`, and one failed request fails the whole `rerank()`. The opt-in [decision log](/docs/permissions/#decision-engine-advice) records each call under the feature `code`. Answers are data for the snippet: they never grant a permission.

The card shows each call as a row. A `decide()` row lists its verdicts, such as `severity high 82.4% · parser_bug yes 91.0%`, and a `rerank()` row says how many candidates it kept and names the best one. Both rows always show in full: a `decide()` row shows each question with a bar for every option. The likeliest option is highlighted, and a winner below 60% is marked uncertain alongside the runner-up. A `rerank()` row shows the candidates it kept, best first, each with its score and the label it was given. Click the row's footer to switch to the JSON the snippet received, and click it again to go back. Selecting any part of either view copies that JSON whole. The [web UI](/docs/serve/#chat) opens both rows with the same verdicts, bars, and kept candidates, without the JSON view.

## Tools reached from `code`

These built-in tools are not offered to the model on their own. The model calls them as module calls, which keeps them out of every request until they are needed:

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
| `await messaging.sessions()` | `list_sessions` |
| `await messaging.send(target, text, { reply_to })` | `send_message` |
| `await messaging.publish(text, { topic, broadcast })` | `publish_message` |
| `await messaging.read({ topic, broadcast })` | `read_topic` |
| `await messaging.work()`, `messaging.<action>_work(work, ...)` | `work_assignment` |
| `await messaging.commission(target, text, { key, deadline, wait })`, `messaging.<action>_commission(commission, ...)` | `commission` |

A module call runs its tool exactly as a direct call did. The tool keeps its permission rules, its [tool group](/docs/system-prompts/#tool-groups), plan mode and read-only checks, change records, [usage](/docs/context/#inspect-the-active-window) under its own name, and its card. `host.environment()` describes the machine the session's commands run on. The snippet receives an object: the saved `path` of an image, the host's facts and commands, or the peer tools' answers.

A direct call of one of these tools, on its own or inside `batch`, fails with the module call to use instead.

### Image generation

`image.generate()` draws with the image model picked on the Images page of `/model`. With no pick and no [`[images] model`](/docs/configuration/#images), it uses the first backend you are signed in to. [Image endpoints](/docs/providers/#image-endpoints) lists the backends, how each signs in, and their prices.

Each call saves one PNG and never overwrites a local file, so read the returned `path`. The object also holds `model`, the `<backend>/<model>` that drew the image, and `cost` in US dollars. `cost` is `null` when a subscription paid or the price is unknown. The card header shows both, and the cost counts toward [`/usage`](/docs/token-economy/#lifetime-spend) under the `image` purpose and toward run budgets. `help("image.generate")` lists the size rules, the quality levels, and how to pass reference images.

### Typst

The `typst` calls work on Typst 0.15.1 documents in the project. `typst.check(path)` compiles a document, makes no PDF or images, and writes nothing. `typst.compile(path)` writes a PDF beside the main file, and `{ format: "png" }` or `"svg"` writes one file per page. `typst.preview(path, { pages })` renders up to 8 pages as images that the model sees after the `code` result, so it can check the layout. Every call returns the document's `errors` and `warnings`, each with its file, line, and column. `typst.templates()` lists the built-in, user, and project [templates](/docs/documents/#templates), and `typst.new(path, { template })` starts a document from one, never over a file.

Each call compiles the whole document in a separate process that gets 60 seconds and 2 GiB of memory. A document reads files only inside the project directory. New Computer Modern, Libertinus Serif, and DejaVu Sans Mono are built in. Fonts installed on the system or for the user, and fonts in the project's `fonts/` folder, work too. Every call asks as a file read of the main file does, and `compile` also as a file write for its output. Importing a Typst Universe package that is not in Caudra's cache asks permission to download it from packages.typst.org. In read-only or plan mode nothing is downloaded. The [typst skill](/docs/skills/#typst) teaches the model the syntax and has templates for common documents. [Documents](/docs/documents/) covers templates, packages, and the web preview.

### PDF

The `pdf` calls read PDF files in the project. `pdf.info(path)` returns the page count, metadata, bookmarks, and each page's size, fonts, and a `scanned` hint. `pdf.text(path, { pages, positions, blocks })` returns each page's text in drawing order. `positions` adds the box of each text run, the glyphs that follow each other on one baseline, and a line can hold several runs. `blocks` adds paragraphs and headings with their font, size, bold, and italic. `pdf.render(path, { pages, ppi })` draws up to 8 pages as images that the model sees after the `code` result, and writes nothing. `pdf.images(path, { page, out })` writes a page's images into the folder `out`, never over a file. `pdf.diff(a, b, { pages })` pairs the pages of two PDFs by their text and returns each changed pair's word changes, the boxes of the areas that differ, and the share of the area that changed. Positions are in points from the page's top left corner.

Each call reads its PDFs in a separate process that gets 60 seconds and 2 GiB of memory, and asks as a file read of each PDF does. `pdf.images` also asks as a file write of each image, and is refused in plan mode. Page images count toward the 20 images a `code` run shows. A PDF that needs a password cannot be read. `help("pdf")` lists what each call returns, and [Documents](/docs/documents/#read-and-compare-pdfs) shows what to ask for.

### Docs

The `docs` calls read Word (`.docx`, `.doc`), PowerPoint (`.pptx`, `.ppt`) and Excel (`.xlsx`, `.xls`) files in the project. `docs.read(path, { format })` returns `{ text, format, cut }`, the document as `"markdown"` or `"text"`, up to 2 MiB. In a `.docx` file, tracked changes and comments show in [CriticMarkup](/docs/documents/#tracked-changes-and-comments). `docs.info(path)` returns the format, the page, slide or sheet count, the title, author and dates, and for a `.docx` file the number of comments, insertions, deletions and formatting changes. `docs.convert(path, { to, out })` writes the document as `"markdown"` or `"pdf"`, beside it unless `out` names another path in the project, and never over a file.

Each call reads the document in a separate process that gets 60 seconds and 2 GiB of memory, and asks as a file read of the document does. `docs.convert` also asks as a file write, and is refused in plan mode. The format comes from the file's contents, so a misnamed file still reads. A document that needs a password cannot be read. `help("docs")` lists what each call returns.

### Graphs

The `graph` calls build and read graph documents, `.cgraph` files of objects, the links between them, and the claims, sources, and notes behind them. They are experimental. Turn them on with `graphs = true` under [`[experimental]`](/docs/configuration/#experimental-features) in the global `caudra.toml`. While the experiment is off, each call throws an `Error` with the code `unavailable`.

A graph is a text file with one JSON record per line, sorted by id, so git shows a change to one record as a change to its line. It lives in the project at any path ending in `.cgraph`, or in the project's private folder in Caudra's state directory as `private:<name>.cgraph`, which never reaches the repository. A file holds at most 20 MB.

- `graph.create(path, { preset })` starts a graph from a preset's schema: `blank`, `research` for web research, or `software` for dependencies. `graph.open(path)` returns the handle that the other calls take.
- `schema`, `get`, `find`, `neighbors`, `paths`, `evidence`, `claims`, and `facts` read the graph. Each page holds at most 200 items and returns the `total` and whether it was `truncated`. `query` runs one read-only GQL statement.
- A `view` with `valid_at` reads the facts that held at that time, and one with `known_at` reads what the file had recorded by then. `include_proposed` adds proposed records.
- `patch` writes records. It names the version it was made against, so a patch against a file that changed since writes nothing. The engine validates the result first and refuses a patch that breaks the schema, saying what to fix.
- `propose` writes objects, links, and claims as `proposed`, which keeps them out of reads until `review` accepts them. `queue` lists what waits. `resolve` names an object only when exactly one object has the label as its label, alias, or identifier.
- `validate` lists the file's problems, and `diff` compares two versions record by record.

When the session has a [decision endpoint](/docs/providers/#decision-endpoints), `propose` asks it about each new entry, such as whether a quote supports its claim, and keeps the answer as a suggestion beside the entry. A suggestion never accepts or rejects anything.

Reads ask as a file read does, and `create`, `patch`, `propose`, and `review` ask as a file write does and are refused in plan mode. A graph opens in a separate process that gets at most 60 seconds to load and memory sized to the file, up to 1 GiB. Open graphs share 2 GiB, and a graph unused for 10 minutes closes. Each call's card names the file, counts what it holds, and lists what a write changed. The web UI opens a project's graph in a [graph tab](/docs/serve/#graph-documents-experimental). `help("graph")` lists the record shapes and what each call returns.

## pstack scripts

With the [pstack skill](/docs/skills/#pstack) on, its scripts are available as calls in the `pstack` module. Upstream wrote them for Bun and Bash. Caudra includes Rust ports that run without either. Each call takes the same arguments as the upstream command line, as strings, and returns `{ code, stdout, stderr }`. A nonzero `code` is the script's own result, such as a plan that fails its checks, and the snippet decides what to do with it.

```ts
const checked = await pstack.check_plan("plans/feature.md");
return checked.code === 0 ? "plan passes" : checked.stdout;
```

| Call | Upstream script | Does |
|---|---|---|
| `pstack.log(logfile, phase, decision, why, evidence, result)` | `log.sh` | Appends one tab-separated row to a work log, writing the header first |
| `pstack.check_plan(plan_md)` | `check-plan.mjs` | Checks a plan's structure and its verification boxes. `pstack.check_plan("--plan")` checks the [session plan](/docs/permissions/#plan-mode) instead, the one the `plan` tool writes |
| `pstack.worktree_audit("-b", "origin/main", repo)` | `worktree-audit.sh` | Fetches the base branch, best effort, then lists every worktree with its branch state. `LAST_CHAT` names the newest Caudra session that worked there |
| `pstack.watch_pr("--pr", "123", "--status-only")` | `watch-pr` | Reports a pull request's checks and reviews through the GitHub CLI, `gh`. Without `--status-only` it polls until a verdict, so give the run a `timeoutSec` that covers the wait |
| `pstack.orch("--store", dir, ...)` | `orch.ts` | Reads and writes the orchestrate store in the same file format. Every call names its store |
| `pstack.statechart("from-spec", "Pay.tla")` | `statechart.mjs` | Checks a TLA+ spec with tla-checker in process and draws what the user sees as Mermaid charts, one per bug it finds, into a `Pay-statechart` folder beside the spec. `from-chart` turns an agreed chart into a TLA+ skeleton and checks it, and `compare` diffs two charts. The spec's mapping is a JavaScript module, `Pay.map.mjs`, that runs in a sandbox and cannot import other modules. Charts are `.mmd` only, with no `--png` |

`pstack.watch_pr("--help")`, `pstack.orch("--help")`, and `pstack.statechart("--help")` list every option. A long-running call shows its latest line on the card. A run that reaches its `timeoutSec` stops its calls too, so a `watch_pr` still polling ends with it. To watch a pull request without holding the turn, ask the agent to arm a [hook](/docs/hooks/) with a `schedule` event that checks it.

The scripts run on this machine.

The commands a script runs, such as `git` and `gh`, get the same environment as [shell commands](/docs/cli/#shell-host-configuration): a fixed set of variables plus what `/env` or `[agent.shell_env]` forwards, with Git's and the GitHub CLI's prompts turned off and the [proxy](/docs/cli/#network-proxies) Caudra's own requests use. `GH_TOKEN`, `GITHUB_TOKEN`, and the variables a keyring needs, such as `DBUS_SESSION_BUS_ADDRESS`, are not among them, so when `gh` keeps its login in a keyring or a token variable, forward those with `/env` or `[agent.shell_env] pass`. A call whose `gh` could not sign in says so at the end of its `stderr`. A login `gh auth login` saved to its config file works as it is. `ORCH_STORE` and `ORCH_REPO` are read from Caudra's own environment, never from the project's `.env`.

## Permissions

Starting a run needs no permission prompt. The `code` tool is allowed by default because a snippet on its own cannot access anything outside the runtime. Caudra reviews each call the snippet makes:

| Call | Review |
|---|---|
| An MCP tool | By its `server.tool` name, under the [MCP rules](/docs/permissions/#mcp-tool-calls) |
| `read_resource()` | Asks, scoped to the server and URI. `resources()` never asks |
| `history` in the current project | Allowed |
| `history` in another project, or `scope: "all"` | Asks, as [Privacy and permissions](#privacy-and-permissions) describes |
| `decisions.decide()`, `decisions.rerank()` | Allowed |
| `image`, `render`, `sheet`, `drawing`, `typst`, `host`, `browser` | Under the rules of the tool the call runs, such as `image_generate`. The prompt shows the call as the snippet made it |
| `pstack.log()`, an `orch` command that changes the store, `statechart`'s `from-spec` and `from-chart` | Asks, scoped to `pstack:<script>`, naming the log file, store directory, or the input's folder and the output folder, so file rules and protected paths apply. Plan mode refuses them, because they write files |
| `pstack.check_plan()`, `pstack.worktree_audit()`, `pstack.watch_pr()`, `statechart`'s help and `compare`, `orch`'s help and read-only commands such as `unit list`, `gate list`, and `frontier show` | Asks, scoped to `pstack:<script>`, naming the file or store a call reads. Plan mode allows them. `worktree_audit` still fetches the base branch |
| `integrations.request()`, `integrations.issue()`, `integrations.search()` | Asks, scoped to `integration:<service>:<label>`, as [Agent access](/docs/integrations/#agent-access) describes. Plan mode allows reads only. `integrations.list()` never asks |
| An app's tool, or `apps.call()` | Asks, scoped to `app:<app>.<tool>`, as [app permissions](/docs/apps/#permissions) describe |
| `apps.try()`, `apps.publish()`, `apps.rollback()` | Asks, scoped to `apps.try:<app>.<tool>`, `apps.publish:<app>`, or `apps.rollback:<app>`. The publish prompt shows the capability changes |
| `apps.list()`, `apps.checkout()`, `apps.validate()`, `apps.test()`, `apps.logs()` | Allowed. A draft outside the project's read roots is refused |
| `help()`, `mcp.search()`, `mcp.servers()` | Allowed |

A deny rule for `code` itself blocks every run. `code` cannot be disabled with `disabled_tools` or a profile, because the modules live in it. Turn off a module's [tool group](/docs/system-prompts/#tool-groups) instead.
