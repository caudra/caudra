---
title: "Scripts, webhooks, and event streams"
description: "Send messages from scripts and webhooks, and stream hub events to a program."
---

## Messages from scripts

`caudra message` sends and reads messages from a shell, so a CI job or a git hook can tell your agents about an event:

```sh
caudra message publish --topic ci.failures --from nightly-ci "Build 1042 failed on linux"
make test 2>&1 | tail -n 50 | caudra message send --to ci-watcher
caudra message log --topic 'ci.**' -n 5
```

`caudra message` talks to the hub that holds this machine's mail: the server on this machine, or a paired hub over a link of its own, chosen as for any other process. Nothing can connect to the command. A script can send, but nothing can reply to it. [`caudra message`](/docs/cli/messaging/#caudra-message) lists every option and exit code.

The `--from` label names the sender, `script` by default. Recipients see the message as coming from a script rather than a session, and the label tells scripts apart. A label may not start with `app:`, in any case, because that marks mail from an [app](/docs/apps/triggers/#messages-to-a-session). A script has no messaging name, mode, or reply target. A script that may run twice for one event passes `--key` with a [retry key](/docs/messaging/#retry-keys), such as the build number, so the message goes out once. [Rate limits and duplicate checks](/docs/messaging/#rate-limits-and-cost) count each label as one sender across runs.

The [message history](/docs/messaging/#message-history) records script messages like any other. A topic message that no live session receives is still available for catch-up, so a session that subscribes later catches up on the newest one.

Under the `auto` [inbound policy](/docs/messaging/#inbound-policy-and-screening), a script's message waits for review unless content screening finds it clean, and `messaging.read` counts script messages as withheld. A session that should wake on every script event needs `accept`, set with `/messages inbound accept` or in `[agent.messaging]`. A message that only records an event, such as a heartbeat, can pass `--quiet` so that it goes to the message history and starts [no turn](/docs/messaging/#messages-that-need-nothing).

### Notify the session that started a script

Every shell command a session runs gets the session's id in `CAUDRA_SESSION_ID`. A script that the agent starts in the background, for example in `tmux`, can use it to tell that session when it finishes:

```sh
tmux new-session -d "make release; caudra message send --to-session $CAUDRA_SESSION_ID \"make release exited with \$?\""
```

The tmux server runs the command with its own environment, which may not hold `CAUDRA_SESSION_ID`. The double quotes expand the variable when you start the command, and the escaped `\$?` expands when the command runs.

The message reaches the session under the messaging name it holds when the message goes out, so a rename does not break it. While no copy of the session is live, the message queues at the hub under the name the session saved, and the session receives it when you resume it. If the session is not live and saved no name, or another session has held that name since, the command fails. An agent finds its own id and messaging name in the `self` entry of `messaging.sessions()`, so a test message is never needed. A script that sends with `--to` to a derived name instead fails while no session holds that name.

The notice is a script message, so the session's inbound policy applies as described above. Set the policy to `accept` when the notice must start a turn.

## Webhooks and machine senders

A program that cannot run `caudra`, such as a CI service or a home automation system, can post messages to the hub over HTTP. It needs an ingress token, which [`caudra message tokens`](/docs/cli/messaging/#ingress-tokens-from-the-shell) creates on the hub's machine:

```sh
caudra message tokens create --label nightly-ci --to @ci-watcher --topic 'ci.**'
```

In the [web UI](/docs/serve/web-ui/), **Webhooks** in the sidebar's **Settings** menu lists, creates, changes, and revokes the same tokens. It shows a new token's secret and signing key once, in the dialog that creates the token. The menu offers **Webhooks** only while the hub's mail is available.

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
| `request_id` | A [retry key](/docs/messaging/#retry-keys), new for each message the token sends |
| `timestamp_ms` | When the request was made, in Unix milliseconds, within 5 minutes of the hub's clock |
| `label` | Optional. The sender name recipients see instead of the token's label, under the same rules as `--from` |
| `quiet` | Optional. `true` files the message in the recipients' message history without starting a turn, as `--quiet` does |

The hub refuses any other field, and a body over 40 KiB. It answers an admitted request with the receipt as JSON: `message_id`, and `recipients` with each one's [delivery status](/docs/messaging/#delivery-receipts-and-lifetime). A send to a name whose session is not linked waits at the hub, as any other send does. A publication reaches the live sessions subscribed to the topic and queues work for its [consumer groups](/docs/messaging/topics/#consumer-groups).

A retry with the same `request_id` and the same `alias` or `topic`, `text`, `label`, and `quiet` within 24 hours gets the first receipt, even after the hub restarts, and sends again only as [Retry keys](/docs/messaging/#retry-keys) describes. The next retry recovers a request that a crash left unfinished and never sends it twice. A retry may carry a new `timestamp_ms` and signature. Each new request counts against the token's limits: 60 requests a minute, 1,000 messages a day, and 32 MiB of text a day by default. `caudra message tokens change` sets other limits, and `--daily-usd` caps what the agent turns the token's messages start may spend in a UTC day.

Recipients see the message as coming from `<label> (webhook)`, with no reply target. A token made with `--policy hold`, the default, has every message held for review. With `--policy accept`, the recipient's [inbound policy](/docs/messaging/#inbound-policy-and-screening) decides, and `auto` delivers it only once [content screening](/docs/permissions/#screening-received-messages) finds it clean, as it does a script's message. With `--signed`, each request also needs an `X-Caudra-Signature: sha256=<hex>` header, the HMAC-SHA256 of the raw body under the token's signing key. Signed tokens need a hub on Linux or macOS. The hub refuses a request whose `Origin` header names a site it does not admit, so a web page elsewhere cannot post.

A refusal is JSON such as `{"reason": "out_of_scope"}`:

| Status | `reason` | Cause |
|---|---|---|
| `400` | `invalid_request` | The body is not a valid request |
| `400` | `stale_timestamp` | `timestamp_ms` is more than 5 minutes from the hub's clock |
| `403` | `unauthorized` | The token is missing, unknown, or revoked, or the signature does not match |
| `403` | `out_of_scope` | The token does not list that name or a pattern that matches that topic |
| `409` | `request_id_conflict` | The token used this `request_id` for another message. The conflict does not count against the token's limits |
| `409` | `request_in_flight` | The first request with this `request_id` has not finished |
| `409` | `topic_archived` | The hub refuses new posts until you restore the [archived topic](/docs/messaging/topics/#managed-topics) |
| `413` | `invalid_request` | The body is over 40 KiB |
| `429` | `rate_limited`, `daily_messages`, `daily_bytes` | A limit is spent. `Retry-After` gives the seconds to wait, and the daily limits reset at midnight UTC |
| `503` | `mail_unavailable` | Mail is unavailable on the hub, the hub could not store or route the message, or it holds too many [retry keys](/docs/messaging/#retry-keys) |

From another machine, post to an address the server answers, as [Ports and addresses](/docs/serve/#ports-and-addresses) describes. With [`caudra connect`](/docs/connect/), a service on the internet can post to the connect address. Each network such a service posts from counts toward the relay's [client network limit](/docs/connect/security/#abuse-and-limits).

## Stream events to a program

A program such as a dashboard or a bridge to a chat service can follow what happens on the hub over HTTP. It reads a stream of server-sent events and acknowledges each one it handled. The hub keeps its place, so the program resumes after a restart without missing an event. The program needs a subscribe token and a subscription for it, which [`caudra message`](/docs/cli/messaging/#event-subscriptions-from-the-shell) creates on the hub's machine:

```sh
caudra message tokens create --label dashboard --subscribe
caudra message subscriptions create mtk_01m74j70wseejvse8rx38arjz7 --topic 'ci.**' --kind commission
```

A subscribe token can only read events. The hub refuses it on `send` and `publish`, and refuses a sending token on the stream, both with `403` `out_of_scope`. A token holds at most 4 subscriptions. A new subscription starts after the newest event.

| Event kind | When the hub writes it |
|---|---|
| `commission` | A [commission](/docs/messaging/commissions/) was created or changed state. `body` is the whole commission |
| `commission_note` | An assignee reported on a commission, or your guidance reached it |
| `topic` | A message was published on a topic. `body.text` holds at most 8 KiB, and `body.truncated` says when the hub cut it. A [thread](/docs/messaging/topics/#threads) reply carries `body.thread`, with the `message` and `message_id` of its `root` and `parent` |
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
