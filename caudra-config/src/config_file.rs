use std::io;
use std::path::{Path, PathBuf};

use caudra_storage::paths;
use caudra_storage::sessions::SOURCE_CODE_TOOL_RENAMES;
use serde::Deserialize;
use serde::de::IntoDeserializer;
use thiserror::Error;
use toml::de::{DeTable, Deserializer as TomlDeserializer, Error as TomlError};
use toml_edit::{Array as TomlArray, Value as TomlValue};

use crate::config_version::{CONFIG_VERSION_KEY, ConfigVersion};
use crate::experimental::FeatureFlags;
use crate::global_file::{Position, Problem};
use crate::interpolation::{self, ConfigTextError, InterpolationError, Lookup};
use crate::link::LINK_TABLE;
use crate::link_limits;
use crate::migration::{self, ArrayRename, ConfigFormat, MigrationError, ReadError, Step, Upgrade};
use crate::shell_env::written_set;
use crate::{CODE_TOOL_NAME, PROJECT_DIR, RawConfig};

pub const CONFIG_FILE: &str = "caudra.toml";
pub const CONFIG_VERSION: u32 = 14;
pub const CONFIG_FORMAT: ConfigFormat = ConfigFormat {
    file: CONFIG_FILE,
    latest: CONFIG_VERSION,
    steps: &[
        Step {
            from: 1,
            why: None,
            apply: upgrade_from_1,
        },
        Step {
            from: 2,
            why: Some(SHELL_ETA_WHY),
            apply: upgrade_from_2,
        },
        Step {
            from: 3,
            why: Some(AUTOPILOT_WHY),
            apply: upgrade_from_3,
        },
        Step {
            from: 4,
            why: None,
            apply: upgrade_from_4,
        },
        Step {
            from: 5,
            why: Some(IMAGE_MODEL_WHY),
            apply: upgrade_from_5,
        },
        Step {
            from: 6,
            why: Some(AGENT_MESSAGING_WHY),
            apply: upgrade_from_6,
        },
        Step {
            from: 7,
            why: Some(WORKFLOWS_WHY),
            apply: upgrade_from_7,
        },
        Step {
            from: 8,
            why: Some(LINK_LIMITS_WHY),
            apply: upgrade_from_8,
        },
        Step {
            from: 9,
            why: Some(SANDBOXES_WHY),
            apply: upgrade_from_9,
        },
        Step {
            from: 10,
            why: Some(REMOTE_WORKCELL_WHY),
            apply: upgrade_from_10,
        },
        Step {
            from: 11,
            why: Some(HOOKS_WHY),
            apply: upgrade_from_11,
        },
        Step {
            from: 12,
            why: Some(SERVE_WHY),
            apply: upgrade_from_12,
        },
        Step {
            from: 13,
            why: Some(PROMOTED_WHY),
            apply: upgrade_from_13,
        },
    ],
    requires_version: false,
};
pub const INIT_LUA_FILE: &str = "init.lua";
const EXPERIMENTAL_KEY: &str = "experimental";
const CODE_LINES_WHY: &str = "the `code` tool now runs plain computation";
pub(crate) const SOURCE_CODE_WHY: &str =
    "the code-graph tools are now `source_code_context` and `source_code_refs`";
const DEFER_BUILTIN_TOOLS_WHY: &str =
    "the tools it deferred are now `code` modules (`image`, `host`, `automation`)";
const TOOL_SEARCH_WHY: &str = "no tool is loaded on demand any more";
const ALLOW_REMOTE_WHY: &str =
    "configuring a decision endpoint is now the consent to send decision context to it";
const DECISION_ENGINE_WHY: &str = "the decision engine is no longer experimental";
const AUTOPILOT_WHY: &str = "autopilot is no longer experimental";
const TASK_EXECUTION_WHY: &str = "the model now chooses per task whether it runs in the background";
const SHELL_EXECUTION_WHY: &str = "a shell call now waits up to `agent.shell_foreground_limit_secs` and then moves to the background, or starts there with `background: true`";
const SHELL_ASYNC_THRESHOLD_WHY: &str = "timeoutSec is now only the deadline; a shell call moves to the background after `agent.shell_foreground_limit_secs`, or starts there with `background: true`";
const CONTINUATION_TURNS_WHY: &str =
    "truncation is now a steering rule, limited by `agent.steering.rules.truncation.max_attempts`";
const SHELL_ETA_WHY: &str = "shell ETAs come from a local model now, switched by `agent.shell_eta`";
const IMAGE_MODEL_WHY: &str = "the image model is now `images.model`, as `<backend>/<model>`";
const AGENT_MESSAGING_WHY: &str =
    "messaging now also reaches persistent agents, other machines, and webhooks";
const WORKFLOWS_WHY: &str = "workflows are no longer part of Caudra";
const SANDBOXES_WHY: &str = "managed sandboxes are no longer part of Caudra";
const REMOTE_WORKCELL_WHY: &str = "direct remote Workcell connections are no longer part of Caudra";
const HOOKS_WHY: &str = "automations are now hooks, which a session registers for itself";
const HOOK_LIMITS_WHY: &str = "hooks have no `http()`";
const SERVE_WHY: &str = "the web server is no longer experimental";
const PROMOTED_WHY: &str = "this feature is no longer experimental";
const AGENT_MESSAGING_KEY: &str = "agent_messaging";
const HOOKS_KEY: &str = "hooks";
const AUTOMATIONS_KEY: &str = "automations";
const AUTOMATION_TOOL: &str = "automation";
/// The reading calls of the `hooks` module, which fold where the `automation` tool's card did.
pub(crate) const HOOK_READ_ENTRIES: [&str; 2] = ["hooks.list", "hooks.history"];
/// Hooks are a `code` module, which no tool list can disable.
const AUTOMATION_TOOL_RETIRED: [(&str, ArrayRename); 1] = [(AUTOMATION_TOOL, ArrayRename::Retire)];
const LINK_LIMITS_WHY: &str = "it moved to this machine's link limits, which `caudra link limits` shows and the hub that manages the machine sets";
/// The tools and read entries that went with them.
const WORKFLOW_TOOL_ENTRIES: [&str; 2] = ["workflow", "workflow_read"];
const CODE_REQUIRED_WHY: &str = "`code`, which replaced `python_execution` and `mcp`, cannot be disabled; turn off a module's tool group instead";
/// `code` and the tools it replaced, which could be disabled while they were
/// tools of their own.
const UNDISABLEABLE_TOOLS: [&str; 3] = ["python_execution", "mcp", CODE_TOOL_NAME];

#[derive(Debug, Error)]
pub enum ConfigFileError {
    #[error("resolve the config directory: {0}")]
    ConfigDir(#[source] io::Error),
    #[error(transparent)]
    Read(#[from] ReadError),
    #[error("invalid {}: {source}", path.display())]
    Invalid {
        path: PathBuf,
        #[source]
        source: Box<TomlError>,
    },
    #[error("invalid {}: {source}", path.display())]
    Reference {
        path: PathBuf,
        #[source]
        source: InterpolationError,
    },
    #[error(
        "invalid {}: [experimental] is global-only; move it to the global caudra.toml",
        path.display()
    )]
    ProjectExperimental { path: PathBuf },
}

/// The user-global `caudra.toml`: experimental opt-ins and ordinary settings.
#[derive(Debug, Default)]
pub struct GlobalConfigFile {
    pub features: FeatureFlags,
    pub settings: RawConfig,
}

/// The global config directory, resolved without creating it, so reading
/// defaults never writes anything.
pub fn resolve_config_dir() -> Result<PathBuf, ConfigFileError> {
    paths::config_dir_path().map_err(ConfigFileError::ConfigDir)
}

pub fn global_config_path(config_dir: &Path) -> PathBuf {
    config_dir.join(CONFIG_FILE)
}

pub fn project_config_path(cwd: &Path) -> PathBuf {
    cwd.join(PROJECT_DIR).join(CONFIG_FILE)
}

pub fn global_init_lua_path(config_dir: &Path) -> PathBuf {
    config_dir.join(INIT_LUA_FILE)
}

pub fn project_init_lua_path(cwd: &Path) -> PathBuf {
    cwd.join(PROJECT_DIR).join(INIT_LUA_FILE)
}

impl GlobalConfigFile {
    pub fn parse(text: &str, lookup: Lookup<'_>) -> Result<Self, ConfigTextError> {
        let (features, settings) = parse(text, lookup)?;
        Ok(Self {
            features: features.unwrap_or_default(),
            settings,
        })
    }
}

/// A missing file means every default, including every experiment off.
pub fn load_global_config(path: &Path) -> Result<GlobalConfigFile, ConfigFileError> {
    match migration::read(path, &CONFIG_FORMAT)? {
        Some(loaded) => GlobalConfigFile::parse(&loaded.text, Lookup::Global(path))
            .map_err(|source| invalid(path, source)),
        None => Ok(GlobalConfigFile::default()),
    }
}

/// Whether `text`, the global `caudra.toml` at `path` in the latest format,
/// loads into a valid config.
pub fn validate_global(path: &Path, text: &str) -> Result<(), String> {
    check_global(path, text).map_err(|problem| problem.message)
}

/// [`validate_global`], with where in `text` the problem is when it has a place.
pub(crate) fn check_global(path: &Path, text: &str) -> Result<(), Problem> {
    GlobalConfigFile::parse(text, Lookup::Global(path))
        .map_err(|error| Problem {
            at: match &error {
                ConfigTextError::Toml(source) => {
                    source.span().map(|span| Position::of(text, span.start))
                }
                ConfigTextError::Reference(source) => Some(Position::line(source.line())),
            },
            message: error.to_string(),
        })?
        .settings
        .into_config(false)
        .map(drop)
        .map_err(|error| Problem {
            message: error.to_string(),
            at: None,
        })
}

/// A repository must never opt its users into an experiment or read their
/// environment, so both are refused outright rather than ignored.
pub fn load_project_config(path: &Path) -> Result<RawConfig, ConfigFileError> {
    match migration::read(path, &CONFIG_FORMAT)? {
        Some(loaded) => parse_project(path, &loaded.text),
        None => Ok(RawConfig::default()),
    }
}

/// Whether `text`, the project `caudra.toml` at `path` in the latest format,
/// loads into a valid config.
pub fn validate_project(path: &Path, text: &str) -> Result<(), String> {
    parse_project(path, text)
        .map_err(|error| error.to_string())?
        .into_config(false)
        .map(drop)
        .map_err(|error| error.to_string())
}

pub(crate) fn parse_project(path: &Path, text: &str) -> Result<RawConfig, ConfigFileError> {
    match parse(text, Lookup::Refused).map_err(|source| invalid(path, source))? {
        (Some(_), _) => Err(ConfigFileError::ProjectExperimental {
            path: path.to_path_buf(),
        }),
        (None, settings) => Ok(settings),
    }
}

fn invalid(path: &Path, error: ConfigTextError) -> ConfigFileError {
    let path = path.to_path_buf();
    match error {
        ConfigTextError::Toml(source) => ConfigFileError::Invalid {
            path,
            source: Box::new(source),
        },
        ConfigTextError::Reference(source) => ConfigFileError::Reference { path, source },
    }
}

/// The envelope keys come off a spanned table before the settings are read,
/// so `RawConfig` keeps rejecting unknown keys and every error keeps its line.
fn parse(
    text: &str,
    lookup: Lookup<'_>,
) -> Result<(Option<FeatureFlags>, RawConfig), ConfigTextError> {
    ConfigVersion::<CONFIG_VERSION>::check_document(text)?;
    let located = |mut error: TomlError| {
        error.set_input(Some(text));
        error
    };
    let mut root = DeTable::parse(text)?;
    root.get_mut().remove(CONFIG_VERSION_KEY);
    let features = root
        .get_mut()
        .remove(EXPERIMENTAL_KEY)
        .map(|table| FeatureFlags::deserialize(table.into_deserializer()))
        .transpose()
        .map_err(located)?;
    let written = written_set(root.get_ref());
    interpolation::expand(root.get_mut(), text, lookup)?;
    let mut settings = RawConfig::deserialize(TomlDeserializer::from(root)).map_err(located)?;
    if let Some(shell_env) = &mut settings.agent.shell_env {
        shell_env.written = written;
    }
    Ok((features, settings))
}

fn upgrade_from_1(upgrade: &mut Upgrade<'_>) -> Result<(), MigrationError> {
    upgrade.because(CODE_LINES_WHY).rename_key(
        &["ui", "tool_output_lines"],
        "python_execution",
        CODE_TOOL_NAME,
    )?;
    upgrade.because(SOURCE_CODE_WHY).rename_key(
        &["decisions", "features"],
        "code_context",
        "source_code_context",
    )?;
    upgrade.rename_in_array(
        &["agent"],
        "disabled_tools",
        &SOURCE_CODE_TOOL_RENAMES.map(|(old, new)| (old, ArrayRename::To(new))),
    );
    upgrade.because(CODE_REQUIRED_WHY).rename_in_array(
        &["agent"],
        "disabled_tools",
        &UNDISABLEABLE_TOOLS.map(|tool| (tool, ArrayRename::Retire)),
    );
    upgrade
        .because(DEFER_BUILTIN_TOOLS_WHY)
        .retire_key(&["agent"], "defer_builtin_tools");
    upgrade
        .because(CONTINUATION_TURNS_WHY)
        .retire_key(&["agent"], "max_continuation_turns");
    upgrade
        .because(TOOL_SEARCH_WHY)
        .retire_key(&["decisions", "features"], "tool_search");
    upgrade
        .because(ALLOW_REMOTE_WHY)
        .retire_key(&["decisions"], "allow_remote");
    upgrade
        .because(DECISION_ENGINE_WHY)
        .retire_key(&[EXPERIMENTAL_KEY], "decision_engine");
    Ok(())
}

fn upgrade_from_2(upgrade: &mut Upgrade<'_>) -> Result<(), MigrationError> {
    upgrade.retire_key(&["decisions", "features"], "shell_duration");
    upgrade.retire_key(&["decisions", "thresholds"], "shell_duration");
    upgrade.retire_key(&["decisions", "thresholds"], "shell_endless");
    Ok(())
}

fn upgrade_from_3(upgrade: &mut Upgrade<'_>) -> Result<(), MigrationError> {
    upgrade.retire_key(&[EXPERIMENTAL_KEY], "autopilot");
    Ok(())
}

fn upgrade_from_4(upgrade: &mut Upgrade<'_>) -> Result<(), MigrationError> {
    upgrade
        .because(TASK_EXECUTION_WHY)
        .retire_key(&["agent"], "task_execution");
    upgrade
        .because(SHELL_EXECUTION_WHY)
        .retire_key(&["agent"], "shell_execution");
    upgrade
        .because(SHELL_ASYNC_THRESHOLD_WHY)
        .retire_key(&["agent"], "shell_async_threshold_secs");
    Ok(())
}

fn upgrade_from_5(upgrade: &mut Upgrade<'_>) -> Result<(), MigrationError> {
    upgrade.retire_key(&["agent"], "image_model");
    Ok(())
}

fn upgrade_from_6(upgrade: &mut Upgrade<'_>) -> Result<(), MigrationError> {
    upgrade.rename_key(
        &[EXPERIMENTAL_KEY],
        "cross_session_messaging",
        AGENT_MESSAGING_KEY,
    )
}

fn upgrade_from_8(upgrade: &mut Upgrade<'_>) -> Result<(), MigrationError> {
    for key in link_limits::KEYS {
        upgrade.retire_key(&[LINK_TABLE], key);
    }
    Ok(())
}

fn upgrade_from_7(upgrade: &mut Upgrade<'_>) -> Result<(), MigrationError> {
    upgrade.retire_key(&[EXPERIMENTAL_KEY], "workflows");
    upgrade.retire_key(&["plugins", "skill"], "workflow_dev");
    let retired = WORKFLOW_TOOL_ENTRIES.map(|entry| (entry, ArrayRename::Retire));
    upgrade.rename_in_array(&["ui"], "always_collapsed", &retired);
    upgrade.rename_in_array(&["agent"], "disabled_tools", &retired);
    Ok(())
}

fn upgrade_from_9(upgrade: &mut Upgrade<'_>) -> Result<(), MigrationError> {
    upgrade.retire_key(&[EXPERIMENTAL_KEY], "sandboxes");
    Ok(())
}

fn upgrade_from_10(upgrade: &mut Upgrade<'_>) -> Result<(), MigrationError> {
    upgrade.retire_key(&[EXPERIMENTAL_KEY], "remote_workcell");
    Ok(())
}

/// Nothing armed carries over, so the experiment is retired rather than renamed, while the turn
/// limits keep their meaning under `[hooks]`.
fn upgrade_from_11(upgrade: &mut Upgrade<'_>) -> Result<(), MigrationError> {
    upgrade.retire_key(&[EXPERIMENTAL_KEY], AUTOMATIONS_KEY);
    upgrade.rename_key(&["plugins", "skill"], "automation_dev", "hooks")?;
    upgrade.map_value(&["ui"], "always_collapsed", hook_reads);
    upgrade.rename_in_array(&["agent"], "disabled_tools", &AUTOMATION_TOOL_RETIRED);
    upgrade.rename_key(&[], AUTOMATIONS_KEY, HOOKS_KEY)?;
    upgrade
        .because(HOOK_LIMITS_WHY)
        .retire_key(&[HOOKS_KEY], "allow_private_network");
    Ok(())
}

fn upgrade_from_12(upgrade: &mut Upgrade<'_>) -> Result<(), MigrationError> {
    upgrade.retire_key(&[EXPERIMENTAL_KEY], "serve");
    Ok(())
}

fn upgrade_from_13(upgrade: &mut Upgrade<'_>) -> Result<(), MigrationError> {
    for key in [
        AGENT_MESSAGING_KEY,
        HOOKS_KEY,
        "connect",
        "push",
        "graphs",
        "apps",
    ] {
        upgrade.retire_key(&[EXPERIMENTAL_KEY], key);
    }
    Ok(())
}

/// `entries` with the `automation` tool replaced by the `hooks` module's reading calls.
fn hook_reads(entries: &TomlValue) -> Option<TomlValue> {
    let entries = entries.as_array()?;
    if !entries
        .iter()
        .any(|entry| entry.as_str() == Some(AUTOMATION_TOOL))
    {
        return None;
    }
    let mut kept: Vec<&str> = entries
        .iter()
        .filter_map(TomlValue::as_str)
        .filter(|entry| *entry != AUTOMATION_TOOL)
        .collect();
    for read in HOOK_READ_ENTRIES {
        if !kept.contains(&read) {
            kept.push(read);
        }
    }
    Some(TomlValue::Array(kept.into_iter().collect::<TomlArray>()))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::{
        CONFIG_FILE, CONFIG_FORMAT, ConfigFileError, HOOK_READ_ENTRIES, load_global_config,
        load_project_config, project_config_path, validate_global, validate_project,
    };
    use crate::decisions::FeatureMode;
    use crate::experimental::{Feature, FeatureFlags};
    use crate::interpolation::{ENV_OPEN, FILE_OPEN};
    use crate::migration::{MigrationError, ReadError, migrate, test_stamp};
    use crate::{ENV_FILE, InboundPolicy};
    use test_case::test_case;

    const ENDPOINT_HOST: &str = "CAUDRA_TEST_CONFIG_FILE_ENDPOINT_HOST";
    /// Neither a variable nor a file has this name.
    const MISSING_THEME: &str = "CAUDRA_TEST_CONFIG_FILE_MISSING_THEME";
    const GLOBAL_SCOPE: &str = "global";
    const PROJECT_SCOPE: &str = "project";
    const LEGACY_GLOBAL: &str = "\
# My Caudra config

version = 1

[ui.tool_output_lines]
# keep code output short
python_execution = 40
bash = 30

[agent]
todo_reminder = false
defer_builtin_tools = true
# truncation retries
max_continuation_turns = 5
disabled_tools = [\"code_context\", \"python_execution\", \"webfetch\"]

[decisions]
allow_remote = true

[decisions.features]
code_context = \"shadow\" # try it first
tool_search = \"off\"

[experimental]
decision_engine = true
serve = true
";
    const LEGACY_GLOBAL_UPGRADED: &str = "\
# My Caudra config

# Upgraded by Caudra 9.9.9 on 2026-10-20: version 1 → 14.
version = 14

[ui.tool_output_lines]
# Upgraded by Caudra 9.9.9 on 2026-10-20: renamed `ui.tool_output_lines.python_execution` to `code`, because the `code` tool now runs plain computation.
#
# keep code output short
code = 40
bash = 30

[agent]
todo_reminder = false
# Upgraded by Caudra 9.9.9 on 2026-10-20: retired `agent.defer_builtin_tools`, because the tools it deferred are now `code` modules (`image`, `host`, `automation`).
# defer_builtin_tools = true
# Upgraded by Caudra 9.9.9 on 2026-10-20: retired `agent.max_continuation_turns`, because truncation is now a steering rule, limited by `agent.steering.rules.truncation.max_attempts`.
#
# truncation retries
# max_continuation_turns = 5
# Upgraded by Caudra 9.9.9 on 2026-10-20: renamed `code_context` to `source_code_context` in `agent.disabled_tools`, because the code-graph tools are now `source_code_context` and `source_code_refs`.
# Upgraded by Caudra 9.9.9 on 2026-10-20: removed `python_execution` in `agent.disabled_tools`, because `code`, which replaced `python_execution` and `mcp`, cannot be disabled; turn off a module's tool group instead.
disabled_tools = [\"source_code_context\", \"webfetch\"]

[decisions]
# Upgraded by Caudra 9.9.9 on 2026-10-20: retired `decisions.allow_remote`, because configuring a decision endpoint is now the consent to send decision context to it.
# allow_remote = true

[decisions.features]
# Upgraded by Caudra 9.9.9 on 2026-10-20: renamed `decisions.features.code_context` to `source_code_context`, because the code-graph tools are now `source_code_context` and `source_code_refs`.
source_code_context = \"shadow\" # try it first
# Upgraded by Caudra 9.9.9 on 2026-10-20: retired `decisions.features.tool_search`, because no tool is loaded on demand any more.
# tool_search = \"off\"

[experimental]
# Upgraded by Caudra 9.9.9 on 2026-10-20: retired `experimental.decision_engine`, because the decision engine is no longer experimental.
# decision_engine = true
# Upgraded by Caudra 9.9.9 on 2026-10-20: retired `experimental.serve`, because the web server is no longer experimental.
# serve = true
";
    const LEGACY_PROJECT: &str = "\
[agent]
disabled_tools = [\"code_refs\", \"mcp\", \"code\"]
";
    const LEGACY_PROJECT_UPGRADED: &str = "\
# Added by Caudra 9.9.9 on 2026-10-20: the format version of this file, which Caudra now requires.
version = 14

[agent]
# Upgraded by Caudra 9.9.9 on 2026-10-20: renamed `code_refs` to `source_code_refs` in `agent.disabled_tools`, because the code-graph tools are now `source_code_context` and `source_code_refs`.
# Upgraded by Caudra 9.9.9 on 2026-10-20: removed `mcp` and removed `code` in `agent.disabled_tools`, because `code`, which replaced `python_execution` and `mcp`, cannot be disabled; turn off a module's tool group instead.
disabled_tools = [\"source_code_refs\"]
";
    const SHELL_DURATION_V2: &str = "version = 2\n\n[decisions.features]\nshell_duration = \"enforce\"\n\n[decisions.thresholds]\nshell_duration = 0.8\nshell_endless = 0.9\n";
    const AUTOPILOT_V3: &str =
        "version = 3\n\n[experimental]\nautopilot = true\nlua_plugins = true\n";
    const AUTOPILOT_V3_UPGRADED: &str = "\
# Upgraded by Caudra 9.9.9 on 2026-10-20: version 3 → 14.
version = 14

[experimental]
# Upgraded by Caudra 9.9.9 on 2026-10-20: retired `experimental.autopilot`, because autopilot is no longer experimental.
# autopilot = true
lua_plugins = true
";
    const EXECUTION_V4: &str = "version = 4\n\n[agent]\ntask_execution = \"sync\"\nshell_execution = \"async\"\nshell_async_threshold_secs = 300\ntodo_reminder = false\n";
    const EXECUTION_V4_UPGRADED: &str = "\
# Upgraded by Caudra 9.9.9 on 2026-10-20: version 4 → 14.
version = 14

[agent]
# Upgraded by Caudra 9.9.9 on 2026-10-20: retired `agent.task_execution`, because the model now chooses per task whether it runs in the background.
# task_execution = \"sync\"
# Upgraded by Caudra 9.9.9 on 2026-10-20: retired `agent.shell_execution`, because a shell call now waits up to `agent.shell_foreground_limit_secs` and then moves to the background, or starts there with `background: true`.
# shell_execution = \"async\"
# Upgraded by Caudra 9.9.9 on 2026-10-20: retired `agent.shell_async_threshold_secs`, because timeoutSec is now only the deadline; a shell call moves to the background after `agent.shell_foreground_limit_secs`, or starts there with `background: true`.
# shell_async_threshold_secs = 300
todo_reminder = false
";
    const MESSAGING_V6: &str =
        "version = 6\n\n[experimental]\ncross_session_messaging = true\nlua_plugins = true\n";
    const MESSAGING_V6_UPGRADED: &str = "\
# Upgraded by Caudra 9.9.9 on 2026-10-20: version 6 → 14.
version = 14

[experimental]
# Upgraded by Caudra 9.9.9 on 2026-10-20: renamed `experimental.cross_session_messaging` to `agent_messaging`, because messaging now also reaches persistent agents, other machines, and webhooks.
# Upgraded by Caudra 9.9.9 on 2026-10-20: retired `experimental.agent_messaging`, because this feature is no longer experimental.
# agent_messaging = true
lua_plugins = true
";
    const WORKFLOWS_V7: &str = "version = 7\n\n[ui]\nalways_collapsed = [\"file_read\", \"workflow_read\", \"workflow\"]\n\n[agent]\ndisabled_tools = [\"workflow\", \"webfetch\"]\n\n[plugins.skill]\nworkflow_dev = false\ndocs = false\n\n[experimental]\nworkflows = true\nlua_plugins = true\n";
    const WORKFLOWS_V7_UPGRADED: &str = "\
# Upgraded by Caudra 9.9.9 on 2026-10-20: version 7 → 14.
version = 14

[ui]
# Upgraded by Caudra 9.9.9 on 2026-10-20: removed `workflow` and removed `workflow_read` in `ui.always_collapsed`, because workflows are no longer part of Caudra.
always_collapsed = [\"file_read\"]

[agent]
# Upgraded by Caudra 9.9.9 on 2026-10-20: removed `workflow` in `agent.disabled_tools`, because workflows are no longer part of Caudra.
disabled_tools = [\"webfetch\"]

[plugins.skill]
# Upgraded by Caudra 9.9.9 on 2026-10-20: retired `plugins.skill.workflow_dev`, because workflows are no longer part of Caudra.
# workflow_dev = false
docs = false

[experimental]
# Upgraded by Caudra 9.9.9 on 2026-10-20: retired `experimental.workflows`, because workflows are no longer part of Caudra.
# workflows = true
lua_plugins = true
";
    const LINK_LIMIT_KEYS: usize = 4;
    const LINK_MAIL_HUB: &str = "home";
    const LINK_V8: &str = "\
version = 8

[link]
auto_local = false
roots = [\"/srv/projects\"]
allow_new_sessions = false
max_permission_mode = \"ask\" # no unattended shells
services = [\"workbench\", \"terminal\"]
mail_hub = \"home\"
";
    const LINK_V8_UPGRADED: &str = "\
# Upgraded by Caudra 9.9.9 on 2026-10-20: version 8 → 14.
version = 14

[link]
auto_local = false
# Upgraded by Caudra 9.9.9 on 2026-10-20: retired `link.roots`, because it moved to this machine's link limits, which `caudra link limits` shows and the hub that manages the machine sets.
# roots = [\"/srv/projects\"]
# Upgraded by Caudra 9.9.9 on 2026-10-20: retired `link.allow_new_sessions`, because it moved to this machine's link limits, which `caudra link limits` shows and the hub that manages the machine sets.
# allow_new_sessions = false
# Upgraded by Caudra 9.9.9 on 2026-10-20: retired `link.max_permission_mode`, because it moved to this machine's link limits, which `caudra link limits` shows and the hub that manages the machine sets.
# max_permission_mode = \"ask\" # no unattended shells
# Upgraded by Caudra 9.9.9 on 2026-10-20: retired `link.services`, because it moved to this machine's link limits, which `caudra link limits` shows and the hub that manages the machine sets.
# services = [\"workbench\", \"terminal\"]
mail_hub = \"home\"
";
    const REMOVED_FLAGS_V9: &str = "version = 9\n\n[experimental]\nsandboxes = true\nremote_workcell = true\nlua_plugins = true\n";
    const REMOVED_FLAGS_V9_UPGRADED: &str = "\
# Upgraded by Caudra 9.9.9 on 2026-10-20: version 9 → 14.
version = 14

[experimental]
# Upgraded by Caudra 9.9.9 on 2026-10-20: retired `experimental.sandboxes`, because managed sandboxes are no longer part of Caudra.
# sandboxes = true
# Upgraded by Caudra 9.9.9 on 2026-10-20: retired `experimental.remote_workcell`, because direct remote Workcell connections are no longer part of Caudra.
# remote_workcell = true
lua_plugins = true
";
    const AUTOMATIONS_V11: &str = "version = 11\n\n[ui]\nalways_collapsed = [\"automation\"]\n\n[agent]\ndisabled_tools = [\"automation\"]\n\n[plugins.skill]\nautomation_dev = false\n\n[automations]\nturns_per_hour = 4\nallow_private_network = true\n\n[experimental]\nautomations = true\nlua_plugins = true\n";
    const AUTOMATIONS_V11_UPGRADED: &str = "\
# Upgraded by Caudra 9.9.9 on 2026-10-20: version 11 → 14.
version = 14

[ui]
# Upgraded by Caudra 9.9.9 on 2026-10-20: changed `ui.always_collapsed` from [\"automation\"] to [\"hooks.list\", \"hooks.history\"], because automations are now hooks, which a session registers for itself.
always_collapsed = [\"hooks.list\", \"hooks.history\"]

[agent]
# Upgraded by Caudra 9.9.9 on 2026-10-20: removed `automation` in `agent.disabled_tools`, because automations are now hooks, which a session registers for itself.
disabled_tools = []

[plugins.skill]
# Upgraded by Caudra 9.9.9 on 2026-10-20: renamed `plugins.skill.automation_dev` to `hooks`, because automations are now hooks, which a session registers for itself.
hooks = false

# Upgraded by Caudra 9.9.9 on 2026-10-20: renamed `automations` to `hooks`, because automations are now hooks, which a session registers for itself.
[hooks]
turns_per_hour = 4
# Upgraded by Caudra 9.9.9 on 2026-10-20: retired `hooks.allow_private_network`, because hooks have no `http()`.
# allow_private_network = true

[experimental]
# Upgraded by Caudra 9.9.9 on 2026-10-20: retired `experimental.automations`, because automations are now hooks, which a session registers for itself.
# automations = true
lua_plugins = true
";
    const SERVE_V12: &str = "version = 12\n\n[experimental]\nserve = true\nlua_plugins = true\n";
    const SERVE_V12_UPGRADED: &str = "\
# Upgraded by Caudra 9.9.9 on 2026-10-20: version 12 → 14.
version = 14

[experimental]
# Upgraded by Caudra 9.9.9 on 2026-10-20: retired `experimental.serve`, because the web server is no longer experimental.
# serve = true
lua_plugins = true
";
    const KEPT_TURNS_PER_HOUR: u32 = 4;
    const PROMOTED_V13: &str = "\
version = 13

[experimental]
connect = true
push = false
agent_messaging = true
graphs = false
apps = true
hooks = true
lua_plugins = true
";
    const PROMOTED_V13_UPGRADED: &str = "\
# Upgraded by Caudra 9.9.9 on 2026-10-20: version 13 → 14.
version = 14

[experimental]
# Upgraded by Caudra 9.9.9 on 2026-10-20: retired `experimental.connect`, because this feature is no longer experimental.
# connect = true
# Upgraded by Caudra 9.9.9 on 2026-10-20: retired `experimental.push`, because this feature is no longer experimental.
# push = false
# Upgraded by Caudra 9.9.9 on 2026-10-20: retired `experimental.agent_messaging`, because this feature is no longer experimental.
# agent_messaging = true
# Upgraded by Caudra 9.9.9 on 2026-10-20: retired `experimental.graphs`, because this feature is no longer experimental.
# graphs = false
# Upgraded by Caudra 9.9.9 on 2026-10-20: retired `experimental.apps`, because this feature is no longer experimental.
# apps = true
# Upgraded by Caudra 9.9.9 on 2026-10-20: retired `experimental.hooks`, because this feature is no longer experimental.
# hooks = true
lua_plugins = true
";
    const EVERY_FLAG: &str = "[experimental]\nlua_plugins = true\n";

    fn write(contents: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CONFIG_FILE);
        fs::write(&path, contents).unwrap();
        (dir, path)
    }

    #[test]
    fn missing_file_is_all_defaults_and_creates_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("absent").join(CONFIG_FILE);
        let loaded = load_global_config(&path).unwrap();
        assert_eq!(loaded.features, FeatureFlags::NONE);
        assert!(!path.parent().unwrap().exists());
        assert_eq!(
            load_project_config(&project_config_path(dir.path()))
                .unwrap()
                .always_fast,
            None
        );
    }

    #[test_case("", FeatureFlags::NONE; "empty_file")]
    #[test_case("version = 14\n[experimental]\n", FeatureFlags::NONE; "empty_table")]
    #[test_case("[experimental]\nlua_plugins = false\n", FeatureFlags::NONE; "explicit_false")]
    #[test_case("[experimental]\nlua_plugins = true\n", FeatureFlags::NONE.with(Feature::LuaPlugins); "one_flag")]
    #[test_case("version = 11\n[experimental]\nautomations = true\n", FeatureFlags::NONE; "retired_automations")]
    fn global_flags_resolve(contents: &str, expected: FeatureFlags) {
        let (_dir, path) = write(contents);
        assert_eq!(load_global_config(&path).unwrap().features, expected);
    }

    #[test]
    fn every_flag_parses() {
        let (_dir, path) = write(EVERY_FLAG);
        assert_eq!(
            load_global_config(&path).unwrap().features,
            FeatureFlags::all()
        );
    }

    #[test]
    fn settings_share_the_file_with_flags() {
        let (_dir, path) = write(
            "version = 14\nalways_fast = true\n[experimental]\nlua_plugins = true\n[ui]\nscrollbar = false\n",
        );
        let loaded = load_global_config(&path).unwrap();
        assert!(loaded.features.enabled(Feature::LuaPlugins));
        assert_eq!(loaded.settings.always_fast, Some(true));
        assert_eq!(loaded.settings.ui.scrollbar, Some(false));
    }

    #[test]
    fn inbound_accept_needs_no_flag() {
        let (_dir, path) = write("[agent.messaging]\ninbound = 'accept'\n");
        let loaded = load_global_config(&path).unwrap();
        assert_eq!(loaded.features, FeatureFlags::NONE);
        assert_eq!(
            loaded
                .settings
                .into_config(false)
                .unwrap()
                .agent
                .messaging
                .inbound,
            InboundPolicy::Accept,
        );
    }

    #[test_case("[experimental]\ngraph = true\n", "unknown field `graph`"; "unknown_flag")]
    #[test_case("version = 14\n[experimental]\nlua_plugins = 1\n", "line 3"; "non_bool_flag")]
    #[test_case("version = 14\nexperimental = true\n", "line 2"; "flag_table_not_a_table")]
    #[test_case("version = 14\n[ui]\nsho_thinking = true\n", "line 3"; "unknown_setting_keeps_its_line")]
    fn invalid_global_files_are_refused(contents: &str, expected: &str) {
        let (_dir, path) = write(contents);
        let error = load_global_config(&path).unwrap_err();
        assert!(matches!(error, ConfigFileError::Invalid { .. }), "{error}");
        assert!(error.to_string().contains(expected), "{error}");
    }

    #[test_case("version = 15\n", "newer"; "newer_version")]
    #[test_case("version = 0\n", "version"; "invalid_version")]
    #[test_case("[ui\n", "line 1"; "syntax_error")]
    fn unreadable_formats_are_refused_with_the_path(contents: &str, expected: &str) {
        let (_dir, path) = write(contents);
        let error = load_global_config(&path).unwrap_err();
        assert!(
            matches!(error, ConfigFileError::Read(ReadError::Invalid { .. })),
            "{error}"
        );
        let message = error.to_string();
        assert!(message.contains(&path.display().to_string()), "{message}");
        assert!(message.contains(expected), "{message}");
    }

    #[test_case("[experimental]\n"; "empty_table")]
    #[test_case(EVERY_FLAG; "enabled_flags")]
    fn project_files_cannot_hold_experiments(contents: &str) {
        let dir = tempfile::tempdir().unwrap();
        let path = project_config_path(dir.path());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, contents).unwrap();
        assert!(matches!(
            load_project_config(&path),
            Err(ConfigFileError::ProjectExperimental { .. })
        ));
    }

    #[test]
    fn project_settings_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = project_config_path(dir.path());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "version = 14\n[agent]\ntodo_reminder = false\n").unwrap();
        assert_eq!(
            load_project_config(&path).unwrap().agent.todo_reminder,
            Some(false)
        );
    }

    #[test]
    fn global_settings_read_the_environment() {
        let (dir, path) = write(&format!(
            "[telemetry]\nendpoint = \"https://{{env:{ENDPOINT_HOST}}}/v1\"\n"
        ));
        fs::write(
            dir.path().join(ENV_FILE),
            format!("{ENDPOINT_HOST}=otel.test\n"),
        )
        .unwrap();
        let settings = load_global_config(&path).unwrap().settings;
        assert_eq!(
            settings.telemetry.unwrap().endpoint.as_deref(),
            Some("https://otel.test/v1")
        );
    }

    #[test_case(GLOBAL_SCOPE, ENV_OPEN; "global_unset")]
    #[test_case(PROJECT_SCOPE, ENV_OPEN; "project_refused")]
    #[test_case(GLOBAL_SCOPE, FILE_OPEN; "global_missing_file")]
    #[test_case(PROJECT_SCOPE, FILE_OPEN; "project_file_refused")]
    fn reference_errors_name_the_file_and_line(scope: &str, open: &str) {
        let dir = tempfile::tempdir().unwrap();
        let path = project_config_path(dir.path());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            format!("version = 14\n[ui]\ntheme = \"{open}{MISSING_THEME}}}\"\n"),
        )
        .unwrap();
        let error = if scope == GLOBAL_SCOPE {
            load_global_config(&path).unwrap_err()
        } else {
            load_project_config(&path).unwrap_err()
        };
        assert!(
            matches!(error, ConfigFileError::Reference { .. }),
            "{error}"
        );
        let message = error.to_string();
        assert!(message.contains(&path.display().to_string()), "{message}");
        assert!(message.contains("line 3"), "{message}");
        assert!(message.contains(MISSING_THEME), "{message}");
    }

    /// Every load and reload reads the file upgraded in memory; only the
    /// startup upgrade writes it.
    #[test_case(GLOBAL_SCOPE; "global")]
    #[test_case(PROJECT_SCOPE; "project")]
    fn a_load_never_writes_the_upgrade_back(scope: &str) {
        const UNSTAMPED: &str = "[agent]\ntodo_reminder = false\n";
        let dir = tempfile::tempdir().unwrap();
        let path = project_config_path(dir.path());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, UNSTAMPED).unwrap();

        let settings = if scope == GLOBAL_SCOPE {
            load_global_config(&path).unwrap().settings
        } else {
            load_project_config(&path).unwrap()
        };

        assert_eq!(settings.agent.todo_reminder, Some(false));
        assert_eq!(fs::read_to_string(&path).unwrap(), UNSTAMPED);
    }

    #[test]
    fn unreadable_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CONFIG_FILE);
        fs::create_dir(&path).unwrap();
        assert!(matches!(
            load_global_config(&path),
            Err(ConfigFileError::Read(ReadError::Io { .. }))
        ));
    }

    #[test]
    fn a_legacy_global_file_upgrades_to_text_that_loads() {
        let (_dir, path) = write(LEGACY_GLOBAL);

        let migrated = migrate(LEGACY_GLOBAL, &CONFIG_FORMAT, &test_stamp()).unwrap();
        let text = migrated.text.unwrap();
        let loaded = load_global_config(&path).unwrap();
        let config = loaded.settings.into_config(false).unwrap();

        assert_eq!(text, LEGACY_GLOBAL_UPGRADED);
        assert_eq!(validate_global(&path, &text), Ok(()));
        assert_eq!(migrated.changes.len(), 10);
        assert_eq!(config.ui.tool_output_lines.get("code"), 40);
        assert_eq!(
            config.agent.disabled_tools,
            ["source_code_context", "webfetch"]
        );
        assert_eq!(
            config.decisions.features.source_code_context,
            FeatureMode::Shadow
        );
        assert_eq!(loaded.features, FeatureFlags::NONE);
    }

    #[test]
    fn a_legacy_project_file_upgrades_to_text_that_loads() {
        let dir = tempfile::tempdir().unwrap();
        let path = project_config_path(dir.path());

        let text = migrate(LEGACY_PROJECT, &CONFIG_FORMAT, &test_stamp())
            .unwrap()
            .text
            .unwrap();

        assert_eq!(text, LEGACY_PROJECT_UPGRADED);
        assert_eq!(validate_project(&path, &text), Ok(()));
    }

    #[test]
    fn shell_duration_keys_retire_into_text_that_loads() {
        let (_dir, path) = write(SHELL_DURATION_V2);

        let migrated = migrate(SHELL_DURATION_V2, &CONFIG_FORMAT, &test_stamp()).unwrap();
        let text = migrated.text.unwrap();

        assert_eq!(migrated.changes.len(), 3);
        assert_eq!(validate_global(&path, &text), Ok(()));
        assert!(
            load_global_config(&path)
                .unwrap()
                .settings
                .into_config(false)
                .unwrap()
                .agent
                .shell_eta
        );
    }

    #[test]
    fn the_autopilot_switch_retires_and_other_flags_stay() {
        let (_dir, path) = write(AUTOPILOT_V3);

        let migrated = migrate(AUTOPILOT_V3, &CONFIG_FORMAT, &test_stamp()).unwrap();
        let text = migrated.text.unwrap();

        assert_eq!(text, AUTOPILOT_V3_UPGRADED);
        assert_eq!(validate_global(&path, &text), Ok(()));
        assert_eq!(
            load_global_config(&path).unwrap().features,
            FeatureFlags::NONE.with(Feature::LuaPlugins)
        );
    }

    #[test]
    fn execution_modes_retire_into_text_that_loads() {
        let (_dir, path) = write(EXECUTION_V4);

        let migrated = migrate(EXECUTION_V4, &CONFIG_FORMAT, &test_stamp()).unwrap();
        let text = migrated.text.unwrap();

        assert_eq!(text, EXECUTION_V4_UPGRADED);
        assert_eq!(validate_global(&path, &text), Ok(()));
        assert_eq!(
            load_global_config(&path)
                .unwrap()
                .settings
                .agent
                .todo_reminder,
            Some(false)
        );
    }

    #[test]
    fn the_old_messaging_switch_is_renamed_then_retired() {
        let (_dir, path) = write(MESSAGING_V6);

        let migrated = migrate(MESSAGING_V6, &CONFIG_FORMAT, &test_stamp()).unwrap();
        let text = migrated.text.unwrap();

        assert_eq!(text, MESSAGING_V6_UPGRADED);
        assert_eq!(validate_global(&path, &text), Ok(()));
        assert_eq!(
            load_global_config(&path).unwrap().features,
            FeatureFlags::NONE.with(Feature::LuaPlugins)
        );
    }

    #[test]
    fn workflow_keys_and_entries_retire_into_text_that_loads() {
        let (_dir, path) = write(WORKFLOWS_V7);

        let migrated = migrate(WORKFLOWS_V7, &CONFIG_FORMAT, &test_stamp()).unwrap();
        let text = migrated.text.unwrap();
        let loaded = load_global_config(&path).unwrap();
        let config = loaded.settings.into_config(false).unwrap();

        assert_eq!(text, WORKFLOWS_V7_UPGRADED);
        assert_eq!(validate_global(&path, &text), Ok(()));
        assert_eq!(
            loaded.features,
            FeatureFlags::NONE.with(Feature::LuaPlugins)
        );
        assert_eq!(config.ui.always_collapsed, ["file_read"]);
        assert_eq!(config.agent.disabled_tools, ["webfetch"]);
        assert!(!config.agent.builtin_skills.docs);
    }

    #[test]
    fn the_link_limits_leave_link_with_its_connection_keys_in_place() {
        let (_dir, path) = write(LINK_V8);

        let migrated = migrate(LINK_V8, &CONFIG_FORMAT, &test_stamp()).unwrap();
        let text = migrated.text.unwrap();
        let config = load_global_config(&path)
            .unwrap()
            .settings
            .into_config(false)
            .unwrap();

        assert_eq!(text, LINK_V8_UPGRADED);
        assert_eq!(migrated.changes.len(), LINK_LIMIT_KEYS);
        assert_eq!(validate_global(&path, &text), Ok(()));
        assert!(!config.link.auto_local);
        assert_eq!(config.link.mail_hub.as_deref(), Some(LINK_MAIL_HUB));
    }

    #[test]
    fn the_removed_switches_retire_and_other_flags_stay() {
        let (_dir, path) = write(REMOVED_FLAGS_V9);

        let migrated = migrate(REMOVED_FLAGS_V9, &CONFIG_FORMAT, &test_stamp()).unwrap();
        let text = migrated.text.unwrap();

        assert_eq!(text, REMOVED_FLAGS_V9_UPGRADED);
        assert_eq!(validate_global(&path, &text), Ok(()));
        assert_eq!(
            load_global_config(&path).unwrap().features,
            FeatureFlags::NONE.with(Feature::LuaPlugins)
        );
    }

    #[test]
    fn automations_retire_and_their_turn_limits_move_to_hooks() {
        let (_dir, path) = write(AUTOMATIONS_V11);

        let migrated = migrate(AUTOMATIONS_V11, &CONFIG_FORMAT, &test_stamp()).unwrap();
        let text = migrated.text.unwrap();
        let loaded = load_global_config(&path).unwrap();
        let config = loaded.settings.into_config(false).unwrap();

        assert_eq!(text, AUTOMATIONS_V11_UPGRADED);
        assert_eq!(validate_global(&path, &text), Ok(()));
        assert_eq!(
            loaded.features,
            FeatureFlags::NONE.with(Feature::LuaPlugins)
        );
        assert_eq!(config.ui.always_collapsed, HOOK_READ_ENTRIES);
        assert_eq!(config.hooks.turns_per_hour, KEPT_TURNS_PER_HOUR);
    }

    #[test_case(SERVE_V12, SERVE_V12_UPGRADED; "serve")]
    #[test_case(PROMOTED_V13, PROMOTED_V13_UPGRADED; "messaging_hooks_connect_push_graphs_apps")]
    fn the_promoted_switches_retire(original: &str, expected: &str) {
        let (_dir, path) = write(original);

        let migrated = migrate(original, &CONFIG_FORMAT, &test_stamp()).unwrap();
        let text = migrated.text.unwrap();

        assert_eq!(text, expected);
        assert_eq!(validate_global(&path, &text), Ok(()));
        assert_eq!(
            load_global_config(&path).unwrap().features,
            FeatureFlags::NONE.with(Feature::LuaPlugins)
        );
    }

    #[test]
    fn the_retired_image_model_is_commented_out() {
        let original = "version = 5\n\n[agent]\nimage_model = \"flare\"\n";
        let (_dir, path) = write(original);

        let migrated = migrate(original, &CONFIG_FORMAT, &test_stamp()).unwrap();
        let text = migrated.text.unwrap();

        assert!(text.contains("# image_model = \"flare\""), "{text}");
        assert_eq!(validate_global(&path, &text), Ok(()));
        assert_eq!(load_global_config(&path).unwrap().settings.images, None);
    }

    #[test]
    fn the_old_and_new_code_budget_together_are_a_conflict() {
        const BOTH: &str = "[ui.tool_output_lines]\npython_execution = 1\ncode = 2\n";

        assert_eq!(
            migrate(BOTH, &CONFIG_FORMAT, &test_stamp()),
            Err(MigrationError::Conflict {
                file: CONFIG_FILE,
                old: "ui.tool_output_lines.python_execution".to_owned(),
                new: "ui.tool_output_lines.code".to_owned(),
            })
        );
    }
}
