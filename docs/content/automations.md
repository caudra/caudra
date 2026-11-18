---
title: "Automations"
description: "TypeScript scripts that react to session events and schedules (experimental)."
---

An automation is a short TypeScript script that reacts to events in one session. Its header names the triggers it waits for, such as the session going idle, a goal finishing, or a schedule coming due. When one fires, the body runs once with the event in scope, and that run is a firing. The body decides with plain `if` statements whether to act. It acts through a few host functions: it can queue a message for the model, set a goal, notify you, call an HTTP endpoint, message other sessions, or start a workflow.

Use one when a session should keep working while nobody types, act on a schedule, guard its own spending, or answer other sessions. For a single objective, a [completion goal](/docs/commands/#completion-goals) is enough. For one multi-agent plan that runs to a result, write a [workflow](/docs/workflows/). An automation can also start a workflow and act on its result.

Automations are experimental and off by default.

## Turn them on

Set `automations = true` under `[experimental]` in the global `caudra.toml`, then restart Caudra:

```toml
[experimental]
automations = true
```

Triggers and actions that reach other sessions also need `cross_session_messaging = true`, and those that start or watch workflows need `workflows = true`. Each switch is independent. A script that uses a feature that is off stays in the catalog as invalid, with a reason such as `needs experimental.workflows`. See [Experimental features](/docs/configuration/#experimental-features).

While the switch is off, Caudra offers no `/automations` command, `--automation` flag, or status chip. The `code` tool's `automation` module is unavailable, and Caudra arms nothing. Turning the switch off keeps the automations, args, and state that sessions saved.

The session limits live in the global [`[automations]`](/docs/configuration/#automations) table. The builtin `caudra-automation-dev` skill teaches the agent to write automations, and it is on by default while automations are on. Set `automation_dev = false` under [`[plugins.skill]`](/docs/configuration/#plugins-skill) to remove it.

## Arm one

A script does nothing until you arm it in a session. Arming takes args, so one script can serve many sessions with different goals, files, or commands.

- `/automations arm NAME` arms it in the current session, with the args as a JSON object after the name: `/automations arm goal-chain {"goals": ["The login tests pass"]}`. `/automations disarm NAME` disarms it, and Space in the [inspector](#the-inspector) does both.
- `--automation NAME` arms it in the session Caudra starts with. `NAME=JSON` gives the args inline and `NAME=@FILE` reads them from a file. Repeat the flag for more automations, naming each once.
- The `automations:` list in the frontmatter of a [system prompt profile](/docs/system-prompts/) arms each entry when a session starts with the profile or switches to it. An entry is a name, or a map with `name` and `args`. Switching to a profile that lacks an entry disarms what the previous profile armed.
- `arm: "always"` in the header of a user script arms it in every session as the session starts. Every arg then needs a `default_value`. No other scope can use it.
- SDK clients send `automation_arm`. See [Headless Mode](/docs/headless/#automations).

A profile that arms two automations, one of them with args:

```yaml
---
automations:
  - join-swarm
  - name: goal-chain
    args: {goals: ["The login tests pass", "The signup tests pass"]}
---
```

Arming checks the args against the script's declarations. A missing required arg, an undeclared name, or a value of the wrong type refuses the arming with the reason.

Args are saved with the session. Resuming it arms each automation again with its stored args and fires `armed` with reason `resume`. A profile's args only seed the first arming, so args you changed later survive. `--automation NAME=…` replaces the stored args, and a bare `--automation NAME` keeps them. An automation you disarmed stays disarmed on resume, even when a profile or `arm: "always"` lists it, until you arm it again. When a script edit makes the stored args invalid, the automation stays disarmed until you fix them in the inspector.

## Where scripts live

| Scope | Location | Trust |
|-------|----------|-------|
| Session | `<state>/sessions/<id>/automations/<name>.ts` | trusted by location, visible only to this session |
| Project | `<project root>/.caudra/automations/<name>.ts` | per exact SHA-256 digest |
| User | `~/.config/caudra/automations/<name>.ts` | trusted as written |
| Bundled | shipped inside Caudra by a feature you turned on, such as [pstack](/docs/skills/#pstack) | trusted as shipped |

Debug builds use `~/.config/caudra-debug/automations/` instead, following the platform directory rule in [Configuration](/docs/configuration/#directory-layout). A session on a remote workspace or a sandbox loads user and bundled scripts only, because its project lives on another machine.

`automation.list()` reports the resolved `session_dir`, `project_dir`, and `user_dir`. Use these paths rather than guessing. A session script survives closing and reopening that session, and deleting the session removes it. When tools run remotely, `session_dir` is absent. The agent must report that session scripts are unavailable rather than write the script into another scope.

A script ends in `.ts` or `.js`, and its name without the extension must equal `meta.name`. It is a regular UTF-8 file of at most 64 KiB, and a symlink is refused. Caudra no longer runs `.rhai` files. The list shows one as invalid with a link to this page, so rewrite it as `<name>.ts`. A file that breaks a rule stays in the list as invalid, with the reason. Caudra reads the directories again whenever it lists the catalog, arms a script, or starts a session, so a fixed file shows up without a restart. When scopes hold the same name, session wins over project, then user, then bundled. The winner lists the scopes it hides, so a file with a bundled script's name replaces it.

A bundled script has no file. Its path in the inspector reads `builtin:<provider>/<name>.ts`, and `o` has nothing to open. It appears while its feature is on and disappears when you turn the feature off. A bundled script that is armed when its feature goes off keeps running until the session restarts, and the resumed session disarms it and keeps its args, as it does for a deleted file. Bundled scripts cannot use `arm: "always"`.

A project script arms only after its digest is trusted. Select it in `/automations` and press `t`, which shows the digest you approve. Approving the agent's `automation.arm` request also trusts the exact digest shown in its permission prompt. The digest is SHA-256 over the exact bytes together with the automation language and host ABI versions, so changing one byte makes the script untrusted again. A script cannot grant trust or arm another script.

## Write one

A script is a header and a body:

```ts
export const meta = {
    name: "run-the-tests",
    description: "Ask for a test run when the final response does not mention the test command",
    triggers: [{ kind: "idle" }],
    limits: { max_per_hour: 4 },
    args: {
        command: { type: "string", default_value: "make test", description: "The test command" },
    },
};
if (event.started_by.kind === "user") state.asked = 0;
if (event.outcome !== "completed") skip(`the turn ended ${event.outcome}`);
if (event.last_response.contains(args.command)) skip(`the response mentions ${args.command}`);
const asked: number = state.asked ?? 0;
if (asked >= 2) skip("asked twice since the last turn a person started");
state.asked = asked + 1;
await message(`Run ${args.command} and fix any failures before you finish.`);
```

The header is the first statement, `export const meta = { … };`. Caudra reads it without running the script, so it holds only literals. It names and describes the script, lists one to eight triggers, and declares the limits, the args, and what the body may reach: `network` origins and `secrets` for `http()`, `messaging` targets, and `workflows`. A call outside those declarations stops the firing.

The body runs top to bottom once per firing as the body of an async function, with `event`, `state`, `args`, and `meta` in scope. Conditions are plain `if` statements. `skip(reason)` ends a firing without acting and records why, and `return` ends it early. Actions are calls to host functions, and each returns a promise to `await`.

Caudra type-checks the script against its own declarations when it validates or arms it, and a type error refuses the script with its line and column. `args` is typed from the header's args, and `event` from its triggers, so checking `event.trigger` narrows the event to that trigger's fields. A `.js` file is checked the same way, with no annotations needed.

The agent can write one for you. The builtin `caudra-automation-dev` [skill](/docs/skills/#the-builtins) holds the full reference: every header key, event field, and host function, and the parts of TypeScript that trip people up. The agent writes the file, validates it with `automation.validate()` in a [`code`](/docs/code/#tools-reached-from-code) snippet, and arms it with `automation.arm(name, { args })`.

For an ad-hoc reminder, a follow-up after a goal, or a check while waiting, the agent uses session scope. A todo fits work in the current turn, and a goal fits one objective to pursue until it is met. The agent checks the catalog for a free name, writes into `session_dir`, validates, then asks to arm. If you deny arming, it reports that the script remains disarmed without retrying or writing elsewhere. A one-shot script calls `done(reason)` last, after acting, as the [follow-up pattern](#follow-up) shows.

Arming through the agent asks for permission unless a rule, YOLO, or autopilot approves. Disarming and deleting ask too, except for session scripts, which need no prompt by default. Your deny or ask rules still take precedence. The prompt shows the action, name, scope, path, digest, triggers, args, and network, secrets, messaging and workflow capabilities. An untrusted project script also shows `trusts digest`, so approval grants trust to those exact bytes. A script changed during approval is refused. Plan mode refuses these changes. `automation.list`, `.validate` and `.history` never prompt.

`automation.disarm(name)` stops the automation in this session and drops its queued firings and deliveries. `automation.delete(name)` disarms it here, removes its regular session, project, or user file, and rescans the catalog. Bundled scripts and symlinks cannot be deleted. Other open sessions keep their armed source until disarmed or restarted, even if a catalog rescan no longer finds its file. Permission scopes are `read`, `arm:<name>`, `disarm:<name>` and `delete:<name>`. Session disarm and delete use `disarm-session:<name>` and `delete-session:<name>`. An allow rule for `automation` with scope `arm:*` covers arming only.

### Triggers

| Kind | Fires when | Options |
|------|------------|---------|
| `armed` | the automation is armed: at launch, on resume, when you arm it again, and when the pause latch clears | none |
| `idle` | the session settles after a busy period and stays settled for `after` | `after` |
| `needs_input` | the session has waited on you for `after`, such as at a permission prompt, a question, a plan, or an item [autopilot](#autopilot) left to you | `after`, `inputs` |
| `goal_finished` | the session goal ends as met, impossible, or cleared by an error. When `verdicts` lists `stalled`, it also fires when the run stops on a goal that made no progress and the goal stays active | `verdicts` |
| `schedule` | an occurrence comes due, `every` a period or `at` a time of day | `every` or `at`, `weekdays`, `catch_up` |
| `message_received` | a message from another session or a script reaches this session | filters and `consume`, under [Messaging](#messaging) |
| `work_finished` | consumer-group work this session published reaches an outcome | `groups`, `states` |
| `workflow_finished` | a workflow run in this session finishes | `workflows`, `statuses` |

`idle` and `needs_input` fire once per transition, and the opposite edge cancels a pending `after`, so `after: "2m"` waits for two quiet minutes. `every` is at least one minute, counted from arming. `at` takes `"HH:MM"` in the script's `timezone`, and `weekdays` limits it to the days you list. Missed occurrences, such as those while the session was closed, collapse into the latest one. `catch_up: "once"`, the default, fires it late, and `catch_up: "skip"` drops it.

### Actions

| Function | What it does |
|----------|--------------|
| `message(text)` | Queues trusted text for the model. `delivery: "guide"` joins a running turn, `attach` adds untrusted data, and `expires` drops a message that waited too long |
| `set_goal(condition)` | Sets the session goal and queues its kickoff turn. `replace: true` replaces an active goal, unless [autopilot](#autopilot) owns it |
| `notify(text)` | Flashes the text in the status bar and sends it as a [terminal notification](/docs/notifications/). SDK clients receive it as an `automation_notice` message |
| `http(request)` | Sends one request to an origin in `meta.network`, with credentials from the variables in `meta.secrets` |
| `send`, `reply`, `publish`, `broadcast` | Message other sessions, as [Messaging](#messaging) describes |
| `release(reason)` | Ends the firing and hands a consumed message back to the model |
| `start_workflow(name, args)` | Starts a workflow run, as [Workflows](#workflows) describes |
| `pause_automations(reason)` | Sets the session's pause latch, as Esc Esc does |
| `done(reason)` | Ends the firing and disarms only the calling automation once the firing commits, without dropping its queued messages |
| `skip(reason)` | Ends the firing without acting and records why |
| `log(...parts)` | Adds a line to the firing's trace |
| `now()` | Returns the time in the script's time zone |
| `git_compare(base)` | Compares HEAD with a local branch without an action or model turn |

Messages wait in an outbox until the session can take them, and the model receives each one under a header that names the automation. `http()` sends each request once, without retries, and every status comes back as an answer. The script names environment variables for its secrets and never sees their values, and the history keeps only the names. Caudra reads those variables from its own environment and the global `.env` file. A project `.env` cannot set them. Loopback and private hosts stay out of reach unless the global config sets `allow_private_network = true`.

A call the header does not allow, untrusted text in `message()` or `set_goal()`, or a per-firing limit stops the firing at once, and no `catch` or `finally` runs. Other failures, such as an active goal or an unknown recipient, reject the call with an `AutomationError` whose `kind` names the failure, which `try` and `catch` can handle. A firing that fails or stops keeps none of its state changes, and effects it already caused stay.

`done(reason)` ends the firing at once, as `skip` does, so no code after it runs and its state changes commit. Its required reason may be untrusted text and appears in history. The call counts toward the firing's action ceiling, but bypasses `cooldown` and `max_per_hour`. Re-arming enables the automation again with its state intact.

Messages wait until their firing finishes. When `done()` applies, the delivered message tells the model that the automation disarmed itself and quotes its reason as data. Failed or stopped firings deliver their queued messages without that notice.

Before the next model request, a bounded `# Automations` reminder lists armed scripts with their scopes and triggers. It explains changes made outside the agent's automation tool, including user controls, self-disarms, startup arming, pauses, restore failures, and session moves. Unchanged sessions add no reminder, except after compaction. Sessions that have not used automations add none.

### Compare local Git branches

`git_compare("main")` discovers the repository from the session's working directory and compares HEAD with `refs/heads/main`. It resolves with `null` outside a repository or when that branch is missing. The query never fetches or changes files.

The result is `{ branch, head, base_head, ahead, behind, operation }`. `head` and `base_head` are full SHAs. `ahead` and `behind` count commits unique to each side, capped at 10000 each. `operation` is `"merge"`, `"rebase"`, `"cherry_pick"`, `"revert"`, `"bisect"`, or `null`.

`branch` is untrusted text, or `null` on a detached HEAD. The other fields are trusted. Compare `branch` to a known name with `equals()` rather than joining it into a model instruction.

Each query has a five-second timeout and costs no action. A firing may call it four times. Failures with kind `timeout`, `unavailable`, or `invalid_argument` can be caught. `unavailable` includes remote tool execution, and `invalid_argument` means the base is not a valid local branch name.

Caudra's contributor checkout includes `.caudra/automations/sync-main.ts`, which uses this query to notice changes on local `main` without starting a model turn when nothing moved. It checks every 15 minutes, when armed, and when the session becomes idle. An idle session gets a sync request that waits for background work to settle. A working session gets one guidance message per base SHA asking it to add `Sync with main` after its current todo. The policy asks the agent to read incoming changes, preserve unfinished work, merge at a safe point, and run `make check`. It never asks for a rebase, a push, or a change in the main checkout. Trust the script in `/automations` and arm it in each worktree session with `/automations arm sync-main`.

### Untrusted text

Text from outside the script arrives as an `Untrusted` value: the session title, the model's last response, error messages, goal reasons, messages from other sessions, workflow reports and results, and HTTP responses. As a string, it is an opaque token, so joining it to other text with `+`, a template literal, `join()`, or `JSON.stringify` keeps the mark.

`message()` and `set_goal()` refuse untrusted text, because their text becomes this session's instructions. Without the mark, another session's message or a web page could steer your model through the script. Every other host function accepts untrusted text.

A script can still act on what the text says:

- Methods such as `equals`, `contains`, `startsWith`, `matches`, and `length` return plain values, so `if (event.last_response.contains("BLOCKED"))` works. Comparing an untrusted value with `===` is a type error.
- `value.oneOf(["done", "blocked"])` returns the matching string from the script's own list.
- `parseInt`, `parseFloat`, `number`, and `bool` return plain numbers and booleans. `parseJson` returns an untrusted structure, and its fields stay untrusted until one of those methods reads them.
- The `attach` option of `message()` shows an untrusted value to the model as a framed JSON block after the trusted text. It is the only way to show such text to the model.

Cutting text joined from an untrusted value with `slice()` or `substring()` breaks its token, and a host function stops the firing when it receives the broken text. The value's own `slice()` keeps the mark. The args you give when arming are trusted. Args passed to `start_workflow()` lose the mark, because workflow args are data, so pass outside text only to a workflow that treats its args as material for its agents.

### State and args

`state` is a JSON object the automation keeps in one session, empty until a firing commits something. A firing commits its changes when it completes: it runs to the end, returns, skips, releases, or calls `done()`. A firing that fails, is stopped, or is cancelled commits nothing. One firing per automation runs at a time, so firings never race on `state`. It holds at most 64 KiB, keeps untrusted values marked, and survives disarming, new args, and script edits.

A `done()` request applies in the same transaction as the completed firing's commit. A failed, stopped, or cancelled firing leaves the automation armed. A successful self-disarm keeps messages already queued by that firing for delivery.

Each commit raises the state's revision, and a write applies only at the revision it read. When you save an edit while a firing runs, the firing loses. It commits nothing, and its trace says so. When a firing commits while you edit, your save is refused, and the editor stays open and names the newer revision.

Args are typed. A script declares each one as a `string`, `int`, `float`, `bool`, or `list` of strings, with an optional `default_value`, `min` and `max`, `choices`, and a description. An arg without a default is required. Args cannot change the header, so triggers, limits, and capabilities stay as the script wrote them.

## Limits and safety

Automations start turns while nobody watches, so limits apply to each firing, each automation, and each session.

**Each firing** may use a compute budget of 2,000 interrupt polls, about ten million simple loop iterations, 64 MiB of memory, 16 MiB of arguments for calls that have not returned, 120 seconds of wall time including host calls, 32 actions, 64 log lines, 4 calls to `message` and `set_goal` together, 4 `git_compare` queries, and 65,536 values or 16 MiB made by the methods of untrusted values. Reaching any of them stops it.

**Each automation** takes `max_per_hour` and `cooldown` from the `limits` in its header. `max_per_hour` counts the firings that act per rolling hour, 12 by default and 600 at most. `cooldown` is the shortest gap between two of them, none by default and 24 hours at most. A firing counts against these rate limits when it calls a host function other than `now`, `git_compare`, `log`, `skip`, `release`, `done`, `pause_automations`, and the methods of untrusted values. Its first rate-limited action checks the limits, so a firing that only reads, logs, or skips costs nothing. When a limit refuses, the firing stops before acting and keeps no state. What happens to its event depends on the trigger:

- `armed`, `goal_finished`, `message_received`, `work_finished`, and `workflow_finished` happen once. Their event is deferred and retried once the limit allows, and later events wait behind it.
- `idle`, `needs_input`, and `schedule` recur. Their event is recorded as `rate_limited` and not retried.

After a failed firing, the automation's next acting firing waits 1 minute, doubling up to 30 minutes. A firing that acts and completes resets this backoff, and so does arming again.

An `idle` or `schedule` trigger that queues a message on every firing can keep starting turns. Set `max_per_hour` to bound recurring work and call `done()` when it is finished. For one-shot reminders, call `done()` last, after queuing the message.

Each automation queues at most 16 events and runs one firing at a time. A newer `armed`, `idle`, `needs_input`, or `schedule` event replaces a waiting one of its kind, and a full queue drops its oldest event. A session runs at most 4 firings at once.

**Each session** has limits that cover all of its automations together. Only the global config can set them:

| Key | Default | Effect |
|-----|---------|--------|
| `turns_per_hour` | `20` | Turns automations may start per rolling hour. Messages wait in the outbox until there is room |
| `max_unattended_turns` | unset | Stops automation-started turns after this many since your last prompt |
| `allow_private_network` | `false` | Lets `http()` reach loopback and private hosts |

When automation-started turns keep ending in error, the next delivery waits 1 minute, doubling up to 30 minutes. A clean run or your next prompt resets it. Turns an automation starts run in the session's current mode and permission mode.

**The pause latch** stops every automation in the session. These set it: Esc Esc while the session works, Ctrl+C while a reply streams, cancelling a question form, an SDK interrupt, `p` in the inspector, and a script's `pause_automations()`. While it holds, running firings are cancelled, later events are recorded as `paused` without running, and triggers consume no messages. Your next prompt clears it, and so does `p`. Clearing it fires `armed` with reason `unpaused`, so a script can pick up where it stopped. The latch is saved with the session.

## The inspector

`/automations` opens the inspector, and so does a click on the status bar chip. The list on the left holds a row for the session, then this session's catalog grouped as Armed, Available, Needs trust, and Invalid, then [other sessions](#other-sessions). An automation row shows its status, its scope, and how long ago it last fired and how that firing ended. `/` filters the list.

The right pane shows the sections of the selection:

| Selection | Sections |
|-----------|----------|
| The session | Overview: the pause latch and who set it, the turns this hour and the next free slot, unattended turns, the delivery backoff, and what keeps the session from settling. Firings: those of every automation, merged. Outbox |
| An automation | Overview: description, scope, path, digest, trust, how it was armed, triggers with their next due times, limits and their use, the failure backoff, and capabilities. Firings, State, and Args |

**Firings** are grouped as Waiting, Running, and Finished. A row shows the time, the trigger, the status and duration, and a one-line summary: the first action, the skip or release reason, or the error. Quiet skips with the same trigger and reason merge into one row with a count. Enter opens a firing as a trace: the event as a JSON tree with untrusted text marked, each action in call order with its status, the error, and the state change. A queued message shows why it waits, such as a full `turns_per_hour` or an open modal, and later the outcome and cost of the turn it started. Enter on an action opens its request and result.

**The outbox** lists the messages and goals that automations queued for the model, each with why it waits. `x` drops one.

**State** shows the committed state as a JSON tree, with untrusted values wrapped as `{"$untrusted": …}`. **Args** lists each declared arg with its type, default, description, and current value. `e` edits either one as JSON. A save checks the shape and the size and applies with the revision check described in [State and args](#state-and-args). Saving args arms the automation again. Removing an `$untrusted` wrapper marks that value trusted. Only a person can make that choice.

The other keys arm and disarm, trust a project script at the digest shown, pause, clear state, drop a waiting firing, open the script, and copy a firing as Markdown. See [Keybindings](/docs/keybindings/#context-specific).

The status bar shows `[auto · N]` while N automations are armed. A failed firing turns it red with a failure count until you open the inspector, and flashes a notice such as `goal-chain failed (/automations)`, at most once a minute per automation. A message an automation delivered has its own row in the transcript, and clicking it opens its firing.

### Dry runs

`r` on a finished firing of this session runs its event again against the script file as it is on disk now, so you can try an edit before you arm it again. The run uses the session's current args, or else the stored or default ones, and a copy of the current state. `now()` returns the time of the original firing.

Deliveries, messages, releases, notifications, and pauses are recorded instead of performed. `start_workflow()` returns a placeholder run id. `http()` answers from the original firing's journal when the request matches, and otherwise gets the stub `{ status: 0, body: "", json: null }`. Each action in the result is badged `recorded`, `journal`, or `stubbed` by how it was answered. `Math.random()` and `Date` give the values the original firing saw.

Capability checks and per-firing limits apply. A dry run reports what the automation limits would have done, but runs anyway and spends none of their allowance. It needs no trust, because it performs nothing.

`git_compare()` is not journaled. Inspector dry runs answer `null` without reading a repository. Validation instead supplies a canned comparison one commit behind, so it exercises code that reacts to new commits.

The result appears at the top of Firings with a `dry run` badge until you select another row in the list or close the inspector. Dry runs are never stored. Enter opens the result like a firing, with the state change it would have committed and the state revision it ran against, and a note says when the script changed since the original firing. A firing whose event was cut for storage, or that matches no trigger of the current script, cannot be replayed, and the row says why. SDK clients send `automation_dry_run`, as [Headless Mode](/docs/headless/#automations) describes.

### Other sessions

Below this session's catalog, the list shows the other sessions that have an armed automation or a firing in the last 7 days, newest activity first, at most 50. Each shows its title and its `@name`, which stays known while the session is offline. With cross-session messaging on, sessions in the live peer directory are marked online.

Selecting one of their automations shows its Overview, Firings, and State, read again every 5 seconds while it stays selected. The view is read-only, with no controls, editors, or dry runs. Enter and copy work as they do for this session. `/` filters by name, description, and session title or `@name`.

An `--ephemeral` session keeps its own database. Other sessions never list it, and its inspector lists no other session.

## Messaging

With cross-session messaging on, an automation can take part in a group of sessions on this machine. [Cross-session messaging](/docs/messaging/) covers names, topics, broadcasts, and consumer groups.

`message_received` fires when a message from another session or a script reaches this session. Its options filter by audience, topic pattern, sender `@name`, script label, and whether the message was queued or held for your review. By default it ignores what other sessions' automations send, so two automations cannot keep each other going. `from_automations: true` lifts that.

With `consume: true`, the trigger takes each message it matches from the model and hands it to the automation alone. The message goes back to normal delivery when the firing calls `release()`, fails, or is stopped, and when its event is dropped. When a firing completes without releasing the message, the model never receives it. Only messages already admitted as queued are consumed, so a held message still waits for your review.

Sending needs the `messaging` capabilities in the header:

| Function | Sends | Needs |
|----------|-------|-------|
| `reply(text)` | an answer to the sender of the consumed message | `reply: true` |
| `send(to, text)` | a direct message to an `@name` | a matching entry in `send` |
| `publish(topic, text)` | a message on a topic, which also queues work in the consumer groups on it | the topic in `publish` |
| `broadcast(text)` | a message to every session that receives broadcasts | `"broadcast"` in `publish` |

A message goes out as the session, marked as the automation's. Recipients see `sender_kind: "automation"` and the automation's name, and their inbound policy judges it as it judges the session's own messages. An automation can send while the session waits on you, or after a failed run stopped its automatic wakes. The rate limits and group limits apply, a ReadOnly session cannot send, and the message history records every message.

`work_finished` follows the consumer-group work that this session published, from its model and its automations alike. It fires when an item completes, fails, or is cancelled, and when it pauses if `states` includes `"paused"`. `event.session.work` shows the item the session holds and the items it paused that still wait for an outcome.

## Workflows

With workflows on, an automation can start runs and act on their results. `meta.workflows` lists the workflows that `start_workflow(name, args)` may start. The run belongs to the session and goes on in the background, and the call returns its `run_id` and display name. A session holds at most 4 active runs, shared with the model's `workflow` module. A project workflow still needs its own approval in `/workflows`. Esc Esc closes background admission until your next prompt, and a start fails until then.

`workflow_finished` fires when a run in this session reaches a final status, whoever started it, and carries its report and result as untrusted values. A run that finishes while the session is closed does not fire. Every completion also starts a model turn, as it does without automations. See [Workflows](/docs/workflows/).

## Storage

Automations keep their data in `caudra.db` in the [state directory](/docs/configuration/#directory-layout), and each session holds its own:

- the binding of each automation the session armed, with its scope, how it was armed, its args, its state, and the marks of its limits and schedules
- the text of each script version a firing ran
- each firing, with its event, its actions, and the state change it committed

Each automation keeps its newest 100 finished firings per session, and waiting ones are never trimmed. A firing stores at most 256 KiB, and its event at most 64 KiB. Past that, a body keeps a short preview and the trace says so.

Resuming a session restores its bindings, state, waiting events, and outbox, so the inspector shows the same history. Firings that were running when Caudra stopped end as `interrupted`. Waiting `armed`, `idle`, `needs_input`, and `schedule` events are dropped, because resume fires `armed` again and schedules catch up. Schedules, limit windows, and the `work_finished` cursor keep their marks, so a restart repeats no schedule occurrence or work outcome.

A [fork](/docs/sessions/#fork-boundaries) starts with no automations, args, or state. [Trimming](/docs/sessions/#retention) a session deletes its firings, actions, and script versions, and keeps its bindings and state. [Moving a session](/docs/sessions/#moving-sessions-to-another-directory) to another directory is refused while a firing runs. The move interrupts waiting firings and disarms project scripts, because they belong to the old project. Session, user, and bundled scripts stay armed. Deleting a session removes its session-scoped script directory. An [ephemeral session](/docs/sessions/#ephemeral-sessions) keeps its own `caudra.db`, which goes away at exit with everything in it.

## Autopilot

Scripts can see [autopilot](/docs/autopilot/), but they cannot engage it.

- `event.session.autopilot` is `null` while autopilot is off or not engaged. While it is engaged, it is an object. `owns_goal` is true when the active goal is the one autopilot set, and `waiting` is true while an item autopilot left to you waits.
- A `goal_finished` event carries `autopilot`, which is true when the goal that finished was autopilot's.
- `needs_input` fires with the kind `autopilot` when autopilot leaves a permission prompt, a question, or a plan to you. The kind is in the default `inputs`, so [page-me](#page-me) pages you for it. While autopilot is still deciding, the session does not wait on you, and nothing fires.
- `set_goal()` fails with `goal_owned_by_autopilot` while autopilot owns the goal, even with `replace: true`. `catch` can handle it. While autopilot is engaged and owns no goal, it keeps a goal that an automation set moving.
- Autopilot's answers and the turns it starts are not your input. They do not clear the pause latch or reset the count for `max_unattended_turns`. Its turns do not pass through the outbox, so `turns_per_hour` does not limit them.

## Other frontends

SDK and ACP sessions run automations too. The client arms and inspects them with controls. Firings arrive as `system` messages in an SDK session and as [`_caudra/event` notifications](/docs/acp/#additional-events) in an ACP session. Neither shows a prompt to wait on or takes part in cross-session messaging, so a script with a `needs_input`, `message_received`, or `work_finished` trigger, or with `meta.messaging`, is invalid there. See [Headless Mode](/docs/headless/#automations) and [ACP](/docs/acp/#native-session-controls-experimental).

One-shot `--print` sessions run no automations. `--print` and `caudra acp` both refuse `--automation`.

## Patterns

These scripts are the examples Caudra's test suite replays against scripted events, ordered from one session on its own to a swarm. A script that needs switches besides `automations` to load lists them.

<!-- caudra-docgen:automation-patterns -->

### follow-up

Send one follow-up after twenty minutes, then disarm.

```ts
export const meta = {
    name: "follow-up",
    description: "Send one follow-up after twenty minutes, then disarm",
    triggers: [{ kind: "schedule", every: "20m" }],
    limits: { max_per_hour: 1 },
    args: {
        text: { type: "string", description: "The follow-up instruction", example: "Check whether the test run has finished." },
    },
};
await message(args.text);
done("sent");
```

### retry-overload

Resume after rate-limit and overload errors.

```ts
export const meta = {
    name: "retry-overload",
    description: "Resume after rate-limit and overload errors",
    triggers: [{ kind: "idle", after: "1m" }],
    limits: { max_per_hour: 4 },
};
if (event.outcome === "error" && (event.error_kind === "rate_limit" || event.error_kind === "overloaded")) {
    await message("The previous turn stopped on a provider error. Continue where you left off.");
}
```

### keep-going

Work through a backlog file during work hours.

```ts
export const meta = {
    name: "keep-going",
    description: "Work through a backlog file during work hours",
    triggers: [{ kind: "idle", after: "2m" }],
    limits: { max_per_hour: 6 },
    args: {
        file: { type: "string", default_value: "TODO.md", description: "Backlog with checkboxes" },
        from_hour: { type: "int", default_value: 9, min: 0, max: 23 },
        until_hour: { type: "int", default_value: 18, min: 1, max: 24 },
    },
};
const t = now();
if (t.weekday === "sat" || t.weekday === "sun" || t.hour < args.from_hour || t.hour >= args.until_hour) skip("outside work hours");
if (event.outcome !== "completed") skip(`the last turn ended ${event.outcome}`);
if (event.last_response.contains("BACKLOG EMPTY")) skip("the backlog is empty");
await message(`Continue with the next unchecked item in ${args.file}. When none remain, reply with BACKLOG EMPTY.`);
```

### timebox

Ask a turn that has worked for an hour to wrap up.

```ts
export const meta = {
    name: "timebox",
    description: "Ask a turn that has worked for an hour to wrap up",
    triggers: [{ kind: "schedule", every: "5m" }],
    limits: { cooldown: "30m" },
};
const minutes = Math.floor((now().unix - event.session.status_since) / 60);
if (event.session.status === "working" && minutes >= 60) {
    await notify(`Still working after ${minutes} minutes`);
    await message("You have worked on this for an hour. Finish the current step, then summarize progress and what remains.", { delivery: "guide", expires: "10m" });
}
```

### goal-chain

Pursue a list of goals in order, starting with the first when armed.

```ts
export const meta = {
    name: "goal-chain",
    description: "Pursue a list of goals in order, starting with the first when armed",
    triggers: [{ kind: "armed" }, { kind: "goal_finished" }],
    args: {
        goals: { type: "list", min: 1, description: "Goal conditions, in order" },
        continuation_limit: { type: "int", default_value: 24, min: 1, max: 100 },
    },
};
const finished: string[] = state.done ?? [];
if (event.trigger === "goal_finished" && event.condition === state.current) {
    state.current = null;
    if (event.verdict !== "met") {
        await notify(`goal-chain stopped: verdict ${event.verdict}`);
        return;
    }
    finished.push(event.condition);
    state.done = finished;
} else if (event.session.goal !== null) {
    skip("another goal is active");
}
const next = args.goals.find((goal) => !finished.includes(goal));
if (next === undefined) {
    await notify(`goal-chain: all ${args.goals.length} goals are met`);
    return;
}
state.current = (await set_goal(next, { continuation_limit: args.continuation_limit })).condition;
```

### standup

Write standup bullets at 09:00 on weekdays and post them to Slack.

```ts
export const meta = {
    name: "standup",
    description: "Write standup bullets at 09:00 on weekdays and post them to Slack",
    triggers: [
        { kind: "schedule", at: "09:00", weekdays: ["mon", "tue", "wed", "thu", "fri"], catch_up: "skip" },
        { kind: "idle" },
    ],
    network: ["https://hooks.slack.com"],
    secrets: ["SLACK_STANDUP_URL"],
    timezone: "Europe/Berlin",
};
if (event.trigger === "schedule") {
    await message("Summarize yesterday's commits in this repository as three standup bullets. Reply with only the bullets.");
} else if (event.automations.includes(meta.name) && event.outcome === "completed") {
    await http({ method: "POST", url_env: "SLACK_STANDUP_URL", json: { text: event.last_response } });
}
```

### spend-guard

Pause automations once this session has spent $20.

```ts
export const meta = {
    name: "spend-guard",
    description: "Pause automations once this session has spent $20",
    triggers: [{ kind: "idle" }],
    arm: "always",
};
if ((event.session.cost ?? 0) > 20) {
    await pause_automations("spend-guard: this session passed $20");
    await notify("Automations paused: this session has spent over $20.");
}
```

### page-me

Push a phone notification when the session has waited on me for 10 minutes.

```ts
export const meta = {
    name: "page-me",
    description: "Push a phone notification when the session has waited on me for 10 minutes",
    triggers: [{ kind: "needs_input", after: "10m" }],
    network: ["https://ntfy.sh"],
    secrets: ["NTFY_URL", "NTFY_TOKEN"],
    arm: "always",
};
const asks: Partial<Record<InputKind, string>> = {
    permission: `approve ${event.tool}`,
    plan: "review a plan",
    auth: "sign in again",
    autopilot: "take over from autopilot",
};
await http({
    method: "POST",
    url_env: "NTFY_URL",
    bearer_env: "NTFY_TOKEN",
    headers: { Title: "Caudra is waiting" },
    body: `${event.session.title} needs you to ${asks[event.input] ?? `answer a ${event.input}`}`,
});
```

### goal-webhook

Post goal outcomes and record blockers when a goal is impossible.

```ts
export const meta = {
    name: "goal-webhook",
    description: "Post goal outcomes and record blockers when a goal is impossible",
    triggers: [{ kind: "goal_finished" }],
    network: ["https://hooks.example.com"],
    secrets: ["HOOK_TOKEN"],
    arm: "always",
};
const response = await http({
    method: "POST",
    url: "https://hooks.example.com/caudra",
    bearer_env: "HOOK_TOKEN",
    json: { session: event.session.title, verdict: event.verdict, reason: event.reason },
});
if (event.verdict === "impossible" && response.status === 200) {
    await message("The goal was judged impossible. Record what blocked it in BLOCKERS.md.", { attach: event });
}
```

### nightly-review

Review the day's commits at 02:00 and post the report to Slack.

Needs `experimental.workflows`.

```ts
export const meta = {
    name: "nightly-review",
    description: "Review the day's commits at 02:00 and post the report to Slack",
    triggers: [
        { kind: "schedule", at: "02:00", catch_up: "skip" },
        { kind: "workflow_finished", workflows: ["review-changes"] },
    ],
    workflows: ["review-changes"],
    network: ["https://hooks.slack.com"],
    secrets: ["SLACK_REVIEW_URL"],
};
if (event.trigger === "schedule") {
    state.run = (await start_workflow("review-changes", { scope: "commits from the last 24 hours on main" })).run_id;
} else if (event.run_id === state.run) {
    await http({ method: "POST", url_env: "SLACK_REVIEW_URL", json: { text: `Nightly review ${event.status}\n\n${event.report}` } });
}
```

### ci-watch

Poll GitHub Actions on main and publish new failures to ci.failures.

Needs `experimental.cross_session_messaging`.

```ts
export const meta = {
    name: "ci-watch",
    description: "Poll GitHub Actions on main and publish new failures to ci.failures",
    triggers: [{ kind: "schedule", every: "10m" }],
    network: ["https://api.github.com"],
    secrets: ["GITHUB_TOKEN"],
    messaging: { publish: ["ci.failures"] },
};
const response = await http({
    method: "GET",
    url: "https://api.github.com/repos/acme/app/actions/runs",
    query: { branch: "main", per_page: "1" },
    bearer_env: "GITHUB_TOKEN",
    headers: { Accept: "application/vnd.github+json", "User-Agent": "caudra-ci-watch" },
});
if (response.status !== 200) {
    await log(`GitHub returned ${response.status}`);
    return;
}
const run = response.json?.get("workflow_runs").at(0);
const id = run?.get("id").number();
if (run === undefined || id === null || id === undefined || id === state.last_run) return;
state.last_run = id;
if (run.get("conclusion").equals("failure")) {
    await publish("ci.failures", `CI failed on main: ${run.get("display_title")} ${run.get("html_url")}`);
}
```

### join-swarm

Announce this worker on swarm.status when it starts or resumes.

Needs `experimental.cross_session_messaging`.

```ts
export const meta = {
    name: "join-swarm",
    description: "Announce this worker on swarm.status when it starts or resumes",
    triggers: [{ kind: "armed" }],
    messaging: { publish: ["swarm.status"] },
};
if (event.reason !== "launch" && event.reason !== "resume") skip("armed by hand");
await publish("swarm.status", `${event.session.name} is online`);
```

### status-beacon

Publish this worker's status when it changes, checked every 5 minutes.

Needs `experimental.cross_session_messaging`.

```ts
export const meta = {
    name: "status-beacon",
    description: "Publish this worker's status when it changes, checked every 5 minutes",
    triggers: [{ kind: "schedule", every: "5m" }],
    messaging: { publish: ["swarm.status"] },
};
const s = event.session;
const held = s.work.held;
const status = held === null ? s.status : `${s.status} on ${held.group}/${held.work}`;
if (status === state.last) return;
state.last = status;
await publish("swarm.status", `${s.name} is ${status}`);
```

### status-desk

Answer status questions from other sessions without a model turn, and pass every other direct message to the model.

Needs `experimental.cross_session_messaging`.

```ts
export const meta = {
    name: "status-desk",
    description: "Answer status questions from other sessions without a model turn, and pass every other direct message to the model",
    triggers: [{ kind: "message_received", audiences: ["direct"], consume: true }],
    limits: { max_per_hour: 30 },
    messaging: { reply: true },
};
if (event.sender === null) release("a script cannot take a reply");
if (event.text.trim().toLowerCase().oneOf(["status", "status?"]) === null) release("not a status question");
const s = event.session;
const goal = s.goal?.condition ?? "none";
await reply(`${s.name} (${s.title}) is ${s.status}. Goal: ${goal}.`);
```

### work-nudge

Ask the agent to report group work it paused without an outcome, once per item.

```ts
export const meta = {
    name: "work-nudge",
    description: "Ask the agent to report group work it paused without an outcome, once per item",
    triggers: [{ kind: "idle" }],
    limits: { max_per_hour: 6 },
};
const item = event.work.find((w) => w.pause_reason === "completion_required");
if (item === undefined) return;
if (item.work === state.last) {
    await notify(`Work item ${item.work} in ${item.group} paused again and needs you`);
    return;
}
state.last = item.work;
await message(`Work item ${item.work} in group ${item.group} paused because your turn ended without an outcome. Finish it, then report with work_assignment.`);
```

### task-tracker

React to the outcomes of tasks this coordinator published.

Needs `experimental.cross_session_messaging`.

```ts
export const meta = {
    name: "task-tracker",
    description: "React to the outcomes of tasks this coordinator published",
    triggers: [{ kind: "work_finished", groups: ["swarm-tasks"], states: ["completed", "failed", "paused"] }],
    limits: { max_per_hour: 30 },
};
if (event.state === "completed") {
    await message("A swarm task finished. Check its result, then publish follow-up tasks to swarm.tasks if any remain.", { attach: event });
} else {
    await notify(`Swarm task ${event.work} is ${event.state} after ${event.attempts} attempts`);
}
```

### commission-watch

Hand a completed commission back to the model and tell the user about the rest.

Needs `experimental.cross_session_messaging`.

```ts
export const meta = {
    name: "commission-watch",
    description: "Hand a completed commission back to the model and tell the user about the rest",
    triggers: [{ kind: "commission_finished" }],
};
const assignee = event.assignee ?? "an agent";
if (event.state === "completed") {
    await message(`Commission ${event.commission} from ${assignee} completed. Check its result before relying on it.`, { attach: event });
} else {
    await notify(`Commission ${event.commission} for ${assignee} ended as ${event.state}`);
}
```

### ci-triage

Start a root-cause run for each CI failure, instead of waking the model.

Needs `experimental.cross_session_messaging` and `experimental.workflows`.

```ts
export const meta = {
    name: "ci-triage",
    description: "Start a root-cause run for each CI failure, instead of waking the model",
    triggers: [{ kind: "message_received", topics: ["ci.failures"], senders: ["@ci-watcher"], scripts: ["nightly-ci"], consume: true }],
    workflows: ["root-cause"],
    limits: { max_per_hour: 2 },
};
await start_workflow("root-cause", { failure: event.text }, { agent_budget: 24 });
```

### research-desk

Answer research requests from other sessions with deep-research.

Needs `experimental.cross_session_messaging` and `experimental.workflows`.

```ts
export const meta = {
    name: "research-desk",
    description: "Answer research requests from other sessions with deep-research",
    triggers: [
        { kind: "message_received", audiences: ["direct"], consume: true },
        { kind: "workflow_finished", workflows: ["deep-research"] },
    ],
    workflows: ["deep-research"],
    messaging: { reply: true, send: ["*"] },
};
const requests: Record<string, { to: string; message: string }> = state.requests ?? {};
if (event.trigger === "message_received") {
    if (event.sender === null || !event.text.startsWith("research:")) release("not a research request");
    const run = await start_workflow("deep-research", { query: event.text.slice(9) });
    requests[run.run_id] = { to: event.sender, message: event.message_id };
    try {
        await reply(`Started ${run.name}. The report follows when it finishes.`);
    } catch (error) {
        await log(`Could not acknowledge the request: ${(error as AutomationError).message}`);
    }
} else if (event.run_id in requests) {
    const request = requests[event.run_id];
    delete requests[event.run_id];
    await send(request.to, `Report from ${event.name} (${event.status})\n\n${event.report}`, { reply_to: request.message });
}
state.requests = requests;
```

<!-- /caudra-docgen:automation-patterns -->
