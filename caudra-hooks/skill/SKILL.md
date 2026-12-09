---
name: caudra-hooks
description: Arm, list, disarm, and debug hooks, the prompts or short TypeScript handlers a session runs on a schedule or when it goes idle, needs input, finishes a goal, or receives a message. Use when the user wants this session to remind, check, or continue something on its own.
---

# Writing Caudra hooks

A hook belongs to one session and acts only while that session is open. An app runs with no session open, or has a UI or webhook.

Use a hook when this session should act on its own later, such as posting a reminder every morning, checking the branch each time a turn ends, or continuing a goal chain. Use an app (the `caudra-app-dev` skill) when the work must run with no session open, keep a UI, or answer a webhook.

Hooks need `hooks = true` under `[experimental]` in the global `caudra.toml`. The `code` tool reaches them as the `hooks` module, and only the session's main agent has one.

## 1. Arming a hook

`hooks.arm(spec)` registers the hook and arms it. A spec with the name of a hook the session already has replaces that hook.

```js
const armed = await hooks.arm({
  name: "standup",
  description: "Asks for the standup notes on weekday mornings",
  on: [{ kind: "schedule", cron: "0 9 * * 1-5" }],
  action: { prompt: "Write today's standup notes from yesterday's commits." },
  timezone: "Europe/Berlin",
});
```

It returns the hook's `id`, the `digest` of its registration, and `next`, its next scheduled firing in Unix milliseconds. The digest covers every field of the spec and the values of its args, so changing any of them, even the description, makes a new digest.

The spec has these fields:

- `name`: lowercase letters, digits, and single hyphens, at most 64 bytes. It is also the hook's id.
- `description`: one line for the session's reminder and `/hooks`. It defaults to the name.
- `on`: 1 to 8 events that fire the hook (section 2).
- `action`: one of these three shapes:
  - `{ prompt: "text", delivery?: "settled" | "guide" }` is fixed text the session receives as a message. With `"settled"`, the default, it starts a turn once the session settles. With `"guide"`, it joins a running turn.
  - `{ source: "code" }` is a TypeScript handler body (section 3). The handler picks each message's delivery, so `hooks.arm` refuses a `delivery` beside `source`.
  - `{ source: { file: "hooks/check.ts" } }` reads the handler from a `.ts`, `.js`, `.mts`, or `.mjs` file of at most 64 KiB inside the session's working directory. `hooks.arm` reads it once, when you call it, under the `file_read` permission rules, and refuses a path through a symbolic link. Editing the file later changes nothing until you arm the hook again.
- `args`: values the handler reads as `args`, such as `{ base: "main", max: 3 }`. Each arg takes its type from its value: a string, an integer, a float, `true` or `false`, or a list of strings.
- `limits`: `{ max_per_hour, max_turns_per_hour, cooldown }` (section 5).
- `expires`: how long the hook stays armed, such as `"8h"`, at most `"30d"`. The time counts from the arming and keeps running while the session is closed. Once it passes, the hook disarms before it fires again, drops the messages it still had queued, and `hooks.list()` shows it as expired. Arming it again starts a new lifetime.
- `timezone`: an IANA zone such as `"Europe/Berlin"` for schedules and `now()`. It defaults to the machine's.

`hooks.arm("standup")` arms a registered hook again with the registration it had.

The other calls are these:

- `hooks.list()` returns every hook the session registered: its id, name, kind, events, digest, whether it is armed or paused and why, its next firing, its last outcome, and `expires`, when its lifetime ends. Times are Unix milliseconds. The reason is "expired" once the lifetime passed.
- `hooks.history(id, { limit })` returns the newest firings first, at most 50, each with its event, status, reason, error and line, and times.
- `hooks.disarm(id)` disarms the hook and drops its queued firings and messages.

`hooks.history()` and `hooks.disarm()` throw a `not_found` error for an id the session never registered.

Tell the user what you armed and when it next fires.

## 2. Events

Each entry of `on` has a `kind`:

- `{ kind: "schedule", cron: "0 9 * * 1-5", catch_up?: "once" | "skip" }` fires on a five-field cron in the hook's time zone. `catch_up: "once"`, the default, fires once for the times the session was closed.
- `{ kind: "idle", after?: "10m" }` fires when a turn ends and the session waits for the user, optionally once it has waited that long.
- `{ kind: "needs_input", after?: "5m", inputs?: [...] }` fires while the session waits on a permission prompt, a question, a plan, a login, a plugin, held messages, or autopilot.
- `{ kind: "goal_finished", verdicts?: ["met", "impossible", "cleared", "stalled"] }` fires when the session's goal ends.
- `{ kind: "message_received", senders?, topics?, audiences?, from_hooks? }` fires on agent messages to the session. `from_hooks: true` also fires on messages other hooks sent. The hook only reads the message, and the session's model still receives it.
- `{ kind: "work_finished", groups?, states? }` fires when group work this session published completes, fails, is cancelled, or pauses.
- `{ kind: "commission_finished", assignees?, states? }` fires when a commission the session requested ends.
- `{ kind: "armed" }` fires once each time the hook is armed, including when the session resumes.

A wait such as `after` is at most 24 hours.

## 3. Handlers

A source hook runs its handler body in a fresh isolate on each firing. The body is TypeScript with top-level `await`. Load `caudra-hooks/hooks.d.ts` for the declarations it compiles against, with every event's fields. These names are in scope:

- `event`: the firing's event. `event.trigger` names its kind, and `event.session` describes the session: its status, goal, cost, and title.
- `args`: the hook's args, typed from their values.
- `state`: a JSON object the hook keeps between firings. Change it in place. A completed or skipped firing saves it, and any other end discards the changes.

These functions act:

- `message(text, { delivery?, expires? })` queues trusted text for the session's model. With `delivery: "settled"`, the default, it starts a turn once the session settles. With `"guide"`, it joins a running turn.
- `set_goal(condition, { replace?, continuation_limit?, expires? })` sets the session's goal and queues its first turn.
- `notify(text)` shows a desktop or terminal notification at once. Unlike a message, it is not queued, so a crash right after the call can lose it.
- `log(...parts)` writes a line to the hook's log.
- `now()` returns the firing's clock in the hook's time zone, with `date`, `weekday`, `hour`, and `minute`.
- `git_compare(base)` compares the current branch with the local branch `base`: `ahead`, `behind`, `head`, `base_head`, and any merge or rebase in progress. It returns `null` outside a repository.
- `decide(input, questions, { model?, timeout_ms? })` asks the session's decision engine every question about `input` in one request, in the same shape as the `code` tool's `decisions.decide`. Read `by_name[name]`.
- `rerank(query, candidates, { threshold?, top_k?, model?, timeout_ms? })` ranks up to 256 strings or small objects against `query` and returns `[{ index, score }]`, best first.
- `skip(reason)` ends the firing at once and saves `state`.
- `done(reason)` ends the firing, saves `state`, and disarms the hook. The messages it queued still go.

Text from outside the hook is untrusted, such as a peer's message, the model's last response, a goal's reason, or a session title. `message()` and `set_goal()` refuse text built from it, and a firing that tries stops with an error. Test an untrusted value with its methods, such as `equals()`, `contains()`, `matches()`, and `oneOf()`. To show it to the model, pass it to `message()` as `attach`, which the model sees in a framed block.

`decide()` and `rerank()` take untrusted text in `input`, `query`, and `candidates`, and their answers are trusted, so a probability or an index can steer the hook. The questions and options must be trusted, because the answer repeats their names and labels. Without a decision engine, both throw a `HookError` of kind `unavailable`, which the handler can catch. They ask no permission and cost no action.

## 4. Examples

A prompt hook on a schedule:

```js
await hooks.arm({
  name: "tidy-todos",
  description: "Asks for a TODO sweep every Friday afternoon",
  on: [{ kind: "schedule", cron: "0 16 * * 5" }],
  action: { prompt: "List the TODO comments added this week and propose which to fix." },
});
```

A source hook on idle that tells the session when its branch falls behind `main`, once for each new commit on `main`. Save the handler as `hooks/behind-base.ts`:

```ts
const compare = await git_compare(args.base);
if (compare === null) skip("not a git repository");
if (compare.behind === 0) skip(`up to date with ${args.base}`);
if (state.warned_at === compare.base_head) skip("already warned about this commit");
state.warned_at = compare.base_head;
await message(
  `This branch is ${compare.behind} commits behind ${args.base}. Rebase it before you push.`,
);
```

Then arm it:

```js
await hooks.arm({
  name: "behind-base",
  description: "Warns when the branch falls behind its base",
  on: [{ kind: "idle" }],
  action: { source: { file: "hooks/behind-base.ts" } },
  args: { base: "main" },
  limits: { max_turns_per_hour: 2 },
});
```

## 5. Limits

- A hook fires at most `max_per_hour` times in a rolling hour. Without it, the hook takes `[hooks] max_per_hour` from `caudra.toml`, 12 by default, and a hook may not set more than that. `cooldown`, such as `"5m"`, sets the least time between two firings.
- `max_turns_per_hour` caps the turns the hook's messages and goals start. It may not exceed `[hooks] turns_per_hour`, which caps the turns every hook of the session starts together, 6 by default. Both count the turn a `set_goal` starts.
- `[hooks] max_unattended_turns`, 3 by default, caps the turns hook messages start in a row with no message from the user. Past it, the next `message` waits. A prompt hook's turns count, because it sends a message. A goal a hook sets does not count, and neither do the turns that continue it. Its `continuation_limit` and autopilot's budgets stop those. When that goal ends `met`, the count goes back to 0, so a hook that works through goals and sends one message after them keeps running.
- A firing runs for at most 2 minutes and 64 MiB of memory. It makes at most 32 actions, 4 of them `message` or `set_goal` calls, 64 log lines, 4 `git_compare` calls, and 8 `decide` or `rerank` calls. One call past the `git_compare` or the `decide` and `rerank` limit stops the firing, and `try` cannot catch it.
- A handler holds at most 64 KiB, `state` at most 64 KiB, and `args` at most 16 values.
- A failing hook backs off, from one minute doubling up to 30 minutes.

## 6. Permissions

Arming a hook follows the session's permissions like any other write. It asks as the `code` tool with scope `hook:<name>`, and the prompt shows the whole registration, with the action, the events, the limits, and the args. A rule in `permissions.toml` can name one hook, or every hook as `hook:*`:

```toml
[code]
allow = ["hook:standup"]
```

- In YOLO mode, or with an allow rule that names the hook or `hook:*`, `hooks.arm` arms it without a prompt. An allow rule written for every `code` call, such as `allow = ["*"]`, does not count, and arming still asks.
- A hook armed without a prompt disarms before it acts again once arming it would prompt: the session leaves YOLO or Auto, autopilot disengages, an ask rule now covers it, or its allow rule goes away. It stays listed in `hooks.list()`, the `# Hooks` reminder and `/hooks` with a reason that starts with "needs approval" until you arm it again and the user approves.
- An approval covers one registration, the one its digest names. A change to any spec field or arg makes a new digest, and arming it asks again.
- Plan mode, read-only agents, and deny rules refuse `hooks.arm`, and a hook that is already armed stops acting while they hold.
- `hooks.list()`, `hooks.history()`, and `hooks.disarm()` ask nothing and work in every mode.
- Esc Esc, Ctrl-C during a turn, or cancelling a question pauses every hook of the session and holds their queued messages until the user sends the next message.

## 7. Debugging

When a hook does not act, call `hooks.list()` first. A paused hook names its reason, and its last outcome says how the last firing ended. Then call `hooks.history(id)`. A failed firing names the error and the handler line it came from, and a skipped one gives the reason you passed to `skip()`. The user sees the same in `/hooks`.
