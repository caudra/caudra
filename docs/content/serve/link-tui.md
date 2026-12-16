---
title: "Link a TUI"
description: "Link a TUI to Caudra Serve so the web UI shows its sessions, and attach a TUI to a session the server runs."
---

On Linux and macOS, a TUI links at startup to [`caudra node`](/docs/serve/nodes/#run-a-node) in its state directory. The node connects to paired hubs on the TUI's behalf.

- `[link] hubs` selects the node's hubs. They see the TUI's sessions alongside the node's own. The node forwards requests to the TUI and can reach its folders while it runs.
- Without a node the TUI reaches no paired hub. It connects silently when a node starts.
- With `[link] auto_local` on, the TUI also links to the local server in the same state directory.
- If storage permissions prevent linking, the TUI stays usable and shows one warning with the same remedy as `caudra node`.
- No inbound port is needed.

On Windows, the TUI links to no hub and sends [agent messaging](/docs/messaging/) mail directly to its hub.

## The state directory is the trust boundary

Any process running as your user with access to the state directory's key can link as a TUI or connect to paired hubs directly. It can announce sessions, lease what the managing hub lends, and send mail. Keep the directory [private](/docs/serve/nodes/#state-directory-permissions).

A different state directory, including another `XDG_STATE_HOME`, user, or Caudra namespace, has its own node identity and paired hubs. It does not link to this directory's local server or node automatically.

## TUIs on the hub's machine

A TUI on the hub's machine links to the local server for [attaching](#attach-a-tui-to-a-session) and [moving sessions](/docs/serve/composer/#take-over-a-session). The hub refuses direct TUI links from other machines, including older clients, and logs why.

- These TUIs lend the server their folders, as they lend them to `caudra node`.
- While a TUI links, the server lists its folders under `This machine` and runs their terminals, built-in browser, workbench, and settings itself. The TUI still serves only its sessions.
- When the TUI exits, runs `/link off`, or loses its link, its folders leave the list, except a folder you added or one with saved sessions.

## What the hub reaches

The hub reaches only the tabs this TUI has open and shares. A fork opens a native tab.

New-session creation is off by default for TUIs. To allow it, turn on `allow_new_sessions` in the [link limits](/docs/serve/nodes/#link-limits). The permission cap, roots, and services still apply, and the hub's `--yolo` never raises them.

| Command | Effect |
|---|---|
| `/link` or `/link status` | Open a modal with this TUI's link to its `caudra node` and its local server, their states and client counts, and its policy. When no node runs for the state directory, the modal says to start `caudra node` |
| `/links` or `/link list` | List the paired hubs in this state directory |
| `/link <invitation>` | Pair this machine with the hub using its one-time invitation, without saving the invitation in input history. `caudra node` links to the hub the next time it starts |
| `/link off` | Refuse remote requests locally, close this instance's links and chat sockets, and stop dialing. Other TUIs keep their links |
| `/link on` | Link again to the node and the local server, with the same process and policy |
| `/link private` | Hide the current tab from every browser and hub while the TUI holds it, without stopping it |
| `/link public` | Share the current tab again |
| `/link pause` | Refuse remote changes while keeping reads and native controls available |
| `/link resume` | Allow remote changes again within the policy |

### Link indicator

The status bar shows a link indicator once a chat client has connected to this TUI, and keeps it after the last client leaves, including across `/reload`. Clicking the indicator opens the same modal as `/link`, which updates while it is open.

- The indicator shows how many chat clients are linked, such as `ADE · 1 client`, or `off`, `paused`, `offline`, or `private`.
- Each ACP chat connection to this TUI counts as a client, and each client can control the session. Opening the tab in the browser adds one. The hub connection alone does not.
- Notices for remote prompts and answers name the controller, without copying the answer into the notice.

### Off, pause, and private

Off, pause, and tab privacy survive `/reload`, but not a process restart. Use [link limits](/docs/serve/nodes/#link-limits) for policy that persists.

- `/link off` closes the TUI's sockets with code `1008` and reason `linking turned off in the TUI`, and leaves native sessions running. On Linux and macOS, the TUI then keeps only a local-control link to the server of its state directory, which carries [session status](/docs/serve/events/#session-status) and [moves to the server](/docs/serve/composer/#take-over-a-session) and nothing else.
- `/link on` does not retry a revoked hub.
- A private tab is absent from session lists, search, status, and `Move to server`, including on a server that shares its state directory. Requests for it answer as if it did not exist. An existing remote view loses the tab and gets no later events.
- Making a tab private also survives an agent respawn. Privacy lasts only while the TUI holds the tab open. After the tab closes or the TUI exits, it is a normal saved session again. `/link public` restores access.
- If Caudra cannot publish the privacy change to its state directory, it refuses the command.

## Attach a TUI to a session

A remote tab lets you work in a session that another process runs and saves. The host can be `caudra serve` or a TUI on this machine or a paired node.

```bash
caudra --attach <node>/<session>
```

| Command | Effect |
|---|---|
| `/attach` | Pick a session to open in a remote tab |
| `/attach <node>/<session>` | Open the session in a remote tab and focus it. When a tab shows it already, focus that tab |
| `/detach` | Close this remote tab. The session keeps running on its host |
| `/move-to-server` | Move this tab's session to the server once its turn ends, then open it again in a remote tab. See [Move a session to the server](/docs/serve/composer/#take-over-a-session) |
| `/move-to-server now` | The same, but stop the turn at once |

| Address part | Where to find it |
| --- | --- |
| `<node>` for a paired node | Node id from `caudra serve nodes list` |
| `<node>` for the server or a TUI sharing its state directory | Server id, the first field in `caudra link list` |
| `<session>` | Session id |

Repeat `--attach` for multiple addresses. Each opens a remote tab. Private tabs are unavailable.

- On Linux and macOS, run the TUI on the server's machine with the same state directory and the server running. You can attach to sessions on the server and every linked process, including paired nodes.
- From a paired node, `/attach` and `--attach` cannot attach through the server and explain why. Use the [web UI](/docs/serve/web-ui/) or [mobile app](/docs/mobile/).
- On Windows, `/attach` directs you to the web UI.

### Pick a session to attach

`/attach` opens `Attach a session` with sessions grouped by machine label. Each row shows the title and state, such as `Working` or `Waiting for permission`.

1. Filter by machine label, title, or address.
2. Press `Enter` to open the selection.

The list leaves out:

- private sessions
- the sessions this TUI runs itself
- sessions whose process paused remote control with `/link pause`
- the sessions of a node the server does not grant the [`sessions` scope](/docs/serve/nodes/#node-scopes)

When the server does not answer, the tab flashes `Could not list sessions to attach to` with the reason. While you type `/attach <prefix>`, the command palette completes `<node>/<session>` from the same list.

### Work in a remote tab

The remote tab reads and steers the session as the host's own tab does. Its queue panel shows and edits the host's queue, and a task's chat does the same for the guidance waiting for that task.

- An edit to the queue shows at once. If the host refuses it, for example because the prompt was already sent, the panel shows the host's queue again and flashes the same message the host's tab shows.
- When a TUI hosts the session and a task ends without reading guidance, guidance a browser sent goes back to that browser's task chat while the browser tab stays open. The rest goes to the unsent list of the host's tab.
- A remote tab refuses what only the session's host can do, such as `/new`, `/cd`, and `/move-to-server`, and flashes `Only the node that runs this tab's session can do that`.
- `/detach` in a local tab, or in the only tab, is refused.
- Closing the tab, or exiting the TUI, leaves the session running on its host.
- `/reload` and an update's restart open the remote tabs again. A tab whose host cannot be reached then shows why, and never opens a local copy.
- If the connection to a session's host drops, its remote tab opens the session again in the same place and keeps what you were typing. If the host refuses, the tab says why. Run `/attach` with the same address to try again.
- In a remote tab, `/link private` asks the host to hide the session from its browsers and hubs, and `/link public` asks it to share the session again. Remote tabs already open on the session stay open. A TUI or `caudra node` whose link limits set `max_permission_mode` to `ask` refuses both for the sessions it runs.

### Forks and plans in a remote tab

A remote tab asks the host to fork the session. If the host accepts, the fork opens here in a new remote tab with the returned draft in the composer. The tab flashes any warning.

| Host | Fork |
| --- | --- |
| A TUI | Opens the fork in a new tab beside its own |
| `caudra serve` | Runs the fork itself |
| `caudra acp`, `caudra node` | Refuses, because it has no front end to open the fork in, and the tab says why |

`Clear context and implement` on a plan in a remote tab asks the host to start the implementation in a new session, which this tab then attaches to. An idle tab switches to it. A busy tab stays open, and the implementation opens in a new remote tab beside it.

- The new session runs no higher than the link's `max_permission_mode`.
- If the host refuses, for example because the link may not open new sessions, the tab stays as it was and says why.

### Host tools, MCP servers, and messaging

A remote session runs only its host's Lua, never yours. Its tools are the ones the host's plugins register.

- A click in a plugin's live buffer runs the host's handler. A host that runs no Lua refuses the click.
- A running tool's output grows in the remote tab as it does in the host's tab, even for a tool that was already running when the tab opened or reconnected.
- A remote tab lists the host's MCP servers, prompts, and resources in its MCP picker, its commands, and its `@` mentions, and the host runs them.
- `/messages`, `/topics`, and `/groups` act on the session's [messaging](/docs/messaging/) registration on its host, as in the host's own tab. The remote tab shows the session's handle and held messages, and each work notice once. Approving a held message, subscribing, catching up, joining a group, and retrying work can each start a turn, so the host refuses them whenever it would refuse a prompt from the tab.

The host shows the full MCP command locally. In remote tabs, it replaces sensitive values with `REDACTED`.

| Where | Hidden values |
| --- | --- |
| Flag, `NAME=`, or header such as `Authorization:` | Values whose name contains `token`, `secret`, `password`, `passwd`, `apikey`, `credential`, `auth`, or `bearer`, or the word `key` as in `--key`, `X-Api-Key`, or `private_key` |
| URL | User name, password, and query values |

### Permission cap for remote tabs

When a TUI or `caudra node` runs the session, the `max_permission_mode` of its [link limits](/docs/serve/nodes/#link-limits), `auto` by default, caps a remote tab. The attaching TUI's `--yolo` never raises the cap.

If the session runs above the cap, for example in a TUI started with `--yolo`, the host refuses the tab and its requests. A cap of `ask` permits one-time and session approvals but also blocks these actions:

- Saving a permission rule for one or all projects
- Arming a hook or engaging autopilot
- Clicking in a plugin's live buffer
- Starting, reconnecting, or trusting a host MCP server
- Setting inbound messages to `auto` or `accept`
