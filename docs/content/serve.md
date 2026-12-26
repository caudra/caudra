---
title: "Caudra Serve"
description: "Start one Caudra web server per user with caudra serve, and use it from a browser, the app, or other machines."
---

`caudra serve` starts your Caudra web server. It serves the [web UI](/docs/serve/web-ui/) and a small [API](/docs/serve/api/).

## Start the server

Run `caudra serve` to start the server and sign in from your browser.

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

- `Open` is the sign-in link. On a desktop, the server opens it in your browser. Over SSH, or on Linux without an X or Wayland display, open it yourself. `--no-open` keeps the browser closed.
- `Bookmark` is the address without the sign-in code, for a browser that already signed in.
- From another computer, forward the port first with `ssh -L 22837:127.0.0.1:22837 <host>`, then open the link there.

On Linux and macOS, the server reads these keys from its terminal:

| Key | Action |
|---|---|
| `o` | Open a fresh sign-in link in your browser, or print it when this machine has no desktop |
| `p` | Print links and a QR code that sign in [another device](/docs/serve/sign-in/#another-device), as `caudra serve pair` does |
| `r` | [Restart](#restarting) the server |
| `q` | [Stop](#stopping) the server |

`Ctrl+C` and closing the terminal stop the server too. To keep it running without a terminal, [start it at login](#start-at-login).

The block uses colour unless `NO_COLOR` is set. When output goes to a pipe or a file, the server prints plain lines, opens no browser, and reads no keys:

```text
Caudra server ready
  Local  http://127.0.0.1:22837/#code=Hk3…
```

### The sign-in page

A browser that is not signed in shows `Sign in to Caudra` with two commands to copy, both run on the server's machine.

| Command | Signs in |
|---|---|
| `caudra serve` | This machine's browser, with a fresh link |
| `caudra serve pair` | [Another device](/docs/serve/sign-in/#another-device), such as a phone |

The page says when a link was already used or has expired, and when the server does not answer. `Try again` checks again once you start the server. [Sign-in and devices](/docs/serve/sign-in/) describes how links and sign-ins work.

### First run

When no project is listed yet and none was ever removed, the server adds the folder you start it in as your first project, or the repository that holds that folder. The terminal shows it under `Project`, below `Bookmark`. Your home folder and `/` never become projects, so a server started at login adds nothing.

Once the browser signs in, [Home](/docs/serve/web-ui/#home) shows `Getting started` with three steps:

1. `Add a project folder` opens a folder picker on the server's machine. The step starts out done when the server added a project.
2. `Connect a model provider` signs in to a provider or saves a key. The step starts out done when the default model's provider already has an account or needs none.
3. `Start your first session` moves to the prompt box. Type what you want done and choose `Start and send`, as [Chat](/docs/serve/chat/) describes.

The list goes away once all three steps are done. `Hide` dismisses it in this browser.

In the TUI, [`/web`](/docs/commands/) opens the web UI in your browser and starts `caudra serve` in the background when no server runs. On a machine without a desktop, `/web` shows the link and an `ssh -L` command that forwards the port.

### Start at login

`caudra serve install` installs a service that runs the server as your user at login. It replaces a running server.

| System | Service file | Check the service with |
|---|---|---|
| Linux | `~/.config/systemd/user/caudra-serve.service` | `systemctl --user status caudra-serve.service` and `journalctl --user -u caudra-serve.service` |
| macOS | `~/Library/LaunchAgents/ai.caudra.serve.plist`, loaded by launchd | `launchctl print gui/$(id -u)/ai.caudra.serve` |
| Windows | Not available | |

- Both services restart after a failure.
- On Linux, run `loginctl enable-linger "$USER"` to keep serving after logout.
- The service prints no sign-in link. Run `caudra serve` to sign in: it finds the running server, prints a link, and opens it in your browser. `caudra serve install` tells you this and prints the commands that check the service.
- `caudra serve uninstall` stops and removes the service.

## One server per user

Each [state directory](/docs/configuration/#directory-layout) has at most one server.

| Command with a running server | Result |
|---|---|
| `caudra serve` | Prints a fresh sign-in link and the process ID. On a desktop it opens the link unless you pass `--no-open`. It exits with code `0` for the same version, or prints both versions on stderr and exits with code `2` if they differ |
| `caudra serve --replace` | Asks the server to stop, waits for it to stop, then starts in its place |
| `caudra serve restart` | Asks the server to [restart](#restarting) itself |

```text
Caudra server already running
http://127.0.0.1:22837/#code=Qm8…
PID 41234
```

`serve.json` in the state directory tells clients where the server listens. On Linux and macOS, the server also listens on the Unix socket `serve/socket` in the same directory. Only your user may enter the `serve` directory, so no other user can connect to the socket.

If the server was killed, the next `caudra serve` removes the stale `serve.json` and socket before starting. It removes only a socket your user owns.

### Reach the running server

`caudra serve` checks the server named in `serve.json` before sending its secret. If the server does not answer or refuses the secret, the command waits up to two seconds per request and retries for up to five seconds in total. If the server was stopping, the command starts a new one once it stops.

| System | How `caudra serve` reaches the server |
|---|---|
| Linux and macOS | Over the Unix socket, even when the port is at its [connection limit](#connection-limits). The process at the other end must run as your user. |
| Windows | Over the port. It sends the secret only to a loopback address or an address this machine has at that moment. |

On Windows:

- If this machine loses the address the server listens on, the error tells you to start the server again.
- If the port is at its [connection limit](#connection-limits), `caudra serve` can time out. Run it again once a connection closes.
- If the server stops just as you run `caudra serve`, and a program that another user runs takes the port at that moment, that program receives the old secret, which no longer works. The sign-in link that `caudra serve` prints then opens that program's page.

### Errors about the state directory

`caudra serve` refuses to use files in the state directory that other users could change, and exits with an error that names the file or directory.

| Problem | The error |
|---|---|
| Another user owns `serve.json` | Tells you to remove the file |
| Other users may read or write your `serve.json` | Gives the `chmod 600` that fixes it |
| `serve.json` is not a regular file | Names the file |
| Another user owns the state directory | Names the directory. Set `XDG_STATE_HOME` to a directory of your own |
| Other users may write to the state directory, and Caudra cannot change its mode | Gives the `chmod go-w` that fixes it |
| `serve/socket` is longer than the socket path limit: 107 bytes on Linux, 103 on macOS | Names the path and the limit. Set `XDG_STATE_HOME` to a shorter directory |
| Something else is at `serve/socket`, or `serve` is not a directory that only your user may enter | Names it. `caudra serve` leaves it in place |
| A server answers with the right secret but is another process than the one `serve.json` names | Names both process IDs |

- On Linux and macOS, the state directory must belong to your user, and no other user may write to it, because whoever may write there could replace `serve.json` and the socket. Caudra creates it that way. At startup, it makes the directory owner-only again when other users may write to it, and exits before it touches anything when it cannot.
- Windows skips the owner and mode checks of `serve.json`, so there the file is as private as your user profile. The regular-file check runs everywhere.

## Ports and addresses

The server listens on `127.0.0.1`, on a port that depends on the build.

| Build | Default port |
|---|---|
| Release | `22837` |
| Debug | `22838` |

- A debug build also keeps its own state directory, so a debug server and a release server run side by side.
- `--port <PORT>` picks another port, and `--port 0` picks any free one.
- When the port is taken, `caudra serve` exits with an error that names the address. On Linux, the error also names the program that holds the port when that program runs as your user.

`--bind` takes another IP address:

| `--bind` | The server listens on |
|---|---|
| `127.0.0.1` | This loopback address, the default |
| Another loopback address, such as `::1` | That address |
| An address of this machine, such as its Tailscale address | That address |
| `0.0.0.0` or `::` | Every address, so that [other devices](/docs/serve/sign-in/#another-device) reach it |

`localhost` is refused with a pointer to `127.0.0.1` or `::1`. Other names are refused as invalid IP addresses.

The API uses plain HTTP. Outside loopback, startup ends with a warning that anyone on the network path can read and change the traffic.

Unless you trust the network, keep the server on loopback. [`caudra connect`](/docs/connect/) gives it an HTTPS address that works from anywhere. You can also use `ssh -L` or a TLS proxy such as `tailscale serve`.

### Connection limits

When all HTTP connections are in use, the next connection waits for one to close.

| Connection | Limit |
|---|---|
| TCP port | 256 simultaneous connections |
| Unix socket | 8 separate connections |
| [Chat socket](/docs/serve/chat/#chat-socket) | Not counted once connected |

### Allowed host names

The server accepts these `Host` values on any port:

- `localhost` and loopback addresses (`127.0.0.0/8` or `[::1]`)
- the address it listens on
- the names and addresses in `allowed_hosts` in the global [`[serve]`](/docs/configuration/#serve) table
- on `0.0.0.0`, the IPv4 addresses that this machine's network interfaces had when the server started, including IPv4 link-local addresses (`169.254.0.0/16`)
- on `::`, those IPv4 addresses and the interfaces' IPv6 addresses, except IPv6 link-local ones (`fe80::/10`), because a browser cannot open a link to one. On a system that lets `::` take IPv6 connections only, the server answers and lists only the IPv6 addresses.

A request for any other name, such as a website whose name resolves to this machine, or a request with more than one `Host` header, gets `421 Misdirected Request`. Restart the server after an interface gets a new address.

## Signing in

[Sign-in and devices](/docs/serve/sign-in/) shows how to sign in on this or another machine and sign out browsers.

## Web UI

The web UI has a sidebar for projects and sessions, center tabs that hold chats, files, and terminals, and a right panel. Server pages manage devices, nodes, providers, and settings. See [Web UI](/docs/serve/web-ui/), and [Usage, speed, and efficiency](/docs/serve/usage/) for what each machine spent.

## Media and HTML previews

Images, PDFs, HTML pages, workbooks, drawings, audio, and video open in viewers in the page, and the `Artifacts` panel collects what a conversation showed. See [Previews and artifacts](/docs/serve/previews/).

## Chat

A chat tab shows one session's conversation, with a composer and controls below it. See [Chat](/docs/serve/chat/) and [Composer and session controls](/docs/serve/composer/).

For a read-only chat outside session history, choose [Incognito](/docs/sessions/#incognito-sessions) in `New session`. Closing the tab or reloading the page discards the chat.

## Session hosts

A session host runs one local chat in a separate Caudra process so a turn can continue through a server restart.

On Linux or macOS, set this in the global `caudra.toml` and [restart the server](#restarting):

```toml
[serve]
session_holders = true
```

The default is `false`. With the setting on, each new local chat in the web UI or mobile app gets its own host. Resuming a saved local chat there also starts a host if no process owns the chat, even if you started it in the TUI. The host opens no terminal.

- Active chats stay with their current process. Turning the setting off leaves existing hosts in place.
- Listing sessions, reading history, and checking status never start a host.
- The setting does not affect linked nodes, active TUIs, standalone ACP sessions, apps, automations, or subagents.
- Serve warns if you use `--ephemeral` or an unsupported platform.
- If a host fails to start, Serve reports the error instead of starting the chat inside the server.

### Stop and start a session host

Choose `Stop host` in the web session menu or `Stop idle hosts` on the `Session hosts` page. Open tabs keep your draft and leave the host stopped.

Reopen the chat or reload the page to start the host again. In an open tab, you can also choose `Start host`.

Closing a tab disconnects that viewer. `Stop` in the composer cancels the current turn. Both leave the host running. After 30 continuous minutes without viewers or pending work, the host goes to sleep even if Serve is down.

`Session hosts` lists running hosts and hosts that do not answer. Stopped and sleeping hosts disappear from the list. Their chats stay in the session list.

### Update session hosts

Running hosts keep their original build when you restart Serve unless the update requires a [database migration](#database-migration-on-restart). In `Settings` > `Manage` > `Session hosts`, compare each host's build with the server's, even when the version numbers match.

1. Choose `Restart idle hosts`, or choose `Restart host` in one session's menu. Each restarted host loads the same saved session ID with the current binary.
2. Check the results. Stop and restart refuse a busy host. Bulk actions list the hosts they skipped. A running turn, queued work, a background task, an active goal, or a pending question or approval keeps a host busy.
3. Wait for the work to finish or cancel it, then retry. If replacement failed after the old host exited, choose `Start host`.

To stop or restart one busy host without waiting, choose `Stop host` or `Restart host` for it, then confirm with `Stop anyway` or `Restart anyway`. This cancels the session's running turn, subagents, shell commands, and queued prompts. The saved chat stays, and nothing resumes on its own.

- Bulk actions never stop a busy host.
- A host shown as `Unavailable` does not answer, so it cannot be stopped this way.

You can also manage hosts with [`caudra serve sessions`](/docs/cli/subcommands/#caudra-serve-sessions) or the [session hosts API](/docs/serve/api/#session-hosts).

## Projects and worktrees

The sidebar lists projects and their Git worktrees. The `Files` and `Changes` panels browse, edit, diff, and commit their files. See [Projects and worktrees](/docs/serve/projects/), [Files](/docs/serve/files/), and [Source control](/docs/serve/changes/).

## Events

The page follows changes through a stream of server-sent events at `GET /api/events`. See [Event stream](/docs/serve/events/).

## Terminals

Each terminal the server runs has a center tab in the page. See [Terminals](/docs/serve/terminals/).

## Built-in browser

The server runs Chromium for its projects, shared by you and the agent. See [Built-in browser](/docs/serve/browser/).

## Linked processes

Another Caudra process, such as a TUI or `caudra node` on another machine, can link to the server. The web UI then shows that process's sessions, projects, files, and terminals as it shows its own. See [Nodes](/docs/serve/nodes/), [Link a TUI](/docs/serve/link-tui/), [Node configuration](/docs/serve/node-settings/), [Hub resources](/docs/serve/hub/), and [Hub library](/docs/serve/hub-library/).

## API

The web UI and the app use an HTTP API under `/api`, which other clients can call with a device token. See [Caudra Serve API](/docs/serve/api/) and [Node and hub API](/docs/serve/node-api/).

## Stopping

You can stop the server with a key, a signal, or an API call.

| Stop with | Linux and macOS | Windows |
|---|---|---|
| `Ctrl+C` | Yes | Yes |
| `q` in the server's terminal | Yes | No |
| `SIGTERM` | Yes | No |
| `SIGHUP`, which closing the terminal sends | Yes | Closing the console window stops it |
| `POST /api/shutdown` | Yes | Yes |

The server stops accepting connections and gives open requests up to one second to finish. It closes the chat and terminal sockets, closes the [terminals](/docs/serve/terminals/) that end with it, and stops sessions running inside the server. If the terminal is open, it prints `Caudra server stopped`.

[Session hosts](#session-hosts) run separately:

- With `q`, `Ctrl+C`, or `caudra serve uninstall`, Serve asks whether to keep session hosts running separately from the terminal question. It shows how many are busy. Press `Enter` to keep them. Answering `n` or stopping this way without a foreground prompt shuts down the hosts and cancels busy work.
- `SIGTERM`, `SIGHUP`, `POST /api/shutdown`, `--replace`, and a server crash leave hosts running. The next server in the same state directory reconnects to them.

A worktree that is still being created or removed holds up the stop:

- The server starts no new worktree changes. It waits up to 12 minutes for a change in progress and prints `Finishing a worktree change before the server stops` after one second.
- The `Ctrl+C` that stopped the server, or on Linux and macOS a closed terminal, does not reach the git that does the work or the hooks it runs.
- To stop without waiting, press `Ctrl+C` again or send another stop signal. The server kills that git and its hooks and leaves the worktree as they left it. A hook that detaches into a session or process group of its own keeps running.

### When a stop fails

If shutdown fails, the server reports the reason and exits with an error. A new server cannot start until that process exits.

- A worktree change, or a git it ran that outlived its time limit, is still running.
- After worktree changes finish, the server's other work takes more than 3 seconds to finish.
- A session fails to stop, or the sessions do not stop within the next 10 seconds.
- A session that closed for a removal is still stopping or failed to stop.

A server started with `--ephemeral` that could not stop its sessions leaves its temporary state behind, since they may still write to it.

- On Linux and macOS, a later `--ephemeral` run removes it once that server's process is gone. Only a run that keeps its temporary state in the same folder does this, and only when other users cannot rename what is in that folder.
- On a file system that takes no file locks, such as some network file systems, an `--ephemeral` run starts with a warning, and no later run removes what it leaves.
- Delete anything left elsewhere yourself.

### Keep running after the terminal closes

On Linux or macOS, start the server with `nohup caudra serve &` to keep it running after you close the terminal. It then ignores `SIGHUP`, and you stop it with `SIGTERM` or `POST /api/shutdown`. `nohup` writes the sign-in link to `nohup.out`, or run `caudra serve` again for a fresh one.

## Restarting

A restart stops the server as [Stopping](#stopping) describes, prints `Caudra server stopped, restarting`, and starts it again with the same arguments in the same terminal.

| Restart with | Where |
|---|---|
| `r` | The server's terminal, on Linux and macOS |
| `caudra serve restart` | Any terminal |
| `Restart server…` | In the web UI, under `Settings` > `Manage` or in the command palette. It asks first, then calls [`POST /api/restart`](/docs/serve/api/) |

- The restart runs the binary at the path `caudra serve` started from, or the first `caudra` on `PATH` when you started it by name. A binary that you rebuilt or updated there takes over.
- The new server reconnects to [terminals](/docs/serve/terminals/) and [session hosts](#session-hosts). Pages reconnect once it answers.
- `caudra serve restart` waits up to 60 seconds for the new server to answer, then prints its process ID and version. It exits with an error when no server runs, the server refuses, or no new server answers in time.
- A restart continues even if the terminal that ran `caudra serve restart` closes.
- `Ctrl+C`, `q`, `SIGTERM`, `SIGHUP`, and `POST /api/shutdown` never restart.
- A stop that ends with an error still restarts, after printing the error.
- On Linux and macOS the process ID stays the same. On Windows the old process starts the new one, waits for it, and exits with its exit code.

### Database migration on restart

Before Serve stops, the new binary checks the session database without writing to it. If no migration is needed, the restart leaves all session hosts running.

A migration needs exclusive access to the database:

- If a session host is busy or another process holds the database open, Serve refuses to restart. Finish the work or close the processes it lists, then retry.
- If idle hosts need to stop, confirm in `caudra serve restart` or choose `Stop hosts and migrate` in the web dialog. The `r` key prints the command to run. For scripts, use `caudra serve restart --migrate` or [`POST /api/restart?migrate=true`](/docs/serve/api/#server). Confirmation cannot override a busy host or another process's lock.

After confirmation, Caudra saves and stops the idle hosts, migrates the database, and reopens the same session IDs. If Serve is already down, `caudra serve sessions list` and `caudra serve sessions stop --idle` still work.

### Refused restarts

Before it stops, the server runs its binary with `--version`. When that fails or takes more than 5 seconds, the server refuses the restart and keeps serving. `r` prints why, the API answers `409 Conflict`, and `caudra serve restart` prints why and exits with an error.

On Linux, when the binary cannot start after the stop, the process starts the binary it ran from instead, so the server comes back on the old version.

## While the server runs

A running server counts as a running Caudra, like a TUI. `caudra config migrate` writes nothing and names the server's process ID, and other Caudra processes leave global config upgrades for later. Stop the server first when you need either. See [Config file versions](/docs/configuration/#config-file-versions).
