---
title: "Headless Mode"
description: "--print for scripts and CI. Drop-in Claude Code compatible."
---

Run Caudra non-interactively in scripts, CI, and automation with `--print` / `-p`.

```bash
caudra --print --prompt "explain this codebase"
```

Pipe via stdin:

```bash
echo "list all TODO comments" | caudra -p
```

When you use both, Caudra appends the piped text after `--prompt`, so you can attach command output to an instruction. Running `--print` with neither is an error.

## Output Formats

| Format | Description |
|--------|-------------|
| `text` | The final answer only (default) |
| `json` | Single JSON object with metadata |
| `stream-json` | JSONL stream, one event per line |

```bash
caudra --print --output-format json --prompt "fix the tests"
```

JSON output includes `type`, `subtype`, `is_error`, `duration_ms`, `num_turns`, `result`, `stop_reason`, `session_id`, `total_cost_usd`, `subscription_cost_usd`, and `usage`. `result` holds the final answer as `text` prints it, without text the model wrote before its last tool call or a compaction summary.

Caudra exits with code 1 when the run ends in an error, such as a provider refusing the request or a goal that was not met. That is every run whose JSON result has `is_error: true`, whatever the output format. A successful run exits with 0.

With `--autopilot`, [autopilot](/docs/autopilot/#headless-and-ci) answers the run's permission prompts, and a prompt it leaves to a human is denied. A `/goal <condition>` prompt becomes the goal autopilot owns. The JSON result then carries an `autopilot` object:

```json
"autopilot":{"ended":true,"end":{"reason":"budget","kind":"continuations"},
             "continuations":100,"decisions":37,"escalations":2}
```

`end` is absent while autopilot is still engaged, and its shapes are listed under [Autopilot events](/docs/headless/sdk/#autopilot-events). An end for a spent budget or an error makes the run an error, as an impossible goal already does. A stall that autopilot recovered from does not. `--verbose` and `stream-json` also print each autopilot event as the `system` message the SDK sends. Without them, a [caveat](/docs/headless/sdk/#caveats) still goes to stderr.

`total_cost_usd` is money owed. When a subscription covers the run, its list
price appears in `subscription_cost_usd` instead, and the two are never added
together. See [Token economy](/docs/token-economy/#spend-on-a-subscription).

Add `--verbose` to include full turn-by-turn messages in the output.

## Claude Code Compatibility

Caudra's `--print` is a drop-in replacement for Claude Code:

```bash
# Before
claude "fix the bug" --print --output-format json

# After
caudra --print --output-format json --prompt "fix the bug"
```

The JSON fields, `--output-format` options, and `--verbose` behavior are the same. Scripts that parse Claude Code output work unchanged. The prompt itself moves to `--prompt`, because Caudra reads a bare word as a subcommand.

## Agent messaging {#cross-session-messaging}

Messages travel through a [hub](/docs/messaging/#the-hub), and these sessions take part once their process links to one: those that `caudra serve` and [`caudra node`](/docs/serve/nodes/) run, a one-shot `--print` run, an [SDK stream session](/docs/headless/sdk/), and a session that a standalone [`caudra acp`](/docs/acp/) starts.

The last three link to the hub that holds this machine's mail, picked as [The hub](/docs/messaging/#the-hub) describes. That link carries only messages. The hub shows neither the process nor its sessions in the web UI and opens nothing on the link. While the process runs, it dials again after a lost or failed link, so a hub started later picks it up. As it starts, the process waits at most one second for the hub. Without one it runs anyway, and a send fails with `Messaging needs a running hub`.

A session that takes part answers to a [messaging name](/docs/messaging/#messaging-names) that resuming keeps, along with its inbound policy. Messages that arrive during a run join it at a safe boundary. A message to an idle session starts an automatic run that reads it, unless the message [needs nothing](/docs/messaging/#messages-that-need-nothing). `--group` is TUI-only, but a session opened with saved [consumer group](/docs/messaging/topics/#consumer-groups) memberships keeps them and takes their work between runs, as a TUI member does. A `--print` run never takes work.

To tell running agents about an event from a script or CI job without starting an agent, use [`caudra message`](/docs/cli/messaging/#caudra-message).

The same [inbound policy, same-user trust assumption, and provider exposure](/docs/permissions/#cross-session-messages) apply as in the TUI.

## SDK / Stream Mode

Tools that speak the Claude Code SDK wire protocol drive Caudra with `--input-format stream-json`, including background tasks, goals, hooks, and autopilot. See [SDK stream mode](/docs/headless/sdk/).

## Examples

Pipe compiler errors back for a fix:

```bash
cargo build 2>&1 | caudra --print --yolo --prompt "Fix these compiler errors."
```

Generate a changelog from recent commits:

```bash
git log --oneline v1.2.0..HEAD | caudra --print --prompt "Write a user-facing \
  changelog grouped by: Added, Changed, Fixed. Skip chores."
```

Automated PR summaries in CI:

```bash
SUMMARY=$(git diff main..HEAD | caudra --print --prompt "Write a 2-3 sentence \
  summary of this change for a PR description.")
gh pr edit --body "$SUMMARY"
```

Migrate an API across many files:

```bash
grep -rl 'old_api_call' src/ | while read file; do
  caudra -p --yolo --allowed-tools Read,Edit </dev/null \
    --prompt "In $file, migrate old_api_call() to new_api_call(). Keep behavior identical."
done
```

Use `</dev/null` inside a loop fed by a pipe. Otherwise, Caudra reads the remaining loop input as prompt text.

Cost tracking:

```bash
caudra -p --output-format json --prompt "refactor the database layer" | jq '.total_cost_usd'
```
