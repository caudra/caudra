---
title: "Caudra Serve API"
description: "The HTTP routes of Caudra Serve: sessions, projects, terminals, devices, media, and the workbench."
---

Caudra Serve accepts HTTP requests from the web UI, Caudra Mobile, and your scripts. For node management and lending, see [Node and hub API](/docs/serve/node-api/).

## Authentication and origins {#answers-and-authentication}

For `/api` requests other than sockets, send the server secret or a device token as `Authorization: Bearer <token>`.

| Routes | Credential |
|---|---|
| The chat socket `GET /api/acp?node=self`, and the terminal, worktree stream, and browser viewer sockets under `/api/n/<node>/` | A one-time ticket instead of a bearer token |
| The pages, `POST /auth/login`, `GET /link`, `POST /link/gather`, and `POST /auth/challenge` | None |
| Routes under `/f/<node>/`, which are outside `/api` | None. The ticket or capability in the URL opens each one |
| The [webhook](/docs/messaging/programs/#webhooks-and-machine-senders) and [event stream](/docs/messaging/programs/#stream-events-to-a-program) routes under `/mail/` | An ingress token only, never the secret or a device token. A request may come without an `Origin` header |
| `POST /api/login-code` and `POST /api/shutdown` | The secret only. A signed-in browser gets `403 Forbidden` |
| `POST /api/restart` | The secret or a device token, so a signed-in browser can restart the server |
| Routes under `/api/spaces` | A device token only. The secret gets `403 Forbidden`, because only you may see and change every [space](/docs/spaces/). A change sends the `ETag` of the last read as `If-Match`. It gets `428` without one, and `412` once something else has changed the spaces |

The server checks the origin of browser requests that change data or open a socket:

- The rule covers `POST`, `PUT`, `PATCH`, and `DELETE`, `POST /auth/login` among them, and every socket.
- The `Origin` header must be `http://` and the address the request names in its `Host` header, or an origin that `allowed_origins` in [`[serve]`](/docs/configuration/#serve) lists. Comparing with `Host` rather than the port the server listens on lets a page reached through an `ssh -L` tunnel work.
- Any other origin gets `403 Forbidden`.
- Outside `/mail/`, a request without `Origin`, such as one from a script, passes this check only with the secret.

No response may be cached except the web UI's files, as [Web UI](/docs/serve/web-ui/) describes. The page loads only its own scripts and styles, no other site may frame it, and it sends no referrer.

## Node routes

Routes for one machine's sessions, projects, worktrees, terminals, media, and built-in browser start with `/api/n/<node>/`. The server's own machine is the node `self`, so `/api/n/self/projects` lists this machine's projects.

- Other [linked processes](/docs/serve/nodes/) share a node ID when they use the same machine identity. Each process has its own instance ID.
- The chat socket names its node in the query, as `/api/acp?node=self`.
- The web UI and the app open one chat socket for each session they show on a linked node, as `/api/acp?node=<id>&session=<id>`. The node routes it to the process that holds the session. The socket that starts new sessions names no session.

| Request | Answer |
|---|---|
| Any request without a valid credential, whatever node it names | `401 Unauthorized`, so nobody learns which IDs exist |
| A node the server does not know | `404 Not Found` |
| A paired node that is not linked now | `503 Service Unavailable` |
| A chat socket that names no node | `400 Bad Request` |
| A path whose first segment after the node ID starts no node route, such as `/api/n/<node>/f/…` or `/f/<node>/unknown` | `404 Not Found` from the server. The request never reaches the node |

## Frame and download routes

What a frame, a media element, or a download link loads is under `/f/<node>/`, such as the [preview and playback URLs](/docs/serve/previews/) that tickets open. These routes take no credential, because the ticket or capability in the URL opens each one.

- A route answers under either `/api/n/<node>/` or `/f/<node>/`, never both, so `/api/n/self/media/<sha256>/frame` and `/api/n/self/f/media/<sha256>/frame` get `404 Not Found`.
- The server adds its own `Content-Security-Policy` header to every reply under `/api/n/<node>/` and `/f/<node>/`, its own refusals among them, beside any policy the node sets. Browsers enforce both, so a node can only make its policy stricter.

| Replies | Server's `Content-Security-Policy` |
|---|---|
| Under `/api/n/<node>/` | `sandbox; default-src 'none'` |
| Under `/f/<node>/` | `sandbox allow-scripts allow-popups allow-modals allow-downloads; frame-ancestors 'self'`, so node content runs in an opaque origin and cannot read the page's device token |
| Under a [page capability](/docs/serve/previews/#html-files) | The same as under `/f/<node>/`, without `frame-ancestors` |

A node's reply reaches the browser with only these headers:

- Headers that describe its content, such as `Content-Type`, `Content-Length`, `Content-Range`, `ETag`, and `Cache-Control`.
- The WebSocket handshake headers.
- Under `/f/<node>/`, its CORS headers.

Every other header, such as `Set-Cookie`, `Location`, or `Clear-Site-Data`, never reaches the browser. When a node answers with a redirect, the browser gets `502 Bad Gateway` instead, so a node cannot send the browser and its device token to another path on the server.

## Choose a process on a linked node

A linked node can run several processes, and each request goes to one of them. Linked-node HTTP routes and the chat socket take these query parameters:

| Parameter | Accepted by | Selects |
|---|---|---|
| `instance=<id>` | HTTP routes and the chat socket | That process |
| `session=<id>` | The chat socket | The process that announced the session |
| `new_session=true&cwd=<absolute-path>` | The chat socket | A process for a new session in `cwd` |

The server picks the process by these rules:

- An explicit `instance` selects that process even when another one announced the session. That process's `not_served` refusal is final. An `instance` that is not linked gets `404 Not Found`.
- A TUI serves only its sessions. Terminal, browser, workbench, and management requests never go to a TUI, and such a request whose `instance` names a TUI gets `403 Forbidden`. On the hub's own machine, when only TUIs link a node, the server answers those requests itself.
- Without `instance`, an announced session goes to the process that announced it. An offline owner gets `503 Service Unavailable` with `The session's instance is offline`.
- For an unannounced saved session, a new session, or a node-level request, the server prefers `caudra node` among eligible processes. Otherwise it picks the one linked longest. An unannounced saved session never goes to a TUI unless you specify its `instance`.
- The hub compares path components after it resolves `.` and `..`, so a root of `/foo` does not admit `/foobar`. The selected process resolves symlinks and checks its roots again.
- A node's roots include the worktrees it keeps for repositories inside them. The `201` reply to `POST /projects/{id}/worktrees/fresh` reaches the browser only once the hub has the node's policy with the new worktree, or after 5 seconds.
- A refusal never makes the server try another process.

When no process admits a request, the server returns `403 Forbidden`, or `404 Not Found` for a session no process serves. The JSON refusal has a `kind`, an `error`, and `candidates`, which lists each process's `instance`, `process_kind`, `pid`, and `reason`.

| Candidates | `error` |
|---|---|
| None | `No linked instance admits this request` |
| One | The process's reason |
| Several | Each reason with the process kind and PID, such as `TUI (PID 4242): …` |

## Sessions on a TUI host

A TUI host exposes only its open, non-private tabs through ACP and HTTP. Stored sessions that are not open there and private tabs look the same as unknown sessions, in searches, project lists, counts, and media requests too.

A worktree removal through a TUI runs in these steps:

1. The TUI asks each tab open in the worktree to leave.
2. A tab refuses when it is busy or already leaving for another removal. Then no tab leaves, and the removal is refused.
3. When every tab agrees, each saves its session and moves to the same directory in the main checkout, or to the main checkout itself when that directory does not exist.
4. The removal goes ahead.

These rules apply to the removal:

- A tab that moves keeps its session, its chat in the page, and its place in the TUI. The other tabs and the TUI's own directory stay where they are.
- A prompt sent after the move runs in the main checkout.
- A bare repository has no checkout to move to, so tabs in its worktrees close instead. The TUI's only tab refuses.
- While the removal runs, the TUI refuses new prompts and new sessions in that worktree.
- A worktree that holds a session the TUI does not expose is refused as unknown.
- When a removal through a TUI stops after git removed the worktree, listing the projects again moves the sessions that removal recorded as leaving, the sessions the TUI does not expose among them.
- Worktree creation through a TUI updates only the sessions that the TUI exposes.

## Server

These routes report on the server, rename it, and stop or restart it.

| Route | What it does |
|---|---|
| `POST /auth/login` | Trades a sign-in code for a device token, as [Sign in with a code](#sign-in-with-a-code) describes |
| `GET /api/info` | Returns `version`, `pid`, `started_at`, `host`, the machine's host name, and `name`, the server's name as [Nodes](/docs/serve/nodes/) shows it, as JSON |
| `PATCH /api/hub` | Renames the server from `{"label": "…"}`, or goes back to its host name with `{"label": null}`, and returns what `GET /api/info` returns. An empty label or one over 64 characters gets `422 Unprocessable Entity` |
| `POST /api/login-code` | Returns a fresh sign-in code as `{"pid": …, "code": "…", "addresses": ["100.64.0.2:22837"], "pairing": "…"}`: the server's `pid`, the addresses other devices reach it at, and the code's `pairing`. `GET /api/devices/invitations/<pairing>` says what became of the code |
| `POST /api/shutdown` | Stops the server and answers `202 Accepted` first |
| `POST /api/restart` | [Restarts](/docs/serve/#restarting) the server and answers `202 Accepted` first. A binary that fails its check, a server that is already stopping, and one that cannot restart itself get `409 Conflict`, with why |
| `POST /api/restart?migrate=true` | Confirms a [database migration](/docs/serve/#database-migration-on-restart) after `409 Conflict` with `Database migration required.` This allows Serve to save, stop, and reopen idle hosts. A busy host or another process holding the database still blocks migration |

### Sign in with a code

`POST /auth/login` trades a sign-in code for a device token.

| Body | Answer |
|---|---|
| `{"code": "…"}` | `{"token": "…"}` |
| `{"code": "…", "pairing": true}`, as the app sends | The token and `"pairing": {…}`, in the shape `GET /api/devices/self/pairing` returns |

- When the server cannot open `pairing.key`, it refuses a request with `"pairing": true` with `503 Service Unavailable` and a JSON body with reason `pairing_unavailable`. The message names the file or directory to fix. A browser still signs in.
- When the server cannot save the browser's record, it answers `500 Internal Server Error`, with why.

## Session hosts

`GET /api/session-hosts` lists [session hosts](/docs/serve/#session-hosts) on the local server without starting them.

| Response field | Value |
|---|---|
| `enabled` | Whether Serve starts a host when you start a local chat or resume a saved local chat that no process owns |
| `build` | The server's build ID |
| `hosts` | An array of objects with `session`, `state`, and `busy`. Each can also include `pid`, `generation`, `build`, and `version`. The generation identifies one run of a host |

The `state` is `running` if the host answered and `unavailable` otherwise. The list omits stopped and sleeping hosts. Opening or reloading a chat starts its host again.

`POST /api/session-hosts` takes a JSON object with `action` and one target:

| Target | Actions | Example |
|---|---|---|
| `session`, a local session ID | `start`, `stop`, `restart` | `{"action":"start","session":"<id>"}` |
| `idle: true` | `stop`, `restart` | `{"action":"restart","idle":true}` |

Add `"force": true` to a `stop` or `restart` of one session to act on its host even while it is [busy](/docs/serve/#update-session-hosts). A `start` or an `idle` request with `force` gets `400 Bad Request`.

The response has a `results` array. Each entry names the `session` and includes `error` if the action failed or skipped that session. Check each result, since a busy host refuses a stop or restart without `force`.

## Sessions, projects, and terminals

These routes list and change the sessions, projects, worktrees, and terminals of a node.

| Route | What it does |
|---|---|
| `POST /api/acp/ticket` | Returns a one-time ticket for the chat socket as `{"ticket": "…"}` |
| `GET /api/acp?node=self` | Opens the chat socket, as [Chat](/docs/serve/chat/) describes. It takes the ticket instead of a bearer token |
| `GET /api/n/self/sessions/search?q=…&project=…&space=…&archived=…` | Searches stored sessions, as [Session search](#session-search) describes |
| `GET /api/n/self/sessions/held` | Lists the sessions another process holds open, as [Sessions another process holds](#sessions-another-process-holds) describes |
| `POST /api/n/self/sessions/<id>/take-over` | Opens a session that a TUI holds in the server, as [Take over a session from a TUI](#take-over-a-session-from-a-tui) describes |
| `GET /api/n/self/sessions/projects` | Lists the directory of every session on this machine that the sidebar can list, the most recently used first, as a list of absolute paths |
| `GET /api/n/self/projects` | Lists the [projects](/docs/serve/projects/) as JSON |
| `POST /api/n/self/projects` | Adds the directory sent as `{"path": "…"}`, an absolute path, and returns its project with `201 Created`. With `"git": true`, a directory outside every git repository becomes one first. When `git init` fails, nothing is added and the answer is `500` |
| `GET /api/n/self/folders?path=…&hidden=…` | Lists subfolders for the folder browser, as [Folder browser](#folder-browser) describes |
| `POST /api/n/self/folders` | Creates a folder, as [Folder browser](#folder-browser) describes |
| `GET /api/n/self/projects/<id>/worktrees` | Lists the project's checkouts, the main one first |
| `POST /api/n/self/projects/<id>/worktrees` | Takes `{"branch": "…", "base": "…"}`, both optional. Returns a new worktree with `201 Created` or an existing checkout with `200 OK` |
| `GET /api/n/self/projects/<id>/worktrees/fresh` | Returns a generated branch name that no branch or worktree directory uses yet, as `{"branch": "caudra/…"}` |
| `POST /api/n/self/projects/<id>/worktrees/fresh` | [Creates a worktree on a new branch](#create-a-worktree-on-a-new-branch) and returns the [worktree](#project-worktree-and-session-answers) with `201 Created` |
| `DELETE /api/n/self/projects/<id>` | Removes a project from the list, archives its sessions, closes its sessions, terminals, and browser, and answers `204 No Content` |
| `DELETE /api/n/self/worktrees/<id>` | Removes a linked worktree and answers `204 No Content` |
| `GET /api/n/self/projects/<id>/sessions?cursor=…&archived=…` | Lists the sessions of a project's row, as the sidebar does, a page at a time |
| `GET /api/n/self/worktrees/<id>/sessions?cursor=…&archived=…` | Lists the sessions of a linked worktree's row, a page at a time |
| `GET /api/n/self/sessions/<id>` | Returns where a saved session works, as `{"cwd": "…"}` |
| `PATCH /api/n/self/sessions/<id>` | Pins, archives, or renames a saved session, as [Pin, archive, and rename](#pin-archive-and-rename) describes |
| `GET /api/events` | Streams what the page shows as it changes, as [Events](/docs/serve/events/) describes |
| `GET /api/n/self/terminals` | Lists the server's terminals as `[{"id": …, "cwd": "…", "command": …, "exited": false}]`. `command` is what the terminal runs, such as `caudra --session <id>`, or `null` for a login shell |
| `POST /api/n/self/terminals` | Starts a terminal, as [Start a terminal](#start-a-terminal) describes |
| `PUT /api/n/self/terminals/<id>` | Resizes the terminal to `{"cols": …, "rows": …, "cellWidth": …, "cellHeight": …, "pixelWidth": …, "pixelHeight": …}`. `cols` and `rows` are each from 1 to 1000. The other four are the page's cell and screen sizes in CSS pixels, 0 when unknown, and size pictures |
| `DELETE /api/n/self/terminals/<id>` | Closes the terminal and ends what runs in it. A terminal that is still starting gets `409 Conflict` |
| `POST /api/n/self/terminals/<id>/open` | Resolves a path clicked in the terminal's output from `{"path": "…", "line": 42, "column": 7, "cwd": "…"}`, as [Open files from a terminal](/docs/serve/terminals/#open-files-from-a-terminal) describes. `line`, `column`, and `cwd` are optional, and a relative `path` starts at `cwd`, else at the directory the terminal started in. It answers `{"open": {…}}` with the worktree and path to open, or `{"openRefused": {"path": "…", "reason": "…"}}` |
| `POST /api/n/self/terminals/<id>/ticket` | Returns a one-time ticket for the terminal's socket as `{"ticket": "…"}` |
| `GET /api/n/self/terminals/<id>/connect` | Opens the terminal's socket, as [Terminals](/docs/serve/terminals/) describes. It takes the ticket instead of a bearer token |

### Create a worktree on a new branch

`POST /api/n/self/projects/<id>/worktrees/fresh` creates a worktree from a listed checkout without copying uncommitted changes. Send a JSON object with these fields:

| Field | Value |
|---|---|
| `source` | Required string. The checkout's `id` from `GET /api/n/self/projects/<id>/worktrees` on the same node |
| `expected_branch` | Required. The checkout's `branch` string from that list, or `null` for a detached `HEAD` |
| `branch` | Optional string. A new branch name. Omit it for a generated name, or send the one `GET` on the same path suggests |
| `base` | Optional string. A Git ref or commit. Defaults to the source checkout's `HEAD` |

If the checkout disappears (`404 Not Found`) or changes branches (`409 Conflict`), list the checkouts again before retrying. An existing `branch` also returns `409 Conflict` even when no worktree uses it.

### Folder browser

`GET /api/n/self/folders` lists the subfolders of `path`, an absolute path, for the folder browser. Without `path`, it lists the home folder, or the first allowed root when the roots leave home out. Folders whose names start with a dot are left out unless `hidden` is `true`.

| Field | Value |
|---|---|
| `path` | The folder's resolved path |
| `parent` | The folder above, or `null` at the top or where the roots stop |
| `repository` | Set when the folder holds a `.git` |
| `folders` | The subfolders as `{"name": "…", "repository": false}`, sorted by name |
| `truncated` | Set when the folder holds more than 2000 subfolders and only the first 2000 are listed |
| `home` | Set when the roots hold the home folder |
| `roots` | The allowed roots, or `null` when nothing restricts them |

`POST /api/n/self/folders` creates the folder sent as `{"path": "…"}`, an absolute path or one that starts with `~`, and the missing folders above it. It answers `201 Created` with the folder's listing, as `GET` gives it.

| Status | `GET` | `POST` |
|---|---|---|
| `400 Bad Request` | A relative path, or one that names a file | A new folder whose name starts with a dot or a dash, or holds a separator or `..` |
| `403 Forbidden` | A path outside the roots, or a folder the server cannot read | A path outside the roots, or one the server cannot create |
| `404 Not Found` | A path inside the roots that does not exist, with `{"error": "…", "missing": "…"}`, where `missing` is the path asked for | |
| `409 Conflict` | No `path`, no home folder, and no root | A path that already exists |

### Start a terminal

`POST /api/n/self/terminals` starts a terminal from `{"cwd": "…", "command": "…"}` or `{"cwd": "…", "resume": "<id>"}` and answers `201 Created` with it.

- `cwd` must be an absolute path to a directory.
- `command` is optional and runs through the shell.
- `resume` runs the Caudra at the path the server started from on that session, as [Terminals](/docs/serve/terminals/) describes.

| Status | When |
|---|---|
| `400 Bad Request` | `cwd` is not an absolute path to a directory, `resume` is not a session ID, or `resume` comes beside `command` |
| `409 Conflict` | The terminal would start in a worktree being removed |
| `429 Too Many Requests` | The server already runs 32 terminals |
| `503 Service Unavailable` | The server cannot run terminals, for one of the reasons below |

The reasons for `503 Service Unavailable` are:

- The server is stopping.
- The server lost the thread that collects the exit of closed terminals' shells. Restart the server.
- At least 8 threads of closed terminals are still running. Try again once fewer run, or restart the server.
- On macOS, the system cannot wait on a terminal's output.

## Project, worktree, and session answers

The project and worktree routes answer with these shapes:

| Object | Fields |
|---|---|
| Project | `id`, `root`, `name`, `worktrees`, which is `null` outside git, and `sessions`, the sessions in none of its checkouts. Once you have a second [space](/docs/spaces/), also `spaces`, the ID of its own space and then those it is shared with, and `project_id`, the ID of the [project](/docs/projects/) that its folder belongs to |
| Worktree | `id`, `root`, `branch`, which is `null` on a detached `HEAD`, `main` for the main checkout, `sessions`, and `origin`, the `session` that added a linked worktree with that session's `title` and `cwd`, or `null` |
| Session | `id`, `title`, `cwd`, `updated_at` in seconds, and [`space`](#space-of-a-listed-session) |

An `id` stands for one path in the list and works only while the list holds that path. Creating or removing a worktree may take as long as git needs, so its request stays open until it answers, for up to 12 minutes.

| Status | When |
|---|---|
| `400 Bad Request` | A path that is relative or names no directory, a branch name that git refuses, or a base that names no commit |
| `404 Not Found` | An unknown ID |
| `409 Conflict` | A refused removal, a worktree route for a project outside git, or a worktree that conflicts with what the repository holds: a branch checked out in another worktree, a worktree directory that exists, or a repository with no commit yet to start from |
| `500 Internal Server Error` | A failure of git itself or of the server's storage, such as a repository that git cannot read or sessions that could not move out of a removed worktree |

A creation or removal gets `503 Service Unavailable` while the server stops. So does one while 64 git commands the server started are still starting, running or left behind. That means the worktree changes are stuck, so restart the server.

Each error is one line of text that says why, with a newline in a file name or session title shown as `\n`. A refusal because of busy or open sessions, uncommitted changes, or open terminals is JSON instead. `error` holds that line, and `blockers` lists every such session, the first ten changed files, or every such terminal:

| Blocker | Shape |
|---|---|
| Session | `{"kind": "session", "id": "…", "name": "…", "state": "working"}`, with an empty `name` when it has no title. `state` is `working`, `stopping`, `open`, or `elsewhere` for a session open in another Caudra |
| File | `{"kind": "file", "path": "…"}`, relative to the worktree |
| Terminal | `{"kind": "terminal", "id": 3}`, with the ID the terminal list gives it |

### Session lists of a row

A row's session list answers `{"sessions": […], "nextCursor": "…"}`, 100 sessions at a time. Each session has its `id`, `cwd`, `title`, `name`, its first prompt, its [`space`](#space-of-a-listed-session), and `pinned`, `pinOrder`, and `archivedAt`, as [Pin, archive, and rename](#pin-archive-and-rename) describes.

- Pinned sessions come first, lowest `pinOrder` first, then the others, newest first.
- Archived sessions are left out, and `archived=true` lists only them.
- Pass `nextCursor` back as `cursor` for the next page. The page is the last when `nextCursor` is `null`.
- A cursor that no page returned, and an `archived` other than `true` or `false`, get `400 Bad Request`.

### Space of a listed session

`space` is the ID of the [space](/docs/spaces/) a session works in. It is absent for `General` and until you use spaces, and `null` if no space is decided yet. The project list, the session lists of its rows, and the search all carry it.

### Where a saved session works

`GET /api/n/self/sessions/<id>` answers `{"cwd": "…"}` once no removal is moving the session, so it names the directory a removal moved it to. It waits for up to 12 minutes.

- A session still moving after that gets `503 Service Unavailable`, so ask again.
- A session that was never saved gets `404 Not Found`.

## Session search

`GET /api/n/self/sessions/search` searches the same history as `/search` in the TUI, including new and changed sessions as the index updates.

| Parameter | Value |
|---|---|
| `q` | The words to search for. A request without them gets `400 Bad Request` |
| `project` | Optional. The absolute path of a directory. Keeps the sessions of the project that directory is in, with its linked worktrees. Without it, every project is searched |
| `space` | Optional. The ID of a [space](/docs/spaces/). Keeps the sessions of that space and of the spaces inside it. Without it, every space is searched. A value that is no space ID gets `400 Bad Request` |
| `archived` | `true` searches archived sessions alone. Without it, archived sessions never match. Any value other than `true` or `false` gets `400 Bad Request` |

Only sessions the sidebar can list match. The reply is an object with `matches` and `indexing`:

| Field | Value |
|---|---|
| `matches` | Up to 50 sessions, best match first, each once, as `id`, `title`, `cwd`, the directory the sidebar lists the session in, [`space`](#space-of-a-listed-session), `time` of the match, `snippet`, `pinned`, `pinOrder`, and `archivedAt`. No match is an empty list |
| `snippet` | A list of `{"text": "…", "matched": true}` parts, where `matched` marks the searched words, so a page shows it as text rather than markup |
| `indexing` | `true` when sessions were still left to index, so the reply may miss matches. Send the same search again until `indexing` is `false` |

## Sessions another process holds

`GET /api/n/self/sessions/held` lists the sessions that another live process, such as a TUI, holds open, so the page can show that it cannot open them. It answers `[{"id": "…", "pid": …, "takeOver": true}]`.

- Sessions the server runs itself are left out.
- `pid` is `null` when the holder did not record its process ID, such as an older Caudra.
- `takeOver` says whether the server can ask the holder to let go, which it can only on Linux and macOS.

## Take over a session from a TUI

`POST /api/n/self/sessions/<id>/take-over` asks the TUI that holds the session to let go of it and opens it in the server, as [Move a session to the server](/docs/serve/composer/#take-over-a-session) describes. It takes `{"when": "idle"}` or `{"when": "now"}`, and `when` defaults to `"idle"`.

It answers `{"writeVersion": …}`, the version of the session's last save, once no other process holds the session, that save is stored, and the server has opened the session with everything the TUI saved.

- A session no other process holds answers at once, without asking anyone or opening it, for the page to open.
- A session the server has open already answers at once.
- The server closes a session it opened for a take-over when no connection attaches to it within a minute.
- A take-over goes on when the page that asked for it leaves.

| Status | When |
|---|---|
| `404 Not Found` | An unknown `id`, or one that was never saved |
| `409 Conflict` | The holder kept the session or cannot be asked, the server could not open the session, a worktree removal is still moving it, the server is deleting it, or a take-over of the same session is already under way |
| `501 Not Implemented` | Platforms other than Linux and macOS |
| `503 Service Unavailable` | A process that stopped responding holds the session lock for 2 seconds, or 8 take-overs are already under way on the server. Try again shortly |
| `504 Gateway Timeout` | The TUI does not let go within 10 seconds, or the take-over does not finish within 28 seconds |

Each error is one line of text that says why.

## Pin, archive, and rename

`PATCH /api/n/self/sessions/<id>` changes how a saved session is listed, in the server and in the TUI's session picker. The body takes any of these fields, and a field left out stays as it is:

| Field | What it does |
|---|---|
| `pinned` | `true` pins the session after every other pinned session, or keeps its place when it is already pinned. `false` unpins it |
| `pinOrder` | Pins the session at this place. Lower numbers list first. Pinned sessions may share a place, and the newer one lists first |
| `archived` | `true` archives the session, and `false` brings it back. Archiving it again keeps the time it was first archived |
| `title` | Renames the session. Line breaks and runs of spaces become one space. The TUI shows the new title, and a generated title never replaces it |

The answer is `{"id": "…", "title": "…", "pinned": true, "pinOrder": 3, "archivedAt": null}`, with `title` only when the change named one. `pinOrder` is `null` for a session that is not pinned. `archivedAt` is the time the session was archived, in Unix seconds, or `null`.

- Every Caudra using the same state directory sees the pins and archive times. ACP's [`session/list`](/docs/acp/sessions/) reports them too.
- [Retention](/docs/sessions/#retention) keeps a pinned session, as it keeps one pinned with `caudra storage pin`.
- A rename needs the session closed. A page renames a session the server has open with [`_caudra/session/rename`](/docs/acp/sessions/) on its chat socket instead, and every tab that has the session open shows the new title.

| Status | When |
|---|---|
| `400 Bad Request` | A body with none of the fields, `"pinned": false` with a `pinOrder`, a blank title, or a title over 1 KiB |
| `404 Not Found` | A session that was never saved |
| `409 Conflict` | A rename while a process has the session open, the server included. Nothing changes |
| `422 Unprocessable Entity` | A field the body does not take |

## Devices

These routes list, pair, and sign out the devices that use the server.

| Route | What it does |
|---|---|
| `GET /api/devices` | Lists the signed-in browsers, as [Signed-in devices](#signed-in-devices) describes |
| `DELETE /api/devices/<id>` | Signs one browser out, as [Devices](/docs/serve/sign-in/#devices) describes, and answers `204 No Content`, or `404 Not Found` for an unknown `id`. [Sign-outs the server cannot save](#sign-outs-the-server-cannot-save) lists its other answers |
| `DELETE /api/devices` | Signs every browser out, spends every sign-in code and socket ticket not yet used, and answers `204 No Content`, or `500` or `507` as [Sign-outs the server cannot save](#sign-outs-the-server-cannot-save) describes |
| `GET /api/devices/self/pairing` | Returns what lets a signed-in device check this server later, as [Pair a device with the server](#pair-a-device-with-the-server) describes |
| `POST /auth/challenge` | Proves this server to a paired device, as [Pair a device with the server](#pair-a-device-with-the-server) describes. It needs no credential |
| `POST /api/devices/invitations` | Returns a fresh sign-in code as a link at each interface, as [Invite a device](#invite-a-device) describes |
| `GET /api/devices/invitations/<pairing>` | Says what became of the code that `pairing` names, as [Invite a device](#invite-a-device) describes |
| `GET /api/addresses` | Lists the addresses that reach the server from other devices, most likely first, as `{"addresses": [{"kind": "direct", "url": "http://192.168.1.20:22837"}, {"kind": "tailscale", "url": "http://100.64.0.2:22837"}, {"kind": "connect", "url": "https://…"}]}`. `connect` appears while [Caudra Connect](/docs/connect/) is on, and loopback never does. A client ignores a `kind` it does not know |

### Signed-in devices

`GET /api/devices` lists the signed-in browsers, last used first, as `[{"id": "…", "label": "…", "created_at": "…", "last_seen": "…", "expires_at": "…", "current": true, "push": null, "unsaved_sign_out": null}]`.

| Field | Value |
|---|---|
| `current` | Marks the browser that asked |
| `push` | The host of the device's push service, such as `"ntfy.sh"`, or `null` without a push subscription |
| `unsaved_sign_out` | `null`, or why a sign-out of this browser is not saved, as [Sign-outs the server cannot save](#sign-outs-the-server-cannot-save) describes |

### Sign-outs the server cannot save

A sign-out signs the browser out at once, even when the server cannot save it. The server then answers by what it did instead, and lists the browser first in `GET /api/devices` until a save succeeds:

| `unsaved_sign_out` | Status | What happened |
|---|---|---|
| `"file_removed"` | `500 Internal Server Error` | The server removed `devices.json` instead, so a restart signs every browser out |
| `"file_kept"` | `507 Insufficient Storage` | The server could not remove `devices.json` either, so a restart signs that browser back in |

Retry with `DELETE /api/devices/<id>` for a device listed with `unsaved_sign_out`. The next successful save includes all pending sign-outs.

### Pair a device with the server

`GET /api/devices/self/pairing` returns what lets a signed-in device check this server later, as `{"server": "…", "device": "…", "key": "…"}`.

| Field | Value |
|---|---|
| `server` | Names the server across restarts and addresses |
| `device` | The device's ID |
| `key` | A base64url key for this device alone, separate from its token |

The server derives `server` and `key` from `pairing.key` in its state directory, which it makes on first start. The secret gets `404 Not Found`. While the server cannot open `pairing.key`, every device gets the `pairing_unavailable` refusal.

`POST /auth/challenge` proves this server to a paired device and needs no credential. Send `{"device": "…", "nonce": "…"}` with a 32-byte base64url nonce, and the `Origin` header the device uses. It answers `{"proof": "…"}`: the base64url HMAC-SHA-256, under the device's `key`, of `caudra pairing proof v1`, `server`, the origin, and the nonce, each followed by a zero byte. Any well-formed device ID gets an answer, so the route tells nobody which devices exist.

The server proves only an origin that the connection itself vouches for:

- The IP address and port the request arrived on.
- A loopback address or `localhost`, when the request arrived on loopback.
- The [Caudra Connect](/docs/connect/) address over HTTPS on its default port, when the request came through the relay.
- An origin, host name, or IP address that `[serve] allowed_origins` or `allowed_hosts` lists, which it trusts as configured.

The server compares an IPv6 address without its zone. Behind a port forward, the request arrives on another address than the one the device uses, so list that address in `allowed_origins`.

| Status | When |
|---|---|
| `400 Bad Request` | A malformed request |
| `403 Forbidden` with reason `unvouched_origin` | Any other origin |
| The `pairing_unavailable` refusal | The server cannot open `pairing.key` |

### Invite a device

`POST /api/devices/invitations` returns a fresh sign-in code as a link at each interface, in the order `caudra serve pair` lists them, each with its QR code. It answers `{"links": [{"interface": "tailscale0", "address": "100.64.0.2:22837", "url": "http://100.64.0.2:22837/#code=…", "qr": {"size": 33, "path": "M0 0h7v1h-7z…"}}], "expires_at": …}`.

| Field | Value |
|---|---|
| `size` | The modules on a side of the QR code, without the quiet zone |
| `path` | SVG path data for the dark modules |
| `expires_at` | UTC milliseconds |
| `advice` | When every link is on loopback, the reason and advice that `caudra serve pair` prints |
| `pairing` | Names the code for `GET /api/devices/invitations/<pairing>` |

`GET /api/devices/invitations/<pairing>` says what became of the code that `pairing` names. While the code is pending, it waits up to 25 seconds for that to change before it answers.

| Answer | Meaning |
|---|---|
| `{"state": "pending"}` | Nobody has used the code yet |
| `{"state": "signed_in", "label": "Firefox on Android", "address": "192.168.1.30:51000"}` | A device signed in with the code |
| `{"state": "expired"}` | The code expired |
| `{"state": "cancelled"}` | `Sign out every device…` cancelled the code |

Only the browser that minted the code, or the secret, may ask. Any other caller, and an ID the server does not know, gets `404 Not Found`.

## Push, follows, and notifications

These routes subscribe a signed-in device to [push notifications](/docs/mobile/push/) and set what it is told about. When push could not start, `GET /api/push/vapid` and the device push and follow routes answer `409 Conflict` with `{"reason": "unavailable", "message": "…"}`.

| Route | What it does |
|---|---|
| `GET /api/push/vapid` | Returns the server's public key for push notifications as `{"public_key": "…"}`, base64url |
| `PUT /api/devices/self/push` | Subscribes the signed-in device, as [Subscribe a device to push](#subscribe-a-device-to-push) describes |
| `GET /api/devices/self/push` | Returns `last_accepted`, the time the push service last accepted a test for this device, or `null` when none has been accepted since the server started, and `endpoint`, the push endpoint the server holds for this device, or `null` when it holds none |
| `DELETE /api/devices/self/push` | Deletes the signed-in device's push subscription and answers `204 No Content` |
| `POST /api/devices/self/push/test` | Sends an encrypted test alert to the signed-in device, as [Send a test alert](#send-a-test-alert) describes |
| `POST /api/devices/self/push/answer/<session>` | Answers a pending alert on the local server. Send its `request` and an `action` of `allow_once`, `deny`, or `option` with a zero-based `index`. Returns `204` when the waiting request accepts the answer. Returns `409` when the request changed or ended, or when the server has no live local broker for the session, as with a session on a linked node. Needs a device token and the matching origin |
| `PUT /api/devices/self/follows/<node>/<session>` | Follows a session for live progress, as [Follow a session](#follow-a-session) describes |
| `GET /api/devices/self/follows` | Lists the signed-in device's follows as `{"follows": [{"node": "self", "session": "…", "generation": 1795000000123}]}` |
| `DELETE /api/devices/self/follows/<node>/<session>?generation=<n>` | Ends the follow of that generation, as [Follow a session](#follow-a-session) describes |
| `GET /api/devices/self/seen` | Returns when each session was last opened on any signed-in device, as `{"since": 1795000000123, "seen": [{"node": "self", "session": "…", "at": 1795000000456}]}`. `since` is when the signed-in device paired, so a client can treat older changes as seen |
| `PUT /api/devices/self/seen/<node>/<session>` | Records that the signed-in device opened the session now and answers `{"at": 1795000000456}`. The server accepts any well-formed session ID, even for a session it does not know, and keeps up to 512 sessions per device |
| `GET /api/devices/self/notifications` | Returns the signed-in device's notification settings, as [Notification settings](#notification-settings) describes |
| `PUT /api/devices/self/notifications` | Replaces `quiet_hours` and `completions`, as [Notification settings](#notification-settings) describes |
| `PUT /api/devices/self/notifications/<node>/<session>` | Mutes or snoozes one session, as [Notification settings](#notification-settings) describes |

The following routes require a device token and return `403 Forbidden` for the secret:

- `PUT /api/devices/self/push` and `PUT /api/devices/self/follows/…`
- `GET /api/devices/self/seen` and `PUT /api/devices/self/seen/…`
- `GET /api/devices/self/notifications`

Signing out a device clears its saved seen marks and notification settings immediately.

### Subscribe a device to push

`PUT /api/devices/self/push` subscribes the signed-in device from `{"endpoint": "https://…", "p256dh": "…", "auth": "…", "kind": "unifiedpush"}` and answers `204 No Content`. The subscription replaces the earlier one for this device.

| Field | Value |
|---|---|
| `kind` | `unifiedpush`, `fcm`, or `apns` |
| `browser` | `true` from a [browser](/docs/serve/sign-in/#browser-notifications), which sends `"kind": "unifiedpush"` and gets alerts only |
| `live` | `1` from an app that wants live progress |

An endpoint that is not HTTPS or not on a public address gets `400 Bad Request`, unless `allow_private_endpoints` in [`[push]`](/docs/configuration/#push) admits it.

### Send a test alert

`POST /api/devices/self/push/test` sends an encrypted test alert to the signed-in device. An optional body `{"probe": "…"}`, 1 to 64 letters, digits, `-`, or `_`, puts `probe` in the alert so the app can confirm that this test arrived.

It returns `200` with `status` and `last_accepted`. `accepted` means the push service accepted the alert. The other statuses are `gone`, `retry`, `too_large`, `rejected`, and `failed`.

| Status | When |
|---|---|
| `400` | Any body other than `{"probe": "…"}` |
| `401` | A signed-out device |
| `409` | A missing registration, or push that could not start |
| `429` | A second test within ten seconds |

### Follow a session

`PUT /api/devices/self/follows/<node>/<session>` follows a session for live progress on the signed-in device and answers `{"generation": 1795000000123}`. Each call starts a new follow under a higher generation.

A follow ends when one of these happens:

- The turn ends with no subagent or shell left running.
- Two minutes pass after the follow began and no turn started.
- The server restarts.

A session the server does not know gets `404 Not Found`. A device follows at most 8 sessions, so a ninth gets `409 Conflict` with `{"reason": "too_many_follows", "message": "…"}`.

`DELETE /api/devices/self/follows/<node>/<session>?generation=<n>` ends the follow of that generation and answers `204 No Content`, also when there is none. When a newer follow holds the session, it keeps it and answers `412 Precondition Failed`. Without `generation`, it ends whichever follow holds the session.

### Notification settings

`GET /api/devices/self/notifications` returns the signed-in device's [notification settings](/docs/mobile/push/#snooze-mute-and-quiet-hours) as `{"quiet_hours": {"start": 1320, "end": 420, "time_zone": "Europe/Berlin"}, "completions": "sound", "sessions": [{"node": "self", "session": "…", "muted": false, "snoozed_until": 1795000000456}]}`.

| Field | Value |
|---|---|
| `start`, `end` | Minutes after midnight in `time_zone`. Quiet hours span midnight when `end` comes first |
| `quiet_hours` | `null` without quiet hours |
| `completions` | `sound`, `silent`, or `digest` |
| `sessions` | Only the sessions that are muted or snoozed now |

`PUT /api/devices/self/notifications` replaces `quiet_hours` and `completions` from a body in the same shape, without `sessions`, and returns what it kept. Quiet hours whose `start` and `end` are equal or outside 0 to 1439, or a time zone the server does not know, get `400 Bad Request`.

`PUT /api/devices/self/notifications/<node>/<session>` sets alerts for any well-formed session ID, even for a session the server does not know, and returns what it kept. The server drops expired snoozes.

| Body | Effect |
|---|---|
| `{"muted": true, "snoozed_until": null}` | Mutes the session |
| `snoozed_until` in Unix milliseconds | Snoozes the session until then |
| `{"muted": false, "snoozed_until": null}` | Turns alerts back on |

`PUT /api/devices/self/seen/<node>/<session>` and `PUT /api/devices/self/notifications/<node>/<session>` answer `404` for a session ID that does not parse and `400` for a node ID over 128 bytes. A device that already mutes or snoozes 512 sessions gets `409` for another.

## Spaces

The routes under `/api/spaces` read and change your [spaces](/docs/spaces/). They take a [device token](#answers-and-authentication) only.

### What a space spent

Each row of `GET /api/spaces` says what the space and the spaces inside it spent, in US dollars and in tokens. Days, weeks, and months start when those of a [budget](/docs/spaces/limits/#set-a-budget) do.

| Field | Value |
|---|---|
| `spent` | `{"usd": 12.5, "tokens": 48000, "per": "week"}`, for the current period of the space's budget. Without a budget, it covers this month |
| `spent_in` | `{"day": {"usd": 1.5, "tokens": 2000}, "week": {…}, "month": {…}}`, for today, this week, and this month so far |

### Which spaces block an item

`POST /api/spaces/access` checks a list of items against the [limits](/docs/spaces/limits/) of every space, such as `{"part": "tool", "items": ["browser:open", "shell"]}`. It changes nothing, so it needs no `If-Match`.

| Field | Value |
|---|---|
| `part` | The kind of the items: `tool`, `website`, `provider_account`, `profile`, `skill`, `mcp_server`, `connection`, or `repository`. For models, it is `{"model": "chat"}`, or `decision`, `embedding`, or `image` in place of `chat` |
| `items` | The names of the items, as [limits](/docs/spaces/limits/#write-limits-in-a-file) write them |

The answer names the spaces that block an item:

```json
{"blocked": {"browser:open": {"<space>": "<blocking space>"}}}
```

- `<space>` is the ID of a space whose agents may not use the item. `<blocking space>` is the ID of the space whose limits block it there, which is the same space or one around it.
- `General` and the baseline of all spaces are in the answer as other spaces are.
- A space that may use the item is left out, and so is an item that every space may use.

### Create something in a space

The requests in this table can name the space in which they create something, by its ID. Without a space, that is `General`.

| To create | Request | Space |
|---|---|---|
| A [memory collection](/docs/serve/node-api/#create-a-memory-collection) | `POST /api/memory/collections` | `"space": "<space>"` |
| A [saved secret](/docs/serve/node-settings/#node-env-and-secrets) | `POST /api/n/<node>/manage/env/secrets` | `"scope": {"space": "<space>"}` |
| A [computer](/docs/computers/) from an image | `POST /api/n/<node>/computers` | `"space": "<space>"` |
| A computer from a template | `POST /api/n/<node>/computers/_templates` with the `action` `link`, or `POST /api/n/<node>/computers/_launches` with `independent` | `"space": "<space>"` |
| A [disposable](/docs/computers/#start-a-disposable) | `POST /api/n/<node>/computers/_launches` with the `action` `start` or `run`, or `POST /api/n/self/computers/_node` with `launch` | `"space": "<space>"`, inside `request` for `run` and `launch` |
| A copy of a computer | `POST /api/n/<node>/computers/_launches` with the `action` `clone` | `"space": "<space>"` |
| A [persistent agent](/docs/messaging/web/#agents-and-the-inbox-over-http) | `POST /api/agents` | `"space": "<space>"` |
| A [topic](/docs/messaging/topics/#managed-topics) | `POST /api/messaging/topics` | Before the topic in `name`, as `<space>/ci.failures` |
| A [named browser profile](/docs/serve/browser/#browser-profiles) | `POST /api/n/<node>/browser/profiles` | `"space": "<space>"`, beside the `name` of the profile |

- A copy of a computer goes to the space of its original unless the request names another one.
- An agent whose request names no space goes to the space of the project that its folder belongs to.
- A topic in `General` takes no prefix, so its `name` is `ci.failures`.
- When the machine does not know the space, it creates nothing and answers `404 Not Found`. The answer has `unknown_space` as its `kind` for a memory collection or a secret, and as its `reason` for anything else. A linked machine knows the spaces of the hub that [manages](/docs/serve/nodes/#manage-a-node) it.
- The baseline of all spaces only holds limits, so it gets the same answer.

## Browser

These routes drive the [built-in browser](/docs/serve/browser/) of a project.

| Route | What it does |
|---|---|
| `GET /api/n/self/browser/<id>/status` | Returns the browser of the project with that `id`: the executable or why none was found, whether it runs, its tabs, and the download progress |
| `POST /api/n/self/browser/install` | Downloads Chrome for Testing from `{"flavor": "headlessShell", "consent": true}`, or `"full"`, which has DevTools, and answers `202 Accepted`. Only a signed-in browser may send it. The secret gets `403 Forbidden`, a body without consent `400 Bad Request`, and a second download while one runs `409 Conflict` |
| `GET /api/n/self/browser/ports` | Lists the local ports that answer HTTP, with the page title and the process, other than the server's own |
| `POST /api/n/self/browser/<id>/viewer/screencast/ticket` | Returns a one-time ticket for the viewer socket at `GET /api/n/self/browser/<id>/viewer/screencast/connect`, which streams JPEG frames and takes input. `POST …/viewer/dom/ticket` returns one for `GET …/viewer/dom/connect`, the [DOM view](/docs/serve/browser/#dom-view) |
| `POST /api/n/self/browser/<id>/dom/frame-ticket` | Trades the capability that a DOM view socket sent, as `{"capability": "…"}`, for the URL of the frame page under `/f/self/` as `{"url": "…"}`. An unknown capability gets `404 Not Found` |
| `GET /api/n/self/browser/<id>/downloads/<guid>` | Returns a finished download of the project as an attachment, under the name the page gave. A download that is unknown, unfinished, or of another project gets `404 Not Found` |
| `POST /api/n/self/browser/<id>/downloads/<guid>/ticket` | Returns `{url, expiresAt}` for a link under `/f/self/` that downloads the file without a credential. The ticket lasts 10 minutes, opens only that download, answers byte ranges, and ends when the device that asked for it signs out |
| `POST /api/n/self/browser/<id>/devtools-ticket` | Returns the DevTools frontend page and a socket path under `/f/self/` that holds a one-time ticket, for one tab sent as `{"tab": "…"}` |

## Media and file endpoints

The [Media and file API](/docs/serve/media-api/) serves stored media, opens worktree previews, converts workbooks, and handles uploads and downloads.

## Workbench API

The [Workbench API](/docs/serve/workbench-api/) lets you edit files, run Git commands, search a checkout, and review graphs.
