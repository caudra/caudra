---
title: "CLI"
description: "Flags and subcommands (auth, models, acp, prompt, ...)."
---

`caudra` without a subcommand starts the TUI. Subcommands cover auth, models, MCP OAuth, updates, and debug helpers. Many flags only apply to one of three run paths: TUI, one-shot `--print`, or SDK (`--print --input-format stream-json`).

```bash
caudra [OPTIONS]
caudra <COMMAND>
```

The first message comes from `--prompt`, from piped stdin, or from both. Without `--print`, the TUI opens and that text is sent as the first message. With `--print`, Caudra runs non-interactively and exits when done.

Caudra takes no positional argument. A bare word is read as a subcommand, so `caudra mdoels` reports an unknown subcommand and suggests `models` rather than opening a session named after the typo.

When interactive Caudra starts in a Herdr pane, it automatically reports native `caudra` lifecycle state through Herdr's inherited environment and public custom-agent API. `--print` and SDK mode do not claim pane lifecycle authority. The report names the prompt that blocks the agent, and the sidebar shows the focused session's title, model and context usage. Each report also carries a resume command, so Herdr can restore the pane after a restart. It is `caudra --session <id>` for the focused session once that session is saved, and a bare `caudra` before then. Herdr receives the command only when `caudra` is on `PATH`, because Herdr types it into the pane's shell. Exiting Caudra withdraws it. A hangup or a stopped Herdr server leaves it in place. See [Worktrees](/docs/worktrees/#herdr-integration).

In an Orca terminal, interactive Caudra reports its state to Orca in the terminal output instead. The report carries the state, the model, the label of the blocking prompt, and, once the session is saved, the session id that `caudra --resume <id>` takes. See [Notifications](/docs/notifications/#orca).

`caudra --session <id>` opens a local session in the directory it works in, wherever you run the command, so project config, plugins and MCP servers come from that directory. A session left in a removed worktree moves back to a remaining checkout first.

`caudra update`, `caudra rollback`, `caudra logs`, and `caudra config` do not read settings, so a broken `caudra.toml` cannot stop them.

## caudra decisions

Manage [decision endpoints](/docs/providers/#decision-endpoints) and the decision log without starting an agent:

```bash
caudra decisions list
caudra decisions use openai
caudra decisions use off
caudra decisions test
caudra decisions rename openai judge
caudra decisions status
caudra decisions stats --feature permission
caudra decisions export --feature permission > decisions.jsonl
caudra decisions purge --yes
```

`list` shows every endpoint in `providers.toml` with its protocol, model, host, and key source, and marks the active one. The key source is `saved` for a key that login saved, `env:NAME` for an `api_key` of one whole `{env:NAME}` or a preset's variable, `config` for any other `api_key`, or `none`. An endpoint whose table does not validate shows its host as `(invalid)`. `use <name>` checks the endpoint, reports any problem, and makes it active. `use off` turns decisions off. Caudra saves the choice globally. Processes that are already running keep their endpoint until they restart. `test [name]` asks the active endpoint, or the one you name, whether a true sentence is true, and prints the model that answered, the latency, and the probability. It fails with the reason when the endpoint cannot be reached, refuses the key, or answers something that is not a decision. `rename <from> <to>` renames an endpoint's table, its saved key, and its recorded spend, and an active endpoint stays active. It refuses a name another endpoint uses and an endpoint a managing hub lends. On a hub, the nodes it lends the endpoint to keep it under the new name.

`status` shows effective configuration without contacting the endpoint, including the active `endpoint` name. Reachability is `not_probed`. `stats` prints JSON with counts, errors, latency percentiles and labelled agreement, using the currently configured thresholds. `acted_count` counts the rows whose effect is not `none`, and `last_timestamp` is the newest row's time in epoch seconds. `export` writes JSONL with only labelled questions in laya-evals format. These commands do not enable logging or create a database. The decision log uses tables in `caudra.db`. `purge --yes` deletes recorded decisions and labels from those live tables, leaving sessions, messages, and the shell runs behind shell ETAs intact. It does not erase copies in SQLite free pages, WAL files, or backups.

`stats` and `export` accept `--feature`. Log feature names are `permission`, `auto`, `shell_effect`, `content`, `skill_suggestions`, `code_suggestions`, `goal`, `subagent_routing`, `question_tool_nudge`, `memory_nudge`, `memory_placement`, `todo_nudge`, `memory_search`, `history_search`, `memory_recall`, `memory_duplicates`, `compaction_retention`, `output_pointers`, `source_code_context`, and `code`. They differ from some configuration keys. With no database, statistics are empty and export writes nothing. Administration requires local persistent storage and rejects `--ephemeral`.

Labels are partial evidence, not a complete evaluation dataset. Tool-search actual-use labels and shell-effect observed-filesystem labels are not collected. Effect fields are a partial action record. A value of `none` does not prove that no advice or routing was applied. Redaction is best effort. Review exported states and question text before sharing them. See [decision engine advice](/docs/permissions/#decision-engine-advice) and [configuration](/docs/configuration/#decisions).

## caudra embeddings

Manage [embedding endpoints](/docs/providers/#embedding-endpoints) without starting an agent:

```bash
caudra embeddings list
caudra embeddings use gemini
caudra embeddings use off
caudra embeddings test [name]
caudra embeddings rename gemini vectors
```

`list` shows every endpoint in `providers.toml` with its model, vector width, host, and key source, and marks the active one. `use <name>` checks the endpoint and makes it active, and `use off` leaves none active. `test` embeds one word with the active endpoint, or the one you name, and prints the vector width and the latency. It fails with the reason when the endpoint cannot be reached, refuses the key, or answers without a vector. `rename <from> <to>` renames an endpoint as `caudra decisions rename` does.

## caudra message

Send and read [agent messages](/docs/messaging/#messages-from-scripts) from scripts without starting an agent:

```bash
caudra message publish --topic ci.failures "Build 1042 failed"
caudra message broadcast --from release "v2.3.0 is tagged"
caudra message send --to @ci-watcher < report.txt
caudra message send --to-session "$CAUDRA_SESSION_ID" "Release build finished"
caudra message log --topic 'ci.*' --limit 50 --json
```

Every subcommand runs on the [hub](/docs/messaging/#the-hub) that holds this machine's mail. That is the `caudra serve` running on this machine, unless `[link] mail_hub` names a paired hub. Otherwise the command opens a link of its own to the paired hub that `mail_hub` names, or to the only paired hub. Without a hub, it fails with `Messaging needs a running hub`. With several paired hubs, no local server, and no `mail_hub`, it fails and names the key to set.

`publish` sends to the live sessions subscribed to one concrete topic. `broadcast` sends to the live sessions that opted in to broadcasts. Both reach at most `max_fanout` sessions, and the receipt counts the rest as skipped. `send` sends to the live session that holds a [messaging name](/docs/messaging/#messaging-names), given to `--to` with or without its `@`. `--to-session <ID>` names the session by its id instead, such as `$CAUDRA_SESSION_ID` in a command the session runs. The message then reaches the session under the name it holds when the message goes out, or queues under the name it saved while it is not live. See [Notify the session that started a script](/docs/messaging/#notify-the-session-that-started-a-script). The text is the last argument. Without it, the command reads stdin, which must not be a terminal. The text must be UTF-8 within 32 KiB, and one trailing line ending on stdin is dropped.

| Flag | Description |
|------|-------------|
| `--from <LABEL>` | The sender name recipients see, `script` by default. Rate limits and duplicate checks count each label as one sender. A label may not start with `app:`, which marks mail from an app |
| `--key <KEY>` | A [retry key](/docs/messaging/#retry-keys). Running the command again with the same key and message prints the first receipt instead of sending a second copy |
| `--json` | Print the receipt as one JSON object |

Each send prints a receipt with one line per recipient and its [delivery status](/docs/messaging/#delivery-receipts-and-lifetime). `publish` and `broadcast` exit 0 once the message is recorded, even when no live session receives it. A recorded topic message remains available for catch-up. `send` exits 1 unless the recipient queued or held the message. Usage errors exit 2, an invalid `--key` among them. Other failures exit 1, such as a disabled experiment, no hub, an unknown name, a session that is not live and saved no name, a history that cannot record the message, or a `--key` already used for another message.

`log` prints recorded messages oldest first, the newest 20 by default:

| Flag | Description |
|------|-------------|
| `--topic <PATTERN>` | Only topic messages that a subscription pattern matches |
| `--broadcast` | Only broadcasts |
| `--with <NAME>` | Only direct messages to or from the session that held this messaging name |
| `-n`, `--limit <COUNT>` | How many of the newest messages to print, from 1 to 1000 |
| `--json` | One JSON object per message with `seq`, `message_id`, `sent_ms`, `kind`, `topic`, `sender`, `text`, `reply_to`, and `recipients`. A [thread](/docs/messaging/#threads) reply adds `thread`, with the `seq` and `message_id` of its `root` and `parent` |

The filters cannot be combined. Without one, `log` prints messages of every kind, direct messages included. `log`, `group`, and `work` read the hub's history. JSON output leaves out session ids. `caudra message` rejects `--ephemeral`.

A topic publication that feeds [consumer groups](/docs/messaging/#consumer-groups) also lists the work item it queued for each group. Its `--json` receipt holds them in `queued`.

### Consumer groups from the shell

`caudra message group` creates and changes consumer groups, and `caudra message work` inspects and manages their work. Sessions join a group with `--group` or `/groups`, and nothing else creates one:

```bash
caudra message group create build-fixes --topic ci.failures --topic 'ci.flaky.*' --concurrency 2
caudra message group list
caudra message work list --group build-fixes --state paused
caudra message work retry bright-calm-river
```

| Command | Action |
|---|---|
| `group create <GROUP> --topic <PATTERN>...` | Create a group for the given topic patterns. It queues work only for later publications |
| `group update <GROUP>` | Change the policy flags given. `--topic` replaces every pattern |
| `group list`, `group show <GROUP>` | Show groups with their patterns, policy, and work counts |
| `group pause <GROUP>`, `group resume <GROUP>` | Stop handing out work while the queue keeps growing, then start again |
| `group delete <GROUP>` | Delete a group whose work has all finished. A new group with the same name starts empty |
| `work list` | Show the newest work items, filtered with `--group` and `--state` (repeatable), and paged with `-n` and `--before <WORK>` |
| `work show <WORK>` | Show one item with its message and every attempt |
| `work retry <WORK>` | Queue a paused, failed, or cancelled item again with a full set of attempts |
| `work pause <WORK>` | Hold a queued item until it is retried |
| `work cancel <WORK>` | Give up on a queued, paused, or failed item |

| Flag | Description |
|------|-------------|
| `--concurrency <N>` | Items the group's members work on at once, 1 by default, at most 16 |
| `--attempts <N>` | Attempts an item gets before it fails, 3 by default, at most 10 |
| `--backlog <N>` | Unfinished items the group holds before publications to it fail, at most 1000, which is also the default |
| `--json` | One JSON object per group or work item, without session ids |

A state is one of `pending`, `leased`, `pausing`, `paused`, `completed`, `failed`, or `cancelled`. `work retry` warns on stderr when the item already ran, because its earlier attempts may have had effects. A refused change, such as deleting a group with unfinished work, exits 1 with the reason.

### Ingress tokens from the shell

`caudra message tokens` manages the ingress tokens that let a webhook post messages to the hub. Tokens live on the hub, so these commands need `caudra serve` running on this machine. On a machine without one, they fail and say to run the command on the hub's machine:

```bash
caudra message tokens create --label home-assistant --to @house-agent --topic 'home.*'
caudra message tokens list
caudra message tokens change mtk_01m74j70wseejvse8rx38arjz7 --policy accept
caudra message tokens revoke mtk_01m74j70wseejvse8rx38arjz7
```

| Command | Action |
|---|---|
| `tokens list` | Show every token with its label, policy, scopes, limits, and last use. It never shows a secret |
| `tokens create --label <LABEL>` | Create a token and print its secret once |
| `tokens change <ID>` | Change the label, scopes, policy, or limits given. `--to` or `--topic` replaces every scope |
| `tokens revoke <ID>` | Refuse the token's requests from then on. Messages it already sent stay queued |

| Flag | Description |
|------|-------------|
| `--label <LABEL>` | The sender name recipients see for the token's messages |
| `--to <NAME>` | A messaging name the token may send to. Repeat for more |
| `--topic <PATTERN>` | A topic pattern the token may publish to. Repeat for more |
| `--policy <hold\|accept>` | `hold`, the default, holds every message for review. `accept` lets each recipient's inbound policy decide |
| `--rate <N>` | Requests a minute, 60 by default |
| `--daily-messages <N>` | Messages a day, 1,000 by default |
| `--daily-bytes <BYTES>` | Message bytes a day, 32 MiB by default |
| `--daily-usd <USD>` | US dollars at list price that the agent turns the token's messages start may spend a day. No limit by default |
| `--signed` | With `create`, also require an HMAC signature on each request, made with a signing key printed once |
| `--subscribe` | With `create`, make a token that only [streams the hub's events](/docs/messaging/#stream-events-to-a-program) and can never send. It takes no `--to`, `--topic`, or `--signed` |
| `--json` | Print each token as one JSON object. With `create`, the object holds the secret and any signing key |

`create` prints the secret, and with `--signed` the signing key, only this once, and warns on stderr to store them. The hub keeps only a hash of the secret, so a lost secret means a new token. A token's message reaches the recipient from `<LABEL> (webhook)`, with no reply target.

### Event subscriptions from the shell

`caudra message subscriptions` manages the subscriptions through which a subscribe token [streams the hub's events](/docs/messaging/#stream-events-to-a-program). Like tokens, they live on the hub and need `caudra serve` running on this machine:

```bash
caudra message subscriptions create mtk_01m74j70wseejvse8rx38arjz7 --kind held --kind undelivered
caudra message subscriptions list mtk_01m74j70wseejvse8rx38arjz7
caudra message subscriptions remove mtk_01m74j70wseejvse8rx38arjz7 sub_01m74j70wseejvse8rx38arjz7
```

| Command | Action |
|---|---|
| `subscriptions list <TOKEN>` | Show the token's subscriptions with their filters, the newest acknowledged event, and the generation of the latest stream |
| `subscriptions create <TOKEN>` | Open a subscription that starts after the newest event. A token holds at most 4 |
| `subscriptions remove <TOKEN> <ID>` | Remove the subscription, which ends its stream and drops its acknowledgement |

| Flag | Description |
|------|-------------|
| `--kind <KIND>` | With `create`, only events of this kind: `commission`, `commission_note`, `topic`, `held`, or `undelivered`. Repeat for more |
| `--topic <PATTERN>` | With `create`, only events on topics this pattern matches. Repeat for more |
| `--agent <AGENT>` | With `create`, only events about this agent, by id or messaging name. Repeat for more. With `--topic`, an event that matches either passes |
| `--json` | Print each subscription as one JSON object |

A refused command, such as a subscription for a token that can send, exits 1 with the reason.

### Pause the hub

`caudra message pause` stops the hub of this machine's server from delivering queued mail and waking agents. It keeps queueing what arrives. `caudra message resume` delivers what waited. Both need `caudra serve` running on this machine.

### Check the setup

`caudra message check` checks what messaging needs on this machine and prints one line for each check, starting with `ok`, `note`, `warning`, or `error`. A line that fails says how to fix it. It exits 1 when any line is an error, else 0. [Check your setup](/docs/messaging/#check-your-setup) lists what it checks:

```bash
caudra message check
```

## caudra agents

`caudra agents` manages the hub's [persistent agents](/docs/messaging/#persistent-agents), which wake on mail into a conversation of their own. Agents live on the hub, so these commands need `caudra serve` running on this machine. Name an agent by its id or its messaging name:

```bash
caudra agents create --alias release --cwd /home/me/src/app --inbound hold
caudra agents list
caudra agents edit release --model anthropic/claude-opus-5-5 --per-hour 20
caudra agents pause release
caudra agents retire release
caudra agents reclaim release --old agt_01m7c3q9v0e5k8s2t4w6y8z0ab --new agt_01m7d8f2h4j6k8m0n2p4r6t8vw
```

| Command | Action |
|---|---|
| `list` | Show the agents that are not retired |
| `show <AGENT>` | Show one agent, its definition, and its conversation |
| `create --cwd <DIR>` | Create an agent that works in `DIR`, an absolute path on its machine |
| `edit <AGENT>` | Change the current definition. With `--revision <N>`, change revision `N` and fail when another change replaced it |
| `pause <AGENT>` | Stop waking the agent. Mail to it queues |
| `resume <AGENT>` | Wake the agent again for the mail queued meanwhile |
| `retire <AGENT>` | Retire the agent for good. Its messaging name then refuses mail |
| `reclaim <NAME> --old <ID> --new <ID>` | Give a retired name to another agent. Senders must then add the new agent's id, as `@name#agt_…` |

| Flag | Description |
|------|-------------|
| `--alias <NAME>` | With `create`, the messaging name the agent answers to. An agent created without one can reclaim a retired name later |
| `--node <NODE>` | With `create`, the paired node the agent runs on, as `caudra serve nodes list` prints it. The hub's own machine by default |
| `--cwd <DIR>` | The absolute directory the agent works in |
| `--model <SPEC>` | The model a new conversation runs on. The node's default when unset. `edit --default-model` clears it |
| `--profile <PROFILE>` | The [system prompt profile](/docs/system-prompts/) a new conversation opens with. `edit --default-profile` clears it |
| `--inbound <accept\|auto\|hold\|refuse>` | The agent's [inbound policy](/docs/permissions/#cross-session-messages), `auto` by default |
| `--ceiling <ask\|auto\|yolo>` | The most permissive permission mode the agent's conversation may run in, `ask` by default |
| `--max-concurrent <N>` | Wakes that may run at once, 1 by default |
| `--per-hour <N>` | Wakes an hour may start, 60 by default |
| `--disabled` | With `create`, keep the agent from waking until `edit --enable` |
| `--enable`, `--disable` | With `edit`, let the agent wake, or keep it from waking while its mail queues |
| `--json` | Print each agent as one JSON object |

## caudra commissions

`caudra commissions` reads and acts on the hub's [commissions](/docs/messaging/#commissions) as you, never as an agent. Commissions live on the hub, so these commands need `caudra serve` running on this machine:

```bash
caudra commissions list --awaiting-approval
caudra commissions show com_01m74j70wseejvse8rx38arjz7
caudra commissions approve com_01m74j70wseejvse8rx38arjz7
caudra commissions guide com_01m74j70wseejvse8rx38arjz7 "Deploy to staging first" --interrupt
```

| Command | Action |
|---|---|
| `list` | Show commissions, newest request first, the newest 20 by default. `--state`, `--awaiting-approval`, and `--agent` filter them, and `-n` prints up to 200 |
| `show <ID>` | Show one commission, the text of its request, and its latest notes |
| `approve <ID>` | Approve a request that waits for your approval. The assignee still accepts it |
| `reject <ID> --reason <TEXT>` | Reject a request that waits for your approval. Its requester reads why |
| `guide <ID> <TEXT>` | Send the assignee of an accepted or running commission your [guidance](/docs/messaging/#guidance). With `--interrupt`, also stop the step it works on |
| `cancel <ID> --reason <TEXT>` | Cancel an unfinished commission, which stops the assignee's work on it. Its requester reads why |

`approve`, `reject`, `guide`, and `cancel` act on the current revision, or on the one `--revision <N>` names, and fail when another change replaced it. `--json` prints each commission as one JSON object.

## Flags by run path

| Flag | TUI | `--print` | SDK (`stream-json`) |
|------|-----|-----------|---------------------|
| `--prompt` | yes | yes | no (messages arrive on the wire) |
| `-m` / `--model` | yes | yes | yes |
| `--account` | yes | yes | yes |
| `--yolo` | yes | yes | yes (or `--permission-mode bypassPermissions`) |
| `--auto` | yes | yes | yes (or `--permission-mode auto`) |
| `--no-plugins` / `--no-commands` | yes | yes | yes |
| `--allowed-tools` / `--disallowed-tools` | yes | yes | yes |
| `--system-prompt-profile` | yes | yes | yes |
| `--ephemeral` | yes | yes | yes |
| `--no-snapshots` | yes | yes | yes |
| `-c` / `--continue`, `-s` / `--session` | yes | no (always new session) | yes |
| `--exit-on-done` | yes | n/a (always exits) | n/a |
| `--name`, `--topic`, `--receive-broadcasts`, `--group` | yes | no | no |
| `--attach` | yes | no | no |
| `--autopilot` | yes | yes | yes |
| `--image` | no (use Ctrl+V paste) | yes | via wire protocol |
| `--verbose`, `--output-format` | no | yes | stream only |
| `--system-prompt`, `--append-system-prompt` | no | no | yes |
| `--max-turns`, `--session-id`, `--fork-session` | no | no | yes |
| `--permission-mode` | no | no | yes |
| `--include-partial-messages` | no | no | yes |

### Shared flags (detail)

| Flag | Description |
|------|-------------|
| `-p`, `--print` | Non-interactive run. See [Headless Mode](/docs/headless/) |
| `--prompt <TEXT>` | First message of the session. Piped stdin is appended after it when both are present. Distinct from `-p`, which selects non-interactive output |
| `--ephemeral` | Store the session, outputs, file change records, input history, and stash in a temporary root removed at exit. Credentials, trust, and preferences remain persistent |
| `--no-snapshots` | Turn off file change recording and file revert for this process. Also applies to ACP. Records already made stay stored, and an existing file revert can still be unreverted. See [Disable change recording](/docs/sessions/#disable-change-recording) |
| `--image <PATH>` | Attach an image in `--print` mode (repeatable). Paths must be png, jpeg, gif, or webp |
| `-m`, `--model <SPEC>` | Model as `provider/model-id`. Falls back to the last used model, then `provider.default_model` in config, then a signed-in built-in provider, then a custom provider with a credential. See [Default model](/docs/quick-start/#default-model-optional) |
| `--account <PROVIDER:NAME>` | Pin a provider [account](/docs/accounts/#choose-the-account) for this run, or use `PROVIDER:auto` to let Caudra choose. Repeat for other providers. Nothing is saved. `CAUDRA_ACCOUNT` takes the same values separated by commas, and the flag wins for a provider that both name |
| `--verbose` | Full turn-by-turn messages in `--print` output |
| `-c`, `--continue` | Resume the most recent session in this directory (TUI / SDK only) |
| `-s`, `--session` / `--resume <ID>` | Resume a specific session (TUI / SDK only) |
| `--output-format <text\|json\|stream-json>` | Output shape for `--print` (default `text`) |
| `--input-format <text\|stream-json>` | With `--print`, `stream-json` enters SDK mode |
| `--no-commands` | Skip custom commands from every user and project command directory |
| `--no-plugins` | Turn Lua off for this process, even when `experimental.lua_plugins` is on. No Lua runtime starts, so no `init.lua` or Lua plugin runs. `caudra.toml`, `permissions.toml`, custom commands, and env files load as usual. Use it to recover from a broken `init.lua` or keymap override |
| `--yolo` | Skip permission prompts on gated tools (alias: `--dangerously-skip-permissions`). Deny rules still apply |
| `--auto` | Start in [Auto mode](/docs/permissions/#auto-mode). Cannot be combined with `--yolo` |
| `--exit-on-done` | Exit when the agent finishes (TUI wrapper scripts) |
| `--attach <NODE/SESSION>` | Open the session another node runs in a remote tab (repeatable). Needs a server running on this machine with this state directory. Not available on Windows. An update restart reopens your local tabs only, so attach remote sessions again with `/attach`. See [Attach a TUI to a session](/docs/serve/#attach-a-tui-to-a-session) |
| `--name <NAME>` | Give the initial TUI session this [messaging name](/docs/messaging/#messaging-names) instead of one derived from its title or worktree. Caudra adds the `peer_` prefix when you leave it out |
| `--topic <PATTERN>` | Subscribe the initial TUI session to a [topic pattern](/docs/messaging/#topics-and-broadcasts), in addition to its saved ones (repeatable) |
| `--receive-broadcasts` | Opt the initial TUI session in to [broadcasts](/docs/messaging/#topics-and-broadcasts) |
| `--group <GROUP>` | Let the initial TUI session take work from an existing [consumer group](/docs/messaging/#consumer-groups), in addition to its saved memberships (repeatable). Startup fails when the group does not exist |
| `--autopilot` | Engage [autopilot](/docs/autopilot/) in the session Caudra starts with. With `-p`, a `/goal <condition>` prompt becomes the goal autopilot owns. `/reload` and `/cd` keep the engagement and its budget. Refused by `caudra acp` |
| `--allowed-tools <LIST>` | Comma-separated allow list (PascalCase or snake_case) |
| `--disallowed-tools <LIST>` | Comma-separated deny list |
| `--system-prompt-profile <NAME>` | Select a profile from the user `system-prompts` config directory. See [System Prompt Profiles](/docs/system-prompts/) |
| `--session-id <ID>` | Session id for SDK mode |
| `--fork-session` | Load a session's history under a new id (SDK) |
| `--max-turns <N>` | Cap agent turns (SDK) |
| `--system-prompt <TEXT>` | Replace the system prompt (SDK only) |
| `--append-system-prompt <TEXT>` | Append to the built-in system prompt (SDK only) |
| `--permission-mode <MODE>` | SDK: `default`, `auto`, `acceptEdits`, `plan`, or `bypassPermissions` |
| `--include-partial-messages` | Stream partial deltas in SDK mode |

### Tool name lists

`--allowed-tools` / `--disallowed-tools` accept PascalCase (`FileRead,FileEdit,Shell`) or snake_case (`file_read,file_edit,shell`). Caudra converts PascalCase to snake_case and checks the result against the built-in tool names. Tools that Lua plugins register match by their exact name, and only while plugins run. Unknown names fail with the complete list of valid names.

Both lists also take MCP names: `github.create_issue` for one tool, `github.*` for a server. Those keep their exact spelling. Once `--allowed-tools` is set, the model sees only the MCP tools it names, so a list of built-in names alone turns every MCP tool off. The persistent form of the deny list is `agent.disabled_tools`, described in [Disabling tools](/docs/tools/#disabling-tools).

### Permission modes (SDK)

| Mode | Effect |
|------|--------|
| `default` | Normal permission prompts |
| `auto` | Same as `--auto` for the SDK path |
| `acceptEdits` | Accepted for Claude Code compatibility. Currently the same as `default` |
| `plan` | Agent mode plan with plan file `./plan.md` under cwd |
| `bypassPermissions` | Same as `--yolo` for the SDK path |

If both `--yolo` and `--permission-mode` are set, the explicit mode wins. Unknown mode names warn and fall back to `default`.

Several other Claude Code flags are accepted and ignored so existing scripts keep parsing. Caudra prints a warning when you pass one of them.

### Shell host configuration

On Unix, Workcell uses a host-bound absolute Bash executable with `--noprofile --norc -c`. It does not search `PATH` for the shell or implicitly source login files, `.bashrc`, `BASH_ENV`, or `ENV`.

Commands start from a cleared environment. They receive only these variables, each one only when the host has it set:

- `PATH`, `HOME`, `USER`, `LOGNAME`, `TMPDIR`, `TMP`, `TEMP`, `LANG`, `LC_ALL`, and `TERM`.
- `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, and `NO_PROXY` in uppercase and lowercase, with any credentials in their URLs.
- `HERDR_ENV`, `HERDR_PANE_ID`, `HERDR_TAB_ID`, `HERDR_WORKSPACE_ID`, `HERDR_SOCKET_PATH`, and `HERDR_BIN_PATH`, so a command sees the [Herdr pane](/docs/worktrees/#herdr-integration) Caudra runs in.
- `ORCA_PANE_KEY`, `ORCA_TAB_ID`, `ORCA_WORKTREE_ID`, `ORCA_WORKSPACE_ID`, `ORCA_TERMINAL_HANDLE`, `ORCA_USER_DATA_PATH`, `ORCA_CLI_COMMAND`, `ORCA_CLI_BIN_DIR`, `ORCA_REMOTE_CLI_BIN_DIR`, `ORCA_RELAY_DIR`, `ORCA_RELAY_NODE_PATH`, and `ORCA_RELAY_SOCKET_PATH`, so a command sees the [Orca terminal](/docs/worktrees/#orca-integration) Caudra runs in. Orca's hook and launch tokens and its cloud credentials are not forwarded.
- `ComSpec`, `SystemRoot`, and `WINDIR` on Windows.

Commands also get `NO_COLOR=1` and `CLICOLOR=0`, so tools that honor those conventions print no color codes. An explicit flag such as `--color=always` still wins. Other host variables and startup hooks are not forwarded unless you [forward them](#forwarding-more-variables).

`WORKCELL_BASH_EXECUTABLE` selects an absolute Bash path from Caudra's environment. Runtime selection takes precedence over the same build-time variable. With neither set, Workcell tries `/bin/bash`, then `/usr/bin/bash`. An explicit empty, relative, missing, or invalid override fails instead of falling back. The selected executable is bound and revalidated before execution. A changed executable requires restarting the shell host.

```bash
WORKCELL_BASH_EXECUTABLE=/usr/bin/bash caudra
```

`WORKCELL_BASH_EXECUTABLE` is host configuration, not a model tool argument or a Caudra CLI flag. Nix builds can supply an absolute store path through the build-time variable. See [Shell parsing](/docs/permissions/#shell-parsing) for authorization limits. A predictable shell startup is not a sandbox.

### Forwarding more variables

Run `/env` to see the variables available to Caudra and choose which ones reach shell commands. With [`caudra serve`](/docs/serve/#node-env-and-secrets), each machine's **Env & secrets** tab in the web UI does the same. The settings live in the global `caudra.toml`:

```toml
[agent.shell_env]
pass = ["DOCKER_HOST", "SSH_AUTH_SOCK", "AWS_*"]
set = { AWS_PROFILE = "readonly", AGENT_TOKEN = "{env:CAUDRA_AGENT_TOKEN}" }
```

- `pass` forwards host variables by exact name or by a `NAME_*` prefix. A name that is unset is skipped. A bare `*` is refused, because the host environment holds your provider keys.
- `set` gives a command a value of its own, so the agent can use a different Docker host or AWS profile from your terminal. `{env:NAME}` reads a value from Caudra's environment or the global `.env`, and `{file:PATH}` reads one from a file. Both keep a secret out of `caudra.toml`. See [Values from files](/docs/configuration/#values-from-files).
- `set` wins over `pass`, and both win over the variables listed above. `NO_COLOR` and `CLICOLOR` are always set last.
- A variable a [hub lends](/docs/secrets/#secrets-from-the-hub) wins over the variables listed above. `pass`, `set`, and secrets win over it, so the machine's own value of a name is the one commands get. `/env` lists lent variables under **Lent by hub**, read-only.
- Names that decide how Bash starts, such as `BASH_ENV`, `ENV`, `IFS`, `PS4`, and `PWD`, are refused, and so is a prefix that would match one.
- Values for `pass` come from the environment Caudra started with and the global `.env`. A project `.env` never supplies one, so a repository cannot choose the value of a variable you forward. Tools in the repository can still read its `.env` file themselves.
- Only the global file may hold this table. A project `.caudra/caudra.toml` that holds it fails to load.
- A change applies from the next shell command, with no restart.
- The commands [pstack's scripts](/docs/code/#pstack-scripts) run, such as `git` and `gh`, get the same environment.

The `execution_environment` tool lists the forwarded names without their values, so the agent can tell you when a command needs a variable you have not forwarded. When a command needs a token, the agent can ask for it on a private card instead. See [Secrets](/docs/secrets/).

Docker contexts already work without this: `docker context use` stores the choice under `~/.docker`, and `HOME` is forwarded.

### Network proxies

Caudra sends its own requests through the proxy that `HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY`, and `NO_PROXY` name. This covers model providers and their sign-in, [MCP servers](/docs/mcp/), [decision endpoints](/docs/providers/#decision-endpoints), telemetry, update checks and downloads, [model list](/docs/providers/#model-list) checks, the web tools, [integrations](/docs/integrations/), and Lua's `caudra.net`.

- An `https://` endpoint uses `HTTPS_PROXY`, and an `http://` endpoint uses `HTTP_PROXY`. Either falls back to `ALL_PROXY`. The uppercase name wins over the lowercase one, and an empty value counts as unset.
- `NO_PROXY` lists hosts, domains, and address ranges, separated by commas, that Caudra reaches directly.
- A numeric loopback address such as `127.0.0.1` or `[::1]` is always reached directly. A name such as `localhost` follows the variables.
- The values come from the environment Caudra started with and the global `.env`. A project `.env` never supplies them, so a repository cannot send Caudra's traffic through a proxy of its choosing. Shell commands still receive the variables listed in [Shell host configuration](#shell-host-configuration).
- An unreadable proxy URL is ignored with a warning in the log, and those requests connect directly.
- A plain `http://` endpoint, such as a decision endpoint with `allow_http = true`, sends its requests and any bearer key to the proxy unencrypted.

## Subcommands

### `caudra permissions`

Audit permission events, discover review-only command patterns, inspect stored rules, repair review descriptions, or review an explicit permission transfer without starting an agent. `audit` and `rebind` emit JSON. `discover`, `inventory`, and `repair-review` default to human-readable output and accept `--json`.

For interactive New, Edit, Duplicate, Copy, and Revoke controls, use the TUI's [`/permissions` manager](/docs/permissions/#stored-rules). These are not `caudra permissions` subcommands.

`discover`, `inventory`, `repair-review`, and `rebind` accept `--database <ABSOLUTE_CAUDRA_DB>` before or after the subcommand. The path must name an existing canonical absolute `caudra.db` file. Symlink and hard-link aliases are rejected. Selecting a database creates no database or directories. Inventory, repair, and rebind reports identify the selected database path. Discovery reports a hashed source identity.

Without `--database`, commands use this build's data namespace. Development builds default to `caudra-debug`, not the production `caudra` namespace. To preview repair of the standard Linux production database with a development binary, select it explicitly:

```bash
./target/debug/caudra permissions repair-review \
  --database "$HOME/.local/state/caudra/caudra.db" --json
```

Use the actual production path if your state directory differs. Keep the same `--database` selection when moving from inspection to apply.

```bash
caudra permissions audit
caudra permissions audit --log permission-sample.jsonl \
  --since 2026-09-14T00:00:00Z --max-bytes 8388608
```

`audit` reads the current canonical log unless `--log` selects another existing regular file. It rejects `--database`. It does not create directories, open the permission database, or scan rotated logs or session history.

| Flag | Effect |
|---|---|
| `--log <JSON_LOG>` | Read this file instead of the current canonical log |
| `--since <RFC3339>` | Include prompt and decision events independently at or after this timestamp |
| `--max-bytes <BYTES>` | Tail-read budget, including the boundary probe. Defaults to 8 MiB and clamps to 1 byte through 32 MiB |

The sample covers one file's bounded tail. It processes at most 50,000 complete lines forward within that tail, skipping lines larger than 64 KiB. Output reports skipped partial or oversized lines and complete bytes left unprocessed. Concurrent appends, rotation, or truncation can leave the sample incomplete.

Counts are log events, not deduplicated requests. There is no total-invocation denominator, so they cannot establish a prompt rate. Output separates explicit decisions, rule settlements, policy denials, and abandoned waits. Wait summaries pair `manager_id` and `request_id`, falling back to request ID alone when the manager ID is absent. Duplicate or colliding keys are excluded from waits. Time and sample boundaries can leave pairs incomplete. Waits include unattended time and can overlap, so they do not measure active human time. Commands, resources, identifiers, and arbitrary log strings are not emitted.

```bash
caudra permissions inventory
caudra permissions inventory --json
caudra permissions inventory --project /work/new --known-root /work/old
caudra permissions rebind --old-root /work/old --new-root /work/new
caudra permissions rebind --old-root /work/old --new-root /work/new \
  --candidates candidates.json --select FULL_RULE_ID
```

`inventory` includes persistent rules across projects and conversation rules from stored sessions, including revoked rules. Human output shows full IDs, creation and revocation times, binding status, authority, and sanitized review descriptions. Missing inputs and scopes are marked unavailable. Supplied `--known-root` paths can supply hash-verified scope labels. `--json` includes the structured constraints and digests. The project defaults to the current directory. Binding eligibility is not a full policy evaluation: it does not decide whether a particular call is allowed. Inspection does not change logical database state, though SQLite may update existing WAL coordination sidecars.

#### Discovering patterns from history

```bash
caudra permissions discover
caudra permissions discover --project /work/app --limit 10 \
  --since 2026-09-14T00:00:00Z --json
caudra permissions --database "$HOME/.local/state/caudra/caudra.db" \
  discover --project /work/app --limit 5
```

`discover` reads a bounded sample of local stored tool calls and proposes command patterns for review. It never executes history, installs rules, or changes authorization. There is no apply mode. In the TUI, use [Discover's Create permission action](/docs/permissions/#suggested-patterns) to open a draft for current-binding validation and explicit review and Save. A matching live [approval prompt](/docs/permissions/#argument-pattern-inspector) can also grant a scope.

| Flag | Effect |
|---|---|
| `--project <ABSOLUTE_PATH>` | Match sessions whose current stored project cwd equals this path. Defaults to the current directory |
| `--limit <COUNT>` | Maximum proposals, default 10 and clamped to 1 through 64 |
| `--since <RFC3339>` | Include history records created at or after this timestamp, based on their UUIDv7 IDs |
| `--json` | Emit pattern definitions, retained literal values, evidence, per-session counts, analysis diagnostics, assumptions, exclusions, and limits |
| `--database <ABSOLUTE_CAUDRA_DB>` | Read an explicitly selected database instead of the active data namespace |

The project path must be bounded absolute UTF-8 without parent components or control characters. Historical paths are interpreted lexically, without resolving them through today's filesystem. A session's current stored cwd only approximates its historical project. Timestamps describe history creation, not execution time. Invalid, missing, or future dates are excluded.

Reports label all history-derived proposals as imported, with unknown outcomes and unverified historical execution context. Analysis assumes standard Bash startup, no aliases, functions, traps, or command-not-found hook, standard builtins and directory variables, empty `CDPATH`, disabled `lastpipe`, and a logical `PWD` matching the initial cwd. `context_verified` means analysis succeeded under those declared assumptions. It does not prove the old command ran in that environment.

Proposals keep the executable, fixed arguments, argument count, and workdir bound. Variable slots start with observed literal values and their observed joint combinations, without wildcards. An unknown-role argument after a fixed flag can select a program operation. Its position does not prove it is data. See the [argument pattern inspector](/docs/permissions/#argument-pattern-inspector) before widening a slot.

The scan samples recent sessions first, with limits of 256 sessions, 10,000 history rows, 16 MiB of history, 4,096 calls, and 4 MiB of command analysis. Each parent session has a shared cap of 128 rows across main and subagent history. Reaching that cap skips the parent's remaining rows and advances to the next session. Duplicates, invalid records, and skipped rows count toward the cap. A row is limited to 256 KiB and a command to 8 KiB.

The per-parent cap prevents one large session from consuming the entire row allowance. Global byte, call, and time budgets can still end the scan earlier. Reports include visited parent-session row and byte counts, per-session cutoff flags, and the number of parents cut short. This is a bounded prefix sample, not representative coverage or a count of all omitted rows.

The two-second budget reserves half for sampling, one quarter for admitting observations, and the final quarter for suggestions and evidence. Checks run between bounded operations, so one in-flight operation can finish after its deadline. Phase cutoffs retain partial results, while cancellation discards all proposals. `--limit` changes the proposal cap, not these scan limits. Check the reported phase limits, timeout, storage availability, and exclusions before drawing conclusions.

Imported proposals require at least two observations across two independent parent sessions. Recognizer admission is first-come and capacity-bounded, so input order can change retained evidence and proposals. Capacity exclusions are reported.

Only structurally stored native shell calls and shell calls inside native batches are eligible. A call that permissions refused before it ran is skipped, including a refused command inside a batch, and reports count it as the `refused_call` exclusion. History saved by earlier versions does not record refusals, so its refused calls still count. Tool names alone do not authenticate historical identity. Text, tool outputs, MCP calls, unsupported expressions, sensitive-looking values, and interpreted payloads are excluded. Archives and deleted history are not scanned. Repeated history IDs count once, conflicting copies are excluded, and subagents do not count as independent parent sessions. Support counts describe sampled records, not authoritative execution or success statistics.

Analysis reports aggregate omitted-command reasons and source/effect obligations, plus counts of calls with incomplete source or context. These totals precede history quarantine and recognizer admission, so observed-command counts are not retained proposal support. A matching pattern does not establish full-call authorization. Source/operator obligations and unassessed program effects can remain outside that match. Counts and matches cannot establish a safe-approval percentage.

Read-only SQLite access can update existing WAL coordination sidecars without changing logical database state. Caudra retains these sidecars after its last writer closes and truncates the WAL after a successful close checkpoint. An older offline database without sidecars is inspected only while Caudra holds exclusive storage access. Incomplete sidecars or conflicting access make the scan unavailable rather than ignoring WAL data.

Retained literals can still contain private information, so inspect JSON before sharing it. The TUI's [background discovery and Suggested list](/docs/permissions/#suggested-patterns) use imported proposals too and never grant them automatically.

#### Repairing review descriptions

```bash
caudra permissions repair-review
caudra permissions repair-review --json
caudra permissions repair-review --retry-unavailable --json
caudra permissions repair-review --apply
```

The default is a read-only dry run. This explicit, one-off repair reads old review metadata across all persistent rules and stored conversation rules. It scans bounded local session history for tool inputs and resource candidates, then verifies them against existing constraints before storing sanitized descriptions. It never executes recovered commands, resolves historical paths through the current filesystem, or changes authorization. IDs, lifetimes, effects, revocations, and project bindings remain unchanged. Already typed reviews are skipped by default.

`--retry-unavailable` also retries typed unavailable reviews and incomplete recovered reviews. Approved reviews remain untouched. Existing verified labels are retained when the new scan still cannot recover those fields. Review the retry dry run, then retain `--retry-unavailable` and the same `--database` selection when adding `--apply`.

Output reports the database path, retried, repaired, recovered, and unavailable reviews, missing scope labels and inputs, scan limits, truncation, and invalid history rows. JSON includes the path in `database`. A recovered review can still have unavailable fields. Check those counts before applying. History limits, redaction, and missing history can prevent full recovery. The command does not invert hashes or invent missing values.

Before applying, stop every Caudra session and close all storage readers using this database, including old Caudra versions and sessions in other projects. Run `caudra storage path` with the production binary to locate its database, and check the repair report's database path. Apply requires exclusive administrative access and rechecks the stored metadata before committing the replacements atomically.

When there are reviews to repair, apply automatically creates an owner-only, checked SQLite backup in the `backups/` directory beside the database, named `caudra.db.permission-review-<ID>.bak`. Human output prints its exact path after `SQLite backup:`. JSON output reports it in `backup`. A no-op apply creates no backup. Keep the backup private because it contains the full database, including the old metadata, session history, messages, and decision records.

After a successful apply, restart Caudra with the updated version and inspect `/permissions` or `caudra permissions inventory` against the same database. A failed access check requires closing the remaining readers and rerunning the dry run before applying again. No permission re-approval is needed for a metadata-only repair.

#### Rebinding stored rules

`rebind` defaults to a read-only preview and selects nothing automatically. Use a normalized historical absolute `--old-root` and an existing canonical destination directory for `--new-root`. The old root's current symlink is irrelevant. Repeat `--select` with full rule IDs, including affected global rules and restrictive rules you intend to transfer.

The optional candidate file is bounded to 1 MiB and uses this shape:

```json
{"paths":["/work/old","/work/old/src"],"values":["git status --short"]}
```

`paths` supplies historical absolute filesystem or workdir spellings. `values` supplies exact non-path resource text, such as a reviewed command. Candidates must match the stored hashes. They are never executed or persisted as recovered display metadata. Root paths alone cannot identify arbitrary descendant hashes. There is no automatic history recovery, hash inversion, or rewriting of paths inside command text. Exact-input and selected-input constraints require fresh grants.

Preview rows are classified as verifiable, needs candidate, unaffected, unsupported, or restrictive-policy blocker. Review the old and new authority, reasons, `partial_policy_transfer`, and `can_apply`. Unresolved or unselected affected deny/ask rules block related allows. A selected restrictive rule is copied while its original remains active at the source. Only replaced allow originals are retired. A subset transfer is not equivalent to moving the whole policy.

To apply, close every session and storage reader using this database, including sessions in other projects. Repeat the reviewed command with the same roots, candidates, and selections, adding:

```bash
--apply --confirm PREVIEW_FINGERPRINT
```

Use the top-level `confirmation` value from that selected preview, not the inventory fingerprint. Apply rechecks the preview fingerprint, destination identity, resource aliases, and database access guards. It inserts replacements and retires selected allow originals atomically, retaining source-record provenance. Changed inventory or destination identity requires a fresh preview. Rules remain path-bound after commit, not inode-bound.

This is fresh destination authorization. It never transfers project-config trust or YOLO, and it never automatically rebinds stored grants through symlinks. See [Permissions](/docs/permissions/) for runtime matching and prompt behavior.

Unlike CLI `rebind`, the TUI manager's Copy action leaves all source rules active. Revoking a copied source is a separate reviewed action. The CLI's selected-allow retirement behavior is unchanged.

### `caudra auth`

```bash
caudra auth login [provider] [--name NAME] [--method oauth|api-key|import] [--hostname HOST]
caudra auth login --decision [typesafe|openai|google|custom|<name>]
caudra auth login --embedding [openai|gemini|mistral|voyage|jina|ollama|custom|<name>]
caudra auth logout <provider> [NAME] [--all]
caudra auth logout --decision <name>
caudra auth logout --embedding <name>
caudra auth status [--refresh]
caudra auth use <provider> <NAME|auto>
caudra auth rename <provider> <FROM> <TO>
```

`login` stores credentials under the state directory and can write plan or base URL choices into `providers.toml` (see [Configuration](/docs/configuration/#directory-layout) for the platform path). The picker asks for subscription OAuth or an API key when you choose Anthropic, OpenAI, or xAI. Named Anthropic, OpenAI, and xAI logins default to OAuth. Pass `--method api-key` to store a key instead. Key prompts hide what you type.

`login` [adds an account](/docs/accounts/#add-an-account) or refreshes the account it signs in as again. `--name` chooses its name. `status` shows each provider's selection and each account's kind and quota. Add `--refresh` to ask each subscription for its quota first.

`use` pins an account or turns Auto on. `rename` changes its name. `logout` signs out of one account, or of all of a provider's accounts with `--all`. You can omit the name when the provider has only one signed-in account.

Anthropic OAuth is experimental. The command explains the Anthropic terms limitation before opening the browser. OpenAI uses a device authorization flow. xAI uses the browser or a device code, as the Grok CLI does. Other providers prompt for an API key and a plan when more than one plan exists. The interactive picker can also create custom providers.

`login --decision` sets up a [decision endpoint](/docs/providers/#decision-endpoints) instead of a chat provider. `typesafe`, `openai`, and `google` are the presets, `custom` asks for a name, protocol, base URL, and model, and a configured name replaces that endpoint's key. Without a name, it shows the decision menu, which the plain `login` menu also lists. Before it saves plain HTTP to a non-loopback host, it asks for confirmation and sets `allow_http = true`. It reads the key without showing it, saves it under the state directory, writes the `[decisions.<name>]` table, and makes a new endpoint active. A key typed as a `{env:NAME}` or `{file:PATH}` reference goes into the table as `api_key` instead. An empty key keeps the saved one, or falls back to the table's `api_key` and then to the preset's variable, such as `OPENAI_API_KEY`. `logout --decision <name>` deletes the key and the table, and turns decisions off when that endpoint was active.

`login --embedding` sets up an [embedding endpoint](/docs/providers/#embedding-endpoints) the same way. `openai`, `gemini`, `mistral`, `voyage`, `jina`, and `ollama` are the presets, and `custom` asks for a name, base URL, model, and optional vector width. It writes the `[embeddings.<name>]` table and makes a new endpoint active when no other one is. A typed reference goes into the table as `api_key`, as for decisions. `logout --embedding <name>` deletes the key and the table.

`copilot` and `copilot-enterprise` sign in with GitHub through a device code. Pass `--method import` to copy a token from the gh CLI, the Copilot editor plugin, or the system keyring instead. `copilot-enterprise` also needs the GitHub Enterprise host. Pass it with `--hostname company.ghe.com`, or answer the prompt. A name without a dot, such as `company`, means `company.ghe.com`. Without a terminal and without `--hostname`, the command stops with an error. The two providers keep separate credentials, so logging out of one leaves the other signed in. See [Copilot Enterprise](/docs/providers/#copilot-enterprise).

The TUI `/login` command offers the same method choice for Anthropic, OpenAI, and xAI, and starts the GitHub sign-in directly for both Copilot providers. For a provider that has accounts, it asks first whether to add one or sign in again as one of them. `status` distinguishes saved OAuth, saved API keys, saved Copilot tokens with their enterprise host, environment keys, configured endpoints, and signed-out accounts. A **Decision endpoints** block lists each decision endpoint with its key source and marks the active one with `●`, and an **Embedding endpoints** block does the same for embedding endpoints.

### `caudra models`

```bash
caudra models
caudra models --jobs
caudra models --jobs --model anthropic/claude-sonnet-4-6
caudra models refresh
```

The plain command streams every model Caudra currently knows about from built-ins, discovery, and catalogs. Each line starts with its model spec and may end with a Small, Fast, or Best supply marker. Warnings from discovery go to stderr.

`--jobs` prints a table with **Job**, **Binding**, and **Resolved** columns for Chat, Plan, Subagent, Compact, Title, Goal, Extract, Memory, Autopilot, Fast, and Best. The optional global `--model` sets the anchor used to resolve the table and may appear before or after `models`. Without it, the normal saved, configured, or detected model becomes the anchor. It resolves from configuration and locally available model metadata, avoiding the all-provider discovery pass used by the plain command. See [Providers](/docs/providers/#model-jobs) for bindings, defaults, and marker meanings.

`refresh` checks for a newer [model list](/docs/providers/#model-list) now, even when automatic refresh is off.

#### `caudra models speed`

```bash
caudra models speed [--json]
caudra models speed reset <ENDPOINT_ID>
caudra models speed reset --all
```

Each row shows one endpoint. Prefill and decode rates are in tokens per second at its reference context (the median recent prompt size for a measured endpoint). TTFT estimates time to the first token for an uncached prompt of that size, after the typical hidden reasoning. The range in parentheses after a value, such as `0.20s (0.11–0.38)`, is its 80% confidence interval, which narrows as responses arrive. Spread gives the 10th and 90th percentiles of actual total time as multiples of the prediction made before each recent response that did not reason first. It is no promise about the next one. `--json` adds `reasoning_spread` for responses that did.

A failed or cancelled response counts only toward the overhead. A response that was sent again does not change the rates. One sent while other requests to the same endpoint were open teaches the estimate how long a request waits behind them.

`prior` means the estimate comes from comparable endpoints. `buffered` means recent responses arrived in batches instead of streaming. To delete measurements, pass the ID from the table or use `--all`.

A model marked `(decision)` is a [decision endpoint](/docs/providers/#decision-endpoints). Its replies arrive whole, so its decode rate shows `-` and its TTFT is the time to the whole reply. `--json` names each row's `kind` and whether it `decodes`.

### `caudra mcp`

```bash
caudra mcp auth <server>     # OAuth for an HTTP MCP server
caudra mcp logout <server>   # drop stored tokens
```

Server names come from your [MCP config](/docs/mcp/). On a machine without a browser, `auth` prints a URL you open elsewhere and paste back.

### `caudra update` / `caudra rollback`

```bash
caudra update
caudra update --channel stable
caudra update --channel preview
caudra update --show-script
caudra rollback
```

`update` checks GitHub directly, bypassing the background cache and its opt-out. It reads `ui.update_channel` from your global config unless `--channel` overrides it. Missing or broken config falls back to `auto`, so configuration errors do not prevent recovery. Project settings are not loaded by this command. The UI notice includes an explicit channel when offering an update. Both checks send `GITHUB_TOKEN`, or `GH_TOKEN` when that is unset or empty, to the GitHub API, the same as the installer, so a network that shares one public IP is not held to GitHub's unauthenticated rate limit.

`auto` follows stable releases from a stable build and both previews and stable releases from a preview build. After installing a final release, `auto` follows stable releases. Choose `preview` explicitly to keep receiving previews of future versions. `stable` never selects a prerelease. Ordinary updates never downgrade.

`update` names the release and installs it without asking. A progress bar shows the download size, speed, and time left. Caudra checks the archive against the release SHA-256 manifest before saving the previous binary and its license bundle for `caudra rollback`. Rollback does not undo changes to session data or configuration. If you installed Caudra with Nix, Homebrew, or Cargo, use that package manager to update or roll back.

On Windows, Caudra replaces the running `caudra.exe` in place. You need write access to the installation directory and its license bundle. `caudra update --rollback` also restores the previous version. In the terminal UI, `/update` restarts Caudra on the same tabs unless you started it with `--ephemeral`.

On Unix, the installer receives the exact selected tag and checks the archive again before extraction. It downloads the archive itself if the first download fails. When the installation directory is not writable, the installer runs through `sudo`, which may ask for your password.

`--show-script` prints the checksum-verified installer and asks before updating. `-y` answers yes. On Windows, Caudra shows the PowerShell installer for reference and installs the release without running it.

Patch releases, such as 0.2.1 after 0.2.0, never upgrade session data or configuration. You can update and roll back freely between patches of one minor version, and different patches of it can run at the same time. A minor release, such as 0.3.0, may upgrade them. Its release notes then say so, name the backup it saves, and name the versions that can no longer read the upgraded data. Previews upgrade data whenever they need to, so returning from a preview to a stable release means restoring that backup.

On Unix, set `CAUDRA_INSTALL_DIR` to override the destination. On Windows, unset it or point it at the directory that contains the running binary. Release checksums detect corruption relative to the published manifest. They do not protect against a compromised release publisher.

### `caudra acp`

```bash
caudra acp
caudra acp -m anthropic/claude-sonnet-4-6
caudra acp --yolo
caudra acp --login
caudra --ephemeral acp
```

Starts an [ACP](/docs/acp/) server on stdio for editors like Zed. Subcommand flags are only `-m` / `--model`, `--yolo`, `--auto`, and `--login`. `--login` signs in as `caudra auth login` does and exits instead of serving, which is how editors run [terminal sign-in](/docs/acp/#authentication). `--ephemeral` must come before the subcommand. `-m`, `--account`, `--no-plugins`, `--no-rtk`, `--allowed-tools`, and `--disallowed-tools` work on either side.

### `caudra mobile setup`

Configure this computer for the experimental [mobile app](/docs/mobile/#pair-a-server). It can install a login service, restart the server, and print a pairing code. Choose Connect for HTTPS or pass `--lan IP` to listen on a trusted network address. `--yes` accepts all changes, including the restart and login service.

Setup waits for Connect to come online with a valid certificate. A phone cannot use a loopback address. After pairing, use Settings to send a test notification. Once the push service accepts it, your phone should show it shortly.

### `caudra serve`

```bash
caudra serve
caudra serve --port 0
caudra serve --bind ::1
caudra serve --bind 0.0.0.0
caudra serve --replace
caudra serve --no-open
caudra serve restart
caudra serve install
caudra serve uninstall
caudra serve pair
caudra serve pair --node
caudra serve nodes list
caudra serve nodes grant <id> <scope>...
caudra serve nodes grant <id> --none
caudra serve nodes remove <id>
caudra serve nodes revoke <id>
```

Starts your [web server](/docs/serve/) on loopback and prints `Caudra server ready`, then a sign-in link. It serves the [web UI](/docs/serve/#web-ui). On a desktop, it opens the link in your browser, and `--no-open` keeps the browser closed. In a terminal on Linux and macOS, the [keys](/docs/serve/#start-the-server) `o`, `p`, `r`, and `q` open a fresh link, sign in another device, restart, and stop. While a server runs, another `caudra serve` prints a fresh sign-in link for that server and its process ID, opens it on a desktop, then exits with code 0, or 2 when the two versions differ. `--replace` stops the running server and starts in its place. `caudra serve restart` has the running server [restart](/docs/serve/#restarting) itself from its binary, which may be a newer build, then prints the new server's process ID and version. `--port` defaults to `22837`, or `22838` in debug builds, and `0` picks any free port. `--bind` takes another IP address, such as `::1`, one address of this machine, or `0.0.0.0` or `::` for every address, so that [other devices](/docs/serve/#another-device) reach the server. On an address beyond loopback, it also prints a sign-in link for another device at each address that device reaches. `caudra serve pair` prints a sign-in link for another device, and in a terminal waits until a device signs in with it. `caudra serve pair --node` prints a command that pairs another Caudra process with the server, `caudra serve nodes list` lists the paired processes with the scopes the server grants each, `caudra serve nodes grant` replaces a node's [scopes](/docs/serve/#node-scopes) with the ones named, or takes them all away with `--none`, `caudra serve nodes remove` closes a process's links and forgets it until a new invitation pairs it again, and `caudra serve nodes revoke` closes a process's links and refuses it from then on, as [Linked processes](/docs/serve/#linked-processes-experimental) describes.

Pairing does not grant `mail:control`, the scope that lets the server change the subscriptions and groups of a node's sessions from the [Messaging page](/docs/messaging/#change-memberships). `grant` replaces the node's scopes, so name the ones it keeps along with it:

```bash
caudra serve nodes grant <id> sessions workbench terminal browser mail mail:wake memory mail:control
```

`caudra serve install` asks before replacing the running server with a [login service](/docs/serve/#start-at-login). Pass `--yes` for unattended installation. Put `--bind IP` or `--port PORT` after `install` to set the service address. The installer copies `PATH` and, when set, `CAUDRA_NAMESPACE`, `XDG_STATE_HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, and `XDG_CACHE_HOME`. The service does not read shell startup files. Keep API keys in [Caudra secrets](/docs/secrets/) or use `caudra auth login`. `caudra serve uninstall` stops and removes the service, and on Linux and macOS asks whether to keep the server's [terminals](/docs/serve/#terminals) running.

The login service runs with `--no-startup-link`, so it does not mint a sign-in link at startup. Run `caudra serve` for a sign-in link on this machine, or `caudra serve pair` for another device.

### `caudra open`

```bash
caudra open src/lib.rs
caudra open src/lib.rs:42 README.md:10:3
```

In a terminal of the [web UI](/docs/serve/#terminals), opens each file as a tab of the page, at the line and column after it when given. Paths are relative to the working directory. It exits with code 1 when a file does not exist or is not a file, and outside a terminal of the web UI. See [Open files from a terminal](/docs/serve/#open-files-from-a-terminal).

### `caudra link`

```bash
caudra link '<url>' --label box [--no-manage] [--pair-only]
caudra link
caudra link list
caudra link status [<hub>]
caudra link manage <hub>
caudra link manage --none
caudra link limits [--root <dir>]... [--allow-new-sessions <bool>] [--max-permission-mode <mode>] [--service <service>]... [--reset]
caudra link remove <hub>
caudra link reset-key [--yes]
caudra link whoami [--json]
```

Pair this machine with a hub using the invitation `<url>` that `caudra serve pair --node` prints on that hub, then serve the paired hubs as [`caudra node`](#caudra-node) does. `--pair-only` exits once paired. `--label` names the hub. Otherwise, its name is its host and port. An invitation that expired or that another node used fails with code 1, unless this machine is already paired with that hub and needs none. The hub [manages](/docs/serve/#manage-a-node) this machine when no other hub does, unless you add `--no-manage`. A managing hub can add MCP servers whose commands run on this machine as your user. `caudra link list`, or `caudra link` alone, prints each paired hub's id, label, URL, and whether it manages this machine. `caudra link status` prints each hub's label, whether it is `paired`, `pending`, `expired`, `revoked`, or `removed`, with the time, and whether it manages this machine. `caudra link manage <hub>` hands management to the hub named by id or label, and `caudra link manage --none` stops every hub from managing this machine. `caudra link limits` prints or changes this machine's own [link limits](/docs/serve/#link-limits) while no hub manages it. `caudra link remove` forgets a hub by id or label, so that `caudra node` closes its link and stops reconnecting to it. `caudra link reset-key` makes a new link key for this machine and forgets every paired hub. To link to one again, pair with a new invitation from it. Those hubs still trust the old key, so if it may be compromised, revoke this machine on each one. It asks first unless you add `--yes`, and fails with code 1 while a Caudra process uses the key. `caudra link whoami` prints the node id a hub lists this machine under, or `{"node_id": "…"}` with `--json`, and fails with code 1 when this machine has no link key yet. See [Run a node](/docs/serve/#run-a-node).

### `caudra node`

```bash
caudra node
caudra node --root ~/projects --root ~/notes
caudra node --hub box
caudra node --name build-box
caudra node --invitation-file /run/invitation --name build-box --root ~/projects
caudra node restart
caudra node install [--root <dir>]... [--hub <hub>]... [--name <name>] [--yes]
caudra node uninstall
```

Serves this machine's sessions, projects, files, terminals, and browser to the hubs it paired with, inside its [link limits](/docs/serve/#link-limits), and prints `Caudra node ready`. In a terminal on Linux and macOS, the [keys](/docs/serve/#run-a-node) `r`, `p`, `o`, `s`, and `q` restart the node, pause or resume its links, open its page on its hub, print link status, and stop it. On Linux and macOS, `caudra node restart` has the running node of this state directory [restart](/docs/serve/#restart-a-node) itself from its binary, which may be a newer build, then prints its process ID and version. It exits with code 1 when no node runs or the node refuses. Each `--root` replaces the roots of the machine's own link limits for this process, which default to the current directory. Each `--hub` names a paired hub to link to, by id or label, and replaces `[link] hubs`. Without `--hub` or `[link] hubs`, it links to every paired hub that has not revoked it. `--name` gives the name a hub lists this machine under, from its first link until someone renames the node on the hub. It defaults to the host name. A name has 1 to 64 characters, not all spaces, and no control characters, and any other name fails with code 2. `--invitation-file` names a file that holds a pairing URL. The node pairs with that hub first, unless it already paired with it, and exits with code 1 when pairing fails. It also runs without a terminal. It dials each hub again after a lost link and runs until you stop it, or until every hub it paired with has revoked it or was removed. It exits with code 1, before anything dials, when no hub is left to link to, a `--hub` names no paired hub, or the link storage is not private. See [Run a node](/docs/serve/#run-a-node).

`caudra node install` asks before replacing the running node with a [login service](/docs/serve/#start-a-node-at-login) that runs `caudra node` in the current directory. Pass `--yes` for unattended installation. Put `--root`, `--hub`, or `--name` after `install` to keep them in the service. The installer copies `PATH` and the same variables as [`caudra serve install`](#caudra-serve). `caudra node uninstall` stops and removes the service, and on Linux and macOS asks whether to keep the node's terminals running.

### `caudra project`

```bash
caudra project [show]
caudra project list
caudra project bind <project> [--marker [--force]]
caudra project unbind
caudra project rename [<name>] [--description <text>]
caudra project merge <from> <into> [--yes]
```

Works on the [project](/docs/projects/) of the working directory, or of `--path <dir>`. `--json` prints JSON. `caudra project`, or `show`, prints the folder's project, how it was bound, and whether that is confirmed, or the projects Caudra suggests. `list` prints every project with its local folders, then the folders that wait for a project. `bind` binds the folder to a project named by id or by a name only one project has, and that binding is confirmed. `--marker` also writes [`.caudra/project.toml`](/docs/projects/#the-project-marker), and `--force` replaces a marker that names another project. `unbind` refuses every project for the folder until the next `bind`. `rename` changes the name or description of the folder's project. `merge` folds `<from>` into `<into>`, and the old id keeps working as another name for `<into>`. It asks first unless you add `--yes`.

### `caudra memory`

```bash
caudra memory collections
```

Lists the shared memory collections this machine syncs. [Sync through a hub](/docs/memory/#sync-through-a-hub-experimental) is experimental. On a hub, it prints each collection it shares with the nodes that sync it. On a node, it prints each collection it mirrors with its hub, then each collection its hub refused to create, with the reason.

### `caudra index`

```bash
caudra index path/to/file.rs
```

Runs the native `file_index` tool and prints its compact file skeleton or directory listing. It honors `plugins.index.enabled` and `plugins.index.max_file_size_mb`. `--no-plugins` skips only Lua, so these settings still apply from `caudra.toml`.

### `caudra prompt`

```bash
caudra prompt                  # rendered system prompt (default: system variant)
caudra prompt research
caudra prompt general
caudra prompt --plan           # system prompt + plan-mode reminder (system only)
caudra prompt --tools          # tool definitions as JSON
caudra prompt --tools --names  # tool names only, one per line
```

Inspect the prompt and tools the agent sees. The `research` and `general` variants include the selected system prompt profile and their final host mode contract. `--plan` previews an active main-agent plan target without creating a document or changing session mode. It is rejected on non-system variants.

`--tools` applies the selected profile, model, audience, and tool flags. It connects MCP servers and prints the request schemas. MCP tools and the [tools reached from `code`](/docs/code/#tools-reached-from-code) appear only through the [`code`](/docs/code/) tool, which is always declared. `--names` lists the declared schemas.

### `caudra tools`

```bash
caudra tools                                  # every tool, on or off, with the reason
caudra tools --enabled-only                   # only the tools the model can reach
caudra tools --names                          # names, one per line
caudra tools --json                           # full records
caudra tools --schemas                        # definitions as the provider receives them
caudra tools --disallowed-tools shell         # preview a change before you run it
caudra --system-prompt-profile researcher tools --schemas
```

Resolves config the way a real run does, so the output reflects `agent.disabled_tools`, the plugin table, `--allowed-tools`, `--disallowed-tools`, the selected [system prompt profile](/docs/system-prompts/#choose-tool-availability), and the model you select with `-m`. Built-in tools come first, then MCP tools grouped by server, by their `server.tool` names. MCP servers connect on every run, so a slow or failed server shows its status instead of its tools.

An MCP tool that is on has the note `via code`, because the model calls it from the [`code` tool](/docs/mcp/#code-mode). `image_generate` and `execution_environment` are on with the note ``reached through a `code` module``, because the model calls them as [`code` modules](/docs/code/#tools-reached-from-code) and their schemas are never in the request.

A tool that is off carries the rule that turned it off: `--disallowed-tools`, `disabled by config`, `not in --allowed-tools`, `model has no vision support`, `model uses the other editing tool`, or `no ChatGPT subscription`. A `deny` or `allow` default from [Permissions](/docs/permissions/) appears next to the tool it applies to. See [Disabling tools](/docs/tools/#disabling-tools).

`caudra tools` uses Build mode with no session, so `plan` is off with the reason `requires a session plan`. Use `caudra prompt --plan --tools` for a Plan preview. Inside a session, `/tools` provides a [mode-aware inventory](/docs/context/#inspect-the-active-window): selected mode while idle, committed mode during an active turn, and the task's own snapshot in a task view. Schemas omit unavailable tools even when a profile requests them.

### `caudra skills`

```bash
caudra skills                 # every skill with its scope and file
caudra skills git-release     # one skill's body, exactly as the model receives it
caudra skills --names         # names, one per line
caudra skills --json          # full records
caudra skills --dirs          # candidate directories: selected, superseded, or missing
```

Applies the same directory precedence a real run does, including the builtin skills that `plugins.skill` and the experimental features leave on. A `caudra-docs` address loads one page, one section or one search, as the model would. Quote it, because `#`, `?` and spaces mean something to your shell:

```bash
caudra skills 'caudra-docs/permissions#plan-mode'
caudra skills 'caudra-docs?shell timeout'
```

`--dirs` answers why a skill is missing: a directory reads `superseded` when a higher-priority one exists, and `missing` when nothing is there. See [Skills](/docs/skills/#where-skills-live).

### `caudra config`

```bash
caudra config files                           # every config file, where it lives, and whether it is there
caudra config example                         # every caudra.toml setting, commented out
caudra config example mcp                     # every mcp.toml key, commented out
caudra config example > caudra.example.toml   # keep a copy to read or diff
caudra config migrate                         # upgrade the global config files to this release's format
caudra config migrate --project --dry-run     # show what upgrading the project files too would change
```

`files` lists every file Caudra reads settings from. For each one it shows what the file holds, the experimental switch it needs, each global and project path with whether the file is there, its docs page, and its `example` command. It follows `CAUDRA_NAMESPACE` and debug builds, and it creates nothing.

`example` prints every setting of one TOML file with its type, default, allowed range, environment variable, and description. FILE names one of the TOML files that `caudra config files` lists, with or without `.toml`, and defaults to `caudra`. Everything is commented out apart from `version` and the table headers a file needs, so the whole output is a valid file that changes nothing. To use a setting, copy its line into your file under the same table and remove the `#`. For a record such as `[mcp.NAME]`, copy the header too and put your own name in it.

`migrate` upgrades each global config file that is behind this release's format, after it saves a backup, and `--project` adds the files in the current directory's `.caudra/`. It prints each change and where the backup is. While another Caudra process is running it writes nothing, lists the open sessions, and exits with an error. `--dry-run` prints each change with a diff, writes nothing, and works while sessions are open. Caudra upgrades global files at startup on its own, so `migrate` is for project files and for upgrading global files without starting a session. See [Config file versions](/docs/configuration/#config-file-versions).

None of these commands needs your settings, so they work even when `caudra.toml` has an error. [Reference configs](/docs/reference-configs/) shows what `example` prints for every TOML file, with a download for each. See [Config files](/docs/configuration/#config-files).

### `caudra logs`

```bash
caudra logs                      # the last 200 records at info and above
caudra logs -f                   # keep printing as records arrive
caudra logs -n 50 -l warn        # the last 50 warnings and errors
caudra logs --json | jq 'select(.fields.event == "retry")'
```

Prints the same structured log the `/logs` modal shows, formatted for a terminal and coloured by level when stdout is a TTY. `--json` writes the stored line back unchanged, one object per line, which is the form to pipe into `jq`. Reading the log never writes to it. See [Logging](/docs/logging/).

### `caudra storage`

```bash
caudra storage path                       # session database path
caudra storage stats [--json]             # rows, bytes, artifacts, pending cleanup
caudra storage check                      # database and media store integrity
caudra storage sessions [--directory DIR] # list sessions with activity, size, state
caudra storage snapshots [--json] [--records]  # change record stores, largest first
caudra storage trim   [POLICY | ID...] [--dry-run]
caudra storage forget [POLICY | ID...] [--dry-run] [--prune]
caudra storage prune  [--dry-run]
caudra storage pin <ID>...
caudra storage unpin <ID>...
caudra storage checkpoint [--truncate]
caudra storage vacuum [--pages N]
caudra storage usage  [--group-by GROUP] [--since DURATION] [--json]
caudra storage usage  --prune-older-than DURATION
```

`sessions --json` gives each session its `model` and its `first_prompt` and `last_prompt`: the first and last prompt you typed, trimmed and cut to 280 characters, without images, file mentions, or Caudra's reminders. Each is `null` when the session has none.

Application state, peer-message history, and decision logs share `caudra.db`.

`snapshots` lists the [file change record](/docs/sessions/#file-revert) stores largest first, one row per workspace directory with its size, object count, records, holding sessions, open records, and pending reverts. A store whose directory is gone, or that no session works in any more, shows its key instead, and `--json` always gives both. `--records` also lists each holding session with its record count. A store that no existing session holds is reported as orphaned rather than skipped.

`trim` demotes sessions to the transcript tier and `forget` deletes them. Both take a keep policy in `restic forget` terms and fall back to the configured `storage.retention` policy when no `--keep-*` flag is given. Both release the local change records of the sessions they trim or delete, and records that no other session holds are deleted. `prune` reclaims space that no session references. It releases the change records of deleted sessions older than seven days, trims each change store to its size budget, removes stores left empty and unused for seven days once no session's file revert reads them, and deletes the `session-snapshots/` and `workspace-snapshots/` directories of earlier versions. Its `--json` output reports the bytes it reclaimed from the change stores as `record_bytes_reclaimed`. In the `--json` output of `trim` and `forget`, `snapshot_garbage_bytes` reports the bytes that a prune would then reclaim from the change stores. See [Sessions](/docs/sessions/#retention) for the policy rules and what each tier keeps.

Images and PDFs live once in the media store, outside the session rows. The sizes that `sessions`, `trim`, and `forget` show leave them out, and `stats` counts them as `media_files` and `media_bytes`. `prune` removes a media file that no session, archive, or database backup refers to once the file is seven days old. It also deletes the `<backup>.media` reference cache of a backup you deleted. Caudra never deletes a [backup](/docs/configuration/#backups), so media that only backups refer to stays, and `prune` reports it as `backup_only_media_files` and `backup_only_media_bytes`.

`check` runs the SQLite quick check, then reads back every image and PDF the sessions refer to. It fails when a file is missing from the media store or no longer matches its SHA-256, and names up to three files of each kind.

Both also take session IDs instead of a policy. `caudra storage trim <ID>` releases one session's local change records by hand while its conversation stays resumable. Records that another session, such as a fork, still holds stay in the store. IDs and `--keep-*` rules cannot be combined, pinned sessions are still refused, and a session open in another process is skipped rather than raced.

| Flag | Description |
|------|-------------|
| `--keep-last <N>` | Keep the N most recently active sessions |
| `--keep-hourly`, `--keep-daily`, `--keep-weekly`, `--keep-monthly`, `--keep-yearly <N>` | For the last N periods that contain sessions, keep the newest session of each |
| `--keep-within <DURATION>` | Keep every session active within the duration, for example `90d` or `2y5m7d3h` |
| `--keep-within-hourly` ... `--keep-within-yearly <DURATION>` | Keep one session per period within the duration |
| `--group-by <directory\|none>` | Evaluate the policy per working directory (default) or across every session |
| `--directory <DIR>` | Only sessions for one working directory |
| `--dry-run` | Print the plan and change nothing |
| `--json` | Emit the plan and outcomes as JSON |
| `--prune` | `forget` only: run `prune` when at least one session was forgotten |
| `--unsafe-allow-remove-all` | Allow an empty policy, which keeps nothing. Requires `--directory` |

A session is kept when any rule matches. Pinned sessions, sessions open in any Caudra process, and sessions with a pending revert are never trimmed or forgotten by policy. `forget <ID>` refuses pinned sessions. Trimming or forgetting a local session with a pending file revert by ID ends that revert, and the files stay as reverted.

`usage` reports spend from a ledger that outlives the sessions that produced it, so trimming and forgetting leave the numbers intact. Group by `model` (default), `provider`, `project`, `purpose`, `day`, `month`, or `total`, narrow with `--since 30d`, and trim the ledger itself with `--prune-older-than`, which takes no other flag. [Token Economy](/docs/token-economy/#lifetime-spend) explains what the columns mean.

The `Hit` column is the share of prompt tokens each group read from cache, and `--json` carries it as `cache_hit_rate`. [Cache hit rate](/docs/token-economy/#cache-hit-rate) defines it.

### `caudra usage`

```bash
caudra usage merge anthropic:default anthropic:work --dry-run
caudra usage merge decisions:decision decisions:judge --model 'qwen*'
caudra usage merge anthropic anthropic:work --before 2026-06-01
caudra usage merge FROM INTO [--model GLOB] [--before TIME] [--dry-run] [--yes] [--json]
caudra usage undo BACKUP [--yes] [--force]
```

`merge` moves the usage recorded under one name into another, such as the history a rename left under the old name of a provider, provider account, or model endpoint. Write a provider as `anthropic`, a provider account as `anthropic:work`, and an endpoint as `decisions:NAME`, `embeddings:NAME`, or `images:NAME`. Both names must be of the same kind, and both accounts must belong to one provider.

A provider can also merge into one of its own accounts, such as `anthropic` into `anthropic:work`. That merge moves only the provider's usage with no account recorded, such as turns from before Caudra tracked [provider accounts](/docs/accounts/), and leaves the usage of its other accounts in place. It moves only ledger and cache warming rows. Sessions keep their per-model usage under the provider with no account, so that usage has nothing to move.

`merge` moves rows in the usage ledger, per-model usage, efficiency, cache warming, and account switch records. Where both names already have a matching row, such as one for the same hour and model, it adds their counts together. `--model` moves only the usage of models the glob matches and leaves records that name no model in place. It drops the quota readings of the old name. A provider merge leaves the old name's speed, token calibration, and cache hit baseline readings in place. Those describe how one endpoint behaves, and the two names may serve from different hosts. An account merge also moves the account's spend on each model endpoint whose usage counts under that provider. The [**Usage**](/docs/serve/#usage) page offers the same merge on each row whose name no longer exists.

`merge` prints the rows, tokens, cost, and turns that each table would move, and asks before it moves them. `--dry-run` prints them, changes nothing, and never waits for a running Caudra to finish writing. Without a terminal, it refuses unless you pass `--yes`. The merge runs in one transaction. As it commits, it copies every row it changes to a file in the state directory's `backups/usage-merge/`, and prints its path and the command that undoes the merge.

`--before TIME` moves only the usage recorded before a time. Give it in RFC 3339, such as `2026-06-01T12:00:00Z`, or as a date, such as `2026-06-01`, which means its midnight UTC. The time must not be later than now. Each record moves by when it was last written:

- A session's per-model usage and turn totals move together once the session's last save is before the time.
- A ledger hour moves once the whole hour ends by the time.
- A task moves with its turns once it closed before the time. A turn that belongs to no task stays.
- A cache warming episode moves once it ended before the time, and an account switch once it happened before it.
- Quota readings of the old name stay, because each is the latest reading of an account rather than history.

A time with a fraction of a second takes in the second, or the millisecond, it falls in. So `12:00:00.5Z` moves a session last saved at `12:00:00Z`.

A session that is running during the merge saves its per-model usage under the new name. With `--before`, only the sessions whose usage moved do this, and the others keep saving under the old name. Spend that a running Caudra adds to the ledger after the merge still lands under the old name, so merge again once it exits.

`undo` puts those rows back from the backup, and asks first in the same way. Pass the file's name, or its path inside `backups/usage-merge/`. `undo` refuses when the rows the merge wrote have changed since, for example when a session recorded more spend under the target name. `--force` puts the rows back anyway, and the spend recorded since is lost. Rows of sessions deleted since stay deleted. Once applied, the backup is renamed with an `.undone` suffix, so it cannot be applied twice.

## Everyday examples

```bash
# TUI on a project
cd ~/code/my-app && caudra

# One-shot with YOLO and a model pin
caudra -p --yolo -m anthropic/claude-sonnet-4-6 --prompt "summarize the architecture"

# Resume yesterday's session
caudra --continue

# List models, then log in
caudra models
caudra auth login

# Inspect tools without starting a session
caudra prompt --tools --names
```

For JSON / stream-json output, stdin prompts, and SDK wire mode, see [Headless Mode](/docs/headless/).
