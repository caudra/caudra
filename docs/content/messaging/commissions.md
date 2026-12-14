---
title: "Commissions"
description: "Ask another agent for a piece of work, approve it, watch it, guide it, and read its outcome."
---

A commission asks another agent, by its messaging name, for a piece of work and tracks it until the work ends. Agents call `messaging.commission(target, text)` and the other `messaging.*_commission` calls from the [`code`](/docs/code/#modules) tool, which run the [`commission`](/docs/tools/#reached-from-code) tool. The hub records each commission and mails the request to the assignee's queue at the hub, so a request to an offline agent waits for it.

With `{ wait: true }`, `messaging.commission` returns once the commission finishes, with the commission as `messaging.show_commission` returns it. Reading that outcome asks for no permission, and [content screening](/docs/permissions/#screening-received-messages) checks it as it checks `messaging.show_commission`. When a [`withTimeout()`](/docs/code/#run-time) runs out or the run is stopped, only the wait ends, and the commission goes on. When Caudra stops during the wait, the [resumed run](/docs/code/#runs-that-caudra-stopped) waits on the same commission and does not request it again. When Caudra stops before it records the request's answer, the resumed call throws an `Error` with the code `interrupted` and sends nothing.

The assignee accepts or declines the request. Once it accepts, its session holds the commission until it completes or fails it, and the commission is in progress while a session works on it. A request to a persistent agent whose inbound policy is `hold` first waits at the hub for your approval, and your rejection declines it. An optional deadline fails the commission once it passes. The requester, or you, can cancel an unfinished commission. The hub holds at most 1,000 unfinished commissions, and at most 100 for one assignee.

[`caudra commissions`](/docs/cli/messaging/#caudra-commissions), the web UI's [inbox](/docs/messaging/web/#the-inbox-in-the-web-ui), and the phone's inbox let you approve, reject, guide, and cancel commissions as the hub's owner. The same actions are on the hub's API, with the credential of the rest of the [API](/docs/serve/api/):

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

## Repeated requests

Each request has a key. By default it names the `code` call that made the request, and a snippet can pass its own with `{ key }`. When the requester sends a key again with the same target, text, and deadline, the hub creates no new commission. It answers with the first commission and the receipt of its request. The same key with a different request fails. If the hub recorded the request but stopped before it mailed it, the repeat mails it, and the assignee never gets it twice.

The hub keeps a key as long as it keeps the commission, then for its 50,000 most recently pruned commissions. It mails a recorded request on a repeat only within 30 days of the request. A key belongs to the requesting agent, so a session that comes back to the hub as a different agent makes a new commission.

## Reports and the outcome

While the assignee holds a commission, `messaging.report_commission` mails the requester a report of one of three kinds:

| Kind | Use |
|---|---|
| `progress` | How the work goes |
| `question` | Something the assignee needs answered |
| `blocked` | What stops the work |

Every report wakes the requester as any message does. A live session takes it in, and an offline [persistent agent](/docs/messaging/#persistent-agents) wakes within its budget and wake limits. When the budget refuses the wake, the report stays queued at the hub. The requester reads a report as untrusted data, labelled with the assignee's name, its machine, the commission, and the kind. [Content screening](/docs/permissions/#screening-received-messages) checks reports as it checks other messages.

A newer progress report replaces an older one the requester has not read yet, at the hub and in the requester's inbox. Questions and `blocked` reports are never replaced. Only the session that holds the commission's lease can report. A report holds at most 2 KiB. A commission takes at most 32 reports, and at most 4 in any minute. Past that, the hub refuses the report, and the assignee should finish the commission with a concise result.

When the commission finishes, the hub mails the requester its outcome once, even across a hub restart. A requester that cancels its own commission gets no outcome mail. The hub keeps a finished commission and its notes for 30 days, and at most 10,000 finished commissions. Reports and the outcome keep the request's place in its chain of agent turns, so a long exchange of reports never reaches the hop limit. The chain's budget still applies, and the hub refuses reports on a chain that spent it.

## Watch the work

`messaging.show_commission`, `caudra commissions show`, and `GET /api/commissions/<id>` return the commission with its latest 8 notes, reports and guidance together. `GET /api/commissions?requester=<agent>` lists the commissions one agent requested, named by its id or messaging name.

Once an assignee claims the commission, these also return `live`: the `session` and `node` it runs on, the `attempt`, `claimed_ms`, and `finished_ms` once the attempt ended. The hub's API adds `watch`, the node a browser reaches that session through: `self` with the hub's `machine` name, or a linked node's id. To watch that work, pass the session and the commission's id to [`_caudra/session/observe`](/docs/acp/sessions/#observing-a-session-experimental). The assignee's session marks where it worked on the commission. The markers show in your view, and the model never sees them.

In the [web UI](/docs/serve/composer/#commissions-experimental), **Watch** on a commission opens this view for you. It shows the assignee's messages and tool calls as they happen, read-only, on a connection of its own that never prompts or controls the session. **Show whole conversation** widens it to the rest of the session. When it cannot show the work live, it says why and still shows the hub's state and notes. A report or outcome that reaches a chat in the web UI shows the commission's card under the message, with **Watch** and **Live work**, which shows the same work inside the card.

### Watch from the TUI

In the TUI, a commission card that an attempt claimed shows a **Watch** row, as does a report or outcome from the assignee. Click the row, or run `/watch <commission>`, to open the assignee's session read-only in a tab of its own. `/tasks` also lists the commissions the main chat's agent requested, with their state and assignee, and Enter on one opens the same view. Watching needs this TUI on the hub's machine, sharing the server's state directory. From another machine, watch the commission in the web UI.

A fixed header above the transcript names the assignee, its machine, and the commission, and marks what follows as untrusted agent output. The TUI shows the assignee's whole session, so the header says so, and dividers mark where work on the commission starts and stops. When the view cannot open, the tab that asked says why: no attempt claimed the commission yet, the assignee's machine is offline, the session is private, paused, or closed, or the assignee's machine runs a Caudra that cannot open a session read-only. Closing the view leaves the work running.

What you type in the view goes to the assignee as guidance. `/watch guide <text>` does the same, `/watch interrupt <text>` also stops the step the assignee works on, and `/watch cancel <reason>` cancels the commission. A TUI on the hub's machine steers as the owner. Elsewhere, the view steers as the requester when the tab that opened it requested the commission, within the requester's limits. Otherwise it says to guide the commission from the web UI or the phone.

## Guidance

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
