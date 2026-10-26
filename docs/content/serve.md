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

On Linux and macOS, `caudra serve` reaches the running server over the socket. It sends the secret only after it has checked that the process on the other end runs as your user, and browsers that hold every connection to the port cannot keep it out. On Windows it reaches the server over its port. Each request waits up to two seconds for an answer, and `caudra serve` asks again for up to five seconds in all. While browsers or other programs hold every connection to the port, it can run out of time and exit with an error that the server did not answer. A held connection frees within 11 seconds, or within 12 minutes while it creates or removes a [worktree](#projects-and-worktrees), so run it again. If that server stops just as you run `caudra serve` and a program of another user takes the port at that moment, that program receives the old secret, which no longer works, and the sign-in link that `caudra serve` prints opens that program's page.

## Ports and addresses

| Build | Default port |
|---|---|
| Release | `22837` |
| Debug | `22838` |

A debug build also keeps its own state directory, so a debug server and a release server run side by side. `--port <PORT>` picks another port, and `--port 0` picks any free one. When the port is taken, `caudra serve` exits with an error that names the address. On Linux it also names the program that holds the port when that program runs as your user.

The server listens on `127.0.0.1`. `--bind` accepts another loopback address, such as `::1`. `localhost` is refused with a pointer to `127.0.0.1` or `::1`, and other names are refused as invalid IP addresses. Any address outside loopback is refused, because the API is plain HTTP.

The server answers only requests addressed to `localhost` or a loopback address (`127.0.0.0/8` or `[::1]`), on any port. A request for any other name, such as a website whose name resolves to this machine, or with more than one `Host` header, gets `421 Misdirected Request`. At most 256 connections to the port are open at once, and the socket has 8 of its own. A connection beyond them waits until one ends. A connection lasts at most 10 seconds, except while it creates or removes a [worktree](#projects-and-worktrees), which may hold it open for up to 12 minutes. The server then finishes the request in progress and closes the connection, or drops it one second later. This frees the connection of a client that sends a request slowly or never reads the replies, and a browser opens a new connection when it needs one.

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

The web UI has a sidebar for projects and sessions, a main pane with the [chat](#chat) and [terminals](#terminals), and the server's version.

The page asks the server for `/api/info` every two seconds. When the server stops, a banner says that it is unreachable within a few seconds, and it clears once the server answers again. A restarted server has signed every browser out, so the page then asks you to open the link the new server prints.

Every path outside `/api` and `/auth` loads the app, so a link such as `/sessions/<id>` opens it directly. The script and stylesheet files under `/assets/` carry a hash of their contents in their names, so browsers keep them for a year without asking again. The page itself is checked with the server on every load, so an upgraded server takes effect on the next reload. A missing file under `/assets/` gets `404 Not Found`, as does an unknown route under `/api` or `/auth`.

The page may load only the server's own scripts, styles, images, and fonts, and connect only to the server, including WebSockets to the same host and port. Inline scripts are blocked. The only inline styles allowed are the ones the page adds itself, such as the scroll lock while the sidebar is open on a narrow screen. Those carry a nonce that changes on every load.

A `caudra` built without the web UI serves a page that says so in its place. To build it from source, see the [README](https://github.com/caudra/caudra#web-ui).

## Chat

Type a project directory in the main pane and press **New session**. The session opens at `/sessions/<id>`, so a reload or a copy of the link in another tab opens the same session. The address names only the session: the page asks the server's session list where the session runs and loads it there, so a link cannot choose the directory. When the server does not list the session, the page asks you for the project directory.

The sidebar lists your sessions newest first, 100 at a time, each named by its first prompt. **Show more** below the list loads the next 100, older ones, of the same row. Above the list are the [projects](#projects-and-worktrees), each repository's linked worktrees under it. Pick a worktree to list the sessions that work in it, in any directory below it too, even one opened through a symlink. Pick a project to list the sessions of its main checkout and those in none of its worktrees. Pick **All projects** to list them all. Click a session to open it. The list refreshes when the page reconnects, when a session opens that the list does not show yet, and when you come back to the tab. The search box searches the conversations of the picked project, or of every project, as [Session search](#session-search) describes. Each match shows its title and the passage that matched, with the searched words marked.

Each open session shows what it does under its name, as [Session status](#session-status) describes. A session that another process, such as a TUI, has open is marked **in terminal**. Opening it shows what that process has saved so far, read-only, under a banner that names the process ID where the platform names it. It takes no prompt. Quit it in the other process, then press **Open here** to open it in the browser. When a session fails to load, the page names the directory it tried to open it in.

- **Prompts.** Enter sends the prompt and Shift+Enter adds a line. The reply and the model's reasoning stream in as they arrive. Replies and tool output show as Markdown. HTML in them shows as text. Web and email links open in a new tab, and a link to anywhere else shows as plain text. A footnote mark jumps to its note in the same reply, and the note's arrow jumps back. An image shows as a link to it rather than loading. While a turn runs, the button reads **Steer**: what you send joins the running turn, as a message typed into the TUI does. **Stop** cancels the turn.
- **Tool calls.** Each tool call is a card with the tool's name, its title, and its status. Open a card to see its output, or the diff of a file it changed.
- **Approvals and questions.** In Ask mode, a tool that needs approval shows a card with what it would do: the command, the diff of a file edit or the whole content of a file write, the permission scopes each choice covers, any decision engine caution, and the tool's exact input. Below it is one button per choice, named as Caudra names it, such as allowing it once or rejecting it. Questions from the `question` tool and forms an MCP server asks for show as a form with a field per answer: text, a number, a checkbox, or a choice of one or several. The form checks required fields and numbers before it sends. When the same session is open in two tabs, both show the card, and answering in one clears it in the other.
- **Plan and subagents.** The session's plan, and a row for each subagent with its state and tokens, sit above the prompt box.
- **Model and modes.** The pickers in the session header switch the model, Build or Plan, and the permission mode: Ask, Auto, or Full access. The model picker lists exactly the models the session offers. The list grows when the server finds more models from your providers after the session opened.

The server's permission flags apply to every session a browser opens or reloads. `caudra serve --yolo` starts each one in Full access and `--auto` in Auto, over the mode a session saved. Global `always_yolo` and `always_auto` set the default, as [Permissions](/docs/permissions/) describes. Anyone signed in to the server gets that mode.

Sessions run in the server, not in the page. Closing or reloading the tab does not stop a turn. When the page loses the server, it says it is reconnecting and tries again, waiting longer each time up to eight seconds. Once it is back, it loads every session it shows again, one after another, with the turn still running. A session whose worktree is still being removed loads once it has moved, and holds up none of the others meanwhile. Each session keeps showing what it showed until its new copy arrives. Until then, and when a session fails to load, you cannot send it a prompt, stop its turn, or change its model or modes, and what you type stays in the box. A reload tries a failed session again. When the server is still sending the page an earlier session, or is busy starting many other sessions, the session says `Catching up…` and the page tries again shortly. A new session the server is too busy to start opens once it can, and the page says why when the server stays busy. A reload does not bring back the rows of subagents that finished in an earlier turn; the transcript's card for each subagent still shows what it returned. Stopping the server ends the sessions' running turns.

The page speaks the [Agent Client Protocol](/docs/acp/) to the server over a WebSocket at `GET /api/acp`, one JSON-RPC message per text message. A message that holds a line break closes the socket with `1007`, and one over 32 MiB, room for the largest image a prompt takes, with `1009`. A browser cannot send an `Authorization` header on a WebSocket, so the page first trades its device token for a ticket with `POST /api/acp/ticket`. It offers the ticket as a second subprotocol, `caudra.ticket.<ticket>`, beside `caudra.acp`, so the ticket appears in no address, history entry, or log. A ticket works once and only for 30 seconds. The server answers with `caudra.acp` alone, so the ticket is not sent back.

The server opens a socket only for a page it served. The browser names the page's origin in the `Origin` header, and a socket whose origin is not `http://` and the address the request names in its `Host` header gets `403 Forbidden`, before its ticket is used. Comparing with `Host` rather than the port the server listens on lets a page reached through an `ssh -L` tunnel open its socket. A request that is not a WebSocket handshake, or whose `Sec-WebSocket-Key` is not one 16-byte key, gets `400 Bad Request`, and one that asks for a WebSocket version other than 13 gets `426 Upgrade Required`. A socket without a fresh ticket gets `401 Unauthorized`. A socket does not count toward the 256 connections and is not bound by their 10-second lifetime. The server pings it every 15 seconds and closes it when the page has not answered for 45. At most 64 sockets are open at once, and one beyond them gets `503 Service Unavailable`. When the server closes a socket, it waits up to half a second for the page to close its side.

## Projects and worktrees

The server lists a project for every directory a saved session works in, and for every directory you add. A git repository is one project, named after its main checkout, wherever in it a session works. Its linked worktrees are listed under it, the main checkout first, each with its branch and the sessions that work in it. A bare repository is a project named after its own directory, with linked worktrees only. A submodule is the main checkout of a repository of its own, so its linked worktrees are listed under it. A directory outside git is a project of its own with no worktrees. Added projects stay listed after the server restarts. A worktree created or removed elsewhere, by `/worktree` or by git, shows up the next time the list loads.

In the sidebar, the button beside **Projects** adds a project by its absolute path and picks it. The button on a project or worktree row starts a new chat in its directory. Under a repository, **New worktree** asks for a branch and creates the worktree, then picks it and starts a chat there. The bin on a worktree row asks before it removes the worktree. When the server refuses, the row says why until you dismiss it.

A new worktree is made as [`/worktree`](/docs/worktrees/#creating-a-worktree) makes one outside Herdr and Orca: git creates a branch and a directory for it under `worktrees.directory`. Leave the branch empty to have one named for you, starting with `caudra/`. It starts at `HEAD` unless you name another branch, tag, or commit.

Removing a worktree keeps its branch, and its saved sessions move back to the same directory in the main checkout, or to the main checkout itself when it has no such directory, as a [removal](/docs/worktrees/#removing-a-worktree) by `/worktree` does. The sessions of a bare repository's worktree all move to the repository's own directory, never into a directory inside it. A server started with `--ephemeral` moves its own sessions and leaves your saved sessions where they are. A session counts for the worktree it works in even when it was opened through a symlink, or works in a directory deleted since. The server refuses the removal, and changes nothing, when:

- the worktree has uncommitted changes. The refusal names the first ten changed files and counts the rest. Commit, stash, or discard them first. Untracked files count even when the repository's git config hides them. Ignored files, such as `.env` or `node_modules`, do not count, and they are deleted with the worktree, as `/worktree` deletes them.
- a session that works in it is busy in the server: running a turn, waiting for your answer to a question or an approval, or starting. The server then closes none of its sessions there. A session open in another Caudra refuses the removal too. The refusal names the first ten such sessions and counts the rest. Let the turns finish, or close the sessions, first. A server started with `--ephemeral` also refuses while one of your saved sessions there is open.
- a session there does not close within 30 seconds. The server then says what each such session is doing, and the refusal names it, saved or not: by name alone when it is busy, followed by `still stopping` when it closed but has not stopped yet, or by `still open` when the server cannot say in time. Remove the worktree again once it has stopped.
- a terminal in the browser started in it, in a directory inside it, or through a symlink that leads into it, and is not closed yet, even when its shell exited. The refusal counts them. Close them first. Only the directory a terminal started in counts: a terminal that changed into the worktree with `cd` later does not hold it, and loses its directory when the worktree goes.
- the worktree is already being removed.
- the server is stopping. It creates no worktree then either.

The server's own sessions in the worktree that are idle close before it is removed. A page that shows one says `This chat closed so its worktree, <name>, could be removed.` Its prompt box takes nothing until you press **Reopen**, which opens the session from the directory it moved to. Clicking it in the sidebar does the same. When the removal is refused after they closed, because a file changed meanwhile or a session there is open in another Caudra, **Reopen** opens the session where it was. A session still stopping says so when you press **Reopen**, and opens where it was once it has stopped. One whose stop failed says why instead. A page that was disconnected while its chat closed, or whose chat failed to open, asks the server where the session works now when it connects again and when you click the chat in the sidebar. A chat in a remote workspace, which no removal moves, and a new chat the server has not saved yet open where they were.

While a removal runs, the server opens no session and starts no terminal in the worktree, even through a symlink to it, and a page that asks to gets an error saying why. A session another Caudra opens there meanwhile stays in the removed directory until that Caudra closes it, and moves out the next time the projects are listed after that. When the worktree is gone but its sessions could not be moved, the server says so, and listing the projects again moves them, even one opened through a symlink to the worktree, unless that symlink leads to a directory that exists by then.

The main checkout cannot be removed.

## Session status

Every session that is open, in the server or in a TUI, shows a status line in the sidebar:

| Status | Meaning |
|---|---|
| **Working**, with a spinner | A turn runs |
| **Blocked: permission** | A tool waits for your approval |
| **Blocked: question** | A question or a form waits for your answer |
| **Blocked: sign-in** | The TUI waits for you to sign in to a provider |
| **Idle** | The session waits for a prompt |
| **Stopping** | The server closed the session, and it has not stopped yet |
| **Failed** | The last turn in the TUI failed, and nobody has looked at it yet |

A session a TUI has open also reads **in terminal**. The subagents a session runs are listed under it by name, up to eight, and a **+N more** line counts the rest. A row leaves when its subagent finishes.

The server learns what its own sessions do as they change. It asks the TUIs of your user on this machine once a second, and only while a page shows the sidebar, so a TUI's change shows, and a TUI that quits or is killed drops its **in terminal** mark, usually within about a second. While other TUIs do not answer, it can take up to 8 seconds. How TUIs list their sessions, and who can read that list, is described in [Cross-session messaging](/docs/messaging/). A TUI on Windows lists nothing, and a session on a remote workspace is not listed, so those show only **In a terminal**. A sandboxed session is listed. A TUI that does not answer within 2 seconds, such as one suspended with Ctrl-Z, shows only **In a terminal** until it answers again, and the others still show what they do.

The page reads `GET /api/status`, a stream of [server-sent events](https://html.spec.whatwg.org/multipage/server-sent-events.html), with its device token. It opens with a `snapshot` event, a list of every open session, and then sends a `status` event for each session that changed. Each one is `{"session": "…", "state": …, "subagents": […], "more": 0, "holder": "server"}`. `state` is `"working"`, `"idle"`, `"done"`, `"error"`, `{"blocked": "permission"}`, `{"blocked": "question"}`, `{"blocked": "auth"}`, or `null` where the holder does not say. `holder` is `"server"` or `"terminal"`, and `null` once the session is open nowhere. A session the server closed that has not stopped yet also has `"stopping": true`. A comment line every 15 seconds keeps the stream alive. A stream that falls 64 events behind is closed, and every stream ends after 10 minutes with a `renew` event. The page then opens a new one at once and keeps showing what it heard until the new snapshot replaces it. After it loses the server, it opens a new one too, waiting longer each time, up to 15 seconds. A stream is not bound by the 10-second connection lifetime. At most 8 are open at once, and one beyond them gets `503 Service Unavailable`.

## Terminals

The tabs above the main pane hold the chat and a tab for each terminal the server runs. **Terminal** opens a new one in the directory of the picked project or worktree, or where the open session runs when no project is picked. Without either it is greyed out and says why. A terminal runs your login shell, from `$SHELL` or the shell your account names without it, as the user the server runs as. It gets the server's environment with `TERM=xterm-256color` and `COLORTERM=truecolor`, but without the variables that tie a shell to the terminal or editor the server was started in, such as `TMUX`, `ZELLIJ`, `TERM_PROGRAM`, `WT_SESSION`, and `NVIM`, and every variable whose name starts with `HERDR_`, `ORCA_`, `WEZTERM_`, `ITERM_`, or `GHOSTTY_`, Orca's tokens among them, since it does not run in that terminal. It also goes without the agent directories Orca sets in its own terminals, such as `OPENCODE_CONFIG_DIR` and `CODEX_HOME` when they hold the directory Orca recorded, and without `GIT_ASKPASS` and `GIT_EDITOR` when they point at VS Code's helpers. Your own settings stay, such as `ZELLIJ_CONFIG_DIR`, `WEZTERM_CONFIG_FILE`, and `HERDR_CONFIG_PATH`, and so do a `CODEX_HOME`, `GIT_ASKPASS`, or `GIT_EDITOR` of your own. The directories Caudra keeps its state in stay too, Orca's included, so `caudra` in a terminal finds the sessions the server shows. On Windows, names match whatever their case. On Windows it runs `%COMSPEC%`, `cmd.exe` without it. On a machine without graphics acceleration, or a browser without WebGL, terminals use a simpler renderer that shows 24-bit colours in the terminal's default colour. A link a program prints opens in a new tab when it is a web address; any other link does nothing.

Terminals run in the server, not in the page. A terminal you hide keeps running and its tab keeps up with it. A reload, or the same server in another tab, shows each terminal's screen again from the last 2 MiB of its output, and the tab shows the terminal it showed before. When the page loses a terminal's socket, it reconnects and picks up where its screen left off, waiting longer each time up to four seconds. When output comes faster than the page can draw it, the page stops reading until it caught up, then picks up where its screen left off. Before any reconnect, the page first draws most of the output it already has, so a page that draws slowly does not pile up more. When the page falls more than 2 MiB behind reading output, it shows the latest 2 MiB. When the server closes a socket before the page has its replay, or answers with something the page does not expect, the page waits before it reconnects, as when it loses a socket. When the shell exits, its tab says **Exited** and shows its last screen until you close it. The × beside the tabs closes the shown terminal and ends what runs in it. One server runs at most 32 terminals. A terminal holds the worktree it started in until you close it, even after its shell exits, so that worktree is not [removed](#projects-and-worktrees) meanwhile.

**Open in terminal** in a session's header opens the session in Caudra's TUI, in a new terminal in the session's directory, running `caudra --session <id>`. The chat in the page lets go of the session first, so the TUI can open it. The page opens the terminal only once the server confirmed that the chat let go. It is greyed out while a turn runs, while the session loads, and while the chat reconnects to the server. It is also greyed out while the server has closed the session so its worktree could be removed, until you reopen it, and while another process holds the session open, until you quit it there. On a server started with `--ephemeral` it is always greyed out, since the server keeps its sessions only while it runs and Caudra in a terminal does not find them.

Closing a terminal hangs up on its shell and everything the shell started, and kills what is still running a second later, again and again for up to another second, so a program that keeps starting others ends too. On Linux, macOS, and other Unix systems that is every process in the terminal's session, background jobs included. A program that starts a session of its own, such as one started with `setsid`, is no longer part of the terminal and keeps running, and once the terminal closes its output shows nowhere. It does not hold up the close, even when it keeps the terminal open and never reads what you typed. On Windows the shell is killed, and the programs attached to its console end with it. Stopping the server closes every terminal the same way. A server killed outright, as with `kill -9`, closes nothing: programs in its terminals that ignore the hangup keep running.

Each terminal streams over a WebSocket at `GET /api/terminals/<id>/connect?cursor=<offset>`, with a ticket from `POST /api/terminals/<id>/ticket` that works once, for 60 seconds, and only for that terminal. The page offers it as a `caudra.ticket.<ticket>` subprotocol beside `caudra.terminal`, as the [chat](#chat) socket does. `cursor` is the offset into the terminal's output to replay from, or `-1` for output from now on. Every message is binary, and its first byte says what the rest is. `0x01` is output. `0x00` is JSON such as `{"cursor": 4096, "truncated": false}` once the replay is sent: `cursor` is where live output starts, and `truncated` says the server no longer had the output at the asked offset and replayed from the oldest it has, so the page clears its screen once it has drawn what came before. What the page sends is input to the terminal, at most 64 KiB a message, and a larger one closes the socket with `1009`. The page splits a paste into messages that fit. The page resizes a terminal with `PUT /api/terminals/<id>`. When the shell exits, the socket closes with `4404` after the last output. A page that reads output more slowly than the terminal writes it, so that the 2 MiB the server keeps no longer hold what the page has not read, is closed with `4408` and reconnects from its cursor.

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
| `GET /api/projects` | Lists the [projects](#projects-and-worktrees) as JSON |
| `POST /api/projects` | Adds the directory sent as `{"path": "…"}`, an absolute path, and returns its project with `201 Created` |
| `GET /api/projects/<id>/worktrees` | Lists the project's checkouts, the main one first |
| `POST /api/projects/<id>/worktrees` | Creates a worktree from `{"branch": "…", "base": "…"}`, where both are optional, and returns it with `201 Created` |
| `DELETE /api/worktrees/<id>` | Removes a linked worktree and answers `204 No Content` |
| `GET /api/projects/<id>/sessions?cursor=…` | Lists the sessions of a project's row, as the sidebar does, a page at a time |
| `GET /api/worktrees/<id>/sessions?cursor=…` | Lists the sessions of a linked worktree's row, a page at a time |
| `GET /api/sessions/<id>` | Returns where a saved session works, as `{"cwd": "…"}` |
| `GET /api/status` | Streams what every open session does, as [Session status](#session-status) describes |
| `GET /api/terminals` | Lists the server's terminals as `[{"id": …, "cwd": "…", "command": …, "exited": false}]` |
| `POST /api/terminals` | Starts a terminal from `{"cwd": "…", "command": "…"}` and answers `201 Created` with it. `cwd` must be an absolute path to a directory, or the answer is `400 Bad Request`. `command` is optional and runs through the shell. A terminal beyond the 32 a server runs gets `429 Too Many Requests`, and one in a worktree being removed gets `409 Conflict`. `503 Service Unavailable` means the server cannot run terminals: it is stopping; it lost the thread that collects the exit of closed terminals' shells, so restart it; 8 or more threads of closed terminals are still running, so try again once fewer run or restart it; or, on macOS, the system cannot wait on a terminal's output |
| `PUT /api/terminals/<id>` | Resizes the terminal to `{"cols": …, "rows": …}`, each from 1 to 1000 |
| `DELETE /api/terminals/<id>` | Closes the terminal and ends what runs in it. A terminal that is still starting gets `409 Conflict` |
| `POST /api/terminals/<id>/ticket` | Returns a one-time ticket for the terminal's socket as `{"ticket": "…"}` |
| `GET /api/terminals/<id>/connect` | Opens the terminal's socket, as [Terminals](#terminals) describes. It takes the ticket instead of a bearer token |

A project has an `id`, its `root`, a `name`, its `worktrees`, which is `null` outside git, and the `sessions` in none of its checkouts. A worktree has an `id`, its `root`, its `branch`, which is `null` on a detached `HEAD`, `main` for the main checkout, and its `sessions`. A session has its `id`, `title`, `cwd`, and `updated_at` in seconds. An ID stands for one path in the list and works only while the list holds that path, so an unknown ID gets `404 Not Found`. A path that is relative or names no directory, a branch name that git refuses, and a base that names no commit get `400 Bad Request`. A refused removal, a worktree that conflicts with what the repository holds, and a worktree route for a project outside git get `409 Conflict`. A conflict is a branch checked out in another worktree, a worktree directory that exists, or a repository with no commit yet to start from. A creation or removal while the server stops gets `503 Service Unavailable`. So does one while 64 git commands the server started are still starting, running or left behind, which says the worktree changes are stuck: restart the server. A failure of git itself or of the server's storage, such as a repository that git cannot read or sessions that could not move out of a removed worktree, gets `500 Internal Server Error`. Each error is one line of text that says why, with a newline in a file name or session title shown as `\n`. Creating or removing a worktree may take as long as git needs, so its request stays open until it answers, for up to 12 minutes.

A row's session list answers `{"sessions": […], "nextCursor": "…"}`, the 100 newest first, each with its `id`, `cwd`, `title`, and `name`, its first prompt. Pass `nextCursor` back as `cursor` for the next page, which is the last when `nextCursor` is `null`. A cursor that no page returned gets `400 Bad Request`. `GET /api/sessions/<id>` answers `{"cwd": "…", "remote": false}` once no removal is moving the session, so it names the directory a removal moved it to, waiting for up to 12 minutes. A session still moving after that gets `503 Service Unavailable`, so ask again. A session in a remote workspace answers at once, with `remote` set to `true` and the directory it works in there. A session that was never saved gets `404 Not Found`.

Every `/api` route except the two sockets, `GET /api/acp` and `GET /api/terminals/<id>/connect`, needs the secret or a device token, sent as `Authorization: Bearer <token>`. The sockets take a ticket instead, and the pages and `POST /auth/login` need neither. `POST /api/login-code` and `POST /api/shutdown` take only the secret, so a signed-in browser gets `403 Forbidden` from them. No response may be cached except the web UI's files, as [Web UI](#web-ui) describes. The page loads only its own scripts and styles, no other site may frame it, and it sends no referrer.

### Session search

`GET /api/sessions/search` searches the same history index as `/search-history` in the TUI. Before it searches, it indexes sessions that are new or changed since the last search, for up to 1.5 seconds, so a session you just started is found too. `q` holds the words to search for, and a request without them gets `400 Bad Request`. `project` is optional. It takes the absolute path of a directory and keeps the sessions of the project that directory is in, with its linked worktrees. Without it, every project is searched. Only sessions the sidebar can list match, so a session that runs in a remote environment never does. The reply lists up to 50 sessions, best match first, each once, as `id`, `title`, `cwd`, the directory the sidebar lists the session in, `time` of the match, and `snippet`. The snippet is a list of `{"text": "…", "matched": true}` parts, where `matched` marks the searched words, so a page shows it as text rather than markup. No match is an empty list.

`GET /api/sessions/held` lists the sessions that another live process, such as a TUI, holds open, so the page can show that it cannot open them. Sessions the server runs itself are left out. On Windows a session's lock does not name its process, so `pid` is `null` there.

## Stopping

`Ctrl+C`, `SIGTERM`, `SIGHUP` (which closing the terminal sends), and `POST /api/shutdown` run the same stop. Windows has no `SIGTERM` or `SIGHUP`, so there the server stops on `Ctrl+C`, when you close its console window, or on the API call. The server stops accepting connections, removes `serve.json` while it still names this process, removes its socket, closes its port, gives open connections up to one second to finish, closes every chat and terminal socket, stops the sessions, lets go of the lock, and prints `Caudra server stopped` when its terminal is still open. While the sessions stop, the server closes every terminal, as [Terminals](#terminals) describes, and then finishes a worktree still being created or removed, which can take up to 12 minutes, and past a second it prints that it is finishing it. It starts no other creation or removal meanwhile. The `Ctrl+C` that stops the server, or on Linux and macOS a closed terminal, does not reach the git that does the work, or the hooks it runs. Press `Ctrl+C`, or send another stop signal, to stop without waiting: the server then kills that git and its hooks, though a hook that detaches into a session or process group of its own keeps running, and leaves the worktree as they left it. What else the server is still doing, such as asking the TUIs what they do, then gets 3 seconds to finish, and the sessions get 10 seconds more to stop. When a worktree change, or a git it ran that outlived its time limit, is still running, that work is still running after its 3 seconds, a session fails to stop or they run out of time, or a session that closed for a removal is still stopping or failed to stop, the server prints which, keeps the lock, and exits with an error, so the lock goes only with the process and no new server starts beside sessions that may still be running. A server started with `--ephemeral` that could not stop its sessions leaves its temporary state behind, since they may still write to it. On Linux and macOS, a later `--ephemeral` run removes it once that server's process is gone, but only a run that keeps its temporary state in the same folder, and only when other users cannot rename what is in that folder. On a file system that takes no file locks, such as some network file systems, an `--ephemeral` run starts with a warning, and no later run removes what it leaves. Anything left elsewhere stays until you delete it.

To keep the server running after you close the terminal on Linux or macOS, start it with `nohup caudra serve &`. It then ignores `SIGHUP`, and you stop it with `SIGTERM` or the API call. `nohup` writes the sign-in link to `nohup.out`, or run `caudra serve` again for a fresh one.

## While the server runs

A running server counts as a running Caudra, like a TUI. `caudra config migrate` writes nothing and names the server's process ID, and other Caudra processes leave global config upgrades for later. Stop the server first when you need either. See [Config file versions](/docs/configuration/#config-file-versions).
