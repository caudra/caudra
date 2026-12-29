---
title: "CLI subcommands"
description: "Subcommands for auth, models, batches, MCP, updates, the server, nodes, config, storage, usage, and more."
---

## caudra decisions

`caudra decisions` manages [decision endpoints](/docs/providers/#decision-endpoints) and the decision log without starting an agent.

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

| Command | Action |
|---------|--------|
| `list` | List `providers.toml` endpoints by protocol, model, host, and key source. Mark the active endpoint. Invalid tables show `(invalid)` for the host |
| `use <NAME>` | Validate the endpoint and report errors. Save the choice globally. Running processes switch on restart |
| `use off` | Turn decisions off |
| `test [NAME]` | Ask the named or active endpoint to confirm a true sentence. Print model, latency, and probability. Report connection failures, rejected keys, or invalid decisions |
| `rename <FROM> <TO>` | Rename the endpoint table, saved key, and recorded spend. The active endpoint stays active. Refuses duplicate names and endpoints borrowed from a managing hub. Nodes borrowing this endpoint keep it under its new name |
| `status` | Show effective settings and the active `endpoint` without contacting it. Reachability is `not_probed` |
| `stats [--feature <NAME>]` | Print JSON with counts, errors, latency percentiles, and labelled agreement, using the configured thresholds. `acted_count` counts the rows whose effect is not `none`, and `last_timestamp` is the newest row's time in epoch seconds |
| `export [--feature <NAME>]` | Write JSONL with only labelled questions, in laya-evals format, to stdout |
| `purge --yes` | Delete decisions and labels from `caudra.db`, preserving sessions, messages, and shell runs used for ETAs. Deleted data can remain recoverable in the database, logs, and backups |

`list` shows one of these key sources for each endpoint:

| Key source | Meaning |
|------------|---------|
| `saved` | A key that login saved |
| `env:NAME` | An `api_key` of one whole `{env:NAME}`, or a preset's variable |
| `config` | Any other `api_key` |
| `none` | No key |

Log feature names for `--feature` are `permission`, `auto`, `shell_effect`, `content`, `skill_suggestions`, `code_suggestions`, `goal`, `subagent_routing`, `question_tool_nudge`, `memory_nudge`, `memory_placement`, `todo_nudge`, `memory_search`, `history_search`, `memory_recall`, `memory_duplicates`, `compaction_retention`, `output_pointers`, `source_code_context`, and `code`. Some differ from the configuration keys.

- `status`, `stats`, `export`, and `purge` do not turn logging on or create a database. With no database, `stats` is empty and `export` writes nothing.
- All `caudra decisions` commands require local persistent storage and reject `--ephemeral`.
- Labels are partial evidence, not a complete evaluation dataset. Tool-search actual-use labels and shell-effect observed-filesystem labels are not collected.
- Effect fields are a partial action record. A value of `none` does not prove that no advice or routing was applied.
- Redaction is best effort. Review exported states and question text before sharing them.

See [decision engine advice](/docs/permissions/auto-mode/#decision-engine-advice) and [configuration](/docs/configuration/#decisions).

## caudra embeddings

`caudra embeddings` manages [embedding endpoints](/docs/providers/#embedding-endpoints) without starting an agent.

```bash
caudra embeddings list
caudra embeddings use gemini
caudra embeddings use off
caudra embeddings test [name]
caudra embeddings rename gemini vectors
```

| Command | Action |
|---------|--------|
| `list` | List `providers.toml` endpoints by model, vector width, host, and key source. Mark the active endpoint |
| `use <NAME>` | Check the endpoint and make it active |
| `use off` | Leave no endpoint active |
| `test [NAME]` | Embed one word with the named or active endpoint. Print vector width and latency. Report connection failures, rejected keys, or missing vectors |
| `rename <FROM> <TO>` | Rename an endpoint as `caudra decisions rename` does |

## `caudra auth`

`caudra auth` signs in to providers, decision endpoints, embedding endpoints, and image backends.

```bash
caudra auth login [provider] [--name NAME] [--method oauth|api-key|import] [--hostname HOST]
caudra auth login --decision [typesafe|openai|google|custom|<name>]
caudra auth login --embedding [openai|gemini|mistral|voyage|jina|ollama|custom|<name>]
caudra auth login --image [backend|<name>]
caudra auth logout <provider> [NAME|--all]
caudra auth logout --decision <name>
caudra auth logout --embedding <name>
caudra auth logout --image <backend>
caudra auth status [--refresh]
caudra auth use <provider> <NAME|auto>
caudra auth rename <provider> <FROM> <TO>
```

| Command | Action |
|---------|--------|
| `login [PROVIDER]` | [Add or refresh a provider account](/docs/accounts/#add-an-account). Omit the provider to open the picker, which also creates custom providers. Caudra saves keys and sign-ins in the [state directory](/docs/configuration/#directory-layout) and plan or base URL choices in `providers.toml` |
| `logout <PROVIDER> [NAME]` | Sign out of one account. Omit the name for a single signed-in account. Use `--all` instead of a name to sign out of all accounts at that provider |
| `status` | Show each provider's selection and each account's kind and quota. `--refresh` asks each subscription for its quota first |
| `use <PROVIDER> <NAME\|auto>` | Pin an account, or turn Auto on |
| `rename <PROVIDER> <FROM> <TO>` | Rename an account |

| `login` flag | Effect |
|--------------|--------|
| `--name <NAME>` | The name to save the account under. Without it, a terminal asks whether to add an account or update an existing one |
| `--method <oauth\|api-key\|import>` | `oauth` or `api-key` for Anthropic, OpenAI, and xAI. `oauth` or `import` for `copilot` and `copilot-enterprise` |
| `--hostname <HOST>` | The GitHub Enterprise host for `copilot-enterprise` |
| `--decision` | Set up a decision endpoint instead of a chat provider |
| `--embedding` | Set up an embedding endpoint instead of a chat provider |
| `--image` | Save an [image backend](/docs/providers/#image-endpoints) key. `logout --image` removes it. Subscription backends use chat sign-in |

### Chat providers

For Anthropic, OpenAI, and xAI, `caudra auth login` offers subscription OAuth or an API key in the picker. Naming the provider defaults to OAuth.

| Provider | Sign-in |
|----------|---------|
| Anthropic | Before opening the browser, Caudra explains that Anthropic's terms limit Pro and Max subscriptions to official clients |
| OpenAI | OAuth uses device authorization |
| xAI | OAuth uses the browser or a device code, as in the Grok CLI |
| `copilot`, `copilot-enterprise` | GitHub device code. `--method import` copies a token from `gh`, the Copilot editor plugin, or the system keyring |
| Others | An API key, and a plan when more than one plan exists |

- `--method api-key` stores a key instead of signing in with OAuth. Key prompts hide what you type.
- `copilot-enterprise` requires `--hostname company.ghe.com` or a prompt answer. `company` expands to `company.ghe.com`. Without a terminal, omitting `--hostname` fails. See [Copilot Enterprise](/docs/providers/#copilot-enterprise).
- Signing out of one Copilot provider leaves the other signed in.
- The TUI's `/login` offers the same choices for Anthropic, OpenAI, and xAI. Both Copilot providers start GitHub sign-in directly. For existing accounts, `/login` first asks whether to add one or sign in again.
- `caudra auth status` distinguishes saved OAuth, API keys, Copilot tokens with enterprise hosts, environment keys, configured endpoints, and signed-out accounts. `Decision endpoints` and `Embedding endpoints` list key sources and mark active endpoints with `●`.

### Decision and embedding endpoints

`login --decision` sets up a [decision endpoint](/docs/providers/#decision-endpoints), and `login --embedding` an [embedding endpoint](/docs/providers/#embedding-endpoints).

| | `--decision` | `--embedding` |
|---|---|---|
| Presets | `typesafe`, `openai`, `google` | `openai`, `gemini`, `mistral`, `voyage`, `jina`, `ollama` |
| `custom` asks for | A name, protocol, base URL, and model | A name, base URL, model, and optional vector width |
| Table written | `[decisions.<name>]` | `[embeddings.<name>]` |
| Makes a new endpoint active | Always | When no other endpoint is active |
| `logout` with the flag and endpoint name | Delete key and table. Turn decisions off if active | Delete key and table |

- A configured name replaces that endpoint's key.
- `login --decision` without a name shows the decision menu, which the plain `login` menu also lists.
- Before it saves plain HTTP to a non-loopback host, `login --decision` asks for confirmation and sets `allow_http = true`.
- The command reads the key without showing it and saves it under the state directory.
- A key typed as a `{env:NAME}` or `{file:PATH}` reference goes into the table as `api_key` instead.
- An empty key keeps the saved one, or falls back to the table's `api_key` and then to the preset's variable, such as `OPENAI_API_KEY`.

## `caudra models`

`caudra models` lists models and shows which model each job uses.

```bash
caudra models
caudra models --jobs
caudra models --jobs --model anthropic/claude-sonnet-4-6
caudra models refresh
```

| Command | Output |
|---------|--------|
| `caudra models` | Stream built-in, discovered, and catalog models, one spec per line, optionally followed by a `Small`, `Fast`, or `Best` supply marker. Discovery warnings go to stderr |
| `caudra models --jobs` | Show `Job`, `Binding`, and `Resolved` for `Chat`, `Plan`, `Subagent`, `Compact`, `Title`, `Goal`, `Extract`, `Memory`, `Autopilot`, `Fast`, and `Best` |
| `caudra models refresh` | Checks for a newer [model list](/docs/providers/#model-list) now, even when automatic refresh is off |

- Pass `--model` before or after `models` to resolve jobs against that model. Otherwise `--jobs` uses the saved, configured, or detected model.
- `--jobs` uses configuration and local metadata without querying every provider. See [Providers](/docs/providers/#model-jobs) for bindings, defaults, and markers.

### `caudra models speed`

`caudra models speed` shows measured inference speeds, one row per endpoint.

```bash
caudra models speed [--json]
caudra models speed reset <ENDPOINT_ID>
caudra models speed reset --all
```

| Column or mark | Meaning |
|----------------|---------|
| `PREFILL tok/s`, `DECODE tok/s` | Estimated tokens per second at the reference context (median recent prompt size for measured endpoints) |
| `TTFT` | Estimated time to the first token for an uncached prompt of that size, after the typical hidden reasoning |
| `0.20s (0.11–0.38)` | The range in parentheses is the value's 80% confidence interval, which narrows as responses arrive |
| `SPREAD` | 10th and 90th percentiles of recent total response times relative to predictions, excluding responses with initial reasoning. `--json` adds `reasoning_spread` for those responses. Neither range guarantees future performance |
| `prior` | The estimate comes from comparable endpoints |
| `buffered` | Recent responses arrived in batches instead of streaming |
| `(decision)` | A [decision endpoint](/docs/providers/#decision-endpoints). Its replies arrive whole, so its decode rate shows `-` and its TTFT is the time to the whole reply |

`--json` names each row's `kind` and whether it `decodes`. `reset` deletes the measurements of the endpoint whose ID the table shows, or of every endpoint with `--all`.

## `caudra batch`

`caudra batch` sends each row of a JSONL file to a model as one request without tools, and writes the answers as JSONL. Run the same command again to continue a stopped batch.

```bash
caudra batch items.jsonl -o answers.jsonl -m openai/gpt-6.3-astra --json-schema schema.json --concurrency 8
```

See [Structured answers](/docs/headless/structured/#caudra-batch) for the rows, the options, and the exit codes.

## `caudra mcp`

`caudra mcp` signs in to HTTP MCP servers with OAuth.

```bash
caudra mcp auth <server>     # OAuth for an HTTP MCP server
caudra mcp logout <server>   # drop stored tokens
```

Server names come from your [MCP config](/docs/mcp/). On a machine without a browser, `auth` prints a URL you open elsewhere and paste back.

## `caudra update` / `caudra rollback`

`caudra update` installs the newest release of its channel, and `caudra rollback` restores the binary it replaced.

```bash
caudra update
caudra update --channel stable
caudra update --channel preview
caudra update --show-script
caudra rollback
```

| Flag | Effect |
|------|--------|
| `--channel <auto\|stable\|preview>` | Override global `ui.update_channel`. Missing or broken config defaults to `auto` |
| `--show-script` | Print the checksum-verified installer and ask before updating. On Windows, show the PowerShell installer for reference and install the release in place without running it |
| `-y` | Answer yes to the `--show-script` question |
| `--rollback` | Windows only. Restore the previous version, as `caudra rollback` does |

| Channel | Follows |
|---------|---------|
| `auto` | Stable builds follow stable releases. Preview builds follow both until you install a final release |
| `stable` | Stable releases. Never selects a prerelease |
| `preview` | Previews of future versions as well as stable releases |

- `update` checks GitHub directly, even when background update checks are off. It loads no project settings.
- `update` names the release and installs it without asking. A progress bar shows the download size, speed, and time left. Updates never downgrade.
- The UI notice names the channel when it offers an update.
- The CLI, UI, and installer send `GITHUB_TOKEN` to GitHub's API, falling back to `GH_TOKEN` if empty or unset. This avoids unauthenticated rate limits on shared IP addresses.
- Caudra checks the archive against the release SHA-256 manifest before it saves the previous binary and its license bundle for `caudra rollback`. Checksums detect corruption relative to the published manifest. They do not protect against a compromised release publisher.
- Rollback does not undo changes to session data or configuration.
- If you installed Caudra with Nix, Homebrew, or Cargo, use that package manager to update or roll back.
- In the TUI, `/update` restarts Caudra on the same tabs unless you started it with `--ephemeral`.

| Platform | Install |
|----------|---------|
| Unix | When the installation directory is not writable, the installer runs through `sudo`, which may ask for your password. `CAUDRA_INSTALL_DIR` overrides the destination |
| Windows | Caudra replaces the running `caudra.exe` in place. You need write access to the installation directory and its license bundle. Leave `CAUDRA_INSTALL_DIR` unset, or point it at the directory that contains the running binary |

Patch releases, such as 0.2.1 after 0.2.0, never upgrade session data or configuration. You can update and roll back freely between patches of one minor version, and different patches of it can run at the same time.

A minor release, such as 0.3.0, may upgrade them. Its release notes then say so, name the backup it saves, and name the versions that can no longer read the upgraded data. Previews upgrade data whenever they need to, so returning from a preview to a stable release means restoring that backup.

## `caudra acp`

`caudra acp` starts an [ACP](/docs/acp/) server on stdio for editors such as Zed.

```bash
caudra acp
caudra acp -m anthropic/claude-sonnet-4-6
caudra acp --yolo
caudra acp --login
caudra --ephemeral acp
```

| Flag | Effect |
|------|--------|
| `-m`, `--model <SPEC>` | Select the model before or after `acp` |
| `--login` | Sign in as `caudra auth login` does and exit instead of serving. Editors run this for [terminal sign-in](/docs/acp/#authentication) |

The global flags `--yolo`, `--auto`, `--account`, `--ephemeral`, `--no-snapshots`, `--no-plugins`, `--no-rtk`, `--allowed-tools`, and `--disallowed-tools` work before or after `acp`. `--autopilot` fails with `--autopilot cannot be used with acp`.

## `caudra mobile setup`

`caudra mobile setup` configures this computer for [Caudra Mobile](/docs/mobile/#pair-a-server) and prints a pairing code. It can install a login service and restart the server.

| Flag | Effect |
|------|--------|
| `--lan <IP>` | Listen on this trusted network address instead of using Connect for HTTPS |
| `--yes` | Accept every change, including the restart and the login service |

- Only Connect waits for a valid certificate. `--yes` chooses Connect unless you pass `--lan`.
- If you decline Connect without specifying `--lan`, or give a loopback address, setup stops with `A phone cannot reach this computer through loopback. On a trusted network, run caudra mobile setup --lan IP with the computer's LAN address, or run setup again and choose Connect.`
- After pairing, send a test notification from `Settings`. It appears shortly after the push service accepts it.

## `caudra serve`

`caudra serve` starts your [web server](/docs/serve/) on loopback, prints `Caudra server ready`, then prints a sign-in link. It serves the [web UI](/docs/serve/web-ui/).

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

| Flag | Effect |
|------|--------|
| `--port <PORT>` | Defaults to `22837`, or `22838` in debug builds. `0` picks any free port |
| `--bind <IP>` | Listen on `::1`, a local IP, or all addresses (`0.0.0.0` or `::`). Beyond loopback, the server prints [device sign-in links](/docs/serve/sign-in/#another-device) for each reachable address |
| `--replace` | Stop the running server and start in its place |
| `--no-open` | Keep the browser closed. On a desktop, the server otherwise opens the sign-in link in your browser |
| `--no-startup-link` | Start without creating a sign-in link, opening a browser, or enabling terminal keys |

| Command | Action |
|---------|--------|
| `restart [--migrate]` | [Restart](/docs/serve/#restarting) the server and print its new process ID and version. If a [database migration](/docs/serve/#database-migration-on-restart) needs to stop idle hosts, confirm in the terminal or pass `--migrate` to consent in advance |
| `sessions` | [List, start, stop, or restart local session hosts](#caudra-serve-sessions) |
| `firewall` | [Manage the hub's firewall profiles](#caudra-serve-firewall) and the machines that get them |
| `pair` | Print a device sign-in link. In a terminal, wait for sign-in. `--interface <NAME\|IP>` selects one interface without asking, such as `tailscale0` or `100.64.0.2`. Incompatible with `--node` |
| `pair --node` | Print a command that pairs another Caudra process with the server |
| `nodes list` | List the paired processes with the scopes the server grants each |
| `nodes grant <ID> <SCOPE>...` | Replace [scopes](/docs/serve/nodes/#node-scopes). `--none` removes all scopes without unpairing |
| `nodes remove <ID>` | Disconnect and forget the process until it pairs again |
| `nodes revoke <ID>` | Disconnect and permanently refuse the process, even with a new invitation |
| `install` | Replace the running server with a [login service](/docs/serve/#start-at-login), after asking. `--yes` skips the question. `--bind <IP>` and `--port <PORT>` after `install` set the service address |
| `uninstall` | Stop and remove the login service. On Linux and macOS, ask separately whether to keep [terminals](/docs/serve/terminals/) and [session hosts](/docs/serve/#stopping) running |

- In a terminal on Linux and macOS, the [keys](/docs/serve/#start-the-server) `o`, `p`, `r`, and `q` open a fresh link, sign in another device, restart, and stop.
- While a server runs, another `caudra serve` prints a fresh sign-in link for that server and its process ID, opens the link on a desktop, and exits with code 0, or 2 when the two versions differ.
- [Linked processes](/docs/serve/nodes/) describes the `nodes` commands.

Pairing omits `mail:control`, which lets the server change session subscriptions and groups on the [`Agents and topics` page](/docs/messaging/web/#change-memberships). Include all scopes to keep:

```bash
caudra serve nodes grant <id> sessions workbench terminal browser mail mail:wake memory mail:control
```

The login service runs with `--no-startup-link`. Run `caudra serve` for a sign-in link on this machine, or `caudra serve pair` for another device.

- The installer copies `PATH` and, when set, `CAUDRA_NAMESPACE`, `XDG_STATE_HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, and `XDG_CACHE_HOME` into the service.
- The service does not read shell startup files. Keep API keys in [Caudra secrets](/docs/secrets/) or use `caudra auth login`.

### `caudra serve sessions`

`caudra serve sessions` manages [session hosts](/docs/serve/#session-hosts) in this state directory on Linux and macOS. You can list and stop hosts without a running server. Start and restart require Serve.

| Command | Action |
|---|---|
| `list` | Show running local hosts and their builds. Mark hosts that do not answer as `unavailable` |
| `start <ID>` | Start a host for a saved local session that no process owns |
| `stop <ID>` | Save an idle session and stop its host. Reopening or reloading the chat starts it again |
| `restart <ID>` | Reload an idle session in a new host with the current binary |
| `stop <ID> --force` | Stop a session's host even while it works. This [cancels that work](/docs/serve/#update-session-hosts) |
| `restart <ID> --force` | Restart a session's host even while it works. This cancels that work |
| `stop --idle` | Stop all idle hosts and report busy ones |
| `restart --idle` | Restart all idle hosts and report busy ones |

### `caudra serve firewall`

`caudra serve firewall` manages [hub firewall profiles](/docs/computers/#hub-firewall-profiles) through the running server. Name a profile by the name or ID that `list` prints, and a machine by its label or node ID from `caudra serve nodes list`, or `self` for the hub.

```bash
caudra serve firewall create packages --policy github@1+development@1
caudra serve firewall assign packages <node>...
caudra serve firewall list
```

| Command | Action |
|---|---|
| `list` | Show each hub profile with the machines that hold it and whether each applied it. `--json` prints the hub's listing |
| `show <PROFILE>` | Show a profile's presets, rules, and the computers each machine applied it to, marking those that need a review. `--json` prints it as JSON |
| `create <NAME>` | Add a profile. `--all` gives it to the hub and every machine it manages, including ones it manages later |
| `edit <PROFILE>` | Rename a profile with `--name` or replace its rules. Every machine that holds it applies the change. Rules that let computers reach more list those computers first and ask to save. Outside a terminal, add `--confirm` |
| `review <PROFILE>` | List the computers whose machines kept a profile's old rules because nobody reviewed them, then save so they take the new rules. Outside a terminal, add `--confirm` |
| `assign <PROFILE> <NODE>...` | Give a profile to machines. `--all` gives it to every machine instead |
| `withdraw <PROFILE> <NODE>...` | Take a profile off machines, which keep its rules as a detached profile. `--all` stops giving it to every machine, and only the machines it was assigned to by name keep it |
| `remove <PROFILE>` | Delete a profile. Machines that held it keep its rules as a detached profile |
| `import <NODE>:<NAME>` | Move a machine's own profile to the hub, which gives it back to that machine. Its computers keep the same access. `--name NEW` names it on the hub, as when the hub already has a profile of that name |

`assign` and `import` exit with status 1 when a machine refuses the profile. After a refused `import`, the hub keeps the profile and the machine keeps its own.

`create` and `edit` take `--policy` as [`caudra computer firewall`](#computer-firewalls) does, or `--policy-file <PATH>` with a JSON policy. A profile made from presets keeps their names.

## `caudra open`

`caudra open` opens each file in a [web UI](/docs/serve/terminals/) tab at the optional line and column.

```bash
caudra open src/lib.rs
caudra open src/lib.rs:42 README.md:10:3
```

Paths are relative to the working directory. Missing files, non-files, and running outside a [web UI terminal](/docs/serve/terminals/#open-files-from-a-terminal) exit with code 1.

## `caudra link`

`caudra link` pairs this machine with a hub, then serves the paired hubs as [`caudra node`](#caudra-node) does. It also lists, checks, and forgets paired hubs.

```bash
caudra link '<url>' --label box [--no-manage] [--pair-only]
caudra link
caudra link list
caudra link status [<hub>]
caudra link manage <hub>
caudra link manage --none
caudra link limits [--root <dir>]... [--allow-new-sessions <bool>] [--max-permission-mode <mode>] [--service <service>]... [--no-services] [--reset]
caudra link remove <hub>
caudra link reset-key [--yes]
caudra link whoami [--json]
```

| Command | Action |
|---------|--------|
| `link <URL>` | Use an invitation from `caudra serve pair --node`. Expired or used invitations exit with code 1 unless already paired |
| `link`, `link list` | List paired hub ids, labels, URLs, and management status |
| `link status [HUB]` | Show hub labels, management status, and timestamped state: `paired`, `pending`, `expired`, `revoked`, or `removed` |
| `link manage <HUB>` | Choose a managing hub by id or label |
| `link manage --none` | Stop every hub from managing this machine |
| `link limits` | Print or change this machine's own [link limits](/docs/serve/nodes/#link-limits) while no hub manages it |
| `link remove <HUB>` | Forget a hub by id or label. `caudra node` disconnects and stops reconnecting |
| `link reset-key` | Replace the link key and forget all hubs. `--yes` skips confirmation. Exits with code 1 if Caudra is using the key |
| `link whoami` | Print this machine's node id, or `{"node_id": "…"}` with `--json`. Exits with code 1 without a link key |

| `link <URL>` flag | Effect |
|------|--------|
| `--label <NAME>` | Name the hub. Defaults to its host and port |
| `--no-manage` | Prevent [management](/docs/serve/nodes/#manage-a-node) by this hub. Otherwise it manages the machine if no other hub does |
| `--pair-only` | Exit after pairing |

| `link limits` flag | Effect |
|------|--------|
| `--root <DIR>` | Allow sessions, files, terminals, and browser file URLs under this directory. Repeatable |
| `--allow-new-sessions <BOOL>` | Allow or forbid new sessions here |
| `--max-permission-mode <ask\|auto\|yolo>` | Cap the permission mode of hub sessions |
| `--service <SERVICE>` | Allow `workbench`, `terminal`, `browser`, `mail`, or `memory`. Repeatable |
| `--no-services` | Block all services. Incompatible with `--service` |
| `--reset` | Restore defaults before applying the specified limits |

- A managing hub can add MCP servers whose commands run on this machine as your user.
- After `reset-key`, use fresh invitations. Hubs still trust the old key. If compromised, revoke this machine on each hub.

See [Run a node](/docs/serve/nodes/#run-a-node).

## `caudra node`

`caudra node` serves this machine's sessions, projects, files, terminals, and browser to the hubs it paired with, inside its [link limits](/docs/serve/nodes/#link-limits), and prints `Caudra node ready`.

```bash
caudra node
caudra node --root ~/projects --root ~/notes
caudra node --hub box
caudra node --name build-box
caudra node --invitation-file /run/invitation --name build-box --root ~/projects
caudra node restart
caudra node --forward-computer <hub-id>:<computer-id>
caudra node ask [--directory <dir> | --session <id>] [--model <model>] [--allow-changes] <prompt>
caudra node install [--root <dir>]... [--hub <hub>]... [--name <name>] [--yes]
caudra node uninstall
```

| Flag | Effect |
|------|--------|
| `--root <DIR>` | Override the machine's link roots for this run. Repeatable. Defaults to the current directory |
| `--hub <HUB>` | Select a paired hub by id or label. Repeatable. Overrides `[link] hubs`. Without either, connect to all paired hubs that have not revoked this node |
| `--name <NAME>` | Set the initial name until renamed on the hub. Defaults to the host name. Use 1 to 64 characters, no control characters, and at least one non-space character. Invalid names exit with code 2 |
| `--invitation-file <FILE>` | Pair first using the URL in this file unless already paired. Pairing failure exits with code 1 |
| `--forward-computer <HUB_ID>:<COMPUTER_ID>` | Let this hub run [sessions in this computer](/docs/computers/sessions/#sessions-on-a-linked-machine). Repeatable |

| Command | Action |
|---------|--------|
| `restart` | On Linux and macOS, [restart](/docs/serve/nodes/#restart-a-node) this state directory's node from its possibly updated binary. Print process ID and version. Exits with code 1 if absent or refused |
| `ask` | Inside a computer that runs Caudra, [ask its agent for a turn](/docs/computers/sessions/#ask-from-inside-the-computer) |
| `install` | Replace the running node with a [login service](/docs/serve/nodes/#start-a-node-at-login) that runs `caudra node` in the current directory, after asking. `--yes` skips the question. `--root`, `--hub`, and `--name` after `install` are kept in the service. The installer copies `PATH` and the same variables as [`caudra serve install`](#caudra-serve) |
| `uninstall` | Stop and remove the service. On Linux and macOS, ask whether to keep the node's terminals running |

- In a terminal on Linux and macOS, the [keys](/docs/serve/nodes/#run-a-node) `r`, `p`, `o`, `s`, and `q` restart the node, pause or resume its links, open its page on its hub, print link status, and stop it.
- The node also runs without a terminal.
- The node reconnects after a lost link. It runs until stopped or until every paired hub revokes it or is removed.
- Before connecting, the node exits with code 1 for no remaining hubs, an unknown `--hub`, or non-private link storage.

See [Run a node](/docs/serve/nodes/#run-a-node).

## `caudra connect`

`caudra connect` makes this machine's server reachable from anywhere through a relay. [Caudra Connect](/docs/connect/) describes setup, locations, and rotation.

```bash
caudra connect [--location <LOCATION>] [--yes]
caudra connect status
caudra connect disable
caudra connect forget
caudra connect rotate [--yes]
```

| Command | Action |
|---------|--------|
| `connect` | Set `--location` to `eu`, `us`, or `auto` (fastest relay at registration). `--yes` confirms address changes without prompting |
| `status` | Show whether the running server is online through the relay, its address, and its certificate |
| `disable` | Close the tunnel. Keep the name and certificate for the next `caudra connect` |
| `forget` | Revoke this device at the relay and delete its keys and certificates |
| `rotate` | [Change the secret address](/docs/connect/#rotate-the-address). The old address expires when the relay accepts the new one. `--yes` skips confirmation |

## `caudra project`

`caudra project` works on the [project](/docs/projects/) of the working directory, or of `--path <dir>`. `--json` prints JSON.

```bash
caudra project [show]
caudra project list
caudra project bind <project> [--marker [--force]]
caudra project unbind
caudra project rename [<name>] [--description <text>]
caudra project merge <from> <into> [--yes]
```

| Command | Action |
|---------|--------|
| `project`, `project show` | Print the folder's project, how it was bound, and whether that is confirmed, or the projects Caudra suggests |
| `list` | Print every project with its local folders, then the folders that wait for a project |
| `bind <PROJECT>` | Confirm a binding by project id or unique name. `--marker` writes [`.caudra/project.toml`](/docs/projects/#the-project-marker). `--force` replaces a conflicting marker |
| `unbind` | Refuse every project for the folder until the next `bind` |
| `rename [NAME]` | Change the name, the `--description`, or both, of the folder's project |
| `merge <FROM> <INTO>` | Merge projects, keeping the old id as an alias. `--yes` skips confirmation |

## `caudra memory`

`caudra memory collections` lists the shared memory collections this machine syncs. [Sync through a hub](/docs/memory/global/#sync-through-a-hub-experimental) is experimental.

```bash
caudra memory collections
```

- On a hub, it prints each collection the hub shares, with the nodes that sync it.
- On a node, it prints each collection the node mirrors, with its hub, then each collection the hub refused to create, with the reason.

## `caudra index`

`caudra index` runs the native `file_index` tool and prints its compact file skeleton or directory listing.

```bash
caudra index path/to/file.rs
```

It honors `plugins.index.enabled` and `plugins.index.max_file_size_mb`. `--no-plugins` skips only Lua, so these settings still apply from `caudra.toml`.

## `caudra prompt`

`caudra prompt` shows the prompt and tools the agent sees.

```bash
caudra prompt                  # rendered system prompt (default: system variant)
caudra prompt research
caudra prompt general
caudra prompt --plan           # system prompt + plan-mode reminder (system only)
caudra prompt --tools          # tool definitions as JSON
caudra prompt --tools --names  # tool names only, one per line
```

- The `research` and `general` variants include the selected system prompt profile and their final host mode contract.
- `--plan` previews an active main-agent plan target without creating a document or changing session mode. Other variants reject it.
- `--tools` applies the selected profile, model, audience, and tool flags. It connects MCP servers and prints the request schemas. `--names` lists the declared schemas.
- MCP tools and the [tools reached from `code`](/docs/code/#tools-reached-from-code) appear only through the [`code`](/docs/code/) tool, which is always declared.

## `caudra tools`

`caudra tools` lists every tool with the config and CLI rules of a real run applied.

```bash
caudra tools                                  # every tool, on or off, with the reason
caudra tools --enabled-only                   # only the tools the model can reach
caudra tools --names                          # names, one per line
caudra tools --json                           # full records
caudra tools --schemas                        # definitions as the provider receives them
caudra tools --disallowed-tools shell         # preview a change before you run it
caudra --system-prompt-profile researcher tools --schemas
```

The output reflects `agent.disabled_tools`, the plugin table, `--allowed-tools`, `--disallowed-tools`, the selected [system prompt profile](/docs/system-prompts/#choose-tool-availability), and the model you select with `-m`. Built-in tools come first, then MCP tools grouped by server, by their `server.tool` names. MCP servers connect on every run, so a slow or failed server shows its status instead of its tools.

| Note | Meaning |
|------|---------|
| `via code` | An MCP tool that is on. The model calls it from the [`code` tool](/docs/mcp/#code-mode) |
| ``reached through a `code` module`` | `image_generate` and `execution_environment`. The model calls them as [`code` modules](/docs/code/#tools-reached-from-code), and their schemas are never in the request |
| `--disallowed-tools` | Off by the flag |
| `disabled by config` | Off by `agent.disabled_tools` |
| `always on (internal companion)` | Stays on despite `--disallowed-tools` or `agent.disabled_tools` |
| `not in --allowed-tools` | Off because the allow list leaves it out |
| `model has no vision support` | Off for the selected model |
| `model uses the other editing tool` | Off for the selected model |
| `no ChatGPT subscription` | Off without a ChatGPT subscription |
| `requires a session plan` | `plan`, because `caudra tools` uses Build mode with no session |

- A `deny` or `allow` default from [Permissions](/docs/permissions/) appears next to the tool it applies to. See [Disabling tools](/docs/tools/#disabling-tools).
- For a Plan preview, use `caudra prompt --plan --tools`.
- Inside a session, `/tools` shows a [mode-aware inventory](/docs/context/#inspect-the-active-window): the selected mode while idle, the committed mode during an active turn, and the task's own snapshot in a task view.
- Schemas omit unavailable tools even when a profile requests them.

## `caudra skills`

`caudra skills` lists every skill with the directory precedence of a real run applied, including the builtin skills that `plugins.skill` and the experimental features leave on.

```bash
caudra skills                 # every skill with its scope and file
caudra skills git-release     # one skill's body, exactly as the model receives it
caudra skills --names         # names, one per line
caudra skills --json          # full records
caudra skills --dirs          # candidate directories: selected, superseded, or missing
```

A `caudra-docs` address loads one page, one section, or one search, as the model would. Quote it, because `#`, `?`, and spaces mean something to your shell:

```bash
caudra skills 'caudra-docs/permissions#plan-mode'
caudra skills 'caudra-docs?shell timeout'
```

`--dirs` answers why a skill is missing: a directory reads `superseded` when a higher-priority one exists, and `missing` when nothing is there. See [Skills](/docs/skills/#where-skills-live).

## `caudra browser`

`caudra browser` lists and stops the [browsers that `caudra serve` runs](/docs/serve/browser/#running-browsers) and manages their [profiles](/docs/serve/browser/#browser-profiles).

```bash
caudra browser list [--json]
caudra browser stop <profile>...
caudra browser stop --all
```

`list` prints each running browser's profile, projects with their open tabs, memory, and process ID. `--json` prints each browser as a line of JSON. `stop` closes the tabs of the named browsers and keeps their cookies and logins.

```bash
caudra browser profile list [--json]
caudra browser profile create <name>
caudra browser profile delete <name>
caudra browser profile use [<name>] [--project <dir>]
caudra browser profile filters <name> [--add <list>]... [--remove <list>]...
caudra browser profile extensions <name> [--add <dir>]... [--remove <dir>]...
caudra browser profile cookies import [<name> | --project <dir>] --from <path> --domain <domain>... [--yes]
```

| `caudra browser profile` | Action |
|---------|--------|
| `list` | List the named profiles and the projects that use each. `--json` prints each profile as a line of JSON |
| `create <NAME>` | Create a named profile. Names use lowercase letters, digits, `-`, and `_` |
| `delete <NAME>` | Delete a named profile and its cookies, history, and downloads |
| `use [NAME]` | Select a named profile for the project in `--project` (default: current directory). Omit the name to restore the project's own profile |
| `filters <NAME>` | Show or change ad and tracker [filter lists](/docs/serve/browser/#filter-lists): `easylist`, `easyprivacy`, an HTTP or HTTPS URL, or an absolute path |
| `extensions <NAME>` | Show or change unpacked [extensions](/docs/serve/browser/#extensions). Each directory needs a Manifest V3 `manifest.json`. A running browser restarts with its tabs |
| `cookies import` | [Import cookies](/docs/serve/browser/#import-cookies) for each `--domain` and its subdomains. Reads a Chrome, Chromium, Edge, or Brave profile directory, `Cookies`, `cookies.txt`, or JSON without changing it. Shows counts and asks per domain unless you pass `--yes` |

For `cookies import`, omit the name to use the project's profile. `--project` defaults to the current directory.

## `caudra computer`

`caudra computer` manages [Linux microVMs](/docs/computers/) from a shell on an Apple Silicon Mac with macOS 14 or later, or on Linux with KVM.

```bash
caudra computer list [--json]
caudra computer create <name> --image <image> [--cpus <n>] [--memory-mib <mib>] [--disk-gib <gib>] [--network public|none]
caudra computer start <name>
caudra computer stop <name>
caudra computer rm [--stop] <name>
caudra computer exec <name> -- <command>...
caudra computer shell <name>
caudra computer cp <source> <destination>
caudra computer set <name> [--cpus <n>] [--memory-mib <mib>] [--disk-gib <gib>] [--dry-run | --restart | --next-start]
caudra computer update <name>... | --all [--restart-followers] [--json]
caudra computer update --download-node | --stage-node <archive> --sha256 <digest>
caudra computer sessions <name-or-id> [<session>] [--json]
caudra computer image load <archive> [--tag <image>]
caudra computer install-kernel [--yes]
```

`--node <node>` acts on a linked machine, named by its label or node ID, through the running server. Run `shell`, `set`, `image load` and `install-kernel` on the machine itself. [Computers from a shell](/docs/computers/#from-a-shell) covers output and file limits, [Update computers](/docs/computers/#update-computers) covers `update`, and [Sessions in computers](/docs/computers/sessions/) covers `sessions`, `--download-node`, and `--stage-node`.

### Computer templates

`caudra computer template` manages [templates](/docs/computers/#publish-a-template) on one machine. Use `bases` for the local digest. Run `list` again before each change to read the current revision and system ID.

```bash
caudra computer template bases
caudra computer template draft <name> --image <image> --digest <sha256>
caudra computer stop <name>
caudra computer template list
caudra computer template seal <template> --revision <n>
caudra computer template preview <template> --revision <n> --system <id>
caudra computer template publish <template> --revision <n> --system <id> --notes <text> --confirm
caudra computer template link <name> --template <template> --version <n> [--pin]
caudra computer template pin <computer> --revision <n> --version <n>
caudra computer template follow <computer> --revision <n>
caudra computer template revert <template> --revision <n> --version <n>
caudra computer template retire <template> --revision <n> --system <id>
caudra computer template make-independent <template> --revision <n>
```

`pin` and `follow` take the linked computer ID and its revision from `caudra computer list --json`. A linked computer keeps only `/home` when it restarts.

`make-independent` turns a detached [mirror](/docs/computers/#mirror-a-template-on-another-machine) into a template of its own and starts its draft offline from the newest version it holds.

### Disposables and clones

`disposable` starts a [temporary computer](/docs/computers/#start-a-disposable). `run` ties its lifetime to a foreground program. Both default to 60 minutes offline. Use `--minutes` for 1 to 1440 minutes and `--policy` to change the starting firewall. Add `--confirm-network` to allow outbound connections. Either command accepts a template and version or a local image and digest.

```bash
caudra computer disposable --template <id> --version <n> [--minutes <n>]
caudra computer run --image <image> --digest <sha256> -- <program> [args]...
caudra computer export <name> <absolute-path> <destination> [--overwrite]
caudra computer keep <name> <copy> --confirm
caudra computer discard <name> --confirm
caudra computer clone <name> <copy> [--stop] --confirm
caudra computer retry-clone <source-id> --revision <n> --confirm
caudra computer discard-clone <source-id> --revision <n> --confirm
```

`keep` and `clone` [copy private files and credentials](/docs/computers/#save-files-or-keep-a-copy). `discard-clone` abandons the copy and resets a linked source or deletes a disposable source.

### Computer firewalls

`caudra computer firewall list` shows the computer ID, boot number and firewall revision to use for a [firewall change](/docs/computers/#change-a-firewall). It also lists [built-in presets](/docs/computers/#choose-firewall-presets) and their rules. The `SOURCE` column marks each profile `local`, `hub` for a [hub profile](/docs/computers/#hub-firewall-profiles) copy, or `detached` for a copy the hub no longer gives the machine. Pass `offline`, `internet`, a JSON object or versioned presets to `--policy`. In JSON, `@public` matches any public address.

For example, `caudra computer firewall review --policy github@1+development@1` shows the combined rules. The CLI expands the versions it knows and refuses unknown versions. Use `caudra computer firewall create-profile packages --policy github@1+development@1` to save a separate copy. Allowed destinations can receive uploads.

```bash
policy='{"version":1,"mode":"restricted","rules":[{"destination":"example.org","protocol":"tcp","port":443}]}'
caudra computer firewall review --policy "$policy"
caudra computer firewall check example.org --port 443 --policy "$policy"
caudra computer firewall list
caudra computer firewall apply <id> --boot <n> --revision <n> --policy "$policy" --confirm
caudra computer firewall block <id> --boot <n> --revision <n>
```

`create-profile` saves a named policy. `attach` assigns it to a computer. `update-profile` requires a `--target ID:BOOT:REVISION` for each computer using the profile. Check every result before retrying. `delete-profile` removes an unused profile. `keep-profile` makes a `detached` copy the machine's own profile.

## `caudra config`

`caudra config` shows the config files and the settings they take, and upgrades their format.

```bash
caudra config files
caudra config example
caudra config example mcp
caudra config example > caudra.example.toml   # keep a copy to read or diff
caudra config migrate
caudra config migrate --project --dry-run
```

| Command | Action |
|---------|--------|
| `files` | List config files, contents, required experimental switches, global and project paths, presence, docs, and `example` commands. Respects `CAUDRA_NAMESPACE` and debug builds. Creates nothing |
| `example [FILE]` | Print settings with types, defaults, ranges, environment variables, and descriptions. Use a name from `files` with or without `.toml`. Defaults to `caudra` |
| `migrate` | Back up and upgrade outdated global config files. Print changes and backup paths |

| `migrate` flag | Effect |
|----------------|--------|
| `--project` | Also upgrade the files in the current directory's `.caudra/`. Teammates then need this release to read them |
| `--dry-run` | Print each change with a diff and write nothing. Works while sessions are open |

- `example` comments out everything apart from `version` and the table headers a file needs, so the whole output is a valid file that changes nothing. To use a setting, copy its line into your file under the same table and remove the `#`. For a record such as `[mcp.NAME]`, copy the header too and put your own name in it.
- While another Caudra process is running, `migrate` writes nothing, lists the open sessions, and exits with an error.
- Caudra upgrades global files at startup on its own, so `migrate` is for project files and for upgrading global files without starting a session. See [Config file versions](/docs/configuration/#config-file-versions).
- None of these commands needs your settings, so they work even when `caudra.toml` has an error.

[Reference configs](/docs/reference-configs/) shows what `example` prints for every TOML file, with a download for each. See [Config files](/docs/configuration/#config-files).

## `caudra logs`

`caudra logs` prints the structured log that the `/logs` modal shows, formatted for a terminal and coloured by level when stdout is a TTY.

```bash
caudra logs
caudra logs -f
caudra logs -n 50 -l warn
caudra logs --json | jq 'select(.fields.event == "retry")'
```

| Flag | Effect |
|------|--------|
| `-f`, `--follow` | Keep printing new records as they arrive |
| `-l`, `--level <LEVEL>` | Hide records below `trace`, `debug`, `info`, `warn`, or `error`. Defaults to `info` |
| `-n`, `--lines <COUNT>` | Initial records to print, default 200. `0` counts as 1 |
| `--json` | Write each stored line unchanged, one JSON object per line, for `jq` |

Reading the log never writes to it. See [Logging](/docs/logging/).

## `caudra storage`

`caudra storage` inspects and maintains session storage.

```bash
caudra storage path
caudra storage stats [--json]
caudra storage check
caudra storage sessions [--directory DIR]
caudra storage snapshots [--json] [--records]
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

| Command | Action |
|---------|--------|
| `path` | Print the session database path |
| `stats` | Show rows, bytes, artifacts, and `pending_cleanup_jobs`. Images and PDFs count as `media_files` and `media_bytes` |
| `check` | Check database and foreign-key integrity and verify session images and PDFs. Missing files and SHA-256 mismatches fail the check. Reports up to three files of each kind |
| `sessions` | List sessions with their last activity, size, and retention state. `--json` gives each session its `model`, `first_prompt`, and `last_prompt` |
| `snapshots` | List the [file change record](/docs/sessions/revert/#file-revert) stores largest first |
| `trim` | Demote sessions to the transcript tier |
| `forget` | Delete sessions |
| `prune` | Reclaim space that no session references |
| `pin <ID>...`, `unpin <ID>...` | Keep sessions regardless of any policy, or make them subject to policies again |
| `checkpoint` | Checkpoint the write-ahead log. `--truncate` also truncates it |
| `vacuum` | Reclaim up to `--pages` free database pages, 1024 by default |
| `usage` | Report [lifetime spend](#spend-report) |

The sizes in `sessions`, `trim`, and `forget` exclude images and PDFs.

`first_prompt` and `last_prompt` are the first and last prompt you typed, trimmed and cut to 280 characters, without images, file mentions, or Caudra's reminders. Each is `null` when the session has none.

### Change record stores

`caudra storage snapshots` prints one row per workspace directory with its size, object count, records, holding sessions, open records, and pending reverts.

- A store whose directory is gone, or that no session works in any more, shows its key instead. `--json` always gives both.
- `--records` also lists each holding session with its record count.
- A store that no existing session holds is reported as orphaned.

### Trim and forget

`trim` and `forget` take a keep policy in `restic forget` terms, or session IDs. Without a `--keep-*` flag or an ID, they apply the configured `storage.retention` policy.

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

- A session is kept when any rule matches.
- Pinned sessions, sessions open in any Caudra process, and sessions with a pending revert are never trimmed or forgotten by policy.
- Both commands release the local change records of the sessions they trim or delete. Records that no other session holds are deleted.
- In the `--json` output of `trim` and `forget`, `snapshot_garbage_bytes` reports the bytes that a prune would then reclaim from the change stores.
- See [Sessions](/docs/sessions/#retention) for the policy rules and what each tier keeps.

Session IDs replace the policy:

- `caudra storage trim <ID>` releases one session's local change records by hand while its conversation stays resumable. Records that another session, such as a fork, still holds stay in the store.
- IDs cannot be combined with `--keep-*` rules, `--directory`, or `--group-by`.
- Pinned sessions are still refused, and a session open in another process is skipped.
- Trimming or forgetting a local session with a pending file revert by ID ends that revert, and the files stay as reverted.

### Prune

`caudra storage prune` reclaims space that no session references.

- It releases the change records of deleted sessions older than seven days and trims each change store to its size budget.
- It removes change stores left empty and unused for seven days once no session's file revert reads them, and deletes the `session-snapshots/` and `workspace-snapshots/` directories of earlier versions.
- It removes a media file that no session, archive, or database backup refers to once the file is seven days old, and deletes the `<backup>.media` reference cache of a backup you deleted.
- Caudra never deletes a [backup](/docs/configuration/#backups), so media that only backups refer to stays. `prune` reports it as `backup_only_media_files` and `backup_only_media_bytes`.
- `--json` reports the bytes reclaimed from the change stores as `record_bytes_reclaimed`.

### Spend report

`caudra storage usage` reports [lifetime spend](/docs/token-economy/#lifetime-spend), including trimmed and forgotten sessions.

| Flag | Effect |
|------|--------|
| `--group-by <GROUP>` | `model` (default), `provider`, `project`, `purpose`, `day`, `month`, or `total`. `purpose` splits chat from what Caudra spent on its own, such as goals, compaction, and titles |
| `--since <DURATION>` | Only spend recorded within the duration, such as `30d` |
| `--json` | Emit JSON |
| `--prune-older-than <DURATION>` | Delete recorded spend older than the duration instead of reporting. Takes no `--since` or `--group-by` |

The `Hit` column is the share of prompt tokens each group read from cache, and `--json` carries it as `cache_hit_rate`. [Cache hit rate](/docs/token-economy/#cache-hit-rate) defines it.

## `caudra usage`

`caudra usage merge` moves recorded usage between names, for example after renaming a provider, provider account, or model endpoint.

```bash
caudra usage merge anthropic:default anthropic:work --dry-run
caudra usage merge decisions:decision decisions:judge --model 'qwen*'
caudra usage merge anthropic anthropic:work --before 2026-06-01
caudra usage merge FROM INTO [--model GLOB] [--before TIME] [--dry-run] [--yes] [--json]
caudra usage undo BACKUP [--yes] [--force]
```

| Name | Form |
|------|------|
| Provider | `anthropic` |
| Provider account | `anthropic:work` |
| Model endpoint | `decisions:NAME`, `embeddings:NAME`, or `images:NAME` |

| `merge` flag | Effect |
|--------------|--------|
| `--model <GLOB>` | Move only the usage of models the glob matches, such as `claude-*`. Records that name no model stay |
| `--before <TIME>` | Move only the usage recorded before a time. See [Merge usage before a time](#merge-usage-before-a-time) |
| `--dry-run` | Print what would move and change nothing. Never waits for a running Caudra to finish writing |
| `--yes` | Merge without asking. Without a terminal, `merge` refuses unless you pass it |
| `--json` | Emit JSON |

Merge names of the same kind. Provider accounts must share a provider. You can also merge a provider into its own [account](/docs/accounts/), such as `anthropic` into `anthropic:work`. Only ledger and cache warming rows without an account move, leaving other accounts and per-model session usage unchanged.

What `merge` moves:

- Rows in the usage ledger, per-model usage, efficiency, cache warming, and account switch records. Where both names already have a matching row, such as one for the same hour and model, it adds their counts together.
- For an account merge, also the account's spend on each model endpoint whose usage counts under that provider.
- It drops the quota readings of the old name.
- A provider merge leaves the old name's speed, token calibration, and cache hit baseline readings in place. Those describe how one endpoint behaves, and the two names may serve from different hosts.

`merge` previews rows, tokens, cost, and turns per table and asks for confirmation. It backs up changed rows under `backups/usage-merge/` in the state directory and prints the path and undo command. The [`Usage`](/docs/serve/usage/#usage) page offers this merge for names that no longer exist.

- A session that is running during the merge saves its per-model usage under the new name. With `--before`, only the sessions whose usage moved do this, and the others keep saving under the old name.
- Spend that a running Caudra adds to the ledger after the merge still lands under the old name, so merge again once it exits.

### Merge usage before a time

`--before TIME` takes RFC 3339, such as `2026-06-01T12:00:00Z`, or a date, such as `2026-06-01`, which means its midnight UTC. The time must not be later than now. Each record moves by when it was last written:

| Record | Moves when |
|--------|------------|
| A session's per-model usage and turn totals | Together, once the session's last save is before the time |
| A ledger hour | The whole hour ends by the time |
| A task, with its turns | It closed before the time. A turn that belongs to no task stays |
| A cache warming episode | It ended before the time |
| An account switch | It happened before the time |
| Quota readings of the old name | Never, because each is the latest reading of an account rather than history |

A time with a fraction of a second takes in the second, or the millisecond, it falls in. So `12:00:00.5Z` moves a session last saved at `12:00:00Z`.

### Undo a merge

`caudra usage undo <BACKUP>` puts the rows a merge changed back from its backup, and asks first as `merge` does. Pass the file's name, or its path inside `backups/usage-merge/`.

- `undo` refuses when the rows the merge wrote have changed since, for example when a session recorded more spend under the target name. `--force` puts the rows back anyway, and the spend recorded since is lost.
- `--yes` undoes without asking.
- Rows of sessions deleted since stay deleted.
- Once applied, the backup is renamed with an `.undone` suffix, so it cannot be applied twice.
