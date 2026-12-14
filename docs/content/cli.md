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

`caudra decisions` manages decision endpoints and the decision log without starting an agent. See [CLI subcommands](/docs/cli/subcommands/#caudra-decisions).

## caudra embeddings

`caudra embeddings` manages embedding endpoints without starting an agent. See [CLI subcommands](/docs/cli/subcommands/#caudra-embeddings).

## caudra message

`caudra message` sends and reads agent messages from scripts, and manages consumer groups, ingress tokens, and event subscriptions. See [Messaging from the shell](/docs/cli/messaging/).

## caudra agents

`caudra agents` manages the hub's persistent agents. See [Messaging from the shell](/docs/cli/messaging/#caudra-agents).

## caudra commissions

`caudra commissions` reads and acts on the hub's commissions as you. See [Messaging from the shell](/docs/cli/messaging/#caudra-commissions).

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
| `--no-snapshots` | Turn off file change recording and file revert for this process. Also applies to ACP. Records already made stay stored, and an existing file revert can still be unreverted. See [Disable change recording](/docs/sessions/revert/#disable-change-recording) |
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
| `--auto` | Start in [Auto mode](/docs/permissions/auto-mode/). Cannot be combined with `--yolo` |
| `--exit-on-done` | Exit when the agent finishes (TUI wrapper scripts) |
| `--attach <NODE/SESSION>` | Open the session another node runs in a remote tab (repeatable). Needs a server running on this machine with this state directory. Not available on Windows. An update restart reopens your local tabs only, so attach remote sessions again with `/attach`. See [Attach a TUI to a session](/docs/serve/link-tui/#attach-a-tui-to-a-session) |
| `--name <NAME>` | Give the initial TUI session this [messaging name](/docs/messaging/#messaging-names) instead of one derived from its title or worktree. Caudra adds the `peer_` prefix when you leave it out |
| `--topic <PATTERN>` | Subscribe the initial TUI session to a [topic pattern](/docs/messaging/topics/#topics-and-broadcasts), in addition to its saved ones (repeatable) |
| `--receive-broadcasts` | Opt the initial TUI session in to [broadcasts](/docs/messaging/topics/#topics-and-broadcasts) |
| `--group <GROUP>` | Let the initial TUI session take work from an existing [consumer group](/docs/messaging/topics/#consumer-groups), in addition to its saved memberships (repeatable). Startup fails when the group does not exist |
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

`WORKCELL_BASH_EXECUTABLE` is host configuration, not a model tool argument or a Caudra CLI flag. Nix builds can supply an absolute store path through the build-time variable. See [Shell parsing](/docs/permissions/shell/) for authorization limits. A predictable shell startup is not a sandbox.

### Forwarding more variables

Run `/env` to see the variables available to Caudra and choose which ones reach shell commands. With [`caudra serve`](/docs/serve/node-settings/#node-env-and-secrets), each machine's **Env & secrets** tab in the web UI does the same. The settings live in the global `caudra.toml`:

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

See [CLI subcommands](/docs/cli/subcommands/) for `caudra auth`, `models`, `mcp`, `update`, `serve`, `link`, `node`, `config`, `storage`, `usage`, and the rest, and [Permission rules from the shell](/docs/cli/permissions/) for `caudra permissions`.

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
