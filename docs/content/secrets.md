---
title: "Secrets"
description: "Give shell commands an API token or password without pasting it into chat, and manage what each session keeps."
---

When a command needs a credential, such as a Cloudflare token for `wrangler`, the agent asks on a private card. Type or paste the value there to give shell commands an environment variable without putting the secret in chat.

## Answer a secret card {#the-card}

The `request_secret` card shows a title, the variable name, why the agent needs the secret, and where to get it.

| Choice | Result |
| --- | --- |
| `Save` (`Enter`) | Shell commands in this session receive the value. |
| `Remember for all sessions` | Shell commands in every local session of the same [space](#secrets-and-spaces) receive it until you delete it or change its scope. With more than one space, the choice names the space, such as `Remember for all sessions in Acme`. |
| `Decline` (`F3`) | Caudra tells the agent you declined and saves nothing. |

- The field masks the value. Copying the card or selecting it with the mouse omits the value.
- If the name already holds a secret, the card says `Saving replaces the value $NAME holds now.`
- The model sees only the name and the outcome, including whether Caudra remembered the secret.
- Before showing a card, Caudra rejects invalid variable names, Bash startup variables such as `BASH_ENV`, and variables Caudra already supplies, such as `PATH` and `HOME`.

## How commands receive a secret

Every local shell command in the session receives the secret as `$NAME`, including commands from subagents and [pstack scripts](/docs/code/#pstack-scripts).

- The agent writes `$CLOUDFLARE_API_TOKEN` in the command. Bash expands it. A session secret overrides an `[agent.shell_env]` value of the same name.
- Caudra replaces the exact value with `${NAME}` before displaying, saving, or sending output to the model. This covers live and final output, even after cancellation.
- `execution_environment` lists `NAME (session secret)` among forwarded variables so the agent can check after a resume or edit.

## Session and remembered secrets

A session secret survives a restart and expires 24 hours after the last save unless you extend it in [`/secrets`](#manage-secrets).

```mermaid
stateDiagram-v2
  state "This session" as session
  state "All sessions" as remembered
  state "Expired" as expired
  session --> remembered : move to all sessions
  remembered --> session : move to this session
  session --> expired : time runs out
  expired --> session : save a new value
```

| Scope | File in the [state directory](/docs/configuration/#directory-layout) | What changes |
| --- | --- | --- |
| `session` | `sessions/<id>/secrets/` | At expiry, commands stop receiving the value and `/env` shows `expired`. Deleting the session deletes its secrets. |
| `remembered` | `secrets/<NAME>` | Caudra adds an `[agent.shell_env] set` entry that reads the file to the global `caudra.toml`. Every local session in the space `General` receives it from the next command, as it does any [forwarded variable](/docs/cli/#forwarding-more-variables). |

```toml
[agent.shell_env]
set = { CLOUDFLARE_API_TOKEN = "{file:/home/me/.local/state/caudra/secrets/CLOUDFLARE_API_TOKEN}" }
```

In `General`, if `set` already holds a different value, Caudra saves the secret for this session only and tells the agent why. To replace the entry, move the secret in `/secrets` and confirm.

### Secrets and spaces

A remembered secret belongs to the [space](/docs/spaces/) of the session it was saved in, and only sessions of that space receive it. You can share it with other spaces.

- Two spaces can each remember a secret of the same name. A session uses the one of its own space first, then a value under `set`, then one that is shared with its space.
- Secrets of spaces other than `General` are files in `secrets/<space ID>/`. They add nothing to `caudra.toml`.
- `caudra space move secret <name> <space>` moves a secret and stops sharing it with other spaces. `caudra space share secret <name> <space>` shares it. Write `<space>/<name>` for a secret that belongs to a space other than `General`.
- Values you wrote under `[agent.shell_env]` yourself reach every space.

## Manage secrets

`/secrets` opens the `Secrets` section of [`/env`](/docs/cli/#forwarding-more-variables). Each row shows the name, a `session` or `remembered` badge, and any time left. Even `v` leaves the value masked. A secret that another space shares with this one is not listed, although commands receive it.

| Key | Action |
| --- | --- |
| `s` | Save a new secret for this session. |
| `e` | Replace the selected secret. The field starts empty. |
| `r` | Add 24 hours to the selected session secret. For an expired secret, use `e` instead. |
| `m` | Move the secret between this session and all sessions. |
| `d` | Delete the secret after confirmation. For a remembered secret, Caudra removes both the `set` entry and the file. |

Moves and replacements apply to the next shell command. When you replace a remembered secret, every session that uses it sees the new value immediately, also in other running Caudra processes.

In the web UI, open `Secrets` in the sidebar to see the hub's remembered secrets and session secrets with their sessions and time left. For a linked machine, open its [`Variables and secrets` tab](/docs/serve/node-settings/#node-env-and-secrets). You can replace, renew, move, or delete secrets. The machine never sends the value back to the browser.

On the hub, `Add secret` saves a secret for sessions in the open [space](#secrets-and-spaces). Under `All spaces`, choose `Space` in the form. If you have several spaces, choose `Share with another space…` in a saved secret's row menu to give another space access.

## Secrets from the hub

A [hub](/docs/serve/hub/#hub-env-and-secrets) can lend variables and secrets to [managed nodes](/docs/serve/nodes/#manage-a-node).

- Each entry has a label, variable name, kind, value or reference, and list of nodes. For example, `prod` and `staging` can both supply `AWS_PROFILE`. Assigning a second entry of that name to a node replaces the first.
- The hub also offers its `[agent.shell_env] set` entries and the remembered secrets of `General` under their variable names. It never lends `pass` patterns.
- The hub reads references each time it lends a value. `{env:NAME}` uses the environment of the hub's `caudra serve`.
- Lent values reach shell commands and [pstack scripts](/docs/code/#pstack-scripts) of sessions in the [space](/docs/spaces/) `General`. The node's MCP and provider configs cannot read them through `{env:NAME}`.
- Shell output shows literal variables as written. Secrets and values containing any reference appear as `${NAME}`.

The node's `/env` lists labels and read-only statuses under `Lent by hub`.

| Status | Meaning |
| --- | --- |
| `active` | Commands receive the value. `execution_environment` lists `NAME (lent by hub: <label>)`. |
| `overridden` | The node's `pass`, `set`, or secret wins. `Variables and secrets` also marks the override. |
| `unavailable` | The link is down. `execution_environment` also reports this. |
| `refused` | The row gives the reason. |

The node never saves lent values to disk. It drops them on disconnect, withdrawal, or deletion at the hub. Running commands keep their original values.

On the hub, `/env` marks a `set` entry or remembered secret `lend only` if local commands use another entry of that name or none. The choice applies to every Caudra process on the hub machine, even without `caudra serve`.

## Where secrets work

Secrets reach only shell commands that run on the session's machine. Each interface handles a secret request as follows.

| Interface | What happens |
| --- | --- |
| [Headless runs](/docs/headless/) such as `caudra -p` | Caudra refuses the request because it cannot show a card. |
| [ACP](/docs/acp/#permissions-and-questions) | Clients with form elicitation offer this session or all sessions. Caudra marks the value field `caudra/masked` in its `_meta`, and only clients that read the mark mask the field. Without forms, Caudra refuses the request. ACP has no `/secrets`. |
| [Web UI](/docs/serve/chat/) | The [card choices](#the-card) also apply here. `Keep it for all sessions` replaces `Remember for all sessions`. For a session in `General` on a managed node, `Keep it on the hub` saves a [hub secret](/docs/serve/hub/#hub-env-and-secrets) and lends it to that node. |
| [Autopilot](/docs/permissions/#autopilot) | Autopilot never answers a secret card for you. |

## What secret masking protects {#what-this-protects}

Caudra keeps the value out of chat, transcripts, tool results, saved outputs, the session database, logs, telemetry, and requests to the model provider.

- Only you can read the secret files on disk. They are unencrypted.
- Masking does not hide the secret from the agent. The agent can still run commands that write the secret to a file or send it over the network. Output that encodes, splits, or otherwise changes the value bypasses masking.

Review commands that use a secret as carefully as any other command. Use the narrowest token scope that covers the task.
