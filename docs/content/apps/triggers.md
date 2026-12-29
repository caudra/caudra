---
title: "App triggers"
description: "Run an app's handlers on a schedule or from a webhook, and start sessions, messages, and notifications from them."
---

A trigger runs one of an [app's](/docs/apps/) handlers without a chat, on a schedule or when a web service sends a webhook. Triggers run only while [`caudra serve`](/docs/serve/) runs, never in a session alone. The [Apps page](/docs/apps/page/#pause-triggers) pauses and resumes each trigger.

Triggers do not run while the app's space is [paused](/docs/spaces/#pause-a-space). What comes due or arrives then is recorded as skipped, as when you pause the trigger itself. A handler that was already running can no longer open or message a session, or notify you. If `caudra serve` is stopped during the pause and starts after you resume the space, a schedule catches up on its [missed occurrences](#missed-occurrences) as after any other stop.

```mermaid
flowchart LR
  A[Schedule] --> C[Handler]
  B[Webhook from a service] --> C
  C --> D[Commission a session]
  C --> E[Message an open session]
  C --> F[Notify your devices]
  D -->|first turn ends, if declared| G[on_commission_finished]
```

A handler can open a session, message an open session, or notify your devices. An optional [completion handler](#when-a-commissioned-turn-ends) receives the first turn's outcome.

## Declare a trigger

The header declares each trigger, and `app.ts` exports its handler as `on_<trigger>`:

```ts
export const meta = {
  // name, description, tools, uses
  triggers: {
    poll: { schedule: { cron: "*/10 * * * *", timezone: "Europe/Berlin" } },
    run_finished: { webhook: { secret: "CI_WATCH_HOOK", scheme: "github" } },
  },
};

export async function on_poll(event: ScheduleEvent, ctx: AppContext) {}
export async function on_run_finished(event: WebhookEvent, ctx: AppContext) {}
```

- A schedule takes a five-field cron expression. `timezone` is an IANA time zone and defaults to the machine's.
- `apps.validate` refuses a trigger without its handler, and a handler without its trigger.
- A test case names a `trigger` in place of a `tool` to run the handler offline. A schedule's event fires at the test clock, and a webhook's event carries the case's `event.headers` and `event.body`.

## What a handler may do

A handler runs as the trigger, with the connections and write methods that you approved when the app was published. Nobody is there to answer a prompt, so these rules apply:

- Caudra refuses a write that the publish did not grant.
- A deny or an ask rule for the app in your global [permissions](/docs/permissions/) file refuses the whole run, for schedule and webhook runs alike.
- The run log records each refusal and the rule that caused it.

## Schedules

A schedule calls its handler at the times its cron expression names. On the [Apps page](/docs/apps/page/), `History` shows each recorded occurrence once, including skipped times that have no run log entry.

| `ScheduleEvent` field | Value |
| --- | --- |
| `kind` | `"schedule"` |
| `trigger` | Trigger name |
| `scheduled_for` | Due time in Unix milliseconds |
| `fired_at` | Run start time in Unix milliseconds |

### Missed occurrences

Schedules pause while `caudra serve` is stopped. By default, the latest missed occurrence runs on restart. Caudra records the one before it as `skipped` to represent all earlier missed times.

- To run more of the latest missed occurrences, set `trigger_catch_up` under `[apps]`, from 1 to 24. The count applies to every app on the server.
- A [hook](/docs/hooks/#events) instead sets `catch_up` on each schedule, to fire the latest missed time or skip it.
- When runs took so long that occurrences fell behind while the server ran, the skipped entry says so.
- A schedule never reaches back before its current definition became active. Publishing a changed cron expression or time zone, or rolling back to a revision with another, starts counting from then.

### Runs per hour

Each app trigger starts at most 60 runs per rolling hour by default. Change `trigger_runs_per_hour` under `[apps]` to adjust the limit.

- Caudra records further occurrences of a schedule as `limited` and does not run them.
- For [webhooks](#webhook-responses), waiting deliveries also reserve slots. Deliveries skipped during a pause count separately against the same hourly limit.

### Interrupted runs

Caudra never reruns an interrupted trigger occurrence.

- Stopping `caudra serve` stops a running handler, and its run ends `failed`.
- If the server crashes while a handler runs, the run stays `started` in the run log and never runs again.
- In both cases, the run's state writes did not apply, but its requests may already have reached a service. A connection write whose outcome is unknown is never sent again either. Check the service before you run the handler's work by hand.
- An occurrence runs only while its trigger is defined as it was when the occurrence came in. If you publish a revision that names another secret or scheme for the trigger, or removes the trigger, Caudra skips the deliveries still waiting.

## Webhooks

A service delivers a webhook with `POST /apps/webhooks/<app>/<trigger>` on the server's address, such as `http://localhost:4000/apps/webhooks/ci_watch/run_finished`.

- The route needs no device credential, because the trigger's secret signs each delivery.
- The service must reach the server, through [Caudra Connect](/docs/connect/) or a host that `allowed_hosts` in [`[serve]`](/docs/serve/#ports-and-addresses) lists.
- Caudra looks up the secret's value in `[agent.shell_env] set` of your global config and in the [secrets of the app's space](/docs/secrets/#secrets-and-spaces), then in the environment `caudra serve` started in.

### Signing schemes

The trigger's `scheme` says how a delivery is signed, and the trigger accepts no other scheme.

| `scheme` | Senders | Headers the sender sends |
| --- | --- | --- |
| `github` | GitHub, Gitea, and Forgejo | `X-Hub-Signature-256: sha256=<hex>`, the HMAC-SHA256 of the body. Set the webhook's secret in the service to the secret's value. |
| `caudra`, the default | Any other sender | `X-Caudra-Timestamp`, its unix time in seconds, and `X-Caudra-Signature-256: sha256=<hex>`, the HMAC-SHA256 of `<timestamp>.<method>.<path>.<body>`. The method is `POST` and the path is the webhook's, such as `/apps/webhooks/ci_watch/run_finished`. |

Caudra refuses a `caudra` delivery whose timestamp is more than 5 minutes from its own clock, or whose signature was made for another webhook.

To send a `caudra` delivery by hand:

```sh
body='{"conclusion":"failure"}'
path=/apps/webhooks/ci_watch/run_finished
timestamp=$(date +%s)
signature=$(printf '%s.POST.%s.%s' "$timestamp" "$path" "$body" | openssl dgst -sha256 -hmac "$CI_WATCH_HOOK" -r | cut -d' ' -f1)
curl -X POST "http://localhost:4000$path" \
  -H 'Content-Type: application/json' \
  -H "X-Caudra-Timestamp: $timestamp" \
  -H "X-Caudra-Signature-256: sha256=$signature" \
  --data "$body"
```

To send a `github` delivery by hand:

```sh
body='{"action":"completed"}'
signature=$(printf '%s' "$body" | openssl dgst -sha256 -hmac "$CI_WATCH_HOOK" -r | cut -d' ' -f1)
curl -X POST http://localhost:4000/apps/webhooks/ci_watch/run_finished \
  -H 'Content-Type: application/json' \
  -H 'X-GitHub-Event: workflow_run' \
  -H "X-Hub-Signature-256: sha256=$signature" \
  --data "$body"
```

### Webhook responses

The webhook endpoint returns `202 Accepted` with an `occurrence` key for every recorded delivery, including duplicates. The key is the SHA-256 of what the sender signed.

| Response | When |
| --- | --- |
| `202 Accepted` with `{"occurrence": "<key>"}` | Caudra accepted a new delivery for processing. |
| `202 Accepted` with `"duplicate": true` | Caudra already recorded the delivery and does not run it again, even at the hourly limit. With `github`, byte-identical bodies count as one delivery. |
| `202 Accepted` with `"paused": true` | The [trigger](/docs/apps/page/#pause-triggers) or the app's [space](/docs/spaces/#pause-a-space) is paused. Caudra skips the delivery. |
| `413 Payload Too Large` | The body is over 256 KiB. |
| `429 Too Many Requests` with `Retry-After: 60` | The trigger reached its [hourly limit](#runs-per-hour), even while paused, or this webhook exceeded 120 deliveries in a minute. Caudra records nothing. Retry later. |
| `503 Service Unavailable` with `Retry-After: 60` | The server is already checking 8 deliveries. |
| `503 Service Unavailable` without `Retry-After` | Processing failed, for example because Caudra could not record a verified delivery. |
| `404 Not Found` | Every other refusal: an unknown app or trigger, a schedule trigger, apps turned off, an unset secret, a missing or wrong signature, a stale timestamp, or the other scheme's headers. |

### The webhook event

The webhook handler receives a `WebhookEvent` after signature verification.

| Field | Value |
| --- | --- |
| `kind` | `"webhook"` |
| `trigger` | Trigger name |
| `body` | Parsed JSON or, if parsing fails, text |
| `received_at` | Receipt time in Unix milliseconds |
| `headers` | Lowercase names only: `content-type`, `user-agent`, `x-request-id`, `x-gitlab-event`, `x-gitlab-event-uuid`, and `x-<service>-event` and `x-<service>-delivery` for `github`, `gitea`, `forgejo`, and `caudra` |

- No signature covers these headers, so check the body before you act on a header such as `X-GitHub-Event`.
- Treat the body as untrusted input too. Anyone who holds the secret can send any body, and the handler decides what it may cause.

## Sessions from a trigger

A handler can ask for an agent session to do the work:

```ts
export const meta = {
  // name, description, tools, triggers
  uses: { sessions: { cwd: ["/home/alice"] } },
};

const { session } = await ctx.sessions.commission("Merge main into this worktree and run make check.", {
  cwd: "/home/alice/app-feature",
  model: "anthropic/claude-sonnet-4-5",
  attach: event.body.head_commit.message,
});
```

`uses.sessions.cwd` lists the absolute directories the app's sessions may open in. The publish prompt shows them and marks a new or wider directory. Only a handler under `caudra serve` may call `commission`, and Caudra refuses a call from a tool.

| Option | Rules |
| --- | --- |
| `cwd` | Must be an existing directory, because Caudra creates none. Caudra follows its links and opens the session in the resolved path, which must lie under one of the listed directories. Where the space of the app allows [file changes only in projects](/docs/spaces/limits/#allow-file-changes-only-in-projects), the path must also lie in a project of that space. |
| `model` | Optional. A model the server cannot use refuses the call with the reason. |
| `attach` | A string or up to 8 strings, 64 KiB in all. Put external text such as webhook bodies or chat messages here, never in the prompt. Caudra labels it as external data after the prompt. Attached text cannot close that block. |

### The commissioned session

A session commissioned by an app appears in the server's web UI as `<app> · <trigger>`.

- Its first user message is the prompt.
- It runs in `Ask` mode whatever your default mode. Calls that need approval wait for you in the web UI, even if you open it later.
- The handler gets the session's id as soon as the prompt went in, without waiting for the work.
- Caudra deletes sessions that never received their prompt, including those whose commission it could not record.

### Commission limits and failures

A commission over either limit fails, and the run log records the failure.

| Limit | Value |
| --- | --- |
| Sessions one run opens | 3 |
| Commissioned sessions on their first turn at once, across all apps | 4. A session stops counting once its first turn ends or waits for your answer. |

- If the server stops, or the run's time runs out, after Caudra asked for the session, the session may exist without the handler learning its id. The run then stops with an error the handler cannot catch.
- If a handler throws after a commission, the run's state writes do not apply, but the session stays.
- To avoid duplicates, save a record in an earlier successful run or check for the session's work before commissioning again.

## When a commissioned turn ends

An app can export `on_commission_finished` to receive one event when a commissioned session finishes its first turn:

```ts
export async function on_commission_finished(event: CommissionFinishedEvent, ctx: AppContext) {
  if (event.outcome !== "completed") {
    await ctx.notify(`The ${event.trigger} session ended ${event.outcome}.`);
  }
}
```

| Field | Value |
| --- | --- |
| `kind` | `"commission_finished"` |
| `trigger` | The trigger whose handler commissioned the session |
| `session` | The session's id |
| `outcome` | `completed`, `failed`, or `cancelled`. A turn you stop ends `cancelled`. So does a turn that `caudra serve` stopped before it ended, when the server next starts. |
| `reply` | The model's last reply as `{ text, truncated, untrusted: true }`, or `null` for no reply. It is also `null` if you moved the app or the session to another [space](/docs/spaces/). Treat `text` as untrusted data. `truncated` is `true` if the reply exceeded 16 KiB. |

- `commission_finished` is a reserved name that no trigger may take.
- The handler runs with the app's grants, under `caudra serve` only.
- Each run counts against the commissioning trigger's [hourly limit](#runs-per-hour). Caudra drops excess events as `limited` and [skips events while paused](/docs/apps/page/#pause-triggers).
- A first turn that a [spent budget](/docs/spaces/limits/#set-a-budget) stops counts as `failed`, even if the session goes on with it later. If a [paused space](/docs/spaces/#pause-a-space) stops it, Caudra skips the event.
- The handler cannot commission another session. Open sessions from a schedule or webhook trigger.
- Publishing a revision that adds the handler asks you.

## Messages to a session

A handler can send text into a session that is already open:

```ts
export const meta = {
  // name, description, tools, triggers
  uses: { sessions: { message: ["@ci-watch"] } },
};

const { status } = await ctx.sessions.message("@ci-watch", "Run 42 failed on main.");
```

`uses.sessions.message` lists the [messaging names](/docs/messaging/#messaging-names) of the sessions the app may write to. Only a handler under `caudra serve` may send, and the server needs [agent messaging](/docs/messaging/) on.

### Bind a messaging name

Publishing binds each name to the session that holds it then, and the publish prompt shows that session's title and id.

- A name that no open session holds fails the publish, so open that session first.
- The binding stays while no session holds the name.
- When another session holds the name at a later publish, the binding moves to that session, and the publish prompt shows the move.
- Messages go only to the bound session, and only while it still holds the name. If the session closed or another session took the name, the hub refuses the message.
- `apps.bind(name, "@ci-watch", "<session id or title>")` moves the binding to the session that holds the name now. It asks as a publish does.

### How a session receives app messages

The hub delivers the text as mail from `app:<app>`, a label that no script or ingress token may use. The receiving session's [inbound policy](/docs/messaging/#inbound-policy-and-screening) applies and may hold the message for your review. The session reads the text as text from outside, never as your instructions.

- `status` says how the hub took the message, such as `queued` or `held`. It does not mean that a model has read it.
- A run sends at most 8 messages of up to 32 KiB each.
- A message the hub refuses throws an error the handler can catch.
- When the call gave up after the hub may already have taken the message, the run stops with an error the handler cannot catch, and Caudra never sends the message again.

## Notifications

A handler can push a short notice to your devices once the app declares `notify: true` under `uses`:

```ts
export const meta = {
  // name, description, tools, triggers
  uses: { notify: true },
};

const { status } = await ctx.notify("PR acme/app#42 was merged.", { title: "pull request merged" });
```

The publish prompt shows the declaration and marks a revision that adds it. Caudra refuses a call from an app that does not declare it, and a call from a tool.

The notice goes to each device that takes [push notifications](/docs/mobile/push/) from `caudra serve`, browsers with [browser notifications](/docs/serve/sign-in/#browser-notifications) included.

- The notice's title is the app's name, followed by `title` when given.
- In a browser, selecting the notice opens the app's page.
- A notice never sounds during a device's [quiet hours](/docs/mobile/push/#snooze-mute-and-quiet-hours).
- `status` is `queued`, or `off` when the server pushes nothing because push could not start.

| Limit | Value |
| --- | --- |
| Notices per run | 3. A fourth stops the run. |
| Text | Up to 1 KiB, over several lines |
| `title` | One line of up to 100 bytes |
| Characters | Caudra refuses text that a device would not show as plain text, such as control or direction-changing characters. |

The run log records each notice's status and never its text.
