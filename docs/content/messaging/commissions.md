---
title: "Commissions"
description: "Ask another agent for work, approve the request, watch and guide the work, and read the outcome."
---

A commission tracks work that one agent requests from another by [messaging name](/docs/messaging/#messaging-names). The hub records the request and queues it for the assignee, even offline.

## Commission lifecycle

The assignee accepts or declines a request. A commission is in progress while a session of the assignee holds its lease, and that session works on it until it completes or fails it.

```mermaid
stateDiagram-v2
  [*] --> requested
  state Unfinished {
    requested --> accepted : assignee accepts
    accepted --> in_progress : session claims lease
    in_progress --> accepted : lease lapses
  }
  requested --> declined : assignee declines or owner rejects
  accepted --> declined : assignee declines
  in_progress --> completed : assignee completes
  in_progress --> failed : assignee fails
  requested --> failed : request expires or stays undelivered
  Unfinished --> failed : deadline passes
  Unfinished --> cancelled : requester or owner cancels
```

- A [persistent agent](/docs/messaging/#persistent-agents) with inbound policy `hold` needs your approval at the hub before the assignee decides. Rejection declines the request.
- You or the requester can cancel any unfinished commission. An optional deadline fails unfinished work when it passes.
- A request that expires after [7 days](/docs/messaging/#retention-and-backups), that the hub cannot deliver, or that the assignee's session refuses fails its commission. The requester gets that outcome like any other.
- The hub allows 1,000 unfinished commissions overall and 100 per assignee.

## Request work and wait for the outcome

Agents call `messaging.commission(target, text)` and the other `messaging.*_commission` calls from the [`code`](/docs/code/#modules) tool, which run the [`commission`](/docs/tools/#reached-from-code) tool.

Add `{ wait: true }` to return the finished commission as `messaging.show_commission` would. Reading the outcome needs no permission and uses the same [content screening](/docs/permissions/#screening-received-messages).

| Interruption | Result |
| --- | --- |
| [`withTimeout()`](/docs/code/#run-time) expires or the run stops | Only the wait ends. Work continues. |
| Caudra stops during the wait | The [resumed run](/docs/code/#runs-that-caudra-stopped) waits on the original commission without requesting it again. |
| Caudra stops before recording the request's answer | The resumed call throws an `Error` with code `interrupted` and sends nothing. |

Reports and outcomes go to the requester's messaging name. A session that holds no name when it requests, such as one whose chosen name a session in another process holds, gets a name from the hub:

- The hub derives it from the session title, else its folder name, else its session ID.
- The hub pins it to the session's machine, and the tool answer names it. The session answers to it from then on.
- The hub forgets a derived name 30 days after it last saw the session, unless mail waits for it. A name you chose stays pinned.

## Manage commissions

As hub owner, use [`caudra commissions`](/docs/cli/messaging/#caudra-commissions), the [web inbox](/docs/messaging/web/#the-inbox-in-the-web-ui), or the phone's inbox to approve, reject, guide, or cancel work. HTTP requests use the usual [API credential](/docs/serve/api/).

| Route | Request or result |
| --- | --- |
| `GET /api/commissions` | Newest requests first, 50 per page by default. Filter by `state`, `approval`, `agent`, or `requester`. Set `limit` and pass `next` as `before` for the next page. |
| `GET /api/commissions/<id>` | Request text, commission details, and [latest notes](#watch-the-work) |
| `POST /api/commissions/<id>/approve` | Approve a pending request with `revision`. |
| `POST /api/commissions/<id>/reject` | Reject a pending request with `revision` and `reason`. |
| `POST /api/commissions/<id>/cancel` | Cancel unfinished work with `revision` and `reason`. |
| `POST /api/commissions/<id>/guide` | Send [guidance](#guidance). |

Use IDs or messaging names for `agent` and `requester`. The first matches either party. `GET /api/commissions?requester=<agent>` matches only the requester.

| HTTP error | Cause |
| --- | --- |
| `400 reason_required` | Missing or blank reason |
| `404 commission_not_found` | Unknown commission |
| `409 revision_conflict` | Stale `revision` |
| `409 wrong_state` | Action unavailable in the current state |

### Manage requests with task_control

The requester's [`task_control`](/docs/tools/#task_control) tool lists its commissions separately, newest first. If the hub cannot answer `list`, that section explains why and local tasks still appear.

Use a `com_` ID for these actions. Permission prompts and refusals match the corresponding call.

| Action | Equivalent or response |
| --- | --- |
| `status` | `messaging.show_commission` |
| `cancel` | `messaging.cancel_commission` |
| `guide` | `messaging.guide_commission` |
| `background` | Commissions always run in the background. |

## Repeated requests

A request key lets the same agent retry without creating another commission. The key defaults to the `code` call ID. Pass `{ key }` to choose one.

| Repeat | Hub response |
| --- | --- |
| Same key, target, text, and deadline | Return the original commission and request receipt. |
| Same key, changed request | Refuse the request. |
| Hub stopped after recording but before mailing | Mail the recorded request once if repeated within 30 days of the request. |
| Same session returns as a different agent | Create a new commission. |

The hub keeps keys for all retained commissions and the 50,000 most recently pruned ones.

## Reports and the outcome

Only the session holding the lease can use `messaging.report_commission` to update the requester. Reports and the final outcome travel through the hub.

```mermaid
sequenceDiagram
  participant A as Assignee
  participant H as Hub
  participant R as Requester
  A->>H: Report a question
  H->>R: Deliver report
  R->>H: Send guidance
  H->>A: Queue guidance for the next step
  A->>H: Complete work
  H->>R: Mail outcome once
```

| Kind | What to send | Unread reports |
| --- | --- | --- |
| `progress` | Work so far | New progress replaces older progress at the hub and in the inbox. |
| `question` | What needs an answer | Keep each question. |
| `blocked` | What stops work | Keep each blocker. |

Delivery rules:

- Reports wake requesters like ordinary messages. Live sessions take them directly. Offline [persistent agents](/docs/messaging/#persistent-agents) wake within their limits. If the budget prevents a wake, the report stays queued.
- The requester reads a report as untrusted data, labelled with the assignee, its machine, the commission, and the kind. [Content screening](/docs/permissions/#screening-received-messages) checks reports as it checks other messages.
- The hub refuses reports over 2 KiB, 32 per commission, or 4 in any minute. At the limit, finish with a concise result.
- Outcome delivery survives hub restarts. A requester that cancels its own commission receives no outcome mail. The hub keeps up to 10,000 finished commissions with notes for 30 days.
- Reports, guidance, and outcomes keep the request's [chain position](/docs/messaging/#chains-and-budgets) without adding hops. The chain budget still applies. Exhausting it blocks reports.

## Watch the work

Read commission details and the latest 8 notes, including reports and guidance, with `messaging.show_commission`, `caudra commissions show`, or `GET /api/commissions/<id>`.

After a claim, the response includes these fields:

| Field | Meaning |
| --- | --- |
| `live` | `session`, `node`, `attempt`, `claimed_ms`, and `finished_ms` once the attempt ends |
| `watch` (hub API only) | Browser route to the session, either `self` with the hub's `machine` name or a linked node ID |

Pass the session and commission ID to the experimental [`_caudra/session/observe`](/docs/acp/sessions/#observing-a-session-experimental) method. The assignee's session marks work on the commission for viewers only. The model never sees the markers.

In the [web UI](/docs/serve/composer/#commissions):

- `Watch` shows live messages and tool calls without prompting or controlling the session. If unavailable, the view explains why and shows hub state and notes.
- `Show whole conversation` includes the rest of the session.
- Chat shows a commission card below each report or outcome. Choose `Watch` or use `Live work` inside the card.

### Watch from the TUI

On the hub's machine, a TUI sharing the server's state directory can open the assignee's session in a read-only tab. Elsewhere, use the web UI.

| Action | How |
| --- | --- |
| Open the tab | Click `Watch` on a claimed commission, report, or outcome card, or run `/watch <commission>`. |
| Find a request | `/tasks` lists the main chat's requests with state and assignee. Press `Enter` to watch. |
| Send [guidance](#guidance) | Type in the view or use `/watch guide <text>`. |
| Also stop the current step | `/watch interrupt <text>` |
| Cancel the commission | `/watch cancel <reason>` |

The fixed header identifies the assignee, machine, and commission and labels the whole session as untrusted agent output. Dividers mark where commission work starts and stops. Closing the tab leaves work running.

- If opening fails, the requesting tab explains why. Check for an unclaimed commission, an offline machine, a private, paused, or closed session, or a Caudra version without read-only access.
- The hub's TUI steers as owner. Elsewhere, steering uses requester limits if the opening tab requested the work. Otherwise the view directs you to the web UI or phone.

## Guidance

The requester or hub owner can guide an assignee while a commission is `accepted` or `in_progress`. The hub records a note and queues it for the next step. Guidance can wake idle or offline assignees within budget and wake limits.

| Sender | How to send | How the assignee sees it |
| --- | --- | --- |
| Requester | `messaging.guide_commission` | Untrusted, [screened](/docs/permissions/#screening-received-messages), labelled with the commission and requester name |
| Owner | `caudra commissions guide <id> <text>` or `POST /api/commissions/<id>/guide` | Labelled with the commission and owner. Only the hub can mark owner guidance, so it skips screening. |

Review requester guidance because it can expand the work you approved. Neither sender can approve actions or change permissions or mode through guidance.

| Limit per commission | Requester | Owner |
| --- | --- | --- |
| Size per note | 4 KiB | 4 KiB |
| In any minute | 2 | 6 |
| Unread | 8 | Unlimited |
| Total | 32 | Unlimited |
| Time between interrupts | 10 minutes | 10 minutes |
| Interrupt while an earlier interrupt is unread | Refused | Allowed after 10 minutes |

`interrupt` stops the current step without releasing the commission. Only `in_progress` work can stop. For `accepted` work, the hub sends ordinary guidance and reports the change. Under `enforce`, flagged guidance waits for review. Held guidance never interrupts.

The HTTP request takes `text`, `revision`, and optional `interrupt`. It returns the commission, note, and `downgraded` when the hub sent plain guidance instead. In addition to [common API errors](#manage-commissions), guidance has these errors:

| HTTP error | Cause |
| --- | --- |
| `400 text_required` | Missing or blank `text` |
| `400 too_large` | Over 4 KiB |
| `409 wrong_state` | Ineligible commission, exceeded limit, or refused interrupt |

When work ends, the hub withdraws queued guidance. The outcome counts notes the assignee never confirmed reading.
