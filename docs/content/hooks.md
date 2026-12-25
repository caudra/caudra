---
title: "Hooks"
description: "Prompts and short TypeScript handlers a session arms to act on its own events and schedules."
---

A hook sends a prompt or runs a short TypeScript handler when an event occurs in one open session. Each run is a firing. A handler can use `if` to decide whether to queue a model message, set a goal, or notify you.

## Hook or app

Choose a hook for work that can wait while its session is closed.

| Use | When |
| --- | --- |
| Hook | You want morning reminders, branch checks after turns, or a chain of goals. Hooks resume with the session |
| [App](/docs/apps/) | Work must run without an open session, provide a UI, or answer a webhook |
| [Completion goal](/docs/commands/#completion-goals) | You have one objective |

## Arm a hook

Ask the agent to arm a hook with the `hooks` module of [`code`](/docs/code/#tools-reached-from-code). For example, ask for a reminder to write standup notes at 9 on weekdays.

```js
await hooks.arm({
  name: "standup",
  description: "Asks for the standup notes on weekday mornings",
  on: [{ kind: "schedule", cron: "0 9 * * 1-5" }],
  action: { prompt: "Write today's standup notes from yesterday's commits." },
  timezone: "Europe/Berlin",
});
```

The built-in `caudra-hooks` [skill](/docs/skills/#the-builtins) gives the agent the full reference.

| Field | Meaning |
|-------|---------|
| `name` | Lowercase letters, digits, and single hyphens, at most 64 bytes. It is also the hook's id |
| `description` | One line for the reminder and `/hooks`. It defaults to the name |
| `on` | 1 to 8 [events](#events) |
| `action` | `{ prompt, delivery? }` for fixed text, `{ source: "code" }` for a [handler](#handlers), or `{ source: { file: "hooks/check.ts" } }` to read the handler from a file in the working directory once, at arm time |
| `args` | Values the handler reads as `args`. Each takes its type from its value: a string, an integer, a float, a boolean, or a list of strings |
| `limits` | `max_per_hour`, `max_turns_per_hour`, and `cooldown`, under [Limits and safety](#limits-and-safety) |
| `expires` | How long the hook stays armed, such as `"8h"`, at most `"30d"`. The time keeps running while the session is closed |
| `timezone` | An IANA zone for schedules and `now()`. It defaults to the machine's |

For prompt hooks, `delivery` defaults to `"settled"` to start a turn once the session settles. `"guide"` joins a running turn.

| Call | Action |
| --- | --- |
| `hooks.list()` | List all hooks registered in this session |
| `hooks.history(id)` | Show the newest firings |
| `hooks.disarm(id)` | Disarm and drop queued firings and messages |
| `hooks.arm("standup")` | Arm the saved registration again without changes |

### Permissions

Arming a hook requires [write permission](/docs/permissions/) for `code` with scope `hook:<name>`. The prompt shows the action, events, args, limits, and lifetime. A hook that permissions armed without a prompt needs your approval once they would ask again.

```mermaid
stateDiagram-v2
  state "Armed without a prompt" as automatic
  state "Needs approval" as pending
  state "Armed by your approval" as approved
  [*] --> automatic : permissions skip the prompt
  [*] --> approved : you approve the prompt
  automatic --> pending : permissions would now ask
  pending --> approved : you approve arming again
```

| Condition | Result |
| --- | --- |
| YOLO, Auto, autopilot, or an allow rule for this hook or `hook:*` | Arm without asking |
| General `code` allow such as `allow = ["*"]` | Still ask |
| Deny rule | Refuse arming |
| Plan mode or read-only agent | Can list hooks, cannot arm them |
| Any changed field or arg | Requires fresh approval |
| `hooks.list()`, `hooks.history()`, `hooks.disarm()` | No prompt |

To allow one hook:

```toml
[code]
allow = ["hook:standup"]
```

Caudra checks mode, deny rules, and [pause](#pause) before actions and model delivery. Switching to Plan or adding a deny stops an existing hook from acting.

- A hook armed without a prompt keeps acting only while arming it again would also skip the prompt. When the session leaves YOLO or Auto, autopilot disengages, an ask rule now covers the hook, or the rule that allowed it goes away, Caudra disarms the hook at once and tells the model why.
- Such a hook stays listed as `needs approval` in `/hooks`, the status chip, `hooks.list()`, and the `# Hooks` reminder. Returning to YOLO does not arm it again. Arming it from `/hooks`, the web UI, the mobile app, or `hooks.arm()` shows a permission prompt with the whole registration.
- A hook you approved yourself keeps acting in the default mode.
- Before the next model request, the `# Hooks` reminder lists armed hooks and their events, hooks that need approval, and changes such as a pause, an expiry, or a hook that disarmed itself.

## Events

Each `on` entry selects an event by `kind`.

| Kind | Fires when | Options |
|------|------------|---------|
| `armed` | the hook is armed, including when the session resumes and when the pause lifts | none |
| `idle` | a turn ends and the session waits for you, optionally once it has waited for `after` | `after` |
| `needs_input` | the session waits on a permission prompt, a question, a plan, a sign-in, held messages, or [autopilot](#autopilot) | `after`, `inputs` |
| `goal_finished` | the session goal ends as met, impossible, or cleared. With `stalled` in `verdicts`, also when a run stops on a goal that made no progress | `verdicts` |
| `schedule` | a five-field cron comes due in the hook's time zone | `cron`, `catch_up` |
| `message_received` | an [agent message](/docs/messaging/) reaches the session | `senders`, `topics`, `audiences`, `from_hooks` |
| `work_finished` | group work this session published completes, fails, is cancelled, or pauses | `groups`, `states` |
| `commission_finished` | a commission this session requested ends | `assignees`, `states` |

- `after` allows at most 24 hours.
- Missed schedule occurrences, such as those while the session was closed, collapse into the latest one. `catch_up: "once"`, the default, fires it late, and `catch_up: "skip"` drops it.
- An [app's schedule](/docs/apps/triggers/#schedules) has no `catch_up` key. `trigger_catch_up` under `[apps]` sets how many missed occurrences every app runs.
- `message_received` leaves messages for the model. To prevent loops, it ignores other sessions' hook messages unless you set `from_hooks: true`.

## Handlers

A handler is TypeScript with top-level `await`. Caudra checks types when you arm it.

| Name | Value |
| --- | --- |
| `event` | `event.trigger` names the event kind. `event.session` describes status, goal, cost, and title |
| `args` | Values supplied when arming |
| `state` | JSON object kept between firings. Completed and skipped firings save changes. Other outcomes discard them |

| Function | What it does |
|----------|--------------|
| `message(text, { delivery?, expires?, attach? })` | Queues trusted text for the model. `"settled"`, the default, starts a turn once the session settles, and `"guide"` joins a running turn. `attach` shows untrusted data in a framed block |
| `set_goal(condition, { replace?, continuation_limit?, expires? })` | Sets the session goal and queues its first turn |
| `notify(text)` | Flashes the text in the status bar and sends a [terminal notification](/docs/notifications/) |
| `log(...parts)` | Adds a line to the firing's log |
| `now()` | Returns the time in the hook's time zone |
| `git_compare(base)` | Compares `HEAD` with a local branch, read-only |
| `decide(input, questions, { model?, timeout_ms? })` | Asks the [decision engine](#ask-the-decision-engine) questions about `input` |
| `rerank(query, candidates, { threshold?, top_k?, model?, timeout_ms? })` | Ranks up to 256 candidates against `query` with the decision engine |
| `skip(reason)` | Ends the firing without acting and saves `state` |
| `done(reason)` | Ends the firing, saves `state`, and disarms the hook. Its queued messages still go |

Handlers cannot run shell commands, call MCP servers, send HTTP requests, read secrets, or message other sessions. Use `message()` to request a turn with normal session tools and current permissions.

This handler warns once per new commit on `main` when the current branch falls behind:

```ts
const compare = await git_compare(args.base);
if (compare === null) skip("not a git repository");
if (compare.behind === 0) skip(`up to date with ${args.base}`);
if (state.warned_at === compare.base_head) skip("already warned about this commit");
state.warned_at = compare.base_head;
await message(`This branch is ${compare.behind} commits behind ${args.base}. Rebase it before you push.`);
```

A forbidden call, untrusted instruction text, or a per-firing limit stops the firing immediately. Use `try` and `catch` for other errors, such as an active goal.

### Untrusted text

`message()` and `set_goal()` refuse `Untrusted` instructions so another session cannot steer the model through a hook. Session titles, last model replies, goal reasons, error messages, and other sessions' messages stay untrusted even when joined to trusted text. Args supplied when arming are trusted.

| Method | Safe use |
| --- | --- |
| `equals`, `contains`, `startsWith`, `matches`, `length` | Test plain values, as in `if (event.last_response.contains("BLOCKED"))` |
| `value.oneOf(["done", "blocked"])` | Return the matching string from the handler's own list |
| `parseInt`, `parseFloat`, `number`, `bool` | Return plain numbers or booleans |
| `message()` with `attach` | Show untrusted data in a framed JSON block after trusted text |

### Compare local Git branches

`git_compare("main")` compares `HEAD` with `refs/heads/main` in the session's working directory without fetching or changing files. A missing repository or branch returns `null`. Each query times out after five seconds.

| Field | Value |
| --- | --- |
| `branch` | Untrusted branch name or `null` for detached `HEAD` |
| `head`, `base_head` | Full commit SHAs |
| `ahead`, `behind` | Unique commits on each side, up to 10,000 each |
| `operation` | `"merge"`, `"rebase"`, `"cherry_pick"`, `"revert"`, `"bisect"`, or `null` |

### Ask the decision engine

`decide()` and `rerank()` ask the session's [decision engine](/docs/providers/#decision-endpoints). They take the same arguments as the `code` tool's [`decisions` module](/docs/code/#decisions-and-reranking), so a handler can judge an event before it acts:

```ts
const { by_name } = await decide({ reply: event.last_response }, [
  { type: "predicate", name: "blocked", instructions: "Does `reply` say the work is blocked?" },
]);
if (by_name.blocked.probability < 0.85) skip("not blocked");
await message("The last reply says the work is blocked. Ask me how to proceed.");
```

- `input`, `query`, and `candidates` accept untrusted values as text. Questions and options must be trusted because answers repeat names and labels. Violations stop the firing.
- Trusted results can guide the hook. `decide()` returns `{ answers, by_name }` without the `code` tool's `model` field. `rerank()` returns `[{ index, score }]`, best first.
- Calls need no permission and do not count as actions. A firing makes at most 8 `decide` and `rerank` calls together, and a ninth stops it. Pause, disarm, or shutdown ends a pending call.

Handlers can catch these errors:

| Kind | When |
|---|---|
| `unavailable` | The session has no decision engine, the engine failed, or the firing stopped or ran out of time while it waited |
| `rate_limited` | The engine's rate limit or quota is spent |
| `invalid_argument` | A question or argument is malformed |

## Limits and safety

Hooks start turns in the session's current mode and permission mode. Limits keep unattended work bounded.

| Scope | Limit |
| --- | --- |
| Firing | 2 minutes, 64 MiB memory, 32 actions including at most 4 `message` or `set_goal` calls, 64 log lines, 4 `git_compare` queries, 8 `decide` or `rerank` calls. Exceeding a limit stops the firing |
| Hook size | 64 KiB each for handler and `state`, 16 values in `args` |
| `max_per_hour` | 12 firings per rolling hour by default, capped by `[hooks] max_per_hour` |
| `cooldown` | Minimum time between firings, such as `"5m"`. Failures delay retries by 1 minute, doubling up to 30 minutes |
| `max_turns_per_hour` | Caps turns started by one hook's messages and goals |
| Session | 4 simultaneous firings, 16 queued events |

Only global [`[hooks]`](/docs/configuration/#hooks) settings control these session turn limits:

- `turns_per_hour` allows 6 hook turns per rolling hour by default, including each `set_goal` kickoff.
- `max_unattended_turns` defaults to 3 consecutive turns from hook messages, including prompt hooks. Further messages wait for your input.
- Hook goals and continuations do not count toward that streak. Goal continuation limits and engaged [autopilot budgets](/docs/autopilot/#budgets) bound them. Meeting a hook goal resets the streak without lifting a pause. Your own message resets it too.

### Pause

Pausing affects every hook in the session and survives a restart.

| Action | Effect |
| --- | --- |
| `Esc Esc`, `Ctrl+C` during a reply, cancel a question form, send an SDK or ACP interrupt, or press `p` in `/hooks` | Cancel running firings. New events end as `paused` firings. Queued messages wait |
| Send a message or press `p` while paused | Resume hooks |

Hooks do not run while the session's space is [paused](/docs/spaces/#pause-a-space). Events that come in then are recorded as paused and are not run later.

## The hooks modal

Run `/hooks` or click the status chip to inspect the session's hooks. The first line shows running or paused status, the reason, and turns used this hour. Each row lists events, status including expiry or pending approval, next firing, and last outcome.

| Key | Action |
|-----|--------|
| `↑` `↓` | Select a hook |
| `Enter` | Show its newest firings |
| `d` | Disarm the hook, or arm it again. Arming one that needs approval shows a permission prompt first |
| `p` | Pause or resume every hook of the session |
| `Esc` | Close |

- `/hooks arm NAME` reuses a registration. Supply args as a JSON object after the name. `/hooks disarm NAME` disarms it.
- `[hooks · N]` counts armed hooks. Amber signals pause or pending approval. Red shows a failure count until you open `/hooks`.
- Click a delivered hook message in its transcript row to open `/hooks` on that hook.

## Storage

Each session keeps hook registrations, args, state, and the newest 100 finished firings per hook in the [state directory](/docs/configuration/#directory-layout). Firing history includes events, actions, and state changes.

- On resume, previously armed hooks with valid approvals arm again and fire `armed`. State, queued messages, and waiting one-shot events return. Pending `armed`, `idle`, `needs_input`, and `schedule` events do not replay. [Schedule catch-up](#events) still applies.
- Running firings end as `interrupted`. Queued messages and goals arrive once across restarts. A `notify` alert sent just before a crash can disappear.
- Limit windows continue and schedule occurrences never repeat on restart. A running firing blocks [session moves](/docs/sessions/#moving-sessions-to-another-directory).
- A [fork](/docs/sessions/#fork-boundaries) starts without hooks. Deleting a session deletes its hooks.

## Autopilot

Hooks can inspect [autopilot](/docs/autopilot/) but cannot engage it.

| Signal | Meaning |
| --- | --- |
| `event.session.autopilot` | `null` when off. Otherwise `owns_goal` identifies an autopilot goal and `waiting` signals an item left to you |
| `needs_input` with kind `autopilot` | A permission prompt, question, or plan awaits you |
| `goal_owned_by_autopilot` | `set_goal()` failed because autopilot owns the goal |

Autopilot answers and turns count as neither user input nor a reset of `max_unattended_turns`. They leave hooks paused. Without your input, only meeting a hook goal resets the count.

## Other frontends

[SDK sessions](/docs/headless/sdk/#hooks), [`caudra acp` sessions](/docs/acp/session-controls/#native-session-controls-experimental), the web UI, and the [mobile app](/docs/mobile/) offer controls to list, arm, disarm, pause, and resume hooks.

| Client | Restrictions |
| --- | --- |
| SDK and ACP | No prompt to wait on or incoming agent messages. Hooks cannot use `needs_input`, `message_received`, `work_finished`, or `commission_finished` |
| ACP | Experimental native controls request approval through `session/request_permission` |
| SDK | Client arming fails if approval requires a prompt. Ask the agent to use `hooks.arm()` instead |
| One-shot `--print` | No hooks run |

## Coming from automations

Hooks replace automations without migrating armed registrations. Ask the agent to arm each one again.

- Caudra ignores `.caudra/automations/` and `~/.config/caudra/automations/`.
- The `/automations` command, the `--automation` flag, the `automations:` list in prompt profiles, and the `[automations]` table are gone.
- Handlers keep the event, `state`, `args`, and [untrusted text rules](#untrusted-text), but lose `http()`, secrets, and the messaging functions.
