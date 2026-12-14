---
title: "Auto mode"
description: "Let the decision engine screen tool calls, and read its advice in the transcript."
---

Auto mode belongs to the decision engine, which screens what deterministic checks cannot. Screening runs only while a [decision endpoint](/docs/providers/#decision-endpoints) is active.

`/auto` toggles between Ask and Auto. `--auto` selects Auto at startup. The status bar shows `[auto]`, or `[a]` in a narrow terminal. Clicking the chip returns to Ask. `--auto` and `--yolo` are mutually exclusive.

Auto skips prompts only when no rule covers the call and the tool's default is Prompt. Configured asks, builtin asks, protected paths, and forced prompts still require approval. In plan mode, shell calls that deterministic checks cannot prove read-only still prompt. Deny rules and default Deny remain effective.

Auto requires additional screening for a shell line that cannot be [checked command by command](/docs/permissions/shell/), such as an inline script. Auto runs it only when a decision engine with `auto_screening = "enforce"` has read the whole line and flagged nothing, and policy did not change meanwhile. Indirect code, privilege, and unreadable lines always ask.

When Auto leaves a call to you, a muted line in the prompt says why:

| Line | Reason |
|---|---|
| `Auto asked: scripts need a decision engine to screen them` | The line needs screening and `auto_screening` is `off` |
| `Auto asked: the decision engine only advises, so it can't approve scripts` | The line needs screening and `auto_screening` is `shadow` |
| `Auto asked: the decision engine flagged this` | Enforced screening flagged the call |
| `Auto asked: the decision engine couldn't check this` | The engine failed or timed out |
| `Auto asked: this project turned off decision engine screening` | Project configuration disabled globally required screening |
| `Auto asked: sudo, su, and doas always need your approval` | The line runs with elevated privileges |
| `Auto asked: eval and source always need your approval` | The line runs indirect code |
| `Auto asked: Caudra couldn't read this command line` | The line could not be parsed |
| `Auto asked: protected files and commands always need your approval` | The call touches a protected path or command |
| `Auto asked: a rule says to ask first` | A configured or builtin ask rule matched |
| `Auto asked: plan mode needs your approval` | Plan mode withholds Auto |
| `Auto asked: this tool always asks for approval` | The tool or call forces a prompt |
| `Auto asked: Auto only decides for tools that prompt by default` | The tool's default is not Prompt |

An explicit mode choice is saved with the root conversation. A command-line mode overrides the restored choice. Global `always_auto = true` supplies the default when neither exists. Global YOLO settings take precedence if both defaults are enabled. Projects cannot set `always_auto` or `always_yolo`.

Auto works without an active decision endpoint. Calls that deterministic checks clear still run, and a line that needs screening prompts. With enforced engine screening, a flagged call, engine error, or timeout takes the ordinary prompt path. Without a channel for answering that prompt, the call is denied. Disabling globally required screening in project configuration also restores prompting for eligible calls.

Auto is not a security boundary. An engine miss can let an eligible call run. Engine predictions never grant read-only access or weaken deterministic permission rules.

## Decision engine advice

The decision engine sends its requests to the active decision endpoint, a `[decisions.<name>]` table in the global `providers.toml`. Add one with `/login` or `caudra auth login --decision`, which offer TypeSafe Jev, OpenAI Luna, Google Gemini Decision, GitHub Copilot Luna Decisions, GitHub Copilot Enterprise, and a custom endpoint. The Copilot presets send your Copilot sign-in instead of a key. Switch with `/decisions model`, `/decisions next`, or `caudra decisions use <name|off>`. With no active endpoint, `[decisions]` settings have no effect, and existing decision logs stay untouched. Once an endpoint is active, the features run in their default modes, and Auto still has to be selected. See [Decision endpoints](/docs/providers/#decision-endpoints) for the fields, the presets, and how keys are found.

Decision features need an active endpoint. Configure them in the `[decisions]` table of the global `caudra.toml`. A project may disable a feature or logging and shorten retention, but cannot change thresholds or enable a feature. Projects cannot add or select an endpoint, because endpoints live only in the global `providers.toml`. See the [configuration reference](/docs/configuration/#decisions) for fields, defaults, and supported modes.

Configuring an endpoint, by hand or through login, is the consent to send decision context to it. HTTPS needs no other opt-in, and neither does plain HTTP to numeric loopback. Plain HTTP to any other host needs `allow_http = true` on the endpoint. Use it only when you control the transport protection, such as an encrypted tunnel. Private and CGNAT addresses do not prove that a tunnel exists.

A TypeSafe endpoint, or a Copilot endpoint with a `microsoft-decision-*` model, receives text only. An OpenAI, Google, or other Copilot endpoint also receives the screenshots that the `browser` feature takes. Caudra sends them unchanged, since it cannot redact what an image shows. To send no screenshots, set `browser = "off"` under `[decisions.features]` in `caudra.toml`, or set `images = false` on the endpoint in `providers.toml`.

Decision requests do not follow HTTP redirects. A request to a numeric loopback endpoint always connects directly. Other endpoints use the [network proxy](/docs/cli/#network-proxies), which a project `.env` cannot set.

With an endpoint active, every feature except `memory_nudge` and `task_outcome` is on by default. To evaluate permission advice and Auto screening without changing any prompt, set both to `shadow`:

```toml
[decisions]
timeout_ms = 800
log = false

[decisions.features]
permission_advice = "shadow"
auto_screening = "shadow"
```

`code_suggestions` defaults to `advise`. At the start of a request, it can remind the agent of an available `code` module and show one call, such as `messaging.send`. It does not run the call. It and `skill_suggestions` ask the engine only about modules and skills whose words match the request. A request in another language skips word matching: the engine sees every available module, and ranks the skills to keep the 8 most relevant. A bundled skill pack that is on counts as its [single skills](/docs/skills/#how-it-gets-used). Set `code_suggestions = "shadow"` to see matches without reminders, or `"off"` to skip the check.

`permission_advice` defaults to `"advise"`, which can add warnings to an already visible prompt without delaying the user's answer. `"shadow"` evaluates predictions without changing a prompt. Retaining them requires `log = true`. `auto_screening` defaults to `"enforce"`, which can turn an eligible Auto call into a prompt. Only `"enforce"` lets Auto run a line that cannot be checked command by command, so with an endpoint active, Auto screens such lines and runs them by default. `auto_screening = "shadow"` leaves Auto's deterministic baseline unchanged. Set any feature to `"off"` to turn it off.

A refused answer fails the whole evaluation. Caudra does not apply partial answers, and enforced Auto screening follows the ordinary prompt path on failure.

Each warning is a `⚠` line above the answers, with the predicted likelihood, such as `⚠ May delete files (88%)`. The warnings are `May delete files`, `May upload or send data`, `May read or use credentials`, `May change file permissions`, `May rewrite remote history`, and `May change project files`. ACP permission requests carry the same phrases. They are uncertain predictions, not proof that a call is safe or unsafe. A model's read-only prediction never grants permission.

`shell_effect` defaults to `"advise"`, which can warn about possible project writes during Plan review. The warning stays off until you set `thresholds.shell_writes`, which has no default. This is caution only. Deterministic checks still decide read-only access. Shadow labels use the deterministic classifier, not observed filesystem changes.

`content_screening` defaults to `"enforce"`. It also screens [received messages](/docs/permissions/#screening-received-messages). It reads web, MCP, and `code` results, and messaging results that carry another session's words, in full, including the part a long result's preview leaves out, in overlapping chunks of about 1.4 KB. A chunk is flagged when both its injection and its agent-addressed signals reach their thresholds.

- `"advise"` adds caution to a flagged result and marks the session for tighter upload and credential screening in Auto. This also works in YOLO, with tighter permission screening taking effect if you later switch to Auto. The model still reads the content.
- `"enforce"` withholds a flagged result from the model. The model reads a notice instead, naming the flagged chunks, both signals as percentages, and the thresholds, and asking it to tell you rather than fetch the page again. Caudra deletes the saved copy, so `tool_output` cannot read it back, and marks the session as `"advise"` does. The card keeps the result for you, with `Decision engine: withheld from the model` on its header.

`"enforce"` fails closed. A result is also withheld when part of it goes unscreened: the engine fails or times out, no engine slot comes free within 30 seconds, screening runs past its 2-minute limit, screening is interrupted, or the result is over 64 KiB or has more than 64 chunks. Such a result tightens the session as a flagged one does. Its chip names the cause, such as `◆ screening timed out`, `◆ engine unreachable`, `◆ screening busy`, or `◆ screening incomplete`, and only a real detection reads `◆ flagged`. Under Session, `/decisions` shows the two apart: `Content` says `flagged`, `screening incomplete`, or both, and `Restrictions` says whether the session is tightened. A later clean result never loosens it.

Each screened result costs one engine request per chunk. One engine runs at most four content screening requests at once, shared by every result and session in the Caudra process, so a batch of fetches queues instead of timing out together. While a result waits for a slot, its chip reads `◆ waiting to screen…`. A chunk whose request timed out or found the engine unreachable is asked once more, on the same text, after that first request is over, and the chip reads `◆ retrying screening…` meanwhile. Caudra never fetches the page again for this. A long page can take several seconds. Predictions can still miss an attack, so treat this as a filter, not an injection barrier.

The optional [question-tool nudge](/docs/configuration/#question-tool-nudge) can remind the main-session assistant to use `question` when its attempted final reply asks you for a choice, clarification, or approval. It is separate from permission checks and defaults to `advise`.

The [reranking features](/docs/configuration/#reranking) order or annotate memory notes, retained tool output, truncated output, and code-context rows by their relevance to the current work. They never grant permission, load a tool, or run anything. Each is on by default.

### Decision rows in the transcript

When a decision feature changes what happens, the transcript says so in a line that names the feature by its configuration key and says what it did, such as `source_code_context · kept 12 of 64 rows; left out 52 judged unrelated` or `goal_prescreen · skipped the goal check`. Each line holds names, positions, and scores only, never the state or the candidate text sent to the engine, and any command text in it is redacted. Subagents' decisions appear in their own transcripts.

A decision about a tool call goes on that call's card. While the engine works, the card's header shows a chip such as `◆ reranking…`, and once it answers, the chip says what it did, such as `◆ reranked`. A chip that warns, such as `◆ asked you` from Auto screening, `◆ may write` from shell-effect checks, `◆ flagged` from content screening, or any chip for a failed call, is drawn in the warning colour, so it stands out on a folded card. Two chips on one card are joined with `·`, and three or more become one chip such as `◆ 3 decisions`. Click the chips to see each decision's line under the card's header, with every candidate or value, its score, and what became of it, and click them again to fold it. Opening the card alone leaves them folded. A decision about a call in a `batch` shows its chip on the call's row, and clicking that chip shows its line under the row, whether or not the call is open. When the call's card is not in the transcript, the decision gets a row of its own instead.

A decision about a turn, such as memory recall, a skill or `code` module suggestion, or compaction, is a chip at the right edge of the row that started it: your message, the todo card that started a step, a goal check, or a compaction notice. Click the chip to see what it was based on.

The [web UI](/docs/serve/chat/) shows the same chips with the same words. Resting the mouse on them opens the decisions in a popover, and clicking them keeps it open. On a phone, tapping them opens a sheet from the bottom. Neither changes whether the card is folded. Each scored candidate has a bar, dimmed when the candidate fell short. On a phone, or anywhere the pointer is a finger, the chips are always counted, such as `◆ 1 decision`. A folded group of tool cards shows only how many warnings its cards hold.

A feature in `shadow` mode shows its decision marked `shadow` with what it would have done, and changes nothing. When an enabled feature's call fails or times out, a warning says the default applied. It appears once per feature, until the engine answers that feature again, so an engine that stays down does not fill the transcript. Cancelled calls, calls made stale by a mode or configuration change, and answers that changed nothing show no decision, and a waiting chip on their card goes away. Permission advice stays in the permission prompt.

Decisions are saved with the session and return to their cards and rows when you reopen it. They are display only: the model never sees them, and they are separate from the opt-in decision log that `/decisions` reads. Set `ui.show_decisions = false` to hide them. Cards drop their chips and decision lines as soon as you save the file, and new decisions are not shown. Earlier rows stay until you reload. Turning the setting back on brings back the chips of cards already in the transcript at once. The decisions are still saved, so running `/reload` also shows the decisions made while it was off. The web UI reads the setting when it opens a session, and hides or shows every decision in it at once, so a change applies after you reload the page.

Set `log = true` to retain bounded, redacted decision states and answers in decision-log tables in `caudra.db`. A state over the bound is never sent. Its row records a `rejected` error and the state's size in place of the state. Redaction is best effort both before transmission and before storage. It is not a guarantee that sensitive text has been removed. Human permission answers can supply training labels, but approval is not proof that a predicted effect occurred. Effect fields are a partial action record. A value of `none` does not prove that no advice or routing was applied. Tool-search records do not have actual-use labels, and shell-effect records do not have observed-filesystem labels.

`/decisions` opens an inspector with four tabs. Overview shows the active endpoint with its protocol, model, and key source, its cached health, the session's permission mode and taint, logging, and thresholds. Features lists each feature with its mode, allowed modes, and thresholds. Click one of a feature's modes to switch to it, or press `Space` or `Enter` to move to its next allowed mode, such as `off`, `shadow`, then `enforce`. The mode under the pointer is highlighted. Caudra saves the mode under `[decisions.features]` in the global `caudra.toml`, keeping the file's comments, and every open session uses it at once. A project `caudra.toml` that turns the feature off still wins, and the footer says so. Activity counts logged decisions per feature, and Recent lists the newest logged decisions with their state, questions, answers, and label. Answers are drawn as a bar for each option, with the likeliest one highlighted. Press `j` to see them as the logged JSON instead. Press `g` to switch Activity and Recent between this session, this project, and every logged row. Both tabs read the decision log in `caudra.db`. Recording new rows requires `log = true`. The inspector reads the log when it opens and on `Ctrl+R`. It does not contact the endpoint. While an endpoint is active, the status bar's messages row shows `[decisions: <name>]`, styled as offline when the last request could not reach it. It is the first chip there to fold into `[+N]` when the row runs short. Click the chip to open the inspector.

Use [`caudra decisions`](/docs/cli/subcommands/#caudra-decisions) to inspect configuration and manage the log. `list` and `use` show and switch endpoints, and `status` includes the active endpoint and its protocol without contacting it. `purge --yes` deletes decision records and labels from the live tables without deleting sessions, messages, or the shell runs behind shell ETAs. This is not secure erasure. SQLite free pages, WAL files, and backups can retain copies. Review exports before sharing them. Only `decisions/permission.json` in the global configuration directory currently supports a question-file override. See [question overrides](/docs/configuration/#question-overrides).
