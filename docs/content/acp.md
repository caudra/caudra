---
title: "ACP (Agent Client Protocol)"
description: "Drive Caudra from an editor or desktop app over the Agent Client Protocol."
---

`caudra acp` starts an [ACP](https://agentclientprotocol.com/) server over stdio. Any ACP editor or desktop app can use Caudra as its coding agent.

## Zed setup

Add Caudra as a custom agent in [Zed](https://zed.dev/)'s `settings.json`:

```json
{
  "agent_servers": {
    "Caudra": {
      "default_config_options": {
        "model": "deepseek/deepseek-v4-flash"
      },
      "type": "custom",
      "command": "caudra",
      "args": ["acp"],
      "env": {}
    }
  }
}
```

`model` takes the same `provider/model-id` as `caudra --model`.

## Launch flags

`caudra acp` uses your usual [provider configuration](/docs/providers/) and permissions.

| Example | Effect |
| --- | --- |
| `caudra acp -m anthropic/claude-sonnet-4-6` | `-m` or `--model` sets the starting model for new sessions. |
| `caudra --yolo acp` | Start with full access. |
| `caudra --auto acp` | Start in auto [permission mode](#config-options). |
| `caudra acp --login` | Run `caudra auth login` and exit without serving. |

Put flags before `acp` unless [the subcommand](/docs/cli/subcommands/#caudra-acp) accepts them after it. `--auto` and `--yolo` work on either side. ACP refuses `--autopilot`.

## Authentication

ACP shares [provider accounts](/docs/accounts/) with the TUI, so a client can sign in and retry a failed session request without restarting Caudra.

```mermaid
sequenceDiagram
  Client->>Caudra: initialize
  Caudra-->>Client: caudra-login and model catalog
  Client->>Caudra: session/new
  Caudra-->>Client: auth_required
  Client->>Terminal: caudra acp --login
  Terminal-->>Client: Sign-in complete
  Client->>Caudra: authenticate with caudra-login
  Caudra-->>Client: Success
  Client->>Caudra: Retry session/new
```

`initialize` offers one method, `caudra-login`.

| Client capability | How to run the method |
| --- | --- |
| `clientCapabilities.auth.terminal: true` | `type: "terminal"` supplies `args: ["--login"]`. Append them to the editor's `caudra acp` command to open the provider picker. |
| Otherwise, including Zed | The plain method supplies `_meta["terminal-auth"]` with `command` (the running binary's path), `args: ["auth", "login"]`, and `label`. |

- Even without a signed-in provider, `-m`, or `default_model`, ACP starts so the editor can offer sign-in. A custom provider with credentials counts as signed in, and new sessions open on one of its models. See [Default model](/docs/quick-start/#default-model-optional).
- `session/new`, `session/load`, `session/resume`, and `session/fork` check the model's provider before starting. Keyless providers such as Ollama always pass.
- A missing provider account or credentials rejected mid-turn fail the request with `auth_required` (`-32000`). `message` and `data.details` name the `caudra auth login` command to run. For a sign-in rejected mid-turn, `data` also names the [refused account](#errors).
- After sign-in exits, send `authenticate` with `methodId: "caudra-login"`. Caudra rereads provider accounts, resolves the default model as at startup, and adds newly available models. Retry the session request after `{}`. Missing default model credentials return `auth_required` with details. Other method IDs return `invalid_params`.
- For sign-out, run `caudra auth logout` in a terminal. ACP has no `logout` method.

## What works

An ACP client can control a session and display work as it runs.

| Client feature | Reference |
| --- | --- |
| Saved chats, MCP servers, and shared sessions | [Sessions](#sessions) |
| Model, effort, mode, and permission pickers | [Config options](#config-options) and [Model catalog](#model-catalog) |
| Compaction, `/cd`, skills, MCP prompts, and custom commands | [Slash commands](#slash-commands) |
| Attachments and live control | [Prompts, cancellation, and steering](#prompts-cancellation-and-steering) |
| Edit pending prompts or rerun earlier work (experimental) | [Prompt queue](/docs/acp/prompts/#prompt-queue-experimental) and [Rewind, retry, and fork](/docs/acp/sessions/#rewind-retry-and-fork-experimental) |
| Streaming replies, tools, usage, and spend | [Turn updates](#turn-updates) and [Structured output](#structured-output-experimental) (experimental) |
| Tool approval and user input | [Permissions and questions](#permissions-and-questions) |
| Child transcripts, guidance, and shell jobs | [Subagents and background tasks](#subagents-and-background-tasks) |
| Hooks and autopilot (experimental) | [Native session controls](/docs/acp/session-controls/#native-session-controls-experimental) |

## Sessions

One `caudra acp` process serves all the editor's sessions under their Caudra session IDs. Clients can list, load, resume, rename, follow, observe, rewind, fork, close, and delete [ACP sessions](/docs/acp/sessions/). Sessions accept MCP servers from `mcp.toml` and stdio or HTTP servers from the editor.

[ACP session controls](/docs/acp/session-controls/) let clients share a session a native Caudra process owns (experimental).

### Worktree removal

While `caudra serve` or the TUI's `/worktree` moves an open session, new prompts, goals, autopilot, and side questions fail with `invalid_request` and `The worktree this session works in is being removed`.

- Retry once the move finishes or Caudra refuses removal.
- Before removal, `caudra serve` closes idle sessions as `session/close` does. Each attached connection first gets `_caudra/session/closed` with `sessionId` and `worktree` (the path being removed).
- To continue after removal, find the new directory with [`GET /api/sessions/<id>`](/docs/serve/api/) and load the session again.

## Config options

Every session offers these config options, always in this order. Editors such as Zed and Orca build their pickers from them.

| ID | Category | Values |
| --- | --- | --- |
| `model` | `model` | `provider/model-id` values grouped by provider. All configured providers appear. |
| `effort` | `thought_level` | The TUI's thinking levels for reasoning models only. `off` comes first if the model can stop reasoning. |
| `mode` | `mode` | `build` or `plan`, as in `session/set_mode`. |
| `permissions` | None | `ask`, `auto`, or `yolo`. The starting value comes from `--auto`, `--yolo`, configuration, or the saved session. |
| `fast` | `model_config` | Boolean, only when the model sells fast mode and the client supports boolean options. |

`session/set_config_option` returns the full list. An unknown ID or unavailable value returns `invalid_params` naming it.

| Change | What the client sees |
| --- | --- |
| Editor selection, model discovery, or agent switch to another provider on low quota | `config_option_update` when the list differs. Providers such as OpenRouter fill in their published models one provider at a time after opening. |
| Mode change | `current_mode_update` and the selected mode's remembered model in `model`. The session keeps its model if a Plan job binding selects the plan model or policy excludes the remembered one. |
| Model selection | Caudra remembers the model for this mode across the TUI and later sessions. Switching models restores the new model's remembered effort. Without one, Caudra keeps the requested level and sends the nearest supported level. `effort` shows the level in force. |
| Effort selection | The change applies on the next model request, even mid-prompt. New sessions use the last choice per model across editors and the TUI unless `always_thinking` sets one. |
| Load, resume, or fork | Restores saved effort and fast mode. |

### Pending Plan mode

In a session no TUI tab owns, a switch to `plan` waits for running tasks, shell jobs, and their reports to finish, and the session stays in its earlier mode until then. A Plan prompt sent with `stop` stops that work first.

Clients that set [`caudra/planChoice`](/docs/acp/prompts/#prompt-queue-experimental) can distinguish the selected mode from the active one:

- While the switch waits, `current_mode_update` carries `_meta.caudra.inForce`, for example `build`. The `modes` in `session/load` and `session/resume` include the same field, even after reopening.
- The next update without that field means `currentModeId` is in force.

## Model catalog

Before opening a session, read `_meta.caudra.models` and `_meta.caudra.defaultModel` from `initialize`. The default is the `provider/model-id` for new sessions.

| Model field | Value |
| --- | --- |
| `id` | `provider/model-id` for the `model` option |
| `name` | Model ID without the provider |
| `provider` | Provider slug |
| `contextWindow` | Context window in tokens |
| `efforts` | Available `effort` values, empty for models without reasoning |
| `defaultEffort` | The `effort` a new session on this model opens with: `always_thinking` when set, else the last choice for this model. Absent for models without reasoning |
| `fast` | Whether the model sells fast mode |
| `favorite` | `true` for favorites, otherwise absent (experimental) |

`initialize` lists models known at connection time. Clients can ignore these extensions or use them to keep the catalog current:

| Method | Behavior |
| --- | --- |
| `_caudra/models/list` | Returns `models` and `defaultModel` anytime after `initialize`, even without a session. Each call rereads saved favorites. |
| `_caudra/models/changed` | Notifies connected editors with the same fields when discovery or sign-in adds models or favorites differ from the last update. When the default model has no credential and discovery lists a model that has one, that model becomes the new `defaultModel` and this notification follows. |
| `_caudra/models/favorite` (experimental) | Takes `modelId` (`provider/model-id`) and boolean `favorite`. Saves the change and returns the catalog. Marking an unlisted model returns `invalid_params`. Unmarking works even after provider removal. |

Editors and the TUI share [favorites](/docs/providers/#model-jobs) globally. Toggle one with `Ctrl+F` in `/model`.

## Slash commands

A prompt starting with `/name` runs an available command. Other text, including unknown commands, goes to the model unchanged.

`available_commands_update` lists commands after opening and whenever the list changes. This includes MCP connections and [changes on disk](/docs/configuration/#hot-reload) to skills, personal commands, or [hub copies](/docs/skills/#hub-library).

For duplicate names, the first match wins:

| Command | Behavior |
| --- | --- |
| `compact` | Summarizes the conversation like `/compact` in the TUI. Returns `end_turn` on completion or `cancelled` after `session/cancel`. |
| `continue` | Resumes an idle conversation without a new user message. Look for `_meta.caudra.continuation: true` and send `/continue` alone. An empty or busy session refuses the request. |
| `cd` | Moves an idle session to another directory, like `/cd` in the TUI. Only clients that declare [structured output](#structured-output-experimental) see it, because every client must [reload the session](/docs/acp/session-controls/#reload-after-a-boundary) after the move. Other clients send `/cd` to the model as text. The argument is a path relative to the session directory, `~` or a `~/` path, or nothing for home. Send `/cd` alone as one text block. It returns `end_turn` once the session moves, and the boundary notice carries the new `cwd`. The request is refused while the session works, for a path that is not a directory, and for a directory outside the connection's [roots](/docs/serve/nodes/). |
| Skill name | Loads the skill before sending the prompt. Trailing text supplies optional instructions. |
| MCP `server:prompt` | Expands the prompt as in the TUI. Words fill arguments in order, with the last taking the remaining text. Missing required arguments return `invalid_params`. |
| [Custom command](/docs/commands/#custom-commands) name | Sends the command text with trailing words as arguments. `_meta.caudra.custom: true` identifies commands available for [side questions](/docs/acp/sessions/#side-questions-experimental). |

## Prompts, cancellation, and steering

[Prompts](/docs/acp/prompts/) accept images, PDFs, editor text, and links to files in the session directory. Clients can retry after disconnect, cancel at any point, steer a running turn, or queue work.

## Turn updates

[Turn updates](/docs/acp/prompts/#turn-updates) identify message and thought chunks by ID and stream named tool calls, including batches, with diffs, structured shell output, usage, and spend.

## Structured output (experimental)

[Structured output](/docs/acp/structured-output/) adds structured tool results, output pages, and events for clients that opt in.

## Permissions and questions

Caudra sends tool permission prompts as `session/request_permission`. `Allow exact call for conversation` covers only the reviewed input and resources. ACP offers no broad tool grants.

The client's `initialize` capabilities determine how the `question` and `request_secret` tools ask for input.

| Client support | Delivery |
| --- | --- |
| Shared native session or [structured output](/docs/acp/structured-output/) with `clientCapabilities._meta["caudra/nativeQuestions"]: true` for sessions the client starts | [Native questions](#native-questions) keep both tools available regardless of form support. MCP server questions still use forms. |
| ACP form elicitation | Native editor forms for questions and [secret cards](/docs/secrets/#where-secrets-work) with masked fields. |
| No forms, with `clientCapabilities._meta["caudra/questionsViaPermission"]: true` or `clientInfo.name` of `openmausbot` | A single choice list arrives as `session/request_permission`. Route `interaction_<call id>` to the user even in a full-access host. Options are `answer_0`, `answer_1`, and so on. Caudra refuses secrets. |
| None of these | Caudra removes `question`, asks in plain text, and refuses secrets. |

URL-mode MCP elicitations send `elicitation/complete` on completion.

### Native questions

`_caudra/question` lets a client show a native question, accept a note for the agent, or defer an answer as in the TUI.

| Message | Fields |
| --- | --- |
| Request | `{sessionId, question, subagentId}` |
| `question` | `request_id`, `questions`, optional `call_id`, `source`, and `delivery`. Keep secret fields masked. |
| `delivery` | Absent for blocking questions, `{kind: "deferrable"}` to allow a later answer, or `{kind: "deferred", task_id, docked}` |
| JSON-RPC response | `result: {reply}`. Caudra passes strings unchanged and serializes other JSON values for the native question. |

If a connection fails the request, others can still reply. If all fail, the question waits for an answer or cancellation.

### Shared requests

When several connections share a session, the first native or remote answer settles a permission prompt or question.

```mermaid
sequenceDiagram
  Caudra->>Editor: session/request_permission
  Browser->>Caudra: Attach while open
  Caudra->>Browser: Same permission prompt
  Editor-->>Caudra: Answer
  Caudra-->>Browser: _caudra/request/resolved
```

In shared sessions such as `caudra serve`, the opening connection determines available questions and updates, except for each connection's [subagent view](/docs/acp/subagents/).

- Every capable connection gets the current request, even on late attachment. With none attached, the request waits for one.
- Caudra immediately returns `cancelled` if all attached connections are too small even for a replacement. The same applies if the session or tool call ID exceeds every browser limit and no stdio connection is attached.
- If a permission prompt or form exceeds a line limit, Caudra replaces it instead of shortening it. `_meta.caudra.replaced: true` allows only rejection or declining. Other answers count as `cancelled`.
- If an update changes an open prompt, connections with line limits receive the revised request under the same ID. A shortened update means a replacement request. Unchanged prompts and stdio connections never get a repeat.

Resolution notifications omit answers and secrets.

| Notification | Action or fields |
| --- | --- |
| `$/cancel_request` or `_caudra/request/resolved` | Dismiss open copies. Other connections get `_caudra/request/resolved` after any queued copy. The answering connection also gets it if it has a line limit. |
| `_caudra/question/resolved` | `{sessionId, requestId, status, by}` with `status` of `answered` or `closed` |
| `_caudra/permission/resolved` | `{sessionId, requestId, by}` |

`by` is `"user"`, `"autopilot"`, or `{controller: {label}}`, and `null` for a closed question.

## Subagents and background tasks

[Subagents and background shell commands](/docs/acp/subagents/) work as in the TUI. Clients can read transcripts and guide running tasks.

## Errors

A failed request returns the same explanation in `message` and `data.details`.

| Code | Cause or recovery |
| --- | --- |
| `-32000` (`auth_required`) | Missing or rejected provider credentials. [Sign in](#authentication). |
| `-32001` (session in use) | Another process owns the [session](/docs/acp/sessions/). |
| `-32002` (resource not found) | The session is not open or the saved session does not exist. |
| `-32003` (try again) | Caudra refused the request for now and changed nothing. For `session/load` or `session/resume`, read outstanding session data before retrying. If many sessions are starting, retry `session/new`, `session/load`, `session/resume`, or `session/fork` once one starts. |
| `-32600` (invalid request) | Request before `initialize`, second prompt to a busy session, or oversized stdin line. |
| `-32601` (method not found) | Unknown method. |
| `-32602` (invalid params) | Malformed params, unknown config option or value, or inactive subagent or task. |
| `-32603` (internal error) | Other failures. `data.kind: "rate_limit"` means retries ran out. |
| `-32800` (request cancelled) | `$/cancel_request` removed a queued request. |

When a provider rejects a sign-in mid-turn and Caudra knows the account, `data` of the `-32000` error adds these fields:

| Field | Meaning |
| --- | --- |
| `kind` | `"signInRefused"` |
| `provider`, `providerAccount` | The provider and the account's name on this machine |
| `hubProviderAccount` | The hub's own name for an account it lends. Absent for any other account. |
| `renewable` | `true` for a subscription. Sign in to it again on this machine, or on the hub that lends it. `false` for a key. |

When the [limits of a space](/docs/spaces/limits/) stop a turn, `data` of the `-32603` error adds these fields:

| Field | Meaning |
| --- | --- |
| `kind` | `"limitRefused"` |
| `refusal` | What was refused and by whom, such as `{"refusal": "blocked", "part": {"model": "chat"}, "item": "openai/gpt-5.6-sol", "by": {"space": {"id": "spc_...", "name": "Release"}}}` |

`refusal.refusal` names the cause and decides which other fields there are:

| `refusal.refusal` | Cause | Other fields |
| --- | --- | --- |
| `blocked` | The limits do not allow `item`. | `part`, `item`, `by`. A shell command adds `"reads": true` when it only reads and the space in `by` alone blocks `shell` |
| `not_read_only` | The limits allow only [commands that read](/docs/spaces/limits/#allow-only-commands-that-read). The call does more, or Caudra cannot tell, as with `awk`. | `by` |
| `outside_projects` | The limits allow [file changes only in projects](/docs/spaces/limits/#allow-file-changes-only-in-projects). The call changes a file elsewhere. | `by` |
| `blocked_call` | The call matches an entry of `blocked`. | `call` with `tool` and `scope`, `by` |
| `unnamed` | The limits name some items of `part`, and the call does not say which one it uses. | `part`, `by` |
| `paused` | The space is paused. | `by` |
| `spent` | The budget is spent. | `budget`, `next` with the UTC date on which it starts over, `by` |
| `unpriced` | The budget is in dollars, and Caudra knows no price for the model. | `model`, `by` |
| `gone` | The space no longer exists. | None |
| `unreadable` | Caudra could not read the spaces. | `error` |

`by` is `{"space": {id, name}}`, `{"task": name}` for the limits of one subagent, or `{"agent": name}` for those of a persistent agent.

Caudra skips non-JSON stdin lines and lines over 64 MiB. Oversized requests get `invalid_request` if `id` appears within the first 64 KiB.

## Embedding Caudra in a desktop client

A desktop app or orchestrator such as [Orca](https://github.com/stablyai/orca) can use ACP version 1 without client filesystem or terminal capabilities. Caudra runs its own tools.

1. Start `caudra acp` with the [launch flags](#launch-flags) you need, for example `caudra -m provider/model-id acp`.
2. Send `initialize` with client capabilities. Read the [model catalog](#model-catalog).
3. Send `session/new` with the working directory. Handle [sign-in](#authentication) and build [pickers](#config-options) by category.
4. Send `session/prompt` with `_meta.promptId`. Match turn updates and the response by `_meta.caudra.promptId`. To replace a turn, cancel and prompt immediately. The next prompt starts when cancellation finishes. To [steer](/docs/acp/prompts/#prompts-cancellation-and-steering), send `_meta.caudra.delivery: "steer"` instead.

Choose capabilities for the UI you support:

| Feature | Client capability |
| --- | --- |
| [Subagents](/docs/acp/subagents/) | `clientCapabilities.subagents` for ACP sessions. With structured output, use `clientCapabilities._meta["caudra/childWork"]: true` and `"caudra/childSessions": true` for structured calls and `_caudra/*` child notifications. Stop work with `_caudra/subagent/cancel` or `_caudra/task/kill`. |
| [Task guidance queue](/docs/acp/subagents/#task-guidance-queue-experimental) (experimental) | With structured output, `clientCapabilities._meta["caudra/taskQueue"]: true` lets clients list, edit, reorder, delete, and recover unread guidance. |
| [Questions](#permissions-and-questions) | Choose native questions, forms, or questions via permission requests. |
| [Editor saves](/docs/acp/sessions/#editor-saves-experimental) (experimental) | Set `clientCapabilities._meta["caudra/editorSaves"]: true`. Answer `_caudra/editor/save` after saving the named files so `drawing` or `sheet` sees current edits. |
| [Start mode](/docs/acp/sessions/#start-mode) | Set `clientCapabilities._meta["caudra/defaultMode"]: true` to open new sessions in `ui.default_mode` instead of build mode. Send `_meta.caudra.mode` on `session/new` to pick the mode. |

For history, use `session/list` or run `caudra storage sessions --json` offline for `model`, `first_prompt`, and `last_prompt`. To continue in a terminal, send `session/close` and run `caudra --resume <id>` in the session directory. To keep the original open, use `session/fork` and resume the copy.
