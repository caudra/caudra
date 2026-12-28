---
title: "Nodes"
description: "Link TUIs and caudra node processes on other machines to Caudra Serve, and manage them."
---

A node is a machine that shares sessions, projects, files, and terminals with a Caudra Serve hub. Pair the machine once to work with it in the hub's web UI.

```mermaid
flowchart LR
  B[Browser or phone] --> S
  subgraph hub[Server machine]
    S[caudra serve]
    LT[TUI] -->|socket, no pairing| S
  end
  subgraph other[Another machine]
    N[caudra node]
    RT[TUI] -->|socket| N
  end
  N -->|link, paired once| S
```

On the server's machine, the server itself serves the terminals, browser, workbench, and settings. On another machine, `caudra node` serves them, and each TUI links through it, as [Link a TUI](/docs/serve/link-tui/) describes. A TUI serves only its sessions.

- Processes that use the same state directory share one node identity and one node id, such as `node_38phrs88j1p40fz73ewyzqpehv`. Each process has a separate instance.
- The node id comes from the node's link key, so a new key means a new id. The server and the commands still accept the 43-character ids of earlier versions and read them as the new id.
- The API reaches the node under `/api/n/<id>/` and `/api/acp?node=<id>`.
- A process on this machine that uses the server's state directory links without pairing, and `Nodes` counts it on the server's own card.

## Pair a node

Pairing uses a one-time invitation from the running server. Each invitation expires in 5 minutes and pairs one node.

1. On the server's machine, run `caudra serve pair --node` or open `Nodes` and choose `Pair a node`.
2. Choose the interface the node can reach.
3. On the other machine, [run the `caudra link` command](#run-a-node) for that interface.

| Method | What you see |
| --- | --- |
| CLI | One command per interface in `caudra serve pair` order, with loopback last for local use. No QR code or prompt. Without a running server the command explains why it failed and exits with code 1. |
| Web UI | A fresh invitation each time you open the dialog. The interface list and remembered selection match `Pair a device`. The dialog shows the command, `Copy`, a QR code for the URL, and a countdown. |

- The secret follows `#` in the URL. The node never sends it to the server, but shell history can retain the command, as the CLI warns.
- When the invitation expires, the dialog hides the commands. Choose `New invitation` or rerun `caudra serve pair --node` for another node or an expired invitation.

## The Nodes page

In the web UI, open `Settings` > `Manage` > `Nodes`. The [server page](/docs/serve/web-ui/#server-pages) lists one card per machine, starting with the server, then every paired node.

Every card shows:

- the machine's label and link state
- how many sessions the machine has, offline ones included
- how each linked instance reaches the server, such as `Relay · QUIC` or `LAN · TCP`
- a mark when the machine's version differs from the server's
- a summary of provider account quotas, such as `2 accounts · lowest 12% left`
- `Needs attention` with the reason when a provider account's quota is low or spent, the server cannot read the machine's provider accounts, or its version differs

A paired node's card also says whether this server manages it:

| Label | Meaning |
| --- | --- |
| `Managed` | This server [manages](#manage-a-node) the node. |
| `Operational` | Another server manages the node. |
| `Not managed` | The node lets no server manage it. |

In `Manage` → `Nodes`, open a machine's `⋯` menu and choose `Icon and color…`. Pick either or both and select `Save`. This browser uses the same mark for that machine across pages. The mark stays the same when the connection changes. To restore the defaults, choose `Reset to automatic` and `Save`.

### The server's card

The server's card, marked `Hub`, shows the name every device sees for the server, which is its host name until you rename it. The card counts the Caudra processes on this machine that link to the server, such as TUIs, with their sessions, and its `Details…` lists them with their policies.

- `Rename` in the card's `⋯` menu changes the name for every device. `Use host name` restores the default.
- Once a machine is paired, the web UI and the app use that name where they mean the server's machine, such as project headings, the machine picker, and the chip on the server's chats.
- `Copy hub ID` copies the server's own id.

### A machine's page

Select a card's name, or `Details…` in its `⋯` menu, to open the machine's page at `/nodes/<id>/overview`. `Copy node ID` in a card's `⋯` menu copies the node's id. The picker beside the machine's name opens the same tab of another machine.

`Overview` shows the machine's id with a copy button, and each linked instance with:

- its process kind, PID, Caudra version, and session count
- its connection, with HTTP version and since when
- its own policy: roots, paused control, new-session permission, permission cap, and services

For a paired node, `Overview` also lists the node's `Grants`, with a checkbox for each [scope](#node-scopes). `Rename` in the card's menu or on `Overview` changes the label. `Remove…` removes the node and `Revoke…` revokes it, each after you confirm. A revoked node has none of these.

`Providers` beside `Overview` lists the machine's [providers](/docs/serve/node-settings/#node-providers), each with its accounts, as [`/providers`](/docs/accounts/#in-the-tui) does in the TUI.

- Opening the tab refreshes readings. Existing accounts stay visible while you wait.
- Each provider's card also changes how [Auto chooses](/docs/accounts/#in-the-web-ui) among its accounts, saved from a bar at the bottom of the page.

When the server links nothing, the page shows why, with the same reason the API gives.

## How a node links

A node connects to `GET /link` and authenticates with its keys, without a bearer token.

| Destination | Connection |
| --- | --- |
| Server port | WebSocket |
| Local server socket | HTTP upgrade to `caudra-link/1` for the same user ID |
| [Connect address](/docs/connect/#linked-nodes) | Also supports WebSocket over HTTP/3 |

- The server accepts up to 32 simultaneous links and 8 concurrent handshakes. Pairing survives a server restart. Only you can read the saved keys.
- The hub advertises its addresses to nodes. With [`caudra connect`](/docs/connect/), nodes can [fall back to a relay](/docs/connect/#address-fallback) outside the hub's network.
- The link protects recorded traffic against future quantum decryption. Peer authentication has no such protection against impersonation during a connection.

### Version mismatch

The hub and its nodes must run the same link version. Update the hub and its nodes together.

- For a different link version, the hub returns `version_mismatch` and lists the node with `"incompatible": true`. The web UI shows `Needs update` until a process on that node links.
- Versions predating the ML-KEM-768 exchange get no reply or `Needs update` label. The node retries, but pairing fails.
- A node that predates memory sync can still link without syncing memory.

### When the server cannot link

If the server cannot open its key or its list of paired nodes as it starts, it starts without linking and prints why and how to fix it. Until you fix that and restart the server, `GET /link` and every `/api/nodes` route answer `503 Service Unavailable` with the same reason, and `caudra serve pair --node` and `caudra serve nodes` print it.

### Requests the server sends a node

The server sends a request for a node over its link. Before it does, it drops the browser's `Authorization`, `Cookie`, and `Proxy-Authorization` headers and every header whose name starts with `caudra-`.

- The server tells the node who sent the request: the label of the signed-in browser, or `command line` for the secret.
- Each request and channel also names whom the server acts for: a signed-in browser, the command line, or a process on this machine. When it names nobody, the server acts for itself, and the node lets it only read the lists the server keeps and start an agent for mail.
- The node logs each request from the server at the `info` level with whom the server acts for, so you can check what the server did there.

### Socket tickets

A node's sockets open with a one-time ticket. A terminal's `ticket`, a worktree's `search/ticket` and `watch/ticket`, and a browser's `viewer/<kind>/ticket` under `/api/n/<node>/` each return one.

- The ticket works once, within 60 seconds, for the browser or command line that asked for it.
- The ticket opens only the `connect` socket beside its route, with the same `instance` that the ticket request named, if any.
- A socket under `/api/n/<node>/` without a ticket or a bearer token gets `401 Unauthorized`.
- A socket that a browser opened to a node, with a ticket or its token, closes when that browser signs out or expires.
- The node mints the tickets in frame URLs under `/f/<node>/` itself. Once a browser signs out, the node ends the streams that browser opened, such as a playback or download, and its tickets for that browser stop working. A node that was offline when a browser signed out learns of it when it links again.

## List and remove nodes

Remove a node to allow later pairing, or revoke its key permanently if the machine is lost or compromised.

```mermaid
stateDiagram-v2
  state "Paired" as paired
  state "Removed" as removed
  state "Revoked" as revoked
  [*] --> paired : caudra link with an invitation
  paired --> removed : caudra serve nodes remove
  removed --> paired : new invitation, as a new node
  paired --> revoked : caudra serve nodes revoke
```

`caudra serve nodes list` prints each node's id, label, link state, session count, and [scopes](#node-scopes).

`caudra serve nodes revoke <id>` permanently blocks the node's key.

- The server closes every link and socket to the node. Even a new invitation cannot restore access with that key.
- When the server cannot save the revocation, it refuses the node until a save succeeds.
- The server never links a revoked node again, so its sessions stay read-only in the page.

`caudra serve nodes remove <id>` removes a node you want to pair again later.

- The server closes every link and socket of the node, takes back the provider accounts and models it lent the node, and forgets the node's name, scopes, and memory collections.
- The node's next link hears that the server removed it, and the node stops dialing.
- Removing a revoked node fails with `409 Conflict`, because a revocation is permanent.

Any signed-in browser can mint invitations and remove or revoke nodes through the API, as the secret can. The server logs each removal and revocation at the `info` level with whom it acted for, the node, the operation, and the status it answered.

When a node's link ends, its sessions stay in the sidebar as offline, since they may still run there. The server's own sessions keep running. The node's chat sockets close with a code that says why:

| Code | Reason |
| --- | --- |
| `4001` | The link ended. |
| `4003` | The server revoked the node. |
| `4006` | The link protocol version does not match. |
| `4007` | The server removed the node. |

## Node scopes

Node scopes set what the server may do on a paired node. Before the server forwards a request, a socket, or a channel to a node, it checks who asks and the scopes it grants that node.

| Scope | What the server may do on the node |
|---|---|
| `sessions` | List, open, start, and steer its sessions and projects, over HTTP, the chat socket, and a TUI's [attach](/docs/serve/link-tui/#attach-a-tui-to-a-session) |
| `workbench` | Read and change its files and Git state, and search them |
| `terminal` | Open its terminals and type into them |
| `browser` | View and drive its built-in browser |
| `mail` | Carry [mail](/docs/messaging/) between the node's sessions and this server |
| `mail:wake` | Start the node's [persistent agents](/docs/messaging/#persistent-agents) when mail waits for them |
| `mail:control` | Change the topic subscriptions, consumer groups, and broadcast setting of the node's live sessions from the [`Agents and topics` page](/docs/messaging/web/#change-memberships) |
| `memory` | Sync the [shared memory collections](/docs/memory/global/#sync-through-a-hub-experimental) the server shares with the node, which is experimental |

Pairing grants every scope but `mail:control`, or the scopes the invitation names when [`POST /api/nodes/invitations`](/docs/serve/api/) minted it with `scopes`. The server's own sessions and the processes that share its state directory always have every scope.

A node paired by an earlier version keeps its scopes after an upgrade:

- A node paired before the `mail` scopes existed gains `mail` and `mail:wake`, which it used without a scope then.
- A node paired before `memory` existed gains `memory` only if it held all the default scopes of that version. A narrower grant stays narrow.
- No upgrade grants `mail:control`.

### Change a node's scopes

A scope change applies to the next request, socket, or channel.

| Command or control | Effect |
| --- | --- |
| `caudra serve nodes grant <id> <scope>...` | Replace all grants with the named scopes. For example, `caudra serve nodes grant <id> sessions workbench mail` excludes terminals, the browser, and agent wakes. |
| `caudra serve nodes grant <id> --none` | Remove every scope without unpairing. |
| `Grants` in `Details…` | Change one scope at a time. |

- A change that only adds scopes leaves open sockets and channels alone.
- A change that takes any scope away closes the node's links, and every socket and channel open through them, such as a terminal or a chat. The node then links again under the new scopes, as after a lost connection.
- The node's [link limits](#link-limits) still apply, so a scope never opens a service they leave out or a directory outside their roots.

### Refused requests

A request that needs a scope the node lacks gets `403 Forbidden` with `{"kind": "not_granted", "scope": "terminal", "error": "This hub does not grant the node the terminal scope"}`.

- Without `mail`, the server refuses the node's mail channel.
- Without `memory`, the server refuses the node's memory channel.
- Without `mail:wake`, mail for the node's persistent agents stays queued and the agents do not wake.
- Without `mail:control`, both the server and the node refuse to change the memberships of the node's sessions, which `mail` and `mail:wake` never allow.

Each kind of caller may ask for a fixed set of things. Anything else gets `403 Forbidden` with `kind: "not_permitted"`.

| Caller | May |
| --- | --- |
| A browser or the command line | Reach a node's routes and chat sockets |
| A process on this machine | Attach to a node's sessions and open its own mail channel |
| A paired node | Open only its own mail and memory channels |
| The server's own work | Only read the lists it keeps and wake agents |

## Run a node

On the machine you want to link, run the `caudra link` command that `caudra serve pair --node` printed:

```bash
caudra link 'https://hub.example/#v=1&id=<id>&secret=<secret>&hub=<key>' --label box
```

`caudra link <url>` pairs this machine with the hub. It then serves the paired hubs as `caudra node` does, with the current directory as the root.

| Option | Effect |
| --- | --- |
| `--label` | Names the hub. Without it, the hub's host and port name it. |
| `--pair-only` | Exits once paired, so you can start `caudra node` with options of its own later. |
| `--no-manage` | The new hub may not [manage](#manage-a-node) this machine. |

```bash
caudra link 'https://hub.example/#v=1&id=<id>&secret=<secret>&hub=<key>' --pair-only
caudra node --root ~/projects
```

- When the hub refuses an invitation because it expired or another node used it, `caudra link` says so and exits with code 1.
- On a machine already paired with that hub, `caudra link` says that the machine needs no invitation and serves the hub all the same.

### caudra node options

`caudra node` links to every paired hub that has not revoked it. It runs until you stop it.

| Option | Effect |
| --- | --- |
| `--hub` | Links only to each hub a `--hub` names, by id or label. |
| `--name` | The name hubs list this machine under. The machine's host name is the default. A hub takes the name on the node's first link, and a `Rename` on the hub wins over it. |
| `--root` | Replaces the machine's own roots for this process. |
| `--invitation-file <file>` | Pairs and serves in one command, as [Pair from a file](#pair-from-a-file) describes. |

In a terminal, `caudra node` prints `Caudra node ready` with its version, the name it gives hubs, each hub with how its link stands, and the directories the hubs may reach. Each hub's state changes in place as its link opens, drops, or pauses. Once something else prints below the block, each change prints as a line of its own:

```text
Caudra node ready · 0.3.0
  Name     studio
  Hubs     box                                linked over LAN
           the Caudra server of this machine  dialing…
  Reaches  /home/me/projects

  r restart · p pause or resume links · o open on hub · s link status · q quit
```

On Linux and macOS, the node reads these keys from its terminal:

| Key | Action |
|---|---|
| `r` | Restart the node from its binary, which may be a newer build, as [Restart a node](#restart-a-node) describes |
| `p` | Pause every link, or resume them |
| `o` | Open this node's page on its hub in your browser, or print the address when this machine has no desktop. `o` picks the hub that manages the node, else the first linked hub |
| `s` | Print how each hub's link stands, then each paired hub's trust and management, as `caudra link status` does |
| `q` | Stop the node, as `Ctrl+C` does |

Output to a pipe or a file gets plain lines, without the version, name, or states, and then a `Linked to` line each time a link opens:

```text
Caudra node ready
  Hubs     box
           the Caudra server of this machine
  Reaches  /home/me/projects
Linked to hub box
```

### What a node serves its hubs

The node serves each hub its sessions, projects, files, search, terminals, and browser, within its [link limits](#link-limits).

- A hub starts sessions, adds projects, opens terminals, and opens `file:` URLs only under the node's roots. When no roots are set, the directory `caudra node` starts in is the root.
- A hub also reaches the worktrees that git keeps in the node's [`worktrees.directory`](/docs/configuration/#worktrees), for repositories inside the roots. A worktree anywhere else stays out of reach.
- Neither `..` nor a symlink can lead outside the roots.
- DevTools does not open for a hub, because DevTools can read any file.
- A session that a hub starts or changes runs in at most the limits' `max_permission_mode`, which is `auto` by default. A hub that asks for more gets an error with the reason, and `caudra serve --yolo` on the hub never raises it.
- With `allow_new_sessions` off, a hub reaches only the sessions the node already runs.
- A service that the limits leave out answers `403` with `{"error": "This machine does not serve it to hubs: its link limits leave out terminal"}`, naming the service.

### Lost links and retries

A node automatically retries a lost link. Prompts and terminal input in transit when the link drops are lost.

| Hub response | Node behavior |
| --- | --- |
| HTTP error, such as `503` | Prints the error and retries. |
| Revocation or removal | Records the state and stops connecting to that hub. After removal, a new invitation can pair the node again. |
| No reply, including when the hub does not recognize the node's keys | Retries without unpairing. |

`caudra node` exits once all paired hubs have revoked or removed it. With `[link] auto_local` on (the default), the node also connects to a local `caudra serve` using the same state directory and waits if none is running.

### Pair from a file

`caudra node --invitation-file <file>` pairs and serves in one command. It reads the pairing URL from the file, which keeps the URL out of the process list that other users of the machine can read.

- When this machine already paired with that hub, and the hub has neither revoked nor removed it, the node skips pairing, so the same command works after a restart.
- Otherwise it pairs as `caudra link <url>` does and then serves.
- When pairing fails, it exits with code 1 and says so. An invitation that another node used or that expired fails this way, so ask the hub for a new one.

### Run a node without a terminal

`caudra node` runs without a terminal, such as under systemd or as a [login service](#start-a-node-at-login). It prints `Caudra node ready` once it starts, and stops on `SIGINT` or `SIGTERM`.

- Set `auto_local = false` under `[link]` unless this machine also runs `caudra serve`, or the node dials that server too and waits for one.
- Keep the state directory private, as [State directory permissions](#state-directory-permissions) describes.

### Manage paired hubs

Use `caudra link` on the node to inspect or change its paired hubs.

| Command | Effect |
| --- | --- |
| `caudra link list`, or `caudra link` alone | Prints a line for each paired hub with its id, label, URL, and whether it [manages](#manage-a-node) this machine, two spaces apart. |
| `caudra link status [<hub>]` | Prints the label, state, and management status of one hub or all hubs. |
| `caudra link remove <hub>` | Forgets a hub by id or label. A running node disconnects and stops retrying. The hub shows it offline. Pair again with a new invitation. |
| `caudra link whoami [--json]` | Prints this machine's node id, which `GET /api/nodes` on a hub lists as `id`. `--json` prints `{"node_id": "…"}`. A machine without a link key fails with code 1, and the command makes no key. |
| `caudra link reset-key [--yes]` | Makes a new link key, as [Reset the link key](#reset-the-link-key) describes. |

`caudra link status` shows one of these states for each hub:

| State | Meaning |
| --- | --- |
| `paired` | When the machine paired. |
| `pending` | Pairing has not finished. |
| `expired` | When the pairing expired. |
| `revoked` | When the hub revoked this machine. |
| `removed` | When the hub removed this machine. |

With no hub paired, each command prints how to pair one. A name that matches no hub fails with code 1, and so does a label that two hubs share.

### Reset the link key

`caudra link reset-key` makes a new link key for this machine and forgets every paired hub, because each knows only the old key. To link to a hub again, pair with a new invitation from it.

- The command lists the hubs it will forget and asks first, unless you add `--yes`.
- It saves a copy of `link/hubs.json` under `backups/link/` in the state directory before it forgets them.
- Each hub still trusts the old key. If the key may be compromised, revoke this machine on each hub.
- This machine's own `caudra serve` uses the same key, so the nodes paired with it need a new invitation too. The command names the old key's node id to pass to `caudra link remove` on each.
- It fails with code 1 while `caudra serve`, `caudra node`, or a TUI that links uses the key. Stop them first.

### State directory permissions

`caudra link` and `caudra node` refuse to connect if your group or others can write to the state directory or a parent directory. They exit with code 1 and tell you which directory needs `chmod 700`. Ubuntu's default umask of `002` can leave `~/.local/state` group-writable.

Caudra versions that predate [management](#manage-a-node) cannot read `link/hubs.json` with management settings.

### Restart a node

On Linux and macOS, `r` in the node's terminal or `caudra node restart` in any shell of the same user restarts the node of this state directory in place, as [Restarting](/docs/serve/#restarting) describes for the server. The node prints `Caudra node stopped, restarting` and starts again with the same arguments.

- `caudra node restart` waits up to 60 seconds for the node to come back, then prints `Caudra node restarted: PID <pid> on Caudra <version>`.
- It exits with code 1 when no node runs, and when the node refuses because its binary does not run, printing why.

### Start a node at login

`caudra node install` replaces a running node and installs a service that runs `caudra node` as your user at login, in the directory you ran the command in. Put `--root`, `--hub`, or `--name` after `install` to keep them in the service.

| Platform | Service |
| --- | --- |
| Linux | `~/.config/systemd/user/caudra-node.service`. To keep the node running after logout, run `loginctl enable-linger "$USER"`. |
| macOS | launchd loads `~/Library/LaunchAgents/ai.caudra.node.plist`. |
| Windows | Service installation is unavailable. |

- Both services restart after a failure.
- A node with no hub to link to exits, so pair this machine with a hub first.
- The installer prints how to check the service, such as `systemctl --user status caudra-node.service` on Linux.
- Run `caudra node uninstall` to stop and remove the service.

## Manage a node

One paired hub may manage a node. It can list the node's provider accounts, refresh quota readings in the `Provider accounts` dialog, and change how `Auto` chooses an account. Other paired hubs have no access to the node's provider accounts. Their [scopes](#node-scopes) still govern access to sessions, files, and terminals.

The managing hub can also:

- add [MCP servers](/docs/serve/node-settings/#node-mcp-servers) to the node or [lend it its own](/docs/serve/hub/#hub-mcp-servers). A stdio server's command runs on the node as your user.
- edit the node's [providers](/docs/serve/node-settings/#node-providers) and [variables and secrets](/docs/serve/node-settings/#node-env-and-secrets), and [lend it entries](/docs/serve/hub/#hub-env-and-secrets)
- edit the node's [skills and prompts](/docs/serve/node-settings/#node-skills-and-prompts), and [give it the hub's](/docs/serve/hub-library/)
- set the node's [link limits](#link-limits)

### Choose the managing hub

`caudra link <url>` makes the new hub the node's managing hub when no other hub manages it. With `--no-manage`, the new hub may not manage the node. To hand management to another paired hub, or to stop every hub from managing this machine, run one of these on the node:

```bash
caudra link manage <hub>
caudra link manage --none
```

- `caudra link manage <hub>` names the hub by id or label, and the hub that managed the node before stops managing it.
- A running node notifies every hub without a restart.
- The hub's `GET /api/nodes` lists `managed` and `no_manage` for each node. `no_manage` is `true` when the node was paired with `--no-manage` or ran `caudra link manage --none`.
- The server's own machine is always managed.

### Management routes

A node serves its management routes under `/api/n/<node>/manage/`. Only a signed-in browser and the command line reach them, and only on a node that names this server its managing hub. A frame ticket or capability never opens them, and neither does the server's own work or another node.

- Management is not a service of the [link limits](#link-limits), so paused remote control and the services limit leave it open.
- The node's `caudra node` answers, never a TUI.
- A write that changes a node's settings, models, providers, link limits, or hub provider accounts takes the `ETag` its read gave in `If-Match`.
- The server logs each management request at the `info` level with the browser or command line that asked, the node, the operation, and the status it answered. The log never holds a value the request carries.

| Answer | When |
| --- | --- |
| `403 Forbidden`, `kind: "not_managing"` | The node does not name this server its managing hub, even when the hub believes it still manages a node that has since handed management away. The error is `This node does not let the hub manage it. On the node, caudra link manage hands it management`. |
| `403 Forbidden`, `kind: "policy_denied"` | Only TUIs of the node are linked, or `instance` names a TUI. |
| `503 Service Unavailable`, `kind: "management_unconfirmed"` | The node cannot read which hub manages it. Try again. |
| `503 Service Unavailable` | The node is offline, as for other node routes. |
| `428`, `kind: "revision_required"` | The write has no `If-Match`. |
| `412`, `kind: "stale_revision"` | The `If-Match` is stale, weak, or written differently. |

## Link limits

Link limits set what every hub may use on a machine. Each `caudra node` and linked TUI of the machine holds its hubs to them, and each [scope](#node-scopes) applies inside them.

| Limit | What it sets | Default |
|---|---|---|
| `roots` | Directories where hubs start sessions and reach files, terminals, and `file:` URLs | The directory each process starts in |
| `allow_new_sessions` | Whether hubs start sessions, or reach only the ones running | On for `caudra node`, off for the TUI |
| `max_permission_mode` | The highest mode a session that a hub starts or changes runs in: `ask`, `auto`, or `yolo` | `auto` |
| `services` | What hubs reach besides sessions: `workbench`, `terminal`, `browser`, `mail`, `memory` | All five |

### Whose limits hold

Link limits come from `link-limits.json` in the state directory, not `caudra.toml`.

| Source | When it applies |
| --- | --- |
| [Managing hub](#manage-a-node) | While the hub manages the machine and has saved limits for its current term. A transfer, pairing expiry, or removal ends that term. Pairing again does not restore old limits. |
| Machine | When no current managing hub has saved limits. |
| `caudra node --root` | Overrides only the machine's own roots for this process. It cannot override the managing hub's roots. |

- Roots follow symlinks when saved. A root that no longer resolves to the same directory grants no access, even if a symlink replaces it.
- When `link-limits.json` does not read, hubs reach no session, directory, or service on the machine until it does. Management stays open, so the managing hub can set the limits again.

Caudra 0.3 moved these keys out of `[link]` in `caudra.toml`. When Caudra upgrades `caudra.toml` on disk, it first copies them into the machine's own set, with `{env:}` references expanded, and then comments them out of the file.

- When a value does not read, as the old version would have refused it, or the copy cannot be saved, the upgrade stops and `caudra.toml` stays as it was.
- Until the upgrade rewrites the file, for example while other Caudra processes run, the machine's own set does not hold them.

### Set limits on the command line

On a machine no hub manages, such as one paired with `--no-manage`, change its own limits on the command line:

```bash
caudra link limits
caudra link limits --root ~/work --root ~/scratch --service workbench --service terminal
caudra link limits --max-permission-mode ask --allow-new-sessions false
caudra link limits --no-services
caudra link limits --reset
```

- Without options, the command prints the limits in force and whose they are.
- Each option replaces that limit and keeps the others.
- `--no-services` lets hubs reach sessions only.
- `--reset` clears them all first, so every limit you leave out takes its default.
- While a hub manages the machine, the command refuses and names the hub. A hand-over to a hub waits until a change in progress is saved.

### Set limits in the web UI

The managing hub edits the limits on the machine's `Overview`, under `Link limits`. `Save limits` sends every change in one write.

- When the limits changed since the page read them, the node saves nothing and the page offers `Reload`.
- A node that another hub manages, or that keeps its own limits, shows them read-only with the reason. So does the server's own machine while another hub manages it.
- When the node saved the limits but could not read them back, the page says so.
- Running processes apply changes without restarting, even on a node with paused control.
- Terminal and browser sockets that the new limits leave out close, as after a [policy change](#nodes-in-the-web-ui).
- A process that links only for messaging, such as `caudra --print`, closes its link while the limits leave out `mail`, and links again once they serve it.

### Limits API

`GET /api/n/<node>/manage/limits` answers with an `ETag` that holds `revision`:

```json
{
  "revision": "3",
  "source": "managed",
  "locked_by": null,
  "effective": {"roots": ["/home/me/work"], "allow_new_sessions": null, "max_permission_mode": "ask", "services": null},
  "own": {"roots": null, "allow_new_sessions": null, "max_permission_mode": null, "services": null},
  "managed": {"roots": ["/home/me/work"], "allow_new_sessions": null, "max_permission_mode": "ask", "services": null},
  "managed_elsewhere": false
}
```

| Field | Meaning |
| --- | --- |
| `source` | `own` or `managed` |
| `effective` | The set in force |
| `locked_by` | Always `null`, as for a setting, until policies can lock the limits |
| `managed_elsewhere` | `true` while a hub other than the one asking manages the machine |

A `null` key takes the default.

To update the limits:

1. Send `PATCH` with the whole set as `{"limits": {...}}`. Use the exact quoted `ETag` from the read as `If-Match`.
2. Check `applied` in the response. `false` means the node saved the limits but cannot read them back. Hubs have no access until it can.

A remote write updates the managing hub's set. A local write updates the server machine's own set. The hub's audit log names changed keys, including cleared keys.

| Answer | When |
| --- | --- |
| `409`, `kind: "managed_elsewhere"` | On the server's own machine, while another hub manages it |
| `428` | The write has no `If-Match`. |
| `412` | Another change came first, or the `ETag` is weak or written differently. |
| `422` | A root is relative or does not exist on the node. The node saves each root as it resolves. |
| `503`, `kind: "config_lock_unavailable"` | The node cannot lock `link-limits.json` and saved nothing. Try again. |

## Nodes in the web UI

A session on a linked node shows the node's label in its sidebar row and its tab's tooltip. The label also appears at the end of the status line below the prompt, or in the `Session menu` on a phone. The `Files` and `Changes` panels and browser tabs name the node too.

- A session whose process went offline reads `Offline` in the sidebar.
- After a `4001` close, the page reconnects automatically.
- After a `4003` or `4006` close, the page stops and says why. `Connect again`, or opening one of the node's sessions, tries once more.

### Projects by machine

Once a node is paired, the list of projects groups them by machine: `This machine` first, then each node under its label, with each repository's worktrees under its project. The page lists a node's projects while the node is linked, and lists them again when it links.

- The button beside a node's label opens the folder browser on that node, which lists only folders inside the node's roots. The node refuses any other path, and the browser says why.
- While a node is offline or has paused control, its label says so, and its projects stay listed with their buttons greyed out.
- A revoked node leaves the list.

### New sessions on a node

In `New session`, `Choose a place` groups projects and shared roots by machine. Check the machine name when two paths match. The node picks which of its processes starts the session.

- `Browse folders…` opens the folder picker on that machine.
- `New worktree` works on a node with roots too: the new worktree goes in the node's `worktrees.directory`, and hubs reach it while its repository lies inside the roots.
- If `New worktree` fails for a checkout that still exists, check that the node runs a version of Caudra that supports [starting in a new worktree](/docs/serve/chat/).
- If all of a machine's processes have paused control or refuse new sessions, the picker says why you cannot start there.
- A TUI can create a native tab only in its current directory. It refuses another directory rather than starting a headless session.
- A new TUI tab uses the process's current model, and selecting that model explicitly works too. A different model is refused before the tab opens, with `kind: "tui_model"` and the current model in the error data. Open the tab first, then switch models.
- Per-tab model selection at creation and independent tab directories are not available yet.
- A fork opens a native tab and keeps its draft. Closing a linked view leaves the TUI session running.

### Policy changes

A TUI's `/cd` changes the roots its hubs reach, and the policy revision reaches the node list and session status without a reconnect. A request a hub sent under the old policy is refused when it no longer fits.

- A policy change applies to HTTP requests from their next check onward.
- Terminal and browser sockets close with a policy-change reason on pause, service removal, or removal of their directory from the shared roots. Widening roots or changing an unrelated policy keeps them open.

### Paused remote control

Pausing remote control prevents remote changes while keeping native controls available.

| Request | Response |
| --- | --- |
| Prompts, steering, cancellation, queue edits, settings changes, forks, new sessions, or native control requests | An error with `kind: "paused"` |
| Approval or question answer | `_caudra/request/refused`. The card stays pending. |

- Initialization, lists, read-only requests, and load or resume replay of an open session remain available.
- The native TUI can still act, and already queued work remains queued.

### A link cap of ask

With a link cap of `ask`, an ACP permission answer that would save a project or global rule gets `_caudra/request/refused` with `kind: "policy_denied"`. The card shows the reason and stays pending with its answer controls enabled. Choose `Once`, `Conversation`, or `Deny` instead.

- Saving a rule requires a cap of `auto` or `yolo`.
- Local stdio ACP is unchanged.

### Sessions a node cannot run

A session on a node that is offline, has paused control, or that the server revoked says so above its chat. Its machine chip below the prompt, or the `Session menu` on a phone, shows the same state. Sending, approvals, forking, and the session's menu actions stay greyed out until the node can take them again, and the prompt box keeps your draft.

While the hub uses spaces, limits or pauses, it opens no sessions on a node that [does not apply them](/docs/spaces/#spaces-on-linked-machines), and open chats there end. Agents on the hub cannot use that node's computers either. You can still open its files, terminals and computers.

### Terminals on a node

The [center tabs](/docs/serve/web-ui/#center-tabs) also hold the terminals of every linked node that serves `terminal`, each tab marked with the node's label.

- `New terminal` opens a terminal on the machine of the picked project, or of the open session when no project is picked. When that node is not linked, or leaves `terminal` out of its link limits, the button is greyed out and says why.
- `New terminal in…` names each checkout's machine, and greys out a checkout on such a node with the reason.
- Revoking a node removes its terminal tabs.
