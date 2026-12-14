---
title: "Agent messaging"
description: "Let sessions and persistent agents on your machines message each other and commission work through your hub, and let scripts and webhooks reach them."
---

Agent messaging lets agents exchange text through a [hub](#the-hub), a running `caudra serve`. Live main sessions in separate terminals, TUI tabs, the server itself, and [linked machines](/docs/serve/#linked-processes-experimental) can message each other. A [persistent agent](#persistent-agents) sleeps while no conversation is open for it, and mail to its name wakes it on its machine. An agent can [commission](#commissions) another one to do a piece of work and track it until the work ends. A script or a [webhook](#webhooks-and-machine-senders) can send to any of them. The web UI's [Messaging page](#the-messaging-page) shows all of this traffic, changes subscriptions on every machine, and lets you message agents yourself.

Messaging works in the TUI, the sessions that `caudra serve` and `caudra node` run, and the [headless](/docs/headless/#cross-session-messaging) sessions of a `--print` run, an SDK stream, and a standalone `caudra acp`. Subagents cannot take part.

A [hook](/docs/hooks/#events) can react to messages too. Its `message_received` event fires when a message reaches its session, and the model still receives the message. A hook sends nothing itself. It asks its session for a turn, and the model sends.

A process takes part in messaging once it links to a running [hub](#the-hub). Each session's [inbound policy](#inbound-policy-and-screening) decides what it does with a message it receives, and `inbound = "refuse"` under `[agent.messaging]` refuses them all.

## Check your setup

Run `caudra message check` on each machine to see what messaging needs there. Each line starts with `ok`, `note`, `warning`, or `error`, and a line that fails says how to fix it. The command exits with a nonzero code when any line is an error.

```text
ok: This machine's link carries mail
ok: Hub: paired hub studio
ok: Agent @release: wakes on mail
warning: No decision engine is configured, so messages are delivered unscreened. Pick one with `caudra decisions use <name>`, or add one with `caudra auth login --decision`
```

It checks these, in order:

- Whether the [link limits](/docs/serve/#link-limits) serve `mail`.
- The hub that holds this machine's mail, which is this machine's server or a paired hub, and whether it answers. With no hub, the check says how to start or pair one.
- Whether the hub's owner paused mail.
- This machine's [persistent agents](#persistent-agents), and whether mail wakes each one now.
- The decision engine that [screens received messages](/docs/permissions/#screening-received-messages). With no engine, or with `content_screening` off, messages are delivered unscreened, and the check warns.
- Push notifications, when the hub is this machine's server.

The hub answers the same check, as it sees it, at [`GET /api/messaging/status`](#agents-and-the-inbox-over-http). `/peers` runs the check too, each time it opens or you refresh it. Above the Sessions list, it shows the lines that are not `ok`, or `Messaging setup: ready` when every line is `ok`. It leaves out the link limits line and push notifications, which a TUI does not read. A tab attached to a session running in another process shows no check.

## The hub

Messages travel through a hub, the `caudra serve` that a process links to. Start one on this machine with `caudra serve`. A TUI, `caudra node`, headless sessions, and the server's own sessions then message through it. Another machine takes part once it is [paired and linked](/docs/serve/#linked-processes-experimental) to the same hub. Messages travel over that link, so they need its `mail` service, which the [link limits](/docs/serve/#link-limits) allow by default, and the hub's `mail` [scope](/docs/serve/#node-scopes) for that node. The hub wakes the node's persistent agents only with the `mail:wake` scope. Pairing grants both. Caudra does not start a hub for you. Without one, sending fails with `Messaging needs a running hub`, and `/peers` shows the same reason.

A process that links to several hubs sends its mail through one of them: the hub that `[link] mail_hub` names by id or label, else the server on this machine while it runs, else the only paired hub it links to. A TUI or `caudra node` moves its mail to the local server once that server starts, and back to the paired hub once it stops. With several paired hubs and no local server, set `mail_hub`, or the process does not take part in messaging and logs which key to set.

The hub names the machine each message comes from by the keys of its link, never by what the sender claims. The transcript, the peer manager, and the model show that machine's name for a message from another machine. Under the `auto` [inbound policy](#inbound-policy-and-screening), a session on another machine reaches you as one on this machine does.

A message to a [messaging name](#messaging-names) whose session is not linked right now waits at the hub, which delivers it once the session links again. The sender gets `queued`. The hub keeps such messages for 7 days, at most 1,000 for one name and 10,000 in total, in its `caudra.db`. A name belongs to the first machine that used it, so a session on another machine cannot take it over. A message to a word target, a topic, or a broadcast needs a live recipient.

The hub is the only way sessions reach each other, so two sessions on one machine message through it too. Discovery lists the sessions linked to the hub that take messages.

`caudra message pause` on the hub's machine stops the hub from delivering queued mail and waking agents. The hub keeps queueing, and senders read `The hub's owner paused mail; the hub delivers it once they resume`. `caudra message resume` delivers what waited.

## Messaging names

Every live session has a unique messaging name, such as `@peer_fix-login-bug`. A name is `peer_` followed by 1 to 32 lowercase letters, digits, and single hyphens. You can leave out the prefix wherever you type a name: `@fix-login-bug`, `--name fix-login-bug`, and `--to fix-login-bug` all mean `@peer_fix-login-bug`.

Caudra derives a name from what the session is about:

1. A new session has no title yet, so it answers to the name of its worktree, such as `@peer_payments` in a checkout named `payments`.
2. After its first run under a real title, the session takes a name from that title once, such as `@peer_fix-login-bug` for "Fix the login bug". Filler words drop out, and the name keeps at most 24 characters of the title.
3. The session saves that name and keeps it. `/rename` and later titles change only the title, and a resumed session answers to the same name.

When another session already holds a derived name, the session adds a number, such as `@peer_fix-login-bug-2`. This also happens when a session on another machine holds the name at the hub. A title and a worktree that spell nothing usable give a three-word name from the session id, such as `@peer_calm-proud-otter`. A fork derives a name from its own title.

Start a TUI session with `--name` to choose its name:

```sh
caudra --name ci-watcher
```

The session answers to `@peer_ci-watcher`. A chosen name suits a fixed role. Scripts and other agents keep reaching it after you replace the session with a new one that uses the same name. Only one live session can hold a name at a time. Startup fails while another live session holds the name you chose, and the error identifies that session when discovery can find it. A new session also takes the chosen name as its title, without the prefix.

Agents address a session as `@peer_ci-watcher` in `messaging.send`, and scripts use `caudra message send --to ci-watcher`. Each send looks the name up again, so the message reaches whichever live session holds the name at that moment.

The session saves a chosen name and claims it again when you resume it, even if it has received nothing yet. If another live session of the same Caudra process holds the name by then, the resumed session answers to a derived name and shows a warning. This session in the peer manager lists both names. When a session in another process holds the name, the hub lists the resumed session without a name, under its word-based target, and the resumed session's process logs a warning. The session tries the chosen name again the next time you resume it. A session open twice at once answers to a second derived name in its second copy.

## Persistent agents

A persistent agent is a messaging name with a conversation of its own, which the hub opens when mail arrives for it. Use one for a role that must stay reachable while no Caudra process runs for it, such as an agent that owns your release process. Sessions, scripts, and webhooks send to its name as they send to any session.

Create one on the hub's machine with [`caudra agents`](/docs/cli/#caudra-agents), or under **Participants** on the [Messaging page](#the-messaging-page):

```sh
caudra agents create --alias release --cwd /home/me/src/app
```

The hub gives the agent a permanent id, such as `agt_01m7c3q9v0e5k8s2t4w6y8z0ab`, and pins it to one machine. That is the hub's own machine, unless `--node` names a [paired node](/docs/serve/#linked-processes-experimental). The id never passes to another agent, to a fork, or to a replacement session. A hub keeps at most 256 persistent agents.

When mail reaches an agent with no live conversation, the hub wakes it. The pinned machine opens the agent's conversation in its `--cwd`, and the hub then delivers the mail to the conversation's inbox. The agent's inbound policy and your review apply to the message as they apply to any message, and the message never arrives as a prompt. The first wake creates the conversation, and each later wake opens the same one again. A reopened conversation keeps the model it was saved with. The inbound policy and the permission ceiling of the agent's current definition apply at every wake. The conversation stays open until you stop it.

Only the server or a `caudra node` on the pinned machine opens the conversation, never a TUI. That process's [link policy](/docs/serve/#linked-processes-experimental) applies. A paused process or a `--cwd` outside its roots opens nothing, and the first wake also needs a process that takes new sessions. The mail stays queued at the hub, and the [inbox](#the-inbox-in-the-web-ui) shows why, in these cases:

- The machine is not linked.
- The machine is paused.
- More than one process on the machine could open the conversation.
- The agent is paused or disabled.

Discovery, in `/peers` and for the agent, lists persistent agents with no live conversation after the live sessions, marked `asleep`. Mail to an agent that is asleep queues at the hub and wakes it. Each entry says whether mail wakes the agent now, and why not when it cannot, for example when the agent is paused or its machine is not linked. Discovery lists at most 128 entries, live sessions first.

By default an agent wakes once at a time and at most 60 times an hour. Set other limits with `--max-concurrent` and `--per-hour`. An agent's conversation saves each message before the hub deletes its copy, and a message held for your approval stays held across a restart of the agent's process.

`caudra agents retire` retires an agent for good. Its messaging name then refuses mail with `This messaging name was retired`, so mail meant for the old agent never reaches another one. To give the name to a new agent, run `caudra agents reclaim` with both agent ids. Senders must then address the new agent as `@name#agt_…`, with its id, and the hub still refuses a plain `@name`.

### Chains and budgets

The hub tracks each chain of agent turns: a message from you, a script, or a webhook starts one, and each message an agent sends while it handles that chain is one hop further along it. The hub refuses a message more than 8 hops from its chain's start, so two agents cannot pass work back and forth without end. An agent's definition can also hold a `budget`, set through [`PATCH /api/agents/<agent>`](#agents-and-the-inbox-over-http):

| Field | Limit |
|---|---|
| `daily_usd` | What the agent's turns may spend in a UTC day, at list price |
| `chain_usd` | What one chain may spend across every agent it wakes |
| `chain_turns` | How many turns one chain may start, which also bounds models without a price |
| `max_hops` | How far from its chain's start a message to the agent may be, 8 by default |

Mail to an agent that spent its `daily_usd` waits at the hub until the next UTC day, and the [inbox](#the-inbox-in-the-web-ui) shows why. A message on a chain that spent its `chain_usd` or `chain_turns` is refused, and so is every later message on that chain. An [ingress token](#webhooks-and-machine-senders)'s `--daily-usd` caps the chains its messages start the same way.

## Find peers and review messages

`/peers` opens the Sessions view of the peer manager. `/messages` opens its Held messages view, and `/topics` opens its Messages view limited to topics. Switch views with `1`, `2`, and `3`. Read [Inbound policy and screening](#inbound-policy-and-screening) before you allow automatic delivery.

Sessions shows a discovery snapshot of eligible live peers. Select a row to inspect its messaging name, workspace, activity, inbound policy, subscriptions, and broadcast setting. `Ctrl+R` refreshes without blocking the interface. `Ctrl+Y` copies the name as `@name`, or the word-based target of a peer without a name. A failed refresh keeps the previous snapshot visible with an error.

Press `/` to filter the current list, then Enter to leave filter editing. The Sessions filter also matches messaging names and subscriptions. Enter on a held message opens its review. Read the literal message body, then use `y` to approve once or `n` to review rejection. Rejecting removes the message from the live inbox. Browsing, filtering, and refreshing grant no approval. Tab moves focus between the list and the details. Esc backs out before closing. Narrow terminals show one pane at a time.

The Held messages view contains messages waiting for this session's review or for the session to resume. Each row names the audience the message was sent to. A message from a script shows its label marked as a script, and it has no reply target to copy. Messages browses the [message history](#browse-the-message-history). Received messages and send receipts also stay in the transcript. Use the agent to send messages.

| Command | Action |
|---|---|
| `/peers` | Open the Sessions view |
| `/messages` | Open the Held messages view |
| `/messages approve <id>` | Approve a message from the current review |
| `/messages reject <id>` | Reject a message from the current review |
| `/messages inbound auto\|accept\|hold\|refuse` | Set the session policy within project restrictions |

Open the individual message's review before using an approve or reject command. Review again if the session's mode, workspace, or policy changes. An old review cannot approve a message under new controls.

Press `p` outside filter editing to open This session. It shows the messaging name this session answers to, inbound policy, topic subscriptions, and broadcast setting. Tab and Shift+Tab move between its controls. Select a policy and press `a` to apply it. Relaxing the policy requires confirmation because it can release held messages and start billable turns. Project restrictions remain in force. Enter on a subscribed pattern removes it, and Enter on broadcasts switches them on or off. To subscribe, type one or more patterns in the field and press Enter. An invalid pattern stays in the field with the reason. The name is read-only, and the panel never changes another session's settings.

You can also ask the agent to find a session and send it a message. It calls the `messaging` module from the [`code`](/docs/code/#modules) tool: `messaging.sessions()` for discovery and `messaging.send` for delivery. It reaches many sessions at once through [topics and broadcasts](#topics-and-broadcasts), and reads earlier topic messages from the [message history](#message-history). Discovery cards show session labels, [messaging names](#messaging-names), subscriptions, workspaces, and availability, without transcript previews. A title is not a unique address.

Agents address a session by the messaging name that discovery and incoming messages show. A peer without a name, such as a session from an older Caudra build, gets a word-based target instead. That target belongs to your current live registration and is never reassigned to a replacement peer, so discover again after restarting or replacing your session. Message names use generated words after a `pmsg_` prefix, such as `pmsg_quiet-amber-otter`, including the names shown by `/messages` for approval or rejection.

A live session remembers up to 4,096 word-based targets and 3,072 message names. Beyond that, it forgets the least recently used ones, except those cited by messages still in its inbox. A forgotten target or message name is refused as unknown and is never given to another session or message. Discover the session again, or send without replying to the old message.

Accepted messages enter at a safe run boundary. They can also wake an eligible idle TUI session and start a billable model turn. They do not interrupt a running tool or bypass cancellation, permission review, or rate limits. The recipient still applies its own tool permissions.

Caudra presents an accepted message to the agent as a request from its sender. The agent is asked to answer it, or to do the work it asks for within its own mode and permissions, unless that conflicts with your instructions. It replies to a session with `messaging.send`. A script cannot receive replies, so the agent answers a script's message in its own response. Topic and broadcast messages get a reply only when the sender asks for one, and the agent is told to skip replies that only acknowledge or thank. The transcript shows each received message as a card with its sender, audience, and message name above the literal text. [Agent messages](/docs/permissions/#cross-session-messages) lists what a message cannot do.

Opening or closing the manager does not resume cancelled work. While the manager is open, in any view, an idle session starts no peer-triggered turn. It starts one after the manager closes. Work already running keeps its existing safe-boundary delivery behavior.

## Messages from scripts

`caudra message` sends and reads messages from a shell, so a CI job or a git hook can tell your agents about an event:

```sh
caudra message publish --topic ci.failures --from nightly-ci "Build 1042 failed on linux"
make test 2>&1 | tail -n 50 | caudra message send --to ci-watcher
caudra message log --topic 'ci.**' -n 5
```

`caudra message` talks to the hub that holds this machine's mail: the server on this machine, or a paired hub over a link of its own, chosen as for any other process. Nothing can connect to the command. A script can send, but nothing can reply to it. [`caudra message`](/docs/cli/#caudra-message) lists every option and exit code.

The `--from` label names the sender, `script` by default. Recipients see the message as coming from a script rather than a session, and the label tells scripts apart. A label may not start with `app:`, in any case, because that marks mail from an [app](/docs/apps/#messages-to-a-session). A script has no messaging name, mode, or reply target. A script that may run twice for one event passes `--key` with a [retry key](#retry-keys), such as the build number, so the message goes out once. [Rate limits and duplicate checks](#rate-limits-and-cost) count each label as one sender across runs.

The [message history](#message-history) records script messages like any other. A topic message that no live session receives is still available for catch-up, so a session that subscribes later catches up on the newest one.

Under the `auto` [inbound policy](#inbound-policy-and-screening), a script's message waits for review unless content screening finds it clean, and `messaging.read` counts script messages as withheld. A session that should wake on every script event needs `accept`, set with `/messages inbound accept` or in `[agent.messaging]`.

### Notify the session that started a script

Every shell command a session runs gets the session's id in `CAUDRA_SESSION_ID`. A script that the agent starts in the background, for example in `tmux`, can use it to tell that session when it finishes:

```sh
tmux new-session -d "make release; caudra message send --to-session $CAUDRA_SESSION_ID \"make release exited with \$?\""
```

The tmux server runs the command with its own environment, which may not hold `CAUDRA_SESSION_ID`. The double quotes expand the variable when you start the command, and the escaped `\$?` expands when the command runs.

The message reaches the session under the messaging name it holds when the message goes out, so a rename does not break it. While no copy of the session is live, the message queues at the hub under the name the session saved, and the session receives it when you resume it. If the session is not live and saved no name, the command fails. An agent finds its own id and messaging name in the `self` entry of `messaging.sessions()`.

The notice is a script message, so the session's inbound policy applies as described above. Set the policy to `accept` when the notice must start a turn.

## Inbound policy and screening

Each receiving session decides what it does with a message through its inbound policy, which `/messages inbound`, `[agent.messaging] inbound`, or a persistent agent's `--inbound` sets:

| Policy | A received message |
|---|---|
| `auto` (default) | Arrives on its own from any session linked to your hub. A message from a script or a webhook arrives only once content screening finds it clean, and otherwise waits for review |
| `accept` | Arrives on its own from any sender |
| `hold` | Waits for your approval, except the outcome of a commission the session requested. A commission request to a persistent agent with `hold` waits for your [approval](#commissions) at the hub |
| `refuse` | Is refused |

With a decision endpoint and `content_screening` on, the receiving machine screens every message before its session sees it: direct and topic messages, commission requests, reports, outcomes, and guidance from a requester, and group work. Under `enforce`, a message that screening flags or could not check in full waits for your review whatever the policy. [Agent messages](/docs/permissions/#cross-session-messages) and [Screening received messages](/docs/permissions/#screening-received-messages) give the full rules and the trust each policy assumes.

## Topics and broadcasts

A topic message reaches every live session that subscribes to the topic. A broadcast reaches every live session that opted in to broadcasts. Long-running agents use them to coordinate, for example when a CI watcher tells the agents working on a repository that a build failed.

A topic is a dot-separated name such as `ci.failures`. It has 1 to 8 segments within 128 bytes. A segment uses lowercase letters, digits, hyphens, and underscores, and starts with a letter or digit. A subscription is a pattern where `*` matches exactly one segment and a final `**` matches one or more. `ci.*` matches `ci.failures` but not `ci.failures.linux`, and `ci.**` matches both. A session holds at most 16 patterns.

Subscribe when you start a TUI session:

```sh
caudra --name ci-watcher --topic 'ci.**' --receive-broadcasts
```

`--topic` is repeatable. It adds to the patterns a resumed session already has and never removes one. `--receive-broadcasts` opts the session in to broadcasts. Change subscriptions later in the peer manager's This session panel, from its Messages view, or with `/topics`:

| Command | Action |
|---|---|
| `/topics` | Open the Messages view limited to topics |
| `/topics subscribe <pattern>...` | Add one or more patterns |
| `/topics unsubscribe <pattern>...` | Remove one or more patterns |
| `/topics broadcast on\|off` | Opt in to broadcasts or out of them |

Only you control subscriptions, in the session or on the [Messaging page](#change-memberships), and agents have no tool to change them. The session saves them with its other messaging controls and restores them when you resume it. A subscription is saved right away, even in a session with no messages yet. Forks and new sessions start without any. Other sessions see a change the next time they discover peers.

Agents publish with `messaging.publish`, giving either a concrete `topic` or `broadcast: true`. Wildcards belong only in subscriptions. A session that has not opted in to broadcasts never receives one, so a broadcast cannot wake it.

The publisher discovers live sessions once and keeps the matching ones as the fixed recipient set. It sends to at most `max_fanout` of them and reports the rest as skipped. Each recipient checks its own subscriptions again on arrival and refuses the message as not subscribed when they no longer match. The receipt lists every recipient with its own status. A retry under the same [retry key](#retry-keys) sends again only to recipients whose status is `unknown`.

The recipient sees the audience in the message provenance. It answers in one of two ways. `messaging.send` with `reply_to` answers the publisher alone, as a direct message between the two sessions. `messaging.publish` with `reply_to` and the same topic answers in the message's [thread](#threads), where every subscriber reads it. Published messages pass the same inbound policy, permission review, and rate limits as direct messages.

### Threads

Every topic message can start a thread. A session replies in it with `messaging.publish`, giving the topic and the name of the message it answers as `reply_to`. The topic must be the one the answered message went to, so the permission prompt shows the audience before you approve. A reply to a reply joins the same thread. A broadcast or a direct message has no thread, and the hub refuses a published reply to one.

A thread reply goes to every live session and persistent agent that subscribes to the topic when the reply is sent. It also goes to the author of the thread's first message, even one that no longer subscribes. A persistent agent gets it in its queue, and any other session gets it while that session is live. The session that wrote the reply never receives it. The recipient sees a `thread` line in the message provenance that names the message that started the thread. A thread holds at most 100 replies. The hub refuses a reply past that, and the agent publishes a new message on the topic instead.

A thread reply reaches the sessions on the topic but queues no work in the topic's [consumer groups](#consumer-groups). It is one hop further along its [chain](#chains-and-budgets), like any other message an agent sends. Sessions reply in threads. Scripts and webhooks cannot, but [`caudra message log --json`](/docs/cli/#caudra-message) and the [event stream](#stream-events-to-a-program) show the thread of every reply.

### Managed topics

The hub keeps a catalog of managed topics, each with a description. A topic outside the catalog that someone published to or subscribes to by its exact name is observed. **New topic** on the [Messaging page](#the-messaging-page) adds a topic to the catalog, and **Topics** there adopts an observed one. Sessions subscribe by name, so the hub never renames or deletes a topic. The page lists wildcard patterns apart from topics.

Archiving a topic makes the hub refuse every new post to it, thread replies included, from any sender, you too. The hub refuses before it records the message or queues group work, and the error says that the topic is archived. Archiving keeps the topic's history and its subscriptions, and cancels no delivery or work the hub accepted before. A retry of a message the hub accepted before returns that message's receipt. Restoring the topic admits new posts again and sends nothing that the hub refused meanwhile. Before you archive, the page lists the publishers, subscription patterns, and groups that the hub knows the archive affects.

## Message history

Every message a session or script sends is recorded in the hub's message history, which every session linked to the hub shares. This covers direct messages, topic messages, and broadcasts. An entry keeps the sender, the audience, the text, and each recipient's outcome as it moves from queued or held to delivered, rejected, or dropped. The history uses tables in the canonical SQLite file `caudra.db` in the hub's [state directory](/docs/configuration/#directory-layout), and only the user who runs the hub can read it. The hub records each message before it sends it. When the history cannot record a message, the send fails and no recipient gets it.

The history is a record rather than an inbox, so a message still needs a live recipient when it is sent. Sessions use the history in two ways.

Catch-up brings a session up to date on its topics. When a session registers, changes its subscriptions, or starts a turn, it collects the newest message it has not seen on each topic it subscribes to, at most 16 messages. Catch-up offers only messages that start threads, never a thread reply. They join the next turn without starting one. A message counts as seen once the conversation takes it in or you reject it. Caught-up messages pass the same inbound policy as live ones, so a message the policy holds waits in Held messages.

Agents read the history with `messaging.read`. Without arguments it lists stored topics with their message counts and latest activity. With a topic or subscription pattern, or with `broadcast: true`, it returns up to 50 messages per page, newest first. While older messages remain, the page also returns a `before` value that reads them. A topic read lists only the messages that start threads, each with its count of replies. Every message it returns carries its name in `message`, which `messaging.publish` takes as `reply_to`. With `thread` and the name of any message in a thread, it reads the message that started the thread and its replies, newest first, in pages like a topic read. Reading wakes no session and leaves catch-up unchanged. Direct messages stay out of its results. The session's inbound policy decides what its agent may read:

| Inbound policy | `messaging.read` returns |
|---|---|
| `accept` | Every stored message |
| `auto` | Messages from senders the session would accept automatically. The rest are counted as withheld, without their text |
| `hold`, `refuse` | An error |

The hub removes messages older than `history_days`, except the newest message on each topic, and then the oldest messages beyond `history_max_messages`. It removes a thread whole, judged by the age of its newest message, so the thread of the newest message on a topic stays too. It prunes when it starts and at most once an hour after that. Every project shares one history, so only the global `caudra.toml` on the hub's machine sets these limits:

```toml
[agent.messaging]
history_days = 30
history_max_messages = 50000
```

A project file that sets either key fails to load.

## Browse the message history

The Messages view of the peer manager lists every stored topic, the broadcasts, and this session's direct conversations, most recently active first. Each row shows its message count and latest activity, and marks a topic this session receives by exact subscription or through a wildcard pattern. `/topics` opens the view limited to topics, and `3` shows every channel again.

Enter reads the selected channel, with the newest message at the bottom. Each message shows its sender, time, and audience, with every recipient's outcome below it. A script sender is marked as a script, and a recipient shows the messaging name it held. While the reader shows the newest message, it follows new ones as they arrive. `o` loads older messages above the ones on screen. `Ctrl+R` reloads the list and the open channel.

A topic reader shows only the messages that start threads, each with its count of replies. `t` marks the lowest message on screen that has replies, and each further press marks the next older one. `T` goes the other way, from the highest on screen. Enter opens the marked thread: the message that started it and every reply, newest at the bottom. The thread page follows new replies as they arrive, and `o` loads older ones. Esc returns to the topic as you left it, with the older messages you loaded and the same message marked.

`s` subscribes this session to the selected topic or unsubscribes it, and on Broadcast it switches broadcasts on or off. A topic that this session receives only through a wildcard pattern needs the [This session](#find-peers-and-review-messages) panel to change that pattern.

The view shows every stored message whatever the inbound policy, because only you read it there. It checks the history for changes once a second while it is on screen. Browsing approves nothing and leaves catch-up unchanged. Session ids never appear, so a direct conversation shows the other session's messaging name or title.

## Consumer groups

A topic message reaches every subscriber. A consumer group instead turns each message on its topics into one work item, hands the item to a single member, and tracks it until that member's agent reports an outcome. Use a group when several agents share a queue of jobs, such as one fix per failed build.

Create the group with [`caudra message group`](/docs/cli/#consumer-groups-from-the-shell), then start the sessions that should take its work with `--group`:

```sh
caudra message group create build-fixes --topic ci.failures --concurrency 2
caudra --name fixer-1 --group build-fixes
caudra message publish --topic ci.failures --from nightly-ci "Build 1042 failed on linux"
```

A member takes work from a script publication like this one under the `accept` inbound policy, which `/messages inbound accept` sets, or under `auto` once [content screening](/docs/permissions/#screening-received-messages) finds it clean. See [Messages from scripts](#messages-from-scripts). Joining with `--group` or `/groups join` warns when the session's policy skips some work, and `/groups` counts the queued items it skips in each group.

Every member shares the group's policy. It names the topic patterns, how many items members work on at once, how many attempts an item gets, and how many unfinished items the group holds. Members cannot change it, and agents have no tool to create, join, or change a group. Groups and their work belong to your user on this machine, so every project sees the same ones.

A group queues work only for messages published after its creation. A matching publication becomes one item per group, even when several of the group's patterns match it. The group keeps its queue while no member is live, and pausing the group keeps the queue while handing out nothing. The publish receipt lists the queued items apart from the live recipients. A queued item still waits for a member to take it and report an outcome.

```mermaid
stateDiagram-v2
    [*] --> pending: published
    pending --> leased: a member takes it
    leased --> completed: complete
    leased --> pending: retry, or the lease ran out
    leased --> failed: fail, or no attempts left
    leased --> paused: the turn ended without an outcome, you cancelled it, or screening held it
    pending --> paused: you paused it
    paused --> pending: you retried it
    failed --> pending: you retried it
    pending --> cancelled: you cancelled it
    paused --> cancelled: you cancelled it
```

### How a member works on an item

A live member looks for work while it idles and holds one item at a time across all its groups. Members are TUI sessions, and [headless and ACP sessions](/docs/headless/#cross-session-messaging) opened with saved memberships. A member takes only an item whose message its [inbound policy](#inbound-policy-and-screening) would deliver automatically, so under `auto` it leaves script publications to members with `accept` unless it screens them. With [content screening](/docs/permissions/#screening-received-messages) on, the member screens the item before its turn starts. Under `enforce`, an item that screening flags or could not check in full is paused for you, as is script work under `auto` that screening does not find clean, with a notice that names the reason. A member never takes an item from its own publication, and a ReadOnly session takes none because its agent cannot report an outcome. The item starts a turn of its own as a work assignment that names the group, the work item, and the attempt. A `--print` run never takes work.

The member holds a 120-second lease on the item and renews it every 20 seconds while its turn runs, including waits for the model, a tool, or your permission review. The agent reports the outcome from the `code` tool:

| Call | Result |
|---|---|
| `messaging.complete_work(work, { summary })` | The item is done, with an optional summary |
| `messaging.retry_work(work, reason)` | The attempt failed, and another attempt may succeed. The item returns to the queue after 5 seconds, then 30, until its attempts run out |
| `messaging.fail_work(work, reason)` | The item failed for good |
| `messaging.work()` | Shows the item this session works on and the items it paused |

A reply to the publisher, a finished turn, or a delivered message never completes an item. A turn that ends without an outcome pauses the item with `completion required`, so the item waits for you rather than going to another member. When you press Esc during the turn, Caudra records the pause before the cancellation reaches the turn. Cancelling a run, or a run that ends in an error, also stops the session from taking work until your next local input, as it stops [automatic wakes](#rate-limits-and-cost). A paused item stays paused until you retry or cancel it. Until then, the agent that paused it can still report its outcome, for example after you ask it to finish.

When a member stops renewing its lease, for example because its process crashed, the item returns to the queue once the lease runs out and that attempt counts. Every attempt gets a fresh lease. A member whose lease ran out can no longer report on the item. Caudra stops its turn, and as after any cancelled run, that session takes no work until your next local input. An item therefore runs at least once and sometimes more than once, because an expired attempt may have had effects before another member repeats it. Keep group work safe to repeat, or check its effects before you retry it.

### Join and manage groups

`--group` is repeatable. It adds to the groups a resumed session already belongs to, and startup fails when a group does not exist. A session belongs to at most 8 groups and saves its memberships with its other messaging controls. `/groups` changes them later and manages work:

| Command | Action |
|---|---|
| `/groups` | List the groups, mark the ones this session belongs to, count the queued work its inbound policy skips in each, and show the work it holds |
| `/groups join <group>` | Take work from an existing group |
| `/groups leave <group>` | Stop taking new work from a group. The item the session holds stays its own |
| `/groups retry <work>` | Queue a paused, failed, or cancelled item again with a full set of attempts |
| `/groups pause <work>` | Hold a queued item until you retry it |
| `/groups cancel <work>` | Give up on a queued, paused, or failed item |

Retrying an item can repeat effects of its earlier attempts, so `/groups retry` warns when the item already ran. The web UI's [Inbox](#the-inbox-in-the-web-ui) also lists paused items, and retries or cancels them. **Work** on the [Messaging page](#the-messaging-page) shows each group's backlog, leases, and attempts, and the page changes a session's groups as [Change memberships](#change-memberships) describes. Membership is separate from subscriptions. A session that subscribes to a topic and also belongs to a group on it receives each message twice, once as a notification and once as work.

Each group counts as one of a publication's `max_fanout` destinations. A group holds at most 1,000 unfinished items, and all groups together hold at most 10,000. A publication that would exceed either limit fails before any session receives it. Pruning never removes the message of an unfinished item.

## Commissions

A commission asks another agent, by its messaging name, for a piece of work and tracks it until the work ends. Agents call `messaging.commission(target, text)` and the other `messaging.*_commission` calls from the [`code`](/docs/code/#modules) tool, which run the [`commission`](/docs/tools/#reached-from-code) tool. The hub records each commission and mails the request to the assignee's queue at the hub, so a request to an offline agent waits for it.

With `{ wait: true }`, `messaging.commission` returns once the commission finishes, with the commission as `messaging.show_commission` returns it. Reading that outcome asks for no permission, and [content screening](/docs/permissions/#screening-received-messages) checks it as it checks `messaging.show_commission`. When a [`withTimeout()`](/docs/code/#run-time) runs out or the run is stopped, only the wait ends, and the commission goes on. When Caudra stops during the wait, the [resumed run](/docs/code/#runs-that-caudra-stopped) waits on the same commission and does not request it again. When Caudra stops before it records the request's answer, the resumed call throws an `Error` with the code `interrupted` and sends nothing.

The assignee accepts or declines the request. Once it accepts, its session holds the commission until it completes or fails it, and the commission is in progress while a session works on it. A request to a persistent agent whose inbound policy is `hold` first waits at the hub for your approval, and your rejection declines it. An optional deadline fails the commission once it passes. The requester, or you, can cancel an unfinished commission. The hub holds at most 1,000 unfinished commissions, and at most 100 for one assignee.

[`caudra commissions`](/docs/cli/#caudra-commissions), the web UI's [inbox](#the-inbox-in-the-web-ui), and the phone's inbox let you approve, reject, guide, and cancel commissions as the hub's owner. The same actions are on the hub's API, with the credential of the rest of the [API](/docs/serve/#api):

| Route | What it does |
|---|---|
| `GET /api/commissions?state=…&approval=…&agent=…&requester=…&before=…&limit=…` | Lists commissions, newest request first, 50 a page by default. `agent` matches the requester or the assignee, and `requester` only the requester, by id or messaging name. Pass the answer's `next` as `before` for the next page |
| `GET /api/commissions/<id>` | Returns one commission with the text of its request and its latest notes |
| `POST /api/commissions/<id>/approve` | Approves a request that waits for you, from `{"revision"}` |
| `POST /api/commissions/<id>/reject`, `…/cancel` | Rejects a waiting request, or cancels an unfinished commission, from `{"revision", "reason"}` |
| `POST /api/commissions/<id>/guide` | Sends the assignee your [guidance](#guidance) |

A missing or blank `reason` gets `400` with `reason_required`, an unknown commission `404` with `commission_not_found`, a `revision` that is no longer current `409` with `revision_conflict`, and an action the commission's state does not allow `409` with `wrong_state`.

The requester also reaches its commissions through the [`task_control`](/docs/tools/#task_control) tool. Its `list` adds a separate commissions section with the commissions the session's agent requested, newest first. When the hub cannot answer, the section gives the reason and the local task list still answers. A commission's `com_` id works with `status`, `cancel`, and `guide`, which ask and refuse exactly as `messaging.show_commission`, `messaging.cancel_commission`, and `messaging.guide_commission` do. `background` answers that a commission always runs in the background.

The outcome and reports go to the requester's messaging name. A session that holds none when it requests, such as one whose chosen name a session in another process holds, gets a name from the hub. The hub derives it from the session's title, else its folder name, else its id, and pins it to the session's machine. The tool's answer names it, and the session answers to it from then on. The hub forgets a derived name 30 days after its session was last seen, unless mail still waits for it. A name you chose stays pinned.

### Repeated requests

Each request has a key. By default it names the `code` call that made the request, and a snippet can pass its own with `{ key }`. When the requester sends a key again with the same target, text, and deadline, the hub creates no new commission. It answers with the first commission and the receipt of its request. The same key with a different request fails. If the hub recorded the request but stopped before it mailed it, the repeat mails it, and the assignee never gets it twice.

The hub keeps a key as long as it keeps the commission, then for its 50,000 most recently pruned commissions. It mails a recorded request on a repeat only within 30 days of the request. A key belongs to the requesting agent, so a session that comes back to the hub as a different agent makes a new commission.

### Reports and the outcome

While the assignee holds a commission, `messaging.report_commission` mails the requester a report of one of three kinds:

| Kind | Use |
|---|---|
| `progress` | How the work goes |
| `question` | Something the assignee needs answered |
| `blocked` | What stops the work |

Every report wakes the requester as any message does. A live session takes it in, and an offline [persistent agent](#persistent-agents) wakes within its budget and wake limits. When the budget refuses the wake, the report stays queued at the hub. The requester reads a report as untrusted data, labelled with the assignee's name, its machine, the commission, and the kind. [Content screening](/docs/permissions/#screening-received-messages) checks reports as it checks other messages.

A newer progress report replaces an older one the requester has not read yet, at the hub and in the requester's inbox. Questions and `blocked` reports are never replaced. Only the session that holds the commission's lease can report. A report holds at most 2 KiB. A commission takes at most 32 reports, and at most 4 in any minute. Past that, the hub refuses the report, and the assignee should finish the commission with a concise result.

When the commission finishes, the hub mails the requester its outcome once, even across a hub restart. A requester that cancels its own commission gets no outcome mail. The hub keeps a finished commission and its notes for 30 days, and at most 10,000 finished commissions. Reports and the outcome keep the request's place in its chain of agent turns, so a long exchange of reports never reaches the hop limit. The chain's budget still applies, and the hub refuses reports on a chain that spent it.

### Watch the work

`messaging.show_commission`, `caudra commissions show`, and `GET /api/commissions/<id>` return the commission with its latest 8 notes, reports and guidance together. `GET /api/commissions?requester=<agent>` lists the commissions one agent requested, named by its id or messaging name.

Once an assignee claims the commission, these also return `live`: the `session` and `node` it runs on, the `attempt`, `claimed_ms`, and `finished_ms` once the attempt ended. The hub's API adds `watch`, the node a browser reaches that session through: `self` with the hub's `machine` name, or a linked node's id. To watch that work, pass the session and the commission's id to [`_caudra/session/observe`](/docs/acp/#observing-a-session-experimental). The assignee's session marks where it worked on the commission. The markers show in your view, and the model never sees them.

In the [web UI](/docs/serve/#commissions-experimental), **Watch** on a commission opens this view for you. It shows the assignee's messages and tool calls as they happen, read-only, on a connection of its own that never prompts or controls the session. **Show whole conversation** widens it to the rest of the session. When it cannot show the work live, it says why and still shows the hub's state and notes. A report or outcome that reaches a chat in the web UI shows the commission's card under the message, with **Watch** and **Live work**, which shows the same work inside the card.

#### Watch from the TUI

In the TUI, a commission card that an attempt claimed shows a **Watch** row, as does a report or outcome from the assignee. Click the row, or run `/watch <commission>`, to open the assignee's session read-only in a tab of its own. `/tasks` also lists the commissions the main chat's agent requested, with their state and assignee, and Enter on one opens the same view. Watching needs this TUI on the hub's machine, sharing the server's state directory. From another machine, watch the commission in the web UI.

A fixed header above the transcript names the assignee, its machine, and the commission, and marks what follows as untrusted agent output. The TUI shows the assignee's whole session, so the header says so, and dividers mark where work on the commission starts and stops. When the view cannot open, the tab that asked says why: no attempt claimed the commission yet, the assignee's machine is offline, the session is private, paused, or closed, or the assignee's machine runs a Caudra that cannot open a session read-only. Closing the view leaves the work running.

What you type in the view goes to the assignee as guidance. `/watch guide <text>` does the same, `/watch interrupt <text>` also stops the step the assignee works on, and `/watch cancel <reason>` cancels the commission. A TUI on the hub's machine steers as the owner. Elsewhere, the view steers as the requester when the tab that opened it requested the commission, within the requester's limits. Otherwise it says to guide the commission from the web UI or the phone.

### Guidance

While a commission is accepted or in progress, its requester and you can send the assignee guidance. The requester calls `messaging.guide_commission`. You use `caudra commissions guide <id> <text>` or `POST /api/commissions/<id>/guide`. The hub records each piece of guidance as a note on the commission and mails it to the assignee's queue. The assignee reads it at its next step, labelled with the commission and its sender: guidance from the requester, by name, or guidance from the owner. Guidance can wake an idle or offline assignee within its budget and wake limits, as a report wakes the requester.

The assignee reads guidance from the requester as untrusted data. [Content screening](/docs/permissions/#screening-received-messages) checks it as it checks other messages. Your own guidance skips screening, because only the hub marks guidance as yours, so no agent can send guidance in your name. Neither kind can approve actions or change the assignee's permissions or mode. Later guidance can widen the work beyond the request you approved, so read what a requester sends to an agent whose requests you approve.

With `interrupt`, guidance also stops the step the assignee works on, and the next step reads it. The assignee keeps the commission. An interrupt works only while the commission is in progress. On an accepted commission, the guidance goes out without it, and the answer says so. The hub refuses an interrupt within 10 minutes of the last one on the same commission. It also refuses a requester's interrupt while an earlier one is unread. Your interrupts wait for the 10 minutes too, but not for an unread interrupt. Screening holds guidance it flags under `enforce`, and held guidance never interrupts.

| Limit | Requester | Owner |
|---|---|---|
| Size of one piece | 4 KiB | 4 KiB |
| Sent in any minute | 2 | 6 |
| Unread at a time | 8 | No limit |
| Sent in all | 32 | No limit |

`POST /api/commissions/<id>/guide` takes `{"text", "interrupt", "revision"}`, where `interrupt` is optional. It answers the commission, the note, and `downgraded` when an interrupt went out as plain guidance. A missing or blank `text` gets `400` with `text_required`, and text over 4 KiB gets `400` with `too_large`. An unknown commission gets `404` with `commission_not_found`. A `revision` that is no longer current gets `409` with `revision_conflict`, and a commission that is not accepted or in progress, guidance past its limits, or a refused interrupt gets `409` with `wrong_state`.

Guidance stays at the request's place in its chain of agent turns, as reports do. When the commission finishes, the hub takes back guidance still queued for the assignee. The outcome counts the guidance the assignee never confirmed it read.

## The Messaging page

**Messaging** in the [web UI](/docs/serve/#web-ui)'s **Settings** menu opens a [server page](/docs/serve/#server-pages) at `/hub/messaging`. It covers the hub's own sessions and those of every linked machine. The hub answers for all of them, so the browser never connects to an agent. A node on the **Nodes** page and a session each link to the page, filtered to that machine or session.

The header picks the scope, **All machines**, **This hub**, or one node, and shows how fresh the hub's data is. It also holds **Compose** and **New topic**. The scope changes only what the page shows. It never narrows who receives what you send, so a preview also lists recipients outside the scope.

The page opens on **Overview**:

| View | What it shows |
|---|---|
| **Overview** | What needs a decision, unread replies, and delivery problems first, then recent traffic, active agents, and the health of each machine. Each count opens the list behind it. It names each cause on its own, such as messaging that is off or paused, a disconnected machine, a machine that uses another mail hub or lacks a grant, or no traffic at all |
| **Inbox** | **Needs review** holds the items of [the inbox](#the-inbox), with the same reviews and decisions. **Messages** holds your [conversations with agents](#message-agents-as-you) |
| **Participants** | Live sessions and [persistent agents](#persistent-agents), searchable by name, title, machine, and status. Each says whether it is live, asleep, paused, or unreachable, and shows its active and saved memberships, its inbound policy, whether mail wakes it and why not, and its recent traffic. **Open session** opens one you may reach |
| **Topics** | Managed, observed, and archived [topics](#managed-topics), empty ones included, with broadcasts listed apart. A topic shows its publishers, its exact and wildcard subscribers, the groups it feeds, its latest activity and threads, and each recipient's outcome |
| **Work** | [Consumer groups](#consumer-groups) with their patterns, members, backlog, leases, and attempts, and [commissions](#commissions) with their state, guidance, and review |
| **Activity** | Direct, topic, broadcast, and work traffic, filtered by time, machine, participant, topic, and outcome |
| **Map** | The routing as a graph, or the path of one message, as [The map](#the-map) describes |

On a wide screen, a selected item opens in a panel beside its list. On a narrow screen it fills the page, and **Back** returns to the list. Every action works on a narrow screen and from the keyboard, and each status has a text label. The address keeps the view, its filters, and the id of the selected item, never message text or drafts, so the browser's Back and a reload return to where you were. A selected item stays selected while the page updates, and one the hub no longer lists is marked as removed.

The page identifies a live copy of a session by its machine and process, and a persistent agent by its `agt_` id, with a link to its current conversation. A messaging name is only an address, so two live copies of one session are two entries. When a linked machine's sessions send their mail through another hub, the page says it does not know their subscriptions rather than showing none.

Open a message in **Activity** to read its thread, its actual recipients, the times the hub recorded, each recipient's outcome and reason, and the work it queued, with a link to its review when one waits. Each sender and recipient shows the name and machine it had when the message went out. A message that an earlier Caudra recorded shows them as unknown. Reading approves nothing, moves no session's catch-up, and starts no turn.

**Participants** also creates, edits, pauses, resumes, retires, and reclaims persistent agents, as [`caudra agents`](/docs/cli/#caudra-agents) does, and shows what each change does before it saves. **Work** runs [group and work operations](/docs/cli/#consumer-groups-from-the-shell) after a confirmation that names their side effects, such as a retry that may repeat what an earlier attempt did. It reads the item's state again when you confirm. An action you cannot take is greyed out with the reason, such as a missing [grant](/docs/serve/#node-scopes).

### Change memberships

From **Participants** or **Topics**, you can attach a session to a topic or detach it, add or remove a subscription pattern, make it join or leave a consumer group, and switch its broadcasts on or off. Select several sessions or topics to change them together. The page changes live sessions and persistent agents, asleep ones included. It never changes another session that is not live or wakes a session to change it, and it leaves inbound policy and project restrictions alone.

Before anything changes, a preview lists for each target:

- The exact patterns and groups it adds or removes.
- The topics a wildcard pattern stops covering, and those a remaining pattern still covers.
- The limits of 16 patterns and 8 groups.
- The catch-up the change brings in, and the wakes and paid turns it may start.
- The topics that would reach the session twice, once as a notification and once as group work.

Detaching a session from a topic that one of its wildcard patterns matches leaves the pattern in place, and the preview says the topic still reaches the session. Removing a wildcard pattern first lists every other topic it covers.

A live session applies the change as its own [This session](#find-peers-and-review-messages) panel would, and saves it with the session. The result says whether the change is active and whether the session saved it. The session then catches up on its new topics. It refuses a change made against an older state of its controls, so the page never overwrites an edit made in the meantime. It also refuses when it disconnected or moved to another hub since the preview, or when its Caudra cannot take changes from the hub.

A persistent agent keeps its memberships in its definition at the hub. The page saves the change there, shown as **Saved for next wake**, and applies it to a running conversation too, shown as **Active now**. When only the saved change succeeds, the agent shows both states and offers to apply the change to the running conversation again. The hub never forces the change on the conversation when it reconnects.

Each target reports its own result. A retry reads every target again and repeats only the changes that did not finish.

A session on another machine changes only when the hub grants that node the `mail` and `mail:control` [scopes](/docs/serve/#node-scopes). Pairing does not grant `mail:control`, so add it under **Grants** on the node's page or with [`caudra serve nodes grant`](/docs/cli/#caudra-serve). The hub and the node both check the grant when a change runs, so revoking it stops the changes that have not run yet.

### Message agents as you

**Compose** sends a direct message, a topic message, or a broadcast as **You**, the hub's owner, from any device you signed in. Only the hub marks a message as yours, so no machine, script, webhook, or app can send as **You**. A direct message goes to the session or persistent agent you picked, never to another session that holds its name by the time you send.

The preview shows the whole audience, recipients outside the page's scope included, with the agents it may wake, the groups that would queue work, the limits that apply, and the recipients it would skip. A broadcast, or a message that may start paid turns for many recipients, needs a confirmation. When the audience changes after the preview, Compose asks you to confirm again. A preview sends nothing and wakes nobody. It promises no delivery either, because each recipient's inbound policy, [content screening](/docs/permissions/#screening-received-messages), budget, and wake limits still apply. Your message goes through the same rate limits, [chain](#chains-and-budgets) rules, and queues as any other. When a send times out, the page never sends it again as a new message.

The agent that received your message can answer you privately with `messaging.send` and `reply_to`, as it answers a session. No other sender can reply to you that way. Private replies arrive under **Inbox**, in **Messages**, beside your own messages and their receipts. A reply in a topic's [thread](#threads) stays public, and the page shows it apart from **Reply privately**. When a conversation can no longer go on, the page says so. No automatic acknowledgement comes back, and a reply creates no review item.

Unread replies count apart from the items that need a decision. The hub keeps the read state, so every device you signed in shows the same, and reading a reply changes nothing for the agent. A conversation keeps its messages as long as the [message history](#message-history) does.

### The map

**Map** draws the hub's messaging as a graph, opened on the item you selected in a list or a detail, or with each machine collapsed. **Routing now** groups sessions by machine, links topics and broadcasts to their subscribers, and draws each consumer group as a queue that hands each item to one member. A dashed edge means the session is eligible for that traffic. It does not show a delivery. The map draws publishers the hub saw apart from subscription rules. Select an edge to see where it comes from, such as the pattern behind it, and change the membership through the same preview as in the lists.

**Message trace** follows one message from its sender to its audience, then to each recipient's receipt and any group work. A direct message skips the topics. The trace shows only what the hub recorded. It labels a receipt queued, held, delivered, refused, skipped, or unknown, and marks history that is gone. It never rebuilds an old route from today's subscriptions, and a delivered message does not mean the recipient acted on it.

A large graph shows counts of what it hides, and expands a part when you ask. It keeps its position, zoom, and selection while the hub's state changes. The map has fit, search, filters, and a legend, and a list shows the same graph to the keyboard and screen readers. Every action on the map is also in the other views.

## The inbox

The hub keeps one inbox of what waits for you across every linked machine: held messages, mail it has not delivered yet or gave up on, commissions to approve or that failed, paused group work, and persistent agents that wait on you. The web UI and the [phone app](/docs/mobile/#inbox) show it, and [review alerts](#review-alerts) tell you when something new arrives.

### The inbox in the web UI

**Inbox** in the [web UI](/docs/serve/#web-ui)'s **Settings** menu groups the items under **Waiting for you**, for a persistent agent's conversation that waits on a permission, a question, or a sign-in, then **Commissions to approve**, **Failed commissions**, **Paused group work**, **Held for review**, **Not delivered yet**, **Expired**, and **Undeliverable**. Each item names its recipient, its age, its sender, and the reason. A message from a webhook, a script, or another machine says so after the sender's name. While the hub's mail is unavailable, **Inbox** says so. The [Messaging page](#the-messaging-page) shows the same items under **Inbox**, in **Needs review**.

**Review** on a held message shows its text and approves or rejects it. The machine that holds the message decides with its own inbound policy. When the message changed there after you opened it, that machine refuses the decision, and the review shows the message as it is now. A held [thread](#threads) reply names the topic of its thread in the list and in the review.

A paused [group work item](#consumer-groups) shows its group, its publisher, the start of its message, and why it paused. **Retry** hands it to the group's members again with a full set of attempts, and **Cancel** in its **⋯** menu gives up on it, as `/groups retry` and `/groups cancel` do. When the item changed after the list showed it, the hub refuses, and the list shows it as it is now. **Paused** at the top of the list shows only those items.

A commission awaiting your approval is marked **Needs approval**. **Review** opens its whole request, who asked whom, and its due date, with **Approve** and **Reject…** together. Rejecting asks for a reason, which the requester reads. A commission that failed or that its assignee declined waits under **Failed commissions** with its reason until you select **Dismiss** in its **⋯** menu. A commission you rejected does not show there. **Commissions** lists every commission. One a machine started on has **Watch**, and one that is accepted or in progress has **Guide** in its **⋯** menu, as [Commissions](/docs/serve/#commissions-experimental) in the web UI describes.

The list shows at most 200 commissions of each kind and 100 paused work items, and says how many more wait under each heading past that.

### Review alerts

With [push notifications](/docs/mobile/#push-notifications-experimental) on, the server also tells your phones and browsers when something new waits for your review: a message held by content screening or by its recipient's inbound policy, a commission awaiting your approval, or group work that content screening paused. The alert names the agent or group when one item waits, or how many items wait. It never carries a message's text or what screening found. The server waits 2 seconds after the inbox changes, so a burst of holds sends one alert, and a newer alert replaces the one the device shows. The server sends none for items you handled before the alert went out, or for items that waited when it started. When more than 100 items of one kind wait, it counts them to find new ones, so an item that arrives past the first 100 still sends an alert.

### Agents and the inbox over HTTP

The hub serves its agents and its inbox under `/api`, with the same credential as the rest of the [API](/docs/serve/#api). A path that names an agent takes its id or its messaging name. Every route but `GET /api/messaging/status` answers `503` with `{"reason": "mail_unavailable"}` while the hub's mail is unavailable because it failed to start.

| Route | What it does |
|---|---|
| `GET /api/messaging/status` | Returns the [setup check](#check-your-setup) as the hub sees it: `facts`, then `lines`, each with a `level` and a `text`, then `passed`. Its agents are those of every machine, each with `wakeable` and, when it cannot wake, a `reason`. Screening belongs to each session's own machine, so only `caudra message check` reports it |
| `GET /api/agents` | Lists the agents that are not retired, each with its `agent`, `alias`, `revision`, and `conversation` |
| `POST /api/agents` | Creates an agent from `{"alias", "node", "definition"}`. `alias` and `node` are optional |
| `GET /api/agents/<agent>` | Returns one agent |
| `PATCH /api/agents/<agent>` | Replaces the definition from `{"revision", "definition"}`. A `revision` that is no longer current gets `409` with `revision_conflict` |
| `POST /api/agents/<agent>/pause`, `…/resume`, `…/retire` | Changes the agent's lifecycle |
| `POST /api/agents/<agent>/reclaim` | Gives the agent the retired name in `{"alias", "old"}`, where `old` is the id of the retired agent |
| `GET /api/inbox?before=…&limit=…&kinds=…` | Lists inbox items, newest first, 50 a page. Pass the answer's `next` as `before` for the next page. `kinds` is a comma-separated list of `held`, `queue_problem`, `expired`, `dead_lettered`, `approval`, `commission`, `commission_failed`, and `work_review`. The first page lists at most 200 commissions of each kind and 100 work items. Its `more` field counts how many wait past that, by `commission`, `commission_failed`, and `work_review` |
| `POST /api/commissions/<id>/dismiss` | Takes a failed or declined commission out of the inbox. It gets `204`, or `404` with `commission_not_found` when no such commission waits there |
| `GET /api/inbox/events` | Streams an `inbox` event, as server-sent events, each time the inbox changes |
| `GET /api/inbox/<row>/review` | Returns a held message's `text`, `summary`, `revision`, and `token` |
| `POST /api/inbox/work/<work>` | Retries or cancels paused group work from `{"action": "retry"}` or `"cancel"`, with the `revision` its `work` field listed. It gets `404` with `inbox_item_not_found` when no such item exists, and `409` with `stale_review` when the item changed or is no longer paused |
| `POST /api/inbox/<row>/decision` | Sends `{"decision": "approve"}` or `"reject"`, with the review's `token` and `revision`. It gets `404` with `inbox_item_not_found` when the message is no longer held, and `409` with `stale_review` when it changed, `holder_unreachable` when its machine is not linked, or `decision_refused` when that machine's inbound policy refused |

## Webhooks and machine senders

A program that cannot run `caudra`, such as a CI service or a home automation system, can post messages to the hub over HTTP. It needs an ingress token, which [`caudra message tokens`](/docs/cli/#ingress-tokens-from-the-shell) creates on the hub's machine:

```sh
caudra message tokens create --label nightly-ci --to @ci-watcher --topic 'ci.**'
```

In the [web UI](/docs/serve/#web-ui), **Webhooks** in the sidebar's **Settings** menu lists, creates, changes, and revokes the same tokens. It shows a new token's secret and signing key once, in the dialog that creates the token. The menu offers **Webhooks** only while the hub's mail is available.

The token reaches only the messaging names and topic patterns it lists. `POST /mail/send` sends to one name, and `POST /mail/publish` publishes on one topic:

```sh
curl http://localhost:22837/mail/send \
  -H "Authorization: Bearer $CAUDRA_MAIL_TOKEN" \
  -H 'Content-Type: application/json' \
  -d "{\"alias\": \"@ci-watcher\", \"text\": \"Build 1042 failed\", \"request_id\": \"build-1042\", \"timestamp_ms\": $(date +%s000)}"
```

| Field | Meaning |
|---|---|
| `alias` | For `send`, the messaging name, with or without its `@` |
| `topic` | For `publish`, one concrete topic |
| `text` | The message, UTF-8 within 32 KiB |
| `request_id` | A [retry key](#retry-keys), new for each message the token sends |
| `timestamp_ms` | When the request was made, in Unix milliseconds, within 5 minutes of the hub's clock |
| `label` | Optional. The sender name recipients see instead of the token's label, under the same rules as `--from` |

The hub refuses any other field, and a body over 40 KiB. It answers an admitted request with the receipt as JSON: `message_id`, and `recipients` with each one's [delivery status](#delivery-receipts-and-lifetime). A send to a name whose session is not linked waits at the hub, as any other send does. A publication reaches the live sessions subscribed to the topic and queues work for its [consumer groups](#consumer-groups).

A retry with the same `request_id` and the same `alias` or `topic`, `text`, and `label` within 24 hours gets the first receipt, even after the hub restarts, and sends again only as [Retry keys](#retry-keys) describes. The next retry recovers a request that a crash left unfinished and never sends it twice. A retry may carry a new `timestamp_ms` and signature. Each new request counts against the token's limits: 60 requests a minute, 1,000 messages a day, and 32 MiB of text a day by default. `caudra message tokens change` sets other limits, and `--daily-usd` caps what the agent turns the token's messages start may spend in a UTC day.

Recipients see the message as coming from `<label> (webhook)`, with no reply target. A token made with `--policy hold`, the default, has every message held for review. With `--policy accept`, the recipient's [inbound policy](#inbound-policy-and-screening) decides, and `auto` delivers it only once [content screening](/docs/permissions/#screening-received-messages) finds it clean, as it does a script's message. With `--signed`, each request also needs an `X-Caudra-Signature: sha256=<hex>` header, the HMAC-SHA256 of the raw body under the token's signing key. Signed tokens need a hub on Linux or macOS. The hub refuses a request whose `Origin` header names a site it does not admit, so a web page elsewhere cannot post.

A refusal is JSON such as `{"reason": "out_of_scope"}`:

| Status | `reason` | Cause |
|---|---|---|
| `400` | `invalid_request` | The body is not a valid request |
| `400` | `stale_timestamp` | `timestamp_ms` is more than 5 minutes from the hub's clock |
| `403` | `unauthorized` | The token is missing, unknown, or revoked, or the signature does not match |
| `403` | `out_of_scope` | The token does not list that name or a pattern that matches that topic |
| `409` | `request_id_conflict` | The token used this `request_id` for another message. The conflict does not count against the token's limits |
| `409` | `request_in_flight` | The first request with this `request_id` has not finished |
| `409` | `topic_archived` | The hub refuses new posts until you restore the [archived topic](#managed-topics) |
| `413` | `invalid_request` | The body is over 40 KiB |
| `429` | `rate_limited`, `daily_messages`, `daily_bytes` | A limit is spent. `Retry-After` gives the seconds to wait, and the daily limits reset at midnight UTC |
| `503` | `mail_unavailable` | Mail is unavailable on the hub, the hub could not store or route the message, or it holds too many [retry keys](#retry-keys) |

From another machine, post to an address the server answers, as [Ports and addresses](/docs/serve/#ports-and-addresses) describes. With [`caudra connect`](/docs/connect/), a service on the internet can post to the connect address. Each network such a service posts from counts toward the relay's [client network limit](/docs/connect/#abuse-and-limits).

## Stream events to a program

A program such as a dashboard or a bridge to a chat service can follow what happens on the hub over HTTP. It reads a stream of server-sent events and acknowledges each one it handled. The hub keeps its place, so the program resumes after a restart without missing an event. The program needs a subscribe token and a subscription for it, which [`caudra message`](/docs/cli/#event-subscriptions-from-the-shell) creates on the hub's machine:

```sh
caudra message tokens create --label dashboard --subscribe
caudra message subscriptions create mtk_01m74j70wseejvse8rx38arjz7 --topic 'ci.**' --kind commission
```

A subscribe token can only read events. The hub refuses it on `send` and `publish`, and refuses a sending token on the stream, both with `403` `out_of_scope`. A token holds at most 4 subscriptions. A new subscription starts after the newest event.

| Event kind | When the hub writes it |
|---|---|
| `commission` | A [commission](#commissions) was created or changed state. `body` is the whole commission |
| `commission_note` | An assignee reported on a commission, or your guidance reached it |
| `topic` | A message was published on a topic. `body.text` holds at most 8 KiB, and `body.truncated` says when the hub cut it. A [thread](#threads) reply carries `body.thread`, with the `message` and `message_id` of its `root` and `parent` |
| `held` | Mail started waiting for your review |
| `undelivered` | The hub gave up on mail, because it expired or failed too often |

Each `--kind` narrows the subscription to those kinds. `--topic` patterns and `--agent` names together narrow it to the events on a matching topic or about one of those agents. Without filters, the subscription takes every event.

Open the stream with the subscription's id:

```sh
curl -N "http://localhost:22837/mail/stream?subscription=sub_01m74j70wseejvse8rx38arjz7" \
  -H "Authorization: Bearer $CAUDRA_SUBSCRIBE_TOKEN"
```

The stream starts with a `subscribed` event that gives the `generation` and the `acked_seq` it resumes after. Each event that follows has its sequence number as its SSE `id` and its kind as its SSE event name. Its data is JSON with `seq`, `kind`, `generation`, `created_ms`, `topic`, `agent`, `commission`, `chain`, and `body`. When the filter skips the last events the stream read, a `checkpoint` event gives the newest `seq`, so the program can acknowledge past them.

After it handles an event, the program acknowledges it and every event before it:

```sh
curl http://localhost:22837/mail/subscriptions/sub_01m74j70wseejvse8rx38arjz7/ack \
  -H "Authorization: Bearer $CAUDRA_SUBSCRIBE_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"seq": 42, "generation": 3}'
```

The hub answers with the stored `acked_seq`. A stream always resumes after that acknowledgement. The hub ignores `Last-Event-ID`, so an event the program received but never acknowledged comes again. Each new stream raises the subscription's `generation` and ends the stream before it with a `superseded` event. An acknowledgement under an older generation fails, so an old stream cannot move the cursor.

The hub sends at most 256 events past the last acknowledgement, then waits for the next acknowledgement. A hub holds at most 64 open streams, and each stream ends after an hour, so the program opens a new one. Revoking the token or removing the subscription ends the stream.

The hub keeps each event for at least 7 days, and longer until every subscription acknowledged it. It keeps at most 100,000 events and drops the oldest past that cap, acknowledged or not. A stream whose next events were dropped sends `cursor_expired` with `acked_seq`, `floor`, and `generation`, then ends. To go on from the oldest event the hub still holds, acknowledge `floor - 1` under that generation and open a new stream.

| Status | `reason` | Cause |
|---|---|---|
| `400` | `ack_beyond_log` | The acknowledged `seq` is newer than any event |
| `400` | `invalid_filter` | The subscription's filter names an unknown kind, an invalid topic pattern, or an invalid agent |
| `403` | `unauthorized` | The token is missing, unknown, or revoked |
| `403` | `out_of_scope` | The token is not a subscribe token |
| `404` | `subscription_not_found` | The token has no subscription with that id |
| `409` | `stale_generation` | A newer stream took over the subscription |
| `429` | `too_many_streams` | The hub has 64 streams open |
| `503` | `mail_unavailable` | Mail is unavailable on the hub |

## Limits and retention

Each receiving session, each sending session, and the hub set their own limits. A message that passes one can still meet another.

### Delivery receipts and lifetime

| Status | Meaning |
|---|---|
| `queued` | Accepted into the live inbox, not yet delivered to the model |
| `held` | Accepted into the live inbox, waiting for approval or for the receiving session to resume |
| `refused`, `unavailable`, `rate_limited` | Not admitted |
| `unknown` | Delivery may have been accepted before the connection failed, such as a send cut off when the link to the hub closed |

A receipt does not promise a reply or completed work. Do not treat `unknown` as a definite failure and send the same request again under a new identity.

A message that a live session takes at once waits in its inbox only in bounded memory, so closing or replacing the session, exiting, or crashing can discard it. Mail that waited at the hub, as [The hub](#the-hub) describes, stays at the hub until the receiving conversation saves it, so a crash before then delivers it again rather than losing it. Messages already recorded in conversation history follow normal session retention. Reloading or rewinding history never sends them again. The [message history](#message-history) keeps a record of every message, and only topic messages return from it, through catch-up.

Each body is limited to 32 KiB of UTF-8. The inbox admits at most 50 messages across pending, held, and claimed states, with a 1 MiB session ceiling and an 8 MiB process ceiling. A full inbox rejects new messages rather than evicting older ones.

### Retry keys

A retry key makes a send or a publication safe to repeat. Give the same key and the same message again, and the hub returns the first receipt instead of sending a second copy.

| Sender | Key |
|---|---|
| An agent | `key` on `messaging.send` or `messaging.publish`. Without one, Caudra recognizes only a repeat of the same tool call within 5 minutes |
| A script | `caudra message send`, `publish`, or `broadcast` with `--key <key>` |
| A webhook | `request_id` |

A key is 1 to 128 bytes of text with no control characters, and not only whitespace. The hub keeps each sender's keys for 24 hours, across restarts. It refuses a key used again for different text, recipient, or topic, and sends nothing. Use a new key for each new message, such as the build number or the event ID the script acts on.

A retry sends nothing again, with one exception. Within 5 minutes of the first attempt, while the same hub runs, a retry sends again to each recipient whose status is still `unknown`. After that, or once the hub restarts, it returns the stored receipt as it is.

While the first attempt still runs, a retry gets `unavailable` with a reason that says so, and a webhook gets `request_in_flight`. Try again shortly. When a crash interrupts the first attempt, the next retry returns a receipt rebuilt from what the hub recorded, with `unknown` for each recipient it never heard from. When nothing went out, the retry sends the message. Either way the message goes out once.

The hub holds at most 10,000 unexpired keys for one sender and 100,000 in total. Past either limit it refuses a new key with `unavailable` and sends nothing. It never drops a key before its 24 hours end.

### Rate limits and cost

A receiving session admits at most 64 messages per minute in total and 16 per minute from any one sender. A message over either limit gets `rate_limited` and never enters the inbox. A session publishes at most 16 topic or broadcast messages per minute. A publication over that rate is refused before anything is sent, and a retry of an earlier publication does not count. Each publication reaches at most 32 recipients. All windows are rolling. Set the limits in the global `caudra.toml`:

```toml
[agent.messaging]
inbound_per_minute = 64
sender_per_minute = 16
publish_per_minute = 16
max_fanout = 32
```

A project file can lower these limits but cannot raise them.

The hub also limits sends, whatever the sessions set: 64 a minute from one process, 256 a minute from one machine, and 128 a minute to one recipient. A send past one of them gets `rate_limited` with the reason.

The same text from the same sender within one minute gets `refused` as a duplicate. A retry under the message's [retry key](#retry-keys) is not a duplicate and returns the first receipt.

The per-sender limit and the duplicate check follow the sending session rather than its process, so a restarted or resumed session keeps its counts. Each `--from` label of a script counts as one sender across runs.

Two sessions that deliver to each other automatically can keep a conversation going without you. Each accepted message can start a billable model turn. The limits slow such a pair to `sender_per_minute` turns per minute each, and the hub ends the exchange once it passes the [hop limit](#chains-and-budgets). Press Esc in either session to stop it. Cancelling a run, or a run that ends in an error, stops automatic wakes for that session until your next local input. Messages that arrive meanwhile are held. A resumed session keeps this state.

### Retention and backups

The hub keeps everything it holds for messaging in its `caudra.db`: queued mail, commissions, events, ingress tokens, and the [message history](#message-history). A copy of that file, or a [backup](/docs/configuration/#backups) Caudra saved of it, holds all of it, so the mailbox needs no backup of its own.

How long the hub keeps each kind of record:

| Record | Kept |
|---|---|
| Mail queued for a name | 7 days, at most 1,000 for one name and 10,000 in all |
| Records of mail that was delivered or rejected | 30 days, at most 10,000 of each |
| Mail that expired, or that the hub gave up on after 32 delivery attempts | 30 days, at most 1,000 of each, with its text |
| Finished commissions and their notes | 30 days, at most 10,000 |
| Events for the [event stream](#stream-events-to-a-program) | At least 7 days, at most 100,000 |
| A name the hub generated for a requester | 30 days after its session was last seen, unless mail waits for it |
| The [message history](#message-history) | `history_days` and `history_max_messages` |

## Troubleshooting

Start with `caudra message check` on the machine that has the problem, then look for the item in the [inbox](#the-inbox-in-the-web-ui), which names the reason mail waits.

| What you see | What to do |
|---|---|
| `Messaging needs a running hub` | Start `caudra serve` on this machine, or pair it with a hub using `caudra link` |
| `This machine links to several hubs` | Name the hub that holds this machine's mail with `[link] mail_hub` |
| Mail to a persistent agent stays `queued` | Its machine is not linked or paused, more than one process there could open the conversation, the agent is paused or disabled, or it spent a budget. The inbox and `/peers` say which |
| `The hub's owner paused mail` | Run `caudra message resume` on the hub's machine |
| `This messaging name was retired` | Send to another agent, or give the name to one with `caudra agents reclaim` |
| `This messaging name was reclaimed` | Send to the agent that holds the name now, as `@name#agt_…` |
| `Agents passed this chain of messages along more times than the recipient allows` | The chain passed the [hop limit](#chains-and-budgets). Start a new request, or raise the recipient's `max_hops` |
| A receipt reads `unknown` | Read `caudra message log` before you send again, because the message may have arrived |
| Messages arrive `held` | The recipient's [inbound policy](#inbound-policy-and-screening) or content screening holds them. Review them in `/messages` or the inbox |
| A post is refused because its topic is archived | Restore the topic under **Topics** on the [Messaging page](#managed-topics), or post to another topic |
| The Messaging page cannot change a session on another machine | Grant the node `mail:control` as [Change memberships](#change-memberships) describes. The page names the scope that is missing |
