use std::fmt::Write;

use caudra_agent::agent::{Surface, SurfaceBaseline};
use caudra_agent::mcp::code::catalog;
use caudra_agent::mcp::code::naming::Names;
use caudra_agent::mcp::code::view::{ServerState, ServerView, ToolView};
use caudra_agent::prompt::{
    CATALOG_SLOT, CHANGES_SLOT, CONFIGURATION_CHANGED_PROMPT, MCP_SERVERS_PROMPT,
};
use caudra_config::config_file::{CONFIG_FORMAT, CONFIG_VERSION};
use caudra_config::decisions::{DecisionFeatures, DecisionThresholds};
use caudra_config::example::Entry;
use caudra_config::files::{self, CONFIG_FILES, Scope};
use caudra_config::images::ImagesConfig;
use caudra_config::mcp::MCP_FORMAT;
use caudra_config::migration::{ConfigFormat, Stamp, migrate};
use caudra_config::models::ModelsConfig;
use caudra_config::providers::PROVIDERS_FORMAT;
use caudra_config::shell_env::ShellEnvConfig;
use caudra_config::steering::{SteeringRule, SteeringRulesConfig};
use caudra_config::websearch::{WebsearchBackendName, WebsearchConfig};
use caudra_config::{
    AgentConfig, AppsConfig, AutopilotConfig, CodeIntelConfig, ComputersConfig, ConfigField,
    ConfigValue, ConnectConfig, DEFAULT_MAX_LOG_FILES, DEFAULT_MAX_OUTPUT_LINES,
    DEFAULT_MOUSE_SCROLL_LINES, DecisionsConfig, Feature, FeatureFlags, HooksConfig, LinkConfig,
    MIN_TOOL_OUTPUT_LINES, MemoryConfig, MessagingConfig, NATIVE_PLUGIN_OPTIONS,
    PERMISSIONS_FORMAT, ProjectsConfig, ProviderConfig, PushConfig, RetentionConfig, ServeConfig,
    SnapshotsConfig, SteeringConfig, StorageConfig, TOP_LEVEL_FIELDS, TelemetryConfig,
    ToolOutputLines, UiConfig, WebConfig, WorktreesConfig,
};
use caudra_lua::MANIFEST_FORMAT;
use jiff::civil::{Date, date};
use serde_json::{Value, json};

use crate::gen_providers::join_and;
use crate::gen_reference_configs;
use crate::page_header;

const MCP_REMINDER_SLOT: &str = "{mcp_reminder}";
const PROFILE_CHANGES_SLOT: &str = "{profile_changes}";
const EXAMPLE_MCP_SERVER: &str = "analytics";
const EXAMPLE_MCP_TOOL: &str = "run_query";
const EXAMPLE_MCP_TOOL_DESCRIPTION: &str =
    "Run a read-only SQL query against the warehouse. Results stop at 1000 rows.";
const EXAMPLE_RUNNING_SERVER: &str = "github";
const EXAMPLE_RUNNING_TOOL: &str = "list_issues";
const EXAMPLE_RUNNING_TOOL_DESCRIPTION: &str = "List the open issues of a repository.";
/// The `review` profile of the system prompt docs, before and after the edit
/// the hot reload example makes.
const EXAMPLE_PROFILE: &str = "Prioritize correctness bugs, regressions, and missing tests.\nDo not edit files unless the user explicitly asks.\n";
const EXAMPLE_PROFILE_EDITED: &str = "Prioritize correctness bugs, regressions, and missing tests.\nDo not edit files. Report each finding with its file and line.\n";
/// Each versioned TOML file, with what happens when its version is newer
/// than this build reads.
const VERSIONED_FILES: &[(&ConfigFormat, &str)] = &[
    (&CONFIG_FORMAT, "Caudra stops with an error"),
    (
        &PERMISSIONS_FORMAT,
        "Fails closed. Tool calls are denied until the file is fixed",
    ),
    (
        &MCP_FORMAT,
        "Servers from that file do not start, and Caudra shows the error",
    ),
    (&PROVIDERS_FORMAT, "Caudra stops with an error"),
    (
        &MANIFEST_FORMAT,
        "Every permission of that plugin is denied",
    ),
];
const VERSION_OPTIONAL: &str = "Read as version 1";
const VERSION_REQUIRED: &str = "Rejected";
/// A version 1 `caudra.toml` and the stamp its upgrade notes carry.
const UPGRADE_EXAMPLE: &str = "\
# My settings

[ui.tool_output_lines]
# keep code output short
python_execution = 40

[agent]
defer_builtin_tools = true
";
const UPGRADE_EXAMPLE_BY: &str = "Caudra 0.2.0-preview.12";
const UPGRADE_EXAMPLE_ON: Date = date(2026, 10, 20);

/// Shown bare, since the text is prose rather than a value to copy.
fn default_cell(value: &ConfigValue) -> String {
    match value {
        ConfigValue::Unset | ConfigValue::Varies(_) | ConfigValue::Required(_) => {
            value.format_default()
        }
        _ => format!("`{}`", value.format_default()),
    }
}

fn range_cell(field: &ConfigField) -> String {
    match (field.min, field.max) {
        (Some(min), Some(max)) => format!("{min}–{max}"),
        _ => "-".into(),
    }
}

type ExtraColumn = (&'static str, fn(&Entry) -> String);

fn write_table(out: &mut String, fields: &[ConfigField]) {
    let entries: Vec<Entry> = fields.iter().map(Entry::from).collect();
    write_entries(out, &entries);
}

pub fn write_entries<'a>(out: &mut String, entries: impl IntoIterator<Item = &'a Entry>) {
    let entries: Vec<&Entry> = entries.into_iter().collect();
    let mut extras: Vec<ExtraColumn> = Vec::new();
    if entries.iter().any(|f| f.env.is_some()) {
        extras.push(("Env", |f: &Entry| {
            f.env.map_or("-".to_string(), |e| {
                e.split(", ")
                    .map(|v| format!("`{v}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            })
        }));
    }
    if entries.iter().any(|f| f.min.is_some()) {
        extras.push(("Min", |f: &Entry| {
            f.min.map_or("-".to_string(), |v| v.to_string())
        }));
    }
    if entries.iter().any(|f| f.max.is_some()) {
        extras.push(("Max", |f: &Entry| {
            f.max.map_or("-".to_string(), |v| v.to_string())
        }));
    }

    let header: String = extras
        .iter()
        .map(|(name, _)| format!(" {name} |"))
        .collect();
    let rule: String = extras.iter().map(|_| "-----|").collect();
    writeln!(out, "| Field | Type | Default |{header} Description |").unwrap();
    writeln!(out, "|-------|------|---------|{rule}-------------|").unwrap();
    for f in entries {
        let cells: String = extras
            .iter()
            .map(|(_, cell)| format!(" {} |", cell(f)))
            .collect();
        writeln!(
            out,
            "| `{name}` | {ty} | {default} |{cells} {desc} |",
            name = f.name,
            ty = escape_pipes(f.ty),
            default = default_cell(&f.default),
            desc = f.description,
        )
        .unwrap();
    }
}

fn escape_pipes(ty: &str) -> String {
    ty.replace('|', "\\|")
}

fn write_section(out: &mut String, table: &str, fields: &[ConfigField], intro: &str) {
    writeln!(out, "### `{table}`\n\n{intro}\n").unwrap();
    write_table(out, fields);
    writeln!(out).unwrap();
}

fn experiment_scope(feature: Feature) -> &'static str {
    match feature {
        Feature::LuaPlugins => {
            "Every use of Lua: [plugins](/docs/plugins/), the [Lua API](/docs/lua-api/), global \
             and project `init.lua`, and the `caudra-plugin-dev` skill. `--no-plugins` still \
             turns Lua off for one run."
        }
    }
}

fn write_experimental_section(out: &mut String) {
    out.push_str(
        "## Experimental features\n\n\
         Lua plugins are experimental and off by default.\n\n\
         To enable them, add this setting to the global `caudra.toml` and restart Caudra:\n\n\
         ```toml\n\
         [experimental]\n\
         lua_plugins = true\n\
         ```\n\n\
         | Key | Default | Turns on |\n\
         |-----|---------|----------|\n",
    );
    for feature in Feature::ALL {
        writeln!(
            out,
            "| `{key}` | `{default}` | {scope} |",
            key = feature.key(),
            default = FeatureFlags::default().enabled(feature),
            scope = experiment_scope(feature),
        )
        .unwrap();
    }
    out.push_str(
        "\n- Even an empty `[experimental]` invalidates `.caudra/caudra.toml`, so repositories cannot enable Lua.\n\
         - `/reload` and session changes keep the startup value.\n\
         - With Lua off, Caudra hides `/init-lua`. Typing it shows how to enable Lua.\n\n",
    );
}

fn write_migration_section(out: &mut String) {
    out.push_str(
        r#"## Migrating from Lua settings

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

"#,
    );
}

/// These tables outlived the Lua plugins they were written for: the tool is
/// native now and Rust validates the same keys.
fn native_tool_note(plugin: &str) -> Option<String> {
    match plugin {
        "index" => Some(format!(
            "`plugins.index` sets the `file_index` size limit from {} to {} MiB.",
            caudra_config::MIN_INDEX_MAX_FILE_SIZE_MB,
            caudra_config::MAX_INDEX_MAX_FILE_SIZE_MB,
        )),
        "skill" | "task" => Some(format!(
            "`plugins.{plugin}` configures the built-in `{plugin}` tool."
        )),
        _ => None,
    }
}

fn write_plugin_options(out: &mut String) {
    for (plugin, fields) in NATIVE_PLUGIN_OPTIONS {
        writeln!(out, "### `plugins.{plugin}`\n").unwrap();
        if let Some(note) = native_tool_note(plugin) {
            writeln!(out, "{note}\n").unwrap();
        }
        write_table(out, fields);
        writeln!(out).unwrap();
    }
}

fn write_theme_section(out: &mut String) {
    writeln!(out, "### `ui.theme`\n").unwrap();
    writeln!(
        out,
        "`ui.theme` overrides your last `/theme` choice at startup.\n\n\
         Without it, Caudra keeps your selection, initially `{}`. Unknown names produce a warning and are ignored.\n" ,
        caudra_ui::DEFAULT_THEME
    )
    .unwrap();
    let names = caudra_ui::BUNDLED_THEMES
        .iter()
        .map(|t| format!("`{}`", t.name))
        .collect::<Vec<_>>()
        .join(", ");
    writeln!(out, "Available themes: {names}.\n").unwrap();
    writeln!(
        out,
        "Custom `themes/<name>.toml` files in your config directory, such as \
         `~/.config/caudra/themes/`, override matching built-in names.\n"
    )
    .unwrap();
    writeln!(
        out,
        "Themes use 24-bit color. On a terminal without truecolor, Caudra uses the nearest of 256 colors. \
         If it detects the terminal wrongly, set `CAUDRA_TRUECOLOR=1` for truecolor or `CAUDRA_TRUECOLOR=0` for 256 colors.\n"
    )
    .unwrap();

    let pairs = caudra_ui::THEME_PAIRS
        .iter()
        .map(|pair| format!("`{}` and `{}`", pair.dark, pair.light))
        .collect::<Vec<_>>()
        .join(", ");
    writeln!(
        out,
        "Selecting either theme in a pair follows the terminal's light or dark mode.\n\n\
         - Pairs: {pairs}. Other themes stay fixed.\n\
         - Reported mode changes apply immediately to this session. Your `/theme` choice stays saved.\n\
         - Caudra checks again when the terminal regains focus or changes size, so reattaching a multiplexer to another terminal updates the theme.\n\
         - A terminal that cannot report its mode is asked for its background color instead.\n\n\
         Mosh drops the request for mode reports. Enable reports before connecting and disable them afterward:\n"
    )
    .unwrap();
    writeln!(
        out,
        "```sh\nprintf '\\033[?2031h'; mosh user@host; printf '\\033[?2031l'\n```\n"
    )
    .unwrap();

    writeln!(out, "### `ui.theme_light`\n").unwrap();
    writeln!(
        out,
        "`ui.theme_light` pairs any `ui.theme` with a light theme, replacing any built-in pairing.\n"
    )
    .unwrap();
    writeln!(
        out,
        "```toml\n[ui]\ntheme = \"tokyonight\"\ntheme_light = \"catppuccin_latte\"\n```\n"
    )
    .unwrap();
    writeln!(
        out,
        "Without `ui.theme`, the last `/theme` selection supplies the dark theme.\n"
    )
    .unwrap();
}

fn write_update_check_section(out: &mut String) {
    out.push_str(r#"### `ui.update_check`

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

"#);
}

fn write_retention_section(out: &mut String) {
    write_section(
        out,
        "[storage.retention]",
        RetentionConfig::FIELDS,
        "`trim` and `forget` keep a [session](/docs/sessions/#retention) if any `restic forget` rule matches.",
    );
    out.push_str(r#"- `keep_last`, `keep_hourly`, `keep_daily`, `keep_weekly`, `keep_monthly`, and `keep_yearly` take counts.
- `keep_within` and `keep_within_hourly` through `keep_within_yearly` take durations such as `"90d"` or `"2y5m7d3h"`.
- Empty `forget` disables automatic deletion.

Only the global `caudra.toml` accepts `[storage.retention]`. Even an empty table invalidates `.caudra/caudra.toml`. A repository cannot delete sessions of your other projects.

"#);
}

fn write_snapshots_section(out: &mut String) {
    write_section(
        out,
        "[storage.snapshots]",
        SnapshotsConfig::FIELDS,
        "`[storage.snapshots]` limits [change records](/docs/sessions/revert/#limits).",
    );
    out.push_str(
        r#"- Above `max_files` or `max_bytes_mb`, the call runs without a record.
- Files over `max_file_bytes_mb` stay out of the record.
- Caudra caps values at the storage limits and rejects zero.

"#,
    );
}

fn write_telemetry_section(out: &mut String) {
    write_section(
        out,
        "[telemetry]",
        TelemetryConfig::FIELDS,
        "Each `Env` variable overrides its [telemetry](/docs/telemetry/) setting.",
    );
    out.push_str(
        "A project's `[telemetry]` table can hold only `enabled = false`. Anything else invalidates `.caudra/caudra.toml`, so a repository cannot choose where your prompts and usage go. The setting turns telemetry off when `caudra` starts in that project. `caudra serve`, `caudra acp` and `caudra node` read only the global table.\n\n",
    );
}

fn write_worktrees_section(out: &mut String) {
    write_section(
        out,
        "[worktrees]",
        WorktreesConfig::FIELDS,
        "`[worktrees]` selects how [`/worktree`](/docs/worktrees/) creates and removes worktrees.",
    );
    out.push_str(
        r#"- In Herdr panes, `auto` uses Herdr and opens grouped workspaces.
- In Orca terminals, `auto` uses Orca and lists each worktree there.
- `directory` applies only to worktrees Git creates.

"#,
    );
}

fn write_code_intel_section(out: &mut String) {
    write_section(
        out,
        "[code_intel]",
        CodeIntelConfig::FIELDS,
        "Built-in [code intelligence](/docs/code-intelligence/) checks local syntax and matches definitions and references by name without a language server.",
    );
    out.push_str(
        r#"Agents need `edit_feedback` or `tool` enabled.

"#,
    );
}

fn write_images_section(out: &mut String) {
    write_section(
        out,
        "[images]",
        ImagesConfig::FIELDS,
        "`image_generate` uses the model selected on the `Images` page of `/model`.",
    );
    out.push_str(r#"Without a selection, Caudra tries `model`, then the first signed-in backend's default. [Image endpoints](/docs/providers/#image-endpoints) lists backends, prices, and custom endpoints.

Only the global `caudra.toml` accepts `[images]`. Even an empty table invalidates `.caudra/caudra.toml`. The model determines the cost and whose key pays.

"#);
}

fn write_websearch_section(out: &mut String) {
    write_section(
        out,
        "[websearch]",
        WebsearchConfig::FIELDS,
        "`[websearch]` controls where [search queries](/docs/web-search/) and credentials go.",
    );
    out.push_str(r#"Project `caudra.toml` files with `[websearch]` fail to load. Terminal edits through `/settings` or the global file apply immediately.

- Each backend has its own table. Unset keys use the `Env` variable from Caudra's environment or the global `.env`, never a project `.env`.
- Use `{env:NAME}` or `{file:PATH}` to keep credentials out of the file.

"#);
    for backend in WebsearchBackendName::ALL {
        if !backend.fields().is_empty() {
            write_section(
                out,
                &format!("[websearch.{backend}]"),
                backend.fields(),
                &format!("These settings apply when `websearch` uses `{backend}`."),
            );
        }
    }
}

fn write_hooks_section(out: &mut String) {
    write_section(
        out,
        "[hooks]",
        HooksConfig::FIELDS,
        "`[hooks]` limits [hook](/docs/hooks/) activity.",
    );
    out.push_str(r#"Only the global `caudra.toml` accepts `[hooks]`. Even an empty table invalidates `.caudra/caudra.toml`. Repositories cannot raise these limits.

"#);
}

fn write_apps_section(out: &mut String) {
    write_section(
        out,
        "[apps]",
        AppsConfig::FIELDS,
        "`[apps]` limits [app](/docs/apps/) tool calls and triggers.",
    );
    out.push_str(r#"Only the global `caudra.toml` accepts `[apps]`. Even an empty table invalidates `.caudra/caudra.toml`. Repositories cannot raise limits or grant private network access.

"#);
}

fn write_computers_section(out: &mut String) {
    write_section(
        out,
        "[computers]",
        ComputersConfig::FIELDS,
        "`[computers]` shapes the [computers](/docs/computers/) that `caudra serve` runs.",
    );
    out.push_str(
        "Only the global `caudra.toml` may hold this table. Caudra rejects a project \
         `.caudra/caudra.toml` that contains it, even an empty one, so a repository cannot \
         choose what this machine runs.\n\n\
         ```toml\n\
         [computers]\n\
         memory_mib = 8192\n\
         network = \"none\"\n\
         ```\n\n",
    );
}

fn write_serve_section(out: &mut String) {
    write_section(
        out,
        "[serve]",
        ServeConfig::FIELDS,
        "The [web server](/docs/serve/) reads `[serve]` at startup to restrict browser access.",
    );
    out.push_str(
        "Only the global `caudra.toml` accepts `[serve]`. Even an empty table invalidates `.caudra/caudra.toml`.\n\
         \n\
         - `caudra serve` accepts `localhost`, loopback addresses, and addresses it listens on. Other names, including Tailscale MagicDNS names, return `421` unless `allowed_hosts` lists them. This prevents another site from pointing its name at your server.\n\
         - Changes and socket connections require the server's own origin or one in `allowed_origins`, such as a TLS proxy.\n\n\
         ```toml\n\
         [serve]\n\
         allowed_hosts = [\"box.tailnet.ts.net\"]\n\
         allowed_origins = [\"https://box.tailnet.ts.net\"]\n\
         ```\n\n",
    );
}

fn write_link_section(out: &mut String) {
    write_section(
        out,
        "[link]",
        LinkConfig::FIELDS,
        "`[link]` selects hubs for [linked processes](/docs/serve/nodes/).",
    );
    out.push_str(
        "Only the global `caudra.toml` accepts `[link]`. Even an empty table invalidates `.caudra/caudra.toml`. The managing hub sets this machine's [limits on hub access](/docs/serve/nodes/#link-limits).\n\n\
         ```toml\n\
         [link]\n\
         hubs = [\"home\"]\n\
         auto_local = false\n\
         ```\n\n",
    );
}

fn write_connect_section(out: &mut String) {
    write_section(
        out,
        "[connect]",
        ConnectConfig::FIELDS,
        "`caudra connect` makes a running `caudra serve` reachable over the internet through an encrypted relay connection.",
    );
    out.push_str(
         "Only the global `caudra.toml` accepts `[connect]`. Even an empty table invalidates `.caudra/caudra.toml`, so repositories cannot enable remote access.\n\n\
         The server reads `[connect]` at startup. `caudra connect` sets `enabled` and `caudra connect disable` clears it.\n\n\
         ```toml\n\
         [connect]\n\
         enabled = true\n\
         relay = \"https://relay.example.net\"\n\
         ```\n\n",
    );
}

fn write_push_section(out: &mut String) {
    write_section(
        out,
        "[push]",
        PushConfig::FIELDS,
        "`caudra serve` sends mobile notifications through the service each phone registers, such as ntfy or Firebase Cloud Messaging.",
    );
    out.push_str(
        "Only the global `caudra.toml` accepts `[push]`. Even an empty table invalidates `.caudra/caudra.toml`. The server reads settings at startup and defaults to public destinations. Repositories cannot redirect notifications to your network.\n\n\
         ```toml\n\
         [push]\n\
         allow_private_endpoints = true\n\
         ```\n\n",
    );
}

fn write_memory_section(out: &mut String) {
    write_section(
        out,
        "[memory]",
        MemoryConfig::FIELDS,
        "Every project sees the `default` [shared memory collection](/docs/memory/global/).",
    );
    out.push_str(
        "Only the global `caudra.toml` accepts `[memory]`. Even an empty table invalidates `.caudra/caudra.toml`.\n\n\
         ```toml\n\
         [memory]\n\
         index = true\n\
         ```\n\n",
    );
}

fn write_projects_section(out: &mut String) {
    write_section(
        out,
        "[projects]",
        ProjectsConfig::FIELDS,
        "Caudra matches checkouts across machines by remotes and root commits.",
    );
    out.push_str(
        "Only the global `caudra.toml` accepts `[projects]`. Even an empty table invalidates `.caudra/caudra.toml`. By default, a second clone joins the same project when exactly one project matches.\n\n\
         ```toml\n\
         [projects]\n\
         auto_bind = false\n\
         ```\n\n",
    );
}

fn write_web_section(out: &mut String) {
    write_section(
        out,
        "[web]",
        WebConfig::FIELDS,
        "`webfetch` reaches only public websites unless `[web]` allows private targets.",
    );
    out.push_str(
        "Only the global `caudra.toml` accepts `[web]`. Even an empty table invalidates `.caudra/caudra.toml`. A repository cannot grant access to your network.\n\n\
         ```toml\n\
         [web]\n\
         user_agent = \"auto\"\n\
         allow_private_hosts = [\"100.64.0.2:8787\", \"localhost:3000\", \"[fd7a::1]:80\"]\n\
         allow_private_networks = [\"tailscale\", \"10.20.0.0/16\"]\n\
         ```\n\n\
         `webfetch` and `websearch` use printable ASCII `User-Agent` values.\n\n\
         - `user_agent = \"auto\"` sends a current desktop Chrome header. On Cloudflare `403` with \
         `cf-mitigated: challenge`, Caudra retries once with its own header, such as `caudra/0.2.0 (linux; x86_64; abc1234)`.\n\
         - Other values go unchanged without retries. Site requirements such as Reddit's take precedence.\n\n\
         `allow_private_hosts` admits one host or address on one port regardless of DNS results. \
         `allow_private_networks` admits any port if every address is public or in a listed network. \
         Entries accept CIDRs or these names:\n\n\
         | Name | Addresses |\n\
         |------|-----------|\n\
         | `loopback` | `127.0.0.0/8` and `::1` |\n\
         | `private` | `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, and `fc00::/7` |\n\
         | `cgnat` | `100.64.0.0/10` |\n\
         | `tailscale` | `100.64.0.0/10` and `fd7a:115c:a1e0::/48` |\n\n\
         Named networks exclude link-local addresses such as the cloud metadata address `169.254.169.254`. \
         A CIDR can include them. Unspecified and multicast addresses always fail.\n\n\
         - Listed targets keep `http` for local servers without certificates. Other URLs upgrade to `https`.\n\
         - Only another listed URL can redirect to a listed target.\n\
         - Local refusals link here and name the `HOST:PORT` to add to `allow_private_hosts`, even without `[web]`.\n\
         - `HTTP_PROXY`, `HTTPS_PROXY`, and `ALL_PROXY` apply unless `NO_PROXY` names the host. \
         The proxy resolves names, so special-use names such as `localhost` require `allow_private_hosts` there.\n\
         - [Edits](#hot-reload) apply to the next fetch in every session. Running fetches keep their original list.\n\n",
    );
}

fn write_shell_env_section(out: &mut String) {
    write_section(
        out,
        "agent.shell_env",
        ShellEnvConfig::FIELDS,
        "`/env` controls which host variables reach local [shell commands](/docs/cli/#forwarding-more-variables).",
    );
    out.push_str(r#"Only the global `caudra.toml` accepts `[agent.shell_env]`. Even an empty table invalidates `.caudra/caudra.toml`. This prevents repositories from forwarding your credentials.

"#);
}

fn write_autopilot_section(out: &mut String) {
    write_section(
        out,
        "[autopilot]",
        AutopilotConfig::FIELDS,
        "`[autopilot]` limits each [autopilot](/docs/autopilot/) engagement.",
    );
    out.push_str(r#"Only the global `caudra.toml` accepts `[autopilot]`. Even an empty table invalidates `.caudra/caudra.toml`.

"#);
}

fn write_steering_section(out: &mut String) {
    out.push_str(
        "### `agent.steering`\n\n\
         Steering repairs unusable replies and advises the model about repetition and unnecessary tool calls.\n\n\
         All rules start enabled. Every `[agent.steering]` field is optional.\n\n",
    );
    write_table(out, SteeringConfig::FIELDS);
    out.push_str(
        "\n#### Rules\n\nEach steering rule handles one response pattern.\n\n\
         | Rule in `rules` | Behavior |\n\
         |-----------------|----------|\n",
    );
    for rule in SteeringRulesConfig::RULES {
        writeln!(out, "| `{}` | {} |", rule.name, rule.description).unwrap();
    }
    out.push_str(
        r###"
Advisories have a budget separate from recoveries. Advice accompanies a request that was already going out and never reopens a valid final answer.

- A message you send during an empty-response stall gets an answer but does not reset the stall. Only a reply with visible text or a tool call ends it.
- Relative-path hints only suggest. Caudra never rewrites the paths the model sends.

Replies need no JSON format. Tool-like prose, JSON, XML, code blocks, and quoted examples alone trigger neither correction nor execution. Only actual tool calls undergo validation and authorization.

#### Rule fields

Every `agent.steering.rules.<rule>` table accepts the same common fields.

"###,
    );
    write_table(out, SteeringRule::COMMON_FIELDS);
    out.push_str(
        r###"
Custom prompts replace guidance with literal text. Templates and expressions never run. Triggers, budgets, failure details, and enforcement stay unchanged. A prompt cannot authorize a rejected tool call.

Rule-specific values are integers with inclusive ranges. Disable a rule with `enabled = false` instead of setting a positive threshold to zero.

| Field under `rules` | Default | Range | Unit and meaning |
|---------------------|---------|-------|------------------|
"###,
    );
    for rule in SteeringRulesConfig::RULES {
        for field in rule.fields {
            writeln!(
                out,
                "| `{}.{}` | {} | {} | {} |",
                rule.name,
                field.name,
                default_cell(&field.default),
                range_cell(field),
                field.description,
            )
            .unwrap();
        }
    }
    out.push_str(
        r###"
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

"###,
    );
}

fn write_decisions_section(out: &mut String) {
    out.push_str(
        "### `decisions`\n\n\
         `[decisions]` sets deadlines, logging, features, and thresholds across [decision endpoints](/docs/providers/#decision-endpoints).\n\n\
         `caudra auth login --decision` adds and activates a `[decisions.<name>]` endpoint in the global `providers.toml`. \
         [MCP helpers `decide()` and `rerank()`](/docs/mcp/#decisions-and-reranking) require an active endpoint even with all passive features off.\n\n\
         - Without an active endpoint, Caudra validates settings without sending requests, reading keys, or changing logs.\n\
         - With an active endpoint, all [features](#decisions-features) except `memory_nudge` and `task_outcome` default to on. Logging requires `log = true`.\n\
         - Projects can set features to `\"off\"`, set `log = false`, or retain or shorten log retention. Other overrides fail even if they repeat global values.\n\
         - Disabling Auto screening or its active content screening restores prompts for eligible Auto calls. \
         Explicit global screening settings restore prompts even without an endpoint. Defaults do so only with an active endpoint.\n\n\
         Errors for `base_url`, `protocol`, `model`, `api_key_env`, and `allow_http` identify the replacement `providers.toml` table. \
         Replace `api_key_env = \"NAME\"` with `api_key = \"{env:NAME}\"`. \
         The [upgrade](#config-file-versions) comments out `allow_remote` because configuring an endpoint authorizes sending decision context there.\n\n",
    );
    write_table(out, DecisionsConfig::FIELDS);
    write!(
        out,
        "\nMCP snippets receive the same result types across protocols. A refusal cancels the entire evaluation.\n\n\
         - TypeSafe sends only text. OpenAI and Google also receive browser screenshots unless `images = false`.\n\
         - Google refuses blocked inputs. Its yes or no probabilities range from 0.01 to 0.99, so thresholds above 0.99 never match.\n\n\
         Caudra retries HTTP `408`, `429`, and `5xx` responses up to twice, never past the request deadline. \
         Connection failures and other client errors, including `401` and `422`, fail immediately.\n\n\
         | Deadline | Default | Applies to |\n\
         | --- | --- | --- |\n\
         | `timeout_ms` | {timeout_ms} ms | Standard requests and memory recall, which delays turn start |\n\
         | `rerank_timeout_ms` | {rerank_timeout_ms} ms | Every 16 candidates for tool search and [reranking](#reranking) except recall, up to 64 per request |\n\
         | `browser_timeout_ms` | {browser_timeout_ms} ms | Browser steps, including screenshots |\n\n\
         MCP snippets can request up to the larger of `timeout_ms` and `rerank_timeout_ms`. \
         Redaction can miss sensitive text in commands, tasks, tool output, and candidate descriptions. \
         Review requests and [exports](/docs/permissions/auto-mode/#decision-engine-advice) before sharing.\n\n\
         #### `decisions.features`\n\n\
         `decisions.features` sets a mode per feature and rejects unsupported modes.\n\n\
         - `off` disables the feature.\n\
         - `shadow` records predictions without applying them.\n\
         - `advise` adds warnings or suggestions.\n\
         - `enforce` applies the listed behavior without granting permission or relaxing restrictions.\n\n\
         YOLO skips permission advice, Auto screening, and permission checks for shell effects. \
         Other features keep their modes, including content screening, search, skill and module selection, \
         goal checks, subagent routing, question and todo nudges, and reranking. Deny rules and hard limits still apply.\n\n\
         | Feature | Default | Supported modes | Behavior beyond shadow |\n\
         |---------|---------|-----------------|------------------------|\n",
        timeout_ms = DecisionsConfig::default().timeout_ms,
        rerank_timeout_ms = DecisionsConfig::default().rerank_timeout_ms,
        browser_timeout_ms = DecisionsConfig::default().browser_timeout_ms,
    )
    .unwrap();
    for feature in DecisionFeatures::ALL {
        let modes: Vec<String> = feature
            .modes
            .iter()
            .map(|mode| format!("`{}`", mode.as_str()))
            .collect();
        writeln!(
            out,
            "| `{}` | `{}` | {} | {} |",
            feature.name,
            feature.default.as_str(),
            modes.join(", "),
            feature.description,
        )
        .unwrap();
    }
    out.push_str(
        "\n#### `decisions.thresholds`\n\n\
         `decisions.thresholds` sets the scores that trigger each feature.\n\n\
         - Flags trigger at or above the threshold. Goal prescreening triggers at or below it.\n\
         - Content screening requires both signals in the same chunk. After a flag, Auto uses \
         75% of `auto_flag` for uploads and credentials.\n\n",
    );
    write_table(out, DecisionThresholds::FIELDS);
    out.push_str(
        r#"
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

"#,
    );
}

fn write_tool_output_section(out: &mut String) {
    writeln!(out, "### `ui.tool_output_lines`\n").unwrap();
    writeln!(
        out,
        "`ui.tool_output_lines` sets how many terminal rows an open tool card shows before reporting hidden rows.\n\n\
         Wrapped lines count once per row. Click the card to see all output. Values are integers \
         of at least {MIN_TOOL_OUTPUT_LINES}.\n\n\
         - `bash`, `code`, and `task` apply only when `ui.scroll_card_lines` is `0`. Otherwise that \
         setting fixes the window height.\n\
         - `file_write` shows new files in full. For edit, patch, and overwrite diffs, `write` sets \
         a minimum. Raising it changes only diffs long enough to shorten.\n\
         - MCP cards always show the arguments and full answer.\n"
    )
    .unwrap();
    writeln!(out, "| Field | Default | Tools |").unwrap();
    writeln!(out, "|-------|---------|-------|").unwrap();
    for (name, default) in ToolOutputLines::FIELD_DEFAULTS {
        let tools = ToolOutputLines::FIELD_TOOLS
            .iter()
            .find(|(field, _)| field == name)
            .map(|(_, tools)| {
                tools
                    .iter()
                    .map(|tool| format!("`{tool}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        writeln!(out, "| `{name}` | {default} | {tools} |").unwrap();
    }
    writeln!(out).unwrap();
}

const CONFIG_FILES_INTRO: &str = "## Config files\n\n\
    `caudra.toml` holds your settings.\n\n\
    Separate files cover settings Caudra writes, destinations for credentials or processes, \
    and settings with distinct trust, error, or privacy rules.\n\n\
    | File | Scope | Holds | Kept separate because | Reference |\n\
    |------|-------|-------|-----------------------|-----------|\n";
const CONFIG_FILES_COMMANDS: &str = "\n[`caudra config files`](/docs/cli/subcommands/#caudra-config) \
    lists paths and which files exist. `caudra config example FILE` prints a TOML reference, \
    for example `caudra config example mcp`.\n";

const ENVIRONMENT_SECTION: &str = r#"## Environment variables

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

"#;

const FILES_SECTION: &str = r#"## Values from files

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

"#;

const HOT_RELOAD_SECTION: &str = r#"## Hot reload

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
{mcp_reminder}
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
{profile_changes}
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

"#;

/// [`HOT_RELOAD_SECTION`] with its reminders rendered by the code that sends
/// them, so the page cannot drift from what the model reads.
fn hot_reload_section() -> String {
    let profile_notice = configuration_notice(
        surface(EXAMPLE_PROFILE, json!([])),
        surface(EXAMPLE_PROFILE_EDITED, json!([])),
    );
    let (head, tail) = CONFIGURATION_CHANGED_PROMPT
        .split_once(CHANGES_SLOT)
        .expect("the notice has a slot for the changes");
    let profile_changes = profile_notice
        .strip_prefix(head)
        .and_then(|rest| rest.strip_suffix(tail))
        .expect("the notice fills its template");
    HOT_RELOAD_SECTION
        .replace(MCP_REMINDER_SLOT, mcp_servers_reminder().trim_end())
        .replace(PROFILE_CHANGES_SLOT, profile_changes)
}

/// The `# MCP servers` reminder once the example's `analytics` server joins a
/// running `github` server.
fn mcp_servers_reminder() -> String {
    let servers = [
        example_server(
            EXAMPLE_MCP_SERVER,
            EXAMPLE_MCP_TOOL,
            EXAMPLE_MCP_TOOL_DESCRIPTION,
            json!({
                "type": "object",
                "properties": { "sql": { "type": "string" } },
                "required": ["sql"],
            }),
        ),
        example_server(
            EXAMPLE_RUNNING_SERVER,
            EXAMPLE_RUNNING_TOOL,
            EXAMPLE_RUNNING_TOOL_DESCRIPTION,
            json!({
                "type": "object",
                "properties": {
                    "owner": { "type": "string" },
                    "repo": { "type": "string" },
                },
                "required": ["owner", "repo"],
            }),
        ),
    ];
    let listed = catalog::render(&servers, &Names::new(&servers));
    MCP_SERVERS_PROMPT.replace(CATALOG_SLOT, &listed)
}

fn example_server(name: &str, tool: &str, description: &str, input_schema: Value) -> ServerView {
    ServerView {
        name: name.to_owned(),
        title: None,
        state: ServerState::Connected,
        instructions: None,
        tools: vec![ToolView {
            name: tool.to_owned(),
            title: None,
            description: description.to_owned(),
            input_schema,
            output_schema: None,
            read_only: false,
        }],
        resources: false,
    }
}

/// The `# Configuration changed` notice a session carries while `live`
/// differs from the `fixed` prefix.
fn configuration_notice(fixed: Surface, live: Surface) -> String {
    let mut baseline = SurfaceBaseline::default();
    baseline.settle(fixed, true, (), 0, &[]);
    baseline
        .settle(live, false, (), 0, &[])
        .notice
        .expect("the surfaces differ")
}

fn surface(system: &str, tools: Value) -> Surface {
    Surface::new(system.to_owned(), tools)
}

fn write_config_files_section(out: &mut String) {
    out.push_str(CONFIG_FILES_INTRO);
    for file in CONFIG_FILES {
        let scopes: Vec<&str> = file.scopes.iter().map(|scope| scope.label()).collect();
        let needs = file
            .feature
            .map(|feature| format!(" (needs `experimental.{}`)", feature.key()))
            .unwrap_or_default();
        let reference = if file.example.is_some() {
            format!(
                "[`{}`]({})",
                file.example_command(),
                gen_reference_configs::link(file)
            )
        } else {
            "-".to_owned()
        };
        writeln!(
            out,
            "| [`{name}`]({docs}) | {scopes} | {holds}{needs} | {why} | {reference} |",
            name = file.name,
            docs = file.docs,
            scopes = scopes.join(", "),
            holds = file.holds,
            why = file.separate_because,
        )
        .unwrap();
    }
    out.push_str(CONFIG_FILES_COMMANDS);
}

/// Every file the global config directory can hold, in catalog order.
fn config_dir_files() -> String {
    let names: Vec<String> = CONFIG_FILES
        .iter()
        .filter(|file| file.scopes.contains(&Scope::Global))
        .map(|file| format!("`{}`", file.name))
        .collect();
    join_and(&names)
}

fn version_rows() -> String {
    VERSIONED_FILES
        .iter()
        .map(|(format, when_newer)| {
            let without = if format.requires_version {
                VERSION_REQUIRED
            } else {
                VERSION_OPTIONAL
            };
            format!(
                "| `{}` | {} | {without} | {when_newer} |\n",
                format.file, format.latest
            )
        })
        .collect()
}

fn upgraded_example() -> String {
    let stamp = Stamp {
        by: UPGRADE_EXAMPLE_BY.to_owned(),
        on: UPGRADE_EXAMPLE_ON,
    };
    migrate(UPGRADE_EXAMPLE, &CONFIG_FORMAT, &stamp)
        .expect("the upgrade example migrates")
        .text
        .expect("the upgrade example is behind the latest format")
}

pub fn generate() -> String {
    let mut out = page_header(
        "Configuration",
        "caudra.toml settings, experimental features, separate profile files, and directory layout.",
    );

    writeln!(
        out,
        "\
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
"
    )
    .unwrap();
    write_config_files_section(&mut out);
    writeln!(
        out,
        "
## Example

All `caudra.toml` fields are optional, including the initial `version = {version}`.

```toml
[ui]
splash_animation = true
mouse_scroll_lines = {mouse_scroll}
theme = \"tokyonight\"

[ui.tool_output_lines]
bash = {tol_bash}
read = {tol_read}

[agent]
max_output_lines = {max_output_lines}

[provider]
default_model = \"anthropic/claude-sonnet-4-6\"
allowed_models = [\"anthropic/*\", \"openai/gpt-5\"]
excluded_models = [\"*/*-preview\"]

[storage]
max_log_files = {max_log_files}

[plugins.bash]
timeout_secs = 180

[plugins.index]
max_file_size_mb = 4
```

Caudra [upgrades files without a version](#config-file-versions). Unknown fields and wrong types cause an immediate error with the file and line. [Reference configs]({reference}) and [`caudra config example`](/docs/cli/subcommands/#caudra-config) list every setting with its type, default, and description.

Model filters apply to selectors, CLI and API model changes, delegation, and `caudra models`.

- `provider.allowed_models` matches `provider/model-id` glob patterns. `*` matches `/`, so `opencode/*` includes nested IDs. An omitted or empty list allows all models by default.
- `provider.excluded_models` removes matches even if the allowed list includes them.
- Each project list replaces its global counterpart. Omit a list to inherit it or use `[]` to clear it.
",
        mouse_scroll = DEFAULT_MOUSE_SCROLL_LINES + 2,
        tol_bash = ToolOutputLines::DEFAULT.bash + 3,
        tol_read = ToolOutputLines::DEFAULT.read + 2,
        max_output_lines = DEFAULT_MAX_OUTPUT_LINES + 1000,
        max_log_files = DEFAULT_MAX_LOG_FILES / 2,
        version = CONFIG_VERSION,
        reference = gen_reference_configs::link(&files::CAUDRA),
    )
    .unwrap();
    out.push_str(ENVIRONMENT_SECTION);
    out.push_str(FILES_SECTION);
    out.push_str(&hot_reload_section());
    write_experimental_section(&mut out);
    write_migration_section(&mut out);

    out.push_str("## Full Reference\n\n`caudra.toml` groups settings by table.\n\n");
    out.push_str("### Top-level\n\nSession defaults go before the first table header.\n\n");
    write_table(&mut out, TOP_LEVEL_FIELDS);
    writeln!(out).unwrap();

    write_section(
        &mut out,
        "ui",
        UiConfig::FIELDS,
        "`[ui]` controls the terminal display and input.",
    );
    write_theme_section(&mut out);
    write_update_check_section(&mut out);
    write_tool_output_section(&mut out);
    write_section(
        &mut out,
        "agent",
        AgentConfig::FIELDS,
        "`[agent]` controls agent behavior and tool limits.",
    );
    write_section(
        &mut out,
        "agent.messaging",
        MessagingConfig::FIELDS,
        "`[agent.messaging]` controls messages between sessions.",
    );
    write_shell_env_section(&mut out);
    write_steering_section(&mut out);
    write_section(
        &mut out,
        "provider",
        ProviderConfig::FIELDS,
        "`[provider]` sets the default model and filters available models.",
    );
    write_section(
        &mut out,
        "models",
        ModelsConfig::FIELDS,
        "`[models]` controls model list updates and measurements.",
    );
    write_section(
        &mut out,
        "storage",
        StorageConfig::FIELDS,
        "`[storage]` sets session and log storage options.",
    );
    write_retention_section(&mut out);
    write_snapshots_section(&mut out);
    write_telemetry_section(&mut out);
    write_worktrees_section(&mut out);
    write_code_intel_section(&mut out);
    write_images_section(&mut out);
    write_websearch_section(&mut out);
    write_decisions_section(&mut out);
    write_hooks_section(&mut out);
    write_apps_section(&mut out);
    write_autopilot_section(&mut out);
    write_web_section(&mut out);
    write_serve_section(&mut out);
    write_computers_section(&mut out);
    write_link_section(&mut out);
    write_connect_section(&mut out);
    write_push_section(&mut out);
    write_memory_section(&mut out);
    write_projects_section(&mut out);

    writeln!(out, "## Plugins\n").unwrap();
    writeln!(
        out,
        "`[plugins]` configures built-in tools without Lua.\n\n\
         - All bundled features start enabled. `enabled = false` disables the tools for that key. \
         `plugins.bash` controls `shell` and `plugins.edit` controls `file_edit` and `file_apply_patch`.\n\
         - To [disable individual tools](/docs/tools/#disabling-tools), use `agent.disabled_tools`.\n\
         - Typos, wrong types, and unknown plugin names cause startup errors.\n\
         - Your own [experimental Lua plugins](/docs/plugins/) go in `~/.config/caudra/lua/` \
         and require `experimental.lua_plugins`.\n"
    )
    .unwrap();
    writeln!(
        out,
        "\
```toml
[plugins.bash]
timeout_secs = 180

[plugins.websearch]
enabled = false
```\n"
    )
    .unwrap();

    write_plugin_options(&mut out);

    writeln!(out, "## Validation\n").unwrap();
    writeln!(
        out,
        "For an out-of-range value, `ConfigError` names the field, its value, and the limit it crossed."
    )
    .unwrap();

    writeln!(
        out,
        "
## Directory layout

Caudra uses XDG directories on Linux and macOS and Roaming AppData for config, data, state, and logs on Windows.

| Purpose | Linux / macOS | Windows |
|---------|---------------|---------|
| Config | `~/.config/caudra/` | `%APPDATA%\\caudra\\` |
| Data | `~/.local/share/caudra/` | `%APPDATA%\\caudra\\` |
| State | `~/.local/state/caudra/` | `%APPDATA%\\caudra\\` |
| Logs | `~/.local/logs/caudra/` | `%APPDATA%\\caudra\\` |
| Cache | `~/.cache/caudra/` | `%LOCALAPPDATA%\\caudra\\` |
| Scratch | `$TMPDIR/caudra/` | `%TEMP%\\caudra\\` |

- Config holds {config_files}.
- State holds sessions, their images and PDFs in `media/`, auth tokens, memories, plans, model jobs, and [backups](#backups). Removing `…/state/caudra/projects/<project-id>/` clears that project's state, including notes and plan documents. The ID combines the directory name and a hash of its path.
- On Windows, the installer puts the binary in `%LOCALAPPDATA%\\caudra`.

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
{version_rows}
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
{upgrade_before}```

After the upgrade:

```toml
{upgrade_after}```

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

The [state directory](#directory-layout) starts at `~/.local/state/caudra/` on Linux and macOS or `%APPDATA%\\caudra\\` on Windows. The `Memory` model summarizes notes in the background for the system prompt. Set [`agent.summarize_memory`](#agent) to `false` to avoid that cost. [Memory](/docs/memory/) covers the journal, the view, and `/memory`.

Related pages: [Skills](/docs/skills/), [CLI](/docs/cli/), [Providers](/docs/providers/#providers-toml).",
        config_files = config_dir_files(),
        version_rows = version_rows(),
        upgrade_before = UPGRADE_EXAMPLE,
        upgrade_after = upgraded_example(),
    )
    .unwrap();

    out
}

#[cfg(test)]
mod tests {
    use caudra_config::config_file::{CONFIG_FORMAT, GlobalConfigFile};
    use caudra_config::interpolation::{ENV_OPEN, FILE_OPEN, Lookup};
    use caudra_config::migration;
    use caudra_config::{
        AgentConfig, ConfigValue, DecisionsConfig, Feature, SteeringConfig,
        decisions::RawDecisionsConfig,
    };
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{
        generate, write_decisions_section, write_experimental_section, write_steering_section,
    };

    const MODEL: &str = "provider/model";
    const HEADING: &str = "### `agent.steering`";
    const PROMPT_ROW: &str = "| `prompt` | string | unset |";
    const RULE_COUNT: usize = 9;
    const TOML_FENCE: &str = "```toml\n";
    const FENCE_END: &str = "```";
    /// A reference needs a real environment or file, and caudra-config tests
    /// those. The examples only have to be valid settings once it is gone.
    const REFERENCE_PLACEHOLDER: &str = "{";

    #[test]
    fn experimental_reference_lists_every_switch_off() {
        let mut reference = String::new();
        write_experimental_section(&mut reference);
        for feature in Feature::ALL {
            let row = format!("| `{}` | `false` |", feature.key());
            assert!(
                reference.lines().any(|line| line.starts_with(&row)),
                "{row}"
            );
        }
    }

    #[test]
    fn every_toml_example_is_a_valid_global_config() {
        let page = generate();
        let examples: Vec<&str> = page
            .split(TOML_FENCE)
            .skip(1)
            .filter_map(|rest| rest.split_once(FENCE_END).map(|(body, _)| body))
            .collect();
        assert!(!examples.is_empty());
        for example in examples {
            let shape = example
                .replace(ENV_OPEN, REFERENCE_PLACEHOLDER)
                .replace(FILE_OPEN, REFERENCE_PLACEHOLDER);
            let loaded = migration::upgrade_text(shape, &CONFIG_FORMAT)
                .unwrap_or_else(|error| panic!("{error}\n{example}"));
            if let Err(error) = GlobalConfigFile::parse(&loaded.text, Lookup::Refused) {
                panic!("{error}\n{example}");
            }
        }
    }

    #[test_case("base_url")]
    #[test_case("protocol")]
    #[test_case("model")]
    #[test_case("api_key_env")]
    #[test_case("allow_remote")]
    #[test_case("allow_http")]
    fn decision_reference_lists_no_connection_keys(field: &str) {
        let mut reference = String::new();
        write_decisions_section(&mut reference);
        let prefix = format!("| `{field}` |");
        assert!(!reference.lines().any(|line| line.starts_with(&prefix)));
    }

    #[test_case("off")]
    #[test_case("shadow")]
    #[test_case("advise")]
    #[test_case("enforce")]
    fn decision_reference_modes_match_validation(mode: &str) {
        let defaults = serde_json::to_value(DecisionsConfig::default().features).unwrap();
        let mut reference = String::new();
        write_decisions_section(&mut reference);
        for (feature, default) in defaults.as_object().unwrap() {
            let row = reference
                .lines()
                .find(|line| line.starts_with(&format!("| `{feature}` |")))
                .unwrap();
            assert_eq!(
                row.split('|').nth(2).unwrap().trim(),
                format!("`{}`", default.as_str().unwrap())
            );
            let documented = row
                .split('|')
                .nth(3)
                .unwrap()
                .contains(&format!("`{mode}`"));
            let raw: RawDecisionsConfig =
                serde_json::from_value(json!({"features": {feature: mode}})).unwrap();
            assert_eq!(documented, raw.resolve().is_ok(), "{feature}: {mode}");
        }
    }

    #[test]
    fn decision_reference_covers_threshold_defaults() {
        let defaults = serde_json::to_value(DecisionsConfig::default().thresholds).unwrap();
        let mut reference = String::new();
        write_decisions_section(&mut reference);
        for (field, value) in defaults.as_object().unwrap() {
            let default = if value.is_null() {
                ConfigValue::Unset.format_default()
            } else {
                format!("`{value}`")
            };
            let prefix = format!("| `{field}` | float | {default} |");
            assert!(
                reference.lines().any(|line| line.starts_with(&prefix)),
                "{field}"
            );
        }
    }

    #[test]
    fn steering_reference_matches_resolved_defaults() {
        let config = SteeringConfig::default();
        config.validate().unwrap();
        let policy = serde_json::to_value(config.resolve(MODEL)).unwrap();
        let mut reference = String::new();
        write_steering_section(&mut reference);
        assert_eq!(reference.matches(HEADING).count(), 1);
        assert!(
            AgentConfig::FIELDS
                .iter()
                .all(|field| field.name != "steering")
        );
        assert!(reference.lines().any(|line| line.starts_with(PROMPT_ROW)));

        for field in [
            "enabled",
            "max_recoveries",
            "max_advisories",
            "max_stalled_turns",
        ] {
            let row = reference
                .lines()
                .find(|line| line.starts_with(&format!("| `{field}` |")))
                .unwrap();
            assert_eq!(
                row.split('|').nth(3).unwrap().trim(),
                format!("`{}`", policy[field])
            );
        }

        let mut numeric_fields = 0;
        let rules = policy["rules"].as_object().unwrap();
        assert_eq!(rules.len(), RULE_COUNT);
        for (rule, fields) in rules {
            assert!(
                reference
                    .lines()
                    .any(|line| line.starts_with(&format!("| `{rule}` |")))
            );
            for (field, value) in fields.as_object().unwrap() {
                match field.as_str() {
                    "enabled" => assert_eq!(value, &Value::Bool(true)),
                    "prompt" => assert_eq!(value, &Value::Null),
                    _ => {
                        assert!(value.is_number());
                        let prefix = format!("| `{rule}.{field}` | `{value}` |");
                        assert!(reference.lines().any(|line| line.starts_with(&prefix)));
                        numeric_fields += 1;
                    }
                }
            }
        }
        assert_eq!(
            reference
                .lines()
                .filter(
                    |line| line.starts_with("| `") && line.split('|').nth(1).unwrap().contains('.')
                )
                .count(),
            numeric_fields
        );
    }

    #[test_case("/max_recoveries", 32; "combined_recoveries")]
    #[test_case("/max_advisories", 4; "combined_advisories")]
    #[test_case("/rules/truncation/max_attempts", 3; "truncation_attempts")]
    #[test_case("/rules/abandoned_turn/max_attempts", 2; "abandoned_turn_attempts")]
    fn steering_numeric_defaults(path: &str, expected: u64) {
        let policy = serde_json::to_value(SteeringConfig::default().resolve(MODEL)).unwrap();
        assert_eq!(policy.pointer(path).and_then(Value::as_u64), Some(expected));
    }
}
