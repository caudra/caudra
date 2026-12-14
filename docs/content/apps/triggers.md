---
title: "App triggers"
description: "Run an app's handlers on a schedule or from a webhook, and start sessions, messages, and notifications from them."
---

A trigger runs one of the app's handlers without a chat, on a schedule or when a web service sends a webhook. Triggers run only while [`caudra serve`](/docs/serve/) runs. A session alone never runs them. The [Apps page](/docs/apps/page/#pause-triggers) pauses and resumes each trigger.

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

A schedule takes a five-field cron expression. `timezone` is an IANA time zone and defaults to the machine's. `apps.validate` refuses a trigger without its handler, and a handler without its trigger. A test case names a `trigger` in place of a `tool` to run the handler offline: a schedule's event fires at the test clock, and a webhook's carries the case's `event.headers` and `event.body`.

A handler runs as the trigger, with the connections and write methods that you approved when the app was published. Nobody is there to answer a prompt, so a write the publish did not grant is refused. A deny or an ask rule for the app in your global [permissions](/docs/permissions/) file refuses the whole run, timer and webhook runs alike, because no one can answer the ask. The run log records each refusal and the rule that caused it.

## Schedules

Caudra records each occurrence of a schedule once. While `caudra serve` is stopped, schedules pause. When it starts again, the latest missed occurrence runs. Caudra records the one before it as skipped, and that one entry stands for every older missed occurrence. `trigger_catch_up` under `[apps]` sets how many of the latest missed occurrences run, from 1 to 24. The server-wide count applies to every app. A [hook](/docs/hooks/#events) sets `catch_up` on each schedule instead, to fire the latest missed time or skip it. When runs took so long that occurrences fell behind while the server ran, the skipped entry says so.

A schedule never reaches back before its current definition became active. Publishing a changed cron expression or time zone, or rolling back to a revision with another, starts counting from then.

A trigger starts at most 60 runs in any rolling hour. Caudra records further occurrences of a schedule as limited without running them, and further webhook deliveries get `429 Too Many Requests` with nothing recorded, so the sender can deliver them again later. `trigger_runs_per_hour` under `[apps]` changes the limit.

Caudra never runs an occurrence twice. Stopping `caudra serve` stops a running handler, and its run ends `failed`. If the server crashes while a handler runs, the run stays `started` in the run log and never runs again. Either way, its state writes did not apply, but its requests may already have reached a service. A connection write whose outcome is unknown is never sent again either. Check the service before you run the handler's work by hand.

An occurrence runs only while its trigger is defined as it was when Caudra recorded it. If you publish a revision that names another secret or scheme for the trigger, or removes it, Caudra skips the deliveries still waiting.

## Webhooks

A service delivers a webhook with `POST /apps/webhooks/<app>/<trigger>` on the server's address, such as `http://localhost:4000/apps/webhooks/ci_watch/run_finished`. The route needs no device credential, because the trigger's secret signs each delivery. The service must reach the server, through [Caudra Connect](/docs/connect/) or a host that `allowed_hosts` in [`[serve]`](/docs/serve/#ports-and-addresses) lists.

The trigger names a secret. Caudra looks up its value in `[agent.shell_env] set` of your global config, then in the environment `caudra serve` started in. A delivery is signed one of two ways:

The trigger's `scheme` says how a delivery is signed, and the trigger takes no other:

- `scheme: "github"`, for GitHub, Gitea, and Forgejo: the sender signs the body and sends `X-Hub-Signature-256: sha256=<hex>`, the HMAC-SHA256 of the body. Set the webhook's secret in the service to the secret's value.
- `scheme: "caudra"`, the default, for any other sender: it sends its unix time in seconds as `X-Caudra-Timestamp`, and `X-Caudra-Signature-256: sha256=<hex>`, the HMAC-SHA256 of `<timestamp>.<method>.<path>.<body>`, where the method is `POST` and the path is the webhook's, such as `/apps/webhooks/ci_watch/run_finished`. Caudra refuses a timestamp more than 5 minutes from its own clock, and a signature made for another webhook.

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

The server answers `202 Accepted` with `{"occurrence": "<key>"}` once it recorded the delivery. The key is the SHA-256 of what the sender signed, so the same delivery sent again runs once, and its answer adds `"duplicate": true`, even when the trigger has used up its runs for the hour. A delivery to a [paused](/docs/apps/page/#pause-triggers) trigger gets `202 Accepted` with `"paused": true` and never runs. Those deliveries count against the runs for the hour too, so past the limit a paused trigger answers `429 Too Many Requests` as well. With the `github` scheme, two deliveries with byte-identical bodies count as one. A body over 256 KiB gets `413 Payload Too Large`. One webhook takes at most 120 deliveries a minute, and the server checks at most 8 at once. Past either limit, a delivery gets `429 Too Many Requests` or `503 Service Unavailable` with `Retry-After`. A delivery that verified but that Caudra could not record gets `503 Service Unavailable`. Every other delivery the server turns away gets the same `404 Not Found`: an unknown app or trigger, a schedule trigger, apps turned off, an unset secret, a missing or wrong signature, a stale timestamp, or the other scheme's headers.

The handler's event holds the body, parsed as JSON when it is JSON, the time the server received it, and only these headers: `content-type`, `user-agent`, and the event and delivery headers of GitHub, Gitea, Forgejo, GitLab, and Caudra. No signature covers these headers, so check the body before you act on a header such as `X-GitHub-Event`. Treat the body as untrusted input too. Anyone who holds the secret can send any body, and the handler decides what it may cause.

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

`uses.sessions.cwd` lists the absolute directories the app's sessions may open in. The publish prompt shows them and marks a new or wider directory. Only a handler under `caudra serve` may call `commission`. A tool's call is refused. The session is an ordinary session of the server, listed in the web UI and titled `<app> · <trigger>`. Its first user message is the prompt. It runs in Ask mode whatever your default mode, so every call that needs approval waits for you in the web UI, and a page you open later still shows the question.

Put text that came from outside the app, such as a webhook body or a chat message, in `attach`, never in the prompt. `attach` takes a string or up to 8 strings, 64 KiB in all. Caudra adds them after the prompt in a block that tells the model they are data from outside, and escapes them so no attached text can close that block.

`cwd` must be an existing directory, because Caudra creates none. Caudra follows its links and opens the session in the resolved path, which must lie under one of the listed directories. `model` is optional. A model the server cannot use refuses the call with the reason. The handler gets the session's id as soon as the prompt went in, without waiting for the work. [`on_commission_finished`](#when-a-commissioned-turn-ends) learns how the first turn ended. A session that opened but never took its prompt is deleted. Caudra records each commission before the session gets its prompt, and deletes a session whose commission it could not record. So `on_commission_finished` hears from every session that took a prompt, as `cancelled` when the server stopped first.

If the server stops, or the run's time runs out, after Caudra asked for the session, the session may exist without the handler learning its id. The run then stops with an error the handler cannot catch. If a handler throws after a commission, the run's state writes do not apply, but the session stays. Keep what the handler needs to avoid asking twice in state written before the commission, or check for the session's work before you ask again.

A run opens at most 3 sessions. At most 4 commissioned sessions across all apps may be on their first turn at once. A session stops counting once its first turn ends or waits for your answer. A commission past either limit fails, and the run log records the failure.

## When a commissioned turn ends

An app that exports `on_commission_finished` hears once from each session one of its handlers commissioned, when that session's first turn ends:

```ts
export async function on_commission_finished(event: CommissionFinishedEvent, ctx: AppContext) {
  if (event.outcome !== "completed") {
    await ctx.notify(`The ${event.trigger} session ended ${event.outcome}.`);
  }
}
```

The event holds the trigger whose handler commissioned the session, the session's id, and the `outcome`: `completed`, `failed`, or `cancelled`. A turn you stop ends `cancelled`, and so does a turn that `caudra serve` stopped before it ended, when the server next starts. `reply` holds the text of the session's last reply, up to 16 KiB and marked `truncated` past that, or `null` when it wrote none. The model wrote that text, so treat it as untrusted data. `commission_finished` is a reserved name that no trigger may take. The handler runs with the app's grants, under `caudra serve` only. Each run counts against the runs per hour of the trigger that commissioned the session, and past that limit the event is dropped as `limited`. The handler cannot commission another session: open sessions from a schedule or webhook trigger. Publishing a revision that adds the handler asks you.

## Messages to a session

A handler can send text into a session that is already open:

```ts
export const meta = {
  // name, description, tools, triggers
  uses: { sessions: { message: ["@ci-watch"] } },
};

const { status } = await ctx.sessions.message("@ci-watch", "Run 42 failed on main.");
```

`uses.sessions.message` lists the [messaging names](/docs/messaging/#messaging-names) of the sessions the app may write to. Publishing binds each name to the session that holds it then, and the publish prompt shows that session's title and id. A name no open session holds fails the publish, so open that session first. The binding stays while no session holds the name. When another session holds it at a later publish, the binding moves to that session, and the publish prompt shows the move.

Messages go only to the bound session, and only while it still holds the name. If the session closed or another session took the name, the hub refuses the message. `apps.bind(name, "@ci-watch", "<session id or title>")` moves the binding to the session that holds the name now, and it asks as a publish does. Only a handler under `caudra serve` may send, and the server needs [agent messaging](/docs/messaging/) on. The hub delivers the text as mail from `app:<app>`, a label no script or ingress token may use, under the receiving session's [inbound policy](/docs/messaging/#inbound-policy-and-screening), which may hold it for your review. The session reads it as text from outside, never as your instructions. `status` says how the hub took the message, such as `queued` or `held`, which does not mean a model has read it.

A run sends at most 8 messages of up to 32 KiB each. A message the hub refuses throws an error the handler can catch. When the call gave up after the hub may already have taken the message, the run stops with an error the handler cannot catch, and Caudra never sends it again.

## Notifications

A handler can push a short notice to your devices once the app declares `notify: true` under `uses`:

```ts
export const meta = {
  // name, description, tools, triggers
  uses: { notify: true },
};

const { status } = await ctx.notify("PR acme/app#42 was merged.", { title: "pull request merged" });
```

The publish prompt shows the declaration and marks a revision that adds it. A call from an app that does not declare it is refused.

The notice goes to each device that takes [push notifications](/docs/mobile/push/) from `caudra serve`, browsers with [browser notifications](/docs/serve/sign-in/#browser-notifications-experimental) included. Its title is the app's name, followed by `title` when given. In a browser, selecting it opens the app's page. It never sounds during a device's [quiet hours](/docs/mobile/push/#snooze-mute-and-quiet-hours). `status` is `queued`, or `off` when the server pushes nothing because push could not start.

Only a handler may notify. A tool's call is refused. A run pushes at most 3 notices, and a fourth stops the run. The text may hold up to 1 KiB over several lines. The title is one line of up to 100 bytes. Caudra refuses text that a device would not show as plain text, such as control or direction-changing characters. The run log records each notice's status and never its text.
