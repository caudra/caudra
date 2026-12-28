---
title: "Event stream"
description: "The server-sent events at GET /api/events that keep the Caudra Serve page current."
---

`GET /api/events` keeps the web UI current through [server-sent events](https://html.spec.whatwg.org/multipage/server-sent-events.html). The page authenticates with its device token.

## Stream lifetime and reconnects

The page shows the server as reachable while the stream is open and reconnects immediately on scheduled renewal.

```mermaid
stateDiagram-v2
  state "Stream open" as open
  state "Renewing" as renew
  state "Unreachable" as lost
  [*] --> open : stream opens
  open --> renew : renew event
  renew --> open : new stream opens
  open --> lost : connection lost or timed out
  lost --> open : retry succeeds
  open --> [*] : sign-out or expiry
```

- The server closes a stream that falls too far behind after its opening events.
- The server ends each stream from time to time with a `renew` event. The page opens a new stream at once and keeps the current view until the new `snapshot` arrives, even if the connection drops between `renew` and the end of the stream.
- When the page loses the stream or hears nothing on it, it shows the server as unreachable and reconnects, waiting longer after each failed attempt.
- [Signing out the browser](/docs/serve/sign-in/#devices) or letting its sign-in expire ends the stream.
- At most 32 streams can be open at once. Additional requests get `503 Service Unavailable`. The page shows the reason.

## Opening events

Each stream starts with server information and a snapshot of all open sessions.

| Order | Event | Contents |
| --- | --- | --- |
| 1 | `info` | Server version and process as in `GET /api/info`. A version different from the page build prompts `Refresh` to load the new version. Unsaved editor drafts survive. |
| 2 | `snapshot` | Every open session. Later [status events](#status-event-fields) report changes. |
| After the snapshot | `nodes` | [Node details](#node-events) for every node that changed since server startup. Omitted if none changed. |
| After the snapshot | [Node lists](#node-lists) | Current lists for the server and linked nodes |
| After the lists | `devices` | A clock such as `{"clock": 4}`. Later events advance it on browser sign-in, sign-out, expiry, or mobile push registration or removal. An open [Devices](/docs/serve/sign-in/#devices) list refreshes on each change. |
| After the devices | `inbox` | The [inbox](/docs/messaging/web/#the-inbox) version, such as `{"version": 2}`, sent only when the server routes mail. Later events advance it when the inbox may have changed, and the page reads what it shows of the inbox again. |
| Last | `spaces` | The revision of the [spaces](/docs/spaces/), such as `{"revision": 12}`, sent only once you use spaces. Later events advance it when a space, its limits or what it holds changes, and the page reads the spaces again. |

## Node events

A `node` event updates `GET /api/nodes` results without polling whenever a node links, unlinks, reports policy, or undergoes removal or revocation. The opening `nodes` event lists objects of the same form: `{"node": "…", "online": true, "revoked": false, "instances": […]}`.

| Field | Meaning |
| --- | --- |
| `online` | At least one process on the node is linked. |
| `revoked` | This server revoked the node. |
| `"removed": true` | This server removed the node and no longer lists it. |
| `instances` | Process metadata and policies per instance, as in `GET /api/nodes` |
| `management` | `"managing"`, `"operational"`, or `"opted_out"` once the server holds the node |
| `"incompatible": true` | The last link attempt used an incompatible link protocol version. |
| `spaces` | How the node follows the hub's spaces, as in [`GET /api/nodes`](/docs/serve/node-api/#list-nodes). Omitted while spaces are not in use. |

## Node lists

After `snapshot` and on each change, list events identify the server as `"self"` or a [linked node](/docs/serve/nodes/) by ID in `node`. Revocation stops that node's list events.

| Event | Example | When it changes |
| --- | --- | --- |
| `projects` | `{"node": "self", "tree": […]}` | Project or worktree added or removed, or session opened outside existing projects. The tree matches `GET /api/n/self/projects`. Linked nodes include every process's projects with `instance` naming the source. Once you have a second [space](/docs/spaces/), `spaces` on a project lists the ID of its own space, then those it is shared with, and `project_id` is the ID of the [project](/docs/projects/). A folder that belongs to no project has neither. |
| `terminals` | `{"node": "self", "terminals": […]}` | Terminal starts, exits, or closes. Matches `GET /api/n/self/terminals`. |
| `sessions` | `{"node": "self", "clock": 3}` | Creation, rename, pin, archive, deletion, or save ahead of another session. Opening, closing, changing holders, or going private also advances the clock. The page then lists the sessions again. |
| `board` | `{"node": "self", "repository": "…", "clock": 7}` | The repository's [board](/docs/board/) changes. |
| `browser` | `{"node": "self", "project": "…", "running": true, "tabs": […], "install": {…}}` | [Browser](/docs/serve/browser/) starts or stops, a page opens, closes, or navigates, or a Chrome for Testing download progresses. Includes each project with a running browser or a status request. `tabs` and `install` match `GET /api/n/self/browser/<id>/status`. |

## Session status

A sidebar row shows the first applicable status in this order, including for TUI sessions. The icon indicates the status and the card names it.

| Status | Meaning |
| --- | --- |
| `Approval` | A tool needs approval. |
| `Secret` | The agent requests a secret such as an API token. |
| `Input` | A question or form needs an answer, or the TUI awaits provider sign-in. |
| `Plan` | A finished plan in Plan mode awaits implementation or refinement. |
| `Provider` | The model provider of the session or one of its subagents has no quota left, or has failed for two minutes. See [model provider problems](/docs/serve/chat/#model-provider-problems). |
| `Working` | A turn, subagent, or shell command runs, or the agent works without a prompt, for example on a completed background task. The spinner is violet during builds. Plan mode shows `Planning` with a pink spinner. The status lasts two seconds after work stops to keep the row in place across short pauses. |
| `Failed` | Nobody has viewed the failed last turn. |
| `Done` | A turn finished while you viewed another session and you have not reopened it. This browser remembers across reloads. `Mark all as read` under `Done` clears the status. |

If you have several [spaces](/docs/spaces/web/), the compact rows under `Needs you` and `Working` end with the space name. `Stopping` means the server has closed a session and is waiting for it to stop. Switching sessions keeps their streams attached.

### Open a subagent or shell command

Each session row, including the open session, shows separate icons and counts for running subagents and shell commands without changing row size.

- Point at a row for a card naming the first three subagents and counting the rest and running commands.
- The actions menu names up to eight subagents and counts commands. On touch screens, use the button or touch and hold the row. Finished subagents leave both lists.

Both lists offer the same actions:

| Select | Result |
| --- | --- |
| Subagent name | Opens the session, scrolls to the starting call, and opens the subagent conversation. |
| Shell command count | Scrolls to the newest running command and opens its card. For a background command on a wide screen, `Tasks` also opens at that task. |

### Terminal sessions

A terminal icon marks a TUI session and its card says `in terminal`. For a [linked node](/docs/serve/nodes/), the row shows `terminal on` and the node label. The mark disappears when the TUI exits or is killed.

The server reports changes to its own sessions and receives live updates from linked TUIs and `caudra node`.

- On Linux and macOS, even with `[link] auto_local` off or after `/link off`, the TUI or `caudra node` keeps a local-control link to the server sharing its state directory. The link carries only session ownership, status, and requests to [move a session to the server](/docs/serve/composer/#take-over-a-session).
- A Windows TUI does not link to a local server. Its sessions show only `in terminal`.

## Status event fields

After `snapshot`, each changed session gets a `status` event such as `{"session": "…", "state": …, "subagents": […], "more": 0, "holder": "server"}`.

| Field | Meaning |
| --- | --- |
| `node` | Node ID or `"self"` for the server |
| `state` | `"working"`, `"idle"`, `"done"`, `"error"`, a blocked state, or `null` when unreported. `"working"` covers a running turn and any subagents or shell commands still running afterward, including background work. |
| Blocked `state` | `{"blocked": "permission"}`, `{"blocked": "secret"}`, `{"blocked": "question"}`, `{"blocked": "auth"}`, `{"blocked": "plan"}`, or `{"blocked": "provider"}` |
| `holder` | `"terminal"` for a TUI, `"server"` otherwise, or `null` when closed everywhere. `"stopping": true` marks a server-closed session still stopping. |
| `held_by` | For a [linked process](/docs/serve/nodes/), `{"node": "…", "instance": "…", "kind": "tui", "pid": …, "tenure": …}`. `kind` is `"tui"`, `"headless"`, or `"server"`. `tenure` increases on takeover by another process behind the same instance, such as another TUI of a `caudra node`. |
| `"offline": true` | The process disconnected. Sessions stay listed because they can still run there. |
| `space` | ID of the session's [space](/docs/spaces/). Absent for `General` and until you use spaces. `null` if no space is decided yet, or if the server does not know the space the node named. |
| `subagents` | Each has `{"id": "…", "name": "…", "started_at_ms": …}` plus `"background"` when the holder reports whether it runs in the background. |
| `stall` | Why a model provider does not answer, such as `{"provider": "OpenAI", "cause": "spent", "until_ms": …, "subagent": {"id": "…", "name": "…"}, "more": 0}`. `cause` is `"spent"` or `"failing"`. `until_ms` is when the quota resets, if the provider said so. `subagent` is absent when the main agent waits, and `more` counts the other subagents that wait. Omitted when nothing stalls and for TUI sessions. |
| `shells` | Running command count including background commands. Omitted when unreported, for example by an older process. |
| `running_shells` | Newest 8 running commands, oldest first. Omitted when none listed. Each has `{"call_id": "…", "started_at_ms": …}` for the starting tool call and Unix time in milliseconds. Unknown time is `0` or absent. `"subagent"` identifies a subagent call and `"task"` a background task. |

### Todo progress

The optional `todos` field in `SessionStatus` shows main-agent progress in the sidebar without opening chat, including for linked sessions.

| Field | Meaning |
| --- | --- |
| `done`, `cancelled`, `total` | Counts across the full list |
| `items` | Up to 48 consecutive entries around the focus with `text` and `status`. Long text reduces the count. |
| `first` | Zero-based index of the first included entry in the full list |
| `focus` | Zero-based index of the in-progress item or first pending item. Absent if neither exists. |
