---
title: "Prompts and turns"
description: "Send, retry, cancel, steer, and queue prompts over ACP, and read the updates a turn sends."
---

## Prompts, cancellation, and steering

Send `session/prompt` to start a turn and match its `session/update` notifications by prompt ID.

| Field | Use |
| --- | --- |
| `_meta.promptId` | Supply a string up to 128 bytes. Caudra generates an ID for other types or a missing field. Longer IDs return `invalid_params` naming the limit. |
| `_meta.caudra.promptId` | Identifies the prompt on every turn update and response. Updates also include `controller` (`{id, label}` of the sender) and `runId` for the run that took the prompt. |
| `_meta.caudra.messageId` | Choose the message ID for [retries](#retry-after-a-disconnect) and [rewind](/docs/acp/sessions/#rewind-retry-and-fork-experimental). |
| `_meta.caudra` in the response | `promptId`, `durationMs`, and full turn token `usage` |

In shared sessions such as `caudra serve`, other connections get a `user_message_chunk` with `messageId` and the same update metadata. Once a turn accepts a steer or queued prompt, the sender also gets this echo. Show the echoed text and images in conversation order, including edits that reached the queue first.

Caudra can start a turn to report a finished background task, deliver a [message from another session](/docs/headless/#cross-session-messaging) unless [quiet](/docs/messaging/#quiet-messages), check a goal, run a hook, or resume interrupted work. These turns have no prompt response or `promptId`. Waiting prompts and steers take priority before an automatic turn starts. Prompts arriving during it wait for it to end.

### Retry after a disconnect

If `_meta.caudra.features` lists `promptRetry`, resend `session/prompt` in the same session with the same `_meta.caudra.messageId` to avoid duplicate work.

| Original prompt | Retry result |
| --- | --- |
| Queued or running | Both requests get the same answer without another queue entry. |
| Among the latest 256 answers | The session returns the original result. |
| Only in history | `stopReason: "end_turn"` without the original usage. |

### Attach files and PDFs

`session/prompt` accepts text, images, embedded text resources, PDFs, and resource links.

| Content block | What the agent receives |
| --- | --- |
| `resource_link` with a `file://` URI that names a file in the session's working directory | File contents at send time before the prompt, like a TUI [@ mention](/docs/context/#mention-a-file-with). A PDF attaches as a document. Over-limit linked PDFs become notes and the turn still starts. |
| Link to a directory or another URI scheme | `[Resource: <uri>]` as text |
| `resource` with `mimeType` of `application/pdf` and base64 `blob` | PDF before the prompt text. Models without PDF support get a note with filename and page count. |

Invalid attachments prevent the turn from starting. `invalid_params` identifies the problem:

| Condition | Message |
| --- | --- |
| Missing file or path outside the working directory | `a file resource link must name a file in the session's directory: <uri>` |
| Other embedded binary resource | `Caudra cannot pass a binary resource to the model: <MIME type>` |
| Embedded PDFs total over 16 MiB | `this prompt's PDFs are too large to send` |
| PDFs exceed the model's [page limit](/docs/tools/#webfetch), shared with fetched PDFs. Estimates can exceed actual pages. | `this prompt's PDFs have more pages than the model reads in one request` |

Only [structured clients](/docs/acp/structured-output/) get an extra empty-text `user_message_chunk` under the same `messageId` for PDFs, including links and `@` mentions.

- Live, every structured client including the sender gets it after the echo once the files are available. `session/load` replays it after the prompt text.
- `_meta.caudra.documents` lists `url`, `filename`, `page_count`, and `stored` per PDF. Use `stored.sha256` with the [media endpoints](/docs/serve/previews/). `stored.bytes` gives the size.

### Cancel and replace a turn

In ACP-started sessions, `session/cancel` ends the running turn with stop reason `cancelled`. A prompt sent after the cancel, before the cancelled prompt is answered, waits for that answer and then starts the next turn. Editors such as Orca steer this way. Shared native sessions use [cancellation by run ID](/docs/acp/session-controls/#shared-native-queues-and-boundaries).

- Caudra answers the prompt exactly once, also when the cancel arrives before the turn starts or while it settles. After 5 seconds it reports remaining calls as `failed` and answers even if the agent has not stopped.
- Open permissions and questions count as denied. Dismiss them on `$/cancel_request`.
- A second cancel cancels the waiting replacement too. An idle cancel leaves future prompts alone.
- Cancellation stops autopilot and pauses hooks until a client sends the [hook control](/docs/acp/session-controls/#hook-controls) action `resume`.

To cancel one request, name it in `$/cancel_request`:

| Target | Effect |
| --- | --- |
| Running `session/prompt` | Same as `session/cancel` |
| Queued prompt | Removes only that prompt and answers `cancelled` |
| Active replay or request waiting for replay, session startup, or close | `request_cancelled` (`-32800`) |
| [Change request text](/docs/acp/sessions/#change-request-text-experimental) | Stops generation |
| Other requests | Run to completion |

### Steer a running turn

Caudra advertises `agentCapabilities._meta.caudra.steering: true`. A prompt sent with `_meta.caudra.delivery: "steer"` while a turn runs joins that turn instead of being refused, in every session, a session a TUI tab runs included.

| Condition | Result |
| --- | --- |
| Another step in the same mode | The agent reads the steer at that step as in the TUI. At turn end the steer shares the stop reason or failure. `_meta.caudra.steeredInto` names the original prompt ID. |
| Turn ends before reading it | The steer waits for its own turn ahead of queued prompts, even after a profile switch. Its answer omits `steeredInto`. |
| Cancellation | Unread steers from the cancelling connection get `cancelled`. Other connections' steers stay queued. Steers sent after cancellation while the turn stops fail. |
| Plan choice queues or stops work | Normal queued or interrupting prompt response without `steeredInto` |
| No running turn | Ordinary prompt |

`/compact` cannot steer. A second prompt to a busy session returns `invalid_request` (`-32600`) unless the turn was cancelled or the prompt steers, queues, or interrupts.

### Prompt queue (experimental)

Set `_meta.caudra.delivery` on `session/prompt` to choose when a busy session takes the prompt, as the [TUI queue](/docs/queue/) does, in every session, a session a TUI tab runs included. When a turn ends, Caudra picks the next turn in this order.

```mermaid
flowchart TD
  A[Turn ends] --> B{Interrupt waiting?}
  B -->|Yes| C[Run interrupt]
  B -->|No| D{Unread steer?}
  D -->|Yes| E[Run steer]
  D -->|No| F{Queued prompts?}
  F -->|Yes| G[Run next prompt or batch]
  F -->|No| H[No queued work]
```

| Delivery | Behavior |
| --- | --- |
| `_meta.caudra.delivery: "queue"` | Wait for a turn. In an idle session this is an ordinary prompt. |
| `_meta.caudra.delivery: "interrupt"` | Stop the current turn and run next, ahead of unread steers and queued prompts. |
| `steer` | [Join the running turn](#steer-a-running-turn) if it takes another step in the same mode. |

Each queued prompt gets its answer at the end of its turn. With `separate` delivery, each queued prompt runs as a turn of its own, in order. With `batch`, they run together in one turn, as the TUI's `Together` mode does. Choose with `_caudra/queue/delivery`. `/compact` waits in the `compact` lane and returns the [compaction result](/docs/acp/#slash-commands) or error.

| Event | Waiting prompts |
| --- | --- |
| Turn failure | Only prompts the turn took receive the error. The rest keep waiting. |
| `session/cancel` | Drops the caller's queued prompts behind that run as `cancelled`. Other connections' prompts remain. Later prompts wait for the next turn. |
| `_meta.caudra.runId` targets an automatic turn | Stops only the turn. Queued prompts run next. |
| `session/close` | Answers all prompts `cancelled` except for TUI tabs, where it only detaches. |
| Disconnect or browser reload | Entries remain listed and run in order, including in [shared native sessions](/docs/acp/session-controls/#shared-native-queues-and-boundaries). |

### Plan prompts while Build work runs (experimental)

When Plan mode overlaps earlier work outside Plan, such as a Build turn or subagent, a client can offer the TUI's choice to wait or stop.

1. Set `clientCapabilities._meta["caudra/planChoice"]: true` in `initialize` and check for `prompt/planChoice` in session features.
2. Ask the user and send `_meta.caudra.planChoice` on `session/prompt`.

| Choice | Result |
| --- | --- |
| `"queue"` | The prompt waits in the queue until the work started outside Plan and its reports finish, then runs in Plan, as `Queue in Plan` does. Work in a runtime that failed or is unavailable never holds it. |
| `"stop"` | Like `delivery: "interrupt"`, replaces the work and stops background tasks and shells too. |
| Missing when required | `invalid_request` with `data.kind: "planChoice"`. Nothing queues. Ask and resend. |
| Other value | `invalid_params`. When no choice is needed, Caudra ignores the field. |

In a session no TUI tab owns, a Plan prompt sent with `"stop"`, or one that starts after a stop failed, stops that work first. If the work does not stop, the prompt fails with `data.kind: "stopFailed"` and is not queued. Send it again to retry the stop.

- A client without the flag is never refused for a missing choice. Its Plan prompt that meets such work waits as with `"queue"`, whatever its `delivery`. So does one from a TUI tab linked to a `caudra serve` or headless session.
- A TUI tab linked to another process omits `prompt/planChoice`. Omit the field there. Supplying it returns `invalid_request`.
- To stop work, send `session/cancel` without `runId` to withdraw your prompts too, or `_caudra/queue/admission` with `interrupt` to keep the waiting entry and run it next.
- After a switch back to Build, the session refuses that admission for a Plan prompt still waiting, and `_caudra/queue/send` refuses a held Plan prompt with `planChoice`. An edit keeps the prompt in Plan. Delete it and send it again to run it in Build, or let it run in Plan when the work ends.
- A waiting prompt blocks rewind and revert like any queued prompt.

### Read the prompt queue (experimental)

`_caudra/queue/list` takes `sessionId` and returns `{revision, delivery, items}`, where `delivery` is `separate` or `batch`. The `items` come in the queue's own order with the lanes mixed, so group them by lane. Within a lane, the order is the order in which turns take the entries.

| Item field | Value |
| --- | --- |
| `id` | Entry to read or change |
| `messageId` | Saved message ID from `_meta.caudra.messageId` or Caudra. Can be `null`. |
| `lane` | `submitted`, `queue`, `steer`, `interrupt`, `held`, or `compact`. A `held` entry, saved when the session closed or held by a person in the TUI, runs only once it is sent again. |
| `controller` | `{id, label}` of the submitting connection or `null` for the owner |
| `summary`, `editing` | Prompt text and whether the TUI editor has it open |
| `mode` | `build` or `plan` at execution, `null` for `/compact` or held prompts saved without a mode |
| `attachments` | Counts `{images, documents, commits, mentions}`. Held prompts saved on close count only images. |

To fill an editor, send `_caudra/queue/get` with `sessionId` and `id` without `expectedRevision`. Read-only `{prompt}` contains complete `session/prompt` blocks including images and documents, or `null` if gone.

`_caudra/queue/changed` carries `sessionId` and the listing fields:

- [Structured clients](/docs/acp/structured-output/) attached to the session get each new revision once in increasing order, including TUI edits, cancellations, and turns taking entries.
- Other clients get updates only for changes by connections or turns taking or dropping waiting prompts.

### Edit the prompt queue (experimental)

Send `sessionId` and the latest listing's `revision` as `expectedRevision` for every change. An unopened session returns `-32002`.

| Method | Other params | What changes |
| --- | --- | --- |
| `_caudra/queue/edit` | `id`, `prompt`, optional `replaceAttachments` | Replaces text while keeping position, lane, mode, message ID, and controller. |
| `_caudra/queue/remove` | `id` | Removes one entry and answers its `session/prompt` `cancelled` |
| `_caudra/queue/move` | `id`, `up` | Moves one entry up or down |
| `_caudra/queue/place` | `id`, `before` | Puts the entry right before the entry `before` names. With `before: null`, it goes to the end of its lane, ahead of the next waiting `/compact` |
| `_caudra/queue/admission` | `id`, `admission: "queue" \| "steer" \| "interrupt"` | Changes how the entry is admitted. `interrupt` stops the running turn and runs the entry next, as `Replace` does in the TUI |
| `_caudra/queue/send` | `id` | Sends a held entry on, as `Send now` does in the TUI. It waits in the `queue` lane, or starts a turn when the session is idle |
| `_caudra/queue/delivery` | `delivery: "separate" \| "batch"` | Chooses separate turns or a batch for the next turn |

Editing follows `session/prompt` rules. Repeat a command to keep its context.

- By default supplied images and documents replace existing ones. Supplying neither keeps both. `replaceAttachments: true` uses exactly the supplied set.
- Commits and mentions remain if their text remains. Another process hosting the session replaces all content and keeps no commits.
- Place only `queue` or `steer` entries within the same lane, without passing `/compact`. Placing a held, interrupt, or compact entry or targeting a held entry returns `otherLane`. An unchanged position returns `notApplied` without a reason or revision change.
- `interrupt` admission assigns a new `id`. Early refusal (`closed`, `planChoice`, or `busy`) leaves the entry and running turn unchanged. Later refusal explains why and restores the original ID behind surviving predecessors and ahead of later compactions. If the session stopped accepting prompts, the entry becomes `held`.

Owners with limited controls, including remote hosts, omit `queue/place`, `queue/send`, `queue/content`, and `queue/replace`. Their `_caudra/queue/place`, `_caudra/queue/send`, and `_caudra/queue/get` return unsupported-control errors. An `interrupt` admission can also fail.

Changes return `{outcome, queue}` with the updated listing.

| `outcome.status` | Meaning |
| --- | --- |
| `applied` | The change took effect. |
| `stale` | `expectedRevision` differs from `actualRevision`. Both are included. Nothing changed. Reload instead of retrying the old revision. |
| `notApplied` | `reason` explains refusal. Without one there was nothing to change. |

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

## Turn updates

`session/update` streams conversation and tool progress before the prompt response.

| Update | Client behavior |
| --- | --- |
| Messages and thoughts | Use `messageId` across reloads, including replayed prompt chunks. Each thinking run has `<message id>:thought:<n>`. |
| Tool calls | Read `_meta.caudra.toolName`. Shell calls include text and `rawOutput` with `{stdout, stderr, exitCode}`. A write that replaces a file sends a diff of the whole old and new file. Calls still running at turn end or cancellation report `failed` with `Cancelled` before the response. |
| `plan` | The agent's todo list. While the model writes a `todo_write` call, the plan grows by one entry each time an item is finished, and the saved list replaces it when the call completes. Failure or turn end before execution restores the last list saved in this process, or an empty plan. Cancelled items stay out. |
| `usage_update` | After each model response, load, resume, or fork, show context and cumulative session spend including titles and compaction. Load estimates context from saved history. Prompt responses repeat turn totals in `usage` and `_meta`. |
| `compaction_update` | Advertise `session.compaction` for start, completion, failure, and cancellation. Load skips past compactions. |
| Warning `notice` | Advertise `session.notices` for each provider retry. |

A provider refusal or content filter ends the prompt with stop reason `refusal`.
