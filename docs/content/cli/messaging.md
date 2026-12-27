---
title: "Messaging from the shell"
description: "Send and read agent messages, and manage groups, tokens, agents, and commissions from scripts."
---

## caudra message

`caudra message` sends and reads [agent messages](/docs/messaging/programs/#messages-from-scripts) from scripts without starting an agent.

```bash
caudra message publish --topic ci.failures "Build 1042 failed"
caudra message broadcast --from release "v2.3.0 is tagged"
caudra message send --to @ci-watcher < report.txt
caudra message send --to-session "$CAUDRA_SESSION_ID" "Release build finished"
caudra message log --topic 'ci.*' --limit 50 --json
```

| Command | Sends to |
|---------|----------|
| `publish --topic <TOPIC>` | The live sessions subscribed to one concrete topic |
| `broadcast` | The live sessions that opted in to broadcasts |
| `send --to <NAME>` | The live session that holds a [messaging name](/docs/messaging/#messaging-names), with or without its `@` |
| `send --to-session <ID>` | One session by its id, such as `$CAUDRA_SESSION_ID` in a command the session runs. The message reaches the session under the name it holds when the message goes out, or queues under the name it saved while it is not live. See [Notify the session that started a script](/docs/messaging/programs/#notify-the-session-that-started-a-script) |

- In your own terminal, put the [space](/docs/spaces/) first to name a topic or a session outside `General`, as in `Acme/ci.failures` or `@Acme/ci-watcher`. With more than one space, `broadcast` reaches only the sessions in `General`.
- When a session runs the command, a name stands for what its own space reaches, and a name with a space in front is refused. `broadcast` reaches the sessions in the space of that session.
- `publish` and `broadcast` reach at most `max_fanout` sessions, and the receipt counts the rest as skipped.
- The text is the last argument. Without it, the command reads stdin, which must not be a terminal.
- The text must be UTF-8 within 32 KiB. One trailing line ending on stdin is dropped.
- `caudra message` rejects `--ephemeral`.

| Flag | Description |
|------|-------------|
| `--from <LABEL>` | The sender name recipients see, `script` by default. Rate limits and duplicate checks count each label as one sender. A label may not start with `app:`, which marks mail from an app |
| `--key <KEY>` | A [retry key](/docs/messaging/#retry-keys). Running the command again with the same key and message prints the first receipt instead of sending a second copy |
| `--quiet` | The message needs nothing from its readers. It goes to their message history and [starts no turn](/docs/messaging/#quiet-messages) |
| `--json` | Print the receipt as one JSON object |

Each send prints a receipt with one line per recipient and its [delivery status](/docs/messaging/#delivery-receipts-and-lifetime). A topic publication that feeds [consumer groups](/docs/messaging/topics/#consumer-groups) also lists the work item it queued for each group, which the `--json` receipt holds in `queued`.

| Exit code | When |
|-----------|------|
| 0 | `publish` or `broadcast` recorded the message, even when no live session receives it. A recorded topic message remains available for catch-up. `send` exits 0 once the recipient queued or held the message |
| 1 | `send` was not queued or held, or another failure: a disabled experiment, no hub, an unknown name, a session that is not live and saved no name, a history that cannot record the message, or a `--key` already used for another message |
| 2 | A usage error, such as an invalid `--key` |

### Which hub runs the command

`caudra message` uses this machine's [mail hub](/docs/messaging/#the-hub) for `send`, `publish`, `broadcast`, `log`, `group`, and `work`.

```mermaid
flowchart TD
  named{"[link] mail_hub set?"} -->|yes| match{"Matching hubs?"}
  match -->|one| link[Connect to that hub]
  match -->|none or several| error[Check mail_hub]
  named -->|no| local{"Local server running and auto_local on?"}
  local -->|yes| localhub[Use the local server]
  local -->|no| paired{Paired hubs?}
  paired -->|one| link
  paired -->|none| nohub[No hub error]
  paired -->|several| error
```

Under [`[link]`](/docs/configuration/#link), `mail_hub` selects a paired hub by id or unique label. Otherwise, `auto_local` lets a running local `caudra serve` take precedence over paired hubs. Without a local choice, the command connects to the only paired hub.

- Without a hub, the command fails with ``Messaging needs a running hub. Start `caudra serve` on this machine, or pair this machine with one using `caudra link`.``
- If several hubs qualify, set `mail_hub` to the id from `caudra link list`.
- `tokens`, `subscriptions`, `pause`, and `resume` require the local server. `check` inspects this machine's setup.

### Read the message log

`caudra message log` prints recorded messages oldest first, the newest 20 by default.

| Flag | Description |
|------|-------------|
| `--topic <PATTERN>` | Only topic messages that a subscription pattern matches |
| `--broadcast` | Only broadcasts |
| `--with <NAME>` | Only direct messages to or from the session that held this messaging name |
| `-n`, `--limit <COUNT>` | How many of the newest messages to print, from 1 to 1000 |
| `--json` | One JSON object per message with `seq`, `message_id`, `sent_ms`, `kind`, `topic`, `sender`, `text`, `reply_to`, and `recipients`. A [thread](/docs/messaging/topics/#threads) reply adds `thread`, with the `seq` and `message_id` of its `root` and `parent` |

- The filters cannot be combined. Without one, `log` prints messages of every kind, direct messages included.
- A name or a pattern without a [space](/docs/spaces/) in front matches in every space. `--with General/ci-watcher` matches only in `General`.
- `log`, `group`, and `work` read the hub's history. JSON output leaves out session ids.

### Consumer groups from the shell

`caudra message group` creates and changes consumer groups, and `caudra message work` inspects and manages their work. Sessions join a group with `--group` or `/groups`, and only `group create` makes one. To name a group outside `General`, put its [space](/docs/spaces/) first, as in `Acme/build-fixes`.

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

- A state is one of `pending`, `leased`, `pausing`, `paused`, `completed`, `failed`, or `cancelled`.
- `work retry` warns on stderr when the item already ran, because its earlier attempts may have had effects.
- A refused change, such as deleting a group with unfinished work, exits 1 with the reason.

### Ingress tokens from the shell

`caudra message tokens` manages the ingress tokens that let a webhook post messages to the hub. Tokens live on the hub, so these commands need `caudra serve` running on this machine. On a machine without one, they fail and say to run the command on the hub's machine.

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
| `--space <SPACE>` | With `create`, the [space](/docs/spaces/) the token reaches, `General` by default. `--to` and `--topic` then name what is in that space, without its name in front |
| `--to <NAME>` | A messaging name the token may send to. Repeat for more |
| `--topic <PATTERN>` | A topic pattern the token may publish to. Repeat for more |
| `--policy <hold\|accept>` | `hold`, the default, holds every message for review. `accept` lets each recipient's inbound policy decide |
| `--rate <N>` | Requests a minute, 60 by default |
| `--daily-messages <N>` | Messages a day, 1,000 by default |
| `--daily-bytes <BYTES>` | Message bytes a day, 32 MiB by default |
| `--daily-usd <USD>` | US dollars at list price that the agent turns the token's messages start may spend a day. No limit by default |
| `--signed` | With `create`, also require an HMAC signature on each request, made with a signing key printed once |
| `--subscribe` | With `create`, make a token that only [streams the hub's events](/docs/messaging/programs/#stream-events-to-a-program) and can never send. It takes no `--to`, `--topic`, or `--signed` |
| `--json` | Print each token as one JSON object. With `create`, the object holds the secret and any signing key |

- `create` warns on stderr to save the secret and any signing key. If you lose the secret, create a new token.
- A token's message reaches the recipient from `<LABEL> (webhook)`, with no reply target.

### Event subscriptions from the shell

`caudra message subscriptions` manages the subscriptions through which a subscribe token [streams the hub's events](/docs/messaging/programs/#stream-events-to-a-program). Like tokens, they live on the hub and need `caudra serve` running on this machine.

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

`caudra message pause` stops the hub of this machine's server from delivering queued mail and waking agents, and the hub keeps queueing what arrives. `caudra message resume` delivers what waited. Both need `caudra serve` running on this machine.

### Check the setup

`caudra message check` checks what messaging needs on this machine and prints one line per check, starting with `ok`, `note`, `warning`, or `error`. A line that fails says how to fix it.

```bash
caudra message check
```

The command exits 1 when any line is an error, else 0. [Check your setup](/docs/messaging/#check-your-setup) lists what it checks.

## caudra agents

`caudra agents` manages the hub's [persistent agents](/docs/messaging/#persistent-agents), which wake on mail into a conversation of their own. Agents live on the hub, so these commands need `caudra serve` running on this machine. Name an agent by its id or its messaging name. Outside `General`, put its [space](/docs/spaces/) first, as in `Acme/release`. The name alone is enough while no other space uses it. `create --alias` and `reclaim` take the name alone, because the space follows from the project the agent works in.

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
| `--limits <FILE>` | [Limits](/docs/spaces/limits/#limit-one-persistent-agent) the agent is held to besides those of its space, from a TOML file or from standard input for `-`. `edit --no-limits` removes them |
| `--disabled` | With `create`, keep the agent from waking until `edit --enable` |
| `--enable`, `--disable` | With `edit`, let the agent wake, or keep it from waking while its mail queues |
| `--json` | Print each agent as one JSON object |

## caudra commissions

`caudra commissions` reads and acts on the hub's [commissions](/docs/messaging/commissions/) as you, never as an agent. Commissions live on the hub, so these commands need `caudra serve` running on this machine.

```bash
caudra commissions list --awaiting-approval
caudra commissions show com_01m74j70wseejvse8rx38arjz7
caudra commissions approve com_01m74j70wseejvse8rx38arjz7
caudra commissions guide com_01m74j70wseejvse8rx38arjz7 "Deploy to staging first" --interrupt
```

| Command | Action |
|---|---|
| `list` | Show commissions, newest request first. Filter with `--state`, `--awaiting-approval`, or `--agent`. `-n`, `--limit <COUNT>` takes 1 to 200, default 20 |
| `show <ID>` | Show one commission, the text of its request, and its latest notes |
| `approve <ID>` | Approve a request that waits for your approval. The assignee still accepts it |
| `reject <ID> --reason <TEXT>` | Reject a request that waits for your approval. Its requester reads why |
| `guide <ID> <TEXT>` | Send the assignee of an accepted or running commission your [guidance](/docs/messaging/commissions/#guidance), at most 4 KiB. With `--interrupt`, also stop the step it works on |
| `cancel <ID> --reason <TEXT>` | Cancel an unfinished commission, which stops the assignee's work on it. Its requester reads why |

- `--state` takes `requested`, `accepted`, `in-progress`, `completed`, `failed`, `declined`, or `cancelled`.
- `approve`, `reject`, `guide`, and `cancel` act on the current revision, or on the one `--revision <N>` names, and fail when another change replaced it.
- `--json` prints each commission as one JSON object.
