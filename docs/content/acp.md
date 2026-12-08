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

`-m` / `--model` picks the model new sessions open on. `--yolo` and `--auto` set the starting [permission mode](#config-options) and work on either side of `acp`. `--login` signs in as `caudra auth login` does and exits instead of serving. Other flags go before the subcommand, and [`caudra acp`](/docs/cli/#caudra-acp) lists the ones that also work after it. `--autopilot` is refused with `acp`.

ACP uses your normal [provider configuration](/docs/providers/) and permissions.

## Authentication

ACP and the TUI share [provider credentials](/docs/credentials/). `initialize` offers one auth method, `caudra-login`, in the form the editor can run:

| Editor advertises | Auth method |
| --- | --- |
| `clientCapabilities.auth.terminal: true` | `type: "terminal"` with `args: ["--login"]`. The editor runs its `caudra acp` command with `--login` added, which opens the provider picker of `caudra auth login`. |
| Anything else | A plain method whose `_meta["terminal-auth"]` holds `command` (the path of the running `caudra`), `args: ["auth", "login"]`, and `label`. Zed reads this form. |

A session needs credentials for the provider of its model. `session/new`, `session/load`, `session/resume`, and `session/fork` check this before they start anything. When the provider has no credential, the request fails with `auth_required` (`-32000`), and `message` and `data.details` say which `caudra auth login` command to run. Credentials a provider rejects during a turn fail the prompt the same way. Local providers such as Ollama need no key, so they always pass.

`authenticate` with `methodId: "caudra-login"` reads your credentials again after you sign in. It also resolves the default model again, the way `caudra acp` did at startup, and adds the models of the providers you signed in to. It answers `{}` when the default model now has credentials, and `auth_required` with details when it still has none. Any other method id gets `invalid_params`. Caudra does not offer `logout`. Run `caudra auth logout` in a terminal instead.

When no provider is signed in and neither `-m` nor `default_model` names a model, `caudra acp` still starts, so the editor can connect and offer the sign-in. A custom provider with a credential counts as signed in, and new sessions open on one of its models, as [Default model](/docs/quick-start/#default-model-optional) describes.

## What works

- **Sessions persist.** Load, resume, list, fork, rename, close, and delete sessions. One process serves every session the editor opens. See [Sessions](#sessions).
- **Model, effort, mode, and permissions.** The editor's pickers change them mid-session. See [Config options](#config-options) and [Model catalog](#model-catalog).
- **Slash commands.** `/compact`, your skills, and MCP prompts. See [Slash commands](#slash-commands).
- **Cancellation and steering.** A turn can be cancelled at any point, and an editor can steer a running turn with another prompt. See [Prompts, cancellation, and steering](#prompts-cancellation-and-steering).
- **Queue, rewind, retry, and fork (experimental).** An editor can queue prompts behind a running turn and edit the queue, run the last prompt again or an edited version of it, and rewind or fork a session to before one of its prompts. See [Prompt queue](#prompt-queue-experimental) and [Rewind, retry, and fork](#rewind-retry-and-fork-experimental).
- **Live tool calls.** Tool progress streams as it happens, including batched calls, with diffs, structured shell output, usage, and spend. See [Turn updates](#turn-updates).
- **Permissions and questions.** Tool permission prompts and the `question` tool appear in the editor. See [Permissions and questions](#permissions-and-questions).
- **Subagents and background tasks.** The editor sees what subagents do and which shell commands run in the background, in the most detailed form it supports. It can also send a running subagent guidance and read its transcript. See [Subagents and background tasks](#subagents-and-background-tasks).
- **Hooks and autopilot (experimental).** An editor can arm hooks and engage autopilot in the sessions it opens. See [Native session controls](#native-session-controls-experimental).
- **Images and context.** Prompts can include images, PDFs, editor-attached text, and links to files in the session's directory. See [Prompts, cancellation, and steering](#prompts-cancellation-and-steering).
- **MCP servers.** Servers from `mcp.toml` and the stdio and HTTP servers the editor passes. See [Sessions](#sessions).

## Sessions

ACP session ids are Caudra session ids, the same ones the TUI's session picker and `caudra --resume <id>` use. One `caudra acp` process serves every session the editor opens, and a slow session start never holds up the others. Each session runs its own tools, so sessions in different projects run side by side. One Caudra process can own a session at a time, as [Active sessions](/docs/sessions/#active-sessions) describes, so close a session in the editor before you resume it in a terminal, or fork it.

The table describes sessions ACP starts. An ACP host can also share a [native session](#native-session-controls-experimental) without starting another agent or taking ownership from it.

| Method | What it does |
| --- | --- |
| `session/new` | Opens a session in the given working directory. |
| `session/load` | Opens a stored session and replays the full conversation. It resumes on the model it recorded while your model policy still allows it. Loading a session that is already open replays it again. |
| `session/resume` | Opens a stored session without replaying it. |
| `session/list` | Lists your local sessions, 100 per page with a cursor, optionally filtered by directory. Pinned sessions come first, lowest `pinOrder` first, then the others, newest first. Archived sessions are left out, and `_meta.caudra.archived: true` on the request lists only them. An `archived` that is not `true` or `false` fails with `invalid_params`. Each entry has its title, last-update time, and `_meta.caudra` with `model`, `firstPrompt`, `lastPrompt`, `pinned`, `pinOrder`, and `archivedAt`. `firstPrompt` and `lastPrompt` are the first and last prompt you typed, trimmed and cut to 280 characters, without images, file mentions, or Caudra's reminders, or `null` when there is none. `pinOrder` is `null` for a session that is not pinned. `archivedAt` is the time the session was archived in RFC 3339, or `null`. [Pin, archive, and rename](/docs/serve/#pin-archive-and-rename) describes how they are set. |
| `session/fork` | Copies a stored session into a new one that carries the conversation and permission mode, without its conversation approvals. |
| `session/close` | Cancels a running turn, then closes the session. For a session a TUI tab runs, it detaches only this connection, which gets `_caudra/session/closed` with `reason: "withdrawn"`. The tab runs on, and the session stays listed. |
| `session/delete` | Deletes a stored session, and closes it first when it is open. A session a TUI tab runs is refused with `invalid_request` and `a tab runs this session; close the tab to delete it`. |
| `_caudra/session/rename` | Takes `sessionId` and `title`. Renames a session this connection has open, as `/rename` in the TUI does, and answers `{"title": "…"}`, the title as saved, with each run of whitespace made one space. Before the answer, every connection attached to the session gets `_caudra/session/renamed` with `sessionId` and `title`, and a `session_info_update`. Connections with structured output also get `_caudra/session/renamed` when the session titles itself. A blank title, or one over 1 KiB, fails with `invalid_params`. Rename a session that is not open with [`PATCH /api/sessions/<id>`](/docs/serve/#pin-archive-and-rename). |

A prompt, close, or option change naming a session that is not open fails with `-32002` (resource not found), and so does a load, resume, or fork of a session that does not exist. A load or resume of a session another Caudra process has open fails with `-32001` (session in use). Connect to its [linked owner](/docs/serve/#linked-processes-experimental), close it there, or use [Move to server](/docs/serve/#take-over-a-session). A private TUI tab is absent from listings and answers as unknown while the TUI holds it. A new, load, resume, or fork of a session that runs on this machine, in a working directory that does not exist here, fails with `-32602` (invalid params) and `the directory <path> does not exist`. Caudra checks extra directories an editor asks for, but they grant nothing. A session reaches only its working directory.

When a session loads or resumes after Caudra stopped in the middle of its work, the `session/load` and `session/resume` responses carry `_meta.caudra.interrupted` with `main` (a turn was running), `tasks` (the task IDs of the main chat's tasks), and `resumed` (whether Caudra restarted them). When `resumed` is `true`, the tasks restarted as the session opened, and Caudra starts one run that resumes the cut-off turn as soon as the session is idle. A prompt that is already waiting runs first and resumes the turn in its own run. That run can start before the first response, which then leaves `interrupted` and `interruptionOpen` out. When `resumed` is `false`, as with `resume_interrupted = "ask"` or `"off"`, nothing restarted, and the next prompt starts a new turn that is told what was cut off. A session opened over ACP has no one to ask, so `ask` works like `off`.

Only the first response after the session opens carries `interrupted`, and only until a run starts, so the first client to load or resume the session is the one told. Until a run starts, every `session/load` and `session/resume` response also carries `_meta.caudra.interruptionOpen: true`, whether or not it was the one told. Once a run starts, prompted or not, later responses leave the key out, and every connection attached to the session gets the `_caudra/interruption/ended` notification. A client that gets it while its load or resume of the session is still unanswered should treat the interruption as ended, whatever that answer says. A client that shows what was cut off should show it only while its latest load carries `interruptionOpen`.

A client that opens a session for another client to show, as `caudra serve` does when it takes a session over, sends `_meta.caudra.leaveInterrupted: true` on its `session/resume`. That response then leaves `interrupted` out, and the next load or resume of the session carries it instead. Under `auto`, that resume also holds the automatic resume, so what was cut off stays open until a client's prompt starts a run. See [Resuming after a restart](/docs/sessions/#resuming-after-a-restart).

### Following a session

A linked TUI shares its live session through [native session controls](#native-session-controls-experimental). Load it through its owner to read the conversation and send prompts or answers without taking ownership. The [link controls](/docs/serve/#link-a-tui) set which tabs and actions the owner shares. [Move to server](/docs/serve/#take-over-a-session) instead asks the TUI to release a public session so the server can own it. Once the TUI starts closing the tab, for a move or as it exits, work sent to the session fails with `session ended`.

Another TUI can open a linked session in a [remote tab](/docs/serve/#attach-a-tui-to-a-session). The session then runs only its host's Lua, never the Lua of the TUI that attached. The host runs a fork that a remote tab asks for. `caudra acp` refuses such a fork, because it has no front end to open the fork in.

The model-written session name reaches the editor as a `session_info_update`. Loading, resuming, or forking a named session that is not open yet sends its stored title and last-update time right after the response. With a single editor connected, loading or resuming a session it already has open sends no title, because the editor got the title when the session opened or was named. Where several clients share a session, loading it sends its latest title and last-update time, and so does resuming it from a client that does not have it open yet.

MCP servers the editor passes on `session/new` and `session/load` join the servers from `mcp.toml`. Caudra connects to stdio and HTTP servers and drops other transports with a warning. Approve project MCP startup trust through `/mcp` in the TUI first. ACP returns a session error that says what to do, rather than silently leaving out a parked server.

Plan mode in ACP uses the same state-directory plan files as the TUI and the SDK (`…/projects/<project-id>/plans/<slug>.md`). A session keeps one plan across mode switches, so returning to plan revises the same document.

### Observing a session (experimental)

`_caudra/session/observe` shows a session without controlling it. It takes `sessionId`, and optionally `commission`, a `com_` id. Caudra replays the conversation, then sends the session's updates live while it runs here. The answer is `{sessionId, live, commission, spans}`. `live` is `false` for a session that does not run here. Caudra then reads it from storage and sends nothing more. Observing never starts a session, resumes a cut-off turn, or takes its lease.

An observing connection is never asked a permission or a question. Caudra refuses its prompts, queue changes, cancels, setting changes, and answers with `invalid_request` and `data.kind: "observing"`. A `session/close` stops it observing, and a `session/load` attaches it as any other client. A session another process runs private fails with `data.kind: "private"`.

While a session works on a [commission](/docs/messaging/#commissions), every update it sends carries `_meta.caudra.commission`, and a replay marks the updates it worked on the same way. Each claim, resume, release, revoke, or finish of a commission sends `_caudra/commission/span` with `sessionId`, `commission`, `attempt`, `kind`, and `atMs`. With `commission`, an observer gets only that commission's markers and the updates that carry it, and `spans` lists its markers. Without it, an observer sees the whole conversation.

### Rewind, retry, and fork (experimental)

A rewind takes the `messageId` from the prompt's `user_message_chunk`. A client can choose that ID in `_meta.caudra.messageId` when sending the prompt, so it can rewind before reloading. Use a Caudra message ID such as `msg_01k8zpx2scfn79y451pb1x9sfp` or the bare base58 form older clients sent. Other values, including `ses_` session IDs, fail with `invalid_params`. A [resent prompt](#prompts-cancellation-and-steering) with the same message ID does not run again. An explicit `_caudra/session/retry` can reuse the ID of the prompt it rewinds.

| Method | What it does |
| --- | --- |
| `_caudra/session/rewind` | Takes `sessionId` and `messageId`. Moves the conversation of a session this connection has open back to before that prompt, as a [conversation revert](/docs/sessions/#conversation-revert) in the TUI does, and answers `{"prompt": […]}`, the prompt as content blocks for the client to edit and send again. Text, images, and PDFs come back as they were sent, each PDF read back from the media store. A line that only mentions a file in the session's directory comes back as a `resource_link` to that file. A linked PDF comes back as the link and the PDF, and sending both again attaches the file once |
| `_caudra/session/retry` | Takes `sessionId`, and optionally `prompt` and `_meta`. Rewinds to before the last prompt you wrote and runs it again, or runs `prompt` in its place. `_meta` takes what a `session/prompt` takes, so `_meta.caudra.messageId` names the new message. Caudra answers it as it answers `session/prompt`, when the new turn ends |
| `_caudra/session/fork` | Takes the `session/fork` params and either `messageId` or `at`. Forks the stored session as `session/fork` does, and answers as it does, but the new session stops before that prompt, as [**Fork here**](/docs/sessions/#fork-boundaries) on a prompt does in the TUI. With `at`, the new session holds what a [revert at that anchor](#revert-at-an-anchor) keeps |

A rewind leaves the files as they are. The messages after the prompt stay stored, as they do after a conversation revert. Before the rewind answers, every connection attached to the session, the one that sent the rewind included, gets a [boundary](#shared-native-queues-and-boundaries) and `_caudra/session/rewound` with its `sessionId` and `messageId`. The boundary usually arrives first, so handle them in either order. Drop that prompt and what came after it from the view, then load the session again to see the rewound conversation. A rewind while a turn runs, or while a permission prompt or a question waits for an answer, fails with `invalid_request`, and so does one while another session in the same directory runs a turn. A `messageId` that names no prompt of the conversation fails with `invalid_params`, for a rewind and a fork alike.

A retry also sends `_caudra/session/rewound` and the boundary, so every connection, including the one that sent the retry, loads the session again to see the prompt it runs. No other prompt can start a turn between the rewind and the new turn. A prompt sent meanwhile steers, waits in the queue, or is refused, as it would during any turn. A retry fails with `invalid_request` while a turn runs, while a permission prompt or a question waits for an answer, while prompts wait in the queue, when the conversation has no prompt yet, and when `prompt` is `/compact`.

### Side questions (experimental)

A side question asks about a session's conversation without adding to it, as `/btw` does in the TUI. The answer runs beside any running turn, with read-only tools, and never enters the transcript. The table describes sessions started by ACP. Shared native sessions use the [native BTW controls](#native-session-controls-experimental) below.

| Method | What it does |
| --- | --- |
| `_caudra/btw/ask` | Takes `sessionId`, `question`, and optionally `newThread`, `clarify`, `catchUp`, `summarize`, or `suggest`. Answers `{"asideId", "runId"}` at once, then streams the answer as notifications. A follow-up continues the earlier questions and answers while the conversation has not moved. Once it has moved, the side conversation starts again from the conversation as it stands and quotes the earlier side questions, as the TUI does. `newThread: true` starts it again without them |
| `_caudra/btw/cancel` | Takes `sessionId`, and optionally `runId`. Stops the side question being answered and answers `{"cancelled": true}`, or `{"cancelled": false}` when none was running. With `runId`, it stops only that run |

Every connection attached to the session gets each notification, whichever connection asked. Each one carries `sessionId`, `asideId`, and:

- `runId`, the number `_caudra/btw/cancel` takes. `asideId` is the same number as a string.
- `threadId`, the side conversation the question continues. Starting the side conversation again gives it a new id.
- `controller`, the `{id, label}` of the connection that asked. The label is the name the server gives that connection. In [`caudra serve`](/docs/serve/), it is the name the signed-in device has under Devices. A client that connects to `caudra acp` directly is `ACP` and its connection number. Caudra keeps it in memory only.

`_caudra/btw/started` also carries the `question`. Then `_caudra/btw/update` carries one step of the answer: `{"type": "text", "text"}`, `{"type": "thinking", "text"}`, or `{"type": "tool", "toolCallId", "tool", "status", "summary"}`, where `status` is `running`, `completed`, or `failed`. Beside those steps, `_caudra/btw/update` also carries `{"type": "session", "update"}`, where `update` is the `session/update` a turn would send for the same step: an `agent_message_chunk`, `agent_thought_chunk`, `tool_call`, or `tool_call_update`, with its `messageId` and `_meta.caudra` fields. A client can draw the answer with the same code it uses for a turn. A large tool output in it is [paged](#bounded-output-pages) with the session's `sessionId` and the call's `toolCallId`. The answer ends with `_caudra/btw/ended`, which also carries `outcome` (`answered`, `cancelled`, or `failed`), the `answer` text when answered, the `error` when failed, and the [`suggestion`](#suggested-answers) when a `suggest` ask got one. A tool call that needs approval asks through `session/request_permission`, as a turn's calls do. The session's usage counts the side question's requests.

For live tool output, annotations, batch and code progress, and decisions, `_caudra/btw/update` carries `{"type": "event", "notification"}`. A running call's output comes only this way, as a `shellOutput` event, with no `session` step that repeats it. `notification` has the same fields as the params of `_caudra/event`. Its `runId` names the side question's run, not a turn in the main chat. Apply it only to the answer named by `asideId`. Clients ignore steps with a `type` they do not know.

One side question runs at a time per session, and a second fails with `invalid_request`: `a side question is still being answered`. A side question reuses the request settings the session bound last. The session binds them when it opens, so a side question works before the first prompt. An empty question, or one over 64 KiB, fails with `invalid_params`.

A `question` that starts with the name of a [custom command](#slash-commands), such as `/project:review src/lib.rs`, asks that command's text with the arguments filled in, as `/btw` does in the TUI. The notifications show the line as typed.

`catchUp: {"focus"}` asks for a summary of the conversation so far, as `/catchup` does in the TUI. `focus` is optional and narrows the summary to a topic. Send it with an empty `question`. With `newThread: true`, the side conversation starts again before the catch-up runs. A non-empty `question`, `clarify` beside `catchUp`, or a `focus` over 64 KiB fails with `invalid_params`. A session with nothing to catch up on yet fails with `invalid_request`: `there is nothing to catch up on yet`. Sessions that take it list `btw/catchUp` in their features.

`clarify: {"context"}` asks about a question form that waits for an answer, as **Ask about this** does in the [web UI](/docs/serve/#chat). `context` is the form as the client shows it, with its questions and choices. The model answers with that form in view, and the notifications carry `clarifying: true`. Each ask with `clarify` continues one clarifying thread per conversation, kept apart from the other side questions. `newThread` has no effect beside `clarify`, so a client cannot start a fresh clarifying thread. An empty `context`, one over 64 KiB, or `clarify` in a session that does not list `btw/clarify` fails with `invalid_params`. Sessions list `btw/clarify` in their features only when they send their questions as `_caudra/question`. A session a TUI tab holds does, and so does a session started by a client that sets [`caudra/nativeQuestions`](#permissions-and-questions).

`summarize: {"target"}` asks the side conversation for a summary, as `Ctrl+S` does in the TUI's `/btw` window. With `target: "chat"`, the answer is a message that stands on its own, worded as the user's message to the agent. With `target: "plan"`, it is instructions for revising the plan that waits for approval. Send it with an empty `question`. A `question`, `catchUp`, `clarify`, `suggest`, or `newThread: true` beside it fails with `invalid_params`. Sessions that take it list `btw/summarize` in their features.

#### Suggested answers

`suggest: true` beside `clarify` asks for answers to the waiting question form, in the clarifying thread. `clarify.questions` lists the form's questions in the order `context` numbers them, each as `{"labels", "multiple", "typed"}`: the option labels in the form's order, whether more than one may be picked, and whether the question takes a typed answer. Caudra checks the reply against those questions. When it does not match, Caudra asks once more in the same thread and says what was wrong. A reply that matches ends with `_caudra/btw/ended` carrying `suggestion`:

```json
{"answers": [{"question": 1, "pick": ["eu"]}], "why": "The deploy already runs in eu."}
```

In each answer, `question` is the question's number, counting from 1. `pick` holds offered labels, and `custom` holds a typed answer. `why` is optional. A reply that never matches ends `answered` without `suggestion`, and its `answer` text is still there to show or copy. Send `suggest` with an empty `question` and without `catchUp`. `suggest` without `clarify.questions` fails with `invalid_params`, and so does a form with over 64 questions, over 64 options to one question, or over 64 KiB of labels. Sessions list `btw/suggest` wherever they list `btw/clarify`.

### Token estimates (experimental)

Sessions that list `tokens/estimate` in their features take `_caudra/tokens/estimate`, with `sessionId` and `items`. Each item is an array of the content blocks one part of a prompt would send, such as a quote or an image. The answer is `{"tokens", "total"}`. `tokens` has one count per item, in order, and `total` adds them up. Caudra reads each item as a prompt reads it, so a quote counts the `--- uri ---` line it is sent under, an image counts by its size in pixels, and a PDF counts by its pages. Counts use the o200k encoding, scaled for the session's model by what its provider billed. Treat them as estimates. An item with a `resource_link` counts as `null`, because the agent reads the linked file itself, and so does a block the prompt cannot read. A request with more than 64 items, or more than 8 MiB of text and base64, fails with `invalid_params`.

### Changed files (experimental)

| Method | What it does |
| --- | --- |
| `_caudra/session/changes` | Takes `sessionId`, and optionally `cursor` or `messageId`. Answers `{"source", "turns", "nextCursor"}`: the turns that changed files, oldest first, 50 per page. Each turn has the `messageId` of the prompt that started it, its `files` with `path`, `kind` (`added`, `modified`, or `deleted`), `additions`, and `deletions`, the count of `omittedFiles` past 500, and `mayMissEdits`. Pass `nextCursor` back as `cursor` for the next page. It is left out on the last page. With `messageId`, the answer holds only that turn |
| `_caudra/session/changes/diff` | Takes `sessionId`, `messageId`, and `path`. Answers `{"source", "path", "kind", "edits", "truncated"}`, with one entry in `edits` for each edit that turn made to the file, in order. An entry of `type: "shown"` has the edit's `before` and `after` text and its `structure`, plus an `excerpt` when the texts hold only the lines around each change. An edit that would take the reply past 256 KiB of text is `type: "tooLarge"` |
| `_caudra/diff` | Takes one edit as `path`, `before`, and `after`, or as a unified `patch`. Answers `{"before", "after", "structure"}`, with an `excerpt` for a patch. An edit over 256 KiB fails with `invalid_params` |

`structure` has the shape the [Workbench API](/docs/serve/#workbench-api-experimental) describes. The two session methods read the session as saved. `source` is `toolOutputs`, because the list comes from the results that file edit tools saved, including those inside `batch`. A shell command, a task, or a `code` snippet can change files without saying which, so a turn that ran one has `mayMissEdits: true` and appears in the list even when it shows no files. A `messageId` that names no prompt of the session fails with `invalid_params`, and so does a diff of a path that turn did not edit.

`unreportedBy`, when present, counts by tool name the calls that ran and could change files without reporting which, such as `[{"tool": "shell", "count": 2}]`. Refused, rejected and cancelled calls are left out, as are failed file edits. A `batch` counts its successful children, including children that finished before the batch was cancelled. A shell command is counted even when it only read files, because the session does not save how its command was classified. The counts do not mean that these calls changed files.

When `mayMissEdits` is true, new servers always include `unreportedBy`. An empty array means no unreported calls were counted, so clients should show no extra notice. If the field is absent, clients can use a generic explanation for older servers. Turns with no listed files need no notice either.

### Editor saves (experimental)

A client that shows files in editors sets `clientCapabilities._meta["caudra/editorSaves"]: true` in `initialize`. Before a `drawing` or `sheet` call reads or writes a file, Caudra sends `_caudra/editor/save` with `{sessionId, paths, named, file}` to every connection that set the flag, whether or not it follows the calling session. A hub's connection is asked only while remote control is on and not paused, and only when its roots hold every path. `named` is the path the call names, with no link resolved, and `file` is where it leads. `paths` holds both, and the copy a `sheet` call writes when it writes one. Answer with `{}` once each editor of one of those paths has saved its edits, whether the save succeeded or not. The call waits up to 2 seconds for every connection asked, then goes on. A write still refuses to replace a version of the file that the call did not read.

### App tabs (experimental)

A client that can show an [app's UI](/docs/apps/#app-uis) sets `clientCapabilities._meta["caudra/appsOpen"]: true` in `initialize`. When a `code` snippet calls `apps.open(name)`, Caudra sends the notification `_caudra/apps/open` with `{name}` to each connection attached to the calling session that set the flag. `apps.open` answers how many connections it reached. Caudra sends it only while `experimental.apps` is on, and only for an installed app that has a UI.

### MCP resources (experimental)

| Method | What it does |
| --- | --- |
| `_caudra/mcp/resources` | Takes `sessionId`. Answers `{"servers", "connecting"}`: for each of the session's MCP servers that offers resources, its `server` name, up to 500 `resources` with `uri`, `name`, and optionally `title`, `description`, `mimeType`, and `size`, its resource `templates`, and `truncated` when it listed more. `connecting` is `true` while a server is still starting |
| `_caudra/mcp/resource/read` | Takes `sessionId`, `server`, and `uri`. Reads the resource and answers `{"contents", "truncated"}`. Each content has `type` (`text` or `blob`), `uri`, optionally `mimeType`, and its `text`, or a blob's base64 `data`. Text stops at 256 KiB in total and blob data at 1 MiB in total. A blob past that comes without `data` |

A read is the user's own, as an `@server:uri` mention in the TUI is, so it asks no approval. The `uri` must be one the server lists or one its templates match, or the read fails with `invalid_params`. A session without MCP servers lists none and fails a read with `invalid_request`.

### Change request text (experimental)

| Method | What it does |
| --- | --- |
| `_caudra/changeRequest/compose` | Takes `sessionId`, `base`, `head`, `noun`, and optionally `template`. Answers `{"title", "body"}`, a title and Markdown description for a change request that proposes `head` for `base`, written by the session's model from the commits, the diffstat, and the diff between them. `noun` names the kind of change request, such as `pull request` or `merge request`. `template` is a description template for the model to follow |

This is how the [web UI](/docs/integrations/#create-a-pull-request) fills in a new pull request. Git reads the branches in the session's directory. A branch that is not there resolves to a remote's branch of that name, `origin` first. The model reads at most 20 KiB of commit messages, 20 KiB of diffstat, 60 KiB of diff, and 8 KiB of template, and Caudra marks each part it cut. Like a [side question](#side-questions-experimental), the request never enters the transcript, and its spend counts toward the session's with the purpose `change_request`. `$/cancel_request` naming the request stops the model and Git, and the request fails with `request_cancelled` (`-32800`). Closing the session stops it too.

A request fails with `invalid_params` and one of these messages:

- `That branch name cannot be used`: `base` or `head` is empty, longer than 256 bytes, starts with `-`, or holds whitespace or a control character.
- `Name the kind of change request, such as pull request`: `noun` is blank, longer than 64 characters, or holds a control character.
- `The template is over 64 KiB`.
- `There is no branch here named <name>`.

It fails with `invalid_request` and one of these:

- `The head branch has no commits that the base branch lacks`.
- `Git could not read the changes: <reason>`.
- `The model did not answer with a title and description`.
- `Only a session that runs on this machine can generate the text`.
- `This session cannot record what generating the text would spend`.

A provider error fails it as a turn's would, as [Errors](#errors) describes. Sessions list `changeRequestCompose` in `_meta.caudra.features` only when they can run it.

### Native session controls (experimental)

An ACP host can expose an existing native session through its own controller. Clients load that session by its existing id and share the owner's live conversation, queue, permissions, and questions. The owner still saves the session and controls its lifetime. Closing the session or disconnecting detaches that connection without stopping the native owner or another controller's work. Prompts it queued stay in the queue and run in their turn.

Read `_meta.caudra.features` on the session's new, load, resume, or fork response before offering a control. It lists the controls that session supports, rather than everything the ACP server knows. An unsupported control fails with `invalid_request` rather than succeeding without doing anything. A control can also be refused because the session is busy, its target ended, or its runtime is unavailable.

Sessions that `caudra acp` starts offer some of these controls too. They always offer `autopilot`, `session/revert`, and `session/unrevert`. With `experimental.hooks` on, they offer `hooks` and run [hooks](/docs/hooks/) as [SDK sessions](/docs/headless/#hooks) do. While autopilot is engaged, the client still gets each permission prompt. When autopilot answers first, the client gets `$/cancel_request` for the prompt and a `_caudra/permission/resolved` with `by: "autopilot"`.

Every request below takes `sessionId`. A `?` marks an optional field. Hook, goal, and autopilot actions go inside a `request` object.

| Method | Other params | Result |
| --- | --- | --- |
| `_caudra/hooks/control` | `request: {action, ...}` from the hook table below | `{kind, detail?}`, with `kind` such as `hooks`, `hook`, `firings`, or `controls` |
| `_caudra/goal/control` | `request: {action: "set", condition}`, `{action: "clear"}`, or `{action: "setContinuationLimit", limit}` | Set returns `{status: "started", runId}`, `{status: "pending"}`, or `{status: "refused", reason, detail}`. Clear returns `{cleared}`, the condition of the active goal or finished result it removed, or `null` when neither existed. Setting the limit returns `{}` |
| `_caudra/autopilot/control` | `request: {action: "engage", goal?}` or `{action: "stop"}` | `{engaged, goal}`, where `goal` is a goal-admission result or `null` |
| `_caudra/session/revert` | `itemId` or [`at`](#revert-at-an-anchor), `mode: "conversation" \| "files" \| "both"` | `{status}`, one of `applied`, `rewound`, `preview`, `unchanged`, or `refused`. A preview is not an applied revert. A refusal is `{status: "refused", reason, detail}`, as [Revert and unrevert](#revert-and-unrevert) describes |
| `_caudra/session/unrevert` | None | The same status shape as revert |
| `_caudra/session/implementPlan` | `clearContext?` | Implements the plan the session finished in Plan, as the TUI's **Plan complete** form does, and switches the session to Build. Without `clearContext`, the plan runs in this session, and the answer is `{}` once the run is queued. With `clearContext: true`, the plan starts in a new session, and the answer is `{sessionId, warning?}`, where `warning` says what of the plan did not reach the new session. With no plan waiting, it fails with `invalid_request` and `data.kind: "noPlan"` |
| `_caudra/session/liveSwitch` | `taskId?`, `model?`, `thinking?` | `{}`. At least one setting is required. Without `taskId`, it targets the main conversation. A running task takes the change at its next request, and a stopped task keeps it for its next continuation |
| `_caudra/session/retryNow` | `taskId?` | `{}`. Wakes the target conversation's current retry delay, rather than sending its last prompt again |
| `_caudra/session/cancel` | `_meta: {caudra: {runId}}` | `_meta.caudra.cancel` is `{status: "cancelled", runId}`, `{status: "stale", currentRunId}`, `{status: "notIssued"}`, or `{status: "idle"}`. A stale id never cancels a later run. An id the owner has handed out but not started yet is answered `cancelled`, and that run starts cancelled. An id the owner has not handed out is answered `notIssued` and cancels nothing, so it never stops the run that takes that id later |
| `_caudra/btw/ask` | `question`, `taskId?`, `newThread?`, `clarify?`, `catchUp?`, `summarize?`, `suggest?` | `{asideId, runId}`. The native owner chooses the conversation or task context |
| `_caudra/btw/cancel` | `runId?` | `{cancelled}`. With `runId`, it stops only that run, so a late stop cannot cancel its replacement. Without it, it stops the last side question a client asked in the session |

A plan waits from the end of the run that wrote it in Plan until the next prompt, a switch out of Plan, its implementation, a revert, or a move to another directory or prompt profile. A `clearContext` request that fails leaves the session in Plan with its plan waiting. ACP sends no update for the wait. `caudra serve` reports it as the `{"blocked": "plan"}` [session status](/docs/serve/#session-status). A restart of the host forgets it.

Every connection attached to a native session gets the same `_caudra/btw/started`, `_caudra/btw/update`, and `_caudra/btw/ended` notifications as above for every side question the owner runs. That includes questions asked in the TUI or by another connection. `controller` is left out when the question was asked in the TUI, and the notifications can also carry:

- `taskId`, the task whose conversation the question reads. It is left out for the main conversation.
- `clarifying: true` when the question asks about a question form waiting for an answer, asked in the TUI or with `clarify`. A client continues that thread only by asking with `clarify` again.

The owner runs one side question at a time. An ask while one runs fails with `invalid_request`: `a side question is still being answered`. So when two clients ask at once, only the first question runs, and the TUI keeps nothing of the refused one. Either client can stop the running question with its `runId`, and every client then gets `_caudra/btw/ended` with `outcome: "cancelled"`.

| Hook `request.action` | Other request fields |
| --- | --- |
| `list` | None |
| `arm` | `name`, `spec?`, `args?` |
| `disarm` | `name` |
| `history` | `name?`, `limit?` |
| `pause`, `resume` | None |

These action objects reject unknown fields. `arm` without `spec` arms a hook the session registered, and with one registers it, in the shape the [`hook_arm` control](/docs/headless/#hook-controls) takes. Arming uses a manual origin and follows the session's [permissions](/docs/hooks/#permissions). When the mode and rules leave it to a person and nobody approved the same registration before, the session sends `session/request_permission` with the whole registration in `rawInput` and arms the hook only once it is allowed. Plan mode and a deny rule refuse it without asking. A hook stopped for approval lists with an `availability` of kind `needs_approval` and its `reason`. History stays within the attached session. Response `detail` keeps the native snapshot's field names. Hook errors retain their typed error in `error.data.error`.

A native fork is offered only when the owner can create and retain the child session. It uses the owner's live history rather than a saved copy of the parent. Keep the same `cwd` and pass no new MCP servers or additional directories. The fork response supplies the child's id. Its `_meta.caudra.fork` holds `{draft, warning, loadRequired: true}`, so load the child before prompting. Detaching the parent does not detach the child.

#### Goal and autopilot state

Structured clients whose session lists `goal/state` receive `_meta.caudra.goalState` on new, load, resume, and fork responses, including attachments to a TUI-owned session. Live sessions returned by `session/list` carry it too. Its shape is `{revision, goal, autopilot}`. `goal` is `null` when no goal is active or retained as a finished result. Otherwise it contains:

| Field | Value |
| --- | --- |
| `number` | The session's goal number |
| `condition` | The goal's completion condition |
| `phase` | `idle`, `running`, `checking`, `waiting`, `stalled`, or `finished` |
| `evaluations` | Number of completed evaluations |
| `lastVerdict` | `not_met`, `met`, `impossible`, or `null` before an evaluation |
| `lastReason` | The last evaluator reason, or `null` |
| `kickoffPending` | Whether the goal still awaits its first run |
| `setAtMs` | When the goal was set, in Unix milliseconds |

`autopilot` is `{engaged, ownsGoal}`, both booleans. `idle` means the session keeps the goal but no run pursues it; `running` means a run is working on it. A pending kickoff or a goal waiting for background work or an outside change has phase `waiting`. A finished goal keeps its condition and verdict until replaced or cleared. Clear returns the removed condition for a finished result too, so a client showing `finished` can report that the result was dismissed.

The `_caudra/goal/state` notification carries `{sessionId, revision, goal, autopilot}` with the same complete state. `revision` is an unsigned integer that increases with changes for the lifetime of the process holding the session. Keep the higher revision, whether it came from metadata or a notification, so a late response cannot overwrite newer state. A process restart may reset it; a reload replaces the client's session state.

Changes made in the web UI, the TUI, or by autopilot use this notification, including evaluation results and automatic stops. Clients do not need to infer state from `_caudra/event` status messages. Plain ACP clients receive neither this metadata nor these notifications.

A session loaded again reads its goal and autopilot from the owner or saved session. A pending kickoff or saved timed wait stays `waiting`; a stalled goal stays `stalled`. Other unfinished goals reopen as `idle`, including an interrupted evaluation. Stop, an evaluator failure, or a run limit also leaves a retained goal `idle` when nothing is scheduled.

#### Session notices

Structured clients whose session lists `session/notices` get the rows the TUI writes into a session as `_caudra/event` events of type `notice`. These cover goal checks and results, autopilot rows, model reroutes, credential switches, and reminders and messages Caudra added to the conversation. Each event has `kind`, `tone` (`info`, `success`, `warning`, `error`, or `autopilot`), and `text`. `observation: true` marks text the model was shown, whose first line is its title. A later notice with the same `slot` replaces the earlier row. Without a `slot`, show one row per `eventId`, even if two rows have the same text.

Live notices carry the run's `runId`, and a connection that attaches mid-turn gets each one once. A load replays the saved ones after the message they follow, with a `null` `runId`. Notices that only report a wait, such as a deferred goal check, are not saved.

#### Revert and unrevert

`_caudra/session/revert` works as a [conversation revert](/docs/sessions/#conversation-revert) or a [file revert](/docs/sessions/#file-revert) does in the TUI. A revert with `mode` `files` or `both` first answers `preview` and changes nothing. Send the same revert again to run it. The preview belongs to the session, so any attached client, or the TUI that owns the session, can confirm it. Only the first confirm runs. The next confirm finds nothing to run and is refused.

A turn that starts after the preview drops it, and the next confirm is refused with reason `files`. Another revert, an unrevert, or a rewind also drops the preview. Asking for the same revert after that previews it again.

A refusal leaves the conversation where it was, and only an `unsettled` one can have changed files. `detail` explains the refusal in words, or is `null`. `reason` is one of:

- `busy`: a turn runs, a permission prompt or a question waits for an answer, or a cancel is still stopping a turn. So does another session in the same directory that runs a turn or is starting.
- `target`: the conversation cannot go back to `itemId` or `at`.
- `files`: the file half changed nothing, for example because of a conflict or missing records.
- `unsettled`: a file operation stopped part way. The session keeps the revert pending, and `_caudra/session/unrevert` puts back what it changed.
- `history`: Caudra could not read the stored conversation.

#### Revert at an anchor

A client with [structured output](#structured-output-experimental) finds `session/revertAt` in a session's features when that session offers `session/revert`. Such a session takes `at` in place of `itemId` on `_caudra/session/revert`, and in place of `messageId` on `_caudra/session/fork`. Passing both, or neither, fails with `invalid_params`. `at` names a row of the conversation by the ids a load replays, in one of these shapes:

| `at` | Keeps |
| --- | --- |
| `{"messageId", "role": "user"}` | What came before that prompt, as a rewind does. A fork drafts the prompt |
| `{"messageId", "role": "agent"}` | The reply up to its last text. Tool calls the reply made after that text are dropped |
| `{"messageId", "role": "thought", "part"}` | The reply up to the end of its thinking run `part`, the `<n>` in the run's `<message id>:thought:<n>` |
| `{"toolCallId"}` | The reply up to that tool call and its result, along with the results of the calls made beside it. The call must have its own result, and so must every call made beside it |

`role` takes `part` only when it is `thought`, and a message never goes with `toolCallId`. Any other shape fails with `invalid_params`. An anchor resolves only among the rows a load replays, the conversation as it stands now.

A revert is refused with reason `target`, and a fork fails with `invalid_params`, when the conversation has nothing to go back to at the anchor:

- No row of the conversation has that `messageId` and `role`, or the message has no thinking run `part`.
- No call has that `toolCallId`, or more than one call has it.
- The call, or a call made beside it, has no result yet.

When Caudra cannot read the stored conversation, a revert is refused with reason `history`, and a fork fails with `internal_error`.

Such a session also carries `_meta.caudra.pendingRevert` on its new, load, resume, and fork responses: `true` while a revert waits that `_caudra/session/unrevert` can undo, and `false` otherwise. Each time that changes, every connection attached to the session with structured output gets `_caudra/session/revertPending` with `sessionId` and `pending`. A revert or a rewind sets it. An unrevert clears it, and so does a prompt that starts a new turn. A revert or unrevert that fails to save leaves it as it was.

### Shared native queues and boundaries

A shared session's [prompt queue](#prompt-queue-experimental) is its owner's queue, so the TUI and every attached client list and change the same entries. Native queue admission keeps the prepared attachments and command context. If a native restart cannot keep that prepared content, a notice names the prompt so it can be resubmitted. Controller ids and labels identify live submissions and echoes. Caudra does not keep them across process restarts.

Both `session/cancel` and `_caudra/session/cancel` accept `_meta.caudra.runId`, in sessions `caudra acp` starts too. With it, the cancel reaches only that run, so one that arrives after its run ended never reaches the next one. Without it, native cancellation withdraws that controller's unconsumed prompts and cancels the current run. With it, the cancel withdraws them too when it stops a run that a prompt started. A disconnect leaves them queued, and a cancel from a later connection, a reconnect included, never withdraws them. In a shared native session, a cancel of the current run keeps what other controllers queued behind it, and the next of those prompts starts once the cancelled run ends. On an idle session, a cancel with `runId` stops no running work, so it never frees a waiting prompt. If the owner handed out the id for a run that has not started, that run starts cancelled, and it may be an automatic run rather than the waiting prompt's.

When a rewind, retry, revert, or move replaces a session's conversation, every attached client receives `_caudra/session/boundary` with `{sessionId, sequence, epoch, historyRevision, runId}`, the client that asked for it included. This holds in every session, whether the TUI, another client, or the client itself made the change. Clear the old live view and call `session/load` again. The connection receives no further live content until the new replay is attached, and until it loads, requests naming the session fail with `-32002`. `epoch` tracks history rewrites, not every native restart. A restart can advance `sequence` and `runId` without changing `epoch`. Once `/cd` or a worktree removal has moved the session to another directory, every later notice also carries `cwd`, the directory it works in now. Load the session from there. A connection that has not loaded since its last notice gets no second one. For a local session, the `session/load` result names the current directory in `_meta.caudra.cwd`. If the conversation changes again during replay, load is refused with `-32003` so the client can retry.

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

`session/set_config_option` answers with the full list. Caudra also sends a `config_option_update` whenever the options change: after a change from the editor, when discovery adds models, and when the agent moves the conversation to another provider's model because its own ran low on quota. A mode change also sends `current_mode_update`. In a session no TUI tab owns, a switch to `plan` waits for running tasks, shell jobs, and their reports to finish. Until then the session stays in its earlier mode, unless a Plan prompt sent with `stop` stops that work first. A client that sets [`caudra/planChoice`](#prompt-queue-experimental) also learns which mode stays in force. Its `current_mode_update` carries `_meta.caudra.inForce`, such as `build`, and the next update without the field means the mode in its `currentModeId` is now in force. The `modes` in its `session/load` or `session/resume` response carry the same field, also when the session reopens with the switch still waiting. An update that would repeat the list the editor already has is not sent. An unknown option id or a value the option does not offer gets an `invalid_params` error that names it.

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

When two commands share a name, `compact` wins, then a skill, then an MCP prompt, then a custom command. A custom command carries `_meta.caudra.custom: true` in the list, so a client can also offer it in [side questions](#side-questions-experimental).

## Prompts, cancellation, and steering

To retry `session/prompt` after a disconnect, check for `promptRetry` in the session's `_meta.caudra.features`, then resend with the same `_meta.caudra.messageId` in that session. If the original is queued or running, both requests get its answer. The session keeps its latest 256 answers and returns the original result for those IDs. If only the session history still holds the message, the retry gets `stopReason: "end_turn"` without the original usage. None of these retries runs the prompt again.

Every prompt has an id. Caudra takes it from the request's `_meta.promptId` when that is a string and generates one otherwise. An id longer than 128 bytes is refused with an invalid-params error that names the limit. Every `session/update` the turn sends carries it in `_meta.caudra.promptId`, beside `controller`, the `{id, label}` of the connection that sent the prompt, and `runId`, the run that took the prompt in. The `user_message_chunk` that shows the prompt to other connections carries them too. The prompt response carries `_meta.caudra` with `promptId`, `durationMs`, and `usage`, the turn's token usage in full. A turn Caudra starts on its own, such as the one that reports a finished background task, answers no prompt, and its updates carry no `promptId`. A prompt sent while it runs waits for it to end. Caudra starts a turn of its own for a finished background task, a [message from another session](/docs/headless/#cross-session-messaging), a goal check-in, a hook, or to resume a turn a restart cut off. A prompt or steer that is waiting always starts first.

A `resource_link` block whose `file://` URI names a file in the session's working directory reaches the agent as an [@ mention](/docs/context/#mention-a-file-with) of that file does in the TUI. Caudra reads the file when the prompt is sent and puts its contents in the request ahead of the prompt. A link to a file outside the working directory, or to one that does not exist, fails with `invalid_params` and `a file resource link must name a file in the session's directory: <uri>`. A link to a directory, or with another scheme, reaches the agent as the text `[Resource: <uri>]`. A link to a PDF attaches the file, as a [PDF mention](/docs/context/#mention-a-file-with) does. A linked PDF that would take the prompt past the 16 MiB or page limits below reaches the model as a note, and the turn still starts.

A prompt takes text, images, embedded text resources, and PDFs. Caudra cannot pass any other embedded binary resource to the model. A prompt that carries one fails with `invalid_params` and `Caudra cannot pass a binary resource to the model: <MIME type>`, and no turn starts.

A PDF is a `resource` block whose `mimeType` is `application/pdf` and whose `blob` holds the file in base64. Caudra stores it in the media store and puts it in the request ahead of the prompt's text. A model that cannot read PDFs gets a note in its place with the file's name and page count. The PDFs in one prompt may total 16 MiB. A prompt over that fails with `invalid_params` and `this prompt's PDFs are too large to send`. The pages one request may carry depend on the model, as [`webfetch`](/docs/tools/#webfetch) describes, and fetched and attached PDFs share them. A prompt whose PDFs have more pages fails with `invalid_params` and `this prompt's PDFs have more pages than the model reads in one request`. Caudra counts a PDF's pages from the page objects in the file, or from its size when it cannot read them all, so the count can be higher than the real one.

A client that opted into structured output sees a prompt's PDFs as one more `user_message_chunk` with empty text, under the prompt's `messageId`. Its `_meta.caudra.documents` lists each PDF with `url`, `filename`, `page_count`, and `stored`. `stored` holds the file's `sha256` and `bytes`, and the [media endpoints](/docs/serve/#media-and-html-previews-experimental) serve the file by that hash. The list holds the PDFs sent in the prompt and the ones its resource links and `@` mentions attached. A `session/load` replay sends the chunk after the prompt's text. During a turn, Caudra sends it once the turn has stored the PDFs, after the echo, to every structured client, the prompter's included. Other clients do not receive that chunk.

The cancellation rules below describe sessions started by ACP. Shared native sessions use their owner's [run-fenced cancellation](#shared-native-queues-and-boundaries). The busy-session rule, steering, and the [prompt queue](#prompt-queue-experimental) work the same way in every session, a session a TUI tab runs included.

A second prompt to a busy session is refused with `invalid_request` (`-32600`), unless its turn was cancelled, or the prompt steers or waits in the [queue](#prompt-queue-experimental).

`session/cancel` ends the running turn with stop reason `cancelled`, and the prompt is answered exactly once:

- Permission prompts and questions still open in the editor are withdrawn with `$/cancel_request` and count as denied.
- Caudra waits up to 5 seconds for the agent to stop. If it has not stopped by then, calls still running are reported `failed` and the prompt is answered `cancelled` anyway.
- A cancel that arrives before the turn starts, or while it is settling, still answers `cancelled`.
- A prompt sent after `session/cancel`, before the cancelled prompt is answered, waits for that answer and then starts the next turn. Cancelling and prompting again at once is how editors such as Orca steer. Another `session/cancel` answers the waiting prompt `cancelled` too.
- A `session/cancel` sent while the session is idle never cancels a prompt sent after it.
- It ends autopilot and pauses the session's hooks. They stay paused until a client sends the hook control's `resume` action.

`$/cancel_request` naming a running `session/prompt` does the same as `session/cancel`. Naming a request still queued behind a session that is starting or closing removes it, and it fails with `request_cancelled` (`-32800`). Any other request runs to completion.

Caudra advertises `agentCapabilities._meta.caudra.steering: true`. A prompt sent with `_meta.caudra.delivery: "steer"` while a turn runs joins that turn instead of being refused:

- The agent reads it at its next step, as a message typed into the TUI while a turn runs does. A steer joins the running turn only when the turn reaches another step before it ends, and only in the mode the turn runs in.
- A steer the turn took is answered when that turn ends, with the same stop reason and `_meta.caudra.steeredInto` naming the turn's prompt id. When the turn is cancelled or fails, its steers end the same way.
- A steer the turn ended without taking stays in the queue and becomes the next turn, ahead of every queued prompt, as in the TUI. It is answered when that turn ends, without `steeredInto`. A cancel drops only the steers its own connection sent and answers them `cancelled`. Steers from other connections stay queued, and so do steers left when a profile switch ends the turn.
- A steer that a Plan choice queued, or that stopped the running work, is answered like a queued or interrupting prompt, without `steeredInto`.
- `/compact` cannot steer, and a steer sent after a cancel is refused.

A steer with no running turn is an ordinary prompt.

When several connections share a session, as in `caudra serve`, a prompt that starts a turn reaches the other connections as a `user_message_chunk` under its `messageId`. Caudra sends a steered or queued prompt the same way once a turn takes it in, and also sends it to the connection that sent it, so that connection can show the prompt at its place in the conversation. The echo carries the text and images the turn took, so an edit from any connection that reached the queue first shows in it.

### Prompt queue (experimental)

A prompt sent with `_meta.caudra.delivery: "queue"` while a turn runs waits in the session's queue for a turn of its own, as a prompt queued in the [TUI](/docs/queue/) does. With no running turn, it is an ordinary prompt. Each queued prompt is answered when its own turn ends. A prompt sent with `_meta.caudra.delivery: "interrupt"` stops the running turn and becomes the next turn, ahead of every queued prompt.

- When a turn ends, the next turn takes a waiting interrupt first, then a steer the turn did not take, then the queued prompts in order. Each queued prompt runs as a turn of its own, or, with `batch` delivery, the queued prompts run together in one turn, as the TUI's Together mode does.
- A turn that fails answers the prompts it took in with its error. Queued prompts keep waiting for the next turn.
- `session/cancel` drops the prompts its connection queued behind the cancelled run and answers each one `cancelled`. Prompts other connections queued stay, as [Shared native queues and boundaries](#shared-native-queues-and-boundaries) describes. A cancel whose `_meta.caudra.runId` names a turn Caudra started on its own stops only that turn, and the queued prompts run next. A prompt sent after the cancel waits for the next turn. `session/close` answers every prompt `cancelled`, except in a session a TUI tab runs, where it only detaches the connection. `$/cancel_request` naming a queued prompt removes it and answers only that one `cancelled`.
- A queued prompt stays in the queue when the connection that sent it closes, as when a browser tab reloads. Every connection still lists it, and it runs in its turn. This holds in a native session that an ACP host shares too.
- `/compact` sent while a turn runs waits in the `compact` lane. Its prompt is answered when the compaction ends, as [Slash commands](#slash-commands) describes. A compaction that fails answers it with an error.
- Resending a queued prompt with the same [`_meta.caudra.messageId`](#prompts-cancellation-and-steering) waits for its answer without adding another queue entry.

When the session is in Plan mode while work started outside Plan still runs, such as a Build turn or a subagent, the TUI asks a person whether a new prompt waits for that work or stops it. A client that sets `clientCapabilities._meta["caudra/planChoice"]: true` in `initialize` makes that choice itself with `_meta.caudra.planChoice` on `session/prompt`:

- `"queue"`: the prompt waits in the queue until the work started outside Plan and its reports finish, then runs in Plan, as **Queue in Plan** does.
- `"stop"`: the prompt stops the running work and runs in its place, as `delivery: "interrupt"` does. As in the TUI, this stops the session's background tasks and shells too.

In a session no TUI tab owns, a Plan prompt sent with `"stop"`, or one that starts after a stop failed, stops that work first. If the work does not stop, the prompt fails with `data.kind: "stopFailed"` and is not queued. Send it again to retry the stop. A prompt from such a client that needs the choice and lacks it fails with `invalid_request` and `data.kind: "planChoice"`, and nothing is queued. Ask the user, then send the prompt again with the choice. Any other value fails with `invalid_params`. Caudra ignores the field when the prompt needs no choice. A client that does not set the flag is never refused for it. Its Plan prompt that meets such work waits as with `queue`, whatever its `delivery`. So does one from a TUI tab linked to a `caudra serve` or headless session. Sessions that support the choice list `prompt/planChoice` in their features. A TUI tab linked to another Caudra process leaves it out, because the host may be an older build that drops the choice. On such a tab, a missing choice is never refused, and a prompt that carries one fails with `invalid_request`.

To stop the work a prompt waits for, send `session/cancel` without `runId`, or `_caudra/queue/admission` with `interrupt` on the waiting entry. The cancel also withdraws your waiting prompts. The admission keeps the prompt and runs it next. After a switch back to Build, the session refuses that admission for a Plan prompt still waiting. Delete it and send it again to run it in Build, or let it run in Plan when the work ends. An edit keeps it in Plan, and a held Plan prompt cannot be sent on while the session is in Build: `_caudra/queue/send` refuses it with `planChoice`. A waiting prompt blocks rewind and revert like any queued prompt. Work in a runtime that failed or is unavailable can never finish, so it never holds a prompt.

`_caudra/queue/list` takes `sessionId` and answers `{revision, delivery, items}`. The items come in the queue's own order, with the lanes mixed, so a client groups them by lane itself. Within a lane, the order is the order in which turns take the entries. Each item has `{id, messageId, lane, controller, summary, editing, mode, attachments}`:

- `messageId` is the id the prompt's message is saved under when it runs: the one its client named in `_meta.caudra.messageId`, or one Caudra picked. It can be `null`.
- `lane` is `submitted`, `queue`, `steer`, `interrupt`, `held`, or `compact`. A `held` entry is a prompt the session saved in its queue when it closed, or one a person held in the TUI. It runs only once it is sent again.
- `controller` is `{id, label}` for the client that queued the entry, or `null` for the owner itself.
- `summary` is the prompt's text, and `editing` is `true` while the entry is open in the TUI's editor.
- `mode` is `build` or `plan`, the mode the prompt runs in. It is `null` for a `/compact` entry and for a held prompt saved without a mode.
- `attachments` is `{images, documents, commits, mentions}`, how many of each the prompt carries. A held prompt the session saved when it closed counts only its images.

`delivery` is `separate` or `batch`. The methods below change an entry by its `id`. Each takes `sessionId` and the `expectedRevision` from the last listing.

| Method | Other params | What changes |
| --- | --- | --- |
| `_caudra/queue/edit` | `id`, `prompt`, optional `replaceAttachments` | Replaces the prompt's text and keeps its place, lane, mode, message id, and controller. The new text is read as `session/prompt` reads it, so the entry loses any command context it had unless the new text runs a command again. Without `replaceAttachments: true`, the images and documents in `prompt` replace the entry's, and a `prompt` with neither keeps the entry's. With it, the entry has exactly the images and documents in `prompt`. Either way, the entry keeps each commit and mention whose text is still in the new text. In a session another Caudra process hosts, the edit replaces the whole content, as with `replaceAttachments: true`, and keeps no commits |
| `_caudra/queue/remove` | `id` | Removes one entry and answers its `session/prompt` `cancelled` |
| `_caudra/queue/move` | `id`, `up` | Moves one entry up or down |
| `_caudra/queue/place` | `id`, `before` | Puts the entry right before the entry `before` names. With `before: null`, it goes to the end of its lane, ahead of the next waiting `/compact` |
| `_caudra/queue/admission` | `id`, `admission: "queue" \| "steer" \| "interrupt"` | Changes how the entry is admitted. `interrupt` stops the running turn and runs the entry next, as Replace does in the TUI |
| `_caudra/queue/send` | `id` | Sends a held entry on, as Send now does in the TUI. It waits in the `queue` lane, or starts a turn when the session is idle |
| `_caudra/queue/delivery` | `delivery: "separate" \| "batch"` | Chooses separate turns or a batch for the next turn |

`_caudra/queue/place` moves an entry only within its own lane. `before` must name an entry of the same lane, and the move may not pass a waiting `/compact`. Only `queue` and `steer` entries have an order a client changes, so placing a `held`, `interrupt`, or `compact` entry, or placing an entry before a held one, is refused with `otherLane`. Placing an entry where it already is answers `notApplied` without a `reason` and leaves the revision as it was.

`_caudra/queue/admission` with `interrupt` takes the entry out of the queue and puts it in the running turn's place, with a new `id`. The session checks first whether it can, so a refusal such as `closed`, `planChoice`, or `busy` leaves the entry where it waits and the running turn going. If the session refuses only after it took the entry, the entry goes back under its `id`, and the answer says why. It returns to the place it left, behind the entries that waited ahead of it and still wait, so it stays ahead of every `/compact` that waited behind it. When the session has stopped taking prompts, it goes into the `held` lane instead.

`_caudra/queue/get` takes `sessionId` and `id` and answers `{prompt}`, the entry's whole content as the content blocks `session/prompt` takes, images and documents included. Use it to fill an editor before an edit. `prompt` is `null` once the entry no longer waits. It changes nothing and takes no `expectedRevision`.

A change answers `{outcome, queue}` with the listing as it stands after the change. `outcome.status` is `applied`, `notApplied`, or `stale`:

- `stale` means `expectedRevision` is not the queue's revision. The answer includes `expectedRevision` and `actualRevision` and changes nothing. Reload the listing instead of retrying an old revision.
- `notApplied` means the session refused the change, and `reason` says why. Without `reason`, the change found nothing to do.

| `reason` | Meaning |
| --- | --- |
| `beingEdited` | The entry is open in the TUI's editor. The answer also has its `id` |
| `otherLane` | The entry, or the entry `before` names, waits in another lane, or the entry cannot change lanes this way |
| `crossesCompact` | The move would pass a waiting `/compact` |
| `gone` | The entry no longer waits in the queue |
| `planChoice` | The prompt's mode needs a choice between Plan and Build that only a person can make in the TUI |
| `notHeld` | `_caudra/queue/send` named an entry that is not held |
| `closed` | The session takes no more prompts |
| `busy` | The session is already stopping a run |

A session this connection does not have open fails with `-32002`. After every change to the queue's revision, every connection attached to the session with [structured output](#structured-output-experimental) gets `_caudra/queue/changed` with `sessionId` and the listing's fields, once per revision, and never one at a revision older than one it already got. That includes a turn taking an entry, a cancel dropping one, and every change a person makes in the TUI. A connection without structured output gets it only when a connection changes the queue, or a turn takes or drops a prompt that waited.

A session whose owner cannot place, send on, or read the whole of a queued prompt, such as one another Caudra process hosts, leaves `queue/place`, `queue/send`, `queue/content`, and `queue/replace` out of its features. There, `_caudra/queue/place`, `_caudra/queue/send`, and `_caudra/queue/get` fail with an unsupported-control error, and an `interrupt` admission can fail too.

## Turn updates

- **Message ids.** Every message and thought chunk carries a `messageId`, and so does every prompt chunk a load replays. A message keeps its id when the session is loaded later. Each run of thinking in a message gets `<message id>:thought:<n>`.
- **Tool calls.** Every tool call names its tool in `_meta.caudra.toolName`. A shell call's `rawOutput` is `{stdout, stderr, exitCode}`, beside the output as text. A write that replaces a file sends a diff of the whole old and new file. A call still running when its turn ends or is cancelled is reported `failed` with the text `Cancelled` before the prompt is answered.
- **Plans.** The agent's todo list is sent as a `plan` update. While the model writes a `todo_write` call, the plan grows by one entry each time an item is finished, and the stored list replaces it when the call completes. If the call fails, or its turn ends before the call runs, the client gets the last list a call stored, or an empty plan if no call in this process has stored one. Cancelled items are left out of the plan.
- **Usage.** A `usage_update` follows every model response, and every load, resume, or fork. It carries the context gauge and the session's spend so far, including side calls such as titles and compaction. After a load, the gauge is estimated from the stored conversation. The prompt response repeats the turn's usage in `usage` and in `_meta`.
- **Compaction and retries.** An editor that advertises `session.compaction` sees a `compaction_update` when compaction starts and when it completes, fails, or is cancelled. An editor that advertises `session.notices` gets a warning `notice` each time a provider request is retried. Other editors get neither. A loaded session does not replay past compactions.
- **Stop reasons.** A provider refusal or content filter ends the prompt with stop reason `refusal`.

## Structured output (experimental)

A client opts in with `clientCapabilities._meta["caudra/structuredOutput"]: 1` in `initialize`. The integer names version 1 of this experimental extension. Each connection negotiates it independently, including connections attached to the same session. Clients without it keep the existing ACP output.

Opted-in clients receive these fields under `_meta.caudra` on `tool_call` and `tool_call_update`:

| Field | Value |
| --- | --- |
| `output` | The structured tool result, such as `{"Diff":{"path":"a.rs","before":"old","after":"new","summary":"changed"}}`. The single outer key names the result variant. It is present when the tool supplies output, including a start preview and the final result. |
| `preview` | Decoded argument previews with `preview`, `size`, `body`, `roster`, `todos`, `patch`, `delegations`, and `complete`. A null field means no change. `body` and delegation prompts append text. Rosters, todo lists, and patches replace their previous values. Caudra never includes raw argument fragments. |
| `card` | `{collapsed, compact, write, row, live, label}`. `live` is `"script"`, `"markdown"`, or null. The other flags are booleans. The label names the current action. These hints use the TUI policy and the user's `ui.always_collapsed` settings, including read-only action entries. |
| `annotation` | The tool's annotation, or null to clear it. Shell start annotations include the ETA when available. |
| `resultTokens` | On a finished call, the estimated number of tokens its result costs the context, the same number as the `~N tokens` the TUI card shows. Absent when the card shows no estimate. |
| `structuredOnly` | `true` on an update that exists only to carry these fields. Clients without the capability never receive it. |

`session/load` restores `output` and `card` when the session saved a structured result, `annotation` as the live update sent it (null when the call had none), and `resultTokens` when the call had it. Older calls without a saved result keep their text, and calls saved before this release restore no `resultTokens`. The standard ACP `content` and `rawOutput` fields remain unchanged.

While a shell command runs, an opted-in client gets what it printed only from the [`shellOutput` event](#additional-events). It gets no `tool_call_update` that repeats the text printed so far. Clients without the capability keep getting those updates, and so do subagent calls shown as ACP subagent sessions or on the parent's transcript. The update that finishes the call is the same for every client.

### Extension features

The `initialize` answer to an opted-in client also carries `agentCapabilities._meta.caudra.features`, which names the server's baseline `_caudra` extensions. Clients that did not opt in get no list at initialization. For an open session, use `_meta.caudra.features` from its new, load, resume, or fork response instead. That list excludes controls its owner does not support and can add the native controls below. A missing feature means the client should hide that control.

| Feature | What it names |
| --- | --- |
| `queue` | The [prompt queue](#prompt-queue-experimental) and its `_caudra/queue/*` methods |
| `queue/messageId` | `messageId` on queued prompts, and steered and queued prompts sent back to the connection that sent them |
| `session/fork` | `_caudra/session/fork` |
| `session/rewind` | `_caudra/session/rewind` and `_caudra/session/rewound` |
| `session/retry` | `_caudra/session/retry` |
| `session/rename` | `_caudra/session/rename` and `_caudra/session/renamed` |
| `session/observe` | [`_caudra/session/observe`](#observing-a-session-experimental) and `_caudra/commission/span` |
| `session/list/arrangement` | `pinned`, `pinOrder`, and `archivedAt` on `session/list` entries, and its `archived` filter |
| `models/favorite` | `_caudra/models/favorite` and `favorite` in the [model catalog](#model-catalog) |
| `task/guide` | `_caudra/task/guide` |
| `task/queue` | The [task guidance queue](#task-guidance-queue-experimental) and its `_caudra/task/queue/*` methods, for a client that sets `caudra/taskQueue` |
| `task/list` | `_caudra/task/list` |
| `task/transcript` | `_caudra/task/transcript` |
| `task/background` | `_caudra/task/background`. Only sessions with background tasks list it |
| `task/output` | `_caudra/task/output` and the `taskOutput` event. Only sessions with background tasks list it |
| `shell/control` | `_caudra/shell/stop` and `_caudra/shell/background`. Only sessions with background tasks list it |
| `prompt/planChoice` | `_meta.caudra.planChoice` on `session/prompt`, for a client that sets `caudra/planChoice` |
| `session/implementPlan` | `_caudra/session/implementPlan`, for a client that sets `caudra/taskQueue` |
| `prompt/pdf` | PDFs in prompts, as `application/pdf` blob resources |
| `task/transcript/tail` | `from: "end"`, `prevCursor`, and `total` on `_caudra/task/transcript`, and the `task_transcript_saved` event |
| `btw` | [Side questions](#side-questions-experimental): `_caudra/btw/*` |
| `btw/shared` | `_caudra/btw/started`, and side question notifications sent to every attached connection with `runId`, `threadId`, and `controller`, plus `taskId` and `clarifying` on native sessions |
| `session/changes` | [Changed files](#changed-files-experimental): `_caudra/session/changes` and `_caudra/session/changes/diff` |
| `diff` | `_caudra/diff` for [changed files](#changed-files-experimental) |
| `mcp/resources` | [MCP resources](#mcp-resources-experimental): `_caudra/mcp/resources` and `_caudra/mcp/resource/read` |
| `changeRequestCompose` | [Change request text](#change-request-text-experimental): `_caudra/changeRequest/compose` |
| `session/new/model` | An explicit model spec in the new-session request's `_meta.caudra.model` |
| `hooks`, `goal`, `autopilot` | The corresponding [native control](#native-session-controls-experimental) method |
| `goal/state` | `_meta.caudra.goalState` and `_caudra/goal/state`, as [Goal and autopilot state](#goal-and-autopilot-state) describes. Only clients with structured output see it |
| `session/notices` | `notice` events, as [Session notices](#session-notices) describes. Only clients with structured output see it |
| `session/revert`, `session/unrevert` | Conversation and file restore controls |
| `session/revertAt` | `at` on `_caudra/session/revert` and `_caudra/session/fork`, `_meta.caudra.pendingRevert`, and `_caudra/session/revertPending`, as [Revert at an anchor](#revert-at-an-anchor) describes. Only clients with structured output see it |
| `session/liveSwitch`, `session/retryNow` | Change the active conversation's model or thinking, or wake its retry delay |
| `session/compact` | `/compact` through the session's supported compaction path |
| `session/cancel` | Run-fenced cancellation through `_caudra/session/cancel` |
| `queue/lanes` | The revisioned [queue listing](#prompt-queue-experimental), with lanes, admission, and batch delivery |
| `queue/details` | `mode` and `attachments` on each listed queue entry, and `replaceAttachments` on `_caudra/queue/edit` |
| `queue/place` | `_caudra/queue/place` |
| `queue/send` | `_caudra/queue/send` |
| `queue/replace` | `_caudra/queue/admission` with `interrupt` takes the entry over the running turn |
| `queue/content` | `_caudra/queue/get` |
| `btw/tasks` | Native side questions targeted at a task |
| `btw/newThread` | `newThread: true` on `_caudra/btw/ask`. Only sessions started by ACP list it |
| `btw/clarify` | `clarify` on `_caudra/btw/ask`, in a session that sends its questions as `_caudra/question` |
| `btw/catchUp` | `catchUp` on `_caudra/btw/ask`, and custom commands asked as side questions |
| `btw/summarize` | `summarize` on `_caudra/btw/ask` |
| `btw/suggest` | `suggest` and `clarify.questions` on `_caudra/btw/ask`, and `suggestion` on `_caudra/btw/ended`. Listed wherever `btw/clarify` is |

### Bounded output pages

A serialized output or preview above 256 KiB becomes `{"deferred":true,"bytes":524288,"handle":"opaque-snapshot-id"}`. The byte count measures its UTF-8 JSON before framing. `_caudra/tool/output` reads that snapshot with these parameters:

```json
{
  "sessionId": "session-id",
  "toolCallId": "call-id",
  "handle": "opaque-snapshot-id",
  "offset": 0,
  "limit": 65536
}
```

The result is `{handle, bytes, offset, nextOffset, text}`. Offsets are zero-based UTF-8 byte positions. `limit` is between 4 and 65536 bytes. A page ends at a character boundary. `nextOffset` is null on the last page. Concatenating `text` across pages reconstructs the JSON value.

Handles identify one snapshot. Live snapshots share a bounded cache of 64 entries and 64 MiB per session. Saved tool results remain readable after reload. For a page of one that is no longer cached, Caudra reads only that result from the saved session. An open session then caches it for the next pages. An expired live preview or a changed handle returns `invalid_params`. Reloading the call supplies its current result and handle. Paging requires the structured-output capability.

### Additional events

`_caudra/event` carries `{sessionId, runId, eventId?, event}`. These notifications go only to opted-in connections. They describe live activity and do not replay after reload, except decisions and the output of running shells, as the table says.

| Event | Shape of `event` |
| --- | --- |
| Shell live output | `{type: "shellOutput", toolCallId, tail, bytes, lines?}`. `tail` replaces the displayed tail. It holds at most the last 300 lines and 64 KiB of the output, with terminal escape sequences removed, including one the output cut short. When the 64 KiB limit cuts it, `tail` starts at the first line that begins within the limit, or mid-line when the last line alone is longer. `bytes` counts the accumulated text and `lines` its lines, so `lines` minus the lines of `tail` is how many lines the tail leaves out. Caudra holds the last 64 KiB of a running command's output, so past that `bytes` and `lines` count what it holds. A connection that attaches while the call runs gets the call's latest `shellOutput` after the run's updates. Caudra keeps the latest output of at most 64 running shells, background commands included, and drops the one that printed longest ago first. An observer of a commission gets the output of the calls that run while the session works on it. |
| Background shell output | `{type: "taskOutput", taskId, invocationId, toolCallId, subagentId?, state, tail, bytes}` while a background shell command runs, when its output changed, at most 4 times a second for each command. `toolCallId` is the call that started it, in the conversation of `subagentId`, or of the session itself when that is absent. `tail`, `bytes`, and `lines` work as in `shellOutput`. A connection that attaches while the command runs gets its latest `taskOutput`. The `taskOutput` of a subagent's command goes only to connections that see [subagent sessions with structured calls](#subagents-and-background-tasks). `runId` is `null`. |
| Tool annotation and shell ETA changes | `{type: "tool_annotation", id, annotation}`. An empty annotation clears it. |
| Decision activity | `{type: "decision", feature, label, mode, outcome, summary, details, anchor, screening?, chip, tone}` or `{type: "decision_pending" \| "decision_settled", feature, label, anchor, cause?, details?, phase?, chip?, tone?}`. `label` is the feature's configuration key, and `chip` is the TUI's chip text without its `◆` or trailing `…`. `tone` is `shadow`, `acted`, or `loud` on a decision, `pending` on a wait, and `quiet` on a settle whose chip stays. A settle without `chip` removes the wait. When a session loads, each saved decision replays with a `null` `runId` right after the update for the row it belongs to. `_meta.caudra.showDecisions` on new, load, resume, and fork responses carries the session's `ui.show_decisions` from when it opened. |
| Turn usage | `{type: "turnUsage", usage, costUsd, model, provider}` for each completed model response. The existing prompt response still reports the whole prompted turn. |
| Side-call usage | `{type: "model_usage", usage, cost, billing, provider, model, purpose, account?}`. |
| Thinking duration | `{type: "thinkingDuration", messageId, durationMs}` when a live thinking segment ends. |
| Compaction | `{type: "compacting"}` at start and `{type: "compaction_done"}` after the history changes. Standard ACP compaction updates still require `session.compaction`. |
| Queue consumption | `{type: "queue_item_consumed", id, text}`, `{type: "queue_batch_consumed", items}`, or `{type: "queue_drained"}`. |
| Task guidance | `{type: "task_guidance_queued", task_id, id, text, interrupt, superseded}`. |
| Task transcript saved | `{type: "task_transcript_saved", taskId, invocationId, messages}` after a running task saves its transcript, at most once a second for each run of the task. The last save of a run is always sent when the run ends, before its `_caudra/subagent/finished`. `messages` counts the saved messages, and `runId` is `null`. |
| Batch progress | `{type: "batch_progress", id, index, entry}`. The entry replaces one child. |
| Code progress | `{type: "code_progress", id, index, call}`. The call replaces one child. |
| Pending tool call | `{type: "tool_pending", id, name}` before its arguments or result are available. |
| Goal | `type` is `goal_evaluating`, `goal_evaluation`, `goal_finished`, `goal_deferred`, `goal_loop_cap`, `goal_stalled`, `goal_waiting`, `goal_turn_limit`, `goal_skipped`, `goal_evaluation_failed`, or `goal_cleared_after_error`. Fields carry the evaluation, verdict, reason, usage, retry delay, or limit that changed. |
| Autopilot | `{type: "autopilot", event, ...details}`. `event` is `engaged`, `deciding`, `decided`, `stood_down`, `settled`, `retrying`, `implement_plan`, `caveat`, or `ended`. |
| Hook | Sent by sessions that `caudra acp` starts, with `runId` `null`. `{type: "hook_fired", ...firing, absorbed?}` when a firing ends, with fields such as `fire_id`, `hook`, `trigger`, `status`, `reason`, and `error`. `absorbed` is the `fire_id` of an earlier skipped firing this one replaces. `{type: "hook_notice", hook, fire_id, text}` carries the text of a handler's `notify()`, the reason an arming was refused, or why a hook stopped until it is approved again. `fire_id` is `null` when no firing sent it. |
| Live settings | `{type: "settings_changed", model, thinking?}` or `{type: "model_rerouted", ...reroute}`. |
| Retry and nudge | `{type: "retry", attempt, message, delay_ms}` or `{type: "nudge", attempt, limit}`. |
| Automatic input | `{type: "injected", text, task_event?, peer_event?, automation_event?, autopilot_event?}`. |
| Missing change record | `{type: "unrecorded", gap, notice}`. File revert cannot undo the call named by `gap`. |
| Learning and memory | `{type: "learned", ...notice}`, `{type: "learner_activity", ...activity}`, or `{type: "memory_changed"}`. |
| Prompt progress | `{type: "prompt_progress", processed, total, cache}`. When a request whose last progress was below `total` stops prefilling, whether its answer starts, it restarts, fails, or is cancelled, one event with all three at `0` follows, and the request's later progress is dropped. A request whose last progress reached `total` sends none, because that event already shows the prefill finished. A subagent's progress arrives only on its child session. |
| Credentials restored | `{type: "auth_restored"}`. |

An event above 256 KiB uses the same deferred shape. Its `eventId` is the `toolCallId` for paging. Subagent status and background task notifications keep the existing [child-work capability](#subagents-and-background-tasks).

## Permissions and questions

Tool permission prompts arrive as `session/request_permission`. "Allow exact call for conversation" stores only the reviewed input and resources. ACP does not expose broad tool authority.

The `question` tool becomes a native form in an editor that supports ACP form elicitation. An editor without it that sets `clientCapabilities._meta["caudra/questionsViaPermission"]: true` gets a question with a single choice list as a `session/request_permission` instead, with the tool call id `interaction_<call id>` and one option per answer, `answer_0`, `answer_1`, and so on. The `openmausbot` client gets this too, matched by its `clientInfo.name`, because it used this convention before the flag existed. If the client supports neither, Caudra removes the tool and the model asks in plain text. URL-mode MCP elicitations send `elicitation/complete` when they finish.

The `request_secret` card becomes a form with a masked field when the editor supports form elicitation, and is refused otherwise. See [Secrets](/docs/secrets/#where-secrets-work).

A shared native session sends its questions as `_caudra/question` requests with `{sessionId, question, subagentId}`. The native `question` object carries `request_id`, `questions`, optional `call_id` and `source`, and optional `delivery`. An omitted delivery means blocking. Otherwise it has `{kind: "deferrable"}` or `{kind: "deferred", task_id, docked}`. Answer the JSON-RPC request with `result: {reply}`. A string reply passes through unchanged, and another JSON value is serialized for the native question to decode. Secret fields must remain masked.

A client with [structured output](#structured-output-experimental) that sets `clientCapabilities._meta["caudra/nativeQuestions"]: true` in `initialize` gets the questions of the sessions it starts the same way, as `_caudra/question`. Those sessions keep the `question` and `request_secret` tools whatever forms the client supports. A reply can carry a note for the agent, and a question with a `deferrable` delivery can be answered later, as in the TUI. Questions an MCP server asks still arrive as form elicitations. Other connections attached to the session get the same `_caudra/question`, and the first `reply` settles it. A connection that fails the request leaves the question to the others. When every connection has failed it, the question waits for a connection that answers it, or for a cancel.

The first native or remote answer wins. `$/cancel_request` or `_caudra/request/resolved` dismisses the other open copies, as the next paragraph describes. `_caudra/question/resolved` carries `{sessionId, requestId, status, by}`, where `status` is `answered` or `closed`. `_caudra/permission/resolved` carries `{sessionId, requestId, by}`. `by` is `"user"`, `"autopilot"`, or `{controller: {label}}`, and is `null` for a closed question. Resolution notifications never contain the answer or secret value.

When several connections share sessions, as in `caudra serve`, a session keeps the client capabilities of the connection that opened it, except for how each connection sees [subagents](#subagents-and-background-tasks). Which updates it sends and which questions its agent may ask stay the same as other connections attach and leave. A permission prompt or question goes to every attached connection that advertised it can show one, including a connection that attaches while it is open. The first answer settles it, and the other connections get `_caudra/request/resolved`, as does the answering connection when it has a line limit, after any copy of the prompt still queued for it. A prompt or question asked while no such connection is attached waits for the next one. It is answered `cancelled` at once only when no connection can be sent it: every connection attached was too small for even a stand-in, or its session or tool call id alone is longer than any browser connection takes and no stdio connection is attached.

A permission prompt or form too large for a connection is never shortened. That connection gets a stand-in marked `_meta.caudra.replaced: true`, which offers only the reject options, or only declining, and any other answer from it counts as `cancelled`. When an update changes what an open prompt shows, each connection with a line limit that was asked the prompt, such as a browser, is asked it again under the same id, as it stands after the update. An update that leaves the prompt as it was asks nobody again. A connection sent only a shortened update gets the stand-in, and its answers count the same way. A stdio connection is never asked the same id twice. A connection that attaches later is asked the prompt as it stands after the update.

When `caudra serve` removes a worktree, it first closes its idle sessions there. Each connection attached to one gets the `_caudra/session/closed` notification, with the `sessionId` and the `worktree`, the path of the worktree being removed. The session is then closed, as after `session/close`. Load it again to go on: [`GET /api/sessions/<id>`](/docs/serve/#api) names the directory it works in once the removal has moved it.

While a removal, by `caudra serve` or by `/worktree` in a TUI, moves an open session out of the worktree, the session refuses new prompts, goals, autopilot, and side questions with `invalid_request` and `The worktree this session works in is being removed`. Once the session has moved, or stays because the removal was refused, it takes work again.

## Subagents and background tasks

Subagents and background shell commands work as they do in the TUI: a task or shell command the model starts with `background: true` runs in the background, and so does a shell command still running at the [foreground limit](/docs/sessions/#execution-policies). Cancelling a turn cancels its subagents and stops the session's background work. Closing a session ACP started stops both too. Closing a shared native session only detaches the connection.

Each connection picks one of three ways to see this work, from its own `initialize` request. Connections attached to the same session can pick different ways, and the client that opened the session decides nothing for the others.

| Connection advertises | What it sees |
| --- | --- |
| `clientCapabilities.subagents` | ACP subagent sessions |
| `clientCapabilities._meta["caudra/childWork"]: true` and `"caudra/childSessions": true`, with [structured output](#structured-output-experimental) | Subagent sessions with structured calls, plus `_caudra/*` notifications |
| Anything else | The subagents' tool calls on the parent |

Caudra advertises `agentCapabilities._meta.caudra.childWork: true`, and `childSessions: true` to a connection that asked for it. A connection that advertises `subagents` gets ACP subagent sessions whatever else it advertises, and the same work is never shown twice.

**Subagent sessions.** Each subagent gets its own session, with the id `<parent session id>/<subagent id>`, such as `ses_01k8zpx2scfn79y451pb1x9sfp/tsk_find-the-callers`. Before anything from the subagent arrives, the parent session gets a `subagent_update` naming the child session, with the subagent's label as `title`, its prompt as `description`, the state `running`, and `capabilities.cancel`. Then the subagent's messages, thoughts, and tool calls stream on the child session. When it ends, another `subagent_update` moves it to `idle` with stop reason `end_turn`, `cancelled`, or `error`. `session/cancel` naming the child session cancels only that subagent.

**Subagent sessions with structured calls.** The subagent's messages, thoughts, and tool calls stream on its child session, as above, and carry the same [structured output](#structured-output-experimental) as the parent's: tool output, live shell output, batch progress, and decisions. `_caudra/subagent/spawned` replaces the `subagent_update` and names the child session as `childSessionId`. A connection that joins while a subagent runs gets the subagent's current message from its start, with its open calls and their latest output. When that message is over 4 MiB, or the session's running subagents hold over 16 MiB together, the connection sees the subagent from its next message.

**Tool calls on the parent.** A subagent's tool calls appear in the parent session with the id `<subagent id>:<tool call id>`. The title starts with the subagent's label, and `_meta.caudra.subagentId` names the subagent. Its messages, thoughts, and structured output are not shown. A permission prompt from the subagent names that call, or the call that started the subagent when the connection was not shown the subagent's call.

**`_caudra/*` notifications.** These are extension notifications and requests on the parent session, sent to connections that see subagent sessions with structured calls. A frame is at most 32 KiB. Labels, errors, commands, and directories are cut to 1 KiB. Output is cut to fit the frame. A field without a value is left out. These limits do not apply to the answers of `_caudra/task/list`, `_caudra/task/transcript`, `_caudra/task/output`, and the [task guidance queue](#task-guidance-queue-experimental) methods. Nor do they apply to `_caudra/task/queue/changed`, which carries the full text of every item.

| Method | Kind | Params |
| --- | --- | --- |
| `_caudra/subagent/spawned` | Notification | `sessionId`, `subagentId`, `childSessionId`, `parentPromptId`, `description` (the subagent's label), `model` |
| `_caudra/subagent/progress` | Notification | `sessionId`, `subagentId`, `durationMs`, `turnCount`, `toolCallCount`, `tokensUsed`, `contextUsagePct`, `activity` |
| `_caudra/subagent/finished` | Notification | `sessionId`, `subagentId`, `status` (`completed`, `failed`, or `cancelled`), `error`, `durationMs`, `toolCalls`, `turns`, `tokensUsed`, `output` |
| `_caudra/task/backgrounded` | Notification | `sessionId`, `toolCallId`, `taskId`, `command`, `cwd` |
| `_caudra/task/completed` | Notification | `sessionId`, `taskId`, `state` (such as `succeeded`, `failed`, or `cancelled`), `exitCode`, `signal`, `output`, `truncated`, `outputTotalBytes` |
| `_caudra/subagent/cancel` | Request | `sessionId`, `subagentId`. Cancels that subagent and answers `{"outcome": "stopped"}`. |
| `_caudra/task/kill` | Request | `sessionId`, `taskId`. Stops that background shell command and answers `{"outcome": "stopped"}` once it has stopped. |
| `_caudra/task/background` | Request | `sessionId`, `taskId`. Moves a running subagent to the background, as the TUI's task panel does, so the turn that waits on it goes on. Answers `{"outcome": "backgrounded"}`. Every attached connection also gets the `tool_call_update` that completes the `task` call that waited on it, in no set order with the answer, so rely on the answer. With structured output, its `output` is a `Tasks` card with `background: true`. A subagent started in the background answers the same, with no update, since its `task` call completed when it started. `_caudra/task/backgrounded` is sent only for shell commands. A task that is not a subagent, such as a shell command, fails with `invalid_request`. |
| `_caudra/task/guide` | Request | `sessionId`, `taskId`, `message`, and optionally `interrupt`. Sends a running subagent a message, as the `task_control` tool does. The subagent reads it at its next step. With `interrupt: true`, its current turn stops and the next one starts from the message. Answers `{"taskId", "state", "guidance"}`, where `guidance` is `"queued"` or `"replacing"`. Every connection that negotiated [structured output](#structured-output-experimental) gets a `task_guidance_queued` event. |
| `_caudra/task/list` | Request | `sessionId`. Answers `{"tasks": […]}`. `tasks` holds the session's subagents and background shell commands, running and recently ended. Each names the `owner` that started it and carries its pending reports. |
| `_caudra/task/transcript` | Request | `sessionId`, `taskId`, and optionally `cursor` or `from: "end"`, never both. Answers `{"taskId", "invocationId", "updates", "nextCursor", "prevCursor", "total"}`, a page of 50 messages of the `total` messages the task's latest run saved, as the `session/update`s a `session/load` would replay. Pass `nextCursor` back as `cursor` for the next page, which is the last when `nextCursor` is `null`. `from: "end"` reads the last page, which starts at a multiple of 50. Pass `prevCursor` back as `cursor` for the page before, until it is `null` on the first page. Every connection that negotiated structured output gets a `task_transcript_saved` [event](#additional-events) when a running task saves, so the client can read the transcript again. |
| `_caudra/task/output` | Request | `sessionId`, and either `taskId` with an optional `invocationId`, or `toolCallId` with an optional `subagentId`. Reads what a background shell command printed so far. Answers the fields of the `taskOutput` [event](#additional-events) without `type`. For a command that ended, `tail` is the end of its result. The event comes only when the output changes, so read the output once when you start to show a command. |
| `_caudra/shell/stop` | Request | `sessionId`, `toolCallId`, and optionally `subagentId`. Stops the shell command that call started in the conversation of `subagentId`, or of the session itself when that is absent, while the call still waits on it. Only that command stops: the call ends cancelled and the turn goes on. Answers `{}`. |
| `_caudra/shell/background` | Request | `sessionId`, `toolCallId`, and optionally `subagentId`, as for `_caudra/shell/stop`. Moves the command, still running, to the background, as the foreground time limit does, and tells the model the user moved it. Answers `{"taskId"}` once the command runs as that background task. |
| `_caudra/turn/started` | Notification | `sessionId`, `promptId`. Sent to every connection attached to the session except the one whose `session/prompt`, sent with no `_meta.caudra.delivery`, started the turn. A connection is told of its own retry, and of its own queued prompt, steer, or interrupt that leads a turn. A turn that a TUI tab's own prompt starts, in a session the tab shares, goes to every connection, and its `promptId` is that prompt's message id. A connection that attaches mid-turn gets it on attach. |
| `_caudra/turn/ended` | Notification | `sessionId`, `promptId`, and either `stopReason` or `error` (an ACP error object), as the prompt was answered. Sent to every connection told the turn started. |
| `_caudra/goal/state` | Notification | `sessionId`, `revision`, `goal`, and `autopilot`: the complete [goal and autopilot state](#goal-and-autopilot-state), sent to structured clients of sessions offering `goal/state` |
| `_caudra/request/resolved` | Notification | `requestId`. A permission prompt or question this connection was asked is settled, by another connection or, for one with a line limit, by its own earlier answer, so it should clear it. |
| `_caudra/request/refused` | Notification | `sessionId`, `requestId`, `kind`, `message`. The answer did not settle the request. Reopen the pending card and show the message. The server sends the request again under the same ID. With `kind: "paused"`, keep answer controls disabled until the instance resumes. With `kind: "policy_denied"`, the answer would save a project or global permission rule but the link cap is `ask`. Keep controls enabled so the user can choose Once, Conversation, or Deny instead. Saving a rule requires a link cap of `auto` or `yolo`. Local stdio ACP is unchanged. The native TUI can still answer. |
| `_caudra/session/delivery` | Notification | `sessionId`, `kind`, `message`. Sent only to clients that advertise `_meta["caudra/structuredOutput"]: 1`. Show `message` as a chat notice. `retrying` reports a background-result save that keeps failing, once per retry episode. `recovered` reports that saving succeeded after a retry notice. `stopFailed` reports that session work failed to stop, with the error as its message. Retry and recovery messages use the TUI's text. These notices are live only and are not replayed on load. |
| `_caudra/session/unshown` | Notification | `sessionId`. An update of the session's turn was too long for this connection to be sent at all, such as a tool call whose id is longer than a browser takes. Sent at most once per turn. |
| `_caudra/interruption/ended` | Notification | `sessionId`. What the session opened on cut off is no longer open, because a run started in it. That includes a run Caudra starts without a prompt, such as for a hook, which sends no `_caudra/turn/started`. Sent once to every connection attached to the session, over stdio too. |

The `turn`, `request`, and `session/unshown` notifications matter only when several connections share sessions, as the browser tabs of [`caudra serve`](/docs/serve/#chat) do. `caudra acp` over stdio has one connection, so it never sends them.

`parentPromptId` is the id of the prompt whose turn spawned the subagent. `progress` is sent only when a count or the activity changed, and at most every 2 seconds per subagent. `finished` carries the final answer as `output`, or the partial answer of a subagent that failed or was cancelled. Caudra sends it once `_caudra/task/list` shows the subagent ended, so a list read after it agrees. `truncated` is `true` when `output` holds less than the `outputTotalBytes` the command wrote. A cancel, kill, or background naming a subagent or task that already ended answers `{"outcome": "not_running", "status": ...}` instead, with the `status` its `finished` notification carried or the `state` of its `completed` one. A background naming a subagent that is being cancelled answers `{"outcome": "cancelling"}`. A background fails with `invalid_request` when the session's background work is stopped until the next prompt, when the session is moving to another workspace, or when the subagent has started a newer run. In a session no TUI tab owns, a task request still in flight when the session's mode changes fails with `invalid_request`. Send it again. A session remembers its last 256 ended subagents and every background command it ran. A cancel, kill, or background naming a subagent or task the session never ran, or none at all, gets an `invalid_params` (`-32602`) error. So does a guide, transcript, or output request for such a task. An output request also fails with `invalid_params` when its task is not a shell command, or when its call started no background shell command in that conversation. It fails with `invalid_request` when its `invocationId` is not the task's latest run. A shell stop or background request fails with `invalid_params` when its call started no shell command in that conversation. It fails with `invalid_request` when the command cannot be stopped or moved, and `data.kind` says why: `settled` when it already ended, `inBackground` when it already runs in the background or is moving there, where `_caudra/task/kill` stops it, `unmovable` when the command cannot move to the background, and `stayed` when it stayed in the foreground because the session took no new background task. A guide also fails with `invalid_params` when its message is blank or over 128 KiB. It fails the same way when the task cannot take guidance, such as a shell command or a subagent that ended, and the error gives the reason. A `cursor` past the end of the transcript fails with `invalid_params`, and so does a request with both `cursor` and `from`. Each read of a transcript gives its messages new message ids. `session/cancel` naming the child session of a subagent that already ended does nothing.

### Task guidance queue (experimental)

Guidance sent with `_caudra/task/guide`, from a TUI task chat, or by the main agent with the `task_control` tool waits in the task's own queue until the subagent reads it. A client with [structured output](#structured-output-experimental) that sets `clientCapabilities._meta["caudra/taskQueue"]: true` in `initialize` can read and change that queue. Sessions list `task/queue` in their features only to such a client, and never when another Caudra process hosts the session. Without the flag, or in such a session, the methods below fail with `-32601`.

`_caudra/task/queue/list` takes `sessionId` and answers `{tasks}`, one entry for each task that holds a queue, ordered by `taskId`. Each entry is `{taskId, revision, delivery, items}`, where `delivery` is `separate` or `batch`. The items come in the order they were sent, each `{id, text, editing, lane, fromAgent}`:

- `id` is a string. Pass it back unchanged to name the item.
- `lane` is `steer` for guidance the task reads at its next step, or `replacing` for the guidance that stops the task's current turn. A task has at most one `replacing` item.
- `editing` is `true` while the item is open in the TUI's editor.
- `fromAgent` is `true` for guidance the main agent sent. No client can change it. Its `text` is the message as the agent wrote it, without the line that tells the task who sent it.

The methods below change one task's queue. Each takes `sessionId`, `taskId`, and the `expectedRevision` from that task's last listing.

| Method | Other params | What changes |
| --- | --- | --- |
| `_caudra/task/queue/edit` | `id`, `text` | Replaces the item's text in one step. It keeps its place, lane, and images |
| `_caudra/task/queue/remove` | `id` | Removes the item |
| `_caudra/task/queue/move` | `id`, `up` | Moves the item one place up or down within its lane. It never passes guidance from the agent |
| `_caudra/task/queue/replace` | `id` | Makes the item the replacing one, as Replace current run does in a TUI task chat |
| `_caudra/task/queue/delivery` | `delivery: "separate" \| "batch"` | Chooses whether the task reads the waiting guidance one item at a time or all together |

A change answers `{outcome, queue}`, where `queue` is the task's listing after the change, or `null` once the task holds no queue. `outcome` has the shape the [prompt queue](#prompt-queue-experimental) uses. `notApplied` comes with one of these reasons:

| `reason` | Meaning |
| --- | --- |
| `fromAgent` | The item, or the item a move would pass, is guidance from the agent |
| `beingEdited` | The item is open in the TUI's editor. The answer also has its `id` |
| `gone` | The item no longer waits, because the task read it or ended |
| `otherLane` | The move would leave the item's lane |

A task's revision also moves each time the task reads guidance, so a change often answers `stale`. Find the item again by its `id` in the answer's `queue` and send the change once more at that revision.

After every change to a task's revision, every connection attached to the session that set the flag gets `_caudra/task/queue/changed` with `sessionId` and the task's listing fields, once per revision, and never one at a revision older than one it already got. When the task stops reading guidance, the last one has `ended: true` and empty `items`, and the client drops the task.

When a task ends without reading guidance a person sent, that guidance goes to the first of these that applies:

1. Back to the agent with the task's result, when the session shuts down, as when it closes or Caudra exits.
2. To the connection that sent it with `_caudra/task/guide`, when that connection set the flag and is still attached. Its `_caudra/task/queue/changed` with `ended: true` carries `withdrawn`, a list of `{id, text}`, so the client can put the text back in that task's composer. Images and pasted ranges do not come back. Other connections get the same notification without `withdrawn`. If the connection detaches after the task ends but before that notification goes out, the guidance is lost, and Caudra logs a warning with the task and item ids.
3. To the unsent list of the TUI tab, when a TUI runs the session.
4. Back to the agent with the task's result.

A reloaded browser tab is a new connection, so guidance the tab sent before the reload follows rule 3 or 4. Guidance from the agent always goes back to the agent.

## Errors

A failed request carries its text in both `message` and `data.details`, so an editor can show what went wrong instead of a bare "Internal error".

| Code | When |
| --- | --- |
| `-32000` (`auth_required`) | The model's provider has no credentials, or rejected them. See [Authentication](#authentication). |
| `-32001` (session in use) | Another Caudra process has the session open. See [Sessions](#sessions). |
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
- **Sign-in.** Run `caudra auth login`, or `caudra acp --login`, in a terminal for the person. After it exits, call `authenticate` with `caudra-login` and retry the session request. Session requests fail with `-32000` and `data.details` while the model's provider has no credential. See [Authentication](#authentication).
- **Models without a session.** Read `_meta.caudra.models` and `_meta.caudra.defaultModel` from `initialize`, or call `_caudra/models/list`, and listen for `_caudra/models/changed`. Each model lists its context window and effort levels. See [Model catalog](#model-catalog).
- **Pickers.** Find the options by category: `model`, `thought_level` for effort, and `mode`. The `permissions` option has no category. See [Config options](#config-options).
- **Turn identity.** Send your own id in `session/prompt` `_meta.promptId`. Caudra echoes it in `_meta.caudra.promptId` on every update of the turn and in the response. See [Prompts, cancellation, and steering](#prompts-cancellation-and-steering).
- **Steering.** Cancel and prompt again at once, and the new prompt starts as soon as the cancelled turn ends. A host that wants the message to join the running turn instead sends it with `_meta.caudra.delivery: "steer"`.
- **Child work.** With structured output, advertise `clientCapabilities._meta["caudra/childWork"]: true` and `"caudra/childSessions": true` for subagent sessions with structured calls and `_caudra/*` subagent and background task notifications, with `_caudra/subagent/cancel` and `_caudra/task/kill` to stop one. Advertise `clientCapabilities.subagents` for ACP subagent sessions instead. See [Subagents and background tasks](#subagents-and-background-tasks).
- **Task guidance.** With structured output, set `clientCapabilities._meta["caudra/taskQueue"]: true` to list, edit, reorder, and delete the guidance waiting for each subagent, and to get back the guidance a subagent ends without reading. See [Task guidance queue](#task-guidance-queue-experimental).
- **Questions.** Advertise form elicitation, or set `clientCapabilities._meta["caudra/questionsViaPermission"]: true` and claim permission requests whose tool call id starts with `interaction_`, so a full-access host does not answer them on its own. With structured output, set `clientCapabilities._meta["caudra/nativeQuestions"]: true` instead to get them as `_caudra/question`, with notes and answers given later. See [Permissions and questions](#permissions-and-questions).
- **Editors.** Set `clientCapabilities._meta["caudra/editorSaves"]: true` and answer `_caudra/editor/save` once your editors of the named files have saved, so a `drawing` or `sheet` call works on the person's latest edits. See [Editor saves](#editor-saves-experimental).
- **History.** `session/list` lists the sessions, and `caudra storage sessions --json` lists them without a running server, with each session's `model`, `first_prompt`, and `last_prompt`. To continue a chat in a terminal, close it with `session/close` and run `caudra --resume <id>` in its directory, or `session/fork` it and resume the copy while the chat stays open.
