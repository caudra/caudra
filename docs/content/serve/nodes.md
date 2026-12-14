---
title: "Nodes (experimental)"
description: "Link TUIs and caudra node processes on other machines to Caudra Serve, and manage them."
---

Another Caudra process can link to the server, which then shows that process's sessions, projects, files, and terminals in the web UI as it shows its own. A TUI serves only its sessions. On the server's machine the server itself serves the terminals, browser, workbench, and settings, and on another machine `caudra node` does. Processes using the same state directory share one node identity and one node id, such as `node_38phrs88j1p40fz73ewyzqpehv`. Caudra makes the id from the node's link key, so a new key means a new id. The server and the commands still accept the 43-character ids of earlier versions and read them as the new id. Each process has a separate instance. The API reaches the node under `/api/n/<id>/` and `/api/acp?node=<id>`. A machine pairs once. A process on this machine that uses the server's state directory links without pairing, and **Nodes** counts it on the server's own card.

## Pair a node

To pair a process, run this on the server's machine:

```bash
caudra serve pair --node
```

It asks the running server for an invitation and prints a `caudra link` command for each interface that `caudra serve pair` lists, in the same order, with loopback last for a process on the server's machine. It prints no QR code and asks nothing. Run one of the commands where the other process runs. The invitation pairs one node, once, within 5 minutes. Its secret is the part of the URL after `#`, which the node does not send to the server. Your shell's history may keep the command, as the line under the commands warns. Run `caudra serve pair --node` again for the next node. When no server runs, it says so and exits with code 1.

**Nodes** in the **Settings** menu of the web UI's sidebar opens a [server page](/docs/serve/web-ui/#server-pages) that lists the server first, then every paired node. The server's card, marked **Hub**, shows the name every device sees for it, which is its host name until you rename it. It also counts the Caudra processes on this machine that link to the server, such as TUIs, with their sessions, and its **Details…** lists them with their policies. **Rename** in its **⋯** menu changes the name for every device, and **Use host name** goes back. The server keeps the name in `serve/hub.json` in the state directory. Once a machine is paired, the web UI and the app use that name where they mean the server's machine, such as project headings, the machine picker, and the chip on the server's chats. Each machine has one card with its label, its link state, how many sessions it has, offline ones included, and how each linked instance reaches the server, such as `Relay · QUIC` or `LAN · TCP`. A version that differs from the server's is marked. A paired node's card says whether this server manages it: **Managed**, **Operational** when another server does, or **Not managed** when the node lets no server manage it. Each card sums up that machine's own quotas, such as `2 accounts · lowest 12% left`, and **Needs attention** says why when an account's quota is low or spent, the server cannot read its accounts, or its version differs.

Select a card's name, or **Details…** in its **⋯** menu, to open the machine's page at `/nodes/<id>/overview`. **Copy node ID** in a card's **⋯** menu copies the node's id, and **Copy hub ID** on the server's card copies the server's own. **Overview** shows the machine's id with a copy button, and each linked instance with its process kind, PID, Caudra version, session count, its connection with HTTP version and since when, and its own policy: roots, paused control, new-session permission, permission cap, and services. For a paired node, it also lists the node's **Grants**, with a checkbox for each [scope](#node-scopes). **Rename** in the card's menu or on **Overview** changes the label. **Remove…** removes the node and **Revoke…** revokes it, each after you confirm. A revoked node has none of these. **Providers** beside **Overview** lists the machine's [providers](/docs/serve/node-settings/#node-providers), each with its accounts, as [`/providers`](/docs/accounts/#in-the-tui) does in the TUI. Each time the tab opens, it asks the machine for new readings. Until they arrive, it reads the list again every second and keeps showing the accounts it listed. Each provider's card also changes how [Auto chooses](/docs/accounts/#in-the-web-ui) among its accounts, saved from a bar at the bottom of the page. The picker beside the machine's name opens the same tab of another machine. When the server links nothing, the page shows why, with the same reason the API gives.

**Pair a node** at the top of the page opens a dialog that mints a new invitation each time. It lists the interfaces as **Pair a device** does, and remembers the same choice. For the chosen interface, it shows the `caudra link` command with a **Copy** button and a QR code of the invitation's URL. A countdown shows how long the invitation has left. Once it expires, the commands go away and **New invitation** mints another.

## How a node links

A node dials `GET /link`, as a WebSocket on the server's port, or on the server's socket as an HTTP upgrade to `caudra-link/1`. To a connect address, it may open the WebSocket over HTTP/3 instead, with an extended `CONNECT` to `/link`, as [Linked nodes](/docs/connect/#linked-nodes) describes. The route takes no bearer token. The Noise handshake that follows proves the node's keys, and a link over the socket also needs your user ID. Each handshake adds an ML-KEM-768 key exchange to its X25519 one, so a link someone records today stays private even once quantum computers can break X25519. The keys that prove who each side is remain X25519 and Ed25519. An attacker with such a computer could pose as a peer during a handshake, but could not read links recorded before. The server keeps each paired node's public keys in `serve/nodes.json` in the state directory, which only you can read, so a node stays paired when the server restarts. The server's own key is in `link/node-key.json`. At most 32 links are open at once, and at most 8 handshakes run at a time.

The Hello that follows carries the instance's PID, its required policy snapshot, and whether the node lets this hub [manage](#manage-a-node) it. The hub registers the instance and its policy together, before exposing it as online or routing requests to it. Later policy messages update that snapshot. Both peers must use link wire version 12, and a peer of another version is refused with `version_mismatch`. The preamble and handshake carry their own version, 9, which does not change when the wire version rises, so such a node still proves its keys first. The hub then lists it with `"incompatible": true` until a process of the node links, and the web UI shows it as **Needs update**. A peer of another handshake version, such as a Caudra from before the ML-KEM-768 exchange, gets no reply and never shows as **Needs update**. A node retries such a hub as it would a lost link, and pairing with it fails, so update the hub and its nodes together. Memory sync is a separate feature of the Hello with its own version, so a node that predates it still links and syncs no memory.

The hub tells each node every address it answers at. With [`caudra connect`](/docs/connect/) on, the list includes an address through a relay, which a node falls back to away from the hub's network. See [Address fallback](/docs/connect/#address-fallback).

If the server cannot open its key or its list of paired nodes as it starts, it starts without linking and prints why and how to fix it. Until you fix that and restart it, `GET /link` and every `/api/nodes` route answer `503 Service Unavailable` with the same reason, and `caudra serve pair --node` and `caudra serve nodes` print it.

The server sends a request for a node over its link. It first drops the browser's `Authorization`, `Cookie`, and `Proxy-Authorization` headers and every header whose name starts with `caudra-`. It then tells the node who sent the request: the label of the signed-in browser, or `command line` for the secret. Each request and channel also names whom the server acts for: a signed-in browser, the command line, or a process on this machine. When it names nobody, the server acts for itself, and the node lets it only read the lists the server keeps and start an agent for mail. The node logs each request from the server at the `info` level with whom the server acts for, so you can check what the server did there.

The server mints the tickets of a node's sockets itself. A terminal's `ticket`, a worktree's `search/ticket` and `watch/ticket`, and a browser's `viewer/<kind>/ticket` under `/api/n/<node>/` each return one. The ticket works once, within 60 seconds, for the browser or command line that asked for it. It opens only the `connect` socket beside its route, with the same `instance` that the ticket request named, if any. The server spends it as the socket opens and tells the node whom it serves. A socket under `/api/n/<node>/` without a ticket or a bearer token gets `401 Unauthorized`. A socket that a browser opened to a node, with a ticket or its token, closes when that browser signs out or expires.

The node mints the tickets in frame URLs under `/f/<node>/` itself. The server tells each linked node which browsers are signed in, when the link opens and each time that list changes. Once a browser leaves the list, the node ends the streams it opened, such as a playback or download, and its tickets for that browser stop working. A node that was offline when a browser signed out learns of it when it links again.

## List and remove nodes

`caudra serve nodes list` prints each node's id, its label, whether it is linked, how many sessions it has, and the [scopes](#node-scopes) the server grants it. `caudra serve nodes revoke <id>` revokes one. The server saves the revocation before it answers, closes every link and socket of that node, and refuses its key from then on, a new invitation included. When it cannot save the revocation, it refuses the node until a save succeeds. Revoke a lost or compromised machine.

`caudra serve nodes remove <id>` removes a node you want to pair again later. The server closes every link and socket of the node, takes back the provider accounts and models it lent the node, and forgets the node's name, scopes, and memory collections. The node's next link hears that the server removed it, and the node stops dialing. A new invitation pairs it again as a new node. Removing a revoked node fails with `409 Conflict`, since a revocation is permanent. Any signed-in browser can mint invitations and remove or revoke nodes through the API, as the secret can. The server logs each removal and revocation at the `info` level with whom it acted for, the node, the operation, and the status it answered.

When a node's link ends, its sessions stay in the sidebar as offline, since they may still run there, and its chat sockets close with code `4001`. Revoking a node closes them with `4003`, removing it closes them with `4007`, and a link protocol version that does not match closes them with `4006`. The server's own sessions keep running.

## Node scopes

Before the server forwards a request, a socket, or a channel to a node, it checks who asks and the scopes it grants that node. Pairing grants every scope but `mail:control`, or the ones the invitation names when [`POST /api/nodes/invitations`](/docs/serve/api/) minted it with `scopes`. The server upgrades a `serve/nodes.json` that an earlier version wrote. A node listed in a version 1 file keeps its scopes and gains `mail` and `mail:wake`, which it used without a scope then. A node listed in a version 1 or 2 file gains `memory` only when it holds every other scope, so a node whose grants you narrowed stays narrowed. No upgrade grants `mail:control`. The server's own sessions and the processes that share its state directory always have all of them.

| Scope | What the server may do on the node |
|---|---|
| `sessions` | List, open, start, and steer its sessions and projects, over HTTP, the chat socket, and a TUI's [attach](/docs/serve/link-tui/#attach-a-tui-to-a-session) |
| `workbench` | Read and change its files and Git state, and search them |
| `terminal` | Open its terminals and type into them |
| `browser` | View and drive its built-in browser |
| `mail` | Carry [mail](/docs/messaging/) between the node's sessions and this server |
| `mail:wake` | Start the node's [persistent agents](/docs/messaging/#persistent-agents) when mail waits for them |
| `mail:control` | Change the topic subscriptions, consumer groups, and broadcast setting of the node's live sessions from the [Messaging page](/docs/messaging/web/#change-memberships) |
| `memory` | Sync the [shared memory collections](/docs/memory/global/#sync-through-a-hub-experimental) the server shares with the node, which is experimental |

`caudra serve nodes grant <id> <scope>...` grants the node exactly the scopes named, such as `caudra serve nodes grant <id> sessions workbench mail`, which leaves out terminals, the browser, and agent wakes. `caudra serve nodes grant <id> --none` takes every scope away, and the node stays paired. **Grants** in the node's **Details…** changes them one at a time. The server saves the change in `serve/nodes.json` and applies it to the next request, socket, or channel. A change that only adds scopes leaves open sockets and channels alone. A change that takes any scope away closes the node's links, and every socket and channel open through them, such as a terminal or a chat. The node then links again under the new scopes, as after a lost connection. The node's [link limits](#link-limits) still apply, so a scope never opens a service they leave out or a directory outside their roots.

A request that needs a scope the node lacks gets `403 Forbidden` with `{"kind": "not_granted", "scope": "terminal", "error": "This hub does not grant the node the terminal scope"}`. Without `mail`, the server refuses the node's mail channel. Without `memory`, it refuses the node's memory channel. Without `mail:wake`, mail for the node's persistent agents stays queued and the agents do not wake. Without `mail:control`, both the server and the node refuse to change the memberships of the node's sessions, which `mail` and `mail:wake` never allow.

Each kind of caller may ask for a fixed set of things. A browser and the command line reach a node's routes and chat sockets. A process on this machine attaches to a node's sessions and opens its own mail channel. A paired node opens only its own mail and memory channels. The server's own work only reads the lists it keeps and wakes agents. Anything else gets `403 Forbidden` with `kind: "not_permitted"`.

## Run a node

On the machine you want to link, run the `caudra link` command that `caudra serve pair --node` printed:

```bash
caudra link 'https://hub.example/#v=1&id=<id>&secret=<secret>&hub=<key>' --label box
```

`caudra link <url>` pairs this machine with the server, which is the node's hub, and keeps the hub's keys in `link/hubs.json` in the state directory. `--label` names the hub, and its host and port name it otherwise. It then serves the paired hubs as `caudra node` does, with the directory it runs in as the root. `--pair-only` exits once paired instead, so you can start `caudra node` with options of its own later:

```bash
caudra link 'https://hub.example/#v=1&id=<id>&secret=<secret>&hub=<key>' --pair-only
caudra node --root ~/projects
```

An invitation pairs one node, once. When the hub refuses one because it expired or another node used it, `caudra link` says so and exits with code 1. On a machine already paired with that hub, it says that the machine needs no invitation and serves the hub all the same.

`caudra node` links to every paired hub that has not revoked it, or to each hub a `--hub` names by id or label. `--name` gives the name a hub lists this machine under, and the machine's host name is the default. A hub takes the name on the node's first link, and a **Rename** on the hub wins over it. In a terminal, it prints `Caudra node ready` with its version, the name it gives hubs, each hub with how its link stands, and the directories the hubs may reach. Each hub's state changes in place as its link opens, drops, or pauses. Once something else prints below the block, each change prints as a line of its own. It runs until you stop it:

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
| `r` | Restart the node from its binary, which may be a newer build, as [Restarting](/docs/serve/#restarting) describes for the server |
| `p` | Pause every link, or resume them |
| `o` | Open this node's page on its hub in your browser, or print the address when this machine has no desktop |
| `s` | Print how each hub's link stands, then each paired hub's trust and management, as `caudra link status` does |
| `q` | Stop the node, as `Ctrl+C` does |

`o` picks the hub that manages the node, else the first linked hub. Output to a pipe or a file gets plain lines, without the version, name, or states, and then a `Linked to` line each time a link opens:

```text
Caudra node ready
  Hubs     box
           the Caudra server of this machine
  Reaches  /home/me/projects
Linked to hub box
```

The node serves each hub its sessions, projects, files, search, terminals, and browser. A hub starts sessions, adds projects, opens terminals, and opens `file:` URLs only under the node's roots. These are the roots of its [link limits](#link-limits). Each `--root` replaces the machine's own roots for that process, and when no roots are set, the directory `caudra node` starts in is the root. The node resolves each path, symlinks included, before it checks it, so neither `..` nor a symlink leads out. DevTools does not open for a hub, since it can read any file. A session that a hub starts or changes runs in at most the limits' `max_permission_mode`, which is `auto` by default. A hub that asks for more gets an error with the reason, and `caudra serve --yolo` on the hub never raises it. With `allow_new_sessions` off, a hub reaches only the sessions the node already runs. A service that the limits leave out answers `403` with `{"error": "This machine does not serve it to hubs: its link limits leave out terminal"}`, naming the service.

When a link drops, the node dials again. It waits up to half a second before the first try, and up to twice as long after each try that fails, at most 30 seconds. Each wait falls at random in the upper half of that limit, so that many nodes do not dial at once. The link sends nothing again, so a prompt or terminal input in flight when it dropped is lost. A hub that answers with an HTTP error, such as `503` while it cannot link, gets the same retries, and the node prints what the hub said. A hub that revoked or removed the node finishes the handshake, which proves the node's keys, and then tells the node. The node notes that hub as revoked or removed and stops dialing it. A new invitation from a hub that removed the node pairs them again. A hub that does not know the node's keys drops the handshake without a reply, so nobody can learn which nodes it knows. A dropped handshake gets the same retries as a lost link, so a network fault never unpairs a node. `caudra node` exits once every hub it paired with has revoked it or was removed. With `[link] auto_local`, which is on by default, it also links to a `caudra serve` of its own state on this machine through that server's socket, and waits for one while none runs.

```bash
caudra link list
caudra link status [<hub>]
caudra link remove <hub>
caudra link reset-key [--yes]
```

`caudra node --invitation-file <file>` pairs and serves in one command. It reads the pairing URL from the file, which keeps the URL out of the process list that other users of the machine can read. When this machine already paired with that hub, and the hub has neither revoked nor removed it, the node skips pairing, so the same command works after a restart. Otherwise it pairs as `caudra link <url>` does and then serves. When pairing fails, it exits with code 1 and says so. An invitation that another node used or that expired fails this way, so ask the hub for a new one.

`caudra node` runs without a terminal, such as under systemd or as a [login service](#start-a-node-at-login). Set `auto_local = false` under `[link]` unless this machine also runs `caudra serve`, or the node dials that server too and waits for one. Keep the state directory private, as described below. The node prints `Caudra node ready` once it starts, and stops on `SIGINT` or `SIGTERM`.

`caudra link whoami` prints this machine's node id, which `GET /api/nodes` on a hub lists as `id`. `--json` prints `{"node_id": "…"}`. A machine without a link key fails with code 1, and the command makes no key.

`caudra link list`, or `caudra link` alone, prints a line for each paired hub with its id, label, URL, and whether it [manages](#manage-a-node) this machine, two spaces apart. `caudra link status` prints each hub's label, its state, and whether it manages this machine. The state is `paired` and when it paired, `pending`, `expired` and when, `revoked` and when the hub revoked this machine, or `removed` and when the hub removed it. `caudra link remove <hub>` forgets a hub, named by id or label. A running `caudra node` closes its link to that hub within a second and never dials it again, and the hub shows the node offline. A new invitation pairs the two again. With no hub paired, each command prints how to pair one. A name that matches no hub fails with code 1, and so does a label that two hubs share.

`caudra link reset-key` makes a new link key for this machine and forgets every paired hub, since each knows only the old key. To link to one again, pair with a new invitation from it. Each hub still trusts the old key, so if it may be compromised, revoke this machine on each hub. It lists the hubs it will forget and asks first, unless you add `--yes`. It saves a copy of `link/hubs.json` under `backups/link/` in the state directory before it forgets them. This machine's own `caudra serve` uses the same key, so the nodes paired with it need a new invitation too, and the command names the old key's node id to pass to `caudra link remove` on each. It fails with code 1 while `caudra serve`, `caudra node`, or a TUI that links uses the key. Stop them first.

`caudra link` and `caudra node` open this machine's key and `link/hubs.json` before they do anything else. When the state directory or one of its parents is writable by your group or by others, as Ubuntu's default umask of `002` leaves `~/.local/state`, they exit with code 1 before anything dials and print which directory to `chmod 700`. `link/hubs.json` records which hub manages the node, and a Caudra built before [management](#manage-a-node) refuses to read the file.

### Restart a node

On Linux and macOS, `r` in the node's terminal or `caudra node restart` in any shell of the same user restarts the node of this state directory in place, as [Restarting](/docs/serve/#restarting) describes for the server. The node prints `Caudra node stopped, restarting` and starts again with the same arguments. `caudra node restart` waits up to 60 seconds for the node to come back, then prints `Caudra node restarted: PID <pid> on Caudra <version>`. It exits with code 1 when no node runs, and when the node refuses because its binary does not run, printing why.

### Start a node at login

`caudra node install` replaces a running node and installs a service that runs `caudra node` as your user at login, in the directory you ran the command in. Put `--root`, `--hub`, or `--name` after `install` to keep them in the service. Linux uses `~/.config/systemd/user/caudra-node.service`. To keep the node running after logout, run `loginctl enable-linger "$USER"`. On macOS, launchd loads `~/Library/LaunchAgents/ai.caudra.node.plist`. Both services restart after a failure. A node with no hub to link to exits, so pair this machine with a hub first. The installer prints how to check the service, such as `systemctl --user status caudra-node.service` on Linux. Run `caudra node uninstall` to stop and remove the service. Service installation is unavailable on Windows.

## Manage a node

One paired hub may manage a node. It can list the node's provider accounts, refresh quota readings in the **Provider accounts** dialog, and change how Auto chooses an account. Other paired hubs have no access to the node's provider accounts. Their [scopes](#node-scopes) still govern access to sessions, files, and terminals.

`caudra link <url>` makes the new hub the node's managing hub when no other hub manages it. The managing hub can also add [MCP servers](/docs/serve/node-settings/#node-mcp-servers) to the node or [lend it its own](/docs/serve/hub/#hub-mcp-servers), edit its [providers](/docs/serve/node-settings/#node-providers) and [variables and secrets](/docs/serve/node-settings/#node-env-and-secrets), [lend it entries](/docs/serve/hub/#hub-env-and-secrets), edit its [skills and prompts](/docs/serve/node-settings/#node-skills-and-prompts), [give it the hub's](/docs/serve/hub-library/), and a stdio server's command runs on the node as your user. With `--no-manage`, the new hub may not manage the node. To hand management to another paired hub, or to stop every hub from managing this machine, run one of these on the node:

```bash
caudra link manage <hub>
caudra link manage --none
```

`caudra link manage <hub>` names the hub by id or label, and the hub that managed the node before stops managing it. A running node tells each hub within a second. The hub's `GET /api/nodes` lists `managed` and `no_manage` for each node. `no_manage` is `true` when the node was paired with `--no-manage` or ran `caudra link manage --none`. The server's own machine is always managed.

A node serves its management routes under `/api/n/<node>/manage/`. Only a signed-in browser and the command line reach them, and only on a node that names this server its managing hub. Any other node answers `403 Forbidden` with `{"kind": "not_managing", "error": "This node does not let the hub manage it. On the node, caudra link manage hands it management"}`. A frame ticket or capability never opens them, and neither does the server's own work or another node. The node checks its own pin again for each request, so a hub that believes it manages a node that has since handed management away is refused there too. When the node cannot read its pins, it answers `503 Service Unavailable` with `kind: "management_unconfirmed"`, so try again. A write that changes a node's settings, models, providers, link limits, or hub provider accounts takes the `ETag` its read gave in `If-Match`. Without it, the write gets `428` with `kind: "revision_required"`. With a stale, weak, or differently written one, it gets `412` with `kind: "stale_revision"`. Management is not a service of the [link limits](#link-limits), so paused remote control and the services limit leave it open. The node's `caudra node` answers, never a TUI. While only TUIs of the node are linked, or when `instance` names a TUI, the server answers `403 Forbidden` with `kind: "policy_denied"`. An offline node answers `503 Service Unavailable`, as other node routes do.

The server logs each management request at the `info` level with the browser or command line that asked, the node, the operation, and the status it answered. The log never holds a value the request carries.

## Link limits

Link limits set what every hub may use on a machine. Each `caudra node` and linked TUI of the machine holds its hubs to them, and each [scope](#node-scopes) applies inside them.

| Limit | What it sets | Default |
|---|---|---|
| `roots` | Directories where hubs start sessions and reach files, terminals, and `file:` URLs | The directory each process starts in |
| `allow_new_sessions` | Whether hubs start sessions, or reach only the ones running | On for `caudra node`, off for the TUI |
| `max_permission_mode` | The highest mode a session that a hub starts or changes runs in: `ask`, `auto`, or `yolo` | `auto` |
| `services` | What hubs reach besides sessions: `workbench`, `terminal`, `browser`, `mail`, `memory` | All five |

The limits live in `link-limits.json` in the state directory, beside `link/hubs.json`, rather than in `caudra.toml`. The file holds two sets. The [managing hub](#manage-a-node) sets one, which is in force while that hub manages the machine and has saved limits. Otherwise the machine's own set is in force. `caudra node --root` replaces the machine's own roots for that process, and never the roots the managing hub set. The managing hub's set holds only for its current term of management. When management passes to another hub, or you remove that hub and pair it again, its old set stops holding.

Each root is saved as it resolves, with symlinks followed. A root holds only while it still resolves to that same directory, so a symlink put in its place later never widens it. A root that no longer resolves reaches nothing. When `link-limits.json` does not read, hubs reach no session, directory, or service on the machine until it does. Management stays open, so the managing hub can set the limits again.

Caudra 0.3 moved these keys out of `[link]`. When Caudra upgrades `caudra.toml` on disk, it first copies them into the machine's own set, with `{env:}` references expanded, and then comments them out of the file. When a value does not read, as the old version would have refused it, or the copy cannot be saved, the upgrade stops and `caudra.toml` stays as it was. Until the upgrade rewrites the file, for example while other Caudra processes run, the machine's own set does not hold them.

On a machine no hub manages, such as one paired with `--no-manage`, change its own limits on the command line:

```bash
caudra link limits
caudra link limits --root ~/work --root ~/scratch --service workbench --service terminal
caudra link limits --max-permission-mode ask --allow-new-sessions false
caudra link limits --no-services
caudra link limits --reset
```

Without options, the command prints the limits in force and whose they are. Each option replaces that limit and keeps the others. `--no-services` lets hubs reach sessions only. `--reset` clears them all first, so every limit you leave out takes its default. While a hub manages the machine, the command refuses and names the hub. A hand-over to a hub waits until a change in progress is saved.

The managing hub edits the limits on the machine's **Overview**, under **Link limits**. **Save limits** sends every change in one write. When the limits changed since the page read them, the node saves nothing and the page offers **Reload**. A node that another hub manages, or that keeps its own limits, shows them read-only with the reason, and so does the server's own machine while another hub manages it. When the node saved the limits but could not read them back, the page says so. Every running process applies a change within a second, with no restart, and a node with paused control takes it too. When the managing hub's pairing expires, its limits stop holding at that moment. Terminal and browser sockets that the new limits leave out close, as after a [policy change](#nodes-in-the-web-ui). A process that links only for messaging, such as `caudra --print`, closes its link while the limits leave out `mail`, and links again once they serve it.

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

`source` is `own` or `managed`, and `effective` is the set in force. `locked_by` is always `null`, as for a setting, until policies can lock the limits. A `null` key takes the default. `managed_elsewhere` is `true` while a hub other than the one asking manages the machine. `PATCH` takes `{"limits": {...}}`, the whole set, with `If-Match` set to the `ETag` exactly as the read gave it, in quotes. Across a link, it saves the managing hub's set. On the server's own machine, it saves the machine's own set, and answers `409` with `kind: "managed_elsewhere"` while another hub manages the machine. The reply adds `applied`, which is `false` when the node saved the limits but could not read them back, so its hubs reach nothing there until it can. A write without `If-Match` gets `428`. One after another change, or with a weak or differently written `ETag`, gets `412`. A root that is relative or does not exist on the node gets `422`, and the node saves each root as it resolves. The hub's audit log names every key a write changes, cleared keys included. When the node cannot lock `link-limits.json`, it saves nothing and answers `503` with `kind: "config_lock_unavailable"`, so try again.

## Nodes in the web UI

A session of a linked node shows the node's label in its sidebar row, in its tab's tooltip, and at the end of the line above the composer, or in the **Session menu** on a phone. The Files and Changes panels and browser tabs name the node too. After a `4001` close, the page connects again on its own, waiting longer each time. After a `4003` or `4006` close it stops and says why, and **Connect again**, or opening one of the node's sessions, tries once more. A session whose process went offline reads **Offline** in the sidebar.

Once a node is paired, the list of projects groups them by machine: **This machine** first, then each node under its label, with each repository's worktrees under its project. The page lists a node's projects while the node is linked, and lists them again when it links. The button beside a node's label opens the folder browser on that node, which lists only folders inside the node's roots. The node refuses any other path, and the browser says why. While a node is offline or has paused control, its label says so, and its projects stay listed with their buttons greyed out. A revoked node leaves the list.

**New session** asks for the machine. A machine whose processes have all paused control or allow no new sessions is greyed out with the reason. The node picks which of its processes starts the session. The **Project** list holds that machine's projects and shared roots. **Browse folders…** opens the folder picker on that machine. A TUI can create a native tab only in its current directory. It refuses another directory rather than starting a headless session.

A new TUI tab uses the process's current model. Selecting that model explicitly works too. A different model is refused before the tab opens, with `kind: "tui_model"` and the current model in the error data. Open the tab first, then switch models. Per-tab model selection at creation and independent tab directories are not available yet. A fork opens a native tab and keeps its draft. Closing a linked view leaves the TUI session running.

Changing the TUI's directory with `/cd` updates local ACP admission and HTTP roots before publishing the new policy to its hubs. During publication, a hub can still route using the previous policy. The TUI checks the request against its current policy and refuses it when it no longer fits. A policy change applies to HTTP requests from their next admission check onward. Terminal and browser upgrades recheck their authority when registering, including when the policy changed after the upgrade began. The policy revision reaches the node list and session status without a reconnect.

Pausing remote control refuses prompts, steering, cancellation, queue edits, approvals, question answers, settings changes, forks, new sessions, and native control requests. Requests get an error with `kind: "paused"`. An approval or question answer gets `_caudra/request/refused` instead, and its card stays pending. Initialization, lists, read-only requests, and load or resume replay of an open session remain available. The native TUI can still act, and already queued work remains queued. Terminal and browser sockets close with a policy-change reason on pause, service removal, or removal of their directory from the shared roots. Widening roots or changing an unrelated policy keeps them open.

With a link cap of `ask`, an ACP permission answer that would save a project or global rule gets `_caudra/request/refused` with `kind: "policy_denied"`. The card shows the reason and stays pending with its answer controls enabled. Choose Once, Conversation, or Deny instead. Saving a rule requires a cap of `auto` or `yolo`. Local stdio ACP is unchanged.

A session on a node that is offline, has paused control, or that the server revoked says so above its chat, and its machine chip above the composer, or the **Session menu** on a phone, shows the same state. Sending, approvals, forking, and the session's menu actions stay greyed out until the node can take them again, and the prompt box keeps your draft. The server never links a revoked node again, so its sessions stay read-only in the page.

The [center tabs](/docs/serve/web-ui/#center-tabs) also hold the terminals of every linked node that serves `terminal`, each tab marked with the node's label. **New terminal** opens one on the machine of the picked project, or of the open session when no project is picked. When that node is not linked, or leaves `terminal` out of its link limits, the button is greyed out and says why. **New terminal in…** names each checkout's machine, and greys out a checkout on such a node with the reason. Revoking a node removes its terminal tabs.
