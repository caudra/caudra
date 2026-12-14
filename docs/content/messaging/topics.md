---
title: "Topics and consumer groups"
description: "Reach many agents with topics and broadcasts, and share a queue of work items through consumer groups."
---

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

Only you control subscriptions, in the session or on the [Messaging page](/docs/messaging/web/#change-memberships), and agents have no tool to change them. The session saves them with its other messaging controls and restores them when you resume it. A subscription is saved right away, even in a session with no messages yet. Forks and new sessions start without any. Other sessions see a change the next time they discover peers.

Agents publish with `messaging.publish`, giving either a concrete `topic` or `broadcast: true`. Wildcards belong only in subscriptions. A session that has not opted in to broadcasts never receives one, so a broadcast cannot wake it.

The publisher discovers live sessions once and keeps the matching ones as the fixed recipient set. It sends to at most `max_fanout` of them and reports the rest as skipped. Each recipient checks its own subscriptions again on arrival and refuses the message as not subscribed when they no longer match. The receipt lists every recipient with its own status. A retry under the same [retry key](/docs/messaging/#retry-keys) sends again only to recipients whose status is `unknown`.

The recipient sees the audience in the message provenance. It answers in one of two ways. `messaging.send` with `reply_to` answers the publisher alone, as a direct message between the two sessions. `messaging.publish` with `reply_to` and the same topic answers in the message's [thread](#threads), where every subscriber reads it. Published messages pass the same inbound policy, permission review, and rate limits as direct messages.

### Threads

Every topic message can start a thread. A session replies in it with `messaging.publish`, giving the topic and the name of the message it answers as `reply_to`. The topic must be the one the answered message went to, so the permission prompt shows the audience before you approve. A reply to a reply joins the same thread. A broadcast or a direct message has no thread, and the hub refuses a published reply to one.

A thread reply goes to every live session and persistent agent that subscribes to the topic when the reply is sent. It also goes to the author of the thread's first message, even one that no longer subscribes. A persistent agent gets it in its queue, and any other session gets it while that session is live. The session that wrote the reply never receives it. The recipient sees a `thread` line in the message provenance that names the message that started the thread. A thread holds at most 100 replies. The hub refuses a reply past that, and the agent publishes a new message on the topic instead.

A thread reply reaches the sessions on the topic but queues no work in the topic's [consumer groups](#consumer-groups). It is one hop further along its [chain](/docs/messaging/#chains-and-budgets), like any other message an agent sends. Sessions reply in threads. Scripts and webhooks cannot, but [`caudra message log --json`](/docs/cli/messaging/#caudra-message) and the [event stream](/docs/messaging/programs/#stream-events-to-a-program) show the thread of every reply.

### Managed topics

The hub keeps a catalog of managed topics, each with a description. A topic outside the catalog that someone published to or subscribes to by its exact name is observed. **New topic** on the [Messaging page](/docs/messaging/web/#the-messaging-page) adds a topic to the catalog, and **Topics** there adopts an observed one. Sessions subscribe by name, so the hub never renames or deletes a topic. The page lists wildcard patterns apart from topics.

Archiving a topic makes the hub refuse every new post to it, thread replies included, from any sender, you too. The hub refuses before it records the message or queues group work, and the error says that the topic is archived. Archiving keeps the topic's history and its subscriptions, and cancels no delivery or work the hub accepted before. A retry of a message the hub accepted before returns that message's receipt. Restoring the topic admits new posts again and sends nothing that the hub refused meanwhile. Before you archive, the page lists the publishers, subscription patterns, and groups that the hub knows the archive affects.

## Consumer groups

A topic message reaches every subscriber. A consumer group instead turns each message on its topics into one work item, hands the item to a single member, and tracks it until that member's agent reports an outcome. Use a group when several agents share a queue of jobs, such as one fix per failed build.

Create the group with [`caudra message group`](/docs/cli/messaging/#consumer-groups-from-the-shell), then start the sessions that should take its work with `--group`:

```sh
caudra message group create build-fixes --topic ci.failures --concurrency 2
caudra --name fixer-1 --group build-fixes
caudra message publish --topic ci.failures --from nightly-ci "Build 1042 failed on linux"
```

A member takes work from a script publication like this one under the `accept` inbound policy, which `/messages inbound accept` sets, or under `auto` once [content screening](/docs/permissions/#screening-received-messages) finds it clean. See [Messages from scripts](/docs/messaging/programs/#messages-from-scripts). Joining with `--group` or `/groups join` warns when the session's policy skips some work, and `/groups` counts the queued items it skips in each group.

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

A live member looks for work while it idles and holds one item at a time across all its groups. Members are TUI sessions, and [headless and ACP sessions](/docs/headless/#cross-session-messaging) opened with saved memberships. A member takes only an item whose message its [inbound policy](/docs/messaging/#inbound-policy-and-screening) would deliver automatically, so under `auto` it leaves script publications to members with `accept` unless it screens them. With [content screening](/docs/permissions/#screening-received-messages) on, the member screens the item before its turn starts. Under `enforce`, an item that screening flags or could not check in full is paused for you, as is script work under `auto` that screening does not find clean, with a notice that names the reason. A member never takes an item from its own publication, and a ReadOnly session takes none because its agent cannot report an outcome. The item starts a turn of its own as a work assignment that names the group, the work item, and the attempt. A `--print` run never takes work.

The member holds a 120-second lease on the item and renews it every 20 seconds while its turn runs, including waits for the model, a tool, or your permission review. The agent reports the outcome from the `code` tool:

| Call | Result |
|---|---|
| `messaging.complete_work(work, { summary })` | The item is done, with an optional summary |
| `messaging.retry_work(work, reason)` | The attempt failed, and another attempt may succeed. The item returns to the queue after 5 seconds, then 30, until its attempts run out |
| `messaging.fail_work(work, reason)` | The item failed for good |
| `messaging.work()` | Shows the item this session works on and the items it paused |

A reply to the publisher, a finished turn, or a delivered message never completes an item. A turn that ends without an outcome pauses the item with `completion required`, so the item waits for you rather than going to another member. When you press Esc during the turn, Caudra records the pause before the cancellation reaches the turn. Cancelling a run, or a run that ends in an error, also stops the session from taking work until your next local input, as it stops [automatic wakes](/docs/messaging/#rate-limits-and-cost). A paused item stays paused until you retry or cancel it. Until then, the agent that paused it can still report its outcome, for example after you ask it to finish.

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

Retrying an item can repeat effects of its earlier attempts, so `/groups retry` warns when the item already ran. The web UI's [Inbox](/docs/messaging/web/#the-inbox-in-the-web-ui) also lists paused items, and retries or cancels them. **Work** on the [Messaging page](/docs/messaging/web/#the-messaging-page) shows each group's backlog, leases, and attempts, and the page changes a session's groups as [Change memberships](/docs/messaging/web/#change-memberships) describes. Membership is separate from subscriptions. A session that subscribes to a topic and also belongs to a group on it receives each message twice, once as a notification and once as work.

Each group counts as one of a publication's `max_fanout` destinations. A group holds at most 1,000 unfinished items, and all groups together hold at most 10,000. A publication that would exceed either limit fails before any session receives it. Pruning never removes the message of an unfinished item.
