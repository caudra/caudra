---
title: "Topics and consumer groups"
description: "Reach many agents with topics and broadcasts, and share a queue of work items through consumer groups."
---

## Topics and broadcasts

A topic message reaches every live session that subscribes to the topic, and a broadcast every live session that opted in to broadcasts. Long-running agents use them to coordinate, for example when a CI watcher tells the agents on a repository that a build failed. The hub also queues both for subscribed persistent agents that are asleep. A broadcast never reaches or wakes a session that did not opt in.

| Name or pattern | Rule |
| --- | --- |
| Topic | 1 to 8 dot-separated segments within 128 bytes, such as `ci.failures` |
| Segment | Lowercase letters, digits, hyphens, and underscores. Start with a letter or digit. |
| `*` | Matches one segment. `ci.*` matches `ci.failures` but excludes `ci.failures.linux`. |
| Final `**` | Matches one or more segments. `ci.**` matches both examples. |

Subscribe when you start a TUI session:

```sh
caudra --name ci-watcher --topic 'ci.**' --receive-broadcasts
```

| Option or command | Action |
| --- | --- |
| `--topic <pattern>` | Add to existing subscriptions, including on resume. Repeat up to the session limit of 16 patterns. |
| `--receive-broadcasts` | Opt in to broadcasts. |
| `/topics` | Open `Messages` limited to topics. |
| `/topics subscribe <pattern>...` | Add one or more patterns. |
| `/topics unsubscribe <pattern>...` | Remove one or more patterns. |
| `/topics broadcast on\|off` | Opt in or out of broadcasts. |

Only you control subscriptions. You can also use `This session` or `Messages` in the [peer manager](/docs/messaging/#find-peers-and-review-messages), or the [`Agents and topics` page](/docs/messaging/web/#change-memberships). Agents have no subscription tool.

- Sessions save subscriptions immediately with other messaging controls, even before receiving mail, and restore them on resume.
- Forks and new sessions inherit none. Other sessions see changes on their next discovery.

### Publish a message

Agents call `messaging.publish` with a concrete `topic` or `broadcast: true`. Only subscriptions accept wildcards. Publications follow the same inbound policy, permission review, and [rate limits](/docs/messaging/#rate-limits-and-cost) as direct messages.

1. The publisher discovers recipients once. Matching live sessions and subscribed persistent agents form a fixed audience. The hub queues mail for sleeping agents.
2. The publisher sends to at most `max_fanout` destinations and reports the rest as skipped.
3. Each recipient rechecks its subscriptions on arrival and refuses delivery if they no longer match.
4. The receipt gives each recipient's status. A [retry with the same key](/docs/messaging/#retry-keys) can resend only to `unknown` recipients.

The message shows its audience. To answer the publisher alone, use `messaging.send` with `reply_to`. To answer on the topic, use a [thread](#threads).

### Threads

A thread keeps replies on the original topic and includes the author of the first message even after they unsubscribe.

```mermaid
flowchart TD
  A[Session replies] --> B[Original topic]
  B --> C[Current subscribers]
  B --> D[Original author]
  C --> E{Recipient wrote the reply?}
  D --> E
  E -->|yes| F[Skip]
  E -->|no| G{Persistent agent?}
  G -->|yes| H[Queue the reply]
  G -->|no| I[Deliver while live]
```

Call `messaging.publish` with the original topic and the message name as `reply_to`. The permission prompt shows the audience before approval. A reply to a reply stays in the same thread. The recipient sees a `thread` line in the message provenance that names the message that started the thread.

Limits:

- Any topic message can start a thread. The hub refuses published replies to broadcasts and direct messages.
- After 100 replies, the hub refuses more. Publish a new topic message instead.
- Each reply adds a [hop](/docs/messaging/#chains-and-budgets) without creating [group work](#consumer-groups).
- Only sessions can reply in threads. Scripts and webhooks can identify threads through [`caudra message log --json`](/docs/cli/messaging/#caudra-message) and the [event stream](/docs/messaging/programs/#stream-events-to-a-program).

### Managed topics

The hub catalogs managed topics with descriptions. An observed topic is outside the catalog but has a publication or an exact subscription.

On the [`Agents and topics` page](/docs/messaging/web/#the-messaging-page), `New topic` adds a catalog entry and `Topics` lets you adopt observed topics. Wildcard patterns appear separately. Because subscriptions use names, the hub never renames or deletes topics.

- Before archiving, check the page for known affected publishers, subscription patterns, and groups.
- Archiving blocks new posts and thread replies from everyone, including you. The error says that the topic is archived, and the hub records no message and queues no group work.
- History, subscriptions, accepted deliveries, and existing work remain. Retrying an accepted message returns its receipt.
- Restoring admits new posts without resending refused ones.

## Consumer groups

A consumer group turns each message on its topics into one work item, hands the item to a single member, and tracks it until that member's agent reports an outcome. Use a group when several agents share a queue of jobs, such as one fix per failed build.

```mermaid
stateDiagram-v2
  [*] --> pending : published
  pending --> leased : member takes work
  leased --> completed : complete
  leased --> pending : retry or lease expires
  leased --> failed : fail or no attempts left
  leased --> paused : screening, cancellation, or missing outcome
  pending --> paused : pause
  paused --> pending : retry
  failed --> pending : retry
  cancelled --> pending : retry
  pending --> cancelled : cancel
  paused --> cancelled : cancel
  failed --> cancelled : cancel
```

Create a group with [`caudra message group`](/docs/cli/messaging/#consumer-groups-from-the-shell), start a member with `--group`, then publish from another terminal:

```sh
caudra message group create build-fixes --topic ci.failures --concurrency 2
caudra --name fixer-1 --group build-fixes
caudra message publish --topic ci.failures --from nightly-ci "Build 1042 failed on linux"
```

For this [script publication](/docs/messaging/programs/#messages-from-scripts), use `auto` with a clean screening result or set `/messages inbound accept`.

Group rules:

- All projects for your user on this machine share groups and work. The group policy sets topic patterns, concurrency, attempts per item, and unfinished item limits. Members cannot change it. Agents have no tool to create, join, or change groups.
- Only publications after creation count. Each matching group queues one item even if several patterns match. Receipts separate queued items from live recipients. An item still needs a member and an outcome.
- The queue survives without live members. Pausing the group stops assignments and keeps the queue.
- Each group counts once toward `max_fanout`. At most 1,000 items per group and 10,000 overall can remain unfinished. Exceeding either queue limit fails the publication before any session receives it. Pruning keeps messages for unfinished items.

### How a member works on an item

An idle member looks for work and holds one item at a time across all its groups. Each assignment starts a turn that names the group, item, and attempt.

| Condition | Result |
| --- | --- |
| TUI or [headless or ACP session](/docs/headless/#cross-session-messaging) with saved membership | Can take work |
| `--print` or `ReadOnly` | Takes none. A read-only agent cannot report outcomes. |
| Member's own publication | Always skipped |
| [Inbound policy](/docs/messaging/#inbound-policy-and-screening) requires review or refuses | Skipped. Without screening, `auto` leaves script work to `accept` members. |
| [Content screening](/docs/permissions/#screening-received-messages) on | Check before the turn. Under `enforce`, flagged or incomplete checks pause work with a reason. Under `auto`, script work also pauses unless screening finds it clean. |

The agent reports through the `code` tool. Delivery, a reply to the publisher, or ending a turn cannot complete work.

| Call | Result |
| --- | --- |
| `messaging.complete_work(work, { summary })` | Complete with an optional summary. |
| `messaging.retry_work(work, reason)` | Queue another attempt after 5 seconds, then 30 seconds, until attempts run out. |
| `messaging.fail_work(work, reason)` | Mark the item failed. |
| `messaging.work()` | Show current work and items this session paused. |

Each attempt gets a fresh 120-second lease, which the member keeps renewing while its turn runs, including waits for the model, a tool, or your permission review.

- Ending without an outcome pauses the item with `completion required`, so it waits for you rather than going to another member. Pressing `Esc` during the turn also pauses the item.
- A paused item waits for you to retry or cancel it. Until then, the agent that paused it can still report an outcome if you ask it to finish.
- When a member stops renewing, for example because its process crashed, the item returns to the queue once the lease runs out, and that attempt counts. The member can no longer report on the item, and Caudra stops its turn.
- Cancellation, an error, or a lost lease stops new assignments and [automatic wakes](/docs/messaging/#rate-limits-and-cost) for that session until your next local input.

An item runs at least once and sometimes more than once, because an expired attempt can have effects before another member repeats it. Keep group work safe to repeat, or check its effects before you retry it.

### Join and manage groups

Repeat `--group` to add memberships, including on resume. A session saves up to 8 memberships with its messaging controls. A missing group stops startup. Both `--group` and `/groups join` warn when inbound policy skips work.

| Command | Action |
| --- | --- |
| `/groups` | List groups, memberships, skipped queue counts per group, and current work. |
| `/groups join <group>` | Take work from an existing group. |
| `/groups leave <group>` | Stop new assignments and keep the current item. |
| `/groups retry <work>` | Requeue a paused, failed, or cancelled item with all attempts restored. A warning flags previous attempts because effects can repeat. |
| `/groups pause <work>` | Hold a queued item. |
| `/groups cancel <work>` | Cancel a queued, paused, or failed item. |

In the web UI, [Inbox](/docs/messaging/web/#the-inbox-in-the-web-ui) lists paused items for retry or cancellation. On the [`Agents and topics` page](/docs/messaging/web/#the-messaging-page), `Work` shows backlogs, leases, and attempts. You can also [change memberships](/docs/messaging/web/#change-memberships).

Membership and subscription are independent. If a subscriber takes the corresponding group item, it receives the message twice, once as a notification and once as work.
