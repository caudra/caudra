---
title: "Secrets"
description: "Give shell commands an API token or password without pasting it into chat, and manage what each session keeps."
---

When a command needs a credential, such as `wrangler` needing a Cloudflare token, the agent asks for it on a private card. You type or paste the value there. It never enters the chat, and the session's shell commands receive it as an environment variable.

## The card

The agent calls the `request_secret` tool with a variable name, such as `CLOUDFLARE_API_TOKEN`, a title, and a line that says what the secret is for and where to get it. The card shows these above a masked field. The value never appears on screen, and copying the card or selecting it with the mouse leaves the value out.

| Choice | Effect |
|---|---|
| `Save` (`Enter`) | This session's shell commands receive the value |
| `Remember for all sessions` | Every session's shell commands receive it, until you delete it |
| `Decline` (`F3`) | Caudra tells the agent you declined and saves nothing |

If the name already holds a secret, the card says that saving replaces it. The model reads only the variable's name and whether you saved it.

The name must be a valid variable name. Before showing a card, Caudra refuses names that control how Bash starts, such as `BASH_ENV`, and names that shell commands already get from Caudra, such as `PATH` and `HOME`.

## How commands receive a secret

Every shell command that the session or one of its subagents runs on this machine gets the secret as `$NAME`. Commands that [pstack's scripts](/docs/code/#pstack-scripts) run also receive it. The agent writes `$CLOUDFLARE_API_TOKEN` in the command, and Bash expands it. A session secret takes precedence over an `[agent.shell_env]` value with the same name.

When a command prints the value, Caudra replaces it with `${NAME}` before it shows the output, saves it, or sends it to the model. This applies to the final output, to live output while the command runs, and to the output of a cancelled command.

The `execution_environment` tool lists `NAME (session secret)` among the forwarded variables, so the agent can tell which secrets are set after you resume or edit them.

## Session and remembered secrets

A session secret lasts 24 hours from when it was last saved. Each press of `r` in `/secrets` adds another 24 hours. It survives quitting and resuming. When it expires, shell commands stop receiving it, and `/env` marks it `expired`. Caudra keeps it in an owner-only file under `sessions/<id>/secrets/` in the [state directory](/docs/configuration/#directory-layout), and deleting the session deletes it.

A remembered secret is an owner-only file, `secrets/<NAME>` in the state directory. Caudra adds an `[agent.shell_env] set` entry to the global `caudra.toml` that reads it:

```toml
[agent.shell_env]
set = { CLOUDFLARE_API_TOKEN = "{file:/home/me/.local/state/caudra/secrets/CLOUDFLARE_API_TOKEN}" }
```

Every local session receives it from the next shell command, as it does any [forwarded variable](/docs/cli/#forwarding-more-variables). If `set` already holds a different value for that name, Caudra saves the secret for this session only and tells the agent why. You can then move it in `/secrets`, which asks before it replaces the entry.

## Manage secrets

`/secrets` opens [`/env`](/docs/cli/#forwarding-more-variables) at its Secrets section. Each row shows a name, a `session` or `remembered` badge, and how long a session secret has left. Values are always masked, and `v` cannot reveal them.

| Key | Action |
|---|---|
| `s` | Save a new secret, for this session |
| `e` | Replace the selected secret. The field starts empty, because Caudra never shows the old value |
| `r` | Add 24 hours to the selected session secret. An expired one needs a new value from `e` |
| `m` | Move the selected secret between this session and all sessions |
| `d` | Delete the selected secret, after you confirm |

A replaced or moved secret applies from the next shell command. When you replace a remembered secret, every session in this Caudra process reads the new file at once. Another running Caudra process reads it the next time it loads its config. Deleting a remembered secret removes the `set` entry first and then the file, so the config never points at a missing file.

With [`caudra serve`](/docs/serve/node-settings/#node-env-and-secrets), each machine's **Env & secrets** tab in the web UI lists its remembered secrets and the secrets of every session on it, with each one's session and time left. The tab replaces, renews, moves, and deletes them, and **Add secret** saves a new one for all sessions. A value goes to the machine and never comes back to the browser.

## Secrets from the hub

A hub that [manages](/docs/serve/nodes/#manage-a-node) other machines can lend them variables and secrets. The hub keeps them as entries, each with a label, a variable name, a kind, and a value or a reference. Several entries may share a name, such as `prod` and `staging` for `AWS_PROFILE`, and each one has its own list of nodes. A node holds at most one entry per name, so giving it another entry of that name switches it. [Hub env and secrets](/docs/serve/hub/#hub-env-and-secrets) says how to manage them.

- The hub's own `[agent.shell_env] set` entries and remembered secrets are entries too, labelled with their name. A `pass` pattern is never lent.
- The hub reads an entry's references, not the node. `{env:NAME}` lends the value `NAME` has in the environment of the hub's `caudra serve`.
- The node's own value wins. Its `pass`, `set`, and secrets all take precedence over a lent value of the same name, and its **Env & secrets** tab marks the lent entry as overridden.
- The node holds a lent value in memory only, never in a file. It drops the value when the link ends, when you take the entry back, or when the hub deletes it. A command already running keeps the value it started with.
- Shell output hides a lent value as `${NAME}` when its kind is secret, or when it comes from a reference, which the hub reads again each time it lends it. A literal variable shows as written. A value that mixes literal text with a reference counts as a secret.
- Lent values reach shell commands and the commands [pstack's scripts](/docs/code/#pstack-scripts) run. A node's `{env:NAME}` references in its MCP or provider config never see them.
- `execution_environment` lists `NAME (lent by hub: <label>)`, or marks the entry unavailable while the link is down.

In the node's `/env`, **Lent by hub** lists each entry with its label and status: `active`, `overridden`, `unavailable`, or `refused` with the reason. These rows are read-only. On the hub, `/env` marks a `set` entry or remembered secret **lend only** when the hub's own shell commands use another entry of that name, or none. Every Caudra process on the hub's machine follows the hub's choice, whether or not it runs `caudra serve`.

## Where secrets work

Secrets reach only shell commands that run on this machine.

- [Headless runs](/docs/headless/), such as `caudra -p`, have no card to show, so Caudra refuses the request.
- Over [ACP](/docs/acp/#permissions-and-questions), a client that supports form elicitation gets a form with the value field marked `caudra/masked` in its `_meta`, and a choice between this session and all sessions. A client that reads the mark masks the field. A client without form elicitation gets a refusal. ACP has no `/secrets`.
- In the [web UI](/docs/serve/chat/), the card offers the same choices. For a session on a node the hub manages, it adds **Keep it on the hub**, which saves the value as a secret entry on the hub and lends it to that node, as [Hub env and secrets](/docs/serve/hub/#hub-env-and-secrets) describes.
- [Autopilot](/docs/permissions/#autopilot) never answers the card for you.

## What this protects

The value stays out of the chat, the transcript, tool results, saved tool outputs, the session database, logs, telemetry, and every request to the model provider.

It does not hide the secret from the agent itself. An agent that can run commands can print the value in a form Caudra does not recognise, write it to a file, or send it over the network. Redaction only catches the exact value, so a command that encodes, splits, or transforms it shows the result as is. Approve commands that use a secret with the same care as any other, and use a token with the narrowest scope that does the job.

The files on disk are readable only by you and are not encrypted.
