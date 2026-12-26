---
title: "Auto mode"
description: "Let the decision engine screen tool calls, and read its advice in the transcript."
---

Auto mode lets Caudra approve some tool calls that would otherwise prompt you, even without a [decision endpoint](/docs/providers/#decision-endpoints).

| Control | Effect |
|---|---|
| `/auto` | Toggle between Ask and Auto |
| `--auto` | Select Auto at startup. It cannot be combined with `--yolo` |
| `[auto]`, or `[a]` in a narrow terminal | The status bar chip. Click it to return to Ask |

Auto is not a security boundary. An engine miss can let an eligible call run. Engine predictions never grant read-only access or weaken deterministic permission rules.

## What Auto runs

Auto can approve a call only when [permission rules](/docs/permissions/#resolution-order) leave it to the tool's `prompt` default.

```mermaid
flowchart TD
  Call[Call awaiting approval] --> Eligible{Eligible for Auto?}
  Eligible -->|no| Ask[Prompt]
  Eligible -->|yes| Project{Project disabled required screening?}
  Project -->|yes| Ask
  Project -->|no| Mode{Enforced screening active?}
  Mode -->|yes| Engine{Clean result and unchanged policy?}
  Engine -->|yes| Allow[Auto approves]
  Engine -->|no| Ask
  Mode -->|no| Line{Shell line needs screening?}
  Line -->|yes| Ask
  Line -->|no| Allow
```

Auto respects `deny` rules and a `deny` default. These calls still need approval:

- Configured and built-in asks, protected paths, and forced prompts
- Calls that need [Plan approval](/docs/permissions/#grants-while-planning), including shell commands Caudra cannot verify as read-only
- Indirect code, elevated privileges, and unreadable shell lines

With an active endpoint and `auto_screening = "enforce"`, the engine screens every eligible call. Auto requires a clean result and unchanged policy. A [line Caudra cannot check command by command](/docs/permissions/shell/#lines-caudra-cannot-check), such as an inline script, needs screening of the whole line. Without an endpoint, or with `off` or `shadow`, Auto asks about such lines and approves other eligible calls.

If the project turns off globally required screening, Auto asks about all eligible calls. A muted line explains the prompt. If nothing can answer it, Caudra denies the call.

| Line | Reason |
|---|---|
| `Auto asked: scripts need a decision engine to screen them` | The line needs screening and `auto_screening` is `off` or no endpoint is active |
| `Auto asked: the decision engine only advises, so it can't approve scripts` | The line needs screening and `auto_screening` is `shadow` |
| `Auto asked: the decision engine flagged this` | Enforced screening flagged the call |
| `Auto asked: the decision engine couldn't check this` | The engine failed or timed out, or [limits](/docs/spaces/limits/#limit-models-and-effort) block its model |
| `Auto asked: this project turned off decision engine screening` | Project configuration disabled globally required screening |
| `Auto asked: sudo, su, and doas always need your approval` | The line runs with elevated privileges |
| `Auto asked: eval and source always need your approval` | The line runs indirect code |
| `Auto asked: Caudra couldn't read this command line` | The line could not be parsed |
| `Auto asked: protected files and commands always need your approval` | The call touches a protected path or command |
| `Auto asked: a rule says to ask first` | A configured or built-in ask rule matched |
| `Auto asked: plan mode needs your approval` | Plan mode withholds Auto |
| `Auto asked: this tool always asks for approval` | The tool or call forces a prompt |
| `Auto asked: Auto only decides for tools that prompt by default` | The tool's default is not `prompt` |

## Auto as the default mode

Caudra picks the permission mode at startup in this order:

1. A mode on the command line.
2. The explicit mode choice saved with the root conversation.
3. The mode of the [space](/docs/spaces/#permission-mode-of-a-space) the session works in.
4. Global `always_auto = true`. If global `always_yolo` is also on, YOLO wins.

Projects cannot set `always_auto` or `always_yolo`.

## Decision engine advice

The decision engine sends its requests to the active decision endpoint, a `[decisions.<name>]` table in the global `providers.toml`.

| Task | How |
|---|---|
| Add an endpoint | `/login` or `caudra auth login --decision`. Presets: TypeSafe Jev, OpenAI Luna, Google Gemini Decision, GitHub Copilot Luna Decisions, GitHub Copilot Enterprise, and a custom endpoint. The Copilot presets send your Copilot sign-in instead of a key |
| Configure features | The `[decisions]` table of the global `caudra.toml`. See the [configuration reference](/docs/configuration/#decisions) for fields, defaults, and modes |

Switch endpoints with `/decisions model`, `/decisions next`, or `caudra decisions use <name|off>`.

With no active endpoint, `[decisions]` settings have no effect and existing decision logs stay untouched. Once an endpoint is active, the features run in their default modes, and Auto still has to be selected. [Decision endpoints](/docs/providers/#decision-endpoints) covers the fields, the presets, and how keys are found.

A project may turn off a feature or logging and shorten retention. It cannot change thresholds, turn a feature on, or add or select an endpoint, because endpoints live only in the global `providers.toml`.

### Where decision requests go

Configuring a [decision endpoint](/docs/providers/#decision-endpoints), by hand or through login, lets Caudra send decision context to it.

- HTTPS needs no other opt-in, and neither does plain HTTP to numeric loopback.
- Plain HTTP to any other host needs `allow_http = true` on the endpoint. Use it only when you control the transport protection, such as an encrypted tunnel. Private and CGNAT addresses do not prove that a tunnel exists.
- Decision requests do not follow HTTP redirects.
- A request to a numeric loopback endpoint always connects directly. Other endpoints use the [network proxy](/docs/cli/#network-proxies), which a project `.env` cannot set.

| Endpoint | Receives |
|---|---|
| TypeSafe, or Copilot with a `microsoft-decision-*` model | Text only |
| OpenAI, Google, or any other Copilot model | Text and the screenshots the `browser` feature takes, unchanged, because Caudra cannot redact what an image shows |

To send no screenshots, set `browser = "off"` under `[decisions.features]` in `caudra.toml`, or set `images = false` on the endpoint in `providers.toml`.

### Feature modes

With a [decision endpoint](/docs/providers/#decision-endpoints) active, every feature except `memory_nudge` and `task_outcome` is on by default. Set a feature to `"off"` under `[decisions.features]` in `caudra.toml` to disable it. `"shadow"` shows what the feature would do without applying its decision.

| Feature | Default | What it does |
|---|---|---|
| `permission_advice` | `advise` | Adds warnings to a visible permission prompt without delaying your answer. In `shadow`, keeping its predictions needs `log = true` |
| `auto_screening` | `enforce` | Screens [eligible Auto calls](#what-auto-runs). Only `enforce` can clear a shell line that needs screening |
| `code_suggestions` | `advise` | At the start of a request, reminds the agent of an available `code` module and shows one call, such as `messaging.send`, without running it. `shadow` shows matches without reminders |
| `shell_effect` | `advise` | Warns about possible project writes during Plan review, once you set `thresholds.shell_writes`, which has no default. Caution only: deterministic checks still decide read-only access, and shadow labels come from the deterministic classifier, not observed filesystem changes |
| `content_screening` | `enforce` | Screens tool results and [received messages](/docs/permissions/#screening-received-messages). See [Content screening](#content-screening) |
| [Question-tool nudge](/docs/configuration/#question-tool-nudge) | `advise` | Reminds the main-session assistant to use `question` when its attempted final reply asks you for a choice, clarification, or approval. Separate from permission checks |
| [Reranking](/docs/configuration/#reranking) | On | Orders or annotates memory notes, retained tool output, truncated output, and code-context rows by relevance. Never grants permission, loads a tool, or runs anything |

`code_suggestions` and `skill_suggestions` ask the engine only about modules and skills whose words match the request. A request in another language skips word matching: the engine sees every available module and ranks the skills to keep the 8 most relevant. A bundled skill pack that is on counts as its [single skills](/docs/skills/#how-it-gets-used).

To evaluate permission advice and Auto screening without changing any prompt, set both to `shadow`:

```toml
[decisions]
timeout_ms = 800
log = false

[decisions.features]
permission_advice = "shadow"
auto_screening = "shadow"
```

A refused answer fails the whole evaluation. Caudra never applies part of an answer, and enforced Auto screening falls back to the ordinary prompt.

### Permission warnings

With `permission_advice = "advise"`, the [permission prompt](/docs/permissions/#read-a-permission-request) shows predictions above the answers, such as `⚠ May delete files (88%)`.

ACP permission requests use the same warnings. A prediction cannot establish whether a call is safe.

- `May delete files`
- `May upload or send data`
- `May read or use credentials`
- `May change file permissions`
- `May rewrite remote history`
- `May change project files`

### Content screening

With an active [decision endpoint](/docs/providers/#decision-endpoints), `content_screening` checks web and MCP results for instructions aimed at the agent. This includes text beyond the preview and [messages from other sessions](/docs/permissions/#screening-received-messages).

It checks the result of a `code` snippet when text from outside could have reached the snippet. That is the case when any of these is true:

- The snippet called an MCP server, the browser, a computer, an integration, or an app. A few calls do not count because neither their answers nor their errors hold outside text, such as `computer.list`, `computer.stop`, and `integrations.list`.
- The snippet read the `help()` page of an MCP server or an app.
- The snippet loaded a stored value that such a snippet saved.
- Caudra resumed the snippet after a crash. A withheld result of a resumed run appears on no card, so you cannot read it either.

Other `code` results are not checked. A snippet that reads a PDF, an Office file, or the session history gives the model that text unscreened, as `file_read` does.

Each chunk of text costs one engine request. A chunk is flagged when both its injection signal and its agent-addressed signal reach their thresholds. Screening can miss attacks.

| Mode | Flagged result |
|---|---|
| `advise` | The model still reads it, with a caution. The session gets tighter upload and credential screening in Auto. This also works in YOLO, and takes effect if you later switch to Auto |
| `enforce` (default) | Tightens the session as `advise` does and withholds the result from the model. The model sees the flagged chunks' numbers, both signals as percentages, and the thresholds. The notice asks it to tell you rather than fetch the page again. Caudra deletes the saved copy so `tool_output` cannot retrieve it, but you can still read the card marked `Decision engine: withheld from the model` |

`enforce` also withholds the result and tightens the session if screening cannot finish:

- the engine fails or times out, or the limits of a subagent or a persistent agent block its model
- the engine stays busy for 30 seconds
- screening exceeds the 2-minute limit or is interrupted
- the result is over 64 KiB or has more than 64 chunks

| Chip | Meaning |
|---|---|
| `◆ flagged` | Both signals reached their thresholds |
| `◆ screening timed out`, `◆ engine unreachable`, `◆ screening busy`, `◆ screening incomplete` | Part of the result went unscreened, for the reason named |
| `◆ waiting to screen…` | The result is queued. A long page can take several seconds |
| `◆ retrying screening…` | After a timeout or connection failure, Caudra retries once with the same text without fetching the page again |

In `/decisions` under `Session`, `Content` shows `flagged`, `screening incomplete`, or both. `Restrictions` shows whether screening has tightened the session. A later clean result never loosens it.

### Decision rows in the transcript

When a decision feature changes what happens, the transcript names the feature by its configuration key and says what it did, such as `source_code_context · kept 12 of 64 rows; left out 52 judged unrelated` or `goal_prescreen · skipped the goal check`.

- A line holds names, positions, and scores only, never the state or the candidate text sent to the engine, and any command text in it is redacted.
- Subagents' decisions appear in their own transcripts.
- Permission advice stays in the permission prompt.

| Decision about | Where it shows |
|---|---|
| A tool call | A chip on the call's card header |
| A call in a `batch` | A chip on the call's row. Clicking it shows its line under the row, whether or not the call is open |
| A call whose card is not in the transcript | A row of its own |
| A turn, such as memory recall, a skill or `code` module suggestion, or compaction | A chip at the right edge of the row that started it: your message, the todo card that started a step, a goal check, or a compaction notice. Click it to see what the decision was based on |

Card chips work as follows:

- While the engine works, the chip shows progress, such as `◆ reranking…`. Once the engine answers, the chip says what it did, such as `◆ reranked`.
- A warning chip, such as `◆ asked you` from Auto screening, `◆ may write` from shell-effect checks, `◆ flagged` from content screening, or any chip for a failed call, uses the warning colour, so it stands out on a folded card.
- Two chips on one card are joined with `·`, and three or more become one chip such as `◆ 3 decisions`.
- Click the chips to show each decision's line under the card's header, with every candidate or value, its score, and what became of it. Click them again to fold it. Opening the card alone leaves them folded.

The [web UI](/docs/serve/chat/) shows the same chips with the same words.

- Resting the mouse on them opens the decisions in a popover, and clicking keeps it open. On a phone, tapping opens a sheet from the bottom. Neither changes whether the card is folded.
- Each scored candidate has a bar, dimmed when the candidate fell short.
- Where the pointer is a finger, the chips are always counted, such as `◆ 1 decision`.
- A folded group of tool cards shows only how many warnings its cards hold.

Edge cases:

- A feature in `shadow` shows its decision marked `shadow` with what it would have done, and changes nothing.
- When an enabled feature's call fails or times out, a warning says the default applied. It appears once per feature until the engine answers that feature again.
- Cancelled calls, calls made stale by a mode or configuration change, and answers that changed nothing show no decision, and a waiting chip on their card goes away.

Decisions are saved with the session and return to their cards and rows when you reopen it. They are display only: the model never sees them, and they are separate from the opt-in decision log.

Set `ui.show_decisions = false` to hide them.

- Cards drop their chips and decision lines as soon as you save the file, and new decisions are not shown. Earlier rows stay until you reload.
- Turning the setting back on brings back the chips of cards already in the transcript at once. `/reload` also shows the decisions made while it was off.
- The web UI reads the setting when it opens a session and hides or shows every decision in it at once, so a change applies after you reload the page.

### Decision log

Set `log = true` under `[decisions]` in the global `caudra.toml` to keep redacted decision states and answers in `caudra.db`. View them in the [decisions inspector](#decisions-inspector).

- Caudra never sends an oversized state. Its row records a `rejected` error and the state's size instead.
- Redaction is best effort, both before sending and before storage. Sensitive text can remain.
- Human permission answers can serve as training labels, but an approval does not prove a predicted effect happened.
- Effect fields are a partial action record. A value of `none` does not prove that no advice or routing applied.
- Tool-search records have no actual-use labels, and shell-effect records have no observed-filesystem labels.

### Decisions inspector

`/decisions` opens an inspector with four tabs. It reads the decision log when it opens and on `Ctrl+R`, and never contacts the endpoint.

| Tab | Shows |
|---|---|
| `Overview` | The active endpoint, protocol, model, key source, last known health, permission mode, [session restrictions](#content-screening), logging, and thresholds |
| `Features` | Each feature's current mode, allowed modes, and thresholds. The mode under the pointer is highlighted |
| `Activity` | Logged decisions counted per feature |
| `Recent` | The newest logged decisions with their state, questions, answers, and label. Each option has a bar, with the likeliest highlighted |

| Key | Action |
|---|---|
| Click a mode | In `Features`, switch to that mode |
| `Space` / `Enter` | In `Features`, move to the next allowed mode, such as `off`, `shadow`, then `enforce` |
| `j` | In `Recent`, show answers as the logged JSON |
| `g` | Switch `Activity` and `Recent` between this session, this project, and every logged row |

Caudra saves mode changes under `[decisions.features]` in the global `caudra.toml`, preserving comments. Changes apply to all open sessions immediately. If a project `caudra.toml` disables the feature, the project setting wins and the footer says so. `Activity` and `Recent` get new rows only with [logging enabled](#decision-log).

While an endpoint is active, the status bar's messages row shows `[decisions: <name>]`, styled as offline when the last request could not reach it. It is the first chip there to fold into `[+N]` when the row runs short. Click it to open the inspector.

[`caudra decisions`](/docs/cli/subcommands/#caudra-decisions) inspects configuration and manages the log:

- `list` and `use` show and switch endpoints. `status` includes the active endpoint and its protocol without contacting it.
- `purge --yes` deletes decision records and labels while keeping sessions, messages, and the shell runs used for duration estimates. Copies can remain in the database and backups. Review exports before sharing them.
- Only `decisions/permission.json` in the global configuration directory supports a question-file override. See [question overrides](/docs/configuration/#question-overrides).
