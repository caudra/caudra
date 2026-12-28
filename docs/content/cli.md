---
title: "CLI"
description: "Flags and subcommands (auth, models, acp, prompt, ...)."
---

`caudra` without a subcommand starts the TUI. Subcommands cover sign-in, models, MCP OAuth, updates, the server, storage, and debug helpers.

```bash
caudra [OPTIONS]
caudra <COMMAND>
```

- In the TUI and one-shot `--print` runs, the first message comes from `--prompt`, piped stdin, or both. The TUI sends it on startup. A one-shot run exits when done.
- Caudra takes no positional argument. A bare word is read as a subcommand, so `caudra mdoels` reports an unknown subcommand and suggests `models` instead of opening a session named after the typo.

## Herdr and Orca panes

Interactive Caudra reports its state to the terminal host it runs in. `--print` and SDK mode report nothing.

| Host | What Caudra reports | Resume command |
|------|---------------------|----------------|
| [Herdr](/docs/worktrees/#herdr-integration) | Lifecycle state and the prompt that blocks the agent. The sidebar shows the focused session's title, model, and context usage | `caudra --session <id>` for the focused session once it is saved, else a bare `caudra`. Herdr receives it only when `caudra` is on `PATH`, because Herdr types it into the pane's shell |
| [Orca](/docs/notifications/#orca) | State, model, and the label of the blocking prompt, written to the terminal output | The session id that `caudra --resume <id>` takes, once the session is saved |

Herdr restores the pane with the resume command after a restart. Exiting Caudra withdraws the command. A hangup or a stopped Herdr server leaves it in place.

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

## caudra space

`caudra space` creates spaces, sets their limits, and moves or shares projects and other contents. See [Spaces from the shell](/docs/cli/spaces/).

## Flags by run path

Without a subcommand, `--print` and `--input-format` determine which flags apply.

```mermaid
flowchart TD
  start[caudra] --> print{"--print?"}
  print -->|no| tui[TUI]
  print -->|yes| input{"--input-format stream-json?"}
  input -->|no| oneshot["One-shot --print run"]
  input -->|yes| sdk[SDK mode]
```

| Flag | TUI | `--print` | SDK (`stream-json`) |
|------|-----|-----------|---------------------|
| `--prompt` | yes | yes | no (messages arrive on the wire) |
| `-m` / `--model` | yes | yes | yes |
| `--account` | yes | yes | yes |
| `--space` | yes | yes | yes |
| `--yolo` | yes | yes | yes (or `--permission-mode bypassPermissions`) |
| `--auto` | yes | yes | yes (or `--permission-mode auto`) |
| `--no-plugins` / `--no-commands` | yes | yes | yes |
| `--no-rtk` | yes | yes | yes |
| `--allowed-tools` / `--disallowed-tools` | yes | yes | yes |
| `--system-prompt-profile` | yes | yes | yes |
| `--ephemeral` | yes | yes | yes |
| `--incognito` | yes | no | no |
| `--no-snapshots` | yes | yes | yes |
| `--max-turns` | yes | yes | yes |
| `-c` / `--continue`, `-s` / `--session` | yes | no (always new session) | yes |
| `--exit-on-done` | yes | n/a (always exits) | n/a |
| `--name`, `--topic`, `--receive-broadcasts`, `--group` | yes | no | no |
| `--attach` | yes | no | no |
| `--autopilot` | yes | yes | yes |
| `--image` | no (paste with `Ctrl+V`) | yes | via wire protocol |
| `--verbose`, `--output-format` | no | yes | stream only |
| `--system-prompt`, `--append-system-prompt` | no | yes | yes |
| `--json-schema`, `--effort`, `--thinking` | no | yes | yes |
| `--bare`, `--include-reasoning`, `--dry-run` | no | yes | no |
| `--session-id`, `--fork-session` | no | no | yes |
| `--permission-mode` | no | no | yes |
| `--include-partial-messages` | no | no | yes |

### Shared flags (detail)

Each flag below works on the run paths that [Flags by run path](#flags-by-run-path) marks.

| Flag | Description |
|------|-------------|
| `-p`, `--print` | Run without the TUI. See [Headless Mode](/docs/headless/) |
| `--prompt <TEXT>` | First message of the session. Piped stdin is appended after it when both are present. Distinct from `-p`, which selects non-interactive output |
| `--ephemeral` | Store the session, outputs, file change records, input history, and stash in a temporary root removed at exit. Credentials, trust, and preferences remain persistent |
| `--incognito` | Open a [read-only chat](/docs/sessions/#incognito-sessions) in memory without creating a saved session. Usage still counts |
| `--no-snapshots` | Turn off file change recording and file revert for this process. Also applies to ACP. Records already made stay stored, and an existing file revert can still be unreverted. See [Disable change recording](/docs/sessions/revert/#disable-change-recording) |
| `--no-rtk` | Turn off [shell output filtering](/docs/token-economy/) for this process, as `agent.shell_output_filter = false` does |
| `--image <PATH>` | Attach an image in `--print` mode (repeatable). Paths must be png, jpeg, gif, or webp |
| `-m`, `--model <SPEC>` | Model as `provider/model-id`. Falls back to the last used model, then `provider.default_model` in config, then a signed-in built-in provider, then a custom provider with a credential. See [Default model](/docs/quick-start/#default-model-optional) |
| `--account <PROVIDER:NAME>` | Pin a provider [account](/docs/accounts/#choose-the-account) for this run, or use `PROVIDER:auto` to let Caudra choose. Repeat for other providers. Nothing is saved. `CAUDRA_ACCOUNT` takes the same values separated by commas, and the flag wins for a provider that both name |
| `--space <SPACE>` | Work in this [space](/docs/spaces/#which-space-a-session-works-in), given by its name, path, or ID. Without it, a session works in the space of its folder's project. A resumed session keeps its space, and naming another one fails |
| `--verbose` | Full turn-by-turn messages in `--print` output |
| `-c`, `--continue` | Resume the most recent session in this directory, from any space. With `--space`, resume the most recent one of that space |
| `-s`, `--session` / `--resume <ID>` | Resume a specific session. The TUI opens a local session in its own directory, wherever you run the command, so project config, plugins, and MCP servers come from there. A session left in a removed worktree moves back to a remaining checkout first |
| `--output-format <text\|json\|stream-json>` | Output shape for `--print` (default `text`) |
| `--input-format <text\|stream-json>` | Defaults to `text`. Use `--print --input-format stream-json` for SDK mode |
| `--no-commands` | Skip custom commands from every user and project command directory |
| `--no-plugins` | Turn Lua off for this process, even when `experimental.lua_plugins` is on. No `init.lua` or Lua plugin runs. `caudra.toml`, `permissions.toml`, custom commands, and env files load as usual. Use it to recover from a broken `init.lua` or keymap override |
| `--yolo` | Skip permission prompts on gated tools (alias: `--dangerously-skip-permissions`). Deny rules still apply. Cannot be combined with `--auto` |
| `--auto` | Start in [Auto mode](/docs/permissions/auto-mode/). Cannot be combined with `--yolo` |
| `--exit-on-done` | Exit when the agent finishes (TUI wrapper scripts) |
| `--attach <NODE/SESSION>` | Open the session another node runs in a remote tab (repeatable). Needs a server running on this machine with this state directory. Not available on Windows. An update restart reopens your local tabs only, so attach remote sessions again with `/attach`. See [Attach a TUI to a session](/docs/serve/link-tui/#attach-a-tui-to-a-session) |
| `--name <NAME>` | Give the initial TUI session this [messaging name](/docs/messaging/#messaging-names) instead of one derived from its title or worktree. Caudra adds the `peer_` prefix when you leave it out. A new session also takes the name as its title |
| `--topic <PATTERN>` | Subscribe the initial TUI session to a [topic pattern](/docs/messaging/topics/#topics-and-broadcasts), in addition to its saved ones (repeatable). Kept across resumes |
| `--receive-broadcasts` | Opt the initial TUI session in to [broadcasts](/docs/messaging/topics/#topics-and-broadcasts). Kept across resumes |
| `--group <NAME>` | Add the initial TUI session to an existing [consumer group](/docs/messaging/topics/#consumer-groups) to take work (repeatable). Memberships persist across resumes. Startup fails if the group does not exist |
| `--autopilot` | Engage [autopilot](/docs/autopilot/) in the session Caudra starts with. With `-p`, a `/goal <condition>` prompt becomes the goal autopilot owns. `/reload` and `/cd` keep the engagement and its budget. Refused by `caudra acp` |
| `--allowed-tools <LIST>` | Comma-separated allow list (PascalCase or snake_case). Alias: `--allowedTools`. See [Tool name lists](#tool-name-lists) |
| `--disallowed-tools <LIST>` | Comma-separated deny list. Alias: `--disallowedTools` |
| `--system-prompt-profile <NAME>` | Select a profile from the user `system-prompts` config directory. Cannot be combined with `--system-prompt`. See [System Prompt Profiles](/docs/system-prompts/) |
| `--max-turns <N>` | Cap agent turns |
| `--session-id <ID>` | ID of the new session (SDK). With `--continue` or `--session`, it names the copy that `--fork-session` makes, and another ID is refused without that flag |
| `--fork-session` | With `--continue` or `--session`, copy that session into a new one and go on there (SDK) |
| `--system-prompt <TEXT>` | Replace the system prompt in `--print` and SDK mode |
| `--append-system-prompt <TEXT>` | Append to the built-in system prompt in `--print` and SDK mode |
| `--json-schema <FILE\|JSON>` | Hold the final answer to a [JSON Schema](/docs/headless/structured/#schemas). Needs a [provider that takes one](/docs/headless/structured/#provider-support) |
| `--effort <LEVEL>` | Reasoning effort for this run: `none`, `minimal`, `low`, `medium`, `high`, `xhigh`, or `max`. See [Effort and thinking](/docs/headless/structured/#effort-and-thinking) |
| `--thinking <SETTING>` | Thinking for this run: an effort level, a budget in tokens, `adaptive`, `enabled`, or `disabled` |
| `--bare` | With `--print`, send one request without tools or a session. See [Bare mode](/docs/headless/structured/#bare-mode) |
| `--include-reasoning` | With `--bare`, add the provider's reasoning summary to the JSON result |
| `--dry-run` | With `--bare`, print the request body and send nothing |
| `--permission-mode <MODE>` | SDK: `default`, `auto`, `acceptEdits`, `plan`, or `bypassPermissions`. See [Permission modes (SDK)](#permission-modes-sdk) |
| `--include-partial-messages` | Stream partial deltas in SDK mode |

Caudra accepts these Claude Code flags for compatibility and ignores them. Only SDK mode prints `warning: --<flag> is accepted but ignored`.

| Argument | Ignored flags |
|----------|---------------|
| None | `--strict-mcp-config`, `--include-hook-events` |
| One value | `--permission-prompt-tool`, `--fallback-model`, `--settings`, `--setting-sources`, `--add-dir`, `--mcp-config`, `--tools`, `--betas`, `--max-budget-usd`, `--thinking-display` |

### Tool name lists

`--allowed-tools` and `--disallowed-tools` take built-in tool names in PascalCase (`FileRead,FileEdit,Shell`) or snake_case (`file_read,file_edit,shell`).

- Caudra converts PascalCase to snake_case and checks the result against the built-in tool names. An unknown name fails with the complete list of valid names.
- A tool that a Lua plugin registers matches by its exact name, and only while plugins run.
- MCP names keep their exact spelling: `github.create_issue` for one tool, `github.*` for a server.
- Once `--allowed-tools` is set, the model sees only the MCP tools it names. A list of built-in names alone turns every MCP tool off.
- The persistent form of the deny list is `agent.disabled_tools`, described in [Disabling tools](/docs/tools/#disabling-tools).

### Permission modes (SDK)

`--permission-mode` sets the permission mode of an SDK run.

| Mode | Effect |
|------|--------|
| `default` | Normal permission prompts |
| `auto` | Same as `--auto` |
| `acceptEdits` | Accepted for Claude Code compatibility. Same as `default` |
| `plan` | Plan mode. The plan is saved under `projects/<project-id>/plans/` in the state directory. See [SDK mode](/docs/headless/sdk/) |
| `bypassPermissions` | Same as `--yolo` |

- `--permission-mode` takes precedence over `--yolo` or `--auto`.
- An unknown mode prints `warning: unknown permission mode '<MODE>', using default` and falls back to `default`.

### Shell host configuration

On Unix, shell commands run in an absolute Bash path with `--noprofile --norc -c`. Caudra does not search `PATH` for the shell and does not source login files, `.bashrc`, `BASH_ENV`, or `ENV`.

By default, commands inherit only the host variables listed below. Caudra also sets `NO_COLOR` and `CLICOLOR`.

| Variables | Notes |
|-----------|-------|
| `PATH`, `HOME`, `USER`, `LOGNAME`, `TMPDIR`, `TMP`, `TEMP`, `LANG`, `LC_ALL`, `TERM` | |
| `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY` | Uppercase and lowercase, with any credentials in their URLs |
| `HERDR_ENV`, `HERDR_PANE_ID`, `HERDR_TAB_ID`, `HERDR_WORKSPACE_ID`, `HERDR_SOCKET_PATH`, `HERDR_BIN_PATH` | So a command sees the [Herdr pane](/docs/worktrees/#herdr-integration) Caudra runs in |
| `ORCA_PANE_KEY`, `ORCA_TAB_ID`, `ORCA_WORKTREE_ID`, `ORCA_WORKSPACE_ID`, `ORCA_TERMINAL_HANDLE`, `ORCA_USER_DATA_PATH`, `ORCA_CLI_COMMAND`, `ORCA_CLI_BIN_DIR`, `ORCA_REMOTE_CLI_BIN_DIR`, `ORCA_RELAY_DIR`, `ORCA_RELAY_NODE_PATH`, `ORCA_RELAY_SOCKET_PATH` | So a command sees the [Orca terminal](/docs/worktrees/#orca-integration) Caudra runs in. Orca's hook and launch tokens and its cloud credentials are not forwarded |
| `ComSpec`, `SystemRoot`, `WINDIR` | Windows only |
| `NO_COLOR=1`, `CLICOLOR=0` | Always set, so tools that honor them print no color codes. An explicit flag such as `--color=always` still wins |

To pass other host variables, see [Forwarding more variables](#forwarding-more-variables).

`WORKCELL_BASH_EXECUTABLE` in Caudra's environment selects the Bash executable. It is host configuration, not a model tool argument or a Caudra CLI flag.

```bash
WORKCELL_BASH_EXECUTABLE=/usr/bin/bash caudra
```

- The value must be an absolute path. It wins over the same variable set when Caudra was built.
- With neither set, Caudra tries `/bin/bash`, then `/usr/bin/bash`.
- An empty, relative, missing, or invalid value fails instead of falling back.
- When the Bash executable changes or disappears while Caudra runs, shell commands fail until you restart Caudra.

| Message | What to do |
|---------|------------|
| `No trusted Bash executable is available; set host WORKCELL_BASH_EXECUTABLE to an absolute Bash path` | Set `WORKCELL_BASH_EXECUTABLE` to an absolute Bash path |
| `The bound Bash executable changed or disappeared; rebuild the shell tool group and prepare again` | Restart Caudra |

A predictable shell startup is not a sandbox. See [Shell parsing](/docs/permissions/shell/) for authorization limits.

### Forwarding more variables

Run `/env` to see the variables available to Caudra and choose which ones reach shell commands. In the [web UI](/docs/serve/node-settings/#node-env-and-secrets), open `Variables` on the hub or `Variables and secrets` on a linked machine. The settings live in the global `caudra.toml`:

```toml
[agent.shell_env]
pass = ["DOCKER_HOST", "SSH_AUTH_SOCK", "AWS_*"]
set = { AWS_PROFILE = "readonly", AGENT_TOKEN = "{env:CAUDRA_AGENT_TOKEN}" }
```

| Key | Effect |
|-----|--------|
| `pass` | Forward host variables by exact name or by a `NAME_*` prefix. An unset name is skipped. A bare `*` is refused, because the host environment holds your provider keys |
| `set` | Give a command a value of its own, such as a different Docker host or AWS profile from your terminal. `{env:NAME}` reads a value from Caudra's environment or the global `.env`, and `{file:PATH}` reads one from a file, which keeps a secret out of `caudra.toml`. See [Values from files](/docs/configuration/#values-from-files) |

- `set` wins over `pass`. Both, and this machine's own secrets, win over a variable a [hub lends](/docs/secrets/#secrets-from-the-hub), so the machine's own value of a name is the one commands get. A lent variable wins over the variables in [Shell host configuration](#shell-host-configuration). `NO_COLOR` and `CLICOLOR` are always set last.
- `/env` lists lent variables under `Lent by hub`, read-only.
- Names that decide how Bash starts, such as `BASH_ENV`, `ENV`, `IFS`, `PS4`, and `PWD`, are refused, and so is a prefix that would match one.
- Values for `pass` come from the environment Caudra started with and the global `.env`. A project `.env` never supplies one, so a repository cannot choose the value of a variable you forward. Tools in the repository can still read its `.env` file themselves.
- Only the global file may hold this table. A project `.caudra/caudra.toml` that holds it fails to load.
- A change applies from the next shell command, with no restart.
- The commands [pstack's scripts](/docs/code/#pstack-scripts) run, such as `git` and `gh`, get the same environment.
- Docker contexts work without forwarding: `docker context use` stores the choice under `~/.docker`, and `HOME` is forwarded.

The `execution_environment` tool lists the forwarded names without their values, so the agent can tell you when a command needs a variable you have not forwarded. When a command needs a token, the agent can ask for it on a private card instead. See [Secrets](/docs/secrets/).

### Network proxies

Caudra sends its own requests through the proxy that `HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY`, and `NO_PROXY` name. This covers model providers and their sign-in, [MCP servers](/docs/mcp/), [decision endpoints](/docs/providers/#decision-endpoints), telemetry, update checks and downloads, [model list](/docs/providers/#model-list) checks, the web tools, [integrations](/docs/integrations/), and Lua's `caudra.net`.

- An `https://` endpoint uses `HTTPS_PROXY`, and an `http://` endpoint uses `HTTP_PROXY`. Either falls back to `ALL_PROXY`. The uppercase name wins over the lowercase one, and an empty value counts as unset.
- `NO_PROXY` lists hosts, domains, and address ranges, separated by commas, that Caudra reaches directly.
- A numeric loopback address such as `127.0.0.1` or `[::1]` is always reached directly. A name such as `localhost` follows the variables.
- The values come from the environment Caudra started with and the global `.env`. A project `.env` never supplies them, so a repository cannot send Caudra's traffic through a proxy of its choosing. Shell commands still receive the variables listed in [Shell host configuration](#shell-host-configuration).
- An unreadable proxy URL is ignored with a warning in the log, and those requests connect directly.
- A plain `http://` endpoint, such as a decision endpoint with `allow_http = true`, sends its requests and any bearer key to the proxy unencrypted.

## Subcommands

[CLI subcommands](/docs/cli/subcommands/) covers `caudra auth`, `models`, `batch`, `mcp`, `update`, `serve`, `link`, `node`, `connect`, `config`, `storage`, `usage`, and the rest. [Permission rules from the shell](/docs/cli/permissions/) covers `caudra permissions`.

`caudra update`, `caudra rollback`, `caudra logs`, `caudra config`, and `caudra open` work even with a broken `caudra.toml`. `caudra update` uses `auto` if it cannot read the global `ui.update_channel`.

## Everyday examples

These commands start sessions, list models, sign in, and inspect tools.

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

For JSON and stream-json output, stdin prompts, and SDK wire mode, see [Headless Mode](/docs/headless/).
