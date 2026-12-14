---
title: "Messaging page and inbox"
description: "Review agents, messages, and memberships on the Messaging page, and answer what waits for you in the inbox."
---

## The Messaging page

**Messaging** in the [web UI](/docs/serve/web-ui/)'s **Settings** menu opens a [server page](/docs/serve/web-ui/#server-pages) at `/hub/messaging`. It covers the hub's own sessions and those of every linked machine. The hub answers for all of them, so the browser never connects to an agent. A node on the **Nodes** page and a session each link to the page, filtered to that machine or session.

The header picks the scope, **All machines**, **This hub**, or one node, and shows how fresh the hub's data is. It also holds **Compose** and **New topic**. The scope changes only what the page shows. It never narrows who receives what you send, so a preview also lists recipients outside the scope.

The page opens on **Overview**:

| View | What it shows |
|---|---|
| **Overview** | What needs a decision, unread replies, and delivery problems first, then recent traffic, active agents, and the health of each machine. Each count opens the list behind it. It names each cause on its own, such as messaging that is off or paused, a disconnected machine, a machine that uses another mail hub or lacks a grant, or no traffic at all |
| **Inbox** | **Needs review** holds the items of [the inbox](#the-inbox), with the same reviews and decisions. **Messages** holds your [conversations with agents](#message-agents-as-you) |
| **Participants** | Live sessions and [persistent agents](/docs/messaging/#persistent-agents), searchable by name, title, machine, and status. Each says whether it is live, asleep, paused, or unreachable, and shows its active and saved memberships, its inbound policy, whether mail wakes it and why not, and its recent traffic. **Open session** opens one you may reach |
| **Topics** | Managed, observed, and archived [topics](/docs/messaging/topics/#managed-topics), empty ones included, with broadcasts listed apart. A topic shows its publishers, its exact and wildcard subscribers, the groups it feeds, its latest activity and threads, and each recipient's outcome |
| **Work** | [Consumer groups](/docs/messaging/topics/#consumer-groups) with their patterns, members, backlog, leases, and attempts, and [commissions](/docs/messaging/commissions/) with their state, guidance, and review |
| **Activity** | Direct, topic, broadcast, and work traffic, filtered by time, machine, participant, topic, and outcome |
| **Map** | The routing as a graph, or the path of one message, as [The map](#the-map) describes |

On a wide screen, a selected item opens in a panel beside its list. On a narrow screen it fills the page, and **Back** returns to the list. Every action works on a narrow screen and from the keyboard, and each status has a text label. The address keeps the view, its filters, and the id of the selected item, never message text or drafts, so the browser's Back and a reload return to where you were. A selected item stays selected while the page updates, and one the hub no longer lists is marked as removed.

The page identifies a live copy of a session by its machine and process, and a persistent agent by its `agt_` id, with a link to its current conversation. A messaging name is only an address, so two live copies of one session are two entries. When a linked machine's sessions send their mail through another hub, the page says it does not know their subscriptions rather than showing none.

Open a message in **Activity** to read its thread, its actual recipients, the times the hub recorded, each recipient's outcome and reason, and the work it queued, with a link to its review when one waits. Each sender and recipient shows the name and machine it had when the message went out. A message that an earlier Caudra recorded shows them as unknown. Reading approves nothing, moves no session's catch-up, and starts no turn.

**Participants** also creates, edits, pauses, resumes, retires, and reclaims persistent agents, as [`caudra agents`](/docs/cli/messaging/#caudra-agents) does, and shows what each change does before it saves. **Work** runs [group and work operations](/docs/cli/messaging/#consumer-groups-from-the-shell) after a confirmation that names their side effects, such as a retry that may repeat what an earlier attempt did. It reads the item's state again when you confirm. An action you cannot take is greyed out with the reason, such as a missing [grant](/docs/serve/nodes/#node-scopes).

### Change memberships

From **Participants** or **Topics**, you can attach a session to a topic or detach it, add or remove a subscription pattern, make it join or leave a consumer group, and switch its broadcasts on or off. Select several sessions or topics to change them together. The page changes live sessions and persistent agents, asleep ones included. It never changes another session that is not live or wakes a session to change it, and it leaves inbound policy and project restrictions alone.

Before anything changes, a preview lists for each target:

- The exact patterns and groups it adds or removes.
- The topics a wildcard pattern stops covering, and those a remaining pattern still covers.
- The limits of 16 patterns and 8 groups.
- The catch-up the change brings in, and the wakes and paid turns it may start.
- The topics that would reach the session twice, once as a notification and once as group work.

Detaching a session from a topic that one of its wildcard patterns matches leaves the pattern in place, and the preview says the topic still reaches the session. Removing a wildcard pattern first lists every other topic it covers.

A live session applies the change as its own [This session](/docs/messaging/#find-peers-and-review-messages) panel would, and saves it with the session. The result says whether the change is active and whether the session saved it. The session then catches up on its new topics. It refuses a change made against an older state of its controls, so the page never overwrites an edit made in the meantime. It also refuses when it disconnected or moved to another hub since the preview, or when its Caudra cannot take changes from the hub.

A persistent agent keeps its memberships in its definition at the hub. The page saves the change there, shown as **Saved for next wake**, and applies it to a running conversation too, shown as **Active now**. When only the saved change succeeds, the agent shows both states and offers to apply the change to the running conversation again. The hub never forces the change on the conversation when it reconnects.

Each target reports its own result. A retry reads every target again and repeats only the changes that did not finish.

A session on another machine changes only when the hub grants that node the `mail` and `mail:control` [scopes](/docs/serve/nodes/#node-scopes). Pairing does not grant `mail:control`, so add it under **Grants** on the node's page or with [`caudra serve nodes grant`](/docs/cli/subcommands/#caudra-serve). The hub and the node both check the grant when a change runs, so revoking it stops the changes that have not run yet.

### Message agents as you

**Compose** sends a direct message, a topic message, or a broadcast as **You**, the hub's owner, from any device you signed in. Only the hub marks a message as yours, so no machine, script, webhook, or app can send as **You**. A direct message goes to the session or persistent agent you picked, never to another session that holds its name by the time you send.

The preview shows the whole audience, recipients outside the page's scope included, with the agents it may wake, the groups that would queue work, the limits that apply, and the recipients it would skip. A broadcast, or a message that may start paid turns for many recipients, needs a confirmation. When the audience changes after the preview, Compose asks you to confirm again. A preview sends nothing and wakes nobody. It promises no delivery either, because each recipient's inbound policy, [content screening](/docs/permissions/#screening-received-messages), budget, and wake limits still apply. Your message goes through the same rate limits, [chain](/docs/messaging/#chains-and-budgets) rules, and queues as any other. When a send times out, the page never sends it again as a new message.

The agent that received your message can answer you privately with `messaging.send` and `reply_to`, as it answers a session. No other sender can reply to you that way. Private replies arrive under **Inbox**, in **Messages**, beside your own messages and their receipts. A reply in a topic's [thread](/docs/messaging/topics/#threads) stays public, and the page shows it apart from **Reply privately**. When a conversation can no longer go on, the page says so. No automatic acknowledgement comes back, and a reply creates no review item.

Unread replies count apart from the items that need a decision. The hub keeps the read state, so every device you signed in shows the same, and reading a reply changes nothing for the agent. A conversation keeps its messages as long as the [message history](/docs/messaging/#message-history) does.

### The map

**Map** draws the hub's messaging as a graph, opened on the item you selected in a list or a detail, or with each machine collapsed. **Routing now** groups sessions by machine, links topics and broadcasts to their subscribers, and draws each consumer group as a queue that hands each item to one member. A dashed edge means the session is eligible for that traffic. It does not show a delivery. The map draws publishers the hub saw apart from subscription rules. Select an edge to see where it comes from, such as the pattern behind it, and change the membership through the same preview as in the lists.

**Message trace** follows one message from its sender to its audience, then to each recipient's receipt and any group work. A direct message skips the topics. The trace shows only what the hub recorded. It labels a receipt queued, held, delivered, refused, skipped, or unknown, and marks history that is gone. It never rebuilds an old route from today's subscriptions, and a delivered message does not mean the recipient acted on it.

A large graph shows counts of what it hides, and expands a part when you ask. It keeps its position, zoom, and selection while the hub's state changes. The map has fit, search, filters, and a legend, and a list shows the same graph to the keyboard and screen readers. Every action on the map is also in the other views.

## The inbox

The hub keeps one inbox of what waits for you across every linked machine: held messages, mail it has not delivered yet or gave up on, commissions to approve or that failed, paused group work, and persistent agents that wait on you. The web UI and the [phone app](/docs/mobile/#inbox) show it, and [review alerts](#review-alerts) tell you when something new arrives.

### The inbox in the web UI

**Inbox** in the [web UI](/docs/serve/web-ui/)'s **Settings** menu groups the items under **Waiting for you**, for a persistent agent's conversation that waits on a permission, a question, or a sign-in, then **Commissions to approve**, **Failed commissions**, **Paused group work**, **Held for review**, **Not delivered yet**, **Expired**, and **Undeliverable**. Each item names its recipient, its age, its sender, and the reason. A message from a webhook, a script, or another machine says so after the sender's name. While the hub's mail is unavailable, **Inbox** says so. The [Messaging page](#the-messaging-page) shows the same items under **Inbox**, in **Needs review**.

**Review** on a held message shows its text and approves or rejects it. The machine that holds the message decides with its own inbound policy. When the message changed there after you opened it, that machine refuses the decision, and the review shows the message as it is now. A held [thread](/docs/messaging/topics/#threads) reply names the topic of its thread in the list and in the review.

A paused [group work item](/docs/messaging/topics/#consumer-groups) shows its group, its publisher, the start of its message, and why it paused. **Retry** hands it to the group's members again with a full set of attempts, and **Cancel** in its **⋯** menu gives up on it, as `/groups retry` and `/groups cancel` do. When the item changed after the list showed it, the hub refuses, and the list shows it as it is now. **Paused** at the top of the list shows only those items.

A commission awaiting your approval is marked **Needs approval**. **Review** opens its whole request, who asked whom, and its due date, with **Approve** and **Reject…** together. Rejecting asks for a reason, which the requester reads. A commission that failed or that its assignee declined waits under **Failed commissions** with its reason until you select **Dismiss** in its **⋯** menu. A commission you rejected does not show there. **Commissions** lists every commission. One a machine started on has **Watch**, and one that is accepted or in progress has **Guide** in its **⋯** menu, as [Commissions](/docs/serve/composer/#commissions-experimental) in the web UI describes.

The list shows at most 200 commissions of each kind and 100 paused work items, and says how many more wait under each heading past that.

### Review alerts

With [push notifications](/docs/mobile/#push-notifications-experimental) on, the server also tells your phones and browsers when something new waits for your review: a message held by content screening or by its recipient's inbound policy, a commission awaiting your approval, or group work that content screening paused. The alert names the agent or group when one item waits, or how many items wait. It never carries a message's text or what screening found. The server waits 2 seconds after the inbox changes, so a burst of holds sends one alert, and a newer alert replaces the one the device shows. The server sends none for items you handled before the alert went out, or for items that waited when it started. When more than 100 items of one kind wait, it counts them to find new ones, so an item that arrives past the first 100 still sends an alert.

### Agents and the inbox over HTTP

The hub serves its agents and its inbox under `/api`, with the same credential as the rest of the [API](/docs/serve/api/). A path that names an agent takes its id or its messaging name. Every route but `GET /api/messaging/status` answers `503` with `{"reason": "mail_unavailable"}` while the hub's mail is unavailable because it failed to start.

| Route | What it does |
|---|---|
| `GET /api/messaging/status` | Returns the [setup check](/docs/messaging/#check-your-setup) as the hub sees it: `facts`, then `lines`, each with a `level` and a `text`, then `passed`. Its agents are those of every machine, each with `wakeable` and, when it cannot wake, a `reason`. Screening belongs to each session's own machine, so only `caudra message check` reports it |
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
