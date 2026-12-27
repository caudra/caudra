---
title: "Token Economy"
description: "Where tokens go in an agent loop and how Caudra reduces their cost."
---

Each request sends the conversation again, including earlier tool results, until the session ends or compaction drops them. If `cat` reads 2,000 lines on turn 2 of 40, you pay for those lines 38 more times. Prompt caching makes repeat reads cheaper, but cache reads still cost money, and excess context reduces model accuracy.

Caudra limits what each turn adds, reduces the number of requests, and [compacts long conversations](/docs/context/#when-the-window-fills).

## Smaller results

Caudra filters [shell output](/docs/tools/#shell) for the model by default, without changing the command you review or the captured output. The TUI shows raw output while the command runs. Afterward you can switch between raw and filtered views.

To turn off filtering, set `agent.shell_output_filter = false` or use `--no-rtk`. Capture and retention limits still apply. The built-in rules draw on [RTK](https://github.com/rtk-ai/rtk), which Workcell credits in its notice file. You need no separate installation.

| Shell output | What the model sees |
| --- | --- |
| Filtered result | A smaller result with a `[filtered: …]` line naming the filters that changed it. If the notice would cancel the savings, the model gets the full capture. |
| Success summary | Only for exit code 0 |
| Failed command at a filter's line limit | First and last lines, including any error at the end |
| Progress bar redrawn with carriage returns | One row and a redraw count, even with filtering off |
| Progress printed one frame per line, as in CI logs | Collapsed progress with `[filtered: progress]` when filtering is on |

### Read less code

The agent can locate the relevant lines without a round of searches and whole-file reads. The [code intelligence tools](/docs/tools/#code-intelligence) need no configuration or index maintenance.

| Tool | What it returns |
| --- | --- |
| `file_index` | Imports, types, signatures, and line numbers. For a directory, it lists instruction files like other entries without reading their contents. |
| `file_read` | The ranges the agent selects after indexing. For example, 60 lines of signatures and `offset=812 limit=40` replace a 1,400-line read of `main.rs`. |
| `source_code_context` | Code relevant to a task |
| `source_code_refs` | Callers of a symbol and their line numbers. With `depth`, it also shows what a change could reach and which tests cover it. |

### Subagents and code modules

A `task` subagent searches, reads files, and tries alternatives in its own context. The parent gets the final summary and any [child reports](/docs/sessions/background-tasks/#child-reports). For example, the subagent can return `JWT middleware, auth.rs:120` and leave 20,000 tokens of searches and reads out of the main conversation.

The task keeps its transcript for continuation with `task_id`. System prompt profiles can assign a cheaper or stronger model to subagents.

The [`code`](/docs/code/) tool keeps definitions out of repeated requests:

- In [MCP code mode](/docs/mcp/#code-mode), even a server with 100 tools adds no tool definitions. The model sees a short server list, searches for tools, and calls them in JavaScript. Only results the snippet prints or returns enter context. Connecting a server or changing its tools preserves the cached prefix.
- Image generation, host information, and hooks each take one line in the `code` description. The model loads [module references](/docs/code/#modules) with `help()` as needed, without changing the session's cached tool list.

### Retrieve a long result

`agent.max_output_bytes` and `agent.max_output_lines` limit local, Lua, and MCP results, including nested calls and individual calls in a batch. `output_limits` overrides the defaults for one result.

Caudra [retains](/docs/sessions/#managed-tool-outputs) successful text results larger than 8 KiB, so they remain available after [pruning](/docs/context/#provider-request-projection). Above a result's limits, the model gets the beginning, the end, and an output ID.

Use the ID as `output_id` in [`tool_output`](/docs/tools/#tool_output) in the same session. If more results remain, the tool shows the exact next call.

| Task | Arguments |
| --- | --- |
| Search | Set `pattern` to a regular expression. `offset` sets the first line to search and `limit` caps matches. `context_before` and `context_after` include nearby lines. |
| Read a range | Omit `pattern`. `offset` starts at line 1 and `limit` caps lines. |

If you press `Esc` or a call reaches its deadline, the model gets output so far marked as partial. The next turn can use `shell` lines or a `task` subagent's partial transcript without repeating the call.

## Fewer round-trips

`batch` runs independent calls in one turn and returns a result for each. The model can also use `code` to process data in one request.

| Setting | Default | Effect |
| --- | --- | --- |
| `agent.eager_tool_dispatch` | `true` | Tools and individual batch calls start as soon as their JSON arguments are complete, subject to permissions, mode restrictions, and file locks. |
| `agent.eager_batch_dispatch` | Legacy fallback | Applies only when `agent.eager_tool_dispatch` is absent. |
| `agent.tool_json_repair` | `true` | Repairs JSON syntax independently of when tools start. |

The transcript shows commands, file contents, `code` snippets, plans, memory notes, image prompts, and subagent briefs as the model writes them. A `file_edit` shows the path and growing size until it runs. A patch lists affected files.

With eager execution:

- Changes can take effect before the response ends. Later arguments cannot undo them or put running or completed calls back in the queue.
- If the stream fails after Caudra accepts calls, it reports their outcomes to the model without replaying them. Explicit cancellation stops running work.

### Tool JSON repair

Caudra repairs syntax without changing argument values or rerunning valid calls in the batch. If a repair needs confirmation, the calling model receives only the affected tool definition, malformed arguments, and parser error. It gets no conversation history or tools to run.

| Limit | Value |
| --- | --- |
| Complete argument text | Up to 64 KiB. Caudra refuses truncated values and unclear boundaries between batch calls. |
| Model repair | One request per confirmation, up to 20 seconds and 4,096 output tokens |
| Repair requests | Up to 2 at once and 8 per response |

The result shows repaired arguments for the original call without changing the assistant message. Failed repairs return errors. Schema errors and execution failures such as shell timeouts go to the main model as ordinary tool errors.

Model repair costs appear under `tool_json_repair`. Repair leaves the main prompt prefix and tools unchanged. The provider determines cache hits.

### Calculate with code

`code` runs JavaScript and TypeScript without direct access to the host file system or network. A snippet can reshape JSON, process text, or return one total without asking the model to inspect every value:

```js
const rows = JSON.parse(source)
return rows.reduce((sum, row) => sum + row.cost, 0)
```

`store()` saves a large result for repeated queries in later runs. The tool can also [search past conversations](/docs/code/#search-past-conversations) for a decision in one call.

## Watching it work

`/usage` shows session tokens and costs. In [Headless Mode](/docs/headless/), `--output-format json` reports `total_cost_usd` per run.

Tool cards estimate the tokens the model reads. File indexes, `code` runs, subagent answers, source-code lookups, web pages, and MCP results show estimates alongside results, as do these cards:

| Card | Example |
| --- | --- |
| File read or skill | `209 lines · ~2.1k tokens` |
| Command | `exit 0 · ~840 tokens` |
| Search | `12 matches in 3 files · ~610 tokens` |

- An instruction file such as `AGENTS.md` added by a read gets its own row and count.
- For `code`, use the card total. Only what the snippet prints or returns reaches the model, regardless of the counts on individual calls.
- Counts are exact only for OpenAI models. For other models, Caudra adjusts its estimates to what the provider bills, and uses the same estimates on cards, in [`/context`](/docs/context/), and in [tool activity](#what-the-tools-cost).
- A card keeps the count it showed when its result arrived. A reopened session counts with what Caudra knows now.

Caudra prices each turn when it happens and stores that cost with the session, so a later price change leaves recorded costs alone. For example, DeepSeek doubles rates during peak UTC hours. Some models charge more per token above a prompt size threshold. Cached tokens count toward that threshold on each request, so later turns can cost more per token.

## Cache hit rate

The `hit` column in `/usage` shows the share of prompt tokens the provider read from cache at a lower price. Every scope shows rates by model and, with two or more providers, by provider. `caudra storage usage` shows `Hit`, or `cache_hit_rate` with `--json`.

The rate is `cache_read / (input + cache_creation + cache_read)`. Cache writes count as misses. Output tokens cannot be cached and do not count.

| Reading | Meaning |
| --- | --- |
| `92%` | 8% of prompt tokens missed the cache. |
| `0%` | No reported hits. Providers that omit cache counters show only misses. |
| `—` | The provider reported no prompt tokens for the row. |

A hit requires an identical start to the request. Between [rebuilds](/docs/configuration/#when-caudra-rebuilds), Caudra keeps tool definitions and the system prompt fixed. Configuration changes, [instruction edits](/docs/context/#instruction-files), and [memory updates](/docs/memory/#when-the-view-changes) from other sessions arrive as reminders.

Each provider account has its own cache. With [multiple accounts](/docs/accounts/), `Auto` prefers to switch when the cache is cold, such as after compaction. With a warm cache it switches only when quota is nearly spent or the provider refuses the request. The transcript shows how many cached tokens Caudra must resend.

### Cache reuse across conversations

A new session or subagent can share the project's tools and system prompt even when its first user message differs. Whether the provider reuses that prefix depends on the model and sign-in.

| Provider or endpoint | Cache behavior |
| --- | --- |
| OpenAI API, GPT-5.6 and later | An explicit breakpoint lets later conversations in the project reuse the prefix. Cache writes cost more than plain input and count as cache creation in `/usage`. |
| ChatGPT sign-in, GPT-6.2 and GPT-6.3 | Caudra puts the system prompt in the first developer message so later requests can reuse it. Top-level `instructions` would count as uncached input on every request. |
| Earlier OpenAI models or other ChatGPT models | Implicit caching through the last message. A different first turn can miss the shared prefix. |
| Custom Responses endpoint | Set `supports_cache_breakpoints = true` for the model in `providers.toml` only if the server documents support. Strict endpoints reject unknown fields. |

For supported models on the metered OpenAI API, [provider debug logging](/docs/logging/#level) requests a cache comparison with the previous completed response. Look for `OpenAI prompt cache diagnostics` in the log. A `cache_hit` can still include uncached input. Use `/usage` for the share of tokens that received the cached rate. Caudra skips comparisons with ChatGPT sign-in because the endpoint returned `unavailable`.

## Cache warming

Anthropic prompt cache entries expire 5 minutes after the last read or write. A long wait can force the next request to rewrite the whole prompt at more than the cost of a dozen reads. Warming refreshes the entry for another 5 minutes at the cache-read price, with no generated output or transcript entry.

Warming spends quota, so only the global `caudra.toml` accepts the setting. To disable it:

```toml
[agent]
cache_warming = "off"
```

| Mode | When Caudra warms the cache |
| --- | --- |
| `running` (default) | While a run waits on a tool, a subagent, a question, or a permission prompt, up to 30 minutes after the last regular request |
| `idle` | Also for up to 30 minutes after a run ends |
| `off` | Never |

The TUI applies changes on save. Turning warming off stops it immediately. Running subagents keep their mode and warm their own conversations only until they finish, even in `idle`. Headless runs and ACP read the setting at startup.

Warming requires all of the following:

- A direct Anthropic API request. Bedrock, Vertex, other gateways, and custom base URLs do not qualify.
- No fixed thinking budget, structured output, or forced tool choice.
- At least 4,096 prompt tokens and at least $0.05 saved by avoiding one write after paying for one refresh.
- The original provider account, without a login refresh, with at least 10% quota remaining.

Warming stops under these conditions:

- A new regular request cancels the pending refresh. Compaction, titles, goal checks, and other side requests never start one.
- Changing model, thinking level, or effort stops warming. So do compaction, revert, rewind, `/clear`, a fork, switching sessions, and exiting Caudra.
- Refreshes between regular requests cannot cost more than the write they protect.
- A refusal or a refresh that rewrites an expired entry stops warming for the session.

Refreshes appear in `/usage` under the `cache_warm` purpose and count toward session, goal, and autopilot budgets like any other request. The `Cache warming` block shows refresh counts, costs, savings, and the hit rate after refreshes for the session, project, and lifetime.

- Savings count only if the next request reads the cache more than 30 seconds after the original expiry.
- With warming off, `estimated if enabled` shows potential savings without sending requests. Estimates exclude models with too little cache history.

## Spend on a subscription

For a flat monthly Claude, ChatGPT, or Copilot subscription, `≈` shows what the covered turns would cost at published API rates. Anthropic's terms limit Pro and Max subscriptions to official clients. See [Claude subscription sign-in](/docs/providers/#anthropic).

A subscription session can also incur API charges, for example when the [decision engine](/docs/permissions/auto-mode/#decision-engine-advice) uses an API key. Caudra keeps the amounts separate.

| Where | What you see |
| --- | --- |
| Status bar | Billed spend first, then subscription value, as in `$0.01 ≈$9.05`. As space shrinks, the bar keeps the larger figure, then hides spend. |
| Hover over spend | Both amounts for the chat and the whole session |
| Click spend | `/usage` opens. Session, project, and lifetime totals show one figure on the headline or both aligned by decimal point, with subscription value below billed spend and its legend alongside. |

Older turns recorded before Caudra separated the amounts count as billed spend and can overstate what you paid.

## Lifetime spend

`/usage` keeps spending history even after [retention](/docs/sessions/#retention), trimming, or deleting a session removes its data. The web UI's [Usage](/docs/serve/usage/#usage) page adds charts and filters for the server and each managed node.

| Control in `/usage` | Action |
| --- | --- |
| `g` | Cycle from session to project to lifetime and back. |
| `Ctrl+R reload` | Reload spend and provider limits. |
| `e` | Expand or collapse all lists. |
| `... and N more` or `show less` | Expand or collapse one list. |
| Click a key on the top border | Run the same action as the key. |
| Hover over a column, figure, heading, or note | See what it means. |

Project and lifetime views show totals and spend by provider, provider account, model, purpose, and month. Lists with more than 9 entries show 8 by default, highest spend first for providers, models, projects, and worktrees, newest first for months. Purposes always appear in full.

### Project totals

For `/usage`, a project includes the repository's main checkout, linked [worktrees](/docs/worktrees/), and subdirectories. A directory outside git counts separately.

- With multiple checkouts, the project view lists spend per worktree and labels the main one `main checkout`. Lifetime lists each project's costliest worktrees beneath it.
- For older turns without a recorded project, Caudra uses git and known worktrees. A worktree deleted before Caudra or git recorded it counts separately.
- [Bulk session moves](/docs/sessions/#moving-sessions-to-another-directory) include historical project usage by default. You can opt out. Moving one session preserves its counters and leaves project totals unchanged.

### Provider accounts and endpoints

In `/usage`, spend on decision, image, and embedding endpoints counts under one provider. The endpoint's [`usage_provider`](/docs/providers/#decision-endpoints) decides first, then its preset, then a provider in `providers.toml` at the same host and port.

```mermaid
flowchart TD
  A{usage_provider} -->|Known| B[Named provider]
  A -->|Unknown| C[Model endpoints]
  A -->|Unset| D{Preset provider?}
  D -->|Yes| E[Preset provider]
  D -->|No| F{Host and port match?}
  F -->|Yes| G[Matching provider]
  F -->|No| C
```

An endpoint appears with its kind, as in `› ninfer (decision model)`, indented beneath the provider whose total includes it, or under `Model endpoints` when it counts under none. Its models read as `ninfer (decision model) · decision-1`.

Each provider's turns from before [provider account](/docs/accounts/) tracking appear under `no account recorded`. [`caudra usage merge`](/docs/cli/subcommands/#caudra-usage) can move that spend to one of the provider's accounts.

### Spend by purpose

`caudra storage usage` groups all-time spend by model by default. Group by purpose to distinguish conversation turns from other work on the same model, such as titles or goal checks.

```bash
caudra storage usage
caudra storage usage --group-by project
caudra storage usage --group-by purpose
caudra storage usage --group-by month --json
caudra storage usage --since 30d
caudra storage usage --prune-older-than 1y
```

| Purpose | What it covers |
| --- | --- |
| `chat` | Conversation turns, including subagents |
| `goal` | [Completion goal](/docs/commands/#completion-goals) evaluations |
| `compaction` | Summaries when a session fills its window |
| `title` | Session titles |
| `btw` | `/btw` questions alongside the conversation |
| `extract` | `/extract` lists and requirements in compaction summaries |
| `change_request` | Pull and merge request titles and descriptions that `caudra serve` generates |
| `memory` | Background [project memory summaries](/docs/memory/#summaries-and-spend) |
| `autopilot` | [Autopilot](/docs/autopilot/) decisions about prompts, questions, plans, and stalls |
| `decision` | [Decision engine](/docs/providers/#decision-endpoints) calls for Auto mode, advice, screening, reranking, `decide()`, and `rerank()` |
| `embedding` | [`embeddings`](/docs/code/#embeddings) calls in `code` |
| `image` | Image generation |
| `learning` | [Learning](/docs/learning/) runs |
| `browser` | Browser model calls to compose text for fields |
| `computer` | Browser model calls to compose text a [computer run](/docs/computers/#runs) types |
| `app` | `ctx.decisions`, `ctx.models`, and `ctx.embeddings` calls from [apps](/docs/apps/) |
| `structured` | [Structured answers](/docs/headless/structured/) from `--bare`, `caudra batch`, and `models.structured` |
| `tool_json_repair` | Model repairs of malformed tool arguments |
| `cache_warm` | [Cache warming](#cache-warming) on the model whose cache the request refreshes |

These rules affect totals:

- `--ephemeral` runs leave no session but still contribute labelled spend.
- Models without published prices contribute tokens and no cost. Caudra reports the number of unpriced turns, so the total is a lower bound.
- Decision calls count toward session cost, goal spend, and Autopilot's `max_cost`. A provider bills a decision call even when it timed out or was cancelled, so Caudra waits up to 30 seconds for the reply and records its cost.
- `--prune-older-than` removes older spend and tool activity together.

## What the tools cost

`/tools` shows how much context each tool used, where `/usage` shows what each model cost. It opens on the inventory. Press `g` or click `g` on the top border to cycle through recorded activity and back to the inventory.

| Scope | Calls included |
| --- | --- |
| Session | The open transcript |
| Project | Every session in the repository and its worktrees |
| Global | Every recorded call |

Each view shows totals, then tools ordered by call count. Scroll sideways to see all columns.

| Column | Meaning |
| --- | --- |
| `Calls` | Times the tool ran |
| `Err` | Share of calls that failed |
| `Share` | Tool's share of all calls in this scope |
| `Tokens` | Estimated tokens the model received after [result limits](#smaller-results) |
| `Tok%` | Tool's share of result tokens |
| `Time` | Elapsed time in the tool |
| `Time%` | Tool's share of tool time |
| `Avg` | Mean call duration |
| `p50` | Median duration, less sensitive than the mean to a few slow calls |
| `p95` | Duration within which 95 in 100 calls finished |

A tool with a small `Share` and a large `Tok%` is the one to configure differently.

- Each MCP call inside [`code`](/docs/mcp/#code-mode) appears as `server.tool` with its calls, errors, and time. Only `code` counts the returned tokens.
- `~` marks [token estimates](#watching-it-work). Older rows keep their original counts. Percentiles are approximate upper bounds within about 12% of the actual duration.
- `Failures` breaks down `Err` by `cancelled`, `timed out`, `denied`, `not found`, `bad input`, and `failed` for other errors. A command that fails on its own counts as `failed` regardless of its output.
- Deleting a session removes its counters. Project and global activity remain until you trim them with `caudra storage usage --prune-older-than`. Calls before activity recording began are absent, not zero.
