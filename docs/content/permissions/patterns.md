---
title: "Command scopes and patterns"
description: "Per-command scopes for shell lines, argument patterns, and the patterns Caudra suggests."
---

## Per-command scopes

A shell line can run several commands. When it does, the prompt gives each command its own row, in the order the line runs them, and the title counts the new ones:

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
| `new` | Needs an answer. The row shows the scope a remembering answer stores for it |
| `asks` | An ask rule covers it, so it asks every time and cannot be remembered. The row names the rule and its source |
| `allowed` | Already covered. The row names what covers it, such as `read-only`, `built-in`, `rg * · project`, or `this conversation` |

More than three allowed rows fold into one line, such as `+ 5 already allowed`, and Details lists them.

`▸` marks the focused row. `Tab` and `Shift-Tab` move between the new rows. `Left` moves the focused row one step broader and `Right` one step narrower, and `<` and `>` do the same for every new row. A row at the end of its ladder stays put. Each ladder runs narrowest first: `this time only`, `this exact command`, suggested templates, then token prefixes from the longest to the shortest, with the [path components](/docs/permissions/shell/#path-components) of a word between the two prefixes it separates. The shortest prefix names the program alone, such as `cargo *`, and needs [confirmation](/docs/permissions/#confirming-broad-grants). A row starts on its suggested template, else on its derived prefix, else on the exact command.

Answers 2 and 3 count the rows they remember, as in `these 3 commands`, or name the scope when only one row is remembered. With every row on `this time only`, they are left out. Answer 2 remembers each row for this conversation, and answer 3 in this project. The [step-through](#step-through) gives each command its own lifetime.

The scope you pick controls what Caudra remembers, never which commands run. `this time only` runs the command now without remembering it. Shell operators still decide execution order and conditional execution, and the effects of earlier commands stay when a later one fails. Each remembered row becomes its own rule, so `/permissions` lists the commands separately and revoking one leaves the others in place.

A chosen scope can cover another row. Caudra then stores only the covering rule, as long as it lasts at least as long as the other row. Rules you already have never replace a scope you chose. They change what the rows show and leave authorization to the policy check.

Remembered rows are validated together and stored in one transaction, so a failed write leaves no partial set. An [ephemeral session](/docs/sessions/#ephemeral-sessions) keeps its conversation in a separate database. Its project and global rules are stored first, and a failed conversation write withdraws them before the prompt reopens.

A line Caudra cannot check command by command, such as one running an inline script, keeps its rows and offers only `Yes, run it once` and `No`. [Shell parsing](/docs/permissions/shell/) lists what makes a line uncheckable.

### Step-through

`e` on a batch opens the step-through at the focused row. It has a page for each new command and a final Review page. The tabs at the top name each command by its executable and subcommand, and a visited page gets `✓`.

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

A page lists the command's whole ladder as numbered answers, with badges such as `suggested` and `⚠ broad`. `Your own pattern…` opens a field for [a pattern of your own](#writing-your-own-pattern). `Remember for` sets how long this command is remembered: this conversation, this project, or all projects. It offers only the lifetimes the chosen scope allows and is hidden while `This time only` is chosen. In plan mode it offers this conversation, and this project for a scope that is not broad.

| Key | Page action |
|---|---|
| `Up` / `Down` | Move the highlight |
| `Enter` or a number | Choose that scope and go to the next page |
| `Left` / `Right` | Change how long this command is remembered |
| `Tab` / `Shift-Tab` | Go to the next or previous page without choosing |
| `i` | Open the [argument pattern inspector](#argument-pattern-inspector) on a template |
| `Esc` | Discard the draft and return to the main view |

Review lists every command with its scope and lifetime. Asking and allowed commands say so.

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

`Yes, and remember as listed` (`y`) stores each command for its own lifetime, and reads `Yes, run them once` when nothing would be remembered. `No` (`n`) asks for guidance as in the main view. `More options for the whole script…` opens [Customize](/docs/permissions/#customize) with scopes for the whole line. `Shift-Tab` returns to the last page, and `Esc` to the main view.

Only Review applies the draft. A policy change while the step-through is open keeps your choices, unless it withdraws a scope you chose. That row then falls back to its default, and the next answer needs a fresh key press.

### Argument pattern inspector

A suggested template such as `cargo check -p <value>` can be inspected and edited before it is stored. Press `i` on it in Customize or on a step-through page. The inspector shows fixed command words, variable argument positions, working directory, evidence, and whether the current command matches. Patterns match parsed static arguments. They never interpolate captured values into command text.

Use `Tab` to focus controls, then arrows to select a slot or mode. The mode shortcuts are:

| Key | Mode | Coverage |
|---|---|---|
| `1` | Values | Selected observed literal values |
| `2` | Exact | One exact literal value |
| `3` | Glob | One entire argument matched by a glob |
| `4` | Regex | One entire argument matched by a regular expression |
| `5` | Any | Any one literal argument. Values that look like options stay refused |

`e` edits a constraint, `o` shows observed values, and `c` switches between observed tuples and independent combinations when available. `N` edits the pattern name and `n` edits a slot label. Names are display labels and do not change matching or rule identity. The executable, fixed arguments, argument count, and slot positions stay fixed.

A suggested slot is named after the long flag before it, such as `<package>` after `--package`. A slot whose observed values all contain `/` is `<path>`, and any other is `<value>`. Repeated names are numbered, as in `cp <path1> <path2>`. A name is only a hint. The main view, Customize, Discover, and the Rules pane add a line stating what each slot stands for, such as `<value> is caudra-agent or caudra-ui.` It names at most four values and counts the rest.

For example, `cargo check -p <value>` can restrict its variable argument to the observed values `caudra-agent` and `caudra-ui`. It does not cover another executable, another subcommand, or extra arguments. Option-looking values remain rejected unless the host has proved the position is data. Choosing Any keeps that check.

Slots with an unknown role can include arguments after fixed flags. That position does not prove the argument is data or establish the flag's arity. These values can select program operations, so the inspector and approval review caution against widening them.

Suggestions start with observed literal values and observed tuples, without wildcards. Tuples preserve combinations. If two slots were seen as `(alpha, json)` and `(beta, text)`, they allow only those pairs. Independent combinations also allow `(alpha, text)` and `(beta, json)`. Widening one slot to Glob, Regex, or Any still leaves the tuple restriction in force until you explicitly choose independence.

Glob matching is case-sensitive over UTF-8 bytes. `?` matches one byte, `*` excludes a literal `/`, and `**` can cross `/` in globset's recursive forms. Backslash escapes metacharacters, and braces and character classes use globset syntax. For example, `src/*.rs` matches `src/main.rs` but not `src/nested/mod.rs`, while `src/**/*.rs` can match both. These patterns match one complete argument without shell or filesystem expansion. The inspector displays these semantics beside the preview.

Regex uses Rust's finite-automata regular-expression engine, with whole-argument matching. Regular constructs such as alternation, groups, and repetition work. PCRE look-around and backreferences do not. Expressions, nesting, compiled size, input, and retained evidence are bounded. Invalid or oversized expressions show a compile error and cannot be used.

`p` takes a valid pattern back to the page or to Customize without answering, and `Esc` leaves the inspector without it. A pattern that does not match the current command must be fixed or the command run once instead. Policy rechecks the complete call on approval. Glob, Regex, Any, and independent multi-slot combinations need a [second `Enter`](/docs/permissions/#confirming-broad-grants) before they are stored. A remembered pattern is explicit execution authority, even for an unfamiliar CLI. It never makes that command read-only or sandboxed.

### Writing your own pattern

To remember a token prefix of your own, choose `your own pattern…` in Customize or `Your own pattern…` on a step-through page. A prefix must end in a bare `*` or end its last word in `*` right after `/`, `=`, `:`, or `@`, as in `gh api repos/acme/*`. It must hold at least one literal token before the wildcard, use at most eight tokens, and match the command. The line under the field says whether it matches or names the reason it is refused. `Enter` accepts a matching pattern and `Esc` leaves the field. Caudra validates the text without running it.

Two patterns are accepted with a caution:

- A pattern with one literal covers a whole program, such as `python *`. It reads `⚠ Any use of this program.` and needs the same [confirmation](/docs/permissions/#confirming-broad-grants) as `any shell command`. Typing a pattern Caudra offers for that command, such as `ls *`, is graded like the offered scope rather than as a broad grant. A path after the one literal, as in `cat /etc/*`, drops the caution unless the program can run code, as `python3 scripts/*` can.
- A pattern overlapping a builtin always-ask family, such as `git push *`, reads `⚠ Overlaps commands Caudra always asks about.` Caudra allows these patterns so you can avoid repeated prompts for those commands. Review the pattern before confirming.

Grading checks the structure of the pattern and whether it matches the command. It cannot determine what a program does with its arguments. `sed -n *` passes these checks, yet GNU `sed` can run shell commands through the `e` escape. Write patterns for programs whose arguments you understand.

## Suggested patterns

Caudra learns permission suggestions from tool use. Suggestions are never automatic grants or the default future scope. Live recognition needs at least three eligible command observations and can propose a pattern within one session. A compound request can supply several observations. Counts do not establish successful execution.

Only allowed calls remain eligible for learning. A call refused or cancelled before it runs is withdrawn from live recognition, and a waiting prompt loses any template it supported. Saved conversations mark each call that permissions refused, including each refused command of a batch, and history discovery skips those calls. Conversations saved by earlier versions carry no marks, so their refused calls still count.

Automatic suggestions come only from eligible live observations or imported session history. A command without enough evidence has no suggested argument template. You can also [create a template from explicit command text](/docs/permissions/rules/#command-templates) without history. The executable, workdir, and argument structure stay bound, and every template requires explicit approval.

Recognition compares individual commands with fixed argument structure and observed literal values. It can handle unfamiliar CLI names without a read-only executable allowlist. Payload and sensitivity guards still exclude interpreted code, unsafe expressions, and suspicious literals. It does not learn whole command sequences or generate scripts. Basic chains and pipelines are analyzed per command only where control flow and working-directory context can be established.

The local TUI loads bounded historical proposals in the background at startup, for the current tab, and after `/cd`. Loading is cached per canonical project and cancellable, and stale results are discarded. Remote and ephemeral sessions do not run history discovery. Discover marks imported history as unverified, and the argument pattern inspector also names its unknown outcomes and historical execution context. Analysis assumes standard Bash startup and uses the session's current stored cwd as an approximation. Loading these proposals does not make them verified live evidence.

Open `/permissions discover` for the Discover tab. The Rules tab contains stored rules and policy. Discover lists only proposals, which are not active permissions. Click either tab or press `Ctrl-G` to switch. Opening Discover does not force a new scan.

| Key | Discovery action |
|---|---|
| `Enter` | Focus the selected proposal's pane |
| `Ctrl-E` | Create permission from the selected proposal |
| `Ctrl-G` | Switch between Rules and Discover |
| `Ctrl-O` | Show the discovery overview and scan diagnostics |
| `Ctrl-R` | Scan or refresh, bypassing an older cached result. An active scan is not restarted |
| `Ctrl-X` | Cancel the current scan request |

The overview reports `Not scanned`, `Loading`, `Ready`, `Partial`, `Unavailable`, or `Cancelled`. Completed scans say in plain sentences how many sessions, rows, and tool calls were read, with sizes such as `24.0 KiB of 4.0 MiB`, and how many suggestions were found. `Partial` lists cutoffs and exclusions, including per-parent row limits, omitted command scopes, and source obligations. `Unavailable` gives the reason discovery cannot run. Cancellation discards late results for that request and leaves active permissions unchanged. Press `Ctrl-R` to retry.

Imported proposals need at least two observations from two independent parent sessions. Repeated commands in one session are insufficient. An empty list can also reflect unsupported or sensitive commands, sample limits, or dismissed and snoozed definitions.

Each proposal row leads with its template, such as `cargo test -p <value>`, and ends with how often it was seen and where, such as `4× · 2 conversations`. Proposals from imported history count sessions instead of conversations. The pane beside the list shows the template, what each slot stands for, the commands it covers with their counts, what still asks, and where it was seen. Its last line says the proposal is not active and that `Ctrl-E` drafts a permission to review. `Enter` focuses the pane without granting anything, and `PageUp` / `PageDown` and the mouse wheel scroll it.

Create permission opens an editable draft. Select the currently registered local shell target and supply concrete command text and an absolute workdir for fresh host analysis. Historical tool identity and context do not authorize the new rule. Configure its input constraints and lifetime, then review and Save as described under [Stored rules](/docs/permissions/rules/#stored-rules). A matching live prompt is not required. Opening the draft or analyzing its source grants nothing.

`Ctrl-D` dismisses the selected definition for the project, and `Ctrl-S` snoozes it for 24 hours. These preferences persist as bounded project and definition digests and leave active rules unchanged. Renaming a display label does not change the definition's identity.

Use [`caudra permissions discover`](/docs/cli/permissions/#discovering-patterns-from-history) for an explicit read-only scan and its limits. Neither background discovery nor the CLI executes historical commands.
