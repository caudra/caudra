---
title: "Agents, topics and inbox"
description: "Manage agents and subscriptions across machines, send messages, and review items in the hub's inbox."
---

## Agents and topics in the web UI {#the-messaging-page}

Open `Agents and topics` in the [web UI](/docs/serve/web-ui/) sidebar. With only `General`, the page opens on `Overview` at `/hub/messaging`.

If you use [spaces](/docs/spaces/web/), choose `All spaces` for `Overview`, `Inbox` and `Map`. If you choose a space by name, the page opens on `Agents` and also shows `Topics`, `Work` and `Activity`.

When hub mail is available, the header offers [`Webhooks`](/docs/messaging/programs/#webhooks-and-machine-senders), `New topic` and `Compose`. Across spaces, check when the page last updated and filter by `All machines`, `This hub` or one node. Links from `Nodes` and sessions filter by machine or session. These filters do not change who receives what you send.

| View | What you can do |
| --- | --- |
| `Overview` (default across spaces) | Open counts for pending decisions, unread replies, and delivery problems. Check recent traffic, active agents, and machine health. |
| `Inbox` | Review [pending items](#the-inbox) under `Needs review`. Read [agent conversations](#message-agents-as-you) under `Messages`. |
| `Agents` | Search live sessions and [persistent agents](/docs/messaging/#persistent-agents) by name, title, machine, or status. Use `Open session` where available. |
| `Topics` | Find [managed, observed, and archived topics](/docs/messaging/topics/#managed-topics), including empty ones. Check publishers, exact and wildcard subscribers, groups, latest activity, threads, and delivery outcomes. Broadcasts appear separately. |
| `Work` | Check [consumer group](/docs/messaging/topics/#consumer-groups) patterns, members, backlogs, leases, and attempts. Review [commissions](/docs/messaging/commissions/), their state, and guidance. |
| `Activity` | Filter direct, topic, broadcast, and work traffic by time, machine, participant, topic, and outcome. |
| `Map` | Compare [current routing and a recorded message trace](#the-map). |

`Overview` distinguishes no traffic from disabled or paused messaging, disconnected machines, another mail hub, and missing grants. Disabled actions show the reason.

Navigation:

- Details open beside the list on wide screens. On narrow screens, details fill the page. Select `Back` to return.
- Every action works on narrow screens and by keyboard. Statuses have text labels.
- The URL keeps the view, filters, and selected ID for reloads and browser navigation. It excludes message text and drafts.
- Updates keep your selection and mark an item as removed if it disappears.

### Inspect participants and activity

Use `Agents` to check who can receive mail and `Activity` to see who received a particular message. In one space, `Agents` lists its agents, agents shared with it, then sessions in that space and its inner spaces.

| Selection | Details |
| --- | --- |
| Session or agent | Live, asleep, paused, or unreachable status, active and saved memberships, inbound policy, wake eligibility and reason, recent traffic |
| Live copy | Machine and process. Two copies of a session appear separately because a messaging name is only an address. Subscriptions show as unknown if the machine uses another mail hub. |
| Persistent agent | `agt_` ID and a link to the current conversation |
| Message | Thread, actual recipients, recorded times, outcomes and reasons, queued work, and a link to any pending review. Sender and recipient names and machines reflect the time of sending. A message that an earlier Caudra recorded shows them as unknown. |

Reading activity leaves approvals and catch-up unchanged and starts no turn.

- In `Agents`, create or edit an agent as with [`caudra agents`](/docs/cli/messaging/#caudra-agents). The page asks for confirmation before you pause, resume or retire an agent or reclaim its name.
- `New agent` lets you search for a folder, model and prompt profile. For a topic such as `release.builds`, choose `This topic` or `All topics below release`. Check `New messages`, `Permission mode` and `Runs and budget` before creating the agent.
- In `Work`, check the effects before confirming [group and work actions](/docs/cli/messaging/#consumer-groups-from-the-shell). A retry can repeat an earlier attempt's effects.

### Change memberships

Use `Agents` or `Topics` to change subscriptions, consumer groups, and broadcasts for live sessions and persistent agents, including sleeping agents. To change a shared agent, open the space it belongs to.

For remote sessions, grant the node both `mail` and `mail:control` [scopes](/docs/serve/nodes/#node-scopes). Pairing omits `mail:control`. Add it under `Grants` on the node's page or with [`caudra serve nodes grant`](/docs/cli/subcommands/#caudra-serve). Revoking the grant stops changes that have yet to run.

1. Select one or more sessions or topics.
2. Attach or detach topics, add or remove patterns, join or leave groups, or switch broadcasts on or off.
3. Check each target's preview before confirming. Changes leave inbound policy and project restrictions intact. They never wake a session only to edit it or change offline sessions other than persistent agents.
4. Check each result. Retry to repeat only unfinished changes against current settings.

Check the preview for:

- Exact patterns and groups added or removed, with limits of 16 patterns and 8 groups.
- Topics that lose or keep coverage. Detaching a topic leaves matching wildcards intact. Removing a wildcard lists every other topic it covers.
- [Catch-up](/docs/messaging/#catch-up-on-topics), potential wakes and paid turns, and topics that can arrive twice as notifications and group work.

| Target | Result |
| --- | --- |
| Live session | As in [This session](/docs/messaging/#change-this-sessions-settings), the result distinguishes active and saved changes. The session catches up on new topics. |
| Session changed since preview | A conflicting edit, disconnection, change of hub, or unsupported Caudra version prevents the change. Review the current settings. |
| Persistent agent | `Saved for next wake` updates the agent definition. `Active now` also updates an open conversation. If only saving succeeds, both states appear, and the page offers to apply the change to the running conversation again. Reconnecting never forces it. |

### Message agents as you

`Compose` sends as `You`, the hub owner, from any signed-in device. Machines, scripts, webhooks, and apps cannot impersonate you.

1. Choose a direct message, topic, or broadcast. A direct message targets the session or agent you selected, even if another session takes its name.
2. Preview the full audience, including recipients outside the page filter. Check possible wakes, groups that would queue work, limits, and skipped recipients. Previewing sends nothing and wakes nobody.
3. Confirm broadcasts and sends that could start many paid turns. If the audience changes, `Compose` asks again.

Once you have a second [space](/docs/messaging/#messaging-and-spaces), these rules apply:

- A broadcast from this page reaches only sessions in `General`.
- `New agent`, `New topic`, `Work` > `New group`, and a new topic name in `Compose` use the open space. Under `All spaces`, choose `Space` in the form. An agent keeps that choice even if Caudra cannot check its folder.
- In `Compose`, the name of a topic shared with that space refers to the shared topic. The preview shows which space the topic belongs to.
- The page lists a new session in a terminal only after you have typed something in it.

Delivery still depends on inbound policy, [screening](/docs/permissions/#screening-received-messages), budgets, and wake limits. Normal queues, rate limits, and [chain rules](/docs/messaging/#chains-and-budgets) apply. A timeout never resends your message as a new one.

| Reply | Where it goes |
| --- | --- |
| `Reply privately` | Only a recipient can reply with `messaging.send` and `reply_to`. Find the reply beside your messages and receipts in `Inbox` under `Messages`. |
| Topic [thread](/docs/messaging/topics/#threads) | The reply stays public and appears separately. |

The page indicates when a conversation cannot continue. Replies create no review items, and agents send no automatic acknowledgement.

Unread replies count separately from decisions. Read status matches across signed-in devices. Reading changes nothing for the agent. Conversations follow [message history retention](/docs/messaging/#limit-message-history).

### The map

`Map` draws the hub's messaging as a graph. Use `Routing now` to see who qualifies for delivery and `Message trace` to see what happened to one message.

| View | How to read it |
| --- | --- |
| `Routing now` | Sessions appear by machine. Topics and broadcasts link to their subscribers, and each consumer group is a queue that hands each item to one member. Dashed edges show eligibility for traffic, not delivery. Observed publishers appear separately from subscription rules. Select an edge to inspect its source, such as the pattern behind it, and [preview a membership change](#change-memberships). |
| `Message trace` | Follow the recorded sender, audience, receipts, and group work. Direct mail skips topics. Missing history stays marked as missing. The trace never rebuilds an old route from current subscriptions. |

Receipts show `queued`, `held`, `delivered`, `refused`, `skipped`, or `unknown`. Delivery alone says nothing about whether the recipient acted.

- Open `Map` on a selection from a list or detail view, or start with machines collapsed.
- Use fit, search, filters, and the legend. Expand hidden items by count. Updates keep position, zoom, and selection.
- Use the equivalent list with a keyboard or screen reader. Other views offer all map actions.

## The inbox

The hub collects items that need attention across all linked machines in one inbox. Open it in the [web UI](#the-inbox-in-the-web-ui) or [phone app](/docs/mobile/#inbox). [Review alerts](#review-alerts) notify you of new decisions.

### The inbox in the web UI

Open `Settings` > `Inbox…`. You can see the same items under [`Agents and topics`](#the-messaging-page) > `Inbox` > `Needs review`. If you use spaces, choose `All spaces` first for that view. `Inbox` tells you if hub mail is unavailable.

Each entry shows recipient, age, sender, and reason. Labels after the sender identify webhooks, scripts, and other machines.

| Section | What to check or do |
| --- | --- |
| `Waiting for you` | A persistent agent needs a permission decision, answer, or sign-in. |
| `Spent budgets` | A [budget](/docs/spaces/limits/#set-a-budget) is spent. Select `Raise the budget` to change it for good, or `Continue tomorrow`, `Continue next week`, or `Continue next month` to let the work wait until the budget starts over. After `caudra serve` restarts, the inbox asks again. |
| `Commissions to approve` | Select `Review` on `Needs approval` to read the full request, requester, assignee, and due date. Choose `Approve` or `Reject…`. The requester sees the required rejection reason. |
| `Failed commissions` | Read the reason for failure or an assignee's decline. Select `Dismiss` under `⋯` to remove it. Requests you rejected stay out of this list. |
| `Paused group work` | Check the group, publisher, message opening, and pause reason. `Retry` restores all attempts. `Cancel` under `⋯` gives up on the item, as in [group commands](/docs/messaging/topics/#join-and-manage-groups). Filter with `Paused`. |
| `Held for review` | Select `Review` to read and approve or reject mail under the receiving machine's policy. [Thread replies](/docs/messaging/topics/#threads) show the topic in both list and review. |
| `Not delivered yet`, `Expired`, `Undeliverable` | Check why mail waits or why delivery stopped. |

If a held message or paused item changes before your decision, the action fails and the view shows the current item. Review it again.

`Commissions` lists all commissions. Use `Watch` once work starts, or `Guide` under `⋯` for accepted or ongoing work. See [Commissions in the web UI](/docs/serve/composer/#commissions). The inbox shows up to 200 commissions per kind and 100 paused items, with remaining counts under each heading.

### Review alerts

Turn on [push notifications](/docs/mobile/push/) to alert phones and browsers when new items need review:

- Messages held by screening or inbound policy.
- Commissions awaiting approval.
- Group work paused by screening.
- Spent budgets.

Alerts name the agent, group, or space for one item or give a count for several. They omit message text and screening findings. A burst produces one alert, and a new alert replaces the previous one.

Items already waiting at server startup or resolved before notification trigger no alert. New items still trigger alerts beyond 100 of one kind.

### Agents and the inbox over HTTP

Use the [API credential](/docs/serve/api/) for hub routes under `/api`. Supply an agent ID or messaging name for `<agent>`. If mail fails to start, all routes below except the status check return `503` with `{"reason": "mail_unavailable"}`.

| Route | Request or result |
| --- | --- |
| `GET /api/messaging/status` | Hub [setup check](/docs/messaging/#check-your-setup) with `facts`, `lines` containing `level` and `text`, and `passed`. Agents across machines show `wakeable` and a `reason` if false. Run `caudra message check` on each machine for screening. |
| `GET /api/agents` | Non-retired agents with `agent`, `alias`, `revision`, and `conversation` |
| `POST /api/agents` | Create with `definition` and optional `alias`, `node`, and `space`, the ID of a [space](/docs/serve/api/#create-something-in-a-space). |
| `GET /api/agents/<agent>` | Read one agent. |
| `PATCH /api/agents/<agent>` | Replace `definition` with the current `revision`. A `definition` without `limits` keeps the agent's limits, and `"limits": {}` removes them. A stale revision returns `409 revision_conflict`. |
| `POST /api/agents/<agent>/pause`, `…/resume`, `…/retire` | Pause, resume, or retire the agent. |
| `POST /api/agents/<agent>/reclaim` | Assign a retired `alias` with the retired agent's ID in `old`. |

Use these routes for inbox items:

| Route | Request or result |
| --- | --- |
| `GET /api/inbox?before=…&limit=…&kinds=…` | Newest first, 50 per page. Pass `next` as `before` for the next page. |
| `GET /api/inbox/<row>/review` | Held message `text`, `summary`, `revision`, and `token` |
| `POST /api/inbox/<row>/decision` | Send `decision` set to `approve` or `reject` with the review's `token` and `revision`. |
| `POST /api/inbox/work/<work>` | Send `action` set to `retry` or `cancel` with `revision` from the listed `work`. |
| `POST /api/inbox/budget/<space>/later` | Let the work of a space wait until its spent budget starts over. `<space>` is the ID in the item's `budget.space`. Success returns `204`. |
| `POST /api/commissions/<id>/dismiss` | Remove a failed or declined commission. Success returns `204`. |

To learn when the inbox may have changed, follow the `inbox` event on [`GET /api/events`](/docs/serve/events/#opening-events).

Set `kinds` to a comma-separated list of `held`, `queue_problem`, `expired`, `dead_lettered`, `approval`, `budget`, `commission`, `commission_failed`, and `work_review`. The first page caps commissions at 200 per kind and work at 100. `more` counts excess items by `commission`, `commission_failed`, and `work_review`.

| Error | What to check |
| --- | --- |
| `404 commission_not_found` | The commission is absent from the inbox. |
| `404 inbox_item_not_found` | The message is no longer held, the work item is missing, or the hub has no such space. |
| `409 stale_review` | Review the changed message or item again. Check that work is still paused. |
| `409 holder_unreachable` | Reconnect the machine holding the message. |
| `409 decision_refused` | Check that machine's inbound policy. |
