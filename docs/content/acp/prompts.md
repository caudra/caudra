---
title: "Prompts and turns"
description: "Send, retry, cancel, steer, and queue prompts over ACP, and read the updates a turn sends."
---

## Prompts, cancellation, and steering

To retry `session/prompt` after a disconnect, check for `promptRetry` in the session's `_meta.caudra.features`, then resend with the same `_meta.caudra.messageId` in that session. If the original is queued or running, both requests get its answer. The session keeps its latest 256 answers and returns the original result for those IDs. If only the session history still holds the message, the retry gets `stopReason: "end_turn"` without the original usage. None of these retries runs the prompt again.

Every prompt has an id. Caudra takes it from the request's `_meta.promptId` when that is a string and generates one otherwise. An id longer than 128 bytes is refused with an invalid-params error that names the limit. Every `session/update` the turn sends carries it in `_meta.caudra.promptId`, beside `controller`, the `{id, label}` of the connection that sent the prompt, and `runId`, the run that took the prompt in. The `user_message_chunk` that shows the prompt to other connections carries them too. The prompt response carries `_meta.caudra` with `promptId`, `durationMs`, and `usage`, the turn's token usage in full. A turn Caudra starts on its own, such as the one that reports a finished background task, answers no prompt, and its updates carry no `promptId`. A prompt sent while it runs waits for it to end. Caudra starts a turn of its own for a finished background task, a [message from another session](/docs/headless/#cross-session-messaging) that is not [quiet](/docs/messaging/#quiet-messages), a goal check-in, a hook, or to resume a turn a restart cut off. A prompt or steer that is waiting always starts first.

A `resource_link` block whose `file://` URI names a file in the session's working directory reaches the agent as an [@ mention](/docs/context/#mention-a-file-with) of that file does in the TUI. Caudra reads the file when the prompt is sent and puts its contents in the request ahead of the prompt. A link to a file outside the working directory, or to one that does not exist, fails with `invalid_params` and `a file resource link must name a file in the session's directory: <uri>`. A link to a directory, or with another scheme, reaches the agent as the text `[Resource: <uri>]`. A link to a PDF attaches the file, as a [PDF mention](/docs/context/#mention-a-file-with) does. A linked PDF that would take the prompt past the 16 MiB or page limits below reaches the model as a note, and the turn still starts.

A prompt takes text, images, embedded text resources, and PDFs. Caudra cannot pass any other embedded binary resource to the model. A prompt that carries one fails with `invalid_params` and `Caudra cannot pass a binary resource to the model: <MIME type>`, and no turn starts.

A PDF is a `resource` block whose `mimeType` is `application/pdf` and whose `blob` holds the file in base64. Caudra stores it in the media store and puts it in the request ahead of the prompt's text. A model that cannot read PDFs gets a note in its place with the file's name and page count. The PDFs in one prompt may total 16 MiB. A prompt over that fails with `invalid_params` and `this prompt's PDFs are too large to send`. The pages one request may carry depend on the model, as [`webfetch`](/docs/tools/#webfetch) describes, and fetched and attached PDFs share them. A prompt whose PDFs have more pages fails with `invalid_params` and `this prompt's PDFs have more pages than the model reads in one request`. Caudra counts a PDF's pages from the page objects in the file, or from its size when it cannot read them all, so the count can be higher than the real one.

A client that opted into structured output sees a prompt's PDFs as one more `user_message_chunk` with empty text, under the prompt's `messageId`. Its `_meta.caudra.documents` lists each PDF with `url`, `filename`, `page_count`, and `stored`. `stored` holds the file's `sha256` and `bytes`, and the [media endpoints](/docs/serve/previews/) serve the file by that hash. The list holds the PDFs sent in the prompt and the ones its resource links and `@` mentions attached. A `session/load` replay sends the chunk after the prompt's text. During a turn, Caudra sends it once the turn has stored the PDFs, after the echo, to every structured client, the prompter's included. Other clients do not receive that chunk.

The cancellation rules below describe sessions started by ACP. Shared native sessions use their owner's [run-fenced cancellation](/docs/acp/session-controls/#shared-native-queues-and-boundaries). The busy-session rule, steering, and the [prompt queue](#prompt-queue-experimental) work the same way in every session, a session a TUI tab runs included.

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
- `session/cancel` drops the prompts its connection queued behind the cancelled run and answers each one `cancelled`. Prompts other connections queued stay, as [Shared native queues and boundaries](/docs/acp/session-controls/#shared-native-queues-and-boundaries) describes. A cancel whose `_meta.caudra.runId` names a turn Caudra started on its own stops only that turn, and the queued prompts run next. A prompt sent after the cancel waits for the next turn. `session/close` answers every prompt `cancelled`, except in a session a TUI tab runs, where it only detaches the connection. `$/cancel_request` naming a queued prompt removes it and answers only that one `cancelled`.
- A queued prompt stays in the queue when the connection that sent it closes, as when a browser tab reloads. Every connection still lists it, and it runs in its turn. This holds in a native session that an ACP host shares too.
- `/compact` sent while a turn runs waits in the `compact` lane. Its prompt is answered when the compaction ends, as [Slash commands](/docs/acp/#slash-commands) describes. A compaction that fails answers it with an error.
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

A session this connection does not have open fails with `-32002`. After every change to the queue's revision, every connection attached to the session with [structured output](/docs/acp/structured-output/) gets `_caudra/queue/changed` with `sessionId` and the listing's fields, once per revision, and never one at a revision older than one it already got. That includes a turn taking an entry, a cancel dropping one, and every change a person makes in the TUI. A connection without structured output gets it only when a connection changes the queue, or a turn takes or drops a prompt that waited.

A session whose owner cannot place, send on, or read the whole of a queued prompt, such as one another Caudra process hosts, leaves `queue/place`, `queue/send`, `queue/content`, and `queue/replace` out of its features. There, `_caudra/queue/place`, `_caudra/queue/send`, and `_caudra/queue/get` fail with an unsupported-control error, and an `interrupt` admission can fail too.

## Turn updates

- **Message ids.** Every message and thought chunk carries a `messageId`, and so does every prompt chunk a load replays. A message keeps its id when the session is loaded later. Each run of thinking in a message gets `<message id>:thought:<n>`.
- **Tool calls.** Every tool call names its tool in `_meta.caudra.toolName`. A shell call's `rawOutput` is `{stdout, stderr, exitCode}`, beside the output as text. A write that replaces a file sends a diff of the whole old and new file. A call still running when its turn ends or is cancelled is reported `failed` with the text `Cancelled` before the prompt is answered.
- **Plans.** The agent's todo list is sent as a `plan` update. While the model writes a `todo_write` call, the plan grows by one entry each time an item is finished, and the stored list replaces it when the call completes. If the call fails, or its turn ends before the call runs, the client gets the last list a call stored, or an empty plan if no call in this process has stored one. Cancelled items are left out of the plan.
- **Usage.** A `usage_update` follows every model response, and every load, resume, or fork. It carries the context gauge and the session's spend so far, including side calls such as titles and compaction. After a load, the gauge is estimated from the stored conversation. The prompt response repeats the turn's usage in `usage` and in `_meta`.
- **Compaction and retries.** An editor that advertises `session.compaction` sees a `compaction_update` when compaction starts and when it completes, fails, or is cancelled. An editor that advertises `session.notices` gets a warning `notice` each time a provider request is retried. Other editors get neither. A loaded session does not replay past compactions.
- **Stop reasons.** A provider refusal or content filter ends the prompt with stop reason `refusal`.
