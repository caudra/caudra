---
title: "Command scopes and patterns"
description: "Per-command scopes for shell lines, argument patterns, and the patterns Caudra suggests."
---

## Per-command scopes

For a shell line with several commands, the [permission prompt](/docs/permissions/#permission-prompts) lists them in order and counts the new ones in the title.

```text
╭ Allow shell commands? ─────────────────────────────────────────── 3 of 6 new ╮
│                                                                              │
│  cargo fmt -p caudra-agent && cargo clippy -p caudra-agent --tests && rm     │
│    -rf target/tmp && git push origin HEAD && rg -n TODO src && head          │
│                                                                              │
│  ▸ new      cargo fmt -p caudra-agent           ‹cargo fmt *›                │
│    new      cargo clippy -p caudra-agent --te…  ‹cargo clippy *›             │
│    new      rm -rf target/tmp                   ‹this exact command›         │
│    asks     git push origin HEAD                git push * · config          │
│    allowed  rg -n TODO src                      read-only                    │
│    allowed  head                                read-only                    │
│                                                                              │
│  ❯ 1. Yes                                                                    │
│    2. Yes, and allow these 3 commands for this conversation                  │
│    3. Yes, and always allow these 3 commands in this project                 │
│    4. No, and tell the agent what to do instead                              │
│                                                                              │
│  Tab next  ← broader  → narrower  <> all  e one by one  ? details  Esc no    │
╰──────────────────────────────────────────────────────────────────────────────╯
```

| Status | Meaning |
|---|---|
| `new` | Needs an answer. The row shows what a saved rule would cover |
| `asks` | An `ask` rule requires approval every time. You cannot save a scope for this row. It names the rule and its source |
| `allowed` | Already covered. The row names what covers it, such as `read-only`, `built-in`, `rg * · project`, or `this conversation` |

More than three allowed rows fold into one line, such as `+ 5 already allowed`, and [Details](/docs/permissions/#details) lists them.

`▸` marks the focused row. Use the [prompt keys](/docs/permissions/#prompt-keys-and-mouse-controls) to change one scope or all new scopes. Each key moves one step along the scope ladder and stops at the end.

| Scope ladder, narrowest first | Example |
|---|---|
| `this time only` | Runs the command now and remembers nothing |
| `this exact command` | `cargo fmt -p caudra-agent` |
| Suggested templates | `cargo check -p <value>` |
| Token prefixes, longest first, with each word's [path components](/docs/permissions/shell/#path-components) between the two prefixes they separate | `cargo clippy -p caudra-agent *`, `cargo clippy *` |
| The program alone, [when offered](/docs/permissions/shell/#derived-prefixes) as a broad grant | `cargo *` |

The [initial scope](/docs/permissions/#per-command-scopes) is the suggested template, the derived prefix if no template matches, or the exact command if neither exists.

Answers `2` and `3` save rules for the new commands:

- Answer `2` remembers each row for this conversation and `3` for this project. The [step-through](#step-through) gives each command its own lifetime.
- They count the rows they remember, as in `these 3 commands`, or name the scope when they remember one row.
- They disappear when every row is on `this time only`.

The scope you pick controls what Caudra remembers, never which commands run:

- Shell operators still decide execution order and conditional execution. The effects of earlier commands stay when a later one fails.
- Each remembered row becomes its own rule. `/permissions` lists the commands separately, and revoking one leaves the others in place.
- When a chosen scope covers another row, Caudra stores only the covering rule, as long as it lasts at least as long as the other row.
- Existing rules affect the display without replacing your choices. Caudra [checks policy again](/docs/permissions/#pending-permission-requests) before running the line.
- If saving fails, Caudra stores none of the rows and reopens the prompt. This also applies to [ephemeral sessions](/docs/sessions/#ephemeral-sessions).

A [line Caudra cannot check command by command](/docs/permissions/shell/#lines-caudra-cannot-check) keeps its rows but offers no scopes to save.

### Step-through

Press `e` on a batch to review each new command separately, starting at the focused row.

```mermaid
stateDiagram-v2
  state "Main view" as Main
  state "Command page" as Page
  Main --> Page : e
  Page --> Page : Choose scope or Tab for next, Shift-Tab for previous
  Page --> Review : Choose scope or Tab on last page
  Review --> Page : Shift-Tab to last page
  Page --> Main : Esc discards the draft
  Review --> Main : Esc
  Review --> Customize : More options for the whole script
  Customize --> Review : Esc
```

Only the final `Review` page applies the draft. Each new command has a tab named for its executable and subcommand. A `✓` marks a visited page.

```text
╭ Allow shell commands? ─────────────────────────────────────────── 3 of 6 new ╮
│                                                                              │
│   cargo fmt │ cargo clippy │ rm │ Review                                     │
│                                                                              │
│  cargo fmt -p caudra-agent                                                   │
│                                                                              │
│    1. This time only                                                         │
│    2. This exact command                                                     │
│  ❯ 3. cargo fmt *                                                            │
│    4. cargo *                                                        ⚠ broad │
│    5. Your own pattern…                                                      │
│                                                                              │
│  Remember for ‹this conversation›                                            │
│                                                                              │
│  ↑↓ scope  ←→ how long  Enter choose  Tab next  Esc back                     │
╰──────────────────────────────────────────────────────────────────────────────╯
```

A page lists the command's whole ladder as numbered answers, with badges such as `suggested` and `⚠ broad`. `Your own pattern…` opens a field for [a pattern of your own](#writing-your-own-pattern).

`Remember for` sets the [lifetime](/docs/permissions/#lifetimes-and-authorities) of the command's rule.

- It offers only the lifetimes the chosen scope allows.
- It is hidden while `This time only` is chosen.
- [Plan mode](/docs/permissions/#grants-while-planning) limits which lifetimes you can choose.

| Key | Page action |
|---|---|
| `Up` / `Down` | Move the highlight |
| `Enter` or a number | Choose a scope and advance, or open `Your own pattern…` |
| `Left` / `Right` | Change how long this command is remembered |
| `Tab` / `Shift-Tab` | Go to the next or previous page without choosing |
| `i` | Open the [argument pattern inspector](#argument-pattern-inspector) on a template |
| `Esc` | Discard the draft and return to the main view |

`Review` lists every command with its scope and lifetime, including which commands ask or are already allowed. `Shift-Tab` returns to the last command and `Esc` to the main view.

```text
╭ Allow shell commands? ─────────────────────────────────────────── 3 of 6 new ╮
│                                                                              │
│   cargo fmt │ cargo clippy │ rm │ Review                                     │
│                                                                              │
│  cargo fmt -p caudra-agent       cargo fmt *             this project        │
│  cargo clippy -p caudra-agent …  cargo clippy *          this conversation   │
│  rm -rf target/tmp               this time only                              │
│  git push origin HEAD            asks every time         git push * · config │
│  rg -n TODO src                  already allowed         read-only           │
│  head                            already allowed         read-only           │
│                                                                              │
│  ❯ 1. Yes, and remember as listed                                            │
│    2. No, and tell the agent what to do instead                              │
│    3. More options for the whole script…                                     │
│                                                                              │
│  ↑↓ choose  Enter confirm  Shift-Tab back  Esc main view                     │
╰──────────────────────────────────────────────────────────────────────────────╯
```

| Answer | Key | Effect |
|---|---|---|
| `Yes, and remember as listed` | `y` | Stores each command for its own lifetime. Reads `Yes, run them once` when nothing would be remembered |
| `No, and tell the agent what to do instead` | `n` | Asks for guidance as in the main view |
| `More options for the whole script…` | | Opens [Customize](/docs/permissions/#customize) with scopes for the whole line |

A policy change while the step-through is open keeps your choices, unless it withdraws a scope you chose. That row then falls back to its default, and the next answer needs a fresh key press.

### Argument pattern inspector

The argument pattern inspector lets you edit a suggested template such as `cargo check -p <value>` before saving it. Press `i` on the template in [Customize](/docs/permissions/#customize) or on a [step-through](#step-through) page.

The inspector shows the fixed words, variable argument positions (slots), working directory, examples, and whether the current command matches. The executable, fixed arguments, argument count, and slot positions cannot change. Patterns match literal arguments without substituting values into the command.

Press `Tab` to focus a control and the arrow keys to select a slot or mode.

| Key | Mode | Coverage |
|---|---|---|
| `1` | `Values` | Selected observed literal values |
| `2` | `Exact` | One exact literal value |
| `3` | `Glob` | One entire argument matched by a glob |
| `4` | `Regex` | One entire argument matched by a regular expression |
| `5` | `Any` | Any one literal argument, subject to the same option checks |

| Key | Action |
|---|---|
| `e` | Edit a constraint |
| `o` | Show observed values |
| `c` | Switch between observed tuples and independent combinations, when available |
| `N` | Edit the pattern name |
| `n` | Edit a slot label |
| `p` | Take a valid pattern back to the page or to `Customize` without answering |
| `Esc` | Leave the inspector without the pattern |

Names and labels are for display only. They change neither matching nor which rule a pattern is.

For example, `cargo check -p <value>` can limit its slot to `caudra-agent` and `caudra-ui`. Even with `Any`, Caudra rejects values that look like options unless it can verify that the position holds data.

A value after a fixed flag can still select a program operation. If the role is unknown, the inspector and approval review warn against widening the slot.

To save a pattern:

- If it does not match the current command, fix it or run the command once instead.
- Confirm `Glob`, `Regex`, `Any`, and independent combinations across several slots with a [second `Enter`](/docs/permissions/#confirming-broad-grants).

A saved pattern lets the agent run matching commands, even for an unfamiliar CLI. It never makes a command read-only or sandboxed.

#### Slot names and tuples

Caudra names a suggested slot from what it saw:

| Observed | Slot name |
|---|---|
| A long flag before the slot | The flag name, such as `<package>` after `--package` |
| Values that all contain `/` | `<path>` |
| Anything else | `<value>` |
| A name used twice | Numbered, as in `cp <path1> <path2>` |

A name is only a hint. The main view, `Customize`, `Discover`, and `Rules` explain each slot, for example `<value> is caudra-agent or caudra-ui.` The line names at most four values and counts the rest.

Suggestions start with observed literal values and combinations (tuples), without wildcards. Widening one slot to `Glob`, `Regex`, or `Any` keeps the tuple restriction until you choose independent combinations.

| Mode | Allowed pairs after observing `(alpha, json)` and `(beta, text)` |
|---|---|
| Observed tuples | Only those two pairs |
| Independent combinations | Also `(alpha, text)` and `(beta, json)` |

#### Glob and regex syntax

A glob or regex matches one complete argument, with no shell or filesystem expansion. The inspector shows these rules beside its preview.

| Glob syntax | Matches |
|---|---|
| `?` | One UTF-8 byte, so a character such as `é` needs two |
| `*` | Any run of bytes except `/` |
| `**` | Any run of bytes across `/`, in globset's recursive forms |
| `\` | Escapes the next metacharacter |
| `{a,b}`, `[abc]` | Alternatives and character classes, in globset syntax |

Glob matching is case-sensitive. For example, `src/*.rs` matches `src/main.rs` but not `src/nested/mod.rs`, and `src/**/*.rs` can match both.

Regular expressions support alternation, groups, and repetition. Look-around and backreferences do not work. An invalid or oversized expression shows a compile error and cannot be used.

### Writing your own pattern

To save a token prefix, choose `your own pattern…` in [Customize](/docs/permissions/#customize) or `Your own pattern…` on a [step-through](#step-through) page. Caudra checks the text without running it.

A pattern must:

- end in a bare `*`, or end its last word in `*` right after `/`, `=`, `:`, or `@`, as in `gh api repos/acme/*`
- hold at least one literal token before the wildcard
- use at most eight tokens
- match the command

The line under the field says whether the pattern matches or why Caudra refuses it. `Enter` accepts a matching pattern and `Esc` leaves the field.

Caudra accepts two kinds of pattern with a caution:

| Pattern | Caution | What changes |
|---|---|---|
| One literal, covering a whole program, such as `python *` | `⚠ Any use of this program.` | Needs the same [confirmation](/docs/permissions/#confirming-broad-grants) as `any shell command` |
| Overlaps a built-in always-ask family, such as `git push *` | `⚠ Overlaps commands Caudra always asks about.` | Saves you repeated prompts for those commands. Review the pattern before confirming |

Edge cases of the one-literal caution:

- Typing a pattern Caudra offers for the command, such as `ls *`, counts as the offered scope rather than as a broad grant.
- A path after the one literal, as in `cat /etc/*`, drops the caution unless the program can run code, as `python3 scripts/*` can.

The checks look at the pattern's structure and whether it matches the command. They cannot tell what a program does with its arguments. `sed -n *` passes them, yet GNU `sed` can run shell commands through its `e` command. Write patterns for programs whose arguments you understand.

## Suggested patterns

Caudra suggests argument templates from recent commands and imported history, but only your approval creates a rule.

```mermaid
flowchart TD
  Live[Live commands] -->|At least 3 observations| Template[Suggested template]
  History[Imported history] -->|At least 2 parent sessions| Template
  Template --> Prompt[Offered in matching prompts]
  Template --> Discover[Listed in Discover]
  Prompt -->|Save the template| Rule[Stored rule]
  Discover -->|Ctrl-E, review and save| Rule
  Discover -->|Ctrl-D| Dismissed[Dismissed for the project]
  Discover -->|Ctrl-S| Snoozed[Snoozed for 24 hours]
```

A suggestion sets no permanent default for future calls. Each template fixes the executable, working directory, and argument structure. You can also [create one from command text](/docs/permissions/rules/#command-templates) without any history.

What counts as an observation:

- A live template needs three observations and can appear within one session. A line with several commands can supply several.
- An imported template needs at least two observations from two independent parent sessions. Repeating a command in one session is insufficient.
- Only allowed calls count toward live suggestions. If Caudra refuses or cancels a call before it runs, a waiting prompt loses any suggestion that depended on it.
- History discovery skips calls that permissions refused, including each refused command of a batch. Conversations saved by earlier versions carry no such marks, so their refused calls still count.
- A count says Caudra saw the command, never that it succeeded.

What Caudra learns:

- Single commands with a fixed argument structure and observed literal values, including unfamiliar CLIs.
- Commands in chains and pipelines, one by one, only where Caudra can tell the control flow and working directory.
- Never whole command sequences or scripts, and never interpreted code, unsafe expressions, or suspicious literal values.

### Discover

The `Discover` tab of `/permissions` lists suggested templates (proposals). None of them is an active permission.

Open it with `/permissions discover` or click the tab next to [`Rules`](/docs/permissions/rules/#stored-rules). Opening `Discover` does not force a new scan.

The local TUI loads proposals from history in the background at startup, for the current tab, and after `/cd`. Remote and ephemeral sessions skip history discovery.

| Key | Discovery action |
|---|---|
| `Enter` | Focus the selected proposal's pane, granting nothing |
| `Ctrl-E` | Create permission from the selected proposal |
| `Ctrl-G` | Switch between `Rules` and `Discover` |
| `Ctrl-O` | Show the discovery overview and scan diagnostics |
| `Ctrl-R` | Start a fresh scan unless one is already running |
| `Ctrl-X` | Cancel the current scan request |
| `Ctrl-D` | Dismiss the selected template for this project |
| `Ctrl-S` | Snooze the selected template for 24 hours |
| `PageUp` / `PageDown`, mouse wheel | Scroll the pane |

Each row leads with its template, such as `cargo test -p <value>`, and ends with how often and where Caudra saw it, such as `4× · 2 conversations`. Proposals from imported history count sessions instead of conversations.

The pane beside the list shows:

- the template and what each slot stands for
- the commands it covers, with their counts
- what still asks
- where Caudra saw it
- `Not active. Ctrl-E drafts a permission you review before saving.`

Dismissing or snoozing leaves active rules unchanged and survives restarts. Renaming a label does not bring a dismissed template back.

Imported history has these limits:

- `Discover` marks it as unverified, and the argument pattern inspector names its unknown outcomes and historical context.
- Caudra assumes standard Bash startup and estimates the working directory from the last one saved for the session.
- Imported commands never count as verified live observations.
- An empty list can mean unsupported or sensitive commands, sample limits, or dismissed and snoozed templates.

### Discovery overview

In `/permissions discover`, press `Ctrl-O` to see the last history scan. A completed scan reports sessions, rows, tool calls, suggestions, and sizes such as `24.0 KiB of 4.0 MiB`.

| Status | Meaning |
|---|---|
| `Not scanned` | No scan has run |
| `Loading` | A scan is running |
| `Ready` | The scan completed |
| `Partial` | The scan completed with cutoffs and exclusions, which it lists, such as per-parent row limits, omitted command scopes, and source obligations |
| `Unavailable` | Discovery cannot run, and the overview gives the reason |
| `Cancelled` | Active permissions stay unchanged. Press `Ctrl-R` to retry |

### Create a permission from a proposal

In `/permissions discover`, press `Ctrl-E` on a proposal to draft a rule without a live prompt. Nothing changes until you save it.

1. Select the registered local shell target.
2. Enter concrete command text and an absolute working directory. Caudra analyses them again, so the historical tool and context authorize nothing.
3. Set the input constraints and the lifetime.
4. [Preview, review, and save the rule](/docs/permissions/rules/#editing-saved-authority).

For an explicit read-only scan and its limits, run [`caudra permissions discover`](/docs/cli/permissions/#discovering-patterns-from-history). Neither background discovery nor the CLI runs historical commands.
