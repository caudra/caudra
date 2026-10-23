---
title: "Web server"
description: "Start one Caudra web server per user with caudra serve."
---

`caudra serve` starts your Caudra web server. It is experimental. It serves a small API and, in a build with the `web-ui` feature, the [web UI](#web-ui). Other builds serve a placeholder page that names the feature.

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

The web UI is a React app that the `caudra` binary embeds when you build it with the `web-ui` feature. It has a sidebar for projects and sessions, a main pane, and the server's version. This release shows the shell: the sidebar lists no projects or sessions yet.

The page asks the server for `/api/info` every two seconds. When the server stops, a banner says that it is unreachable within a few seconds, and it clears once the server answers again. A restarted server has signed every browser out, so the page then asks you to open the link the new server prints.

Every path outside `/api` and `/auth` loads the app, so a link such as `/sessions/<id>` opens it directly. The script and stylesheet files under `/assets/` carry a hash of their contents in their names, so browsers keep them for a year without asking again. The page itself is checked with the server on every load, so an upgraded server takes effect on the next reload. A missing file under `/assets/` gets `404 Not Found`, as does an unknown route under `/api` or `/auth`.

The page may load only the server's own scripts, styles, images, and fonts, and connect only to the server, including WebSockets to the same host and port. Inline scripts are blocked. The only inline styles allowed are the ones the page adds itself, such as the scroll lock while the sidebar is open on a narrow screen. Those carry a nonce that changes on every load.

### Build with the web UI

The feature needs [bun](https://bun.sh) on `PATH`. The build runs `bun install --frozen-lockfile` and `bun run build` in `caudra-serve/web`, and builds without the feature never run bun.

```bash
cargo build --features web-ui
```

A later build runs bun again only when `caudra-serve/web/src`, `index.html`, `package.json`, `bun.lock`, `vite.config.ts`, `tsconfig.json`, or `components.json` changed. The feature build hands bun no `VITE_*` variable from its environment, and Vite reads no `.env` file, so nothing outside the sources reaches the bundle. When bun is missing, the build fails with an error that names bun and how to install it.

To work on the frontend, run a debug `caudra serve`, then `make web-dev`. It serves the app with hot reload at `http://localhost:5173` and forwards `/api` and `/auth` to the server at `127.0.0.1:22838`. Set `CAUDRA_SERVE_URL` to reach another. Vite listens on `localhost` only, which may resolve to `[::1]` rather than `127.0.0.1`. Sign in by opening `http://localhost:5173/` with the `#code=` part of the link the server printed.

## API

| Route | What it does |
|---|---|
| `POST /auth/login` | Trades a sign-in code, sent as `{"code": "…"}`, for a device token, returned as `{"token": "…"}` |
| `GET /api/info` | Returns `version`, `pid`, and `started_at` as JSON |
| `POST /api/login-code` | Returns a fresh sign-in code and the server's `pid` as `{"pid": …, "code": "…"}` |
| `POST /api/shutdown` | Stops the server and answers `202 Accepted` first |

Every `/api` route needs the secret or a device token, sent as `Authorization: Bearer <token>`. The pages and `POST /auth/login` do not. `POST /api/login-code` and `POST /api/shutdown` take only the secret, so a signed-in browser gets `403 Forbidden` from them. No response may be cached except the web UI's files, as [Web UI](#web-ui) describes. The page loads only its own scripts and styles, no other site may frame it, and it sends no referrer.

## Stopping

`Ctrl+C`, `SIGTERM`, `SIGHUP` (which closing the terminal sends), and `POST /api/shutdown` run the same stop. Windows has no `SIGTERM` or `SIGHUP`, so there the server stops on `Ctrl+C`, when you close its console window, or on the API call. The server stops accepting connections, removes `serve.json` while it still names this process, removes its socket, closes its port, gives open connections up to one second to finish, lets go of the lock, and prints `Caudra server stopped` when its terminal is still open.

To keep the server running after you close the terminal on Linux or macOS, start it with `nohup caudra serve &`. It then ignores `SIGHUP`, and you stop it with `SIGTERM` or the API call. `nohup` writes the sign-in link to `nohup.out`, or run `caudra serve` again for a fresh one.

## While the server runs

A running server counts as a running Caudra, like a TUI. `caudra config migrate` writes nothing and names the server's process ID, and other Caudra processes leave global config upgrades for later. Stop the server first when you need either. See [Config file versions](/docs/configuration/#config-file-versions).
