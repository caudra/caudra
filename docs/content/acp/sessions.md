---
title: "ACP sessions"
description: "Load, follow, observe, rewind, and fork Caudra sessions from an ACP client."
---

ACP session ids are Caudra session ids, the same ones the TUI's session picker and `caudra --resume <id>` use. One `caudra acp` process serves every session the editor opens, and a slow session start never holds up the others. Each session runs its own tools, so sessions in different projects run side by side. One Caudra process can own a session at a time, as [Active sessions](/docs/sessions/#active-sessions) describes, so close a session in the editor before you resume it in a terminal, or fork it.

The table describes sessions ACP starts. An ACP host can also share a [native session](/docs/acp/session-controls/#native-session-controls-experimental) without starting another agent or taking ownership from it.

| Method | What it does |
| --- | --- |
| `session/new` | Opens a session in the given working directory. |
| `session/load` | Opens a stored session and replays the full conversation. It resumes on the model it recorded while your model policy still allows it. Loading a session that is already open replays it again. |
| `session/resume` | Opens a stored session without replaying it. |
| `session/list` | Lists your local sessions, 100 per page with a cursor, optionally filtered by directory. Pinned sessions come first, lowest `pinOrder` first, then the others, newest first. Archived sessions are left out, and `_meta.caudra.archived: true` on the request lists only them. An `archived` that is not `true` or `false` fails with `invalid_params`. Each entry has its title, last-update time, and `_meta.caudra` with `model`, `firstPrompt`, `lastPrompt`, `pinned`, `pinOrder`, and `archivedAt`. `firstPrompt` and `lastPrompt` are the first and last prompt you typed, trimmed and cut to 280 characters, without images, file mentions, or Caudra's reminders, or `null` when there is none. `pinOrder` is `null` for a session that is not pinned. `archivedAt` is the time the session was archived in RFC 3339, or `null`. [Pin, archive, and rename](/docs/serve/api/#pin-archive-and-rename) describes how they are set. |
| `session/fork` | Copies a stored session into a new one that carries the conversation and permission mode, without its conversation approvals. |
| `session/close` | Cancels a running turn, then closes the session. For a session a TUI tab runs, it detaches only this connection, which gets `_caudra/session/closed` with `reason: "withdrawn"`. The tab runs on, and the session stays listed. |
| `session/delete` | Deletes a stored session, and closes it first when it is open. A session a TUI tab runs is refused with `invalid_request` and `a tab runs this session; close the tab to delete it`. |
| `_caudra/session/rename` | Takes `sessionId` and `title`. Renames a session this connection has open, as `/rename` in the TUI does, and answers `{"title": "…"}`, the title as saved, with each run of whitespace made one space. Before the answer, every connection attached to the session gets `_caudra/session/renamed` with `sessionId` and `title`, and a `session_info_update`. Connections with structured output also get `_caudra/session/renamed` when the session titles itself. A blank title, or one over 1 KiB, fails with `invalid_params`. Rename a session that is not open with [`PATCH /api/sessions/<id>`](/docs/serve/api/#pin-archive-and-rename). |

A prompt, close, or option change naming a session that is not open fails with `-32002` (resource not found), and so does a load, resume, or fork of a session that does not exist. A load or resume of a session another Caudra process has open fails with `-32001` (session in use). Connect to its [linked owner](/docs/serve/nodes/), close it there, or use [Move to server](/docs/serve/composer/#take-over-a-session). A private TUI tab is absent from listings and answers as unknown while the TUI holds it. A new, load, resume, or fork of a session that runs on this machine, in a working directory that does not exist here, fails with `-32602` (invalid params) and `the directory <path> does not exist`. Caudra checks extra directories an editor asks for, but they grant nothing. A session reaches only its working directory.

When a session loads or resumes after Caudra stopped in the middle of its work, the `session/load` and `session/resume` responses carry `_meta.caudra.interrupted` with `main` (a turn was running), `tasks` (the task IDs of the main chat's tasks), and `resumed` (whether Caudra restarted them). When `resumed` is `true`, the tasks restarted as the session opened, and Caudra starts one run that resumes the cut-off turn as soon as the session is idle. A prompt that is already waiting runs first and resumes the turn in its own run. That run can start before the first response, which then leaves `interrupted` and `interruptionOpen` out. When `resumed` is `false`, as with `resume_interrupted = "ask"` or `"off"`, nothing restarted, and the next prompt starts a new turn that is told what was cut off. A session opened over ACP has no one to ask, so `ask` works like `off`.

Only the first response after the session opens carries `interrupted`, and only until a run starts, so the first client to load or resume the session is the one told. Until a run starts, every `session/load` and `session/resume` response also carries `_meta.caudra.interruptionOpen: true`, whether or not it was the one told. Once a run starts, prompted or not, later responses leave the key out, and every connection attached to the session gets the `_caudra/interruption/ended` notification. A client that gets it while its load or resume of the session is still unanswered should treat the interruption as ended, whatever that answer says. A client that shows what was cut off should show it only while its latest load carries `interruptionOpen`.

A client that opens a session for another client to show, as `caudra serve` does when it takes a session over, sends `_meta.caudra.leaveInterrupted: true` on its `session/resume`. That response then leaves `interrupted` out, and the next load or resume of the session carries it instead. Under `auto`, that resume also holds the automatic resume, so what was cut off stays open until a client's prompt starts a run. See [Resuming after a restart](/docs/sessions/#resuming-after-a-restart).

## Following a session

A linked TUI shares its live session through [native session controls](/docs/acp/session-controls/#native-session-controls-experimental). Load it through its owner to read the conversation and send prompts or answers without taking ownership. The [link controls](/docs/serve/link-tui/) set which tabs and actions the owner shares. [Move to server](/docs/serve/composer/#take-over-a-session) instead asks the TUI to release a public session so the server can own it. Once the TUI starts closing the tab, for a move or as it exits, work sent to the session fails with `session ended`.

Another TUI can open a linked session in a [remote tab](/docs/serve/link-tui/#attach-a-tui-to-a-session). The session then runs only its host's Lua, never the Lua of the TUI that attached. The host runs a fork that a remote tab asks for. `caudra acp` refuses such a fork, because it has no front end to open the fork in.

The model-written session name reaches the editor as a `session_info_update`. Loading, resuming, or forking a named session that is not open yet sends its stored title and last-update time right after the response. With a single editor connected, loading or resuming a session it already has open sends no title, because the editor got the title when the session opened or was named. Where several clients share a session, loading it sends its latest title and last-update time, and so does resuming it from a client that does not have it open yet.

MCP servers the editor passes on `session/new` and `session/load` join the servers from `mcp.toml`. Caudra connects to stdio and HTTP servers and drops other transports with a warning. Approve project MCP startup trust through `/mcp` in the TUI first. ACP returns a session error that says what to do, rather than silently leaving out a parked server.

Plan mode in ACP uses the same state-directory plan files as the TUI and the SDK (`…/projects/<project-id>/plans/<slug>.md`). A session keeps one plan across mode switches, so returning to plan revises the same document.

## Observing a session (experimental)

`_caudra/session/observe` shows a session without controlling it. It takes `sessionId`, and optionally `commission`, a `com_` id. Caudra replays the conversation, then sends the session's updates live while it runs here. The answer is `{sessionId, live, commission, spans}`. `live` is `false` for a session that does not run here. Caudra then reads it from storage and sends nothing more. Observing never starts a session, resumes a cut-off turn, or takes its lease.

An observing connection is never asked a permission or a question. Caudra refuses its prompts, queue changes, cancels, setting changes, and answers with `invalid_request` and `data.kind: "observing"`. A `session/close` stops it observing, and a `session/load` attaches it as any other client. A session another process runs private fails with `data.kind: "private"`.

While a session works on a [commission](/docs/messaging/commissions/), every update it sends carries `_meta.caudra.commission`, and a replay marks the updates it worked on the same way. Each claim, resume, release, revoke, or finish of a commission sends `_caudra/commission/span` with `sessionId`, `commission`, `attempt`, `kind`, and `atMs`. With `commission`, an observer gets only that commission's markers and the updates that carry it, and `spans` lists its markers. Without it, an observer sees the whole conversation.

## Rewind, retry, and fork (experimental)

A rewind takes the `messageId` from the prompt's `user_message_chunk`. A client can choose that ID in `_meta.caudra.messageId` when sending the prompt, so it can rewind before reloading. Use a Caudra message ID such as `msg_01k8zpx2scfn79y451pb1x9sfp` or the bare base58 form older clients sent. Other values, including `ses_` session IDs, fail with `invalid_params`. A [resent prompt](/docs/acp/prompts/#prompts-cancellation-and-steering) with the same message ID does not run again. An explicit `_caudra/session/retry` can reuse the ID of the prompt it rewinds.

| Method | What it does |
| --- | --- |
| `_caudra/session/rewind` | Takes `sessionId` and `messageId`. Moves the conversation of a session this connection has open back to before that prompt, as a [conversation revert](/docs/sessions/revert/#conversation-revert) in the TUI does, and answers `{"prompt": […]}`, the prompt as content blocks for the client to edit and send again. Text, images, and PDFs come back as they were sent, each PDF read back from the media store. A line that only mentions a file in the session's directory comes back as a `resource_link` to that file. A linked PDF comes back as the link and the PDF, and sending both again attaches the file once |
| `_caudra/session/retry` | Takes `sessionId`, and optionally `prompt` and `_meta`. Rewinds to before the last prompt you wrote and runs it again, or runs `prompt` in its place. `_meta` takes what a `session/prompt` takes, so `_meta.caudra.messageId` names the new message. Caudra answers it as it answers `session/prompt`, when the new turn ends |
| `_caudra/session/fork` | Takes the `session/fork` params and either `messageId` or `at`. Forks the stored session as `session/fork` does, and answers as it does, but the new session stops before that prompt, as [**Fork here**](/docs/sessions/#fork-boundaries) on a prompt does in the TUI. With `at`, the new session holds what a [revert at that anchor](/docs/acp/session-controls/#revert-at-an-anchor) keeps |

A rewind leaves the files as they are. The messages after the prompt stay stored, as they do after a conversation revert. Before the rewind answers, every connection attached to the session, the one that sent the rewind included, gets a [boundary](/docs/acp/session-controls/#shared-native-queues-and-boundaries) and `_caudra/session/rewound` with its `sessionId` and `messageId`. The boundary usually arrives first, so handle them in either order. Drop that prompt and what came after it from the view, then load the session again to see the rewound conversation. A rewind while a turn runs, or while a permission prompt or a question waits for an answer, fails with `invalid_request`, and so does one while another session in the same directory runs a turn. A `messageId` that names no prompt of the conversation fails with `invalid_params`, for a rewind and a fork alike.

A retry also sends `_caudra/session/rewound` and the boundary, so every connection, including the one that sent the retry, loads the session again to see the prompt it runs. No other prompt can start a turn between the rewind and the new turn. A prompt sent meanwhile steers, waits in the queue, or is refused, as it would during any turn. A retry fails with `invalid_request` while a turn runs, while a permission prompt or a question waits for an answer, while prompts wait in the queue, when the conversation has no prompt yet, and when `prompt` is `/compact`.

## Side questions (experimental)

A side question asks about a session's conversation without adding to it, as `/btw` does in the TUI. The answer runs beside any running turn, with read-only tools, and never enters the transcript. The table describes sessions started by ACP. Shared native sessions use the [native BTW controls](/docs/acp/session-controls/#native-session-controls-experimental) below.

| Method | What it does |
| --- | --- |
| `_caudra/btw/ask` | Takes `sessionId`, `question`, and optionally `newThread`, `clarify`, `catchUp`, `summarize`, or `suggest`. Answers `{"asideId", "runId"}` at once, then streams the answer as notifications. A follow-up continues the earlier questions and answers while the conversation has not moved. Once it has moved, the side conversation starts again from the conversation as it stands and quotes the earlier side questions, as the TUI does. `newThread: true` starts it again without them |
| `_caudra/btw/cancel` | Takes `sessionId`, and optionally `runId`. Stops the side question being answered and answers `{"cancelled": true}`, or `{"cancelled": false}` when none was running. With `runId`, it stops only that run |

Every connection attached to the session gets each notification, whichever connection asked. Each one carries `sessionId`, `asideId`, and:

- `runId`, the number `_caudra/btw/cancel` takes. `asideId` is the same number as a string.
- `threadId`, the side conversation the question continues. Starting the side conversation again gives it a new id.
- `controller`, the `{id, label}` of the connection that asked. The label is the name the server gives that connection. In [`caudra serve`](/docs/serve/), it is the name the signed-in device has under Devices. A client that connects to `caudra acp` directly is `ACP` and its connection number. Caudra keeps it in memory only.

`_caudra/btw/started` also carries the `question`. Then `_caudra/btw/update` carries one step of the answer: `{"type": "text", "text"}`, `{"type": "thinking", "text"}`, or `{"type": "tool", "toolCallId", "tool", "status", "summary"}`, where `status` is `running`, `completed`, or `failed`. Beside those steps, `_caudra/btw/update` also carries `{"type": "session", "update"}`, where `update` is the `session/update` a turn would send for the same step: an `agent_message_chunk`, `agent_thought_chunk`, `tool_call`, or `tool_call_update`, with its `messageId` and `_meta.caudra` fields. A client can draw the answer with the same code it uses for a turn. A large tool output in it is [paged](/docs/acp/structured-output/#bounded-output-pages) with the session's `sessionId` and the call's `toolCallId`. The answer ends with `_caudra/btw/ended`, which also carries `outcome` (`answered`, `cancelled`, or `failed`), the `answer` text when answered, the `error` when failed, and the [`suggestion`](#suggested-answers) when a `suggest` ask got one. A tool call that needs approval asks through `session/request_permission`, as a turn's calls do. The session's usage counts the side question's requests.

For live tool output, annotations, batch and code progress, and decisions, `_caudra/btw/update` carries `{"type": "event", "notification"}`. A running call's output comes only this way, as a `shellOutput` event, with no `session` step that repeats it. `notification` has the same fields as the params of `_caudra/event`. Its `runId` names the side question's run, not a turn in the main chat. Apply it only to the answer named by `asideId`. Clients ignore steps with a `type` they do not know.

One side question runs at a time per session, and a second fails with `invalid_request`: `a side question is still being answered`. A side question reuses the request settings the session bound last. The session binds them when it opens, so a side question works before the first prompt. An empty question, or one over 64 KiB, fails with `invalid_params`.

A `question` that starts with the name of a [custom command](/docs/acp/#slash-commands), such as `/project:review src/lib.rs`, asks that command's text with the arguments filled in, as `/btw` does in the TUI. The notifications show the line as typed.

`catchUp: {"focus"}` asks for a summary of the conversation so far, as `/catchup` does in the TUI. `focus` is optional and narrows the summary to a topic. Send it with an empty `question`. With `newThread: true`, the side conversation starts again before the catch-up runs. A non-empty `question`, `clarify` beside `catchUp`, or a `focus` over 64 KiB fails with `invalid_params`. A session with nothing to catch up on yet fails with `invalid_request`: `there is nothing to catch up on yet`. Sessions that take it list `btw/catchUp` in their features.

`clarify: {"context"}` asks about a question form that waits for an answer, as **Ask about this** does in the [web UI](/docs/serve/chat/). `context` is the form as the client shows it, with its questions and choices. The model answers with that form in view, and the notifications carry `clarifying: true`. Each ask with `clarify` continues one clarifying thread per conversation, kept apart from the other side questions. `newThread` has no effect beside `clarify`, so a client cannot start a fresh clarifying thread. An empty `context`, one over 64 KiB, or `clarify` in a session that does not list `btw/clarify` fails with `invalid_params`. Sessions list `btw/clarify` in their features only when they send their questions as `_caudra/question`. A session a TUI tab holds does, and so does a session started by a client that sets [`caudra/nativeQuestions`](/docs/acp/#permissions-and-questions).

`summarize: {"target"}` asks the side conversation for a summary, as `Ctrl+S` does in the TUI's `/btw` window. With `target: "chat"`, the answer is a message that stands on its own, worded as the user's message to the agent. With `target: "plan"`, it is instructions for revising the plan that waits for approval. Send it with an empty `question`. A `question`, `catchUp`, `clarify`, `suggest`, or `newThread: true` beside it fails with `invalid_params`. Sessions that take it list `btw/summarize` in their features.

### Suggested answers

`suggest: true` beside `clarify` asks for answers to the waiting question form, in the clarifying thread. `clarify.questions` lists the form's questions in the order `context` numbers them, each as `{"labels", "multiple", "typed"}`: the option labels in the form's order, whether more than one may be picked, and whether the question takes a typed answer. Caudra checks the reply against those questions. When it does not match, Caudra asks once more in the same thread and says what was wrong. A reply that matches ends with `_caudra/btw/ended` carrying `suggestion`:

```json
{"answers": [{"question": 1, "pick": ["eu"]}], "why": "The deploy already runs in eu."}
```

In each answer, `question` is the question's number, counting from 1. `pick` holds offered labels, and `custom` holds a typed answer. `why` is optional. A reply that never matches ends `answered` without `suggestion`, and its `answer` text is still there to show or copy. Send `suggest` with an empty `question` and without `catchUp`. `suggest` without `clarify.questions` fails with `invalid_params`, and so does a form with over 64 questions, over 64 options to one question, or over 64 KiB of labels. Sessions list `btw/suggest` wherever they list `btw/clarify`.

## Token estimates (experimental)

Sessions that list `tokens/estimate` in their features take `_caudra/tokens/estimate`, with `sessionId` and `items`. Each item is an array of the content blocks one part of a prompt would send, such as a quote or an image. The answer is `{"tokens", "total"}`. `tokens` has one count per item, in order, and `total` adds them up. Caudra reads each item as a prompt reads it, so a quote counts the `--- uri ---` line it is sent under, an image counts by its size in pixels, and a PDF counts by its pages. Counts use the o200k encoding, scaled for the session's model by what its provider billed. Treat them as estimates. An item with a `resource_link` counts as `null`, because the agent reads the linked file itself, and so does a block the prompt cannot read. A request with more than 64 items, or more than 8 MiB of text and base64, fails with `invalid_params`.

## Changed files (experimental)

| Method | What it does |
| --- | --- |
| `_caudra/session/changes` | Takes `sessionId`, and optionally `cursor` or `messageId`. Answers `{"source", "turns", "nextCursor"}`: the turns that changed files, oldest first, 50 per page. Each turn has the `messageId` of the prompt that started it, its `files` with `path`, `kind` (`added`, `modified`, or `deleted`), `additions`, and `deletions`, the count of `omittedFiles` past 500, and `mayMissEdits`. Pass `nextCursor` back as `cursor` for the next page. It is left out on the last page. With `messageId`, the answer holds only that turn |
| `_caudra/session/changes/diff` | Takes `sessionId`, `messageId`, and `path`. Answers `{"source", "path", "kind", "edits", "truncated"}`, with one entry in `edits` for each edit that turn made to the file, in order. An entry of `type: "shown"` has the edit's `before` and `after` text and its `structure`, plus an `excerpt` when the texts hold only the lines around each change. An edit that would take the reply past 256 KiB of text is `type: "tooLarge"` |
| `_caudra/diff` | Takes one edit as `path`, `before`, and `after`, or as a unified `patch`. Answers `{"before", "after", "structure"}`, with an `excerpt` for a patch. An edit over 256 KiB fails with `invalid_params` |

`structure` has the shape the [Workbench API](/docs/serve/api/#workbench-api-experimental) describes. The two session methods read the session as saved. `source` is `toolOutputs`, because the list comes from the results that file edit tools saved, including those inside `batch`. A shell command, a task, or a `code` snippet can change files without saying which, so a turn that ran one has `mayMissEdits: true` and appears in the list even when it shows no files. A `messageId` that names no prompt of the session fails with `invalid_params`, and so does a diff of a path that turn did not edit.

`unreportedBy`, when present, counts by tool name the calls that ran and could change files without reporting which, such as `[{"tool": "shell", "count": 2}]`. Refused, rejected and cancelled calls are left out, as are failed file edits. A `batch` counts its successful children, including children that finished before the batch was cancelled. A shell command is counted even when it only read files, because the session does not save how its command was classified. The counts do not mean that these calls changed files.

When `mayMissEdits` is true, new servers always include `unreportedBy`. An empty array means no unreported calls were counted, so clients should show no extra notice. If the field is absent, clients can use a generic explanation for older servers. Turns with no listed files need no notice either.

## Editor saves (experimental)

A client that shows files in editors sets `clientCapabilities._meta["caudra/editorSaves"]: true` in `initialize`. Before a `drawing` or `sheet` call reads or writes a file, Caudra sends `_caudra/editor/save` with `{sessionId, paths, named, file}` to every connection that set the flag, whether or not it follows the calling session. A hub's connection is asked only while remote control is on and not paused, and only when its roots hold every path. `named` is the path the call names, with no link resolved, and `file` is where it leads. `paths` holds both, and the copy a `sheet` call writes when it writes one. Answer with `{}` once each editor of one of those paths has saved its edits, whether the save succeeded or not. The call waits up to 2 seconds for every connection asked, then goes on. A write still refuses to replace a version of the file that the call did not read.

## App tabs {#app-tabs-experimental}

A client that can show an [app's UI](/docs/apps/#app-uis) sets `clientCapabilities._meta["caudra/appsOpen"]: true` in `initialize`. When a `code` snippet calls `apps.open(name)`, Caudra sends the notification `_caudra/apps/open` with `{name}` to each connection attached to the calling session that set the flag. `apps.open` answers how many connections it reached. Caudra sends it only for an installed app that has a UI.

## MCP resources (experimental)

| Method | What it does |
| --- | --- |
| `_caudra/mcp/resources` | Takes `sessionId`. Answers `{"servers", "connecting"}`: for each of the session's MCP servers that offers resources, its `server` name, up to 500 `resources` with `uri`, `name`, and optionally `title`, `description`, `mimeType`, and `size`, its resource `templates`, and `truncated` when it listed more. `connecting` is `true` while a server is still starting |
| `_caudra/mcp/resource/read` | Takes `sessionId`, `server`, and `uri`. Reads the resource and answers `{"contents", "truncated"}`. Each content has `type` (`text` or `blob`), `uri`, optionally `mimeType`, and its `text`, or a blob's base64 `data`. Text stops at 256 KiB in total and blob data at 1 MiB in total. A blob past that comes without `data` |

A read is the user's own, as an `@server:uri` mention in the TUI is, so it asks no approval. The `uri` must be one the server lists or one its templates match, or the read fails with `invalid_params`. A session without MCP servers lists none and fails a read with `invalid_request`.

## Change request text (experimental)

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

A provider error fails it as a turn's would, as [Errors](/docs/acp/#errors) describes. Sessions list `changeRequestCompose` in `_meta.caudra.features` only when they can run it.
