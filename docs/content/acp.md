---
title: "ACP (Agent Client Protocol)"
description: "Drive Caudra from your editor, like Zed, over the Agent Client Protocol."
---

Run Caudra inside your editor. `caudra acp` starts an [ACP](https://agentclientprotocol.com/) server over stdio, so any ACP-capable editor (like [Zed](https://zed.dev/)) or desktop app can drive Caudra as its coding agent.

```bash
caudra acp
```

## Zed setup

Add Caudra as a custom agent in Zed's `settings.json`:

```json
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
```

The `model` value is a `provider/model-id` spec, in the same format that `caudra --model` takes.

## Launch flags

```bash
caudra acp
caudra acp -m anthropic/claude-sonnet-4-6
caudra --yolo acp
caudra --auto acp
```

`-m` / `--model` picks the model new sessions open on. `--yolo` and `--auto` set the starting [permission mode](#config-options) and work on either side of `acp`. `--login` signs in as `caudra auth login` does and exits instead of serving. Other flags go before the subcommand, and [`caudra acp`](/docs/cli/subcommands/#caudra-acp) lists the ones that also work after it. `--autopilot` is refused with `acp`.

ACP uses your normal [provider configuration](/docs/providers/) and permissions.

## Authentication

ACP and the TUI share [provider accounts](/docs/accounts/). `initialize` offers one auth method, `caudra-login`, in the form the editor can run:

| Editor advertises | Auth method |
| --- | --- |
| `clientCapabilities.auth.terminal: true` | `type: "terminal"` with `args: ["--login"]`. The editor runs its `caudra acp` command with `--login` added, which opens the provider picker of `caudra auth login`. |
| Anything else | A plain method whose `_meta["terminal-auth"]` holds `command` (the path of the running `caudra`), `args: ["auth", "login"]`, and `label`. Zed reads this form. |

A session needs credentials for the provider of its model. `session/new`, `session/load`, `session/resume`, and `session/fork` check this before they start anything. When the provider has no account, the request fails with `auth_required` (`-32000`), and `message` and `data.details` say which `caudra auth login` command to run. Credentials a provider rejects during a turn fail the prompt the same way. Local providers such as Ollama need no key, so they always pass.

`authenticate` with `methodId: "caudra-login"` reads your provider accounts again after you sign in. It also resolves the default model again, the way `caudra acp` did at startup, and adds the models of the providers you signed in to. It answers `{}` when the default model now has credentials, and `auth_required` with details when it still has none. Any other method id gets `invalid_params`. Caudra does not offer `logout`. Run `caudra auth logout` in a terminal instead.

When no provider is signed in and neither `-m` nor `default_model` names a model, `caudra acp` still starts, so the editor can connect and offer the sign-in. A custom provider with a credential counts as signed in, and new sessions open on one of its models, as [Default model](/docs/quick-start/#default-model-optional) describes.

## What works

- **Sessions persist.** Load, resume, list, fork, rename, close, and delete sessions. One process serves every session the editor opens. See [Sessions](/docs/acp/sessions/).
- **Model, effort, mode, and permissions.** The editor's pickers change them mid-session. See [Config options](#config-options) and [Model catalog](#model-catalog).
- **Slash commands.** `/compact`, your skills, and MCP prompts. See [Slash commands](#slash-commands).
- **Cancellation and steering.** A turn can be cancelled at any point, and an editor can steer a running turn with another prompt. See [Prompts, cancellation, and steering](/docs/acp/prompts/#prompts-cancellation-and-steering).
- **Queue, rewind, retry, and fork (experimental).** An editor can queue prompts behind a running turn and edit the queue, run the last prompt again or an edited version of it, and rewind or fork a session to before one of its prompts. See [Prompt queue](/docs/acp/prompts/#prompt-queue-experimental) and [Rewind, retry, and fork](/docs/acp/sessions/#rewind-retry-and-fork-experimental).
- **Live tool calls.** Tool progress streams as it happens, including batched calls, with diffs, structured shell output, usage, and spend. See [Turn updates](/docs/acp/prompts/#turn-updates).
- **Permissions and questions.** Tool permission prompts and the `question` tool appear in the editor. See [Permissions and questions](#permissions-and-questions).
- **Subagents and background tasks.** The editor sees what subagents do and which shell commands run in the background, in the most detailed form it supports. It can also send a running subagent guidance and read its transcript. See [Subagents and background tasks](/docs/acp/subagents/).
- **Hooks and autopilot (experimental).** An editor can arm hooks and engage autopilot in the sessions it opens. See [Native session controls](/docs/acp/session-controls/#native-session-controls-experimental).
- **Images and context.** Prompts can include images, PDFs, editor-attached text, and links to files in the session's directory. See [Prompts, cancellation, and steering](/docs/acp/prompts/#prompts-cancellation-and-steering).
- **MCP servers.** Servers from `mcp.toml` and the stdio and HTTP servers the editor passes. See [Sessions](/docs/acp/sessions/).

## Sessions

ACP session ids are Caudra session ids, and one `caudra acp` process serves every session the editor opens. Clients can follow, observe, rewind, and fork sessions, and share a session a native Caudra process owns. See [ACP sessions](/docs/acp/sessions/) and [ACP session controls](/docs/acp/session-controls/).

## Config options

Every session offers these ACP config options, always in this order. Editors such as Zed and Orca draw their pickers from them.

| Id | Category | Values |
| --- | --- | --- |
| `model` | `model` | `provider/model-id` specs, grouped by provider |
| `effort` | `thought_level` | The levels the TUI's thinking picker offers for the current model: `off` when the model can stop reasoning, then its effort levels |
| `mode` | `mode` | `build` or `plan`, the same as `session/set_mode` |
| `permissions` | none | `ask`, `auto`, or `yolo`, starting from `--auto`, `--yolo`, your config, or the mode the session saved |
| `fast` | `model_config` | A boolean, offered only for a model that sells fast mode and only to an editor that advertises boolean config options |

`effort` is absent for a model that cannot reason. Caudra remembers the level you last chose for each model, in an editor or in the TUI. A new session opens on that level for its model, unless `always_thinking` sets one. A model switch moves to the level remembered for the new model. Without one, the switch keeps the level you asked for and sends the nearest level the new model declares. The option shows the level in force. A level you change while a prompt runs applies from that prompt's next model request. A model you pick is remembered for the current mode too, and the TUI and later sessions start from it. A mode switch moves to the model you last picked in that mode, and the `model` option shows it. The session keeps its model when a Plan job binding picks the plan model, or when your model policy no longer allows the remembered one. The level and fast mode are saved with the session and come back when it loads, resumes, or forks.

All configured providers show up in `model`. Caudra discovers the models of providers that publish a model list, such as OpenRouter, in the background, so the list keeps filling up for a moment after the session starts, one provider at a time.

`session/set_config_option` answers with the full list. Caudra also sends a `config_option_update` whenever the options change: after a change from the editor, when discovery adds models, and when the agent moves the conversation to another provider's model because its own ran low on quota. A mode change also sends `current_mode_update`. In a session no TUI tab owns, a switch to `plan` waits for running tasks, shell jobs, and their reports to finish. Until then the session stays in its earlier mode, unless a Plan prompt sent with `stop` stops that work first. A client that sets [`caudra/planChoice`](/docs/acp/prompts/#prompt-queue-experimental) also learns which mode stays in force. Its `current_mode_update` carries `_meta.caudra.inForce`, such as `build`, and the next update without the field means the mode in its `currentModeId` is now in force. The `modes` in its `session/load` or `session/resume` response carry the same field, also when the session reopens with the switch still waiting. An update that would repeat the list the editor already has is not sent. An unknown option id or a value the option does not offer gets an `invalid_params` error that names it.

## Model catalog

An editor can show models before it opens a session. The `initialize` response carries `_meta.caudra.models` and `_meta.caudra.defaultModel`, the `provider/model-id` spec a new session opens on. Each model has these fields:

| Field | Value |
| --- | --- |
| `id` | The `provider/model-id` spec, the value the `model` config option takes |
| `name` | The model id without its provider |
| `provider` | The provider slug |
| `contextWindow` | The context window in tokens |
| `efforts` | The values the `effort` config option offers on this model, empty for a model that cannot reason |
| `fast` | Whether the model sells fast mode |
| `favorite` | `true` for a model you marked as a favorite. Other models leave the field out. Experimental |

The list holds the models known when the editor initializes. `_caudra/models/list` answers with the same `models` and `defaultModel` at any time after `initialize`, with no session. Caudra also sends the `_caudra/models/changed` notification with the same params whenever discovery or a sign-in adds models, or the favorites change. It also sends one when the default model had no credential and discovery listed a model that has one, which becomes the new `defaultModel`. An editor that does not know these extension methods ignores them.

Favorites are the [favorite models](/docs/providers/#model-jobs) you star with `Ctrl+F` in `/model`, saved globally, so the TUI and every editor share them. The experimental `_caudra/models/favorite` request takes `modelId`, a `provider/model-id` spec, and `favorite`, a boolean. It marks or unmarks the model, saves the favorites, and answers with the catalog as `_caudra/models/list` does. Marking a model that `_caudra/models/list` does not list fails with `invalid_params`. Unmarking works for any model, so a favorite whose provider is gone can still be removed. Each `_caudra/models/list` reads the saved favorites again, so a star set in the TUI shows up there, and every connected editor gets `_caudra/models/changed` when the favorites differ from what it last heard.

## Slash commands

The editor gets an `available_commands_update` after it opens a session, and again when the list changes, for example once MCP servers finish connecting, or after a skill or custom command changes on disk, as [Hot reload](/docs/configuration/#hot-reload) describes. A prompt that starts with `/name` runs that command when the session offers it. Any other text, including an unknown `/name`, goes to the model as typed.

| Command | What it does |
| --- | --- |
| `compact` | Summarizes and compacts the conversation, as the TUI's `/compact` does. The prompt ends with `end_turn` once compaction completes, or with `cancelled` after `session/cancel` stops it. |
| A skill's name | Loads that skill into the turn, then sends your prompt. Text after the name is optional instructions. |
| An MCP prompt's `server:prompt` name | Expands the prompt, as the TUI does. Words after the name fill its arguments in order, the last taking the rest of the line. A missing required argument gets an `invalid_params` error. |
| A [custom command](/docs/commands/#custom-commands)'s name | Sends the command's text as the prompt, with the words after the name as its arguments. The session finds its custom commands when it opens, and again when your personal command directory or the [hub's copies](/docs/skills/#hub-library) change. |

When two commands share a name, `compact` wins, then a skill, then an MCP prompt, then a custom command. A custom command carries `_meta.caudra.custom: true` in the list, so a client can also offer it in [side questions](/docs/acp/sessions/#side-questions-experimental).

## Prompts, cancellation, and steering

Prompts can be retried after a disconnect, cancelled, steered while a turn runs, and queued. See [Prompts and turns](/docs/acp/prompts/).

## Turn updates

Message and thought chunks carry ids, and tool calls name their tool and report their output. See [Prompts and turns](/docs/acp/prompts/#turn-updates).

## Structured output (experimental)

A client can opt in to an extension that sends structured tool output, output pages, and more events. See [Structured output](/docs/acp/structured-output/).

## Permissions and questions

Tool permission prompts arrive as `session/request_permission`. "Allow exact call for conversation" stores only the reviewed input and resources. ACP does not expose broad tool authority.

The `question` tool becomes a native form in an editor that supports ACP form elicitation. An editor without it that sets `clientCapabilities._meta["caudra/questionsViaPermission"]: true` gets a question with a single choice list as a `session/request_permission` instead, with the tool call id `interaction_<call id>` and one option per answer, `answer_0`, `answer_1`, and so on. The `openmausbot` client gets this too, matched by its `clientInfo.name`, because it used this convention before the flag existed. If the client supports neither, Caudra removes the tool and the model asks in plain text. URL-mode MCP elicitations send `elicitation/complete` when they finish.

The `request_secret` card becomes a form with a masked field when the editor supports form elicitation, and is refused otherwise. See [Secrets](/docs/secrets/#where-secrets-work).

A shared native session sends its questions as `_caudra/question` requests with `{sessionId, question, subagentId}`. The native `question` object carries `request_id`, `questions`, optional `call_id` and `source`, and optional `delivery`. An omitted delivery means blocking. Otherwise it has `{kind: "deferrable"}` or `{kind: "deferred", task_id, docked}`. Answer the JSON-RPC request with `result: {reply}`. A string reply passes through unchanged, and another JSON value is serialized for the native question to decode. Secret fields must remain masked.

A client with [structured output](/docs/acp/structured-output/) that sets `clientCapabilities._meta["caudra/nativeQuestions"]: true` in `initialize` gets the questions of the sessions it starts the same way, as `_caudra/question`. Those sessions keep the `question` and `request_secret` tools whatever forms the client supports. A reply can carry a note for the agent, and a question with a `deferrable` delivery can be answered later, as in the TUI. Questions an MCP server asks still arrive as form elicitations. Other connections attached to the session get the same `_caudra/question`, and the first `reply` settles it. A connection that fails the request leaves the question to the others. When every connection has failed it, the question waits for a connection that answers it, or for a cancel.

The first native or remote answer wins. `$/cancel_request` or `_caudra/request/resolved` dismisses the other open copies, as the next paragraph describes. `_caudra/question/resolved` carries `{sessionId, requestId, status, by}`, where `status` is `answered` or `closed`. `_caudra/permission/resolved` carries `{sessionId, requestId, by}`. `by` is `"user"`, `"autopilot"`, or `{controller: {label}}`, and is `null` for a closed question. Resolution notifications never contain the answer or secret value.

When several connections share sessions, as in `caudra serve`, a session keeps the client capabilities of the connection that opened it, except for how each connection sees [subagents](/docs/acp/subagents/). Which updates it sends and which questions its agent may ask stay the same as other connections attach and leave. A permission prompt or question goes to every attached connection that advertised it can show one, including a connection that attaches while it is open. The first answer settles it, and the other connections get `_caudra/request/resolved`, as does the answering connection when it has a line limit, after any copy of the prompt still queued for it. A prompt or question asked while no such connection is attached waits for the next one. It is answered `cancelled` at once only when no connection can be sent it: every connection attached was too small for even a stand-in, or its session or tool call id alone is longer than any browser connection takes and no stdio connection is attached.

A permission prompt or form too large for a connection is never shortened. That connection gets a stand-in marked `_meta.caudra.replaced: true`, which offers only the reject options, or only declining, and any other answer from it counts as `cancelled`. When an update changes what an open prompt shows, each connection with a line limit that was asked the prompt, such as a browser, is asked it again under the same id, as it stands after the update. An update that leaves the prompt as it was asks nobody again. A connection sent only a shortened update gets the stand-in, and its answers count the same way. A stdio connection is never asked the same id twice. A connection that attaches later is asked the prompt as it stands after the update.

When `caudra serve` removes a worktree, it first closes its idle sessions there. Each connection attached to one gets the `_caudra/session/closed` notification, with the `sessionId` and the `worktree`, the path of the worktree being removed. The session is then closed, as after `session/close`. Load it again to go on: [`GET /api/sessions/<id>`](/docs/serve/api/) names the directory it works in once the removal has moved it.

While a removal, by `caudra serve` or by `/worktree` in a TUI, moves an open session out of the worktree, the session refuses new prompts, goals, autopilot, and side questions with `invalid_request` and `The worktree this session works in is being removed`. Once the session has moved, or stays because the removal was refused, it takes work again.

## Subagents and background tasks

Subagents and background shell commands work as they do in the TUI, and the client can guide a running task. See [Subagents and background tasks](/docs/acp/subagents/).

## Errors

A failed request carries its text in both `message` and `data.details`, so an editor can show what went wrong instead of a bare "Internal error".

| Code | When |
| --- | --- |
| `-32000` (`auth_required`) | The model's provider has no credentials, or rejected them. See [Authentication](#authentication). |
| `-32001` (session in use) | Another Caudra process has the session open. See [Sessions](/docs/acp/sessions/). |
| `-32002` (resource not found) | The request names a session that is not open, or a stored session that does not exist. |
| `-32003` (try again) | Caudra refused the request for now, and the request changes nothing. A `session/load` or `session/resume` gets this while this client has too much left to read of the sessions it loaded or is still loading. Keep reading what was sent, then send the request again. A request that opens a session (`session/new`, `session/load`, `session/resume`, or `session/fork`) also gets this while Caudra is busy starting many other sessions. Send it again once one of those sessions has started. |
| `-32600` (invalid request) | A request before `initialize`, a second prompt to a busy session, or a request line over the stdin limit. |
| `-32601` (method not found) | An unknown method. |
| `-32602` (invalid params) | Malformed params, an unknown config option or value, or a subagent or task that is not running. |
| `-32603` (internal error) | Any other failure. A rate limit that outlasted its retries adds `data.kind: "rate_limit"`. |
| `-32800` (request cancelled) | A queued request that `$/cancel_request` removed. |

A line on stdin that is not JSON is skipped. A line over 64 MiB is skipped too, and a request that names its `id` within the first 64 KiB of that line is answered with `invalid_request`.

## Embedding Caudra in a desktop client

A desktop app or orchestrator such as [Orca](https://github.com/stablyai/orca) runs Caudra the way an editor does, and uses these parts of the protocol:

- **Launch.** Run `caudra acp` with the session's working directory in `session/new`. Put flags before the subcommand: `caudra --yolo acp` for full access, `caudra --auto acp` for auto mode, and `caudra -m provider/model-id acp` for the starting model. Caudra speaks protocol version 1 and needs no client file system or terminal capabilities, because it runs its own tools.
- **Sign-in.** Run `caudra auth login`, or `caudra acp --login`, in a terminal for the person. After it exits, call `authenticate` with `caudra-login` and retry the session request. Session requests fail with `-32000` and `data.details` while the model's provider has no account. See [Authentication](#authentication).
- **Models without a session.** Read `_meta.caudra.models` and `_meta.caudra.defaultModel` from `initialize`, or call `_caudra/models/list`, and listen for `_caudra/models/changed`. Each model lists its context window and effort levels. See [Model catalog](#model-catalog).
- **Pickers.** Find the options by category: `model`, `thought_level` for effort, and `mode`. The `permissions` option has no category. See [Config options](#config-options).
- **Turn identity.** Send your own id in `session/prompt` `_meta.promptId`. Caudra echoes it in `_meta.caudra.promptId` on every update of the turn and in the response. See [Prompts, cancellation, and steering](/docs/acp/prompts/#prompts-cancellation-and-steering).
- **Steering.** Cancel and prompt again at once, and the new prompt starts as soon as the cancelled turn ends. A host that wants the message to join the running turn instead sends it with `_meta.caudra.delivery: "steer"`.
- **Child work.** With structured output, advertise `clientCapabilities._meta["caudra/childWork"]: true` and `"caudra/childSessions": true` for subagent sessions with structured calls and `_caudra/*` subagent and background task notifications, with `_caudra/subagent/cancel` and `_caudra/task/kill` to stop one. Advertise `clientCapabilities.subagents` for ACP subagent sessions instead. See [Subagents and background tasks](/docs/acp/subagents/).
- **Task guidance.** With structured output, set `clientCapabilities._meta["caudra/taskQueue"]: true` to list, edit, reorder, and delete the guidance waiting for each subagent, and to get back the guidance a subagent ends without reading. See [Task guidance queue](/docs/acp/subagents/#task-guidance-queue-experimental).
- **Questions.** Advertise form elicitation, or set `clientCapabilities._meta["caudra/questionsViaPermission"]: true` and claim permission requests whose tool call id starts with `interaction_`, so a full-access host does not answer them on its own. With structured output, set `clientCapabilities._meta["caudra/nativeQuestions"]: true` instead to get them as `_caudra/question`, with notes and answers given later. See [Permissions and questions](#permissions-and-questions).
- **Editors.** Set `clientCapabilities._meta["caudra/editorSaves"]: true` and answer `_caudra/editor/save` once your editors of the named files have saved, so a `drawing` or `sheet` call works on the person's latest edits. See [Editor saves](/docs/acp/sessions/#editor-saves-experimental).
- **History.** `session/list` lists the sessions, and `caudra storage sessions --json` lists them without a running server, with each session's `model`, `first_prompt`, and `last_prompt`. To continue a chat in a terminal, close it with `session/close` and run `caudra --resume <id>` in its directory, or `session/fork` it and resume the copy while the chat stays open.
