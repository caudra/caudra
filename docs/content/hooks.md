---
title: "Hooks"
description: "Prompts and short TypeScript handlers a session arms to act on its own events and schedules (experimental)."
---

A hook belongs to one session and acts only while that session is open. An app runs with no session open, or has a UI or webhook.

A hook is a prompt or a short TypeScript handler that one session registers, together with the events that fire it, such as the session going idle, a goal finishing, or a schedule coming due. When an event fires the hook, Caudra either sends its prompt to the session or runs its handler once with the event in scope. That run is a firing. A handler decides with plain `if` statements whether to act, and acts through a few host functions: it can queue a message for the model, set a goal, or notify you.

Hooks are experimental and off by default.

## Hook or app

Use a hook when this session should act later on its own: post a reminder every morning, check the branch each time a turn ends, or continue a chain of goals. A hook stops acting when its session closes and picks up again when you resume it.

Use an [app](/docs/apps/) when the work must run with no session open, keep a UI, or answer a webhook. For a single objective, a [completion goal](/docs/commands/#completion-goals) is enough.

## Turn them on

Set `hooks = true` under `[experimental]` in the global `caudra.toml`, then restart Caudra:

```toml
[experimental]
hooks = true
```

The `message_received`, `work_finished`, and `commission_finished` events also need `agent_messaging = true`. See [Experimental features](/docs/configuration/#experimental-features).

While the switch is off, Caudra offers no `/hooks` command or status chip, the `code` tool has no `hooks` module, and no hook fires. Turning the switch off keeps the hooks that sessions registered. The session limits live in the global [`[hooks]`](/docs/configuration/#hooks) table.

## Arm a hook

The agent arms hooks with the `hooks` module of the [`code`](/docs/code/#tools-reached-from-code) tool. Ask for what you want, such as "remind me to write the standup notes at 9 on weekdays", and the agent writes the spec:

```js
await hooks.arm({
  name: "standup",
  description: "Asks for the standup notes on weekday mornings",
  on: [{ kind: "schedule", cron: "0 9 * * 1-5" }],
  action: { prompt: "Write today's standup notes from yesterday's commits." },
  timezone: "Europe/Berlin",
});
```

The builtin `caudra-hooks` [skill](/docs/skills/#the-builtins) gives the agent the full reference. A spec has these fields:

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

A prompt hook's `delivery` is `"settled"` by default, which starts a turn once the session settles. `"guide"` joins a running turn.

Caudra stores the hook in the session, with a digest over the spec and its args. `hooks.list()` shows every hook the session registered, `hooks.history(id)` its newest firings, and `hooks.disarm(id)` disarms it and drops its queued firings and messages. `hooks.arm("standup")` arms a registered hook again as it was.

A hook survives closing the session. Resuming the session arms again each hook that was armed when it closed, as long as its approval still holds, and fires `armed`. A [fork](/docs/sessions/#fork-boundaries) starts with no hooks, and deleting the session deletes them.

### Permissions

Arming a hook follows the session's [permissions](/docs/permissions/) like any other write. It asks as the `code` tool with the scope `hook:<name>`, and the prompt shows the whole registration: the prompt or handler, the events, the args, the limits, and the lifetime.

- YOLO, Auto, and autopilot arm a hook without asking, and so does an allow rule that names the hook or `hook:*`. A rule that allows every `code` call, such as `allow = ["*"]`, does not count, so arming still asks.
- A deny rule refuses the arming. Plan mode and read-only agents can list hooks but not arm them.
- An approval covers one registration. A change to any field of the spec or to an arg makes a new digest, and arming it asks again.
- `hooks.list()`, `hooks.history()`, and `hooks.disarm()` never ask.

```toml
[code]
allow = ["hook:standup"]
```

Caudra checks the mode, deny rules, and the pause again before a firing acts and before its message reaches the model. Plan mode or a deny rule added later stops a hook armed earlier from acting.

A hook that permissions armed without asking you, such as under YOLO, keeps acting only while arming it again would also skip the prompt. When the session leaves YOLO or Auto, autopilot disengages, an ask rule now covers it, or the rule that allowed it goes away, Caudra disarms the hook at once and tells the model why. Returning to YOLO does not arm it again. It stays listed as **needs approval** in `/hooks`, the status chip, the `# Hooks` reminder, and `hooks.list()`, until you approve arming it again. Arming it from `/hooks`, the web UI, the mobile app, or the agent's `hooks.arm()` shows a permission prompt with the whole registration. A hook you approved yourself keeps acting in the default mode.

Because a hook can be armed without a prompt, Caudra always shows what is armed. Before the next model request, a `# Hooks` reminder lists the armed hooks with their events, the hooks that need approval, and what changed since the last reminder, such as a pause, an expiry, or a hook that disarmed itself.

## Events

Each entry of `on` has a `kind`:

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

`after` is at most 24 hours. Missed schedule occurrences, such as those while the session was closed, collapse into the latest one. `catch_up: "once"`, the default, fires it late, and `catch_up: "skip"` drops it. An [app's schedule](/docs/apps/#schedules) has no `catch_up` key: `trigger_catch_up` under `[apps]` sets how many missed occurrences every app runs.

`message_received` only reads the message, so the model still receives it. It ignores messages that other sessions' hooks sent, so two hooks cannot keep each other going. `from_hooks: true` lifts that.

## Handlers

A handler is a TypeScript body with top-level `await`. Caudra type-checks it when it is armed and runs it in a fresh JavaScript isolate on each firing, with these names in scope:

- `event`, the firing's event. `event.trigger` names its kind, and `event.session` describes the session: its status, goal, cost, and title.
- `args`, the hook's args.
- `state`, a JSON object the hook keeps between firings. A completed or skipped firing saves the changes, and any other end discards them.

A handler acts through these functions:

| Function | What it does |
|----------|--------------|
| `message(text, { delivery?, expires? })` | Queues trusted text for the model. `"settled"`, the default, starts a turn once the session settles, and `"guide"` joins a running turn. `attach` shows untrusted data in a framed block |
| `set_goal(condition, { replace?, continuation_limit?, expires? })` | Sets the session goal and queues its first turn |
| `notify(text)` | Flashes the text in the status bar and sends a [terminal notification](/docs/notifications/) |
| `log(...parts)` | Adds a line to the firing's log |
| `now()` | Returns the time in the hook's time zone |
| `git_compare(base)` | Compares HEAD with a local branch, read-only |
| `decide(input, questions, { model?, timeout_ms? })` | Asks the [decision engine](#ask-the-decision-engine) questions about `input` |
| `rerank(query, candidates, { threshold?, top_k?, model?, timeout_ms? })` | Ranks up to 256 candidates against `query` with the decision engine |
| `skip(reason)` | Ends the firing without acting and saves `state` |
| `done(reason)` | Ends the firing, saves `state`, and disarms the hook. Its queued messages still go |

A handler cannot run shell commands, call MCP servers, send HTTP requests, read secrets, or message other sessions. When a firing needs more, it asks the session for a turn with `message()`, and that turn uses the normal tools under the session's current permissions.

A hook that tells the session when its branch falls behind `main`, once for each new commit there:

```ts
const compare = await git_compare(args.base);
if (compare === null) skip("not a git repository");
if (compare.behind === 0) skip(`up to date with ${args.base}`);
if (state.warned_at === compare.base_head) skip("already warned about this commit");
state.warned_at = compare.base_head;
await message(`This branch is ${compare.behind} commits behind ${args.base}. Rebase it before you push.`);
```

A failure of a call the handler may not make, untrusted text in `message()` or `set_goal()`, or a per-firing limit stops the firing at once. The handler can catch other errors, such as an active goal, with `try` and `catch`.

### Untrusted text

Text from outside the hook arrives as an `Untrusted` value: the session title, the model's last response, goal reasons, error messages, and messages from other sessions. Joining it to other text keeps the mark.

`message()` and `set_goal()` refuse untrusted text, because their text becomes the session's instructions. Without the mark, another session's message could steer your model through the hook. A handler can still act on what the text says:

- Methods such as `equals`, `contains`, `startsWith`, `matches`, and `length` return plain values, so `if (event.last_response.contains("BLOCKED"))` works.
- `value.oneOf(["done", "blocked"])` returns the matching string from the handler's own list.
- `parseInt`, `parseFloat`, `number`, and `bool` return plain numbers and booleans.
- The `attach` option of `message()` shows an untrusted value to the model as a framed JSON block after the trusted text.

The args you give when arming are trusted.

### Compare local Git branches

`git_compare("main")` finds the repository from the session's working directory and compares HEAD with `refs/heads/main`. It returns `null` outside a repository or when that branch is missing, and it never fetches or changes files.

The result is `{ branch, head, base_head, ahead, behind, operation }`. `head` and `base_head` are full SHAs. `ahead` and `behind` count the commits unique to each side, at most 10000 each. `operation` is `"merge"`, `"rebase"`, `"cherry_pick"`, `"revert"`, `"bisect"`, or `null`. `branch` is untrusted text, or `null` on a detached HEAD.

Each query has a five-second timeout, and a firing may make four.

### Ask the decision engine

`decide()` and `rerank()` ask the session's [decision engine](/docs/providers/#decision-endpoints). They take the same arguments as the `code` tool's [`decisions` module](/docs/code/#decisions-and-reranking), so a handler can judge an event before it acts:

```ts
const { by_name } = await decide({ reply: event.last_response }, [
  { type: "predicate", name: "blocked", instructions: "Does `reply` say the work is blocked?" },
]);
if (by_name.blocked.probability < 0.85) skip("not blocked");
await message("The last reply says the work is blocked. Ask me how to proceed.");
```

`input`, `query`, and `candidates` may hold untrusted values, which the engine reads as their text. The answers are trusted, so a probability or an index can steer the hook. The questions and the options must be trusted text, because an answer repeats a question's name and labels, and untrusted text in them stops the firing. `decide()` answers `{ answers, by_name }` without the `model` field the `code` tool returns. `rerank()` answers `[{ index, score }]`, best first.

The calls ask no permission and do not count as actions. A firing makes at most 8 of them together, and a ninth stops it. A failed call throws an error the handler can catch, with one of these kinds:

| Kind | When |
|---|---|
| `unavailable` | The session has no decision engine, the engine failed, or the firing stopped or ran out of time while it waited |
| `rate_limited` | The engine's rate limit or quota is spent |
| `invalid_argument` | A question or argument is malformed |

A pause, a disarm, or Caudra shutting down ends the call the firing waits on.

## Limits and safety

Hooks start turns while nobody watches, so limits apply to each firing, each hook, and each session.

**Each firing** runs for at most 2 minutes with 64 MiB of memory, and makes at most 32 actions, 4 of them `message` or `set_goal` calls, 64 log lines, 4 `git_compare` queries, and 8 `decide` or `rerank` calls. Reaching one stops it.

**Each hook** fires at most `max_per_hour` times in a rolling hour, 12 by default, and never more than `[hooks] max_per_hour`. `cooldown`, such as `"5m"`, sets the least time between two firings. `max_turns_per_hour` caps the turns its messages and goals start. After a failed firing, the next one waits 1 minute, doubling up to 30 minutes. A handler holds at most 64 KiB, `state` at most 64 KiB, and `args` at most 16 values.

**Each session** has limits that only the global [`[hooks]`](/docs/configuration/#hooks) table can set. Its hooks start at most `turns_per_hour` turns in a rolling hour, 6 by default, counting the turn each `set_goal` starts. `max_unattended_turns`, 3 by default, caps the turns that hook messages start in a row. Past it, the next message waits until you send one. A prompt hook sends a message, so each of its turns counts. A goal a hook sets does not count, and neither do the turns that continue it. The goal's continuation limit stops those, and so do [autopilot's budgets](/docs/autopilot/#budgets) while autopilot is engaged. When that goal ends met, the count goes back to 0, as it does when you send a message, but a pause stays.

A session runs at most 4 firings at once and queues at most 16 events. Turns a hook starts run in the session's current mode and permission mode.

### Pause

Esc Esc, Ctrl+C while a reply streams, cancelling a question form, and an SDK or ACP interrupt pause every hook of the session. So does `p` in `/hooks`. While the pause holds, running firings are cancelled, new events end as `paused` firings, and queued messages wait. Your next message lifts the pause, and so does `p`. The pause is saved with the session.

## The hooks modal

`/hooks` opens the hooks modal, and so does a click on the status bar chip. It lists the session's hooks, each with its events, its status, its next firing, and how its last firing ended. A hook that needs approval or expired says so. The first line shows whether the session's hooks run or are paused and why, and the turns they used this hour.

| Key | Action |
|-----|--------|
| `↑` `↓` | Select a hook |
| Enter | Show its newest firings |
| `d` | Disarm the hook, or arm it again. Arming one that needs approval shows a permission prompt first |
| `p` | Pause or resume every hook of the session |
| Esc | Close |

`/hooks arm NAME` arms a registered hook again, with the args as a JSON object after the name, and `/hooks disarm NAME` disarms it.

The status bar shows `[hooks · N]` while N hooks are armed. It turns amber while they are paused or one needs approval, and red with a failure count after a failed firing until you open `/hooks`. A message a hook delivered has its own row in the transcript, and clicking it opens `/hooks` on that hook.

## Storage

Hooks keep their data in `caudra.db` in the [state directory](/docs/configuration/#directory-layout), per session: each registration with its args and state, and each firing with its event, its actions, and its state change. Each hook keeps its newest 100 finished firings.

Resuming a session restores its hooks, their state, their waiting events, and their queued messages. Firings that were running when Caudra stopped end as `interrupted`. Caudra delivers each queued message and goal once, across restarts. A notification shows when the handler calls `notify`, so one sent just before a crash can be lost. Schedules and limit windows keep their marks, so a restart repeats no schedule occurrence. [Moving a session](/docs/sessions/#moving-sessions-to-another-directory) to another directory is refused while a firing runs.

## Autopilot

Hooks can see [autopilot](/docs/autopilot/), but they cannot engage it.

- `event.session.autopilot` is `null` while autopilot is off. While it is engaged, `owns_goal` says whether the active goal is the one autopilot set, and `waiting` whether an item autopilot left to you waits.
- `needs_input` fires with the kind `autopilot` when autopilot leaves a permission prompt, a question, or a plan to you.
- `set_goal()` fails with `goal_owned_by_autopilot` while autopilot owns the goal.
- Autopilot's answers and turns are not your input. They do not lift the pause or reset the `max_unattended_turns` count. Only a goal a hook set that ends met resets it.

## Other frontends

[SDK sessions](/docs/headless/#hooks) and sessions that [`caudra acp`](/docs/acp/#native-session-controls-experimental) starts run hooks too, and their clients list, arm, disarm, pause, and resume them through controls. The web UI and the [mobile app](/docs/mobile/) show the same controls. These sessions show no prompt to wait on and take no agent messages, so they refuse a hook with a `needs_input`, `message_received`, `work_finished`, or `commission_finished` event. An ACP client that arms a hook needing approval gets a `session/request_permission` for it. Caudra refuses an SDK client's arming of such a hook, because SDK sessions show no permission prompt for it. Ask the agent to arm it with `hooks.arm()` instead. One-shot `--print` runs no hooks.

## Coming from automations

Hooks replace automations. Caudra no longer reads scripts from `.caudra/automations/` or `~/.config/caudra/automations/`, and the `/automations` command, the `--automation` flag, the `automations:` list in system prompt profiles, and the `[automations]` table are gone. Armed automations are not carried over. Ask the agent to arm each one again as a hook. A handler keeps the event, `state`, `args`, and the untrusted-text rules, but loses `http()`, secrets, and the messaging functions.
