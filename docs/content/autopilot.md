---
title: "Autopilot"
description: "Keep a session moving toward its goal while you are away."
---

Autopilot answers prompts and reviews stalls so a session can keep working toward its goal while you are away.

A separate model call supplies the answer, much as the [goal evaluator](/docs/commands/#completion-goals) judges a goal. Caudra calls this model the *delegate*.

- The delegate sees your own words, the goal, a bounded tail of the conversation, and the item it decides. It never runs tools.
- When the delegate cannot decide safely, it leaves the item to you and tells you.
- Use autopilot with a [completion goal](/docs/commands/#completion-goals) when a task should run to the end without you. [Hooks](/docs/hooks/) decide *when* a session acts, and autopilot keeps the session from stopping once it does.

## Engage it

Only you can engage autopilot. Scripts, profiles, and the model cannot turn it on.

| How | What it does |
|-----|--------------|
| `/autopilot` | Engages without a goal. On an engaged session it opens the status panel |
| `/autopilot <goal>` | Sets the goal as `/goal <goal>` does, and engages with autopilot owning it. On an engaged session it replaces the goal |
| `/autopilot off` or `/autopilot stop` | Disengages |
| `/autopilot model` | Picks the model for the `Autopilot` job |
| `/autopilot log` | Opens the [log](#the-log) of what autopilot did in this session, engaged or not |
| `--autopilot` | Engages the session Caudra starts with, in the terminal UI, `-p`, and the SDK |
| `autopilot_start` | Engages from an SDK client. See [Headless Mode](/docs/headless/sdk/#autopilot) |

Engaging autopilot resets its [budget](#budgets). A `# Autopilot` reminder tells the model that answers may come from a delegate while you are away. The reminder asks the model to ask only when the answer changes the outcome, and to ask through `question` where it can.

### Before you leave it alone

Autopilot can engage without content screening or a usable delegate model. The `Autopilot engaged` row is then followed by a notice that says what to do.

| Notice | What it means | What to do |
|--------|---------------|------------|
| `No decision endpoint is active` | Nothing screens fetched pages or tool output, so injected text can lead autopilot to approve calls | Add an endpoint with `/login`, or select one with `caudra decisions use <name>`. Then turn on content screening |
| `Content screening is off` | An endpoint is active, and [`content_screening`](/docs/configuration/#decisions-features) is `off` | Turn it on in `/decisions` |
| `Autopilot's model <model> cannot be used` | The model bound to the `Autopilot` job lacks a provider or a usable provider account. A bound model is never replaced, so every item is left to you | Pick another with `/autopilot model`, or sign in to its provider |

- Caudra checks the bound model and provider sign-in without sending a model request. The notices leave autopilot engaged and stay out of the [log](#the-log).
- In `-p` the notices go to stderr, and SDK clients receive them as `caveat` events. See [Headless Mode](/docs/headless/sdk/#autopilot).

### Owned goals

Autopilot owns only a goal set as part of engaging it.

| Goal set by | Owned by autopilot |
| --- | --- |
| `/autopilot <goal>` | Yes |
| `autopilot_start` with a goal | Yes |
| `-p --autopilot` with a `/goal <condition>` prompt | Yes |
| You, by hand, while autopilot is engaged | No |
| A hook | No |

- Without an owned goal, autopilot keeps whatever goal is active moving. With no goal at all, it only keeps the session from stalling.
- Replacing or clearing an owned goal by hand drops the ownership, and autopilot stays engaged.

### When it ends

Autopilot stays engaged while an item waits for you. It ends in these cases:

- You stop it.
- Its owned goal is met, or the evaluator confirms it impossible.
- A [budget](#budgets) runs out.
- An unrecoverable error occurs, or retries of a provider error run out.

When autopilot ends, Caudra adds a transcript row, notifies you, and tells the model that you answer again.

- When a goal that autopilot does not own finishes, autopilot keeps running.
- Messages you type leave autopilot engaged, and it keeps working after them.

## What it answers

The autopilot delegate handles permission prompts, questions, and plans, and reviews stalls such as goal loop limits or provider outages.

### Permission prompts

Autopilot can approve a call once unless the prompt belongs to a reserved class.

```mermaid
flowchart TD
  call[Call would prompt without Auto] --> mode{Auto mode?}
  mode -->|yes| auto{Auto decides?}
  auto -->|yes| settled[Use the Auto decision]
  auto -->|no| prompt[Prompt reaches delegate]
  mode -->|no| prompt
  prompt --> reserved{Reserved class?}
  reserved -->|no| any[Allow once, deny with guidance, or leave to you]
  reserved -->|yes| limited[Deny with guidance or leave to you]
```

In [Auto mode](/docs/permissions/auto-mode/), Auto screens calls first. The delegate sees only the prompts Auto leaves for you. YOLO never prompts.

| Prompt | What the delegate may do |
|--------|--------------------------|
| Any prompt outside the classes below, including one an `ask` rule raised | Allow once, deny with guidance, or leave it to you |
| Prompts that plan mode raises | Deny with guidance, or leave it to you |
| Tools and calls that always prompt | Deny with guidance, or leave it to you |
| Protected files and commands, such as `.git`, `.ssh`, dotenv files, and file redirects | Deny with guidance, or leave it to you |
| `sudo`, `su`, `doas`, `eval`, `source`, and command lines Caudra cannot read | Deny with guidance, or leave it to you |
| Any prompt while content screening has tightened the session | Deny with guidance, or leave it to you |

- An `ask` rule alone keeps Auto from deciding, but lets the delegate approve the call once. Use a `deny` rule for a call that must never run.
- An approval is always for this call only. The delegate never adds a rule or a lifetime grant.
- A denial reaches the model as `Autopilot guidance:` followed by the reason, so the model can choose another way.
- Prompts from subagents and background tasks reach the delegate too, because they share the session's permissions.
- A permissions reload while the delegate decides cancels the decision, and the prompt is asked again under the new rules.
- With no one to answer, as in `-p`, the delegate still decides. A prompt it leaves to you is denied with `Autopilot left this for a human, and none is present.`

For permission prompts, the delegate sees your words, the assistant's own text and calls, and the request. The request includes the tool input, resources, reason for asking, and any engine advice. The delegate sees no tool results. See [Safety](#safety) for the limits of this protection.

Content screening tightens the session when it flags a result, or when enforced screening withholds a result it could not screen in full. [Content screening](/docs/permissions/auto-mode/#decision-engine-advice) needs the decision engine. Without the decision engine, nothing tightens the session this way.

### Questions

The autopilot delegate answers `question` forms, MCP server forms, and questions the assistant asks in prose.

For a `question` tool form, the delegate gives one answer for each question. An answer may pick listed options or give its own text.

- The answer reaches the model marked as autopilot's, and it never counts as your requirement.
- The delegate answers a [deferred question](/docs/sessions/background-tasks/#deferred-questions) that the agent asked with `background: true` the same way, even after the run that asked it ends.
- A question you put off with `F4` is yours, and the delegate leaves it to you.

The delegate also answers a form that an MCP server shows during the main agent's tool call, as [Server questions](/docs/mcp/#server-questions) describes. The card lists each answer as autopilot's. These requests wait for you:

- a request to open a link
- a form from Executor
- a form with no fields
- a form with a field that looks like a credential
- a form from a subagent's call

When the assistant asks in prose instead, two steps run in order at the end of the turn:

1. The [question-tool nudge](/docs/configuration/#question-tool-nudge) runs first, unchanged. When it fires, the assistant asks again through `question`, and the delegate answers the form.
2. Where the nudge did not fire, autopilot checks whether the reply asks you something. If it does, the delegate replies, says the work is done, or leaves it to you.

- The nudge fires at most once for each message you type, and autopilot answers never renew that allowance.
- With the nudge in `advise`, most prose questions in the terminal UI become forms, which the delegate answers. That costs one extra model turn each time the nudge fires.

### Plans

In plan mode, the autopilot delegate reviews the assistant's plan before anything else runs. It can approve the plan, send revisions, or leave it to you.

Approving switches to build mode and starts a turn that implements the plan, as approving the plan card does. The implement message is autopilot's, and it resets the [stalled-work count](/docs/context/#stalled-work-after-compaction) as your approval would.

### Stalls

A stall is a point where a run would end or fail without you. Autopilot reviews it instead.

| Stall | Without autopilot | With autopilot |
|-------|-------------------|----------------|
| Goal loop cap | The run ends and the goal stays | The delegate reviews the progress and continues with guidance, or leaves it to you |
| A goal makes no progress for three turns in a row | The run ends and the goal stays | The same review. Continuing allows one more turn, so the next turn without progress is reviewed again |
| A goal waits on a change outside the session | The run ends and the goal is checked again after 1, 2, 4, 8, and 16 minutes, then every 30 minutes, for eight waits | No review until the waits run out, which is the stall above |
| `max_turns` reached | The run ends | The same review |
| Steering exhausted on unusable output | The run fails | The same review |
| The evaluator says the goal is impossible | The goal finishes | The delegate gives one second opinion for each goal. It agrees, or continues the work with guidance |
| A provider error that stays after the usual retries | The run fails | The run retries after 1, 2, 4, 8, and 16 minutes, then every 30 minutes, up to `error_retries`, each with a fresh retry budget. Calls that already ran never run again. When the retries run out, autopilot ends |
| An unrecoverable error, such as a rejected request | The goal is cleared and the run fails | Autopilot ends |
| Group work taken and not reported | The run ends | One reminder for each item asks the agent to report it with `messaging.complete_work` in the `code` tool |

- After three consecutive decisions to continue, autopilot leaves the fourth review to you. Only your input resets this count.
- When a review continues, the stall's own notice does not appear, and the decision row takes its place. When the review leaves the stall to you, you see what you would see without autopilot.
- Provider sign-in that needs you still waits for you, with an urgent notification.

## Budgets

Each engagement has its own budget, set in the global [`[autopilot]`](/docs/configuration/#autopilot) table. When a budget runs out, autopilot ends and the goal stays active.

| Key | Default | Counts |
|-----|---------|--------|
| `max_continuations` | `100` | Turns that start without you while autopilot is engaged. `0` removes the limit |
| `max_cost` | unset | API-billed spend since engaging, in USD |
| `max_minutes` | unset | Minutes since engaging while the session is open |
| `error_retries` | `5` | Retries of one provider error |

- A continuation is any turn that starts without you: goal continuations, delegate replies, revisions and guidance, retries, todo and question-tool reminders, the unreported-work reminder, the implement turn, and the check-in after a resume. The turn that follows a [compaction](/docs/context/) does not count.
- Spend covers the session's own turns, its subagents, the goal evaluator, and the delegate, wherever the price is known. Subscription spend is shown in the status panel and is never capped.
- The limits are live in the terminal UI. An edit applies from the next turn, to engagements that are already running too. Lowering a limit below what an engagement has used ends it at its next check.
- Headless runs and `-p` read the limits once, at startup.
- Most autopilot continuations stay inside the current run. `[agent]` settings, MCP servers, and a profile that you change in the meantime apply when that run ends, as they do for a goal loop.

### Engagements without a continuation limit

With `max_continuations = 0`, an engagement can run for days, for example in a session that a [hook](/docs/hooks/) gives a goal every morning.

- The footer chip then counts continuations without a limit.
- `max_cost`, `max_minutes`, and `error_retries` still end the engagement.
- Each goal's own continuation limit still stops its loop, and autopilot reviews that stall as usual.
- The [limit on consecutive reviews](#stalls) still applies.

## See what it does

Autopilot shows each decision where you would otherwise have answered.

| Where | What you see |
| --- | --- |
| Transcript | A row with its reason for every decision, and for the start and end of each engagement. Click a decision row to open what autopilot said, what happened next, which agent it was for, and what it cost. Delegate replies are marked as autopilot's, during the session and after a resume |
| Cards | A prompt, question, or plan card that the delegate is deciding says so, and does not take focus. When the delegate leaves it to you, the card says why, takes focus, and notifies you |
| Footer | A chip, `[autopilot · 12/100]` or `[ap]` in a narrow terminal, shows the continuations used against the limit. It turns amber while an item waits for you |
| Status panel | Opens from the footer chip, or with `/autopilot` on an engaged session. Its `Status` tab shows the goal and who owns it, budget use, the model, and waiting items. Its `Log` tab is [the log](#the-log). `s` stops autopilot, `m` picks its model, and `Esc` closes the panel |
| [Pane status](/docs/notifications/#persistent-pane-status) | Reads as working while the delegate decides. An item left to you reads as blocked |
| Notifications | An item left to you is an urgent notification, and the end of autopilot is a notice. Both follow [`ui.notifications`](/docs/notifications/#configuration) |

### The log

The `Log` tab of the status panel lists what autopilot did in this session, newest first, under a header for each engagement. `/autopilot log` opens it at any time, so you can read an engagement after it ended.

A header says when the engagement ran, how it ended, how many decisions it made, and what it cost. Each entry records:

- what was decided, when, and in which engagement
- what the delegate was asked, such as the permission request with its command, up to 2 KiB
- what autopilot said, such as the guidance of a denial, the text of a reply, or the answers it picked
- its reason
- what happened next: the action applied, you answered first, you took the card, a reload or a rule settled it, the run stopped, or you answered after autopilot left it to you
- the agent it was for, the model, the tokens, and the cost

| Key | What it does |
|-----|--------------|
| `f` | Cycles the filter: all entries, the ones left to you or answered by you, then each kind of decision |
| `y` | Copies the selected entry |
| `Enter` | Jumps to the entry's row in the transcript |
| `Tab` | Switches between `Status` and `Log` |

- Caudra keeps the last 2,000 decisions and 200 engagements per session. Deleting the session removes them. Forks start without them.
- Decisions made before preview 9 keep only their one-line record, and the panel shows them under `Earlier decisions`.
- Notifications never carry what the log holds.
- SDK clients read the same log with [`autopilot_log`](/docs/headless/sdk/#autopilot).
- The delegate reads its recent decisions in the engagement, and sees where you answered instead of it, so it can follow your lead.

## Stop it or take over

To take over a decision from autopilot, click the card or press any key on it. The delegate stops deciding that item.

- On a question or a plan card, the key also does what it always does, including `F2`.
- On a permission card, the first key only takes the card, so you read the request before you answer it.

These controls stop autopilot. See [Keybindings](/docs/keybindings/#context-specific).

- `/autopilot off`, or `s` in the status panel
- `Esc Esc`
- `Ctrl+C` while a turn streams
- `Cancel` on a question form
- `interrupt` or `autopilot_stop` from an SDK client

`Esc Esc`, `Ctrl+C`, `Cancel`, and `interrupt` also pause [hooks](/docs/hooks/#pause), as they do without autopilot. `/reload`, `/cd`, and a profile switch keep autopilot engaged.

## Resume

Resuming a session keeps autopilot engaged and preserves its budget use.

- When a goal is active, one goal check-in starts once the session settles, and it counts as a continuation.
- `/new` and a new tab start without autopilot.

## Safety

Autopilot can approve calls you have not seen. Before leaving a session unattended, check the [permission limits](#permission-prompts) and [startup notices](#before-you-leave-it-alone).

- Reserved calls need your approval or a rule you wrote.
- To let content screening block approvals, activate a [decision endpoint](/docs/providers/#decision-endpoints) and turn on [`content_screening`](/docs/configuration/#decisions-features).
- Injected text in a fetched page or file cannot reach the delegate directly through tool results. It can still influence the assistant's requests.
- Autopilot is not a security boundary. Use OS isolation, [stored rules](/docs/permissions/rules/#stored-rules), and read-only modes for what must never happen.

## Headless and CI

`--autopilot` works with `-p`. A `/goal <condition>` prompt then becomes the owned goal:

```sh
caudra -p --autopilot "/goal The test suite passes"
```

- With no one present, an item the delegate leaves to you becomes a denial.
- The result reports how autopilot ended. The exit code follows `is_error`, so a budget or error end fails the run, and a stall that autopilot recovered from does not.
- SDK clients engage with `autopilot_start`, stop with `autopilot_stop`, and read the state with `autopilot_status`. Autopilot events arrive as system messages. See [Headless Mode](/docs/headless/sdk/#autopilot) for the controls, the events, and the `autopilot` object in a `-p` result.
- ACP refuses `--autopilot`. An ACP client engages and stops autopilot with [`_caudra/autopilot/control`](/docs/acp/session-controls/#native-session-controls-experimental), and still gets each permission prompt while autopilot decides it.

## Hooks

[Hooks](/docs/hooks/) see autopilot, but they cannot engage it.

- `event.session.autopilot` is `null` while autopilot is off, and otherwise an object with `owns_goal` and `waiting`.
- `goal_finished` events carry `autopilot`, which is `true` when the goal was autopilot's.
- `needs_input` fires with kind `autopilot` when the delegate leaves an item to you. It is in the default inputs. While the delegate decides, nothing fires.
- `set_goal()` fails with `goal_owned_by_autopilot` while autopilot owns the goal, even with `replace: true`.
- Delegate answers and autopilot turns never count as your input, so they neither lift the hook pause nor reset the count for `max_unattended_turns`. A goal a hook set resets that count when it ends met.

See [Hooks](/docs/hooks/#autopilot) for the details.

## The model and its cost

The delegate runs on the `Autopilot` [model job](/docs/providers/#model-jobs). Bind it with `/autopilot model` or in `/model`.

- While the job is unbound, it follows `Best`, and falls back to the chat model last.
- A bound model is never replaced. When it cannot be reached, or its answer is invalid three times, the delegate leaves the item to you with the reason.
- Each attempt uses a separate model call with at most 4,096 output tokens.
- The cost counts toward `max_cost`, and in the terminal UI it appears in [`/usage`](/docs/token-economy/) under `Autopilot`.
