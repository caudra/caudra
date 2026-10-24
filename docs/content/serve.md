---
title: "Web server"
description: "Start one Caudra web server per user with caudra serve."
---

`caudra serve` starts your Caudra web server. It is experimental. It serves a small API and the [web UI](#web-ui).

```bash
caudra serve
```

```text
Caudra server ready
http://127.0.0.1:22837/#code=Hk3…
```

Open the link within five minutes to sign in. The server runs until you press `Ctrl+C`, close its terminal, send it `SIGTERM` on Linux or macOS, or call [`POST /api/shutdown`](#api).

## One server per user

Each [state directory](/docs/configuration/#directory-layout) has at most one server. A lock file in it decides which process serves, and `serve.json` beside it tells clients where that server listens. On Linux and macOS the server also listens on a Unix socket, `serve/socket` in the same directory. Only your user may enter the `serve` directory, so no other user can connect to the socket. Run `caudra serve` again while a server runs and it prints a fresh sign-in link for that server and its process ID, then exits:

```text
Caudra server already running
http://127.0.0.1:22837/#code=Qm8…
PID 41234
```

It exits with code 0 when the running server is the same Caudra version. When the versions differ, it also prints both versions on stderr and exits with code 2. `caudra serve --replace` asks the running server to stop, waits for it to let go, and starts in its place.

A server that was killed leaves its `serve.json` and its socket behind. The next `caudra serve` finds the lock free, removes both, and starts. It removes only a socket that your user owns. When something else stands at `serve/socket`, or `serve` is not a directory that only your user may enter, `caudra serve` leaves it in place and exits with an error that names it. When the server that `serve.json` names does not answer, or refuses the secret in it, for example because it is stopping, `caudra serve` asks again for up to five seconds and starts once the lock is free. When a server answers with the right secret but is another process than the one `serve.json` names, `caudra serve` exits with an error that names both process IDs.

`caudra serve` trusts `serve.json` only when it is a regular file that your user owns and no other user may read or write. Otherwise it exits with an error that names the file. For a file of another user, the error tells you to remove it. For a file of yours that others may read or write, it gives the `chmod 600` that fixes it. Windows skips the owner and mode check, so there the file is as private as your user profile. The regular-file check runs everywhere.

On Linux and macOS, the state directory must belong to your user, and no other user may write to it, because whoever may write there could replace `serve.json` and the socket. Caudra creates it that way, and at startup makes it owner-only again when other users may write to it. When it belongs to another user, or its mode cannot be changed, `caudra serve` exits before it touches anything in it, with an error that names the directory. For a directory of another user, set `XDG_STATE_HOME` to a directory of your own. Otherwise the error gives the `chmod go-w` that fixes it.

A Unix socket's path has a length limit: 107 bytes on Linux and 103 on macOS. When the state directory is so deep that `serve/socket` in it is longer, `caudra serve` exits with an error that names the path and the limit. Set `XDG_STATE_HOME` to a shorter directory.

On Linux and macOS, `caudra serve` reaches the running server over the socket. It sends the secret only after it has checked that the process on the other end runs as your user, and browsers that hold every connection to the port cannot keep it out. On Windows it reaches the server over its port. Each request waits up to two seconds for an answer, and `caudra serve` asks again for up to five seconds in all. While browsers or other programs hold every connection to the port, it can run out of time and exit with an error that the server did not answer. A held connection frees within 11 seconds, so run it again. If that server stops just as you run `caudra serve` and a program of another user takes the port at that moment, that program receives the old secret, which no longer works, and the sign-in link that `caudra serve` prints opens that program's page.

## Ports and addresses

| Build | Default port |
|---|---|
| Release | `22837` |
| Debug | `22838` |

A debug build also keeps its own state directory, so a debug server and a release server run side by side. `--port <PORT>` picks another port, and `--port 0` picks any free one. When the port is taken, `caudra serve` exits with an error that names the address. On Linux it also names the program that holds the port when that program runs as your user.

The server listens on `127.0.0.1`. `--bind` accepts another loopback address, such as `::1`. `localhost` is refused with a pointer to `127.0.0.1` or `::1`, and other names are refused as invalid IP addresses. Any address outside loopback is refused, because the API is plain HTTP.

The server answers only requests addressed to `localhost` or a loopback address (`127.0.0.0/8` or `[::1]`), on any port. A request for any other name, such as a website whose name resolves to this machine, or with more than one `Host` header, gets `421 Misdirected Request`. At most 256 connections to the port are open at once, and the socket has 8 of its own. A connection beyond them waits until one ends. A connection lasts at most 10 seconds. The server then finishes the request in progress and closes the connection, or drops it one second later. This frees the connection of a client that sends a request slowly or never reads the replies, and a browser opens a new connection when it needs one.

## Signing in

The link carries a one-time sign-in code after `#code=`. A browser never sends that part of a link, so the code stays out of request lines and logs. The page trades the code for a device token, keeps the token in the browser's local storage for this address and port, and removes the code from the address bar. It does the same when you paste a link into a tab that already shows the page. Your browser's history may keep the link, but a code works once and only for five minutes. After that, run `caudra serve` again for a fresh link.

Each time a browser signs in, the server prints `A browser signed in` in its terminal. A line you did not cause means someone else used a link, so stop the server and start it again.

The server keeps device tokens only in memory, so stopping it signs every browser out. After a restart, open the link it prints. The server sets no cookie, because a browser sends the cookies of a host to every port on it, including pages that other local servers serve.

Browsers keep site data, such as a service worker, per address. On a machine that other people log in to, a page another user served at your server's address before you can still run when you open it. Clear the browser's data for that address if someone else may have served there.

Scripts send the server's secret as a bearer token instead. Every start makes a new secret. `serve.json` holds it, and only your user can read the file. On Linux and macOS, send the request over the socket:

```bash
state=~/.local/state/caudra
secret=$(jq -r .secret "$state/serve.json")
curl --unix-socket "$state/serve/socket" -H "Authorization: Bearer $secret" http://localhost/api/info
```

The port takes the same request, as `http://127.0.0.1:22837/api/info`. Send exactly one space after `Bearer`.

A request without a credential, or with a wrong one, gets `401 Unauthorized`.

## Web UI

The web UI has a sidebar for projects and sessions, a main pane with the [chat](#chat), and the server's version.

The page asks the server for `/api/info` every two seconds. When the server stops, a banner says that it is unreachable within a few seconds, and it clears once the server answers again. A restarted server has signed every browser out, so the page then asks you to open the link the new server prints.

Every path outside `/api` and `/auth` loads the app, so a link such as `/sessions/<id>` opens it directly. The script and stylesheet files under `/assets/` carry a hash of their contents in their names, so browsers keep them for a year without asking again. The page itself is checked with the server on every load, so an upgraded server takes effect on the next reload. A missing file under `/assets/` gets `404 Not Found`, as does an unknown route under `/api` or `/auth`.

The page may load only the server's own scripts, styles, images, and fonts, and connect only to the server, including WebSockets to the same host and port. Inline scripts are blocked. The only inline styles allowed are the ones the page adds itself, such as the scroll lock while the sidebar is open on a narrow screen. Those carry a nonce that changes on every load.

A `caudra` built without the web UI serves a page that says so in its place. To build it from source, see the [README](https://github.com/caudra/caudra#web-ui).

## Chat

Type a project directory in the main pane and press **New session**. The session opens at `/sessions/<id>`, so a reload or a copy of the link in another tab opens the same session. The address names only the session: the page asks the server's session list where the session runs and loads it there, so a link cannot choose the directory. When the server does not list the session, the page asks you for the project directory.

The sidebar lists your sessions newest first, 100 at a time, each named by its first prompt. **Show more** below the list loads the next 100, older ones, of the same project. Above the list are the projects: the directory of every session on this machine that the list can show, the most recently used first, even one whose sessions are too old to be on the list yet. Pick a project to list only its sessions, or **All projects** to list them all. Click a session to open it. The list refreshes when the page reconnects, when a session opens that the list does not show yet, and when you come back to the tab. The search box searches the conversations of the picked project, or of every project, as [Session search](#session-search) describes. Each match shows its title and the passage that matched, with the searched words marked.

A session that another process, such as a TUI, has open is marked **In a terminal**. Opening it shows what that process has saved so far, read-only, under a banner that names the process ID where the platform names it. It takes no prompt. Quit it in the other process, then press **Open here** to open it in the browser. When a session fails to load, the page names the directory it tried to open it in.

- **Prompts.** Enter sends the prompt and Shift+Enter adds a line. The reply and the model's reasoning stream in as they arrive. Replies and tool output show as Markdown. HTML in them shows as text. Web and email links open in a new tab, and a link to anywhere else shows as plain text. A footnote mark jumps to its note in the same reply, and the note's arrow jumps back. An image shows as a link to it rather than loading. While a turn runs, the button reads **Steer**: what you send joins the running turn, as a message typed into the TUI does. **Stop** cancels the turn.
- **Tool calls.** Each tool call is a card with the tool's name, its title, and its status. Open a card to see its output, or the diff of a file it changed.
- **Approvals and questions.** In Ask mode, a tool that needs approval shows a card with what it would do: the command, the diff of a file edit or the whole content of a file write, the permission scopes each choice covers, any decision engine caution, and the tool's exact input. Below it is one button per choice, named as Caudra names it, such as allowing it once or rejecting it. Questions from the `question` tool and forms an MCP server asks for show as a form with a field per answer: text, a number, a checkbox, or a choice of one or several. The form checks required fields and numbers before it sends. When the same session is open in two tabs, both show the card, and answering in one clears it in the other.
- **Plan and subagents.** The session's plan, and a row for each subagent with its state and tokens, sit above the prompt box.
- **Model and modes.** The pickers in the session header switch the model, Build or Plan, and the permission mode: Ask, Auto, or Full access. The model picker lists exactly the models the session offers. The list grows when the server finds more models from your providers after the session opened.

The server's permission flags apply to every session a browser opens or reloads. `caudra serve --yolo` starts each one in Full access and `--auto` in Auto, over the mode a session saved. Global `always_yolo` and `always_auto` set the default, as [Permissions](/docs/permissions/) describes. Anyone signed in to the server gets that mode.

Sessions run in the server, not in the page. Closing or reloading the tab does not stop a turn. When the page loses the server, it says it is reconnecting and tries again, waiting longer each time up to eight seconds. Once it is back, it loads every session it shows again, one after another, with the turn still running. Each session keeps showing what it showed until its new copy arrives. Until then, and when a session fails to load, you cannot send it a prompt, stop its turn, or change its model or modes, and what you type stays in the box. A reload tries a failed session again. When the server is still sending the page an earlier session, or is busy starting many other sessions, the session says `Catching up…` and the page tries again shortly. A new session the server is too busy to start opens once it can, and the page says why when the server stays busy. A reload does not bring back the rows of subagents that finished in an earlier turn; the transcript's card for each subagent still shows what it returned. Stopping the server ends the sessions' running turns.

The page speaks the [Agent Client Protocol](/docs/acp/) to the server over a WebSocket at `GET /api/acp`, one JSON-RPC message per text message. A message that holds a line break closes the socket with `1007`, and one over 32 MiB, room for the largest image a prompt takes, with `1009`. A browser cannot send an `Authorization` header on a WebSocket, so the page first trades its device token for a ticket with `POST /api/acp/ticket`. It offers the ticket as a second subprotocol, `caudra.ticket.<ticket>`, beside `caudra.acp`, so the ticket appears in no address, history entry, or log. A ticket works once and only for 30 seconds. The server answers with `caudra.acp` alone, so the ticket is not sent back.

The server opens a socket only for a page it served. The browser names the page's origin in the `Origin` header, and a socket whose origin is not `http://` and the address the request names in its `Host` header gets `403 Forbidden`, before its ticket is used. Comparing with `Host` rather than the port the server listens on lets a page reached through an `ssh -L` tunnel open its socket. A request that is not a WebSocket handshake, or whose `Sec-WebSocket-Key` is not one 16-byte key, gets `400 Bad Request`, and one that asks for a WebSocket version other than 13 gets `426 Upgrade Required`. A socket without a fresh ticket gets `401 Unauthorized`. A socket does not count toward the 256 connections and is not bound by their 10-second lifetime. The server pings it every 15 seconds and closes it when the page has not answered for 45. At most 64 sockets are open at once, and one beyond them gets `503 Service Unavailable`. When the server closes a socket, it waits up to half a second for the page to close its side.

## API

| Route | What it does |
|---|---|
| `POST /auth/login` | Trades a sign-in code, sent as `{"code": "…"}`, for a device token, returned as `{"token": "…"}` |
| `GET /api/info` | Returns `version`, `pid`, and `started_at` as JSON |
| `POST /api/login-code` | Returns a fresh sign-in code and the server's `pid` as `{"pid": …, "code": "…"}` |
| `POST /api/shutdown` | Stops the server and answers `202 Accepted` first |
| `POST /api/acp/ticket` | Returns a one-time ticket for the chat socket as `{"ticket": "…"}` |
| `GET /api/acp` | Opens the chat socket, as [Chat](#chat) describes. It takes the ticket instead of a bearer token |
| `GET /api/sessions/search?q=…&project=…` | Searches stored sessions, as [Session search](#session-search) describes |
| `GET /api/sessions/held` | Lists the sessions another process holds open, as `[{"id": "…", "pid": …}]` |
| `GET /api/sessions/projects` | Lists the directory of every session on this machine that the sidebar can list, the most recently used first, as a list of absolute paths |

Every `/api` route except `GET /api/acp` needs the secret or a device token, sent as `Authorization: Bearer <token>`. `GET /api/acp` takes a ticket instead, and the pages and `POST /auth/login` need neither. `POST /api/login-code` and `POST /api/shutdown` take only the secret, so a signed-in browser gets `403 Forbidden` from them. No response may be cached except the web UI's files, as [Web UI](#web-ui) describes. The page loads only its own scripts and styles, no other site may frame it, and it sends no referrer.

### Session search

`GET /api/sessions/search` searches the same history index as `/search-history` in the TUI. Before it searches, it indexes sessions that are new or changed since the last search, for up to 1.5 seconds, so a session you just started is found too. `q` holds the words to search for, and a request without them gets `400 Bad Request`. `project` is optional. It takes the absolute path of a directory and keeps the sessions of the project that directory is in, with its linked worktrees. Without it, every project is searched. Only sessions the sidebar can list match, so a session that runs in a remote environment never does. The reply lists up to 50 sessions, best match first, each once, as `id`, `title`, `cwd`, the directory the sidebar lists the session in, `time` of the match, and `snippet`. The snippet is a list of `{"text": "…", "matched": true}` parts, where `matched` marks the searched words, so a page shows it as text rather than markup. No match is an empty list.

`GET /api/sessions/held` lists the sessions that another live process, such as a TUI, holds open, so the page can show that it cannot open them. Sessions the server runs itself are left out. On Windows a session's lock does not name its process, so `pid` is `null` there.

## Stopping

`Ctrl+C`, `SIGTERM`, `SIGHUP` (which closing the terminal sends), and `POST /api/shutdown` run the same stop. Windows has no `SIGTERM` or `SIGHUP`, so there the server stops on `Ctrl+C`, when you close its console window, or on the API call. The server stops accepting connections, removes `serve.json` while it still names this process, removes its socket, closes its port, gives open connections up to one second to finish, closes every chat socket, stops the sessions, lets go of the lock, and prints `Caudra server stopped` when its terminal is still open. The sessions get 10 seconds to stop. When one fails to stop or they run out of time, the server prints which, keeps the lock, and exits with an error, so the lock goes only with the process and no new server starts beside sessions that may still be running. A server started with `--ephemeral` that could not stop its sessions leaves its temporary state behind, since they may still write to it. On Linux and macOS, a later `--ephemeral` run removes it once that server's process is gone, but only a run that keeps its temporary state in the same folder, and only when other users cannot rename what is in that folder. On a file system that takes no file locks, such as some network file systems, an `--ephemeral` run starts with a warning, and no later run removes what it leaves. Anything left elsewhere stays until you delete it.

To keep the server running after you close the terminal on Linux or macOS, start it with `nohup caudra serve &`. It then ignores `SIGHUP`, and you stop it with `SIGTERM` or the API call. `nohup` writes the sign-in link to `nohup.out`, or run `caudra serve` again for a fresh one.

## While the server runs

A running server counts as a running Caudra, like a TUI. `caudra config migrate` writes nothing and names the server's process ID, and other Caudra processes leave global config upgrades for later. Stop the server first when you need either. See [Config file versions](/docs/configuration/#config-file-versions).
