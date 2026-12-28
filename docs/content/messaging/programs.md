---
title: "Scripts, webhooks, and event streams"
description: "Send messages from scripts and webhooks, and stream hub events to a program."
---

## Messages from scripts

Use `caudra message` in a shell, CI job, or git hook to send and read messages through this machine's [local or paired hub](/docs/messaging/#the-hub).

```sh
caudra message publish --topic ci.failures --from nightly-ci "Build 1042 failed on linux"
make test 2>&1 | tail -n 50 | caudra message send --to ci-watcher
caudra message log --topic 'ci.**' -n 5
```

Recipients see a script label. The command accepts no incoming connections. A script has no messaging name, mode, or reply target.

| Option | Use |
| --- | --- |
| `--from` | Distinguish scripts. The default is `script`. [Rate limits and duplicate checks](/docs/messaging/#rate-limits-and-cost) count one sender per label across runs. A label cannot start with `app:` in any letter case, because that prefix marks mail from an [app](/docs/apps/triggers/#messages-to-a-session). |
| `--key` | Pass a [retry key](/docs/messaging/#retry-keys), such as the build number, when a script can run twice for one event, so the message goes out once. |
| `--quiet` | Record a heartbeat or other event in [history without a turn](/docs/messaging/#quiet-messages). |

See [`caudra message`](/docs/cli/messaging/#caudra-message) for all options and exit codes.

Delivery rules:

- [History](/docs/messaging/#message-history) includes script messages. Even if no live session receives a topic message, later subscribers can catch up on the newest one.
- Under [`auto`](/docs/messaging/#inbound-policy-and-screening), script mail waits for review unless screening finds it clean. `messaging.read` counts script messages as withheld.
- To wake on every script event, set `/messages inbound accept` or `inbound = "accept"` under `[agent.messaging]`.

### Notify the session that started a script

Every shell command a session runs gets its ID in `CAUDRA_SESSION_ID`. Use `--to-session` to notify that session when a background job finishes, even after a rename.

```sh
tmux new-session -d "make release; caudra message send --to-session $CAUDRA_SESSION_ID \"make release exited with \$?\""
```

The `tmux` server can lack `CAUDRA_SESSION_ID`. Double quotes expand the ID at launch. Escaping `\$?` lets the background shell report the exit status after `make release` runs.

| Session | Result |
| --- | --- |
| Live | Delivery uses the current messaging name. |
| No live copy | The hub queues mail under the saved name until resume. `--to` with an unclaimed derived name would fail. |
| Offline without a saved name, or another session has since held it | The command fails. |

Agents can check `self` in `messaging.sessions()` for their ID and name without sending a test message. The notice follows [script delivery rules](#messages-from-scripts). Set `accept` if it must start a turn.

## Webhooks and machine senders

Programs without `caudra`, such as CI services or home automation systems, can post messages over HTTP. Create an [ingress token](/docs/cli/messaging/#ingress-tokens-from-the-shell) on the hub's machine. The token reaches only the messaging names and topic patterns it lists:

```sh
caudra message tokens create --label nightly-ci --to @ci-watcher --topic 'ci.**'
```

In the [web UI](/docs/serve/web-ui/), open `Agents and topics` > `Webhooks` to list, create, change, or revoke tokens. If you use spaces, choose `All spaces` to see every token. `Webhooks` appears only when hub mail is available.

A new token belongs to the open space. Under `All spaces`, choose `Space` in the form. From the command line, the token belongs to `General` unless you pass `--space`. Save the secret and signing key at creation because the dialog shows them once.

Use `POST /mail/send` for one name or `POST /mail/publish` for one topic. For example:

```sh
curl http://localhost:22837/mail/send \
  -H "Authorization: Bearer $CAUDRA_MAIL_TOKEN" \
  -H 'Content-Type: application/json' \
  -d "{\"alias\": \"@ci-watcher\", \"text\": \"Build 1042 failed\", \"request_id\": \"build-1042\", \"timestamp_ms\": $(date +%s000)}"
```

| Field | Value |
| --- | --- |
| `alias` | For `send`, a messaging name with or without `@` |
| `topic` | For `publish`, one concrete topic |
| `text` | Up to 32 KiB of UTF-8 |
| `request_id` | A new [retry key](/docs/messaging/#retry-keys) per message per token |
| `timestamp_ms` | Request time in Unix milliseconds within 5 minutes of the hub's clock |
| `label` | Optional sender name instead of the token label. Follow the [script label rules](#messages-from-scripts). |
| `quiet` | Optional. Set `true` to file in history without a turn. |

Use only these fields and keep the body within 40 KiB. An admitted request returns JSON with `message_id` and `recipients`, including each [delivery status](/docs/messaging/#delivery-receipts-and-lifetime). [Offline delivery](/docs/messaging/#delivery-without-a-live-session) depends on the address. Publications reach subscribers and queue [group work](/docs/messaging/topics/#consumer-groups).

From another machine, use a [server address](/docs/serve/#ports-and-addresses) it can reach. Internet services can use the [`caudra connect`](/docs/connect/) address. Each source network counts toward the relay's [client network limit](/docs/connect/security/#abuse-and-limits).

### Webhook delivery and signing

Recipients see `<label> (webhook)` without a reply target. Token settings control review and authentication.

| Setting | Effect |
| --- | --- |
| `--policy hold` (default) | Every message waits for review. |
| `--policy accept` | The recipient's [inbound policy](/docs/messaging/#inbound-policy-and-screening) decides. `auto` requires a clean [screening result](/docs/permissions/#screening-received-messages) for automatic delivery. |
| `--signed` | On a Linux or macOS hub, include `X-Caudra-Signature: sha256=<hex>` with the HMAC-SHA256 of the raw body using the token's signing key. Other hubs cannot use signed tokens. |

The hub refuses requests with an `Origin` outside its allowed sites.

### Retry a webhook request

To recover a receipt within 24 hours, repeat `request_id`, `alias` or `topic`, `text`, `label`, and `quiet`. You can update `timestamp_ms` and the signature. [Retry rules](/docs/messaging/#retry-keys) also cover restarts and requests interrupted by crashes.

Each new request counts toward the token's defaults of 60 requests per minute, 1,000 messages per day, and 32 MiB of text per day. Use `caudra message tokens change` to adjust limits. Set `--daily-usd` to cap spending per UTC day on agent turns the token starts.

Refusals return JSON such as `{"reason": "out_of_scope"}`.

| Status | `reason` | What to do |
| --- | --- | --- |
| `400` | `invalid_request` | Check the body and field names. |
| `400` | `stale_timestamp` | Update the timestamp to within 5 minutes of hub time. |
| `403` | `unauthorized` | Check for a missing, unknown, or revoked token or a mismatched signature. |
| `403` | `out_of_scope` | Use a token that covers the name or topic. |
| `409` | `request_id_conflict` | Choose a fresh ID for a different message. Conflicts consume no quota. |
| `409` | `request_in_flight` | Wait for the first request to finish. |
| `409` | `topic_archived` | Restore the [topic](/docs/messaging/topics/#managed-topics) before posting. |
| `413` | `invalid_request` | Reduce the body to 40 KiB or less. |
| `429` | `rate_limited`, `daily_messages`, `daily_bytes` | Wait the seconds in `Retry-After`. Daily limits reset at midnight UTC. |
| `503` | `mail_unavailable` | Check hub mail, storage, routing, and [retry key limits](/docs/messaging/#retry-keys). |

## Stream events to a program

A dashboard or chat bridge can follow hub activity through server-sent events. Acknowledge handled events so the program can resume after a restart.

```mermaid
sequenceDiagram
  participant P as Program
  participant H as Hub
  P->>H: Open subscription stream
  H-->>P: subscribed with generation and acked_seq
  H-->>P: Event with sequence number
  P->>H: Acknowledge seq and generation after handling
  H-->>P: acked_seq
  P->>H: Reconnect with the same subscription
  H-->>P: Resume after acked_seq with a new generation
```

On the hub's machine, create a subscribe token and then a [subscription](/docs/cli/messaging/#event-subscriptions-from-the-shell) with its ID:

```sh
caudra message tokens create --label dashboard --subscribe
caudra message subscriptions create mtk_01m74j70wseejvse8rx38arjz7 --topic 'ci.**' --kind commission
```

- A subscribe token reads events only. Using it to send or publish, or streaming with a sending token, returns `403 out_of_scope`.
- Each token allows 4 subscriptions. A new subscription starts after the newest event.
- Without filters, all events qualify. Repeat `--kind` to select kinds. Further restrict results with `--topic` patterns or `--agent` names. Matching either qualifies.

| Kind | Event |
| --- | --- |
| `commission` | A [commission](/docs/messaging/commissions/) starts or changes state. `body` contains the whole commission. |
| `commission_note` | An assignee reports or your guidance arrives. |
| `topic` | A publication includes up to 8 KiB in `body.text`. Check `body.truncated` for cuts. For [replies](/docs/messaging/topics/#threads), `body.thread` gives the `message` and `message_id` of `root` and `parent`. |
| `held` | Mail awaits review. |
| `undelivered` | Mail expired or failed too often. |

### Open and acknowledge a stream

Open the event stream with your subscription ID and subscribe token:

```sh
curl -N "http://localhost:22837/mail/stream?subscription=sub_01m74j70wseejvse8rx38arjz7" \
  -H "Authorization: Bearer $CAUDRA_SUBSCRIBE_TOKEN"
```

| Event | What to read |
| --- | --- |
| `subscribed` | Current `generation` and last acknowledged `acked_seq` |
| Matching event | SSE `id` is the sequence number. The event name is its kind. JSON data includes `seq`, `kind`, `generation`, `created_ms`, `topic`, `agent`, `commission`, `chain`, and `body`. |
| `checkpoint` | Newest `seq` to acknowledge past trailing events skipped by filters |

After handling an event, acknowledge it and all earlier events with its `seq` and the current `generation`:

```sh
curl http://localhost:22837/mail/subscriptions/sub_01m74j70wseejvse8rx38arjz7/ack \
  -H "Authorization: Bearer $CAUDRA_SUBSCRIBE_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"seq": 42, "generation": 3}'
```

The response gives `acked_seq`. After 256 unacknowledged events, the stream waits for another acknowledgement.

### Resume an event stream

Each stream ends after an hour, so the program opens a new one. A stream always resumes after the stored `acked_seq`. The hub ignores `Last-Event-ID`, so an event the program received but never acknowledged comes again.

- Each new stream increments `generation` and ends the previous stream with `superseded`. Old acknowledgements fail.
- Deleting the token's space also increments `generation` and ends the stream with `superseded`. The next stream reads the space that took over.
- Revoking the token or removing the subscription ends the stream.
- The hub keeps events for at least 7 days and longer until every subscription acknowledges them. Beyond 100,000 events it drops the oldest, even unacknowledged ones.
- If events you need have expired, the stream ends with `cursor_expired`, including `acked_seq`, `floor`, and `generation`. Acknowledge `floor - 1` with that generation and reconnect to start at the oldest remaining event.

| Status | `reason` | What to do |
| --- | --- | --- |
| `400` | `ack_beyond_log` | Use a `seq` no higher than the newest event. |
| `400` | `invalid_filter` | Check event kinds, topic patterns, and agent names. |
| `403` | `unauthorized` | Check for a missing, unknown, or revoked token. |
| `403` | `out_of_scope` | Use a subscribe token. |
| `404` | `subscription_not_found` | Use a subscription ID belonging to the token. |
| `409` | `stale_generation` | A newer stream took over. Use its generation. |
| `429` | `too_many_streams` | Close a stream or wait until fewer than 64 are open on the hub. |
| `503` | `mail_unavailable` | Check mail on the hub. |
