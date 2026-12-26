---
title: "ACP sessions"
description: "Load, follow, observe, rewind, and fork Caudra sessions from an ACP client."
---

ACP uses the same session IDs as the TUI picker and `caudra --resume <id>`. One `caudra acp` process serves all the editor's sessions, and a slow session start never holds up the others. Each session runs its own tools, so sessions in different projects run side by side.

Only one process [owns a session](/docs/sessions/#active-sessions). To resume in a terminal, close the editor session first or fork it. Hosts can also share a [native session](/docs/acp/session-controls/#native-session-controls-experimental) without taking ownership or starting another agent.

| Method | Result |
| --- | --- |
| `session/new` | Opens a session in the specified working directory. |
| `session/load` | Opens a saved session on its recorded model if policy allows. Replays the full conversation even if already open. |
| `session/resume` | Opens a saved session without replay. |
| `session/fork` | Copies the saved conversation and permission mode into a new session without conversation approvals. |
| `session/close` | Cancels the running turn and closes the session. For a TUI tab, detaches only the caller with `_caudra/session/closed` and `reason: "withdrawn"`. The tab continues and stays listed. |
| `session/delete` | Closes the session if open and deletes it. A TUI tab returns `invalid_request` and `a tab runs this session; close the tab to delete it`. |

Caudra checks extra directories the editor requests, but grants access only to the working directory. Private TUI tabs stay unlisted and appear unknown while the TUI owns them.

| Error | Cause and recovery |
| --- | --- |
| `-32002` (resource not found) | Open the session before prompting, closing, or changing options. Load, resume, and fork require an existing session. |
| `-32001` (session in use) | Another process owns the session you tried to load or resume. Connect to its [linked owner](/docs/serve/nodes/), close it there, or [move it to the server](/docs/serve/composer/#take-over-a-session). |
| `-32602` (invalid params) | `the directory <path> does not exist`. For local new, load, resume, or fork requests, specify an existing directory on this machine. |

## Space of a session

A new session works in the [space](/docs/spaces/) of the project its directory belongs to. To pick another space that may use the project, send its ID as `_meta.caudra.space` on `session/new`. A value that is no space ID returns `invalid_params`.

If a directory only looks like a project of another space, the session does not start. The error has the code `-32602` and this `data`:

| Field | Value |
| --- | --- |
| `kind` | `"confirmProject"` |
| `folder`, `localId` | The root of the checkout or marked folder that holds the directory, and the ID this machine knows it by |
| `project` | `{id, name}` of the project it looks like |
| `space` | `{id, path}` of the space that project belongs to |

Ask the user whether the directory is that project:

- If it is, run `caudra project bind <project ID>` in the directory and send the request again. To open one session without settling this, send `session/new` again with the ID of that space. The next `session/new` without `space` gets the same error.
- If it is another project, run `caudra project unbind` in the directory first.

`session/load`, `session/resume` and `session/fork` return the same error for a saved session that belongs to no space yet. They take no `space`, so only `caudra project bind` or `caudra project unbind` helps.

## Start mode

A new session opens in build mode unless the client asks for another mode. Where the feature list includes `session/new/mode`:

| Request | Result |
| --- | --- |
| `_meta.caudra.mode` on `session/new` | Opens the session in `plan` or `build`. Any other value returns `invalid_params`. |
| `clientCapabilities._meta["caudra/defaultMode"]: true` in `initialize` | A `session/new` without `_meta.caudra.mode` opens in [`ui.default_mode`](/docs/configuration/#ui) for its directory, project config included. The web UI and the app set this flag. |
| `_caudra/session/defaults` with `{"cwd": "<absolute path>"}` | Answers `{"mode": "plan"}` or `{"mode": "build"}`, the mode that a `session/new` in that directory opens in without `_meta.caudra.mode`. A relative path returns `invalid_params`. |

The `session/new` response lists the mode the session opened in. A session that cannot switch to plan mode fails to start rather than opening in build mode.

## List and rename sessions

`session/list` returns local sessions in pages of 100 with a cursor and an optional directory filter.

- Pinned sessions come first by ascending `pinOrder`, then other sessions newest first.
- To list only archived sessions, send `_meta.caudra.archived: true`. The default excludes them. Non-boolean values return `invalid_params`.
- To list only the sessions of a [space](/docs/spaces/) and of the spaces inside it, send its ID as `_meta.caudra.space`.

Each entry includes a title, last-update time, and these `_meta.caudra` fields:

| Field | Value |
| --- | --- |
| `model`, `pinned` | Session model and pin status |
| `firstPrompt`, `lastPrompt` | First and last typed prompts, trimmed to 280 characters without images, file mentions, or reminders. `null` if absent. |
| `pinOrder` | Pin position or `null` when unpinned |
| `archivedAt` | RFC 3339 archive time or `null` |
| `space` | ID of the session's [space](/docs/spaces/). Absent for `General`, and for every session until you use spaces. `null` if no space is decided yet. |

For an open session on this connection, send `_caudra/session/rename` with `sessionId` and `title`, like `/rename` in the TUI. Blank titles and titles over 1 KiB return `invalid_params`.

1. All attached connections get `_caudra/session/renamed` with `sessionId` and `title`, plus `session_info_update`.
2. The caller gets the saved `{"title": "…"}` with whitespace runs reduced to single spaces.

For closed sessions, use [`PATCH /api/sessions/<id>`](/docs/serve/api/#pin-archive-and-rename), which also controls pinning and archiving.

## Interrupted sessions

When a session loads or resumes after Caudra stopped in the middle of its work, as [Resuming after a restart](/docs/sessions/#resuming-after-a-restart) describes, the `session/load` and `session/resume` responses report what was cut off. A client shows it only while its latest load or resume carries `_meta.caudra.interruptionOpen: true` and no `_caudra/interruption/ended` has arrived.

```mermaid
sequenceDiagram
  Host->>Caudra: session/resume with leaveInterrupted
  Caudra-->>Host: interruptionOpen
  Client->>Caudra: session/load
  Caudra-->>Client: interrupted and interruptionOpen
  Client->>Caudra: session/prompt
  Caudra-->>Client: _caudra/interruption/ended
  Caudra-->>Host: _caudra/interruption/ended
```

Only the first response after opening includes `_meta.caudra.interrupted`. It reports `main` (a turn was running), `tasks` (task IDs from the main chat), and `resumed`.

| State | Behavior |
| --- | --- |
| `resumed: true` | Tasks restart on open. One run resumes the interrupted turn when idle. A waiting prompt runs first and resumes the turn itself. |
| `resumed: false` | Nothing restarted, as with `resume_interrupted = "ask"` or `"off"`. The next prompt starts a new turn that is told what was cut off. ACP has no one to ask, so `"ask"` works like `"off"`. |
| Host opens for another client | Send `_meta.caudra.leaveInterrupted: true` on `session/resume`, as `caudra serve` does on takeover. This leaves `interrupted` for the next load or resume. Even under `auto`, work waits for a client prompt. |

Every load and resume reports `interruptionOpen` until a run starts. Any run, even before the first response, clears both fields and sends `_caudra/interruption/ended` to all attached connections. Ignore stale interruption fields in replies that arrive after that notification.

## Following a session

Load a linked TUI session through its owner to read the conversation and send prompts or answers under the owner's [link controls](/docs/serve/link-tui/).

- [Native controls](/docs/acp/session-controls/#native-session-controls-experimental) leave ownership with the TUI. [Move to server](/docs/serve/composer/#take-over-a-session) asks it to release a public session. Once the tab starts closing for a move or exit, work fails with `session ended`.
- Another TUI can attach a [remote tab](/docs/serve/link-tui/#attach-a-tui-to-a-session). Only the host runs Lua and opens requested forks. `caudra acp` refuses remote tab forks because it has no UI to open them.
- ACP, the SDK, and the TUI share `…/projects/<project-id>/plans/<slug>.md` in the state directory. Returning to Plan mode revises the same session plan.
- `session/new` and `session/load` add editor MCP servers to `mcp.toml` servers. ACP accepts stdio and HTTP and warns when it drops other transports. Approve project startup trust in the TUI's `/mcp` first. A parked server causes a session error with instructions.

Title updates depend on the connection:

| Event | Title and last-update time |
| --- | --- |
| Model names the session | `session_info_update` carries the name. Structured clients also get `_caudra/session/renamed`. |
| Load, resume, or fork a named session not yet open | Saved title and time immediately after the response |
| Sole editor reloads or resumes an open session | No repeated title |
| Several clients share a session | Latest title and time on load, and on resume for a newly attached client |

## Observing a session (experimental)

`_caudra/session/observe` replays a conversation read-only without starting a session, resuming interrupted work, or taking ownership.

| Field | Meaning |
| --- | --- |
| `sessionId` | Required session to observe |
| `commission` | Optional `com_` ID to filter markers and updates to one [commission](/docs/messaging/commissions/). Omit for the whole conversation. |
| Response `{sessionId, live, commission, spans}` | `spans` lists markers. Live updates follow replay while the session runs here. Otherwise `live` is `false` and the saved replay ends the stream. |

During commissioned work, live and replayed updates carry `_meta.caudra.commission`. Each claim, resume, release, revoke, or finish sends `_caudra/commission/span` with `sessionId`, `commission`, `attempt`, `kind`, and `atMs`.

- Observers receive no permission prompts or questions. Prompts, queue changes, cancels, settings, and answers fail with `invalid_request` and `data.kind: "observing"`.
- Use `session/close` to stop observing or `session/load` to attach normally.
- A session another process runs privately returns `data.kind: "private"`.

## Rewind, retry, and fork (experimental)

Use a prompt's `messageId` from `user_message_chunk` to return to the point before that prompt.

| Method | Parameters | Result |
| --- | --- | --- |
| `_caudra/session/rewind` | `sessionId`, `messageId` | [Reverts the conversation](/docs/sessions/revert/#conversation-revert) open on this connection. Returns `{"prompt": […]}` to edit and resend. Files stay unchanged and later messages remain saved. |
| `_caudra/session/retry` | `sessionId`, optional `prompt` and `_meta` as for `session/prompt` | Rewinds and reruns the last prompt you wrote or its replacement. Returns the usual prompt response when the turn ends. |
| `_caudra/session/fork` | `session/fork` params plus `messageId` or `at` | Returns a `session/fork` response. The copy stops before the prompt like [Fork here](/docs/sessions/#fork-boundaries), or keeps what a [revert at the anchor](/docs/acp/session-controls/#revert-at-an-anchor) would keep. |

To rewind without reloading first, set `_meta.caudra.messageId` when prompting. Use a Caudra ID such as `msg_01k8zpx2scfn79y451pb1x9sfp` or a legacy bare base58 ID. Other values, including `ses_` IDs, return `invalid_params`. [Resending](/docs/acp/prompts/#prompts-cancellation-and-steering) the same ID skips execution. Only explicit retry can reuse the rewound ID for the new message.

The `prompt` a rewind returns holds text, images, and PDFs as they were sent. A line that only mentions a file in the session's directory comes back as a `resource_link` to that file. A linked PDF comes back as the link and the PDF, and sending both again attaches the file once.

Handle a rewind or retry on every attached connection, including the caller:

1. Accept the [boundary](/docs/acp/session-controls/#shared-native-queues-and-boundaries) and `_caudra/session/rewound` with `sessionId` and `messageId` in either order before the response. The boundary usually arrives first.
2. Drop that prompt and later messages from view. Reload to see the revised conversation, including the prompt a retry runs.

During a retry, no other prompt can start a turn between the rewind and the new turn. A prompt sent meanwhile steers, waits in the queue, or is refused, as during any turn.

| Error | Condition |
| --- | --- |
| `invalid_params` | Rewind or fork names no prompt in this conversation. |
| `invalid_request` on rewind or retry | A turn runs or a permission prompt or question awaits an answer. |
| `invalid_request` on rewind | Another session in the same directory runs a turn. |
| `invalid_request` on retry | Prompts are queued, no prompt exists yet, or the replacement is `/compact`. |

## Side questions (experimental)

A side question asks about a session's conversation without adding to it, as `/btw` does in the TUI. The answer runs beside any running turn with read-only tools and never enters the transcript. The session's usage counts its requests.

For shared native sessions, see [native BTW controls](/docs/acp/session-controls/#native-session-controls-experimental). For ACP sessions:

| Method | Request and result |
| --- | --- |
| `_caudra/btw/ask` | Send `sessionId` and `question`. Returns `{asideId, runId}` immediately and streams notifications to every attached connection. |
| `_caudra/btw/cancel` | Send `sessionId` and optional `runId` to target one run. Returns `{"cancelled": true}` if stopped or `{"cancelled": false}` if none was running. |

- The session uses its latest request settings, available even before the first prompt. Follow-ups continue the same thread until the main conversation changes. Then a new thread quotes earlier side questions against the current conversation. `newThread: true` starts fresh without them.
- A [custom command](/docs/acp/#slash-commands) such as `/project:review src/lib.rs` expands with its arguments. Notifications show the original line.
- A second concurrent ask returns `invalid_request` and `a side question is still being answered`. An ordinary empty question or one over 64 KiB returns `invalid_params`.

### Side question updates

All `_caudra/btw/*` notifications carry `sessionId`, numeric `runId`, the same number as a string in `asideId`, and `threadId`, which changes on restart of the thread.

`controller` identifies the asking connection as `{id, label}`. The label is the name the server gives that connection: the device name under `Devices` in [Caudra Serve](/docs/serve/), or `ACP` plus the connection number for a client of `caudra acp`.

| Notification | Additional fields |
| --- | --- |
| `_caudra/btw/started` | `question` |
| `_caudra/btw/update` | One step from the table below. Ignore unknown `type` values. |
| `_caudra/btw/ended` | `outcome` of `answered`, `cancelled`, or `failed`, the `answer` text when answered, the `error` when failed, and [`suggestion`](#suggested-answers) when a `suggest` ask got one |

| Step `type` | Content |
| --- | --- |
| `text`, `thinking` | `text` |
| `tool` | `toolCallId`, `tool`, `status` (`running`, `completed`, or `failed`), `summary` |
| `session` | Parallel `update` in `session/update` format for the same step. Reuse turn rendering for `agent_message_chunk`, `agent_thought_chunk`, `tool_call`, or `tool_call_update` with `messageId` and `_meta.caudra`. |
| `event` | `notification` with `_caudra/event` params for annotations, batch and code progress, decisions, [prompt progress](/docs/acp/structured-output/#additional-events), and live `shellOutput`. Running output has no duplicate `session` step. `runId` belongs to the side question. Apply only to its `asideId`. |

Tool approvals use `session/request_permission`. [Page large output](/docs/acp/structured-output/#bounded-output-pages) with `sessionId` and `toolCallId`.

### Side question options

Check session features before adding options to `_caudra/btw/ask`. Invalid combinations return `invalid_params`.

| Feature and option | Request and behavior |
| --- | --- |
| `btw/catchUp`, `catchUp: {focus}` | Send an empty `question` without `clarify` for a `/catchup` summary. Optional `focus` narrows the topic, up to 64 KiB. `newThread: true` resets the thread first. No history returns `invalid_request` and `there is nothing to catch up on yet`. |
| `btw/clarify`, `clarify: {context}` | Ask about a waiting form like `Ask about this` in the [web UI](/docs/serve/chat/). Include the displayed questions and choices in nonempty `context` up to 64 KiB. Notifications carry `clarifying: true`. One separate clarification thread continues per conversation regardless of `newThread`. |
| `btw/summarize`, `summarize: {target}` | Summarize the side thread like `Ctrl+S` in `/btw`. `target: "chat"` drafts a standalone user message. `target: "plan"` drafts instructions to revise the plan awaiting approval. Send an empty `question` without `catchUp`, `clarify`, `suggest`, or `newThread: true`. |

Only sessions using `_caudra/question` offer `btw/clarify`, including TUI tabs and sessions started with [`caudra/nativeQuestions`](/docs/acp/#permissions-and-questions). Unsupported `clarify` returns `invalid_params`.

### Suggested answers

Sessions with `btw/clarify` also offer `btw/suggest` to propose answers in the clarification thread.

1. Send `_caudra/btw/ask` with `suggest: true`, `clarify`, an empty `question`, and no `catchUp`.
2. List `clarify.questions` in `context` order. Each entry gives ordered option `labels`, `multiple` for multiple selections, and `typed` for free text.
3. Read `suggestion` from `_caudra/btw/ended`. For example:

```json
{"answers": [{"question": 1, "pick": ["eu"], "why": "The deploy already runs in eu."}]}
```

`question` counts from 1. `pick` holds offered labels, `custom` holds typed text, and the optional `why` gives the reason for that answer. A single-answer question has either one `pick` or `custom`, never both. A multiple-answer question may have `custom` beside its picks. When the model's reply does not match `clarify.questions`, Caudra asks once more in the same thread and says what was wrong. A second mismatch ends `answered` without `suggestion`, and its `answer` text is still there to show or copy.

Missing `clarify.questions`, over 64 questions, over 64 options per question, or over 64 KiB of labels return `invalid_params`.

## Token estimates (experimental)

When a session lists `tokens/estimate` in its features, send `_caudra/tokens/estimate` with `sessionId` and `items` to estimate prompt size for the session model.

- Each item is an array of prompt content blocks for one part, such as a quote or image. Over 64 items or 8 MiB of text and base64 returns `invalid_params`.
- The response `{tokens, total}` lists one count per item in order and their sum. An item containing `resource_link` or an unreadable block counts as `null`. The agent reads linked files separately.
- Quotes include the `--- uri ---` header. Images count by pixels and PDFs by pages. Counts reflect provider billing for this model and remain estimates.

## Changed files (experimental)

Use saved session changes to show edits by turn, or send an edit directly for a structured diff.

| Method | Parameters | Response |
| --- | --- | --- |
| `_caudra/session/changes` | `sessionId`, optional `cursor` or `messageId` | `{source, turns, nextCursor}` oldest first, 50 per page. Pass `nextCursor` as `cursor` until absent. `messageId` selects one turn. |
| `_caudra/session/changes/diff` | `sessionId`, `messageId`, `path` | `{source, path, kind, edits, truncated}` with one entry per edit in order |
| `_caudra/diff` | `path`, `before`, `after`, or a unified `patch` | `{before, after, structure}` plus `excerpt` for a patch. Over 256 KiB returns `invalid_params`. |

Both session methods report `source: "toolOutputs"` from saved file tool results, including `batch`. An unknown prompt ID or a path the turn did not edit returns `invalid_params`.

| Field | Meaning |
| --- | --- |
| `messageId` | Prompt that started the turn |
| `files` | Each has `path`, `kind` (`added`, `modified`, or `deleted`), `additions`, and `deletions`. `omittedFiles` counts files past 500. |
| `edits` | `type: "shown"` includes `before`, `after`, and [Workbench `structure`](/docs/serve/api/#workbench-api). `excerpt` marks text limited to surrounding lines. `type: "tooLarge"` means the edit would exceed 256 KiB of response text. |
| `mayMissEdits` | `true` when tools such as `shell`, `task`, or `code` could change files without reporting paths. Such turns appear even without listed files. |
| `unreportedBy` | Counts possible unreported calls by tool, for example `[{"tool": "shell", "count": 2}]`. Counts do not prove files changed. |

- Counts exclude refused, rejected, and cancelled calls, failed file edits, and calls known to be read-only. Successful `batch` children count even if the batch later stops. An unclassified shell command can count even if it only read files.
- Current servers include `unreportedBy` whenever `mayMissEdits` is true. Show no notice for an empty array or no listed files. If older servers omit the field, use a generic explanation.

## Editor saves (experimental)

Set `clientCapabilities._meta["caudra/editorSaves"]: true` in `initialize` to save pending edits before `drawing` or `sheet` reads or writes a file.

1. Handle `_caudra/editor/save` with `{sessionId, paths, named, file}` even for sessions you do not follow. Every opted-in connection gets the request. A hub's connection is asked only while remote control is on and not paused, and only when its roots hold every path.
2. Save edits in every editor matching `paths`. It includes `named` (the unresolved path), `file` (its destination), and any copy `sheet` writes.
3. Reply `{}` after all save attempts, even on failure. The call waits up to 2 seconds for all replies and still refuses to overwrite a version it did not read.

## App tabs

Set `clientCapabilities._meta["caudra/appsOpen"]: true` in `initialize` to display an [app UI](/docs/apps/#app-uis).

When `code` calls `apps.open(name)` for an installed app with a UI, each opted-in connection attached to that session gets `_caudra/apps/open` with `{name}`. The call returns the number reached.

## MCP resources (experimental)

Reading an MCP resource counts as a user action like `@server:uri` in the TUI and needs no approval.

| Method | Parameters | Response |
| --- | --- | --- |
| `_caudra/mcp/resources` | `sessionId` | `{servers, connecting}`. `connecting` is `true` while a server starts. Each resource provider lists its `server` name, `templates`, up to 500 `resources`, and `truncated` for more. |
| `_caudra/mcp/resource/read` | `sessionId`, `server`, `uri` | `{contents, truncated}`. Each entry has `type` (`text` or `blob`), `uri`, optional `mimeType`, and `text` or base64 `data`. |

- Each resource lists `uri`, `name`, and optional `title`, `description`, `mimeType`, and `size`.
- Reads cap total text at 256 KiB and blobs at 1 MiB. Blobs beyond the limit omit `data`.
- An unlisted URI must match a server template or the read returns `invalid_params`. Without servers the list is empty and reads return `invalid_request`.

## Change request text (experimental)

When `_meta.caudra.features` lists `changeRequestCompose`, `_caudra/changeRequest/compose` drafts a title and Markdown description like the [web UI](/docs/integrations/#create-a-pull-request).

| Parameter | Value |
| --- | --- |
| `sessionId` | Session whose model and directory to use |
| `base`, `head` | Propose `head` for `base`. Git checks local branches first, then remotes starting with `origin`. |
| `noun` | Kind of change request, such as `pull request` or `merge request` |
| `template` | Optional description template |

The response is `{title, body}`. The model sees up to 20 KiB each of commit messages and diffstat, 60 KiB of diff, and 8 KiB of template. Caudra marks cuts. Its spend counts toward the session's with the purpose `change_request`, and the request never enters the transcript.

Closing the session or sending `$/cancel_request` with the request ID stops Git and the model. Cancellation returns `request_cancelled` (`-32800`). [Provider errors](/docs/acp/#errors) match turn errors.

`invalid_params` identifies invalid inputs:

- `That branch name cannot be used`: `base` or `head` is empty, longer than 256 bytes, starts with `-`, or holds whitespace or a control character.
- `Name the kind of change request, such as pull request`: `noun` is blank, longer than 64 characters, or holds a control character.
- `The template is over 64 KiB`.
- `There is no branch here named <name>`.

`invalid_request` reports why generation failed:

- `The head branch has no commits that the base branch lacks`.
- `Git could not read the changes: <reason>`.
- `The model did not answer with a title and description`.
- `Only a session that runs on this machine can generate the text`.
- `This session cannot record what generating the text would spend`.
