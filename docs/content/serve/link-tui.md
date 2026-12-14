---
title: "Link a TUI"
description: "Link a TUI to Caudra Serve so the web UI shows its sessions, and attach a TUI to a session the server runs."
---

A TUI on Linux or macOS links at startup to the [`caudra node`](/docs/serve/nodes/#run-a-node) of its state directory, and to the server of that state directory on this machine when `[link] auto_local` is on. A TUI never dials a paired hub itself. The node shows its paired hubs the TUI's sessions beside its own, sends each request for one to the TUI, and reaches the TUI's folders while the TUI runs. While no node runs, the TUI reaches no paired hub. It checks for a node every 2 seconds without printing anything, and links once one starts. `[link] hubs` chooses the hubs of `caudra node`. A TUI on Windows links to no hub, and sends [agent messaging](/docs/messaging/) mail to its hub directly. A storage refusal leaves the TUI usable without linking and shows one warning with the same reason and remedy as `caudra node`.

The node takes a TUI's link over its socket when the process on the other end runs as your user and proves the key in the state directory. Any process of your user that can read the state directory can therefore link to the node as a TUI, and through it announce sessions to paired hubs, lease what the managing hub lends, and send mail. The same process could link to those hubs directly with that key, so the state directory is the trust boundary for both. Keep it private, as [Run a node](/docs/serve/nodes/#run-a-node) describes.

A hub refuses a link from a TUI on another machine, such as a TUI of an earlier Caudra that dials it directly, and logs why. On the hub's own machine, TUIs keep linking to its server, as [Attach a TUI to a session](#attach-a-tui-to-a-session) and [Move a session to the server](/docs/serve/composer/#take-over-a-session) need. These TUIs lend the server their folders, as they lend them to `caudra node`. While a TUI links, the server lists its folders under **This machine** and runs their terminals, built-in browser, workbench, and settings itself. The TUI still serves only its sessions. When the TUI exits, runs `/link off`, or loses its link, its folders leave the list, except a folder you added or one with saved sessions.

## What the hub reaches

The hub reaches only the tabs this TUI has open and shares. A fork opens a native tab. New-session creation is off by default for TUIs. To allow it, turn on `allow_new_sessions` in the [link limits](/docs/serve/nodes/#link-limits). The permission cap, roots, and services still apply, and the hub's `--yolo` never raises them.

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

The status bar shows a link indicator once a chat client has connected to this TUI. It stays after the last client leaves, including across `/reload`. It shows how many chat clients are linked, such as `ADE · 1 client`, or **off**, **paused**, **offline**, or **private**. Each ACP chat connection to this TUI counts as a client, and each client can control the session. Opening the tab in the browser adds one. The hub connection alone does not. Clicking the indicator opens the same modal as `/link`. The modal updates while it is open. Notices for remote prompts and answers name the controller, without copying the answer into the notice.

Off, pause, and tab privacy survive `/reload` in memory, but are not saved across a process restart. Use [link limits](/docs/serve/nodes/#link-limits) for persistent policy. Making a tab private also survives an agent respawn. An existing remote view loses that tab and gets no later events. Turning linking off closes its sockets with code `1008` and reason `linking turned off in the TUI`. It leaves native sessions running. On Linux and macOS, the TUI then keeps only a local-control link to the server of its state directory, which carries [session status](/docs/serve/events/#session-status) and [moves to the server](/docs/serve/composer/#take-over-a-session) and nothing else. `/link on` does not retry a revoked hub.

A private tab is absent from session lists, search, status, and **Move to server**, including on a server that shares its state directory. Requests for it answer as if it did not exist. `/link public` restores access. Privacy lasts only while the TUI holds the tab open. After the tab closes or the TUI exits, it is a normal saved session again. If Caudra cannot publish the privacy change to its state directory, it refuses the command.

A different state directory, including another `XDG_STATE_HOME`, user, or Caudra namespace, has its own node identity and paired hubs. It does not link to this directory's local server or node automatically. A TUI opens no inbound port for linking.

## Attach a TUI to a session

A TUI that shares the server's state directory can open, in a remote tab, a session that another process runs. This needs Linux or macOS. On Windows, the TUI cannot attach, and `/attach` says to open the session in the web UI instead. The session keeps running where it is, in `caudra serve` or in a TUI on this machine or on a paired node, and that process saves it. The remote tab reads and steers the session as the host's own tab does. Its queue panel shows the host's queue and edits it as the host's tab does. A task's chat does the same for the guidance waiting for that task. When a TUI hosts the session and a task ends without reading guidance, guidance a browser sent goes back to that browser's task chat while the browser tab stays open. The rest goes to the unsent list of the host's tab. An edit shows at once. If the host refuses it, for example because the prompt was already sent, the panel shows the host's queue again and flashes the same message the host's tab shows.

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

`<node>` is the id of the node that runs the session, as `caudra serve nodes list` prints it. For the server's own sessions, and for a TUI that shares the server's state directory, it is the server's id, the first field that `caudra link list` prints. `<session>` is the session's id. `caudra --attach` opens a remote tab for each address and can be repeated. Attaching needs the server running on this machine with this state directory. A private tab cannot be attached.

`/attach` without an address asks the server which sessions this TUI may attach to, and opens **Attach a session** with the answer. The picker groups the sessions under the label of the machine that runs them, and shows each session's title and state, such as `Working` or `Waiting for permission`. Type to filter by label, title, or address, then press Enter to open the selected session. The list leaves out private sessions, the sessions this TUI runs itself, sessions whose process paused remote control with `/link pause`, and the sessions of a node the server does not grant the [`sessions` scope](/docs/serve/nodes/#node-scopes). When the server does not answer, the tab flashes `Could not list sessions to attach to` with the reason. While you type `/attach <prefix>`, the command palette completes `<node>/<session>` from the same list.

From the server's machine, a TUI attaches to the server's own sessions and to those of every linked process, paired nodes included. A TUI on a paired node attaches to nothing through the server, and `/attach` and `--attach` say so. Open those sessions in the [web UI](/docs/serve/web-ui/) or the [mobile app](/docs/mobile/) instead.

A remote tab refuses what only the session's host can do, such as `/new`, `/cd`, and `/move-to-server`, and flashes `Only the node that runs this tab's session can do that`. `/detach` in a local tab, or in the only tab, is refused too. Closing the tab, or exiting the TUI, leaves the session running on its host. `/reload` and an update's restart open the remote tabs again. A tab whose host cannot be reached then shows why, and never opens a local copy.

**Clear context and implement** on a plan in a remote tab asks the host to start the implementation in a new session, which this tab then attaches to. An idle tab switches to it. A busy tab stays open, and the implementation opens in a new remote tab beside it. The new session runs no higher than the link's `max_permission_mode`. If the host refuses, for example because the link may not open new sessions, the tab stays as it was and says why.

In a remote tab, `/link private` asks the host to hide the session from its browsers and hubs, and `/link public` asks it to share the session again. Remote tabs already open on the session stay open. A TUI or `caudra node` whose [link limits](/docs/serve/nodes/#link-limits) set `max_permission_mode` to `ask` refuses both for the sessions it runs.

If the connection to a session's host drops, its remote tab opens the session again in the same place and keeps what you were typing. If the host refuses, the tab says why. Run `/attach` with the same address to try again.

The host runs at most 64 of one remote tab's requests at a time and holds at most 4 MiB of replies the tab has not read yet. At either limit it stops reading that tab's requests until the tab catches up. Other tabs on the session keep working.

A fork in a remote tab asks the host to fork the session. A TUI host opens the fork in a new tab beside its own, and `caudra serve` runs the fork itself. The fork then opens in a new remote tab here, with the draft the fork hands back in the composer and any warning flashed. `caudra acp` and `caudra node` refuse, because they have no front end to open the fork in, and the tab says why.

A remote session runs only its host's Lua, never yours. Its tools are the ones the host's plugins register, and a click in a plugin's live buffer runs the host's handler. A host that runs no Lua refuses the click. A running tool's output grows in the remote tab as it does in the host's tab, even for a tool that was already running when the tab opened or reconnected.

A remote tab lists the host's MCP servers, prompts, and resources in its MCP picker, its commands, and its `@` mentions, and the host runs them. The tab never sees the secrets in a server's command. The host shows `REDACTED` for the value after a flag, a `NAME=`, or a header such as `Authorization:` when its name contains `token`, `secret`, `password`, `passwd`, `apikey`, `credential`, `auth`, or `bearer`, or the word `key` (`--key`, `X-Api-Key`, `private_key`). In a URL it hides the user name, password, and query values. The host's own views show the whole command.

`/messages`, `/topics`, and `/groups` act on the session's [messaging](/docs/messaging/) registration on its host, as in the host's own tab. The remote tab shows the session's handle and held messages, and each work notice once. Approving a held message, subscribing, catching up, joining a group, and retrying work can each start a turn, so the host refuses them whenever it would refuse a prompt from the tab.

When a TUI or `caudra node` runs the session, the `max_permission_mode` of its [link limits](/docs/serve/nodes/#link-limits), `auto` by default, caps a remote tab. While the session runs above the cap, as in a TUI started with `--yolo`, the host refuses the tab and each request it sends. The attaching TUI's `--yolo` never raises the cap. With the cap at `ask`, the host also refuses what would run code there: an answer that saves a permission rule for the project or for every project, arming a hook, engaging autopilot, a click in a plugin's live buffer, starting, reconnecting, or trusting one of its MCP servers, and setting the session's inbound messages to `auto` or `accept`. Answers for once or for the session still work.
