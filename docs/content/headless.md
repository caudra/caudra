---
title: "Headless Mode"
description: "--print for scripts and CI. Drop-in Claude Code compatible."
---

Headless mode runs Caudra without the interactive UI, for scripts, CI, and automation. Start it with `--print` or `-p`, and give the prompt with `--prompt`, on stdin, or both:

```bash
caudra --print --prompt "explain this codebase"
echo "list all TODO comments" | caudra -p
```

- With both, Caudra appends the piped text after `--prompt`, so you can attach command output to an instruction.
- With neither, `--print` is an error.

## Output formats

`--output-format` picks what a `--print` run writes to stdout:

| Format | Description |
|--------|-------------|
| `text` | The final answer only (default) |
| `json` | One result object with metadata. Add `--verbose` for an array of turn-by-turn messages with the result last. |
| `stream-json` | JSONL stream, one event per line |

```bash
caudra --print --output-format json --prompt "fix the tests"
```

The JSON result has these fields:

| Field | Value |
| --- | --- |
| `type` | `result` |
| `subtype` | `success`, or `error` when `is_error` is `true` |
| `is_error` | `true` when the run ended in an error |
| `duration_ms` | The run's duration in milliseconds |
| `num_turns` | The number of turns |
| `result` | The final answer as `text` prints it, without text the model wrote before its last tool call or a compaction summary |
| `structured_output` | The final answer as an object that matches the schema, or `null` when it does not match. Present only with [`--json-schema`](/docs/headless/structured/#answers-from-the-full-agent). |
| `stop_reason` | Why the run stopped |
| `session_id` | The session's id |
| `total_cost_usd` | Money owed for the run |
| `subscription_cost_usd` | The list price of what a subscription covered. Caudra never adds it to `total_cost_usd`. See [Token economy](/docs/token-economy/#spend-on-a-subscription). |
| `usage` | Token usage |
| `autopilot` | Present only with `--autopilot`. See [Autopilot in headless runs](#autopilot-in-headless-runs). |

### Exit codes

The `--print` exit code reports success or failure in every output format.

| Code | When |
| --- | --- |
| `0` | The run succeeded. |
| `1` | The run failed (`is_error: true`), for example because a provider refused the request, a goal was impossible, the final answer does not match `--json-schema`, or the [space](#spaces-in-headless-runs) has spent its budget. |

### Flags for one run

These flags shape a `--print` run without changing your configuration:

| Flag | Effect |
| --- | --- |
| `--system-prompt <TEXT>` | Replaces Caudra's system prompt |
| `--append-system-prompt <TEXT>` | Adds text to the end of the system prompt |
| `--effort <LEVEL>`, `--thinking <SETTING>` | Sets [how much the model thinks](/docs/headless/structured/#effort-and-thinking) |
| `--json-schema <FILE\|JSON>` | Holds the final answer to a [JSON Schema](/docs/headless/structured/#schemas) |

### Autopilot in headless runs

With `--autopilot`, [autopilot](/docs/autopilot/#headless-and-ci) answers the run's permission prompts and denies a prompt it leaves to a human. A `/goal <condition>` prompt becomes the goal autopilot owns. The JSON result then carries an `autopilot` object:

```json
"autopilot":{"ended":true,"end":{"reason":"budget","kind":"continuations"},
             "continuations":100,"decisions":37,"escalations":2}
```

- `end` is absent while autopilot is still engaged. [Autopilot events](/docs/headless/sdk/#autopilot-events) lists its shapes.
- An end for a spent budget or an error makes the run an error, as an impossible goal already does. A stall that autopilot recovered from does not.
- `json` with `--verbose` and `stream-json` include each autopilot event as an SDK `system` message. Without `--verbose` or `stream-json`, [caveats](/docs/headless/sdk/#caveats) go to stderr.

### Spaces in headless runs

A headless run works in the [space](/docs/spaces/) of its folder's project and stays within the limits there.

- `--space <name>` picks the space when the folder has no project, or when its project is shared with that space.
- Caudra may have matched the folder with a project of another space [by evidence alone](/docs/projects/#the-space-of-a-project). The run then fails and names both. Pass `--space`, or confirm the project once with `caudra project bind`.
- In a script that an agent runs, a headless run works in the space of that agent. It fails with `An agent can start a session only in its own space.` if that space may not use the folder or if `--space` names another one.

## Structured answers and batches

A structured answer is a JSON object that matches your schema. `--print --bare` gets one with a single request that has no tools and saves no session, and `caudra batch` sends one such request per line of a file. See [Structured answers](/docs/headless/structured/).

## Claude Code compatibility

Caudra's `--print` is a drop-in replacement for Claude Code's:

```bash
# Before
claude "fix the bug" --print --output-format json

# After
caudra --print --output-format json --prompt "fix the bug"
```

The JSON fields, `--output-format` options, and `--verbose` behavior are the same, so scripts that parse Claude Code output work unchanged. The prompt moves to `--prompt`, because Caudra reads a bare word as a subcommand.

## Agent messaging {#cross-session-messaging}

Sessions outside the TUI send and receive [agent messages](/docs/messaging/) once their process links to a [hub](/docs/messaging/#the-hub). These sessions take part:

- sessions that `caudra serve` and [`caudra node`](/docs/serve/nodes/) run
- a one-shot `--print` run
- an [SDK stream session](/docs/headless/sdk/)
- a session that a standalone [`caudra acp`](/docs/acp/) starts

A `--print` run, an SDK stream session, and a standalone `caudra acp` session link to the hub that holds this machine's mail, picked as [The hub](/docs/messaging/#the-hub) describes. That link carries only messages:

- The hub shows neither the process nor its sessions in the web UI, and opens nothing on the link.
- While the process runs, it dials again after a lost or failed link, so a hub started later picks it up.
- At start, the process waits at most one second for the hub. Without a hub, it runs anyway, and a send fails with `Messaging needs a running hub`.

A session that takes part follows these rules:

- It answers to a [messaging name](/docs/messaging/#messaging-names). Resuming keeps the name and the session's inbound policy.
- Messages that arrive during a run join it at a safe boundary.
- A message to an idle session starts an automatic run that reads it, unless the sender marked the message [quiet](/docs/messaging/#quiet-messages).
- `--group` is TUI-only. A session opened with saved [consumer group](/docs/messaging/topics/#consumer-groups) memberships keeps them and takes their work between runs, as a TUI member does. A `--print` run never takes work.

To tell running agents about an event from a script or CI job without starting an agent, use [`caudra message`](/docs/cli/messaging/#caudra-message).

The same [inbound policy, same-user trust assumption, and provider exposure](/docs/permissions/#cross-session-messages) apply as in the TUI.

## SDK stream mode {#sdk--stream-mode}

Tools that speak the Claude Code SDK wire protocol drive Caudra with `--input-format stream-json`, including background tasks, goals, hooks, and autopilot. See [SDK stream mode](/docs/headless/sdk/).

## Examples

Use `caudra --print` to send compiler errors to the agent for a fix:

```bash
cargo build 2>&1 | caudra --print --yolo --prompt "Fix these compiler errors."
```

Generate a changelog from recent commits:

```bash
git log --oneline v1.2.0..HEAD | caudra --print --prompt "Write a user-facing \
  changelog grouped by: Added, Changed, Fixed. Skip chores."
```

Write a pull request summary in CI:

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

Track cost:

```bash
caudra -p --output-format json --prompt "refactor the database layer" | jq '.total_cost_usd'
```
