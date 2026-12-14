---
title: "CLI subcommands"
description: "Subcommands for auth, models, MCP, updates, the server, nodes, config, storage, usage, and more."
---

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

Labels are partial evidence, not a complete evaluation dataset. Tool-search actual-use labels and shell-effect observed-filesystem labels are not collected. Effect fields are a partial action record. A value of `none` does not prove that no advice or routing was applied. Redaction is best effort. Review exported states and question text before sharing them. See [decision engine advice](/docs/permissions/auto-mode/#decision-engine-advice) and [configuration](/docs/configuration/#decisions).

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

## `caudra auth`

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

Before opening the browser for Anthropic OAuth, the command explains the Anthropic terms limitation. OpenAI uses a device authorization flow. xAI uses the browser or a device code, as the Grok CLI does. Other providers prompt for an API key and a plan when more than one plan exists. The interactive picker can also create custom providers.

`login --decision` sets up a [decision endpoint](/docs/providers/#decision-endpoints) instead of a chat provider. `typesafe`, `openai`, and `google` are the presets, `custom` asks for a name, protocol, base URL, and model, and a configured name replaces that endpoint's key. Without a name, it shows the decision menu, which the plain `login` menu also lists. Before it saves plain HTTP to a non-loopback host, it asks for confirmation and sets `allow_http = true`. It reads the key without showing it, saves it under the state directory, writes the `[decisions.<name>]` table, and makes a new endpoint active. A key typed as a `{env:NAME}` or `{file:PATH}` reference goes into the table as `api_key` instead. An empty key keeps the saved one, or falls back to the table's `api_key` and then to the preset's variable, such as `OPENAI_API_KEY`. `logout --decision <name>` deletes the key and the table, and turns decisions off when that endpoint was active.

`login --embedding` sets up an [embedding endpoint](/docs/providers/#embedding-endpoints) the same way. `openai`, `gemini`, `mistral`, `voyage`, `jina`, and `ollama` are the presets, and `custom` asks for a name, base URL, model, and optional vector width. It writes the `[embeddings.<name>]` table and makes a new endpoint active when no other one is. A typed reference goes into the table as `api_key`, as for decisions. `logout --embedding <name>` deletes the key and the table.

`copilot` and `copilot-enterprise` sign in with GitHub through a device code. Pass `--method import` to copy a token from the gh CLI, the Copilot editor plugin, or the system keyring instead. `copilot-enterprise` also needs the GitHub Enterprise host. Pass it with `--hostname company.ghe.com`, or answer the prompt. A name without a dot, such as `company`, means `company.ghe.com`. Without a terminal and without `--hostname`, the command stops with an error. The two providers keep separate credentials, so logging out of one leaves the other signed in. See [Copilot Enterprise](/docs/providers/#copilot-enterprise).

The TUI `/login` command offers the same method choice for Anthropic, OpenAI, and xAI, and starts the GitHub sign-in directly for both Copilot providers. For a provider that has accounts, it asks first whether to add one or sign in again as one of them. `status` distinguishes saved OAuth, saved API keys, saved Copilot tokens with their enterprise host, environment keys, configured endpoints, and signed-out accounts. A **Decision endpoints** block lists each decision endpoint with its key source and marks the active one with `●`, and an **Embedding endpoints** block does the same for embedding endpoints.

## `caudra models`

```bash
caudra models
caudra models --jobs
caudra models --jobs --model anthropic/claude-sonnet-4-6
caudra models refresh
```

The plain command streams every model Caudra currently knows about from built-ins, discovery, and catalogs. Each line starts with its model spec and may end with a Small, Fast, or Best supply marker. Warnings from discovery go to stderr.

`--jobs` prints a table with **Job**, **Binding**, and **Resolved** columns for Chat, Plan, Subagent, Compact, Title, Goal, Extract, Memory, Autopilot, Fast, and Best. The optional global `--model` sets the anchor used to resolve the table and may appear before or after `models`. Without it, the normal saved, configured, or detected model becomes the anchor. It resolves from configuration and locally available model metadata, avoiding the all-provider discovery pass used by the plain command. See [Providers](/docs/providers/#model-jobs) for bindings, defaults, and marker meanings.

`refresh` checks for a newer [model list](/docs/providers/#model-list) now, even when automatic refresh is off.

### `caudra models speed`

```bash
caudra models speed [--json]
caudra models speed reset <ENDPOINT_ID>
caudra models speed reset --all
```

Each row shows one endpoint. Prefill and decode rates are in tokens per second at its reference context (the median recent prompt size for a measured endpoint). TTFT estimates time to the first token for an uncached prompt of that size, after the typical hidden reasoning. The range in parentheses after a value, such as `0.20s (0.11–0.38)`, is its 80% confidence interval, which narrows as responses arrive. Spread gives the 10th and 90th percentiles of actual total time as multiples of the prediction made before each recent response that did not reason first. It is no promise about the next one. `--json` adds `reasoning_spread` for responses that did.

A failed or cancelled response counts only toward the overhead. A response that was sent again does not change the rates. One sent while other requests to the same endpoint were open teaches the estimate how long a request waits behind them.

`prior` means the estimate comes from comparable endpoints. `buffered` means recent responses arrived in batches instead of streaming. To delete measurements, pass the ID from the table or use `--all`.

A model marked `(decision)` is a [decision endpoint](/docs/providers/#decision-endpoints). Its replies arrive whole, so its decode rate shows `-` and its TTFT is the time to the whole reply. `--json` names each row's `kind` and whether it `decodes`.

## `caudra mcp`

```bash
caudra mcp auth <server>     # OAuth for an HTTP MCP server
caudra mcp logout <server>   # drop stored tokens
```

Server names come from your [MCP config](/docs/mcp/). On a machine without a browser, `auth` prints a URL you open elsewhere and paste back.

## `caudra update` / `caudra rollback`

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

## `caudra acp`

```bash
caudra acp
caudra acp -m anthropic/claude-sonnet-4-6
caudra acp --yolo
caudra acp --login
caudra --ephemeral acp
```

Starts an [ACP](/docs/acp/) server on stdio for editors like Zed. Subcommand flags are only `-m` / `--model`, `--yolo`, `--auto`, and `--login`. `--login` signs in as `caudra auth login` does and exits instead of serving, which is how editors run [terminal sign-in](/docs/acp/#authentication). `--ephemeral` must come before the subcommand. `-m`, `--account`, `--no-plugins`, `--no-rtk`, `--allowed-tools`, and `--disallowed-tools` work on either side.

## `caudra mobile setup`

Configure this computer for the experimental [mobile app](/docs/mobile/#pair-a-server). It can install a login service, restart the server, and print a pairing code. Choose Connect for HTTPS or pass `--lan IP` to listen on a trusted network address. `--yes` accepts all changes, including the restart and login service.

Setup waits for Connect to come online with a valid certificate. A phone cannot use a loopback address. After pairing, use Settings to send a test notification. Once the push service accepts it, your phone should show it shortly.

## `caudra serve`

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

Starts your [web server](/docs/serve/) on loopback and prints `Caudra server ready`, then a sign-in link. It serves the [web UI](/docs/serve/web-ui/). On a desktop, it opens the link in your browser, and `--no-open` keeps the browser closed. In a terminal on Linux and macOS, the [keys](/docs/serve/#start-the-server) `o`, `p`, `r`, and `q` open a fresh link, sign in another device, restart, and stop. While a server runs, another `caudra serve` prints a fresh sign-in link for that server and its process ID, opens it on a desktop, then exits with code 0, or 2 when the two versions differ. `--replace` stops the running server and starts in its place. `caudra serve restart` has the running server [restart](/docs/serve/#restarting) itself from its binary, which may be a newer build, then prints the new server's process ID and version. `--port` defaults to `22837`, or `22838` in debug builds, and `0` picks any free port. `--bind` takes another IP address, such as `::1`, one address of this machine, or `0.0.0.0` or `::` for every address, so that [other devices](/docs/serve/sign-in/#another-device) reach the server. On an address beyond loopback, it also prints a sign-in link for another device at each address that device reaches. `caudra serve pair` prints a sign-in link for another device, and in a terminal waits until a device signs in with it. `caudra serve pair --node` prints a command that pairs another Caudra process with the server, `caudra serve nodes list` lists the paired processes with the scopes the server grants each, `caudra serve nodes grant` replaces a node's [scopes](/docs/serve/nodes/#node-scopes) with the ones named, or takes them all away with `--none`, `caudra serve nodes remove` closes a process's links and forgets it until a new invitation pairs it again, and `caudra serve nodes revoke` closes a process's links and refuses it from then on, as [Linked processes](/docs/serve/nodes/) describes.

Pairing does not grant `mail:control`, the scope that lets the server change the subscriptions and groups of a node's sessions from the [Messaging page](/docs/messaging/web/#change-memberships). `grant` replaces the node's scopes, so name the ones it keeps along with it:

```bash
caudra serve nodes grant <id> sessions workbench terminal browser mail mail:wake memory mail:control
```

`caudra serve install` asks before replacing the running server with a [login service](/docs/serve/#start-at-login). Pass `--yes` for unattended installation. Put `--bind IP` or `--port PORT` after `install` to set the service address. The installer copies `PATH` and, when set, `CAUDRA_NAMESPACE`, `XDG_STATE_HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, and `XDG_CACHE_HOME`. The service does not read shell startup files. Keep API keys in [Caudra secrets](/docs/secrets/) or use `caudra auth login`. `caudra serve uninstall` stops and removes the service, and on Linux and macOS asks whether to keep the server's [terminals](/docs/serve/terminals/) running.

The login service runs with `--no-startup-link`, so it does not mint a sign-in link at startup. Run `caudra serve` for a sign-in link on this machine, or `caudra serve pair` for another device.

## `caudra open`

```bash
caudra open src/lib.rs
caudra open src/lib.rs:42 README.md:10:3
```

In a terminal of the [web UI](/docs/serve/terminals/), opens each file as a tab of the page, at the line and column after it when given. Paths are relative to the working directory. It exits with code 1 when a file does not exist or is not a file, and outside a terminal of the web UI. See [Open files from a terminal](/docs/serve/terminals/#open-files-from-a-terminal).

## `caudra link`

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

Pair this machine with a hub using the invitation `<url>` that `caudra serve pair --node` prints on that hub, then serve the paired hubs as [`caudra node`](#caudra-node) does. `--pair-only` exits once paired. `--label` names the hub. Otherwise, its name is its host and port. An invitation that expired or that another node used fails with code 1, unless this machine is already paired with that hub and needs none. The hub [manages](/docs/serve/nodes/#manage-a-node) this machine when no other hub does, unless you add `--no-manage`. A managing hub can add MCP servers whose commands run on this machine as your user. `caudra link list`, or `caudra link` alone, prints each paired hub's id, label, URL, and whether it manages this machine. `caudra link status` prints each hub's label, whether it is `paired`, `pending`, `expired`, `revoked`, or `removed`, with the time, and whether it manages this machine. `caudra link manage <hub>` hands management to the hub named by id or label, and `caudra link manage --none` stops every hub from managing this machine. `caudra link limits` prints or changes this machine's own [link limits](/docs/serve/nodes/#link-limits) while no hub manages it. `caudra link remove` forgets a hub by id or label, so that `caudra node` closes its link and stops reconnecting to it. `caudra link reset-key` makes a new link key for this machine and forgets every paired hub. To link to one again, pair with a new invitation from it. Those hubs still trust the old key, so if it may be compromised, revoke this machine on each one. It asks first unless you add `--yes`, and fails with code 1 while a Caudra process uses the key. `caudra link whoami` prints the node id a hub lists this machine under, or `{"node_id": "…"}` with `--json`, and fails with code 1 when this machine has no link key yet. See [Run a node](/docs/serve/nodes/#run-a-node).

## `caudra node`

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

Serves this machine's sessions, projects, files, terminals, and browser to the hubs it paired with, inside its [link limits](/docs/serve/nodes/#link-limits), and prints `Caudra node ready`. In a terminal on Linux and macOS, the [keys](/docs/serve/nodes/#run-a-node) `r`, `p`, `o`, `s`, and `q` restart the node, pause or resume its links, open its page on its hub, print link status, and stop it. On Linux and macOS, `caudra node restart` has the running node of this state directory [restart](/docs/serve/nodes/#restart-a-node) itself from its binary, which may be a newer build, then prints its process ID and version. It exits with code 1 when no node runs or the node refuses. Each `--root` replaces the roots of the machine's own link limits for this process, which default to the current directory. Each `--hub` names a paired hub to link to, by id or label, and replaces `[link] hubs`. Without `--hub` or `[link] hubs`, it links to every paired hub that has not revoked it. `--name` gives the name a hub lists this machine under, from its first link until someone renames the node on the hub. It defaults to the host name. A name has 1 to 64 characters, not all spaces, and no control characters, and any other name fails with code 2. `--invitation-file` names a file that holds a pairing URL. The node pairs with that hub first, unless it already paired with it, and exits with code 1 when pairing fails. It also runs without a terminal. It dials each hub again after a lost link and runs until you stop it, or until every hub it paired with has revoked it or was removed. It exits with code 1, before anything dials, when no hub is left to link to, a `--hub` names no paired hub, or the link storage is not private. See [Run a node](/docs/serve/nodes/#run-a-node).

`caudra node install` asks before replacing the running node with a [login service](/docs/serve/nodes/#start-a-node-at-login) that runs `caudra node` in the current directory. Pass `--yes` for unattended installation. Put `--root`, `--hub`, or `--name` after `install` to keep them in the service. The installer copies `PATH` and the same variables as [`caudra serve install`](#caudra-serve). `caudra node uninstall` stops and removes the service, and on Linux and macOS asks whether to keep the node's terminals running.

## `caudra project`

```bash
caudra project [show]
caudra project list
caudra project bind <project> [--marker [--force]]
caudra project unbind
caudra project rename [<name>] [--description <text>]
caudra project merge <from> <into> [--yes]
```

Works on the [project](/docs/projects/) of the working directory, or of `--path <dir>`. `--json` prints JSON. `caudra project`, or `show`, prints the folder's project, how it was bound, and whether that is confirmed, or the projects Caudra suggests. `list` prints every project with its local folders, then the folders that wait for a project. `bind` binds the folder to a project named by id or by a name only one project has, and that binding is confirmed. `--marker` also writes [`.caudra/project.toml`](/docs/projects/#the-project-marker), and `--force` replaces a marker that names another project. `unbind` refuses every project for the folder until the next `bind`. `rename` changes the name or description of the folder's project. `merge` folds `<from>` into `<into>`, and the old id keeps working as another name for `<into>`. It asks first unless you add `--yes`.

## `caudra memory`

```bash
caudra memory collections
```

Lists the shared memory collections this machine syncs. [Sync through a hub](/docs/memory/global/#sync-through-a-hub-experimental) is experimental. On a hub, it prints each collection it shares with the nodes that sync it. On a node, it prints each collection it mirrors with its hub, then each collection its hub refused to create, with the reason.

## `caudra index`

```bash
caudra index path/to/file.rs
```

Runs the native `file_index` tool and prints its compact file skeleton or directory listing. It honors `plugins.index.enabled` and `plugins.index.max_file_size_mb`. `--no-plugins` skips only Lua, so these settings still apply from `caudra.toml`.

## `caudra prompt`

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

## `caudra tools`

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

## `caudra skills`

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

## `caudra config`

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

## `caudra logs`

```bash
caudra logs                      # the last 200 records at info and above
caudra logs -f                   # keep printing as records arrive
caudra logs -n 50 -l warn        # the last 50 warnings and errors
caudra logs --json | jq 'select(.fields.event == "retry")'
```

Prints the same structured log the `/logs` modal shows, formatted for a terminal and coloured by level when stdout is a TTY. `--json` writes the stored line back unchanged, one object per line, which is the form to pipe into `jq`. Reading the log never writes to it. See [Logging](/docs/logging/).

## `caudra storage`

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

`snapshots` lists the [file change record](/docs/sessions/revert/#file-revert) stores largest first, one row per workspace directory with its size, object count, records, holding sessions, open records, and pending reverts. A store whose directory is gone, or that no session works in any more, shows its key instead, and `--json` always gives both. `--records` also lists each holding session with its record count. A store that no existing session holds is reported as orphaned rather than skipped.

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

## `caudra usage`

```bash
caudra usage merge anthropic:default anthropic:work --dry-run
caudra usage merge decisions:decision decisions:judge --model 'qwen*'
caudra usage merge anthropic anthropic:work --before 2026-06-01
caudra usage merge FROM INTO [--model GLOB] [--before TIME] [--dry-run] [--yes] [--json]
caudra usage undo BACKUP [--yes] [--force]
```

`merge` moves the usage recorded under one name into another, such as the history a rename left under the old name of a provider, provider account, or model endpoint. Write a provider as `anthropic`, a provider account as `anthropic:work`, and an endpoint as `decisions:NAME`, `embeddings:NAME`, or `images:NAME`. Both names must be of the same kind, and both accounts must belong to one provider.

A provider can also merge into one of its own accounts, such as `anthropic` into `anthropic:work`. That merge moves only the provider's usage with no account recorded, such as turns from before Caudra tracked [provider accounts](/docs/accounts/), and leaves the usage of its other accounts in place. It moves only ledger and cache warming rows. Sessions keep their per-model usage under the provider with no account, so that usage has nothing to move.

`merge` moves rows in the usage ledger, per-model usage, efficiency, cache warming, and account switch records. Where both names already have a matching row, such as one for the same hour and model, it adds their counts together. `--model` moves only the usage of models the glob matches and leaves records that name no model in place. It drops the quota readings of the old name. A provider merge leaves the old name's speed, token calibration, and cache hit baseline readings in place. Those describe how one endpoint behaves, and the two names may serve from different hosts. An account merge also moves the account's spend on each model endpoint whose usage counts under that provider. The [**Usage**](/docs/serve/usage/#usage) page offers the same merge on each row whose name no longer exists.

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
