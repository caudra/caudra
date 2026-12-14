---
title: "Caudra Serve"
description: "Start one Caudra web server per user with caudra serve, and use it from a browser, the app, or other machines."
---

`caudra serve` starts your Caudra web server. It serves the [web UI](/docs/serve/web-ui/) and a small [API](/docs/serve/api/).

## Start the server

```bash
caudra serve
```

In a terminal, the server shows its address and the keys it takes:

```text
Caudra server ready · 0.3.0
  Open      http://127.0.0.1:22837/#code=Hk3…
            Opened in your browser
  Bookmark  http://127.0.0.1:22837
  The link signs in one browser, once, within 5 minutes.

  o open in browser · p sign in another device · r restart · q quit
```

On a desktop, the server opens the **Open** link in your browser, and the browser signs in. Over SSH, or on Linux without an X or Wayland display, it opens nothing, so open the link yourself. From another computer, forward the port first with `ssh -L 22837:127.0.0.1:22837 <host>`, then open the link there. `--no-open` keeps the browser closed. **Bookmark** is the address without the sign-in code, for a browser that already signed in.

On Linux and macOS, the server reads these keys from its terminal:

| Key | Action |
|---|---|
| `o` | Open a fresh sign-in link in your browser, or print it when this machine has no desktop |
| `p` | Print links and a QR code that sign in [another device](/docs/serve/sign-in/#another-device), as `caudra serve pair` does |
| `r` | [Restart](#restarting) the server |
| `q` | [Stop](#stopping) the server |

`Ctrl+C` stops the server too, and so does closing its terminal. To keep it running without a terminal, [start it at login](#start-at-login).

The block uses colour unless `NO_COLOR` is set. Output to a pipe or a file gets plain lines, and the server then opens no browser and reads no keys:

```text
Caudra server ready
  Local  http://127.0.0.1:22837/#code=Hk3…
```

When a server already runs, `caudra serve` prints a fresh sign-in link for it and opens the link on a desktop, as [One server per user](#one-server-per-user) describes.

### The sign-in page

A browser that is not signed in shows **Sign in to Caudra**, with two commands to copy. `caudra serve` on the server's machine gives that machine's browser a fresh link. `caudra serve pair`, run on the same machine, signs in [another device](/docs/serve/sign-in/#another-device), such as a phone. When a link was already used or has expired, the page says so. When the server does not answer, the page says that too, and **Try again** checks again once you start the server. [Signing in](/docs/serve/sign-in/) describes how links and sign-ins work.

### First run

When no project is listed yet and none was ever removed, the server adds the folder you start it in as your first project, or the repository that holds that folder. The terminal shows it under **Project**, below **Bookmark**. Your home folder and `/` never become projects, so a server started at login adds nothing.

Once the browser signs in, [Home](/docs/serve/web-ui/#home) shows **Getting started** with three steps:

1. **Add a project folder** opens a folder picker on the server's machine. It starts out done when the server added a project.
2. **Connect a model provider** signs in to a provider or saves a key. When the default model's provider already has an account, or needs none, this step starts out done.
3. **Start your first session** moves to the prompt box. Type what you want done and press Enter, as [Chat](/docs/serve/chat/) describes.

The list goes away once all three steps are done. **Hide** dismisses it in this browser.

In the TUI, [`/web`](/docs/commands/) opens the web UI in your browser, and starts `caudra serve` in the background when no server runs. On a machine without a desktop, it shows the link and an `ssh -L` command that forwards the port.

### Start at login

`caudra serve install` replaces a running server and installs a service that runs as your user at login. Linux uses `~/.config/systemd/user/caudra-serve.service`. To keep serving after logout, run `loginctl enable-linger "$USER"`. On macOS, launchd loads `~/Library/LaunchAgents/ai.caudra.serve.plist`. Both services restart after a failure.

The service prints no sign-in link. Once the service is installed, `caudra serve install` tells you to run `caudra serve` to sign in, which finds the running server, prints a link, and opens it in your browser. It also prints how to check the service, such as `systemctl --user status caudra-serve.service` and `journalctl --user -u caudra-serve.service` on Linux, or `launchctl print gui/$(id -u)/ai.caudra.serve` on macOS. Run `caudra serve uninstall` to stop and remove the service. Service installation is unavailable on Windows.

## One server per user

Each [state directory](/docs/configuration/#directory-layout) has at most one server. A lock file in it decides which process serves, and `serve.json` beside it tells clients where that server listens. On Linux and macOS the server also listens on a Unix socket, `serve/socket` in the same directory. Only your user may enter the `serve` directory, so no other user can connect to the socket. Run `caudra serve` again while a server runs and it prints a fresh sign-in link for that server and its process ID, opens the link in your browser on a desktop unless you pass `--no-open`, then exits:

```text
Caudra server already running
http://127.0.0.1:22837/#code=Qm8…
PID 41234
```

It exits with code 0 when the running server is the same Caudra version. When the versions differ, it also prints both versions on stderr and exits with code 2. `caudra serve --replace` asks the running server to stop, waits for it to let go, and starts in its place. `caudra serve restart` has the running server [restart](#restarting) itself.

A server that was killed leaves its `serve.json` and its socket behind. The next `caudra serve` finds the lock free, removes both, and starts. It removes only a socket that your user owns. When something else is at `serve/socket`, or `serve` is not a directory that only your user may enter, `caudra serve` leaves it in place and exits with an error that names it. When the server that `serve.json` names does not answer, or refuses the secret in it, for example because it is stopping, `caudra serve` asks again for up to five seconds and starts once the lock is free. When a server answers with the right secret but is another process than the one `serve.json` names, `caudra serve` exits with an error that names both process IDs.

`caudra serve` trusts `serve.json` only when it is a regular file that your user owns and no other user may read or write. Otherwise it exits with an error that names the file. For a file that another user owns, the error tells you to remove it. For a file of yours that others may read or write, it gives the `chmod 600` that fixes it. Windows skips the owner and mode check, so there the file is as private as your user profile. The regular-file check runs everywhere.

On Linux and macOS, the state directory must belong to your user, and no other user may write to it, because whoever may write there could replace `serve.json` and the socket. Caudra creates it that way, and at startup makes it owner-only again when other users may write to it. When it belongs to another user, or its mode cannot be changed, `caudra serve` exits before it touches anything in it, with an error that names the directory. For a directory that another user owns, set `XDG_STATE_HOME` to a directory of your own. Otherwise the error gives the `chmod go-w` that fixes it.

A Unix socket's path has a length limit: 107 bytes on Linux and 103 on macOS. When the state directory is so deep that `serve/socket` in it is longer, `caudra serve` exits with an error that names the path and the limit. Set `XDG_STATE_HOME` to a shorter directory.

On Linux and macOS, `caudra serve` reaches the running server over the socket. It sends the secret only after it has checked that the process on the other end runs as your user. Browsers that hold every connection to the port do not block the socket. On Windows it reaches the server over its port, and sends the secret only to a loopback address or one this machine has at that moment. After this machine loses the address the server listens on, it refuses with an error that says to start the server again. Each request waits up to two seconds for an answer, and `caudra serve` asks again for up to five seconds in all. While browsers or other programs hold every connection to the port, it can run out of time and exit with an error that the server did not answer. A held connection closes within 11 seconds, or within 12 minutes while its request creates or removes a [worktree](/docs/serve/projects/). Then run `caudra serve` again. If that server stops just as you run `caudra serve` and a program that another user runs takes the port at that moment, that program receives the old secret, which no longer works, and the sign-in link that `caudra serve` prints opens that program's page.

## Ports and addresses

| Build | Default port |
|---|---|
| Release | `22837` |
| Debug | `22838` |

A debug build also keeps its own state directory, so a debug server and a release server run side by side. `--port <PORT>` picks another port, and `--port 0` picks any free one. When the port is taken, `caudra serve` exits with an error that names the address. On Linux it also names the program that holds the port when that program runs as your user.

The server listens on `127.0.0.1`. `--bind` takes another IP address: another loopback address such as `::1`, one address of this machine such as its Tailscale address, or `0.0.0.0` or `::` for every address, so that [other devices](/docs/serve/sign-in/#another-device) reach it. `localhost` is refused with a pointer to `127.0.0.1` or `::1`, and other names are refused as invalid IP addresses. The API is plain HTTP, so on an address outside loopback the server ends its startup block with a warning, because anyone on the network between a device and the server can read and change what they send each other. Outside a network you trust, such as a tailnet, keep the server on loopback and reach it another way. [`caudra connect`](/docs/connect/) gives it an HTTPS address that works from anywhere. `ssh -L` and TLS proxies such as `tailscale serve` work too.

The server answers requests addressed to `localhost`, a loopback address (`127.0.0.0/8` or `[::1]`), the address it listens on, or a name or address that `allowed_hosts` in the global [`[serve]`](/docs/configuration/#serve) table lists, on any port. On `0.0.0.0` it answers the IPv4 addresses that this machine's network interfaces had when it started, and on `::` their IPv6 addresses too, since it then takes IPv4 connections as well. IPv4 link-local addresses (`169.254.0.0/16`) are among them, but IPv6 link-local ones (`fe80::/10`) are not, because a browser cannot open a link to one. On a system that lets `::` take IPv6 connections only, the server answers and lists only the IPv6 addresses. A request for any other name, such as a website whose name resolves to this machine, or with more than one `Host` header, gets `421 Misdirected Request`. Restart the server after an interface gets a new address. At most 256 connections to the port are open at once, and the socket has 8 of its own. A connection beyond them waits until one ends. A connection lasts at most 10 seconds, except while it creates or removes a [worktree](/docs/serve/projects/), which may hold it open for up to 12 minutes. The server then finishes the request in progress and closes the connection, or drops it one second later. This frees the connection of a client that sends a request slowly or never reads the replies, and a browser opens a new connection when it needs one.

## Signing in

Open the web UI on this machine, sign in from another device, and see or sign out the browsers that are signed in. See [Sign-in and devices](/docs/serve/sign-in/).

## Web UI

The web UI has a sidebar for projects and sessions, center tabs that hold chats, files, and terminals, and a right panel. Server pages manage devices, nodes, providers, and settings. See [Web UI](/docs/serve/web-ui/), and [Usage, speed, and efficiency](/docs/serve/usage/) for what each machine spent.

## Media and HTML previews {#media-and-html-previews-experimental}

Images, PDFs, HTML pages, workbooks, drawings, audio, and video open in viewers in the page, and the **Artifacts** panel collects what a conversation showed. See [Previews and artifacts](/docs/serve/previews/).

## Chat

A chat tab shows one session's conversation, with a composer and controls below it. See [Chat](/docs/serve/chat/) and [Composer and session controls](/docs/serve/composer/).

## Projects and worktrees

The sidebar lists projects and their Git worktrees. The **Files** and **Changes** panels browse, edit, diff, and commit their files. See [Projects and worktrees](/docs/serve/projects/), [Files](/docs/serve/files/), and [Source control](/docs/serve/changes/).

## Events

The page follows changes through a stream of server-sent events at `GET /api/events`. See [Event stream](/docs/serve/events/).

## Terminals

Each terminal the server runs has a center tab in the page. See [Terminals](/docs/serve/terminals/).

## Built-in browser {#built-in-browser-experimental}

The server runs Chromium for its projects, shared by you and the agent. See [Built-in browser](/docs/serve/browser/).

## Linked processes {#linked-processes-experimental}

Another Caudra process, such as a TUI or `caudra node` on another machine, can link to the server. The web UI then shows that process's sessions, projects, files, and terminals as it shows its own. See [Nodes](/docs/serve/nodes/), [Link a TUI](/docs/serve/link-tui/), [Node configuration](/docs/serve/node-settings/), [Hub resources](/docs/serve/hub/), and [Hub library](/docs/serve/hub-library/).

## API

The web UI and the app use an HTTP API under `/api`, which other clients can call with a device token. See [Caudra Serve API](/docs/serve/api/) and [Node and hub API](/docs/serve/node-api/).

## Stopping

`Ctrl+C`, `q` in the server's terminal, `SIGTERM`, `SIGHUP` (which closing the terminal sends), and `POST /api/shutdown` run the same stop. Windows has no `SIGTERM` or `SIGHUP`, so there the server stops on `Ctrl+C`, when you close its console window, or on the API call. The server stops accepting connections, removes `serve.json` while it still names this process, removes its socket, closes its port, gives open connections up to one second to finish, closes every chat and terminal socket, stops the sessions, lets go of the lock, and prints `Caudra server stopped` when its terminal is still open. While the sessions stop, the server closes the terminals that end with it, as [Terminals](/docs/serve/terminals/) describes, and then finishes a worktree still being created or removed, which can take up to 12 minutes, and past a second it prints that it is finishing it. It starts no other creation or removal meanwhile. The `Ctrl+C` that stops the server, or on Linux and macOS a closed terminal, does not reach the git that does the work, or the hooks it runs. Press `Ctrl+C`, or send another stop signal, to stop without waiting. The server then kills that git and its hooks, and leaves the worktree as they left it. A hook that detaches into a session or process group of its own keeps running. What else the server is still doing, such as asking the TUIs what they do, then gets 3 seconds to finish, and the sessions get 10 seconds more to stop. In these cases the server prints which one happened, keeps the lock, and exits with an error:

- A worktree change, or a git it ran that outlived its time limit, is still running.
- The server's other work is still running after its 3 seconds.
- A session fails to stop, or the sessions run out of time.
- A session that closed for a removal is still stopping or failed to stop.

The lock then goes only with the process, so no new server starts beside sessions that may still be running. A server started with `--ephemeral` that could not stop its sessions leaves its temporary state behind, since they may still write to it. On Linux and macOS, a later `--ephemeral` run removes it once that server's process is gone, but only a run that keeps its temporary state in the same folder, and only when other users cannot rename what is in that folder. On a file system that takes no file locks, such as some network file systems, an `--ephemeral` run starts with a warning, and no later run removes what it leaves. Anything left elsewhere stays until you delete it.

To keep the server running after you close the terminal on Linux or macOS, start it with `nohup caudra serve &`. It then ignores `SIGHUP`, and you stop it with `SIGTERM` or the API call. `nohup` writes the sign-in link to `nohup.out`, or run `caudra serve` again for a fresh one.

## Restarting

A restart stops the server as [Stopping](#stopping) describes, prints `Caudra server stopped, restarting`, and starts it again with the same arguments, in the same process and terminal. It runs the binary at the path `caudra serve` started from, or the first `caudra` on `PATH` when you started it by name, so a binary you rebuilt or updated there takes over. The new server takes the [terminals](/docs/serve/terminals/) back, and pages reconnect once it answers. On Windows the old process starts the new one, waits for it, and exits with its exit code.

Three things restart the server:

- `r` in its terminal, on Linux and macOS.
- `caudra serve restart` asks the running server to restart, waits up to 60 seconds for the new server to answer, and prints its process ID and version. The server restarts itself, so the command may end with the terminal it ran in, which suits agents and scripts. It exits with an error when no server runs, the server refuses, or no new server answers in time.
- **Restart server…** in the web UI's Settings menu or command palette asks first, then calls [`POST /api/restart`](/docs/serve/api/).

`Ctrl+C`, `q`, `SIGTERM`, `SIGHUP`, and `POST /api/shutdown` never restart. Before it stops for a restart, the server runs its binary with `--version`. When that fails or takes more than 5 seconds, the server refuses the restart and keeps serving. After `r` it prints why, the API answers `409 Conflict`, and `caudra serve restart` prints why and exits with an error. A stop that ends with an error still restarts, after printing the error. On Linux, when the binary cannot start after the stop, the process starts the binary it ran from instead, so the server comes back on the old version.

## While the server runs

A running server counts as a running Caudra, like a TUI. `caudra config migrate` writes nothing and names the server's process ID, and other Caudra processes leave global config upgrades for later. Stop the server first when you need either. See [Config file versions](/docs/configuration/#config-file-versions).
