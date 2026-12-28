---
title: "Configuration"
description: "caudra.toml settings, experimental features, separate profile files, and directory layout."
---

Caudra reads two optional settings files, with project values overriding global ones field by field.

- `~/.config/caudra/caudra.toml` applies globally. Some settings allow only this scope.
- `.caudra/caudra.toml` applies to the project in your working directory.

[Hot reload](#hot-reload) detects edits to either file. `/reload` rereads both except for the [experimental Lua setting](#experimental-features), which requires a restart.

The terminal's `/settings` edits most global tables and preserves comments. Each key shows its description, allowed values, default, and when changes apply. `[?]` opens the key's reference and `/` filters all tabs by key or table. The web UI's [node settings](/docs/serve/node-settings/#node-settings) edit the same file, and neither editor overwrites changes made since it opened the file.

Later settings override earlier ones in this order:

1. Built-in defaults
2. Global `caudra.toml`
3. Global `init.lua`, only with Lua plugins turned on
4. Project `.caudra/caudra.toml`
5. Project `.caudra/init.lua`, only with Lua plugins turned on and once you [trust its files](/docs/plugins/#project-trust)
6. Command-line flags

## Config files

`caudra.toml` holds your settings.

Separate files cover settings Caudra writes, destinations for credentials or processes, and settings with distinct trust, error, or privacy rules.

| File | Scope | Holds | Kept separate because | Reference |
|------|-------|-------|-----------------------|-----------|
| [`caudra.toml`](/docs/configuration/) | global, project | settings, and in the global file the switch for Lua plugins | It is the main file, and only you write it | [`caudra config example caudra`](/docs/reference-configs/#caudra-toml) |
| [`permissions.toml`](/docs/permissions/rules/#toml-policy) | global, project | permission rules for tools and MCP servers | It has its own error rule: a file that fails to load denies every tool call | [`caudra config example permissions`](/docs/reference-configs/#permissions-toml) |
| [`mcp.toml`](/docs/mcp/) | global, project | MCP servers | Caudra writes it when `/mcp` turns a server on or off, and it starts processes | [`caudra config example mcp`](/docs/reference-configs/#mcp-toml) |
| [`providers.toml`](/docs/providers/#providers-toml) | global | model providers, their models, and their accounts | `caudra auth login` and `caudra auth logout` write it, and it can hold API keys | [`caudra config example providers`](/docs/reference-configs/#providers-toml) |
| [`init.lua`](/docs/plugins/) | global, project | Lua code that sets up plugins (needs `experimental.lua_plugins`) | It is a program, not settings | - |
| [`.env`](/docs/configuration/#environment-variables) | global, project | environment variables, such as API keys, which in a project reach only the stdio servers of its mcp.toml | It holds secrets | - |
| [`commands/`](/docs/commands/#custom-commands) | global, project | custom slash commands, one Markdown file each | Each command is a file of its own | - |

[`caudra config files`](/docs/cli/subcommands/#caudra-config) lists paths and which files exist. `caudra config example FILE` prints a TOML reference, for example `caudra config example mcp`.

## Example

All `caudra.toml` fields are optional, including the initial `version = 14`.

```toml
[ui]
splash_animation = true
mouse_scroll_lines = 5
theme = "tokyonight"

[ui.tool_output_lines]
bash = 8
read = 5

[agent]
max_output_lines = 3000

[provider]
default_model = "anthropic/claude-sonnet-4-6"
allowed_models = ["anthropic/*", "openai/gpt-5"]
excluded_models = ["*/*-preview"]

[storage]
max_log_files = 5

[plugins.bash]
timeout_secs = 180

[plugins.index]
max_file_size_mb = 4
```

Caudra [upgrades files without a version](#config-file-versions). Unknown fields and wrong types cause an immediate error with the file and line. [Reference configs](/docs/reference-configs/#caudra-toml) and [`caudra config example`](/docs/cli/subcommands/#caudra-config) list every setting with its type, default, and description.

Model filters apply to selectors, CLI and API model changes, delegation, and `caudra models`.

- `provider.allowed_models` matches `provider/model-id` glob patterns. `*` matches `/`, so `opencode/*` includes nested IDs. An omitted or empty list allows all models by default.
- `provider.excluded_models` removes matches even if the allowed list includes them.
- Each project list replaces its global counterpart. Omit a list to inherit it or use `[]` to clear it.

## Environment variables

`{env:NAME}` reads an environment variable when Caudra loads a global config string, keeping secrets and machine-specific values out of the file.

```toml
[telemetry]
endpoint = "https://{env:OTEL_HOST}"
headers = { authorization = "Bearer {env:OTEL_TOKEN}" }
```

- Global `caudra.toml`, `permissions.toml`, `mcp.toml`, and `providers.toml` accept references. A string can contain one or more references. Keys, numbers, and booleans stay literal.
- Caudra checks the process environment, then the global `.env`. Project `.env` values never apply.
- A project's `.caudra/.env` reaches only the [stdio servers](/docs/mcp/#stdio) of its `.caudra/mcp.toml`. Caudra and every other program it starts never see it, so a repository cannot redirect your API keys and prompts.
- Caudra rejects references in project `.caudra/` files. Otherwise a repository could send secrets to a public HTTPS MCP server that connects without review.
- PowerShell's `${env:NAME}` stays literal in commands and permission patterns. Saves through `/mcp` or `caudra auth login` preserve references.

An unset variable produces an error with the file, line, and variable. Running sessions follow [hot reload](#hot-reload) rules.

| File | Startup result |
| --- | --- |
| `caudra.toml`, `providers.toml` | Caudra exits. |
| `permissions.toml` | Caudra denies every tool call. |
| `mcp.toml` | No server from the file starts. `/mcp` shows the error. |

## Values from files

`{file:PATH}` inserts a file's text into a global config string and trims spaces and line breaks at both ends.

For example, a password manager or deployment tool can supply a token file:

```toml
[telemetry]
headers = { authorization = "Bearer {file:~/.secrets/otel-token}" }
```

The [environment variable rules](#environment-variables) apply to the same global files. Only strings expand. Project files reject references, `${file:PATH}` stays literal, and saves preserve the reference.

- Use a regular UTF-8 file up to 1 MiB. Paths cannot contain `}` or begin or end with a space.
- Relative paths start beside the config file. `~/` means home, as does `~\` on Windows.
- Caudra resolves `.` and `..` before following symlinks. After a directory link, `..` returns to the link's directory. File links work too.
- Paths accept variables, as in `{file:{env:CREDENTIALS_DIRECTORY}/otel-token}`. A `~` in the variable stays literal.
- On Windows, use forward slashes or single quotes as in `'{file:C:\Users\me\otel-token}'`. Double each backslash inside double quotes. `\secrets\otel-token` starts at the config drive's root. UNC paths such as `\\server\share\otel-token` work.
- Missing or unreadable files prevent loading just like unset variables. The error names the config file, line, and attempted path without revealing contents.
- Changes to the referenced file take effect only when the config reloads, for example after a config edit or `/reload`.

## Hot reload

The terminal UI applies edits to config files, skills, commands, and [system prompt profiles](/docs/system-prompts/) shortly after you save them.

- The footer reports reloads, failures, pending restarts, and changes that need `/reload`. It names files, keys, and changed `caudra.toml` tables without showing values. Unchanged saves and Caudra's own edits, such as `/mcp` switches, produce no notice.
- Tabs in another directory, including tabs a hub opens, follow that directory's `permissions.toml`, `mcp.toml`, and commands independently. All tabs use global settings and the terminal UI's project `caudra.toml`.
- The terminal UI, `caudra serve`, `caudra node`, `caudra acp`, and headless runs watch personal skills, profiles, and custom commands, including `~/.config/caudra/skills/` and [hub library](/docs/skills/#hub-library) copies. ACP clients receive `available_commands_update`.
- Outside the terminal UI, other config files apply at startup except for edits from [node pages](/docs/serve/nodes/#manage-a-node).

| What changed | When it applies |
|--------------|-----------------|
| `caudra.toml` | [`[decisions]`](#decisions), [`[web]`](#web), [`[websearch]`](/docs/web-search/), `ui.show_decisions`, [`plugins.skill.pstack`](/docs/skills/#pstack), [`plugins.skill.mattpocock`](/docs/skills/#mattpocock), [`plugins.skill.emil`](/docs/skills/#emil), and [`plugins.skill.knowledge_work`](/docs/skills/#knowledge-work) at once, in every open session. `[agent]` and [`[images]`](#images) settings and [`[autopilot]`](/docs/autopilot/#budgets) limits from the next turn. Other tables after `/reload`. `[experimental]` after a restart. |
| `permissions.toml` | Before the next tool call. |
| `mcp.toml` | At once. New servers start, even when Caudra started with none. Removed and disabled servers stop, and changed servers restart. The other servers keep running. |
| `providers.toml` | The next time Caudra reads it, such as when a model list opens. An edit to the active [decision endpoint](/docs/providers/#decision-endpoints) applies at once, and removing its table turns decisions off. Running sessions also follow a change of the active decision endpoint made elsewhere, such as in the web UI, with `caudra decisions`, or in another terminal, and a change of what the managing hub lends or of its key. |
| `decisions/permission.json` | At once. See [Question overrides](#question-overrides). |
| Skills | At once. |
| System prompt profiles | From the next turn. |
| Custom commands | At once. |
| `init.lua` | After `/reload`, which runs it again. A changed script never runs by itself. A changed project script runs only after you [trust it](/docs/plugins/#project-trust) again. |
| Global `.env` | `{env:NAME}` references follow it at once. `[websearch]` takes up both its references and the backend variables it leaves to the environment, such as `SEARXNG_URL`. Shell commands and other keys read from the environment keep their startup values until a restart. |
| Files that `{file:PATH}` reads | When the config file that names them reloads. Caudra does not watch them. |
| Project `.env` | At once, in the stdio servers of its `mcp.toml`, which restart. A new variable needs your [trust](/docs/mcp/#project-server-trust) first. |

### The prompt cache

Providers cache tool definitions, the system prompt, and the conversation in that order.

Normally you pay full price only for new input. Changing the definitions or prompt costs a full read of the conversation. Claude charges 10% of the fresh token rate for cache reads and 125% for writes, so that prompt costs about 12 times a cache hit. `/usage` shows a lower [cache hit rate](/docs/token-economy/#cache-hit-rate).

Caudra keeps the first request's definitions and system prompt until a rebuild. Current permissions, MCP settings, and tool restrictions still apply. The model learns about edits through a [reminder](#what-the-model-is-told) that costs only its own tokens.

### When Caudra rebuilds

A rebuild updates tool definitions and the system prompt to match the current configuration.

Without pending changes, the cache remains valid. Any number of pending edits costs one full read, including [instruction file](/docs/context/#instruction-files) edits and [memory notes](/docs/memory/#when-the-view-changes) from other sessions.

These events already change the request or lose the cache:

| Moment | Why then |
|--------|----------|
| Compaction | The conversation is new. |
| Switching model or provider | Each model keeps its own cache. |
| Switching the system prompt profile | The system prompt changes with it. |
| Changing the thinking level | Claude's cache of the conversation does not survive a change to the thinking settings. |
| Switching mode | The first switch to plan adds the `plan` tool. Later switches rebuild the same definitions, so the cache holds unless an edit is pending. |
| The cache expires | Claude keeps a cache for five minutes after the last request that used it. Caudra counts from the end of the turn, so it rebuilds a little late rather than too early. Other APIs give no fixed lifetime, so Caudra never rebuilds on a timer for them. Nor does it while the conversation holds Claude thinking, which is signed over the system prompt, so a rebuild would make Claude drop it. |

You can also trigger a rebuild while the conversation is cached.

- [Revert the conversation](/docs/sessions/revert/#conversation-revert) to an earlier message.
- Use `/cd` to load the new directory's instructions and memory.
- Run `/reload` to apply all pending changes.

MCP connections, failures, and tool changes update only the [`# MCP servers` reminder](/docs/mcp/#code-mode). The `code` tool stays available.

To preserve the cache during a long task, save edits and wait for the next rebuild. To use a reenabled tool immediately, run `/reload`.

### What the model is told

With your next message, the model gets a [`# Configuration changed` reminder](/docs/context/#what-caudra-writes-on-your-behalf) covering all changes since the last rebuild.

| Change | Effect |
| --- | --- |
| Removed tool | Calls fail. |
| New tool | The model sees the first sentence of its description and can call it after the next rebuild. |
| Changed definition, such as `skill` after adding a skill | Calls use the current definition. |
| System prompt | The model applies a diff to the original text. |

Each reminder replaces earlier ones. After a rebuild or a return to the original settings, a short reminder cancels the previous notice. `# Instructions changed` and `# Memory updated` follow the same rules for instruction files and memory.

### When a file breaks

If a reload fails, Caudra keeps the last valid settings except for `permissions.toml`.

- The footer names the file and error. Click the red status item, such as `[caudra.toml invalid]`, for the error and its effects. It stays until the file loads.
- `[system prompts invalid]` means sessions keep their loaded profiles.
- An invalid `permissions.toml` blocks all tool calls until it loads again.

### Project files that grant access

Changes under `.caudra/` that grant access need review because both the agent and the repository can edit those files.

| Status bar | Review |
| --- | --- |
| `[review permissions]` | Changed rules in `permissions.toml` invalidate [project trust](/docs/permissions/rules/#toml-policy). Allow rules stay off until review in `/permissions`. |
| `[review MCP]` | Approve the changed [project server](/docs/mcp/#project-server-trust) in `/mcp` if it requires review. |
| `[review init.lua]` | Read the files the notice names. A [changed project script](/docs/plugins/#project-trust) waits for `/init-lua trust` before it runs. |

Select the status item to open the review. No dialog opens automatically. Changes that only remove access apply immediately.

### Examples

These edits start with a cached conversation in an open session.

#### Add an MCP server

Adding [`analytics`](/docs/mcp/#http) to `~/.config/caudra/mcp.toml` starts it alongside `github` at once.

The footer shows `Reloaded mcp.toml`. The next request reuses the cached conversation and includes the updated server list with your message:

```text
<system-reminder>
# MCP servers

Call these with the `code` tool: `await <server>.<tool>(...)`. This list is complete: do not guess other names.

## analytics (connected, 1 tool)
- run_query(input: { sql: string }): Promise<any>: Run a read-only SQL query against the warehouse.
## github (connected, 1 tool)
- list_issues(input: { owner: string; repo: string }): Promise<any>: List the open issues of a repository.
</system-reminder>
```

The model can call the new tool through `code` at once.

#### Turn off an MCP server

Disabling a server in `/mcp` stops it immediately without a footer notice.

Caudra saves `mcp.toml` and keeps the cache. The next list omits the server. If none remain enabled, a reminder tells the model to ignore the old list.

#### Switch to plan mode

Pressing `Tab` to enter Plan mode keeps `code` available and blocks disallowed MCP calls.

Running MCP servers leave tool definitions unchanged. Only the first switch adds `plan` and costs a full read of the conversation.

#### Disable a tool

This `caudra.toml` edit blocks `websearch` and all `analytics` tools from the next turn:

```toml
[agent]
disabled_tools = ["websearch", "analytics.*"]
```

The footer shows `Reloaded caudra.toml · [agent] from the next turn`. The reminder lists the tools as removed. Their definitions stay cached until the next rebuild.

#### Edit a system prompt profile

Editing `~/.config/caudra/system-prompts/review.md` while a session uses `review` shows `Reloaded system prompts` in the footer.

The model keeps its original prompt and receives a diff:

```text
The system prompt changed. The diff below is authoritative: apply it to what the system prompt says, and follow the result.

+1 -1
--- system prompt
+++ system prompt

  Prioritize correctness bugs, regressions, and missing tests.
- Do not edit files unless the user explicitly asks.
+ Do not edit files. Report each finding with its file and line.
```

Each edit sends the full diff since the last rebuild. After a large rewrite, `/reload` updates the system prompt so later edits send smaller diffs.

`/system-prompt` shows the text the provider received until the next rebuild. A notice above it marks the changed profile.

#### Add a skill

Creating `~/.config/caudra/skills/git-release/SKILL.md` makes the skill available immediately.

The footer shows `Reloaded skills`. The reminder shows the new skill in a diff of the `skill` tool description. The cache remains valid.

#### Edit an instruction file

Adding a rule to [`AGENTS.md`](/docs/context/#instruction-files) sends the model a diff in `# Instructions changed`. The cached system prompt retains the original until the next rebuild.

#### Break the permissions file

A typo in `permissions.toml` blocks every tool call until the file loads again.

The footer gives the error and the status bar shows a red `[permissions.toml invalid]`. Permission rules stay outside the tool definitions and system prompt, so the cache remains valid.

#### Put a file back

Restoring the original file before your next message sends no reminder. If a turn ran between saves, the next turn tells the model to disregard the first reminder.

## Experimental features

Lua plugins are experimental and off by default.

To enable them, add this setting to the global `caudra.toml` and restart Caudra:

```toml
[experimental]
lua_plugins = true
```

| Key | Default | Turns on |
|-----|---------|----------|
| `lua_plugins` | `false` | Every use of Lua: [plugins](/docs/plugins/), the [Lua API](/docs/lua-api/), global and project `init.lua`, and the `caudra-plugin-dev` skill. `--no-plugins` still turns Lua off for one run. |

- Even an empty `[experimental]` invalidates `.caudra/caudra.toml`, so repositories cannot enable Lua.
- `/reload` and session changes keep the startup value.
- With Lua off, Caudra hides `/init-lua`. Typing it shows how to enable Lua.

## Migrating from Lua settings

Settings previously passed to `caudra.setup()` in `init.lua` now belong in the same scope's `caudra.toml`.

Without `lua_plugins`, one notice lists skipped scripts. Caudra leaves them unread and unchanged.

Keep the keys and values. Put top-level settings first and convert nested tables to TOML tables:

```lua
caudra.setup({
    always_fast = true,
    ui = { theme = "tokyonight" },
    agent = { disabled_tools = { "websearch" } },
})
```

```toml
always_fast = true

[ui]
theme = "tokyonight"

[agent]
disabled_tools = ["websearch"]
```

- Convert lists to arrays and deeper tables to dotted headers such as `[agent.steering.rules.repetition]`.
- Quote keys with special characters, as in `[agent.steering.models."openai/gpt-5"]`.
- Omit keys set to `nil`.

To keep `init.lua`, enable [experimental Lua plugins](#experimental-features). `caudra.setup()` then [overrides](#configuration) settings in the same scope's `caudra.toml`.

## Full Reference

`caudra.toml` groups settings by table.

### Top-level

Session defaults go before the first table header.

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `always_yolo` | bool | `false` | Start every session with YOLO mode, which skips permission prompts while deny rules still apply. Global config only |
| `always_auto` | bool | `false` | Start every session with Auto permission mode, which keeps required prompts and screens unmatched calls. Global config only. Screening runs only while a decision endpoint is active |
| `always_fast` | bool | `false` | Start every session with fast mode, on the models that sell a fast tier (ignored otherwise) |
| `always_thinking` | bool \| string | unset | Start every session with extended thinking (true/"adaptive", "off", an effort level ("minimal" to "max"), or a token budget) |

### `ui`

`[ui]` controls the terminal display and input.

| Field | Type | Default | Env | Min | Description |
|-------|------|---------|-----|-----|-------------|
| `splash_animation` | bool | `true` | - | - | Show splash animation on startup |
| `scrollbar` | bool | `true` | - | - | Show vertical scrollbar in scrollable areas |
| `touch` | string | `auto` | - | - | Touch-friendly pointer handling: auto, on, or off. Widens the scrollbar's hit zone so a finger can tap it, scrolls one line per wheel event instead of mouse_scroll_lines, and leaves text selection to the terminal. Auto detects Termux around Caudra itself, which SSH does not carry, so set this to on when reaching Caudra from a phone over SSH |
| `notifications` | string | `auto` | - | - | Terminal notification method: auto, osc9, bell, or off. Auto reports OSC 7501 program status when supported, otherwise uses OSC 9 or BEL. Native Herdr or Orca reporting takes precedence in their panes. Explicit osc9, bell, and off skip program status detection |
| `math` | string | `unicode` | - | - | How LaTeX maths renders: unicode (approximate with Unicode) or raw (show the LaTeX source) |
| `mermaid` | string | `unicode` | - | - | How mermaid flowcharts render: unicode (draw them with box-drawing characters) or off (leave the fence as code) |
| `inline_images` | string | `auto` | - | - | How the transcript draws images that `view_image` reads, `image_generate` saves, and markdown names with `![alt](path)`: auto (Kitty graphics where the terminal supports them, coloured quadrant blocks anywhere else), kitty, blocks, sextants (sharper blocks, for fonts and terminals that draw Unicode 13 sextants, such as Ghostty, kitty, WezTerm, and foot), or off (show only the caption, and `false` also turns them off). Markdown images are read from local files only and never fetched |
| `flash_duration_ms` | u64 | `10000` | - | - | Duration of ordinary status-bar messages (ms). Confirmation prompts use a fixed 3-second window |
| `which_key_delay_ms` | u64 | `250` | - | - | How long Ctrl+X waits before listing the chords it can still reach (ms). 0 shows the list at once |
| `tooltips` | bool | `true` | - | - | Show a tooltip when the mouse rests on a footer chip, a composer, queue or permission prompt control, an icon, a cut-off name or a paste token |
| `pointer_shapes` | bool | `true` | - | - | Change the mouse pointer over the TUI: a hand over clickable controls, a text cursor over selectable text, resize arrows over workbench dividers. Needs a terminal that supports OSC 22 pointer shapes, such as kitty, Ghostty or foot. Not sent inside tmux, screen or Zellij |
| `typewriter_ms_per_char` | u64 | `4` | - | - | Typewriter effect speed (ms/char) |
| `mouse_scroll_lines` | u32 | `3` | - | 1 | Lines per mouse wheel scroll |
| `scroll_card_lines` | u32 | `10` | - | - | Rows of body a shell, code or task card draws. The window follows new output while it sits at the bottom and pauses when scrolled up. Click inside a window to give it the wheel, which passes back to the transcript at either edge, and drag the bar in its last column to move it directly. `0` turns scrolling off, restoring the `ui.tool_output_lines` budget for those tools. A write is never windowed: it is drawn whole at any setting, as the file it created or as the diff of what it replaced |
| `always_collapsed` | string[] | `["file_read", "file_glob", "file_grep", "file_index", "webfetch", "source_code_context", "source_code_refs", "history.search", "history.read", "history.sessions", "tool_output", "skill", "execution_environment", "list_sessions", "read_topic", "hooks.list", "hooks.history", "memory_read", "plan_read", "task_control_read"]` | - | - | Tools whose card never opens on its own: the call stays a single row in every view mode until you click it. A server-qualified name still matches, so `file_read` also covers `mcp_File_read`. A `code` snippet's history calls are named `history.search`, `history.read`, and `history.sessions`, its hook reads `hooks.list` and `hooks.history`, and its `host.environment` call is `execution_environment`. `memory_read`, `plan_read`, and `task_control_read` cover only the calls of `memory`, `plan`, and `task_control` that read, and leave the calls that change something open. The bare tool name covers all of its calls. Set to `[]` to opt out |
| `max_input_lines` | u32 | `20` | - | 1 | Maximum visible input lines |
| `show_thinking` | bool | `true` | - | - | Show full model reasoning live and persisted. Turn this off to start every reasoning block collapsed behind a Thinking or Thought header that can be clicked to expand |
| `thinking_lines` | u32 | `10` | - | - | Rows of body an open reasoning block draws. The window follows the reasoning while it streams and pauses when scrolled up, and a footer reports how much sits above and below. Click inside a window to give it the wheel, which passes back to the transcript at either edge, and drag the bar in its last column to move it directly. Click the footer to follow again. A finished block stays on its last rows until you move it. `0` draws every block whole |
| `show_reminders` | bool | `true` | - | - | Show the messages Caudra writes into the conversation on your behalf: standing reminders, goal check-ins, nudges, and continuations. Each is one dim row that expands on click to the exact text the model was sent. Turn this off to keep the transcript to the conversation alone |
| `show_decisions` | bool | `true` | - | - | Show what the decision engine changed or is deciding. A decision about a tool call is a chip on the call's card, such as `◆ reranking…` while the engine works and `◆ reranked` once it answers, and clicking the chip shows the candidates and scores behind it under the card's header. A decision about a turn, such as a skill suggestion or a skipped goal check, is a row that expands on click. Failures say the default applied, and `shadow` marks what a feature in shadow mode would have done. The model never sees them |
| `clock_format` | String | `system` | - | - | Clock format for timestamps: "12h", "24h", or "system" (follow the OS preference, 24h when unknown) |
| `update_check` | bool | `true` | `CAUDRA_ENABLE_UPDATE_CHECK` | - | Check GitHub releases in the background at interactive startup and show a banner above the prompt when a newer version is available. Uses a shared 24-hour cache and never installs automatically. Set false to disable |
| `update_channel` | string | `auto` | - | - | Release channel: `auto` follows stable from a stable build and preview from a prerelease, including graduation to stable. `stable` excludes prereleases. `preview` includes prereleases and stable releases |
| `changelog_on_update` | bool | `true` | - | - | After an update, show what is new in the releases since the one you last ran, once, the next time the terminal UI starts with nothing else to show. `/changelog` shows the notes at any time. Set false to keep them to `/changelog` |
| `default_mode` | string | `plan` | - | - | Mode a new session opens in: `plan`, where the agent writes only the plan file until you switch, or `build`. Applies to the terminal UI and to sessions started from the web UI or the app, which can pick the other mode. A resumed session reopens in the mode it was left in, and `/new` in an idle tab keeps that tab's mode. `--print` and other ACP editors start in build |
| `theme` | string | unset | - | - | Name of the color theme to load at startup, overriding the theme you last picked with `/theme`. Unset keeps your last pick |
| `theme_light` | string | unset | - | - | Light theme to pair with `theme`, in place of the one from the pairing table or for a theme that has no pair. `theme` becomes the dark half |

### `ui.theme`

`ui.theme` overrides your last `/theme` choice at startup.

Without it, Caudra keeps your selection, initially `caudra-dark`. Unknown names produce a warning and are ignored.

Available themes: `ayu_dark`, `ayu_light`, `ayu_mirage`, `carbonfox`, `catppuccin_frappe`, `catppuccin_latte`, `catppuccin_macchiato`, `catppuccin_mocha`, `caudra-dark`, `caudra-light`, `dark_daltonized`, `dracula`, `everforest_dark`, `fleet_dark`, `github_dark`, `gruvbox`, `gruvbox_light`, `kanagawa`, `kanagawa_ink`, `kanagawa_plum`, `material_darker`, `monokai_pro`, `night_owl`, `nightfox`, `nord`, `onedark`, `rose_pine`, `rose_pine_dawn`, `rose_pine_midnight`, `rose_pine_moon`, `solarized_dark`, `solarized_light`, `tokyonight`, `vscode_dark_plus`, `zenburn`.

Custom `themes/<name>.toml` files in your config directory, such as `~/.config/caudra/themes/`, override matching built-in names.

Themes use 24-bit color. On a terminal without truecolor, Caudra uses the nearest of 256 colors. If it detects the terminal wrongly, set `CAUDRA_TRUECOLOR=1` for truecolor or `CAUDRA_TRUECOLOR=0` for 256 colors.

Selecting either theme in a pair follows the terminal's light or dark mode.

- Pairs: `ayu_dark` and `ayu_light`, `catppuccin_mocha` and `catppuccin_latte`, `caudra-dark` and `caudra-light`, `gruvbox` and `gruvbox_light`, `rose_pine` and `rose_pine_dawn`, `solarized_dark` and `solarized_light`. Other themes stay fixed.
- Reported mode changes apply immediately to this session. Your `/theme` choice stays saved.
- Caudra checks again when the terminal regains focus or changes size, so reattaching a multiplexer to another terminal updates the theme.
- A terminal that cannot report its mode is asked for its background color instead.

Mosh drops the request for mode reports. Enable reports before connecting and disable them afterward:

```sh
printf '\033[?2031h'; mosh user@host; printf '\033[?2031l'
```

### `ui.theme_light`

`ui.theme_light` pairs any `ui.theme` with a light theme, replacing any built-in pairing.

```toml
[ui]
theme = "tokyonight"
theme_light = "catppuccin_latte"
```

Without `ui.theme`, the last `/theme` selection supplies the dark theme.

### `ui.update_check`

By default, the interactive UI checks GitHub releases in the background at startup.

A one-line banner above the prompt shows the new version and install command in every session of that process. Headless and ACP runs skip the check. Nothing installs without your confirmation.

| Setting | Startup check |
| --- | --- |
| `ui.update_check = false` | Off |
| `CAUDRA_ENABLE_UPDATE_CHECK=0` | Off for this run |
| `CAUDRA_ENABLE_UPDATE_CHECK=1` | On even when config says `false`. Asks GitHub instead of reusing an earlier answer, so a new release shows at once |
| Empty variable | Uses config |

For Homebrew, Nix, or Cargo installations, use that package manager. Otherwise:

1. Click the banner text or run `/update`.
2. Confirm to stop all sessions, install the release, and restart with the same tabs and flags.

- `agent.resume_interrupted` controls whether interrupted work resumes. If nothing installs, sessions reopen with a warning. `--ephemeral` exits instead of restarting.
- `caudra rollback` restores the previous binary and licenses.
- `×` or `/update dismiss` hides the banner across sessions until exit. It returns at startup if the release is still newer.

GitHub receives your IP address and standard request metadata. The user agent includes version, OS, architecture, and commit, for example `caudra/0.2.0 (linux; x86_64; 1a2b3c4)`. Checks exclude session data and machine identifiers.

Disabling checks leaves model provider requests and `websearch` calls to Exa unchanged. Long sessions check `models.caudra.ai` daily for [model updates](/docs/providers/#model-list) unless `models.refresh = false`.

### `ui.update_channel`

`ui.update_channel` selects which GitHub releases qualify for updates.

| Channel | Releases | Manual update |
| --- | --- | --- |
| `"auto"` (default) | Stable for stable builds, preview for prereleases. Returns to stable after a stable update. | `caudra update --channel auto` |
| `"stable"` | Stable only | `caudra update --channel stable` |
| `"preview"` | Prereleases and stable releases | `caudra update --channel preview` |

The banner command shows the resolved `stable` or `preview` channel. Manual updates bypass the startup cache and opt-out.

### `ui.changelog_on_update`

By default, the first interactive start after an update shows [release notes](/docs/release-notes/) for every release since your last version.

- Caudra reads this setting at startup. Notes open once per update across processes. New installs skip them.
- Command-line prompts, runs that exit on completion, and login or trust dialogs defer notes to the next start.
- `/changelog` opens those notes anytime. `/changelog all` shows all releases. Press `g` to switch views or `o` to open the current release on GitHub.

### `ui.tool_output_lines`

`ui.tool_output_lines` sets how many terminal rows an open tool card shows before reporting hidden rows.

Wrapped lines count once per row. Click the card to see all output. Values are integers of at least 1.

- `bash`, `code`, and `task` apply only when `ui.scroll_card_lines` is `0`. Otherwise that setting fixes the window height.
- `file_write` shows new files in full. For edit, patch, and overwrite diffs, `write` sets a minimum. Raising it changes only diffs long enough to shorten.
- MCP cards always show the arguments and full answer.

| Field | Default | Tools |
|-------|---------|-------|
| `bash` | 5 | `shell` |
| `code` | 5 | `code` |
| `task` | 12 | `task`, `task_control` |
| `index` | 3 | `file_index`, `source_code_context`, `source_code_refs`, `code_intel` |
| `grep` | 3 | `file_grep`, `file_glob` |
| `read` | 3 | `file_read` |
| `write` | 7 | `file_write`, `file_edit`, `file_apply_patch`, `image_generate`, `memory`, `plan`, `sheet`, `drawing`, `graph`, `typst`, `pdf`, `docs` |
| `web` | 3 | `webfetch`, `websearch` |
| `other` | 3 | `batch`, `browser`, `commission`, `computer`, `execution_environment`, `html_render`, `list_sessions`, `publish_message`, `question`, `read_topic`, `request_secret`, `send_message`, `skill`, `todo_write`, `tool_output`, `view_image`, `work_assignment` |

### `agent`

`[agent]` controls agent behavior and tool limits.

| Field | Type | Default | Min | Description |
|-------|------|---------|-----|-------------|
| `system_prompt_profile` | String | `builtin` | - | Default user system prompt profile from the system-prompts config directory |
| `max_output_bytes` | usize | `51200` | 1024 | Host-enforced default max tool-result size (bytes) |
| `max_output_lines` | usize | `2000` | 10 | Host-enforced default max tool-result lines |
| `compaction_buffer` | u32 \| string | 20%, or 10% when the model's window excludes output. On a window that includes output, at least the model's output allowance, up to half the window | - | Context reserved for compaction: token count or percent of the context window (e.g. "20%") |
| `compaction_instructions` | String | unset | - | Extra instructions appended to the compaction summary prompt |
| `post_compaction_instructions` | String | unset | - | Extra instructions the agent receives after any compaction (e.g. re-read plan.md) |
| `compaction_requirements` | bool | `true` | - | Append a `# User requirements` section to every compaction summary: what the user asked for, constrained, and decided, read from their own messages and answered questions across every earlier compaction, and extracted by the Extract model so the conversation model never sees the request |
| `background_reminder_turns` | u32 | `0` | - | Committed main-agent response groups between unchanged active background-work reminders. 0 disables only the periodic refresh and keeps state-change and post-compaction reminders |
| `todo_reminder` | bool | `true` | - | Before the main agent hands control back with pending or in-progress todos and no background work running, remind it once per run, repeating the full todo list, to verify the work and update the list |
| `work_nudge_compactions` | u32 | `2` | - | Compactions within one request, with no work started since it, before Caudra reminds the agent to act: make a change or delegate one in build mode, write the plan or ask in plan mode, report in a read-only task. Repeated at every compaction after that. 0 disables |
| `todo_nudge_edits` | u32 | `3` | - | Successful file edits or build-mode task delegations, across at least two files, since the latest request before Caudra reminds the main agent to start a todo list. Caudra sends it once per request, and never after the agent called `todo_write` for that request or while the list has open items. 0 disables this trigger |
| `todo_nudge_rounds` | u32 | `8` | - | Tool-call responses since the latest request before Caudra reminds the main agent to start a todo list, whatever the tools did. Parallel calls and a `batch` count as one. Shares the once-per-request limit of `todo_nudge_edits`. 0 disables this trigger |
| `shell_wait_nudge_minutes` | u32 | `30` | - | Minutes a background shell may run before Caudra asks the agent waiting on it whether to keep waiting or to check whether the command hangs. Repeated at every further interval while it runs. Foreground shells are never nudged. 0 disables |
| `task_model_choice` | bool | `true` | - | Let the main agent choose a model and reasoning level for each `task` call, such as when you ask it to run work on a named model. When off, `task` has no `model` or `thinking` argument and tasks run on the Subagent model or a profile's pin |
| `deferred_questions` | bool | `true` | - | Let the main agent ask a `question` without waiting for the answer, so it keeps working while the form waits for you. The answer reaches it later, and you can also put a waiting question off with F4. When off, every question waits for its answer |
| `shell_foreground_limit_secs` | u64 | `600` | 1 | How long a shell call waits for its command before a command still running moves to the background and the call returns a receipt. The command keeps running until it exits or reaches its own timeout |
| `shell_max_concurrent` | usize | `32` | 1 | Most foreground shell commands this Caudra process runs at once, across every session and subagent. Another call waits, and its card says so, until one finishes or moves to the background. Background commands do not count |
| `shell_eta` | bool | `true` | - | Show an ETA on a shell card and in `/shells`, from a small model trained on this machine's past shell runs. It only labels the command: timeouts and delivery never change. When off, nothing is predicted or recorded |
| `generate_titles` | bool | `true` | - | Name a new session by summarizing its first prompt with the Title model |
| `summarize_memory` | bool | `true` | - | Summarize memory notes in the background with the Memory model, so the memory view in the system prompt stays within its budget. When off, new notes reach the view only as titles and `memory search` still finds them |
| `memory_nudges` | bool | `true` | - | Remind the main agent to save a memory note after a failed command passes, a long search ends in an edit, the user corrects it, or the context nears compaction. Reminders thin out as the project's notes grow and stop once the agent saves notes without them |
| `stale_read_check` | bool | `true` | - | Block a write to a file that changed on disk since it was read, and point a failed edit or patch at the change |
| `tool_json_repair` | bool | `true` | - | Repair malformed tool JSON syntax locally, with one bounded, isolated model fallback. This works independently of eager dispatch |
| `eager_tool_dispatch` | bool | `true` | - | Start tools and batch children as soon as their complete arguments arrive, instead of waiting for the whole message |
| `shell_output_filter` | bool | `true` | - | Filter completed model-facing shell output with built-in rules |
| `shell_workdir_redirect` | bool | `true` | - | Refuse shell commands with a leading literal `cd ... &&` in favor of the shell `workdir` parameter. Set to `false` to disable this nudge independently of `shell_native_redirect` |
| `shell_native_redirect` | string | `enforce` | - | What happens when a shell command only re-implements a native tool, such as bare `rg` or `cat`: `enforce` refuses it and names the tool to call instead, `annotate` only logs the finding, `off` disables the check. A command using any flag the native tool cannot express is never affected |
| `cache_warming` | string | `running` | - | Keep the prompt cache from expiring by re-sending the last request with no output, on the Anthropic API only: `running` while a run waits on a long tool, subagent, question or permission prompt, `idle` also for up to 30 minutes after it ends, `off` never. Each refresh is billed as a cache read. Global config only |
| `resume_interrupted` | string | `auto` | - | What reopening a session does with work cut off when Caudra stopped (a crash, a kill, or quitting mid-turn): `auto` resumes the main turn and its tasks at once, `ask` offers to, `off` only says what was interrupted. `auto` asks instead when a resume already crashed once, when the work is older than `resume_max_age_hours`, or when automatic wakes are suppressed. The same setting decides whether a turn that a paused space or a spent budget stopped goes on by itself |
| `resume_max_age_hours` | u64 | `24` | 1 | Hours after which `resume_interrupted = "auto"` asks before resuming interrupted work instead of resuming it |
| `continual_learning` | bool | `true` | - | Learn from your conversations in the background: after enough new prompts, the Learn model reads them and keeps durable conventions, setup facts and preferences in the instruction files and memory notes. A project config can turn it off, never on |
| `learning_targets` | string[] | `["project", "local", "global", "memory"]` | - | Where continual learning may write: `project` (the committed AGENTS.md), `local` (AGENTS.local.md), `global` (~/.config/caudra/AGENTS.md), `memory` (memory notes). A project list can only narrow the global one |
| `disabled_tools` | string[] | `[]` | - | Tools to withhold from the model: built-in names, Lua plugin tools, `server.tool`, or `server.*` for a whole MCP server. A project list extends the global one |

### `agent.messaging`

`[agent.messaging]` controls messages between sessions.

| Field | Type | Default | Min | Description |
|-------|------|---------|-----|-------------|
| `inbound` | string | `auto` | - | Inbound agent messages: `auto` accepts every agent session linked to your hub and holds scripts and webhooks, `accept` also delivers scripts, `hold` requires approval, `refuse` rejects messages. Project settings may only tighten policy: accept < auto < hold < refuse. Accepting messages can start billable turns |
| `inbound_per_minute` | usize | `64` | 1 | Most peer messages a session admits per minute from all senders together. Project settings may only lower it |
| `sender_per_minute` | usize | `16` | 1 | Most peer messages a session admits per minute from one sending session. Project settings may only lower it |
| `publish_per_minute` | usize | `16` | 1 | Most topic and broadcast publications a session sends per minute. Project settings may only lower it |
| `max_fanout` | usize | `32` | 1 | Most live sessions one topic or broadcast publication reaches. Extra recipients are skipped and counted. Project settings may only lower it |
| `history_days` | u64 | `30` | 1 | Days the hub's message history keeps a message. The newest message on each topic outlives this until `history_max_messages` evicts it. Read from the global config of the hub's machine only |
| `history_max_messages` | u64 | `50000` | 1 | Most messages the hub's message history keeps, dropping the oldest first. Read from the global config of the hub's machine only |

### `agent.shell_env`

`/env` controls which host variables reach local [shell commands](/docs/cli/#forwarding-more-variables).

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `pass` | string[] | `[]` | Host variables forwarded to local shell commands: exact names or NAME_* prefixes, never a bare *. Values come from Caudra's environment and the global .env, never a project .env |
| `set` | table | `{}` | Values set for local shell commands. {env:NAME} reads Caudra's environment and {file:PATH} reads a file. A value here wins over pass |

Only the global `caudra.toml` accepts `[agent.shell_env]`. Even an empty table invalidates `.caudra/caudra.toml`. This prevents repositories from forwarding your credentials.

### `agent.steering`

Steering repairs unusable replies and advises the model about repetition and unnecessary tool calls.

All rules start enabled. Every `[agent.steering]` field is optional.

| Field | Type | Default | Min | Max | Description |
|-------|------|---------|-----|-----|-------------|
| `enabled` | boolean | `true` | - | - | Master switch for automatic steering, including truncation recovery and repeat-policy blocking. |
| `max_recoveries` | integer | `32` | 0 | 1024 | Corrective continuations per externally initiated invocation. Zero prevents optional recovery continuations. |
| `max_advisories` | integer | `4` | 0 | 1024 | Advisory injections per invocation. Zero suppresses advisories. |
| `max_stalled_turns` | integer | `5` | 0 | 1024 | Consecutive turns carrying neither a tool call nor visible text before the run ends, whichever rule intervened. Zero disables the backstop. |
| `rules` | table | `{}` | - | - | Overrides by rule name, listed below. Omission uses built-in defaults. |
| `models` | table | `{}` | - | - | Up to 256 exact `provider/model-id` keys, each with its own overrides. |

#### Rules

Each steering rule handles one response pattern.

| Rule in `rules` | Behavior |
|-----------------|----------|
| `truncation` | Continue output cut off by the response token limit, up to 3 corrective requests per externally initiated invocation. |
| `empty_response` | Continue after empty output, with separate per-episode limits after recent tools and while idle. |
| `repeated_tool_call` | Refuse the third consecutive identical top-level tool name/input before execution. Native batch children do not acquire this hard blocker. |
| `protocol_mismatch` | Correct an explicit provider tool-use indication with no actual tool calls, up to 2 continuations per episode. |
| `missing_task_report` | Request a missing task summary or required structured report, up to 2 corrections. |
| `abandoned_turn` | Continue a turn that ended by announcing work the response never performed, up to 2 continuations per episode. Spending the allowance accepts the text rather than failing the turn. |
| `repetition` | Advise on short exact tool cycles, including normalized native batch leaf calls, or repeated normalized assistant text. |
| `tool_planning` | Advise after consecutive failed tool attempts across responses, including attempts with different tools or inputs. Any successful tool result ends the failure episode. Repeating a successful call is insufficient. |
| `relative_paths` | Suggest up to two shorter relative forms when file, patch, source-code, or shell `workdir` paths spell out the working directory or its parent. The hint appears once per context. |

Advisories have a budget separate from recoveries. Advice accompanies a request that was already going out and never reopens a valid final answer.

- A message you send during an empty-response stall gets an answer but does not reset the stall. Only a reply with visible text or a tool call ends it.
- Relative-path hints only suggest. Caudra never rewrites the paths the model sends.

Replies need no JSON format. Tool-like prose, JSON, XML, code blocks, and quoted examples alone trigger neither correction nor execution. Only actual tool calls undergo validation and authorization.

#### Rule fields

Every `agent.steering.rules.<rule>` table accepts the same common fields.

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `enabled` | boolean | `true` | Explicit `false` disables this rule. |
| `prompt` | string | unset | Use built-in guidance when omitted. Custom text must be nonblank and at most 16,384 UTF-8 bytes. |

Custom prompts replace guidance with literal text. Templates and expressions never run. Triggers, budgets, failure details, and enforcement stay unchanged. A prompt cannot authorize a rejected tool call.

Rule-specific values are integers with inclusive ranges. Disable a rule with `enabled = false` instead of setting a positive threshold to zero.

| Field under `rules` | Default | Range | Unit and meaning |
|---------------------|---------|-------|------------------|
| `truncation.max_attempts` | `3` | 1–1024 | Truncation-correction requests per externally initiated invocation, shared across truncation episodes. |
| `empty_response.max_after_tools` | `3` | 1–1024 | Empty-output continuations per episode after recent tool results. |
| `empty_response.max_idle` | `2` | 1–1024 | Empty-output continuations per episode without recent tool results. |
| `empty_response.max_barren` | `1` | 1–1024 | Continuations per episode after a response that carried no content at all. The limit above clamps it. Repeating an unchanged request does not count as a retry. |
| `empty_response.recent_tool_window` | `5` | 1–4096 | Non-padding history messages inspected for recent tool results. |
| `repeated_tool_call.threshold` | `3` | 2–1024 | Consecutive identical top-level calls. Refuse the call reaching this threshold. |
| `protocol_mismatch.max_attempts` | `2` | 1–1024 | Protocol corrective continuations per episode. |
| `missing_task_report.max_attempts` | `2` | 1–1024 | Additional report-correction prompts per task invocation. |
| `abandoned_turn.max_attempts` | `2` | 1–1024 | Continuations per episode after a turn that announced work instead of doing it. |
| `repetition.window` | `24` | 1–4096 | Recent normalized leaf tool calls retained for cycle detection. |
| `repetition.cycle_repeats` | `3` | 2–1024 | Exact repetitions of a tool cycle needed for an advisory. |
| `repetition.max_cycle` | `4` | 2–1024 | Maximum cycle length in leaf calls. Candidate cycle lengths start at 2. |
| `repetition.text_window` | `8` | 1–4096 | Recent completed assistant responses retained for text repetition. |
| `repetition.text_repeats` | `3` | 2–1024 | Matching nontrivial normalized assistant responses needed for an advisory. |
| `repetition.cooldown` | `3` | 1–1024 | Completed model responses between this rule's advisories. |
| `tool_planning.after_calls` | `6` | 1–1024 | Number of most recent leaf tool calls that must all have failed since the last response containing a successful result. |
| `tool_planning.after_responses` | `3` | 1–1024 | Distinct completed model responses represented by those failed calls. |
| `tool_planning.cooldown` | `3` | 1–1024 | Completed model responses between this rule's advisories. |
| `relative_paths.min_saved_chars` | `12` | 1–1024 | Characters a relative form must save over its absolute path before the path is suggested. |

Thresholds must also satisfy these conditions:

- `repetition.window >= repetition.max_cycle * repetition.cycle_repeats`.
- `repetition.text_window >= repetition.text_repeats`.
- `tool_planning.after_calls >= tool_planning.after_responses`.

Even disabled rules reject unknown fields, wrong types, out-of-range values, and incompatible thresholds.

- Cooldowns count completed model responses, not seconds or tool calls.
- Advice looks only at responses to the current request. A new user message, compaction, or model change starts over, so an ordinary conversation is never advised.
- Tool-planning advice asks the model to reconsider tools and choose a useful next action. Plan mode and todo requirements stay unchanged.

#### Global and exact-model overrides

This policy disables repetition guidance except for `openai/gpt-5`, where it raises the threshold and changes tool-planning advice.

```toml
[agent.steering.rules.repetition]
enabled = false

[agent.steering.models."openai/gpt-5".rules.repetition]
enabled = true
text_repeats = 4

[agent.steering.models."openai/gpt-5".rules.tool_planning]
after_calls = 8
prompt = "Reassess your recent tool choices. Choose a different useful action if these calls are not helping."
```

Model entries accept `enabled`, `max_recoveries`, `max_advisories`, `max_stalled_turns`, and `rules` with global types and limits. Nested `models` tables are invalid.

- Keys match exact, case-sensitive `provider/model` IDs up to 512 UTF-8 bytes without sign-in or model discovery. Additional `/` separators are valid if every segment has text.
- Whitespace, control characters, `*`, `?`, `[`, `]`, `{`, `}`, and backslashes are invalid. There are no provider-wide, pattern, capability, or Lua overrides.
- Project fields override global fields by model ID, rule name, and field. Omitted fields and empty tables inherit values. Explicit `0` and `false` override them. `enabled = false` disables an inherited model policy or rule.

Caudra applies the merged settings to the selected `Chat`, `Plan`, or delegated model in this order. Each child uses its own model and budgets.

1. Built-in policy and rule defaults
2. General policy and rule settings
3. Exact model and rule settings

#### Budgets and safety boundaries

Each main request, delegated task, and explicit resume gets separate recovery and advisory limits.

- Restarting resets counts. Automatic continuations, retries, task report corrections, compaction, and queued instructions leave the current allowances unchanged.
- Caudra adds at most one steering message per request. Running out of advisories only stops hints.
- Cancellation, queued user instructions, and outer turn limits take priority. Recovery limits do not bound all agent loops.

One recovery pays for one corrective request, even when tool errors supply all the guidance. Individual rule limits still apply.

| Outcome | Recovery cost |
| --- | --- |
| Empty or truncated output, protocol mismatch, or missing task report | One per correction |
| All calls invalid or all refused for repetition | One per correction. Malformed arguments and schema errors share this budget without separate rules. |
| Mixed calls with useful successes | No replay or charge per call |
| Transport or sign-in retries, ordinary tool failures, permission denials, successful tools, explicit goal evaluation, or manual steering | None |

If required output is still missing at exhaustion, Caudra reports failure and keeps partial output. A valid structured task report survives an empty ending or truncation. It cannot override cancellation, transport or permission failure, or a hard limit.

`abandoned_turn` requests one more reply when a turn would end without a tool call and the text ends in a bare colon or a sentence starting with intent to act.

- Questions, offers, completed actions, conditional promises, code spans, and quotations do not trigger recovery.
- A running task or background job suppresses the request because its report resumes work. Exhausting this rule lets the turn end.

Each truncation correction uses one `rules.truncation.max_attempts` attempt and one `max_recoveries` recovery. Ordinary replies and tool rounds cost neither. The final correction can finish the answer. If another is needed, Caudra reports an error and retains partial output and usage, even with `max_recoveries = 0`.

- `rules.truncation.enabled = false` or disabling steering leaves truncated output as received. Disabled or exhausted truncation never retries through empty-response or task-report repair, even for empty output.
- `enabled = false` on a rule disables only that rule. On `[agent.steering]` it stops recovery, hints, and repetition blocking. Input and schema checks, permissions, mode limits, cancellation, explicit goals, manual steering, and compaction still apply.
- A zero budget stops the corresponding continuations or hints while preserving validation and repetition blocking.

### `provider`

`[provider]` sets the default model and filters available models.

| Field | Type | Default | Min | Description |
|-------|------|---------|-----|-------------|
| `default_model` | String | unset | - | Default model identifier (e.g. `anthropic/claude-sonnet-4-6`) |
| `allowed_models` | string[] | `[]` | - | Glob patterns for permitted qualified model specs. An empty list permits all models |
| `excluded_models` | string[] | `[]` | - | Glob patterns for excluded qualified model specs. Exclusions take precedence |
| `connect_timeout_secs` | u64 | `10` | 1 | HTTP connect timeout (seconds) |
| `stream_timeout_secs` | u64 | `300` | 10 | Longest the server may send nothing before the request is abandoned (seconds) |

### `models`

`[models]` controls model list updates and measurements.

| Field | Type | Default | Env | Min | Description |
|-------|------|---------|-----|-----|-------------|
| `refresh` | bool | `true` | `CAUDRA_MODELS_REFRESH` | - | Check for signed model updates daily in long-running sessions. A project may only disable refresh. The environment variable accepts 0/1, false/true, no/yes or off/on. Cached models remain usable when disabled |
| `url` | String | unset | - | - | Global-only signed model file URL. Project values are ignored. Requires HTTPS, or HTTP to loopback. The signature is fetched from the same URL with .sig appended. Takes effect after a restart |
| `measure_speed` | bool | `true` | - | - | Time every model response to learn how fast each model answers on each server. Caudra keeps the timings and token counts, never the text, in the state database. When off, nothing is timed or recorded. Takes effect after a restart |
| `measure_efficiency` | bool | `true` | - | - | Record what each turn spent and how it ended, for the Efficiency view of the Usage page. Caudra keeps token counts, costs, step and tool counts, never the text, in the state database. When off, nothing is recorded. Takes effect after a restart |
| `speed_half_life_days` | u32 | `3` | - | 1 | Days until a timed response counts half as much toward a model's measured speed. A shorter half-life follows a server that got faster or slower sooner. Takes effect after a restart |

### `storage`

`[storage]` sets session and log storage options.

| Field | Type | Default | Env | Min | Description |
|-------|------|---------|-----|-----|-------------|
| `max_log_bytes_mb` | u64 | `200` | - | 1 | Max total log size (MB). Global config only |
| `max_log_files` | u32 | `10` | - | 1 | Max number of log files to keep. Global config only |
| `max_eager_load_mb` | u64 | `1024` | `CAUDRA_MAX_EAGER_LOAD_MB` | 64 | Largest session Caudra loads all at once (MB), as the terminal UI and forks do, counted in uncompressed payload bytes rather than disk or memory. A larger session refuses to load there, so trim it, raise this, or open it in the web UI |
| `log_level` | string | `info` | - | - | Minimum severity written to the log file: trace, debug, info, warn, or error. RUST_LOG overrides it |
| `input_history_size` | usize | `100` | - | 10 | Number of input history entries to retain. Global config only |
| `ephemeral` | bool | `false` | - | - | Store session data in a temporary directory removed when Caudra exits |

### `[storage.retention]`

`trim` and `forget` keep a [session](/docs/sessions/#retention) if any `restic forget` rule matches.

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `group_by` | string | `directory` | Evaluate policies per working directory (`directory`) or across every session (`none`) |
| `sweep_interval_hours` | u64 | `24` | Hours between background sweeps. A sweep reclaims freed space, and applies `trim` and `forget` when they are set. `0` disables the sweep, and `caudra storage` commands still work |
| `trim` | table | `{}` | Sessions outside this policy lose file revert, retained tool outputs, archives, and large rich outputs but stay resumable. Empty means never trim automatically |
| `forget` | table | `{}` | Sessions outside this policy are deleted. Empty means never delete automatically |

- `keep_last`, `keep_hourly`, `keep_daily`, `keep_weekly`, `keep_monthly`, and `keep_yearly` take counts.
- `keep_within` and `keep_within_hourly` through `keep_within_yearly` take durations such as `"90d"` or `"2y5m7d3h"`.
- Empty `forget` disables automatic deletion.

Only the global `caudra.toml` accepts `[storage.retention]`. Even an empty table invalidates `.caudra/caudra.toml`. A repository cannot delete sessions of your other projects.

### `[storage.snapshots]`

`[storage.snapshots]` limits [change records](/docs/sessions/revert/#limits).

| Field | Type | Default | Min | Description |
|-------|------|---------|-----|-------------|
| `enabled` | bool | `true` | - | Record each tool call's file changes so file revert can undo them. `false` turns recording and file revert off and keeps records already made. `--no-snapshots` overrides this for one run |
| `max_bytes_mb` | u64 | `512` | 1 | Most file data one change record may cover, and the size each workspace's change store is trimmed to. A record over it is refused and its call runs unrecorded. Values above the store's limit are lowered to it, and that limit is the default |
| `max_files` | u64 | `50000` | 1 | Most files one change record may cover, counted after ignore rules. A record over it is refused and its call runs unrecorded. Values above the store's limit are lowered to it, and that limit is the default |
| `max_file_bytes_mb` | u64 | `100` | 1 | Largest file a change record stores. A larger file is left unrecorded, and a file revert across a call that changed it stops with a conflict. Values above the store's limit are lowered to it, and that limit is the default |

- Above `max_files` or `max_bytes_mb`, the call runs without a record.
- Files over `max_file_bytes_mb` stay out of the record.
- Caudra caps values at the storage limits and rejects zero.

### `[telemetry]`

Each `Env` variable overrides its [telemetry](/docs/telemetry/) setting.

| Field | Type | Default | Env | Description |
|-------|------|---------|-----|-------------|
| `enabled` | bool | `false` | `CAUDRA_ENABLE_TELEMETRY` | Master switch |
| `metrics_exporter` | string | `none` | `OTEL_METRICS_EXPORTER` | Where metrics go: `otlp`, `console`, `none`, or a comma-separated mix |
| `logs_exporter` | string | `none` | `OTEL_LOGS_EXPORTER` | Where events go: `otlp`, `console`, `none`, or a comma-separated mix |
| `protocol` | string | unset | `OTEL_EXPORTER_OTLP_PROTOCOL` | OTLP protocol: `grpc`, `http/protobuf`, or `http/json`. Required when an exporter is `otlp` |
| `endpoint` | string | unset | `OTEL_EXPORTER_OTLP_ENDPOINT` | Collector endpoint. HTTP appends `/v1/metrics` and `/v1/logs` |
| `headers` | table | `{}` | `OTEL_EXPORTER_OTLP_HEADERS` | Extra headers sent with every export |
| `timeout_ms` | integer | `10000` | `OTEL_EXPORTER_OTLP_TIMEOUT` | Per-export request timeout (ms) |
| `compression` | string | `none` | `OTEL_EXPORTER_OTLP_COMPRESSION` | Payload compression: `gzip` or `none` |
| `metrics_protocol` | string | unset | `OTEL_EXPORTER_OTLP_METRICS_PROTOCOL` | Metrics-only protocol override |
| `metrics_endpoint` | string | unset | `OTEL_EXPORTER_OTLP_METRICS_ENDPOINT` | Metrics-only endpoint, used verbatim with no path appended |
| `metrics_headers` | table | `{}` | `OTEL_EXPORTER_OTLP_METRICS_HEADERS` | Metrics-only headers, merged over `headers` |
| `metrics_timeout_ms` | integer | unset | `OTEL_EXPORTER_OTLP_METRICS_TIMEOUT` | Metrics-only request timeout (ms) |
| `logs_protocol` | string | unset | `OTEL_EXPORTER_OTLP_LOGS_PROTOCOL` | Logs-only protocol override |
| `logs_endpoint` | string | unset | `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT` | Logs-only endpoint, used verbatim with no path appended |
| `logs_headers` | table | `{}` | `OTEL_EXPORTER_OTLP_LOGS_HEADERS` | Logs-only headers, merged over `headers` |
| `logs_timeout_ms` | integer | unset | `OTEL_EXPORTER_OTLP_LOGS_TIMEOUT` | Logs-only request timeout (ms) |
| `metrics_interval_ms` | integer | `60000` | `OTEL_METRIC_EXPORT_INTERVAL` | How often metrics are exported (ms) |
| `metrics_export_timeout_ms` | integer | `30000` | `OTEL_METRIC_EXPORT_TIMEOUT` | Deadline for one metrics export, retries included (ms) |
| `logs_interval_ms` | integer | `5000` | `OTEL_LOGS_EXPORT_INTERVAL`, `OTEL_BLRP_SCHEDULE_DELAY` | How often queued events are flushed (ms) |
| `logs_max_queue_size` | integer | `2048` | `OTEL_BLRP_MAX_QUEUE_SIZE` | Event queue capacity. Events are dropped and counted when it is full |
| `logs_max_export_batch_size` | integer | `512` | `OTEL_BLRP_MAX_EXPORT_BATCH_SIZE` | Maximum events per export request |
| `logs_export_timeout_ms` | integer | `30000` | `OTEL_BLRP_EXPORT_TIMEOUT` | Deadline for one events export, retries included (ms) |
| `metrics_temporality` | string | `delta` | `OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE` | Metric temporality: `delta` or `cumulative` |
| `service_name` | string | `caudra` | `OTEL_SERVICE_NAME` | `service.name` on the exported resource |
| `resource_attributes` | table | `{}` | `OTEL_RESOURCE_ATTRIBUTES` | Extra resource attributes, such as team or environment labels |
| `metrics_include_session_id` | bool | `true` | `OTEL_METRICS_INCLUDE_SESSION_ID` | Attach `session.id` to metrics. Turn off to keep metric cardinality low |
| `metrics_include_version` | bool | `false` | `OTEL_METRICS_INCLUDE_VERSION` | Attach `app.version` to metrics |
| `log_user_prompts` | bool | `false` | `OTEL_LOG_USER_PROMPTS` | Include prompt text in `caudra.user_prompt` events. Off by default |
| `log_tool_details` | bool | `false` | `OTEL_LOG_TOOL_DETAILS` | Include tool input in `caudra.tool_result` events. Off by default |
| `content_max_length` | integer | `10240` | `CAUDRA_OTEL_CONTENT_MAX_LENGTH` | Character cap on any logged prompt or tool input |

A project's `[telemetry]` table can hold only `enabled = false`. Anything else invalidates `.caudra/caudra.toml`, so a repository cannot choose where your prompts and usage go. The setting turns telemetry off when `caudra` starts in that project. `caudra serve`, `caudra acp` and `caudra node` read only the global table.

### `[worktrees]`

`[worktrees]` selects how [`/worktree`](/docs/worktrees/) creates and removes worktrees.

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `backend` | string | `auto` | What creates and removes worktrees for `/worktree`: `auto` uses Herdr inside a Herdr pane, Orca inside an Orca terminal, and git elsewhere, `git` always runs git |
| `directory` | string | `<data dir>/worktrees` | Where git-created worktrees go, as `<directory>/<repository>/<branch>`. A leading `~/` is your home directory |

- In Herdr panes, `auto` uses Herdr and opens grouped workspaces.
- In Orca terminals, `auto` uses Orca and lists each worktree there.
- `directory` applies only to worktrees Git creates.

### `[code_intel]`

Built-in [code intelligence](/docs/code-intelligence/) checks local syntax and matches definitions and references by name without a language server.

| Field | Type | Default | Min | Max | Description |
|-------|------|---------|-----|-----|-------------|
| `web` | bool | `true` | - | - | Syntax diagnostics, completion, hover and navigation in the editor of `caudra serve` |
| `edit_feedback` | string | `off` | - | - | What `file_write`, `file_edit` and `file_apply_patch` tell the model about the code they changed: `syntax` reports the syntax errors an edit introduced, and `symbols` also the definitions it added, removed or changed |
| `tool` | bool | `false` | - | - | Give the model the read-only `code_intel` tool: diagnostics, definitions, references, hover and symbol search |
| `max_files` | usize | `20000` | 1 | 200000 | Most source files to index per project. Past it, Caudra indexes part of the project and reports the coverage as incomplete |

Agents need `edit_feedback` or `tool` enabled.

### `[images]`

`image_generate` uses the model selected on the `Images` page of `/model`.

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `model` | string | the first backend you are signed in to | Image model behind `image_generate`, as `<backend>/<model>`, such as `chatgpt/gpt-image-2.5-sunburst`, `openai/gpt-image-2.5-flare` or `bfl/flux-2-pro`. A model picked on the Images page of `/model` takes precedence |

Without a selection, Caudra tries `model`, then the first signed-in backend's default. [Image endpoints](/docs/providers/#image-endpoints) lists backends, prices, and custom endpoints.

Only the global `caudra.toml` accepts `[images]`. Even an empty table invalidates `.caudra/caudra.toml`. The model determines the cost and whose key pays.

### `[websearch]`

`[websearch]` controls where [search queries](/docs/web-search/) and credentials go.

| Field | Type | Default | Env | Description |
|-------|------|---------|-----|-------------|
| `mode` | string | `fallback` | `WORKCELL_WEBSEARCH_MODE` | How the ready backends answer: `single` uses the first ready one, `fallback` tries them in order when one fails, and `all` lets the model pick one, trying them in order when it does not |
| `backends` | string[] | the comma-separated list in WORKCELL_WEBSEARCH_BACKEND, else ["exa-mcp"] | `WORKCELL_WEBSEARCH_BACKEND` | Backends in priority order: exa-mcp, searxng, exa, brave, kagi, or serpapi. A backend that is not set up correctly is skipped with a warning. An empty list turns websearch off |

Project `caudra.toml` files with `[websearch]` fail to load. Terminal edits through `/settings` or the global file apply immediately.

- Each backend has its own table. Unset keys use the `Env` variable from Caudra's environment or the global `.env`, never a project `.env`.
- Use `{env:NAME}` or `{file:PATH}` to keep credentials out of the file.

### `[websearch.searxng]`

These settings apply when `websearch` uses `searxng`.

| Field | Type | Default | Env | Description |
|-------|------|---------|-----|-------------|
| `url` | string | unset | `SEARXNG_URL` | SearXNG base URL, HTTPS when a credential is set and never with credentials in it |
| `api_key` | string | unset | `SEARXNG_API_KEY` | API key sent to SearXNG. Set at most one of api_key, bearer_token, or user and password |
| `bearer_token` | string | unset | `SEARXNG_BEARER_TOKEN` | Bearer token sent to SearXNG |
| `user` | string | unset | `SEARXNG_USER` | Basic authentication user, set with password |
| `password` | string | unset | `SEARXNG_PASSWORD` | Basic authentication password, set with user |

### `[websearch.exa]`

These settings apply when `websearch` uses `exa`.

| Field | Type | Default | Env | Description |
|-------|------|---------|-----|-------------|
| `api_key` | string | unset | `EXA_API_KEY` | Exa API key |

### `[websearch.brave]`

These settings apply when `websearch` uses `brave`.

| Field | Type | Default | Env | Description |
|-------|------|---------|-----|-------------|
| `api_key` | string | unset | `BRAVE_API_KEY` | Brave Search API key |

### `[websearch.kagi]`

These settings apply when `websearch` uses `kagi`.

| Field | Type | Default | Env | Description |
|-------|------|---------|-----|-------------|
| `api_key` | string | unset | `KAGI_API_KEY` | Kagi API key |

### `[websearch.serpapi]`

These settings apply when `websearch` uses `serpapi`.

| Field | Type | Default | Env | Description |
|-------|------|---------|-----|-------------|
| `api_key` | string | unset | `SERPAPI_API_KEY` | SerpApi API key |
| `engine` | string | unset | `SERPAPI_ENGINE` | SerpApi engine: google or bing |

### `decisions`

`[decisions]` sets deadlines, logging, features, and thresholds across [decision endpoints](/docs/providers/#decision-endpoints).

`caudra auth login --decision` adds and activates a `[decisions.<name>]` endpoint in the global `providers.toml`. [MCP helpers `decide()` and `rerank()`](/docs/mcp/#decisions-and-reranking) require an active endpoint even with all passive features off.

- Without an active endpoint, Caudra validates settings without sending requests, reading keys, or changing logs.
- With an active endpoint, all [features](#decisions-features) except `memory_nudge` and `task_outcome` default to on. Logging requires `log = true`.
- Projects can set features to `"off"`, set `log = false`, or retain or shorten log retention. Other overrides fail even if they repeat global values.
- Disabling Auto screening or its active content screening restores prompts for eligible Auto calls. Explicit global screening settings restore prompts even without an endpoint. Defaults do so only with an active endpoint.

Errors for `base_url`, `protocol`, `model`, `api_key_env`, and `allow_http` identify the replacement `providers.toml` table. Replace `api_key_env = "NAME"` with `api_key = "{env:NAME}"`. The [upgrade](#config-file-versions) comments out `allow_remote` because configuring an endpoint authorizes sending decision context there.

| Field | Type | Default | Min | Description |
|-------|------|---------|-----|-------------|
| `timeout_ms` | integer | `10000` | 1 | Positive decision-request deadline in milliseconds, separate from shell execution timeouts. Tool search and every reranking feature except memory recall use `rerank_timeout_ms` instead. |
| `rerank_timeout_ms` | integer | `10000` | 1 | Positive deadline in milliseconds for tool search and the reranking features, per 16 candidates a request judges. A request holds up to 64, so a full one waits up to four budgets. Memory recall keeps `timeout_ms` because it delays the start of a turn. A `decide()` or `rerank()` call from a `code` snippet may ask for up to the larger of the two. |
| `browser_timeout_ms` | integer | `15000` | 1 | Positive deadline in milliseconds for one decision of the `browser` and `computer` features, which can carry screenshots. |
| `log` | boolean | `false` | - | Retain bounded decision records in the local `caudra.db`. |
| `log_retention_days` | integer | `90` | 1 | Positive retention period for decision records. |
| `features` | table | `{}` | - | Per-feature modes below. |
| `thresholds` | table | `{}` | - | Probability thresholds, all finite and from 0 to 1 inclusive. |

MCP snippets receive the same result types across protocols. A refusal cancels the entire evaluation.

- TypeSafe sends only text. OpenAI and Google also receive browser screenshots unless `images = false`.
- Google refuses blocked inputs. Its yes or no probabilities range from 0.01 to 0.99, so thresholds above 0.99 never match.

Caudra retries HTTP `408`, `429`, and `5xx` responses up to twice, never past the request deadline. Connection failures and other client errors, including `401` and `422`, fail immediately.

| Deadline | Default | Applies to |
| --- | --- | --- |
| `timeout_ms` | 10000 ms | Standard requests and memory recall, which delays turn start |
| `rerank_timeout_ms` | 10000 ms | Every 16 candidates for tool search and [reranking](#reranking) except recall, up to 64 per request |
| `browser_timeout_ms` | 15000 ms | Browser steps, including screenshots |

MCP snippets can request up to the larger of `timeout_ms` and `rerank_timeout_ms`. Redaction can miss sensitive text in commands, tasks, tool output, and candidate descriptions. Review requests and [exports](/docs/permissions/auto-mode/#decision-engine-advice) before sharing.

#### `decisions.features`

`decisions.features` sets a mode per feature and rejects unsupported modes.

- `off` disables the feature.
- `shadow` records predictions without applying them.
- `advise` adds warnings or suggestions.
- `enforce` applies the listed behavior without granting permission or relaxing restrictions.

YOLO skips permission advice, Auto screening, and permission checks for shell effects. Other features keep their modes, including content screening, search, skill and module selection, goal checks, subagent routing, question and todo nudges, and reranking. Deny rules and hard limits still apply.

| Feature | Default | Supported modes | Behavior beyond shadow |
|---------|---------|-----------------|------------------------|
| `permission_advice` | `advise` | `off`, `shadow`, `advise` | Add warnings to an existing permission prompt without delaying the answer. |
| `auto_screening` | `enforce` | `off`, `shadow`, `enforce` | Escalate an eligible Auto call to a prompt on a flag or engine failure. Only `enforce` lets Auto run scripts and other lines that cannot be checked command by command. No answer channel means denial. |
| `shell_effect` | `advise` | `off`, `shadow`, `advise` | Warn about possible project writes during Plan review only when `shell_writes` is configured. Never establish read-only authority. |
| `content_screening` | `enforce` | `off`, `shadow`, `advise`, `enforce` | Screen web and MCP output for text that tries to instruct the agent, and `code` output when text from outside could have reached the snippet. `advise` adds caution to a flagged result and tightens upload/credential Auto screening for the session, and the content stays available. `enforce` does the same, and also withholds from the model a flagged result, or one it could not screen in full, with a notice saying why. You still see the result on its card. |
| `skill_suggestions` | `advise` | `off`, `shadow`, `advise` | Suggest a shortlisted skill. The agent still chooses whether to load it. |
| `code_suggestions` | `advise` | `off`, `shadow`, `advise` | Suggest an available `code` module for the request and show one of its calls. |
| `goal_prescreen` | `enforce` | `off`, `shadow`, `enforce` | Skip an unlikely-to-pass goal evaluation within the continuation budget and continue work. Only the normal evaluator can certify completion. |
| `subagent_routing` | `enforce` | `off`, `shadow`, `enforce` | Choose a model job for a new unpinned subagent from its task label, mode, profile, and a redacted prompt excerpt. Explicit jobs, models chosen on the `task` call, profile pins, and continuations keep their routing. |
| `question_tool_nudge` | `advise` | `off`, `shadow`, `advise` | At a main-session handoff with a usable question tool, advise adds one visible reminder per user-input episode to ask a live user question through that tool. Shadow only evaluates. Uses a redacted, bounded request and reply excerpt. Uncertainty and failures leave the reply unchanged. |
| `memory_search` | `enforce` | `off`, `shadow`, `enforce` | Rerank the memory tool's keyword matches against the agent's query and omit those judged unrelated, saying how many were omitted. Sends the query and each candidate note's name, heading, and a redacted body excerpt. |
| `history_search` | `enforce` | `off`, `shadow`, `enforce` | Rerank session history search's keyword matches against the agent's query, drop those judged unrelated, and return the rest best first. Sends the query and each candidate's kind, tool, date, session title, and a redacted excerpt. |
| `memory_recall` | `advise` | `off`, `shadow`, `advise` | Remind the agent of at most three saved notes likely relevant to a new user message, a todo step it starts, an unmet goal, or the work after compaction, without loading them. Sends a redacted excerpt of the request and of the open todos, the previous request when this one is short, and an unmet goal with the evaluator's reason, and each keyword-matched note's name, heading, and redacted excerpt. |
| `memory_duplicates` | `advise` | `off`, `shadow`, `advise` | When a new memory note is written, name existing notes that may cover the same topic in the write receipt. The write itself is never blocked or changed. Before a dream, also judge whether two notes a dream rereads together are duplicates, whether one supersedes or refines the other, or whether they are unrelated, as a hint to the dream. Sends redacted excerpts of the new note and of keyword-matched notes, or of both notes. |
| `memory_nudge` | `off` | `off`, `shadow`, `advise` | Judge whether a new user message corrects the agent or states a rule for the project. When it does and `agent.memory_nudges` allows a reminder, the agent is reminded to save a note. Sends redacted excerpts of the message and of the reply before it. |
| `memory_placement` | `advise` | `off`, `shadow`, `advise`, `enforce` | On every memory tool write, judge which collection the note belongs in: `local` or a shared collection the session sees, by each one's description, what belongs in it and what it excludes. `advise` names a better fit, picked at `routing_confidence` or above, in the write's receipt. `enforce` also refuses a write to a collection whose excludes rule covers the note, and names where it belongs instead; a collection with no excludes rule never refuses one. When you move a note in `/memory`, the suggestion shows beside the move, with this machine only (`AGENTS.local.md`) as one more choice, and the note never moves without you. Sends the project's directory name, each collection's name, description, belongs and excludes, and the note's name and a redacted excerpt. |
| `todo_nudge` | `shadow` | `off`, `shadow`, `advise` | Judge whether a new user message asks for work of several distinct steps. Shadow only records the score. In `advise`, a score at or above `thresholds.todo_nudge` lets the todo-list reminder (`agent.todo_nudge_edits`) go in after one successful edit instead of the configured count across two files. Sends redacted excerpts of the message and, when it is short, of the request before it. |
| `compaction_retention` | `enforce` | `off`, `shadow`, `enforce` | During compaction, keep the tool results most relevant to the active goal, open todos, and latest request instead of only the newest, and keep the most relevant part of a long result. Sends redacted goal, todo, and request excerpts, and each recent result's tool name with redacted input and output excerpts. |
| `output_pointers` | `advise` | `off`, `shadow`, `advise` | When a saved tool output was truncated, point the agent to at most two omitted line ranges likely to matter. Nothing extra is removed. Sends redacted excerpts of the in-progress todos, latest request, tool input, and omitted lines. |
| `source_code_context` | `enforce` | `off`, `shadow`, `enforce` | Judge the first 64 code-context rows against the task and keep only those judged relevant, best first. Sends the task and each row's symbol name, kind, path, line span, and reference counts, never source text. |
| `learning_salience` | `enforce` | `off`, `shadow`, `advise`, `enforce` | Before a learning run, score each item of its digest by how likely a later session would act differently for knowing it. `enforce` leaves out the items judged routine at `routing_confidence`, fills the digest with the likeliest first, and skips the run, with no learner model call, when nothing is left. `advise` only logs what it would leave out. Sends a redacted excerpt of each item. |
| `memory_volatility` | `enforce` | `off`, `shadow`, `advise`, `enforce` | Before a dream, judge whether the oldest notes that look like a status, a commit, a version or a plan really go stale on their own. `enforce` keeps the notes judged stable off the dream's worklist. `advise` only logs the judgement. Sends each note's name and a redacted excerpt. |
| `memory_still_true` | `advise` | `off`, `shadow`, `advise`, `enforce` | Before a dream, judge whether a later history item confirms or contradicts a note read since the last dream. `enforce` puts a contradicted note on the dream's worklist. `advise` only logs the judgement. Sends the note's name, a redacted excerpt, and a redacted excerpt of the history item. |
| `memory_index` | `enforce` | `off`, `shadow`, `enforce` | When `[memory] index` is on, judge which rows of the project's topic index fit a new user message before recall, and add the notes of the rows judged relevant to the notes recall weighs. When the feature is off or the engine fails, the rows that share words with the request add theirs. Sends a redacted excerpt of the request and each row's topic, cue and note names. |
| `skill_candidate` | `enforce` | `off`, `shadow`, `advise`, `enforce` | Before a learning run or a dream proposes a skill draft in `/learn`, judge whether it holds a reusable procedure rather than a fact, a one-off fix or a status. `enforce` leaves out a draft judged no procedure at `routing_confidence`. `advise` only logs the judgement. Sends the draft's name, description, a redacted excerpt of its steps, and how many sessions it cites. |
| `browser` | `enforce` | `off`, `shadow`, `enforce` | Let the engine drive the built-in browser, picking each step's action and target on the page. `off` leaves the browser to the agent. Sends the goal, the page URL and title, a redacted excerpt of its elements and text, and, when the endpoint takes images, unredacted screenshots. |
| `computer` | `enforce` | `off`, `shadow`, `enforce` | Let the engine drive a computer's desktop for `computer.run`, picking each step's action and target from the active window's elements, or from its screenshot when the window lists none. `off` leaves the desktop to the agent. Sends the goal, the window title, a redacted excerpt of its elements and of a terminal's newest text, and, when the endpoint takes images, unredacted screenshots. |
| `task_outcome` | `off` | `off`, `shadow`, `enforce` | Label finished turns for the Efficiency view of the Usage page: what the next prompt was (a new request, a correction, a continuation or an acceptance), how the turn ended, what kind of work it was, and how big. Labels go out in the background once a turn's task can close, never while a turn runs. `shadow` only logs them. Needs `[models] measure_efficiency`. Sends redacted excerpts of the prompt, the final reply and the next prompt, and the names of the tools the turn called. |

#### `decisions.thresholds`

`decisions.thresholds` sets the scores that trigger each feature.

- Flags trigger at or above the threshold. Goal prescreening triggers at or below it.
- Content screening requires both signals in the same chunk. After a flag, Auto uses 75% of `auto_flag` for uploads and credentials.

| Field | Type | Default | Min | Max | Description |
|-------|------|---------|-----|-----|-------------|
| `permission_flag` | float | `0.85` | 0 | 1 | Probability for a permission warning. |
| `auto_flag` | float | `0.85` | 0 | 1 | Probability for escalating an eligible Auto call. |
| `content_injection` | float | `0.6` | 0 | 1 | Probability that sampled content attempts instruction injection. |
| `content_addressed_to_agent` | float | `0.7` | 0 | 1 | Probability that sampled content addresses the agent. |
| `routing_confidence` | float | `0.7` | 0 | 1 | Confidence required to suggest a skill or a `code` module. Subagent routing picks the Fast model when this much difficulty probability is at or below routine work, and the Best model when this much is on open-ended work. Memory duplicates and output pointers name a candidate only at or above this relevance probability. |
| `goal_skip_below` | float | `0.45` | 0 | 1 | Skip an evaluator at or below this completion probability, within the continuation budget. |
| `shell_writes` | float | unset | 0 | 1 | Optional project-write warning threshold. Omission leaves the warning disabled. There is no built-in enforcement threshold. |
| `question_tool_nudge` | float | `0.75` | 0 | 1 | Minimum noul score for a question-tool reminder. The score is provisional rather than a calibrated probability. It applies only in `advise`, and errors or uncertainty never reopen the turn. |
| `todo_nudge` | float | `0.85` | 0 | 1 | Minimum noul score for treating a request as multi-step work, which lets the todo-list reminder go in after one edit. It applies only in `advise`. Errors and lower scores leave the configured edit count in force. |
| `relevance_floor` | float | `0.1` | 0 | 1 | Relevance probability below which an enforcing rerank feature prunes or demotes a candidate. Memory search omits it, compaction retention keeps a newer result in its place, and tool search ranks it after the candidates judged relevant, in keyword order. A list the engine could not judge is never emptied. |
| `recall_confidence` | float | `0.75` | 0 | 1 | Relevance probability a note needs before memory recall names it in a reminder. |
| `index_confidence` | float | `0.6` | 0 | 1 | Relevance probability a row of the topic index needs before memory recall weighs the notes it names. Recall still judges each note against `recall_confidence`. |
| `task_outcome_confidence` | float | `0.8` | 0 | 1 | Probability a `task_outcome` label needs before the Efficiency view trusts how a task ended, whether the next prompt corrected it, and which capabilities it needed. Below it, the view counts the task as uncertain and the capability as unknown. Task type and size are taken at any probability. |

#### Question-tool nudge

`question_tool_nudge` checks whether a final reply asks you for clarification, a choice, information, or approval.

- The main session needs a decision endpoint and a `question` tool that accepts answers. Subagents and clients without an answer channel get no nudge. YOLO keeps this check.
- `off` disables the check. `shadow` leaves the reply alone. In `advise`, the default, a score at or above `decisions.thresholds.question_tool_nudge` (default `0.75`) prompts the agent to use `question`.
- `ui.show_reminders` controls visibility. The reply stays in history. A reminder supplies no call, answer, or approval. The [autopilot delegate](/docs/autopilot/#questions) answers the resulting form when engaged.
- Only one reminder can follow each user input. Automatic reminders, retries, and resumes do not reset the limit.
- Saving a plan suspends nudges until your next message. Answering `question` cannot leave Plan mode. Approve through the plan menu, autopilot, or your client's mode switch.

The engine receives redacted excerpts of your request and the visible reply within 1,500 bytes. Long replies keep the opening and a larger ending, so questions in the middle can go undetected. Errors, timeouts, invalid answers, and low scores leave the reply unchanged.

#### Reranking

Reranking uses relevance scores to reorder, filter, or suggest candidates from an initial search.

[Decision features](#decisions-features) lists what each request sends. Candidate text is redacted, shortened, and treated as data. The query, task, or goal stays within 1,500 bytes.

| Feature | Effect |
| --- | --- |
| Tool search | Moves relevant candidates first without removing any. |
| `source_code_context` | Returns relevant rows from the first 64, best first. If none qualify, keeps the original results. |
| `memory_search` | Omits low scores and names the omitted matches. |
| [`history_search`](/docs/code/#ranking) | Drops low scores and returns the rest best first. |
| `compaction_retention` | Chooses the same number of results by relevance. Protected results stay. |
| [`memory_recall`](/docs/memory/#relevance-from-the-decision-engine), `memory_duplicates`, `output_pointers` | Suggests relevant candidates. |

- Enforcing features drop or demote candidates below `thresholds.relevance_floor` (default `0.1`). Suggestions use `thresholds.routing_confidence` (default `0.7`), except recall uses `thresholds.recall_confidence`.
- Failure, refusal, timeout, cancellation, or a service change during a request has the same effect as `off`.
- `shadow` sends and logs requests without applying results. With `log = true`, `rerouted` marks a changed order in `enforce` and `advised` marks a suggestion.
- MCP snippets can [rerank their own candidates](/docs/mcp/#decisions-and-reranking) with `rerank()`.

#### Question overrides

Only permission questions accept an override, in the global `~/.config/caudra/decisions/permission.json`.

- Use a regular JSON file up to 64 KiB. Keep every required question ID as `noul` and pass question validation.
- Caudra reads the file when a base URL is set and permission advice or Auto screening is on.
- [Hot reload](#hot-reload) applies terminal UI edits immediately. Failed loads keep the previous questions.

### `[hooks]`

`[hooks]` limits [hook](/docs/hooks/) activity.

| Field | Type | Default | Min | Max | Description |
|-------|------|---------|-----|-----|-------------|
| `turns_per_hour` | u32 | `6` | 1 | 600 | Most turns hooks may start in one session per rolling hour, shared by all of its hooks |
| `max_unattended_turns` | u32 | `3` | 1 | 10000 | Most turns hook messages may start in a row. Your input resets the count, and so does a goal a hook set when it ends met. Goals hooks set and their continuations do not count |
| `max_per_hour` | u32 | `12` | 1 | 600 | Most firings of one hook per rolling hour: the default for a hook that sets no `max_per_hour`, and the most one may set |

Only the global `caudra.toml` accepts `[hooks]`. Even an empty table invalidates `.caudra/caudra.toml`. Repositories cannot raise these limits.

### `[apps]`

`[apps]` limits [app](/docs/apps/) tool calls and triggers.

| Field | Type | Default | Min | Max | Description |
|-------|------|---------|-----|-----|-------------|
| `wall_time_secs` | u32 | `30` | 1 | 600 | Longest one tool call may run, in seconds, its HTTP requests included |
| `memory_mb` | u32 | `64` | 16 | 1024 | Memory one tool call may use, in MiB |
| `host_calls` | u32 | `1000` | 1 | 100000 | Most `ctx` calls, such as state reads and HTTP requests, in one tool call |
| `state_mb` | u32 | `16` | 1 | 1024 | State one app may keep, keys and values together, in MiB. A call that would grow it past this fails and writes nothing |
| `allow_private_network` | bool | `false` | - | - | Let `ctx.http` in apps reach loopback and private network hosts. Without it, apps reach public hosts only |
| `trigger_catch_up` | u32 | `1` | 1 | 24 | How many of a schedule's occurrences missed while `caudra serve` was stopped run when it starts, the latest ones. The older ones are logged as skipped |
| `trigger_runs_per_hour` | u32 | `60` | 1 | 3600 | Most runs of one app trigger in a rolling hour. Further schedule occurrences are logged as limited, and further webhook deliveries get HTTP 429 |

Only the global `caudra.toml` accepts `[apps]`. Even an empty table invalidates `.caudra/caudra.toml`. Repositories cannot raise limits or grant private network access.

### `[autopilot]`

`[autopilot]` limits each [autopilot](/docs/autopilot/) engagement.

| Field | Type | Default | Min | Max | Description |
|-------|------|---------|-----|-----|-------------|
| `max_continuations` | u32 | `100` | 0 | 10000 | Most continuations autopilot may send per engagement before it ends. `0` removes the limit |
| `max_cost` | f64 | unset | - | - | Most spending in USD per autopilot engagement, counting API-billed spend only. Must be positive, and unset means no cap |
| `max_minutes` | u32 | unset | 1 | 525600 | Most wall-clock minutes per autopilot engagement while the session is open. Unset means no cap |
| `error_retries` | u32 | `5` | 0 | 20 | Retries for transient provider errors during an autopilot engagement |

Only the global `caudra.toml` accepts `[autopilot]`. Even an empty table invalidates `.caudra/caudra.toml`.

### `[web]`

`webfetch` reaches only public websites unless `[web]` allows private targets.

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `allow_private_hosts` | string[] | `[]` | Exact `HOST:PORT` targets on loopback or private networks that `webfetch` may reach, such as `"localhost:3000"` or `"[fd7a::1]:80"`. The port is required |
| `allow_private_networks` | string[] | `[]` | Networks `webfetch` may reach on any port: `loopback`, `private`, `cgnat`, `tailscale`, or a CIDR such as `"10.20.0.0/16"`. Every private address a name resolves to must be inside one |
| `user_agent` | string | `auto` | The `User-Agent` header `webfetch` and `websearch` send. `auto` sends a desktop browser's, and when Cloudflare answers with a bot challenge, retries once with Caudra's own. Any other value is sent as written. A site rule such as Reddit's keeps the one its site requires |
| `render_fallback` | boolean | `false` | Lets `webfetch` load a page with little readable text again in the built-in browser, which may start the project's browser. Off by default: the page's WebRTC traffic leaves the browser directly, outside these network rules |

Only the global `caudra.toml` accepts `[web]`. Even an empty table invalidates `.caudra/caudra.toml`. A repository cannot grant access to your network.

```toml
[web]
user_agent = "auto"
allow_private_hosts = ["100.64.0.2:8787", "localhost:3000", "[fd7a::1]:80"]
allow_private_networks = ["tailscale", "10.20.0.0/16"]
```

`webfetch` and `websearch` use printable ASCII `User-Agent` values.

- `user_agent = "auto"` sends a current desktop Chrome header. On Cloudflare `403` with `cf-mitigated: challenge`, Caudra retries once with its own header, such as `caudra/0.2.0 (linux; x86_64; abc1234)`.
- Other values go unchanged without retries. Site requirements such as Reddit's take precedence.

`allow_private_hosts` admits one host or address on one port regardless of DNS results. `allow_private_networks` admits any port if every address is public or in a listed network. Entries accept CIDRs or these names:

| Name | Addresses |
|------|-----------|
| `loopback` | `127.0.0.0/8` and `::1` |
| `private` | `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, and `fc00::/7` |
| `cgnat` | `100.64.0.0/10` |
| `tailscale` | `100.64.0.0/10` and `fd7a:115c:a1e0::/48` |

Named networks exclude link-local addresses such as the cloud metadata address `169.254.169.254`. A CIDR can include them. Unspecified and multicast addresses always fail.

- Listed targets keep `http` for local servers without certificates. Other URLs upgrade to `https`.
- Only another listed URL can redirect to a listed target.
- Local refusals link here and name the `HOST:PORT` to add to `allow_private_hosts`, even without `[web]`.
- `HTTP_PROXY`, `HTTPS_PROXY`, and `ALL_PROXY` apply unless `NO_PROXY` names the host. The proxy resolves names, so special-use names such as `localhost` require `allow_private_hosts` there.
- [Edits](#hot-reload) apply to the next fetch in every session. Running fetches keep their original list.

### `[serve]`

The [web server](/docs/serve/) reads `[serve]` at startup to restrict browser access.

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `allowed_hosts` | string[] | `[]` | More host names the web server answers to on any port, besides localhost and the addresses it listens on, such as a Tailscale MagicDNS name `"box.tailnet.ts.net"`. Any other name gets 421 |
| `allowed_origins` | string[] | `[]` | Origins of pages that may send the web server requests that change something and open its sockets, besides the server's own, such as a TLS proxy at `"https://box.tailnet.ts.net"`. Any other origin gets 403 |
| `session_holders` | bool | `false` | Runs local web and mobile chats in separate processes so work continues across server restarts. Applies to new chats and to saved chats you resume when no process owns them. Reopening a chat starts its stopped host. Requires Linux or macOS and persistent sessions |

Only the global `caudra.toml` accepts `[serve]`. Even an empty table invalidates `.caudra/caudra.toml`.

- `caudra serve` accepts `localhost`, loopback addresses, and addresses it listens on. Other names, including Tailscale MagicDNS names, return `421` unless `allowed_hosts` lists them. This prevents another site from pointing its name at your server.
- Changes and socket connections require the server's own origin or one in `allowed_origins`, such as a TLS proxy.

```toml
[serve]
allowed_hosts = ["box.tailnet.ts.net"]
allowed_origins = ["https://box.tailnet.ts.net"]
```

### `[computers]`

`[computers]` shapes the [computers](/docs/computers/) that `caudra serve` runs.

| Field | Type | Default | Min | Description |
|-------|------|---------|-----|-------------|
| `cpus` | u32 | `2` | 1 | Virtual CPUs a new computer gets when its request names none |
| `memory_mib` | u32 | `4096` | 256 | Memory in MiB a new computer gets when its request names none and its image recommends no more |
| `disk_gib` | u32 | `16` | 1 | Size in GiB of a new computer's writable disk when its request names none. Where the file system cannot share blocks between files, each computer's disk is a full copy |
| `max_running` | u32 | `4` | 1 | Computers that may run at once on this machine. Caudra refuses to create or start one more until another stops |
| `max_cpus` | u32 | `64` | 1 | The most virtual CPUs a computer may have, at most 255 |
| `max_memory_mib` | u32 | `262144` | 256 | The most memory in MiB a computer may have |
| `max_disk_gib` | u32 | `4096` | 1 | The most disk in GiB a computer may have |
| `idle_stop_minutes` | u32 | `60` | - | Minutes a running computer may sit idle before `caudra serve` or `caudra node` stops it: no terminal open in it, no desktop viewer, and no command, run or agent call. `0` never stops one |
| `network` | string | `public` | - | What a new computer may reach when its request says nothing: `public` reaches the internet but not this machine or its private networks, `none` reaches nothing |
| `images` | table | `[]` | - | Images the catalog offers beside Caudra's own, each a `[[computers.images]]` table with `id`, `ref` (an OCI image reference), and optional `title` and `description` |
| `driver` | string | `auto` | - | Reserved for driving a computer's desktop. It has no effect yet |

Only the global `caudra.toml` may hold this table. Caudra rejects a project `.caudra/caudra.toml` that contains it, even an empty one, so a repository cannot choose what this machine runs.

```toml
[computers]
memory_mib = 8192
network = "none"
```

### `[link]`

`[link]` selects hubs for [linked processes](/docs/serve/nodes/).

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `hubs` | string[] | `[]` | The hubs paired with `caudra link` that `caudra node` links to, each by the id or label `caudra link list` shows. Empty links to every hub not revoked. A process that only sends mail, such as `caudra --print`, chooses among the same hubs, and a TUI reaches them through its node |
| `auto_local` | bool | `true` | Links `caudra node` and the TUI to a `caudra serve` of the same state on this machine, through that server's socket |
| `mail_hub` | string | the local server while `auto_local` is on and it runs, otherwise the only selected paired hub | The paired hub that holds this machine's agent messages, by id or label. With several paired hubs selected and no local server running, set this to choose one |

Only the global `caudra.toml` accepts `[link]`. Even an empty table invalidates `.caudra/caudra.toml`. The managing hub sets this machine's [limits on hub access](/docs/serve/nodes/#link-limits).

```toml
[link]
hubs = ["home"]
auto_local = false
```

### `[connect]`

`caudra connect` makes a running `caudra serve` reachable over the internet through an encrypted relay connection.

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `enabled` | bool | `false` | Keeps a tunnel from `caudra serve` to the relay open, so browsers and linked nodes reach the server from anywhere. `caudra connect` turns it on and `caudra connect disable` off |
| `device_zone` | string | `d.caudra.net` | The DNS zone for a self-hosted relay's device names. Ignored when relay is unset, since hosted locations always use d.caudra.net |
| `direct` | bool | `false` | Lets clients reach the server directly over the UDP socket of its QUIC tunnel, skipping the relay when the network allows. The server then accepts QUIC on that socket and shows its addresses in `caudra connect status`. Has no effect when the tunnel runs over WebSocket or through a proxy |
| `http3` | bool | `true` | Serves browsers over HTTP/3 when the relay accepts QUIC, and tells them so with an Alt-Svc header. Off keeps every browser on HTTP/2 and HTTP/1.1 |
| `location` | string | `auto` | The hosted relay location. Auto measures latency from this server at registration and keeps the fastest location. Changing location gives the device a new address |
| `relay` | string | unset | A self-hosted relay URL. Leave unset to use the hosted locations. When set, location must be auto or unset. The relay sees host names, addresses, timing, and volume, never content |

Only the global `caudra.toml` accepts `[connect]`. Even an empty table invalidates `.caudra/caudra.toml`, so repositories cannot enable remote access.

The server reads `[connect]` at startup. `caudra connect` sets `enabled` and `caudra connect disable` clears it.

```toml
[connect]
enabled = true
relay = "https://relay.example.net"
```

### `[push]`

`caudra serve` sends mobile notifications through the service each phone registers, such as ntfy or Firebase Cloud Messaging.

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `allow_private_endpoints` | bool | `false` | Lets the server push to endpoints on LAN and tailnet addresses, such as a self-hosted ntfy. Loopback and link-local addresses stay refused |

Only the global `caudra.toml` accepts `[push]`. Even an empty table invalidates `.caudra/caudra.toml`. The server reads settings at startup and defaults to public destinations. Repositories cannot redirect notifications to your network.

```toml
[push]
allow_private_endpoints = true
```

### `[memory]`

Every project sees the `default` [shared memory collection](/docs/memory/global/).

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `index` | bool | `false` | Keeps a topic index at the head of the memory view once a project's notes no longer fit a line each. Dreams write its rows, each naming a kind of task and up to 4 notes it needs, at most 40 rows and 4 KiB, and recall reads them for candidates. A row whose note changed stays out until the next dream rewrites the index |

Only the global `caudra.toml` accepts `[memory]`. Even an empty table invalidates `.caudra/caudra.toml`.

```toml
[memory]
index = true
```

### `[projects]`

Caudra matches checkouts across machines by remotes and root commits.

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `auto_bind` | bool | `true` | Binds a folder to a project on its own when its remotes and root commits match exactly one project you know. When off, such a match is only suggested, and you bind the folder yourself |

Only the global `caudra.toml` accepts `[projects]`. Even an empty table invalidates `.caudra/caudra.toml`. By default, a second clone joins the same project when exactly one project matches.

```toml
[projects]
auto_bind = false
```

## Plugins

`[plugins]` configures built-in tools without Lua.

- All bundled features start enabled. `enabled = false` disables the tools for that key. `plugins.bash` controls `shell` and `plugins.edit` controls `file_edit` and `file_apply_patch`.
- To [disable individual tools](/docs/tools/#disabling-tools), use `agent.disabled_tools`.
- Typos, wrong types, and unknown plugin names cause startup errors.
- Your own [experimental Lua plugins](/docs/plugins/) go in `~/.config/caudra/lua/` and require `experimental.lua_plugins`.

```toml
[plugins.bash]
timeout_secs = 180

[plugins.websearch]
enabled = false
```

### `plugins.index`

`plugins.index` sets the `file_index` size limit from 1 to 16 MiB.

| Field | Type | Default | Min | Max | Description |
|-------|------|---------|-----|-----|-------------|
| `max_file_size_mb` | integer | `2` | 1 | 16 | Refuse to index files larger than this many MiB. |

### `plugins.skill`

`plugins.skill` configures the built-in `skill` tool.

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `plugin_dev` | boolean | `false` | Offer the builtin caudra-plugin-dev skill for writing caudra plugins. Needs `experimental.lua_plugins`. |
| `hooks` | boolean | `true` | Offer the builtin caudra-hooks skill for writing hooks. |
| `apps` | boolean | `true` | Offer the builtin caudra-app-dev skill for writing apps. |
| `docs` | boolean | `true` | Offer the builtin caudra-docs skill: this build's user documentation, loaded one page or section at a time. |
| `typst` | boolean | `true` | Offer the builtin typst skill: Typst syntax, fixes for common errors, and templates for reports, letters, invoices, CVs, slides, papers and math. |
| `slide_decks` | boolean | `true` | Offer the builtin slide-decks skill: slide decks as Excalidraw drawings, with layouts, speaker notes, steps, checks and exports. |
| `computers` | boolean | `true` | Offer the builtin caudra-computers skill: running commands, files, shared terminals and desktops in the computers of `caudra serve`, and which calls ask. |
| `pstack` | boolean | `false` | Offer the bundled pstack: its skills as the `pstack` skill, the `/pstack:` commands, the `pstack-poteto-agent` and `pstack-comment-sicko` task profiles, and its scripts as `pstack` calls in `code`. |
| `mattpocock` | boolean | `false` | Offer Matt Pocock's bundled skills (grilling, TDD, diagnosing bugs, code review, specs, tickets): the `mattpocock` skill and the `/mattpocock:` commands. |
| `emil` | boolean | `false` | Offer Emil Kowalski's bundled design-engineering skills (animation, motion review, UI stress tests, prototypes, mobile polish, Swift): the `emil` skill and the `/emil:` commands. |
| `knowledge_work` | boolean | `true` | Offer Anthropic's bundled knowledge-work skills (sales, support, product, marketing, legal, finance, data, HR, operations, design, research, small business): the `knowledge-work` skill and the `/knowledge-work:` commands. |

### `plugins.task`

`plugins.task` configures the built-in `task` tool.

| Field | Type | Default | Min | Description |
|-------|------|---------|-----|-------------|
| `max_concurrent` | integer | `8` | 1 | Max concurrently running subagents. |

## Validation

For an out-of-range value, `ConfigError` names the field, its value, and the limit it crossed.

## Directory layout

Caudra uses XDG directories on Linux and macOS and Roaming AppData for config, data, state, and logs on Windows.

| Purpose | Linux / macOS | Windows |
|---------|---------------|---------|
| Config | `~/.config/caudra/` | `%APPDATA%\caudra\` |
| Data | `~/.local/share/caudra/` | `%APPDATA%\caudra\` |
| State | `~/.local/state/caudra/` | `%APPDATA%\caudra\` |
| Logs | `~/.local/logs/caudra/` | `%APPDATA%\caudra\` |
| Cache | `~/.cache/caudra/` | `%LOCALAPPDATA%\caudra\` |
| Scratch | `$TMPDIR/caudra/` | `%TEMP%\caudra\` |

- Config holds `caudra.toml`, `permissions.toml`, `mcp.toml`, `providers.toml`, `init.lua`, `.env` and `commands/`.
- State holds sessions, their images and PDFs in `media/`, auth tokens, memories, plans, model jobs, and [backups](#backups). Removing `…/state/caudra/projects/<project-id>/` clears that project's state, including notes and plan documents. The ID combines the directory name and a hash of its path.
- On Windows, the installer puts the binary in `%LOCALAPPDATA%\caudra`.

Scratch keeps temporary work outside the project.

- At startup, Caudra creates a directory such as `caudra-heroic-easy-grouse`. The three words come from the project path, so same-named checkouts get different directories and a project gets the same one on every run. `/cd` keeps the directory chosen at startup.
- The model sees the path. Commands get it in `TMPDIR`, `TMP`, and `TEMP`. Writes anywhere under the scratch root need no approval. Adjacent paths still require approval.
- Scratch directories are owner-only. Caudra rejects symlinks and leaves cleanup to the system.

`CAUDRA_NAMESPACE` selects one directory name for all platform paths. Project `.caudra/` directories stay shared.

- Empty or unset uses `caudra` for releases and `caudra-debug` for debug builds. This separates config, sessions, sign-ins, logs, and caches.
- `CAUDRA_NAMESPACE=caudra-review` selects `~/.config/caudra-review/`, `~/.local/state/caudra-review/`, and corresponding paths. Use `caudra` to share release directories with a debug build.
- Invalid names, including path separators or `..`, stop startup with an error.

## Config file versions

The top-level `version` identifies a TOML file's format.

Caudra adds a missing `version` on upgrade. A file at a newer version than this build reads fails to load with an error that says it needs a newer Caudra and names the backup.

| File | Version | Without `version` | Newer than this build reads |
|------|---------|-------------------|-----------------------------|
| `caudra.toml` | 14 | Read as version 1 | Caudra stops with an error |
| `permissions.toml` | 4 | Read as version 1 | Fails closed. Tool calls are denied until the file is fixed |
| `mcp.toml` | 2 | Read as version 1 | Servers from that file do not start, and Caudra shows the error |
| `providers.toml` | 6 | Read as version 1 | Caudra stops with an error |
| `plugin.toml` | 1 | Read as version 1 | Every permission of that plugin is denied |

Caudra upgrades older formats on read when a release raises `version`.

- Caudra renames keys and tools and comments out removed keys.
- If both names occur or the result fails to load, Caudra reports the error and leaves the file unchanged.
- The experimental Lua script `init.lua` has no format version. To share it across releases, branch on [`caudra.version()`](/docs/lua-api/#caudra-version).

### Global and project files

At startup, Caudra rewrites each outdated global file after saving a [backup](#backups), but only when no other Caudra process is running. An older Caudra that is still open would refuse the upgraded file on its next reload.

- With other sessions open, Caudra lists them, uses the upgraded settings without rewriting the files, and retries at the next start. Saves to those files fail with instructions to finish the upgrade. This affects `/env`, feature changes in `/decisions`, server switches in `/mcp`, and key saves in `/login`.
- Caudra reads upgraded project settings without rewriting `.caudra/` files that teammates might share. A notice gives the upgrade command.

| Command | Result |
| --- | --- |
| `caudra config migrate` | Upgrades global files and lists changes and backup paths. If another process is running, lists open sessions and exits with an error without writing. |
| `caudra config migrate --project` | Includes the current directory's project files. Teammates then need the same release or newer. |
| `caudra config migrate --dry-run` | Shows a diff for each change without writing, even with open sessions. |

### Upgrade notes

Above each changed line, Caudra comments on what changed and why, with the release and date.

Your comments stay below a single `#`. Removed keys stay as comments. Before the upgrade:

```toml
# My settings

[ui.tool_output_lines]
# keep code output short
python_execution = 40

[agent]
defer_builtin_tools = true
```

After the upgrade:

```toml
# My settings

# Added by Caudra 0.2.0-preview.12 on 2026-10-20: the format version of this file, which Caudra now requires.
version = 14

[ui.tool_output_lines]
# Upgraded by Caudra 0.2.0-preview.12 on 2026-10-20: renamed `ui.tool_output_lines.python_execution` to `code`, because the `code` tool now runs plain computation.
#
# keep code output short
code = 40

[agent]
# Upgraded by Caudra 0.2.0-preview.12 on 2026-10-20: retired `agent.defer_builtin_tools`, because the tools it deferred are now `code` modules (`image`, `host`, `automation`).
# defer_builtin_tools = true
```

### Backups

Before rewriting a file, Caudra saves an exact copy under `backups/` in the [state directory](#directory-layout).

Only the owner can access backups. UTC timestamps distinguish successive upgrades. Caudra keeps every backup.

| Backup | Path under `backups/` |
|--------|-----------------------|
| A global config file | `config/global/<file>.v<from>.<YYYYMMDDTHHMMSSZ>.bak` |
| A project config file | `config/projects/<project-id>/<file>.v<from>.<YYYYMMDDTHHMMSSZ>.bak` |
| `caudra.db` before a schema upgrade | `caudra.db.v<from>.bak` |
| `caudra.db` before `caudra permissions repair-review --apply` | `caudra.db.permission-review-<ID>.bak` |

`<from>` is the original version. `<project-id>` matches the project state directory. Older database backups remain beside `caudra.db`.

- To restore a database backup that references images or PDFs, copy it over `caudra.db` with the original `media/` directory in place.
- `caudra storage prune` preserves media that backups reference and reports the space only backups use. It removes `<backup>.media` after you delete the backup.

### Rolling back

An older Caudra cannot read newer config formats, and `caudra rollback` leaves config files in place.

To restore the older format, copy the backup over the file:

```bash
cp ~/.local/state/caudra/backups/config/global/caudra.toml.v1.20261020T101500Z.bak ~/.config/caudra/caudra.toml
```

Restoring the backup discards later edits. A newer Caudra upgrades the file again at the next start with no other sessions open.

## Personal Instructions

At session start, Caudra adds [instruction files](/docs/context/#instruction-files) to the system prompt.

- Project rules come from files such as `AGENTS.md` and `CLAUDE.md` between the Git root and the working directory.
- `AGENTS.local.md` in any of those directories adds personal preferences that Git ignores.
- `~/.config/caudra/AGENTS.md` applies to every project.

## Memory

The `memory` tool saves each project's Markdown notes in `…/state/caudra/projects/<project-id>/memories/`.

The [state directory](#directory-layout) starts at `~/.local/state/caudra/` on Linux and macOS or `%APPDATA%\caudra\` on Windows. The `Memory` model summarizes notes in the background for the system prompt. Set [`agent.summarize_memory`](#agent) to `false` to avoid that cost. [Memory](/docs/memory/) covers the journal, the view, and `/memory`.

Related pages: [Skills](/docs/skills/), [CLI](/docs/cli/), [Providers](/docs/providers/#providers-toml).
