---
title: "Agent messaging"
description: "Exchange messages and commission work across linked machines. Reach sessions and persistent agents from scripts and webhooks."
---

Main sessions exchange text through a [hub](#the-hub), even in separate terminals or on different machines. Each process must link to the hub. Subagents cannot take part.

| Participant | How it takes part |
| --- | --- |
| Live sessions | TUI tabs, `caudra serve`, `caudra node`, and [headless sessions](/docs/headless/#cross-session-messaging) in `--print` runs, SDK streams, and standalone `caudra acp` |
| [Persistent agents](#persistent-agents) | Sleep while their conversation is closed and wake on mail |
| [Scripts and webhooks](/docs/messaging/programs/) | Send to sessions and persistent agents |
| You | Use the web UI's [`Agents and topics` page](/docs/messaging/web/#the-messaging-page) to follow traffic, message agents, and change subscriptions across machines |

A [hook](/docs/hooks/#events) can react to `message_received` when a message reaches its session. The model still receives the message. To send a message, the hook requests a turn and the model sends it.

## Check your setup

Run `caudra message check` on each machine to find setup problems. Lines start with `ok`, `note`, `warning`, or `error`. Failed checks explain the fix. Any error gives a nonzero exit code.

```text
ok: This machine's link carries mail
ok: Hub: paired hub studio
ok: Agent @release: wakes on mail
warning: No decision engine is configured, so messages are delivered unscreened. Pick one with `caudra decisions use <name>`, or add one with `caudra auth login --decision`
```

The command checks these in order:

1. Whether [link limits](/docs/serve/nodes/#link-limits) allow `mail`.
2. Which local or paired hub holds the mail and whether it answers. With no hub, the check explains how to start or pair one.
3. Whether the hub's owner paused mail.
4. Whether mail wakes each [persistent agent](#persistent-agents) on this machine now.
5. The decision engine for [screening](/docs/permissions/#screening-received-messages). The check warns of unscreened delivery if the engine is missing or `content_screening` is off.
6. Push notifications, for a local hub only.

[`GET /api/messaging/status`](/docs/messaging/web/#agents-and-the-inbox-over-http) gives the hub's view. In the TUI, `/peers` checks on open and refresh, except in tabs attached to another process's session. Above `Sessions` it shows lines other than `ok`, or `Messaging setup: ready` for all `ok`. The TUI skips link limits and push notifications.

## The hub

Start `caudra serve` to run a hub. Each process uses one hub for all messages, including those between sessions on the same machine.

```mermaid
flowchart TD
  A{mail_hub set under link?} -->|yes| B[Use the named hub]
  A -->|no| C{Local server running?}
  C -->|yes| D[Use the local server]
  C -->|no| E{Paired hubs linked?}
  E -->|one| F[Use the paired hub]
  E -->|several| G[Set mail_hub to enable messaging]
  E -->|none| H[Start or pair a hub]
```

- Set `[link] mail_hub` to a hub ID or label. If the choice is ambiguous, the process logs which key to set and skips messaging.
- Without an explicit choice, the TUI and `caudra node` switch to the local server when it starts and back to the paired hub when it stops.
- Caudra never starts a hub automatically. Without one, sends fail and `/peers` shows `Messaging needs a running hub`.

[Pair and link](/docs/serve/nodes/) other machines to the same hub. Their links need the `mail` service, on by default in [link limits](/docs/serve/nodes/#link-limits). Pairing grants the node both [scopes](/docs/serve/nodes/#node-scopes), `mail` for messages and `mail:wake` to wake persistent agents.

For remote messages, the transcript, peer manager, and model show the machine name verified by the hub. The [`auto` policy](#inbound-policy-and-screening) treats local and remote sessions alike.

### Delivery without a live session

The address determines whether mail can [wait at the hub](#retention-and-backups). A name belongs to the first machine to use it.

| Address | When the session is offline |
| --- | --- |
| [Chosen name](#messaging-names) or [persistent agent](#persistent-agents) | The sender gets `queued`. The hub delivers when the session links again. |
| Derived name | The hub replies `No live session has this messaging name`. Only [commission outcomes](/docs/messaging/commissions/) and [messages to a session ID](/docs/messaging/programs/#notify-the-session-that-started-a-script) wait for that session. |
| Word target | Delivery needs a live recipient. |
| Topic or broadcast | Ordinary sessions must be live. The hub can [queue publications](/docs/messaging/topics/#publish-a-message) for subscribed persistent agents. |

On the hub's machine, `caudra message pause` stops queued deliveries and agent wakes. The hub keeps queueing mail, and senders read `The hub's owner paused mail; the hub delivers it once they resume`. Run `caudra message resume` to deliver waiting mail.

## Messaging names

Address a live session by its unique messaging name, such as `@peer_fix-login-bug`. After `peer_`, use 1 to 32 lowercase letters, digits, and single hyphens. You can omit `peer_` wherever you type a name. `@fix-login-bug`, `--name fix-login-bug`, and `--to fix-login-bug` all identify the same name.

Caudra derives a name in stages:

1. Before the session has a title, Caudra uses the worktree name, such as `@peer_payments` for `payments`.
2. After the first run with a real title, Caudra drops filler words and keeps up to 24 characters. "Fix the login bug" becomes `@peer_fix-login-bug`.
3. The session saves the name across resumes. `/rename` and later titles change only the title.

Exceptions:

- If another session holds the name, even on another machine, Caudra adds a number, as in `@peer_fix-login-bug-2`. Waiting mail for a previous holder also reserves the name.
- If neither title nor worktree gives a usable name, Caudra derives three words from the session ID, such as `@peer_calm-proud-otter`.
- A fork uses its own title. Opening a session twice gives the second copy another derived name.

### Choose a name for a role

Start a TUI session with `caudra --name ci-watcher` to keep a role reachable across replacement sessions. A new session also takes `ci-watcher` as its title.

Agents use `@peer_ci-watcher` in `messaging.send`. Scripts use `caudra message send --to ci-watcher`. Each send looks up the current holder.

Only one live session can hold a name. A session saves its chosen name even before receiving mail and retries it on every resume.

| When another session holds the name | Result |
| --- | --- |
| Startup with `--name` | Startup fails. The error identifies the holder if discovery finds it. |
| Resume in the holder's process | The session warns and uses a derived name. `This session` in the peer manager lists both names. |
| Resume in another process | The process logs a warning. The hub lists the session without a name under its word-based target. |
| Move to another [space](/docs/spaces/) | The session gets the name with a number, as in `@peer_ci-watcher-2`, and keeps its waiting mail. |

## Messaging and spaces

Once you have a second [space](/docs/spaces/), sessions and agents reach only what belongs to their own space or is [shared with it](/docs/spaces/#share-something-with-another-space). A broadcast reaches the sessions of the space it was sent from. A sender gets the same answer for a hidden name as for a name nobody holds.

| Thing | What applies |
| --- | --- |
| Names | A name is unique within its space. Two spaces can each have an agent `@release` and a topic `builds`. |
| Persistent agents | An agent belongs to the space of the project it works in. Once it has had a conversation, it [moves along](#agents-of-a-moved-project) with that project. |
| Topics | A shared topic keeps its name. When `Acme` shares `builds` with `Client`, agents in `Client` that publish to `builds` reach the topic of `Acme`. |
| Ingress tokens | A [webhook](/docs/messaging/programs/#webhooks-and-machine-senders) reaches only the space of its token. A new token belongs to the open space in the web UI or to `General` from the command line unless you pass `--space`. |

You see the messages of every space. To name an agent, a topic or a consumer group outside `General`, put its space first, as in `Acme/release`. For an agent, the name alone is enough while no other space uses it.

Once you have a second space, `caudra message` in an agent's shell sends only to what the space of that agent reaches. The commands that read or manage messaging are refused there, because they show every space.

### Agents of a moved project

When you move a project to another [space](/docs/spaces/), its [persistent agents](#persistent-agents) move along, except in these cases:

- An agent that never had a conversation stays in the old space and cannot wake. Its mail waits until you run `caudra space move agent <ID> <SPACE>`.
- If the new space already has an agent of that name, the project cannot move until you retire one of the two. An agent on a linked machine moves anyway and gets a number, as in `@release-2`.

## Persistent agents

A persistent agent keeps a role reachable even when its conversation is closed. Mail to its name wakes the conversation on one machine.

```mermaid
sequenceDiagram
  participant S as Sender
  participant H as Hub
  participant M as Pinned machine
  participant C as Conversation
  S->>H: Send to the agent name
  H-->>S: queued
  H->>M: Wake the agent
  M->>C: Create or reopen in the working directory
  H->>C: Deliver to the inbox
```

For example, create a release agent on the hub's machine with [`caudra agents`](/docs/cli/messaging/#caudra-agents) or under `Agents` on the [`Agents and topics` page](/docs/messaging/web/#the-messaging-page):

```sh
caudra agents create --alias release --cwd /home/me/src/app
```

| Setting | Default or limit |
| --- | --- |
| Machine | The hub's machine unless `--node` names a [paired node](/docs/serve/nodes/) |
| Persistent agents | 256 per hub |
| `--max-concurrent` | One wake at a time |
| `--per-hour` | 60 wakes per hour |

The hub assigns a permanent ID, such as `agt_01m7c3q9v0e5k8s2t4w6y8z0ab`. Another agent, fork, or replacement session cannot inherit it.

- The first wake creates the conversation in `--cwd`. Later wakes reopen it with its saved model. It stays open until you stop it.
- Each wake applies the current definition's inbound policy, permission ceiling, and [limits](/docs/spaces/limits/#limit-one-persistent-agent). The limits also hold when you open the conversation yourself. Mail goes through normal review, never as a prompt. Held messages survive process restarts.
- `caudra agents retire` permanently retires the agent. Mail fails with `This messaging name was retired`.
- To reuse the name, run `caudra agents reclaim` with both IDs. Senders must include the new ID as `@name#agt_…`. The hub still refuses plain `@name`.

### When a persistent agent stays asleep

Discovery in `/peers` and `messaging.sessions()` lists up to 128 entries, live sessions first. Agents without open conversations appear as `asleep`, with their wake eligibility and any reason mail must wait.

Only the server or `caudra node` on the pinned machine can open the conversation, subject to [link policy](/docs/serve/nodes/). A TUI cannot open it for the hub. Mail stays queued and the [inbox](/docs/messaging/web/#the-inbox-in-the-web-ui) explains why when:

- The machine is not linked or is paused.
- More than one process could open the conversation.
- The process is paused or `--cwd` falls outside its roots.
- The process refuses new sessions on the first wake.
- The agent is paused or disabled.
- The [space](/docs/spaces/) of the agent is paused, or has spent the budget that pays for the model in the agent's definition. The mail goes out once the space can work again.

Mail that waits for 7 days [expires](#retention-and-backups), whatever holds it. If the agent should still get it, send it again.

### Chains and budgets

A message from you, a script, or a webhook starts a chain of agent turns. Each message an agent sends while handling the chain adds one hop. The hub refuses a message more than 8 hops from its chain's start, so two agents cannot pass work back and forth without end. A persistent agent's `max_hops` sets its own limit.

Set `budget` on an agent definition through [`PATCH /api/agents/<agent>`](/docs/messaging/web/#agents-and-the-inbox-over-http).

| Field | Limit | When reached |
| --- | --- | --- |
| `daily_usd` | Agent spend per UTC day at list price | Mail waits at the hub until the next UTC day. The [inbox](/docs/messaging/web/#the-inbox-in-the-web-ui) shows why. |
| `chain_usd` | Spend across all agents the chain wakes | The hub refuses further messages on the chain. |
| `chain_turns` | Turns the chain can start, even for models without a price | The hub refuses further messages on the chain. |
| `max_hops` | Distance from the start to this agent, 1 to 64, 8 by default | The hub refuses messages beyond this distance. |

An [ingress token](/docs/messaging/programs/#webhooks-and-machine-senders) can also cap spending on the chains it starts with `--daily-usd`.

## Find peers and review messages

Open the peer manager to find recipients, review held mail, or browse history. Check [inbound policy and screening](#inbound-policy-and-screening) before allowing automatic delivery.

| Command | View | Key in the manager |
| --- | --- | --- |
| `/peers` | `Sessions` lists eligible peers linked to your hub. Select a row to inspect the name, workspace, activity, policy, subscriptions, and broadcast setting. | `1` |
| `/messages` | `Held messages` lists mail awaiting review or session resume, with its audience. A message from a script shows its label marked as a script and has no reply target to copy. | `2` |
| `/topics` | `Messages` shows [history](#browse-the-message-history) limited to topics. | `3` shows all channels |

| Key | Action |
| --- | --- |
| `Ctrl+R` | Refresh without blocking. On failure, keep the previous snapshot and show the error. |
| `Ctrl+Y` | Copy `@name` or an unnamed peer's word-based target. |
| `/`, then `Enter` | Filter the list, then leave filter editing. `Sessions` also matches names and subscriptions. |
| `Tab` | Switch between list and details. Narrow terminals show one pane at a time. |
| `Esc` | Back out before closing. |

Review one message at a time:

1. In `Held messages`, press `Enter` on a message and read the literal text.
2. Press `y` to approve once or `n` to review rejection. Rejection removes the message from the live inbox.

`/messages approve <id>` and `/messages reject <id>` also require an open review of that message. Review again after a mode, workspace, or policy change. Browsing, filtering, and refreshing grant no approval.

If the session is idle, peer-triggered turns wait until you close the manager, regardless of view. Running work still takes messages at safe boundaries. Opening or closing the manager never resumes cancelled work.

### Change this session's settings {#change-this-sessions-settings}

Press `p` outside filter editing in the [peer manager](#find-peers-and-review-messages) to open `This session`. The messaging name is read-only. `Tab` and `Shift+Tab` move between controls for this session only.

| Setting | Action |
| --- | --- |
| Inbound policy | Select a policy and press `a`, or use `/messages inbound auto\|accept\|hold\|refuse`. Project restrictions still apply. Confirm a less restrictive policy in the panel because it can release held mail and start billable turns. |
| Subscribe | Enter one or more patterns and press `Enter`. Invalid patterns stay in the field with the reason. |
| Unsubscribe | Press `Enter` on a subscribed pattern. |
| Broadcasts | Press `Enter` to switch them on or off. |

### Ask an agent to send a message

Ask the agent to find a session and send it a message through the [`code`](/docs/code/#modules) tool's `messaging` module.

| Call | Use |
| --- | --- |
| `messaging.sessions()` | Discover session labels, [names](#messaging-names), subscriptions, workspaces, and availability without transcript previews. `self` gives the agent's own name. |
| `messaging.send` | Address a peer by the name in discovery or incoming mail. A title need not be unique. |
| `messaging.publish` | Reach many sessions through [topics and broadcasts](/docs/messaging/topics/#topics-and-broadcasts). |
| `messaging.read` | Read [earlier messages](#message-history). |

Agents never send a test message to discover a name or check delivery.

- Unnamed peers, including older builds, get word-based targets tied to the current live registration. Discover again after restarting or replacing the session.
- Message names use `pmsg_` and generated words, as in `pmsg_quiet-amber-otter`. `/messages` uses these names for approval and rejection.
- A live session remembers up to 4,096 targets and 3,072 message names. Past that, it forgets the least recently used ones, except those its inbox still cites.
- A forgotten target or message name is refused as unknown and never passes to another session or message. Discover again or send without replying to the old message.

### How agents handle messages

Accepted messages reach agents at safe run boundaries and can wake eligible idle TUI sessions for billable turns unless [quiet](#quiet-messages). Delivery respects cancellation, permission review, and rate limits. It never interrupts a running tool.

The transcript keeps send receipts and received messages. Each card shows the sender, audience, and message name above the literal text. Caudra asks the agent to answer or act on the sender's request within your instructions, its mode, and its [permissions](/docs/permissions/#cross-session-messages).

- Reply to sessions with `messaging.send`.
- Answer scripts in the agent's own response because scripts cannot receive replies.
- Reply to topics and broadcasts only on request. Skip replies that only acknowledge or thank the sender.

## Messages from scripts

Use [`caudra message`](/docs/messaging/programs/) to send and read mail from a shell, CI job, or git hook.

## Inbound policy and screening

Each recipient sets its inbound policy with `/messages inbound`, `inbound` under `[agent.messaging]`, or `--inbound` for a persistent agent.

| Policy | Delivery |
| --- | --- |
| `auto` (default) | Automatic from any session linked to your hub. Scripts and webhooks need a clean screening result or your review. |
| `accept` | Automatic from any sender. |
| `hold` | Requires approval except for outcomes of commissions the session requested. Approve [commission requests](/docs/messaging/commissions/) to persistent agents at the hub. |
| `refuse` | Refuses all messages. |

With a decision endpoint and `content_screening` on, the receiving machine screens messages before the session sees them. This includes direct and topic mail, group work, commission requests, reports, outcomes, and requester guidance. Under `enforce`, flagged or incompletely checked messages wait for review regardless of policy. See [Agent messages](/docs/permissions/#cross-session-messages) for trust assumptions and [Screening received messages](/docs/permissions/#screening-received-messages) for the rules.

### Quiet messages

Mark a status note quiet to file it in [history](#message-history) without a turn or transcript entry.

| Sender | Setting |
| --- | --- |
| `messaging.send` or `messaging.publish` | `quiet: true` |
| `caudra message` | `--quiet` |
| [Webhook](/docs/messaging/programs/#webhooks-and-machine-senders) | `"quiet": true` |

Hooks still see quiet mail. Read it in `Messages`, the web UI, or `caudra message log`. The sender gets `delivered` with `Filed in message history without a turn, because its sender marked it quiet`.

Normal inbound policy and screening apply. Approving a held quiet message starts a turn.

## Topics and broadcasts

A [topic message](/docs/messaging/topics/) reaches every live session that subscribes to the topic, and a broadcast every live session that opted in. The hub queues both for subscribed persistent agents that are asleep.

## Message history

The hub records direct messages, topic messages, and broadcasts from sessions and scripts before sending. If recording fails, nobody receives the message.

Each record shows the sender, audience, text, and each recipient's outcome as it changes from queued or held to delivered, rejected, or dropped. Linked sessions share this history across projects. Only the hub's user can read the history file in its [state directory](/docs/configuration/#directory-layout).

History alone cannot deliver mail to offline recipients. Only topic messages return through catch-up.

### Catch up on topics

A session checks for unseen topic messages when it registers, changes subscriptions, or starts a turn.

- Catch-up takes the newest unseen thread starter per subscribed topic, up to 16 messages. It skips replies.
- Messages join the next turn without starting one. Normal [inbound policy](#inbound-policy-and-screening) applies, including `Held messages` for review.
- A message counts as seen once the conversation takes it in or you reject it.

### Read history as an agent

`messaging.read` reads topic and broadcast history without waking sessions or changing catch-up. It excludes direct messages.

| Arguments | Result |
| --- | --- |
| None | Stored topics with counts and latest activity |
| Topic or subscription pattern | Thread starters with reply counts |
| `broadcast: true` | Broadcasts |
| `thread` with any message name in a thread | The starter and replies |

Message pages list up to 50 entries, newest first. Use the returned `before` value when older entries remain. Each `message` name works as `reply_to` in `messaging.publish`.

| Inbound policy | Access |
| --- | --- |
| `accept` | All matching messages |
| `auto` | Text from automatically accepted senders only. Other messages count as withheld. |
| `hold`, `refuse` | An error |

### Limit message history

Set shared history limits only in the hub's global `caudra.toml`. A project file with either key fails to load.

```toml
[agent.messaging]
history_days = 30
history_max_messages = 50000
```

The hub removes messages in this order:

1. Messages older than `history_days`, except the newest on each topic.
2. The oldest messages beyond `history_max_messages`.

The hub removes a thread whole, judged by the age of its newest message, so keeping a topic's newest message keeps its entire thread.

## Browse the message history

`Messages` in the [peer manager](#find-peers-and-review-messages) lists all stored topics, broadcasts, and this session's direct conversations by latest activity. `/topics` limits the list to topics.

Rows show counts, latest activity, and exact or wildcard subscriptions. Direct conversations identify peers by messaging name or title, never session ID.

| Key | Action |
| --- | --- |
| `3` | Show all channels. |
| `Enter` | Open a channel or marked thread, newest message at the bottom. |
| `o` | Load older messages above the current ones. |
| `Ctrl+R` | Reload the list and open channel. |
| `t` | In a topic, mark the lowest visible message with replies, then the next older one. |
| `T` | Mark from the highest visible message toward newer ones. |
| `Esc` | Return from a thread with the selection and loaded messages intact. |
| `s` | Toggle an exact subscription or, on `Broadcast`, toggle broadcasts. For wildcard-only matches, edit the pattern in [This session](#change-this-sessions-settings). |

- Messages show sender, time, audience, and recipient outcomes. Scripts carry a mark. Recipients show the messaging names they held.
- Topics show thread starters and reply counts. A thread shows the starter and every reply. Both readers follow arrivals when you view the newest message.
- The view updates automatically. Only you read it, so inbound policy hides nothing. Browsing leaves approvals and catch-up unchanged.

## Consumer groups

A [consumer group](/docs/messaging/topics/#consumer-groups) assigns each topic message as one work item to one member.

## Commissions

A [commission](/docs/messaging/commissions/) requests work from another agent by messaging name and tracks it to completion.

## Agents and topics in the web UI {#the-messaging-page}

Open [`Agents and topics`](/docs/messaging/web/) in the web UI sidebar. If you use spaces, choose `All spaces` for sessions on the hub and every linked machine.

## The inbox

The hub's [inbox](/docs/messaging/web/#the-inbox) collects what needs your attention across linked machines.

## Webhooks and machine senders

Programs without `caudra` can [post messages over HTTP](/docs/messaging/programs/#webhooks-and-machine-senders) with an ingress token.

## Stream events to a program

Programs can follow hub activity through [server-sent events](/docs/messaging/programs/#stream-events-to-a-program).

## Limits and retention

A message must pass the limits of the sender, hub, and recipient.

### Delivery receipts and lifetime

A receipt reports delivery status without promising a reply or completed work.

| Status | Meaning |
| --- | --- |
| `queued` | Waiting at the hub or in the live inbox before model delivery |
| `held` | In the live inbox awaiting approval or session resume |
| `refused`, `unavailable`, `rate_limited` | Not admitted |
| `unknown` | The connection failed, possibly after acceptance. Keep the same [retry key](#retry-keys). |

- Closing or replacing a session, exiting, or crashing can lose mail waiting only in a live inbox.
- Mail queued at the hub stays there until the conversation saves it. A crash before that causes redelivery.
- Saved messages follow session retention. Reloading or rewinding never resends them. [Message history](#message-history) keeps a separate record.

A full inbox rejects new messages without evicting old ones.

| Limit | Maximum |
| --- | --- |
| UTF-8 body | 32 KiB |
| Pending, held, and claimed messages combined | 50 per inbox |
| Inbox size | 1 MiB per session, 8 MiB per process |

### Retry keys

Repeat a send or publication with the same key and message to recover the first receipt without duplicating delivery.

```mermaid
flowchart TD
  A{First attempt still running?} -->|yes| B[Try again shortly]
  A -->|no| C{Anything sent?}
  C -->|no| D[Send the message]
  C -->|yes| E{Same hub run and within 5 minutes?}
  E -->|yes| F[Retry only unknown recipients]
  E -->|no| G[Return stored receipt]
```

| Sender | Key |
| --- | --- |
| Agent | `key` on `messaging.send` or `messaging.publish`. Without it, Caudra recognizes only repeats of the same tool call within 5 minutes. |
| Script | `--key <key>` on `caudra message send`, `publish`, or `broadcast` |
| Webhook | `request_id` |

- Use a new key per message, such as a build number or event ID. Use 1 to 128 bytes of text without control characters or whitespace alone.
- Reusing a key with different text, recipient, or topic fails without sending.
- An unfinished attempt returns `unavailable` with the reason, or `request_in_flight` for webhooks.
- After a crash, the receipt marks missing responses `unknown`. If nothing went out, the retry sends once.
- The hub keeps each sender's keys for 24 hours across restarts. At 10,000 unexpired keys per sender or 100,000 overall, it refuses new keys with `unavailable` without sending or dropping old keys.

### Rate limits and cost

Set session limits under `[agent.messaging]` in the global `caudra.toml`. Projects can only lower them. All minute windows roll.

| Key | Default | Scope |
| --- | --- | --- |
| `inbound_per_minute` | 64 | Messages received per session per minute |
| `sender_per_minute` | 16 | Messages received from one sender per session per minute |
| `publish_per_minute` | 16 | Topic messages and broadcasts per session per minute, excluding retries |
| `max_fanout` | 32 | Recipients per publication |

The hub also allows at most 64 sends per process, 256 per machine, and 128 to one recipient per minute, regardless of session settings.

- Excess inbound mail gets `rate_limited` before admission. The hub includes a reason for its own `rate_limited` receipts. Excess publications fail before sending.
- Repeated text from one sender within a minute gets `refused` as a duplicate. [Retry keys](#retry-keys) recover the original receipt instead.
- Counts and duplicate checks follow the sending session across restarts and resumes. Each script `--from` label counts as one sender across runs.

Two sessions with automatic delivery can keep starting billable turns for each other, up to `sender_per_minute` turns per minute each. The hub stops the exchange at the [hop limit](#chains-and-budgets). Press `Esc` in either session to stop it sooner. Cancellation or an error suspends automatic wakes and holds incoming messages until your next local input, even across resumes.

### Retention and backups

The hub's `caudra.db` holds messaging records and ingress tokens. Copying that file or using a Caudra [backup](/docs/configuration/#backups) covers the mailbox too.

| Record | Kept |
| --- | --- |
| Mail queued for a name | 7 days, at most 1,000 per name and 10,000 overall |
| Delivered or rejected mail records | 30 days, at most 10,000 of each |
| Expired mail or mail abandoned after 32 attempts | 30 days, at most 1,000 of each, including text |
| Finished commissions and notes | 30 days, at most 10,000 |
| [Stream events](/docs/messaging/programs/#stream-events-to-a-program) | At least 7 days, at most 100,000 |
| Hub-generated requester name | 30 days after the hub last saw the session, unless mail waits for it |
| [Message history](#limit-message-history) | `history_days` and `history_max_messages` |

## Troubleshooting

Run `caudra message check` on the affected machine. Check the [inbox](/docs/messaging/web/#the-inbox-in-the-web-ui) for the reason mail waits.

| What you see | What to do |
| --- | --- |
| `Messaging needs a running hub` | Start `caudra serve` locally or pair with a hub using `caudra link`. |
| `This machine links to several hubs` | Set `[link] mail_hub` to the hub that holds this machine's mail. |
| Persistent agent mail stays `queued` | Check `/peers` for [wake restrictions](#when-a-persistent-agent-stays-asleep) and the inbox for [spent budgets](#chains-and-budgets). |
| `The recipient's machine takes no mail now` | Do what the rest of the message says. The machine does not apply the [spaces of its hub](/docs/spaces/#spaces-on-linked-machines) yet. |
| `The hub's owner paused mail` | Run `caudra message resume` on the hub's machine. |
| `This messaging name was retired` | Pick another agent or run `caudra agents reclaim`. |
| `This messaging name was reclaimed` | Address the current holder as `@name#agt_…`. |
| `Agents passed this chain of messages along more times than the recipient allows` | Start a new request or raise the recipient's `max_hops`. |
| `unknown` | Read `caudra message log` before retrying. The message may have arrived. |
| `held` | Review mail held by [policy or screening](#inbound-policy-and-screening) in `/messages` or the inbox. |
| Archived topic refuses posts | Restore it under [Topics](/docs/messaging/topics/#managed-topics) or post elsewhere. |
| `Agents and topics` cannot change a remote session | Grant the missing `mail:control` scope shown on the page. See [Change memberships](/docs/messaging/web/#change-memberships). |
