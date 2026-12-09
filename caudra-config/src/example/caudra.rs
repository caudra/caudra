use crate::apps::{APPS_TABLE, AppsConfig};
use crate::browser::{BROWSER_TABLE, BrowserConfig};
use crate::code_intel::{CODE_INTEL_TABLE, CodeIntelConfig};
use crate::config_file::{CONFIG_FILE, CONFIG_VERSION};
use crate::connect::{CONNECT_TABLE, ConnectConfig};
use crate::decisions::{DecisionFeatures, DecisionThresholds, DecisionsConfig, FeatureMode};
use crate::experimental::{Feature, FeatureFlags};
use crate::files::{self, CONFIG_FILES};
use crate::images::{IMAGES_TABLE, ImagesConfig};
use crate::link::LINK_TABLE;
use crate::memory::{COLLECTIONS_TABLE, MEMORY_TABLE, MemoryConfig};
use crate::models::ModelsConfig;
use crate::projects::{PROJECTS_TABLE, ProjectsConfig};
use crate::push::{PUSH_TABLE, PushConfig};
use crate::shell_env::ShellEnvConfig;
use crate::steering::{SteeringConfig, SteeringRule, SteeringRulesConfig};
use crate::websearch::{WEBSEARCH_KEY, WebsearchBackendName, WebsearchConfig};
use crate::{
    AgentConfig, AutopilotConfig, ConfigValue, DEFAULT_BUILTINS, HooksConfig, LinkConfig,
    MIN_TOOL_OUTPUT_LINES, MessagingConfig, NATIVE_PLUGIN_OPTIONS, ProviderConfig, RetentionConfig,
    ServeConfig, SnapshotsConfig, StorageConfig, TOP_LEVEL_FIELDS, TelemetryConfig,
    ToolOutputLines, UiConfig, WebConfig, WorktreesConfig,
};

use super::{Document, Entry, Header, Table, code_list, global_location, preamble};

const BOOL: &str = "bool";
const STRING: &str = "string";
const LINE_COUNT: &str = "usize";
const USAGE: &str = "To change a setting, copy its line into your caudra.toml under the same \
     [table] header, remove the \"#\", and set your value. A value in angle brackets, such as \
     <string>, marks a setting that has no default.";
const PROJECT_SCOPE: &str = "A project .caudra/caudra.toml takes the same settings, except \
     [experimental], [hooks], [agent.shell_env], [images], [web], [websearch], [browser], \
     [link], [memory], [projects], and the ones marked global-only.";
const SHELL_ENV_ABOUT: &str = "Variables local shell commands receive beyond the fixed \
     allowlist. Only the global caudra.toml may hold this table.";
const EXPERIMENTAL_ABOUT: &str = "Experimental features stay off until you turn them on, and each \
     switch is independent. Only the global caudra.toml may hold this table. Caudra reads it once \
     at startup, so a change needs a restart.";
const TOOL_OUTPUT_LINES_ABOUT: &str = "Rows of output an open tool card shows before it holds the \
     rest back. `other` covers every tool that no other key names.";
const STEERING_ABOUT: &str = "Automatic steering repairs unusable model output and can add \
     bounded guidance about repeated behavior. Each rule has its own table below.";
const RETENTION_ABOUT: &str = "`trim` and `forget` take keep policies in `restic forget` terms, \
     such as `{ keep_last = 50, keep_within = \"90d\" }`. A session is kept when any rule matches.";
const SNAPSHOTS_ABOUT: &str = "Each tool call that changes files leaves a change record, which \
     file revert undoes. A record over a limit is refused and its call runs unrecorded.";
const TELEMETRY_ABOUT: &str = "Each setting that names an environment variable gives way to it.";
const DECISIONS_ABOUT: &str = "Shared settings for the typed decision engine, which runs only \
     while a decision endpoint is active. Endpoints are `[decisions.<name>]` tables in the global \
     providers.toml. Timeouts and thresholds are global-only.";
const IMAGES_ABOUT: &str = "The model behind `image_generate`. Image endpoints of your own are \
     `[images.<name>]` tables in the global providers.toml. Only the global caudra.toml may hold \
     this table, because the model decides what image calls cost.";
const DECISION_FEATURES_ABOUT: &str = "`off` turns a feature off, `shadow` collects predictions \
     without applying them, `advise` adds caution or suggestions, and `enforce` applies the \
     feature's own behavior. Each feature lists the modes it takes.";
const THRESHOLDS_ABOUT: &str = "Probabilities between 0 and 1. Flags trigger at or above their \
     threshold, goal prescreening skips at or below its own, and enforcing rerank features \
     prune or demote candidates below the relevance floor.";
const HOOKS_ABOUT: &str = "Limits for hooks, which need `hooks = true` under \
     [experimental]. Only the global caudra.toml may hold this table.";
const APPS_ABOUT: &str = "Limits on one call of an app's tool, which need `apps = true` under \
     [experimental]. Only the global caudra.toml may hold this table.";
const WEBSEARCH_ABOUT: &str = "Backends of the websearch tool. Only the global caudra.toml may \
     hold this table and its backend tables, because they hold credentials and decide where \
     search queries go. A key left unset reads the variable in its Env column, from Caudra's \
     environment or the global .env. Prefer {env:NAME} references over credentials written \
     out. Changes apply at once.";
const AUTOPILOT_ABOUT: &str =
    "Limits for autopilot. Only the global caudra.toml may hold this table.";
const WEB_ABOUT: &str = "How `webfetch` and `websearch` reach the web: the \
     private targets `webfetch` may reach besides the public internet, and the User-Agent \
     both send. A redirect may lead \
     to a listed target only from another one. Only the global caudra.toml may hold this table, \
     and a change applies at once.";
const SERVE_ABOUT: &str = "More names and page origins `caudra serve` answers, besides \
     localhost and the addresses it listens on. The web server needs `serve = true` under \
     [experimental]. Only the global caudra.toml may hold this table, \
     and a change applies when the server starts.";
const LINK_ABOUT: &str = "Which hubs a process links to from here: `caudra node` on a \
     machine of its own, or the TUI. What those hubs may do here is the machine's link limits, \
     which `caudra link limits` shows. Only the global caudra.toml may hold this table, and a \
     change applies when the process starts.";
const CONNECT_ABOUT: &str = "Whether `caudra serve` keeps a tunnel to a relay open, so browsers \
     and linked nodes reach it from anywhere. It needs `connect = true` under [experimental]. Only \
     the global caudra.toml may hold this table, and `caudra connect` writes `enabled` there.";
const PUSH_ABOUT: &str = "Where `caudra serve` may send push notifications to the mobile apps. \
     It needs `push = true` under [experimental]. Only the global caudra.toml may hold this \
     table, and a change applies when the server starts.";
const MEMORY_ABOUT: &str = "Global memory: where its collections live, and whether the \
     decision engine may read them. Only the global caudra.toml may hold this table.";
const COLLECTIONS_ABOUT: &str = "One rule per element. A project sees every collection whose \
     rule matches its root, in file order, and writes to the first; a project no rule matches \
     sees `default`.";
const PROJECTS_ABOUT: &str = "How this machine ties its folders to projects that hold across \
     checkouts and machines. Only the global caudra.toml may hold this table.";
const CODE_INTEL_ABOUT: &str = "Syntax diagnostics and name-based navigation, built in and \
     always local. The web editor uses them unless `web` is off. Agents get them only when \
     `edit_feedback` or `tool` asks.";
const BROWSER_ABOUT: &str = "The browser `caudra serve` runs for each project. Only the global \
     caudra.toml may hold this table, because it names a program Caudra runs, and a change \
     applies when the server starts.";

/// Every `caudra.toml` setting with its default, type, bounds, and
/// environment variable.
pub fn document() -> Document {
    let file = &files::CAUDRA;
    Document {
        preamble: preamble(
            file,
            [
                format!("{USAGE} {} {PROJECT_SCOPE}", global_location(file)),
                siblings(),
            ],
        ),
        version: CONFIG_VERSION,
        tables: tables(),
    }
}

fn siblings() -> String {
    let others: Vec<String> = CONFIG_FILES
        .iter()
        .filter(|file| file.name != CONFIG_FILE)
        .map(|file| format!("{} ({})", file.name, file.holds))
        .collect();
    format!(
        "caudra.toml holds the settings only you write. Other files hold what Caudra writes \
         itself, or what needs rules of its own: {}. `caudra config files` shows where each one \
         lives, and `caudra config example FILE` prints the reference of a TOML file.",
        others.join(", ")
    )
}

fn tables() -> Vec<Table> {
    let mut tables = vec![
        Table::of(Header::Root, TOP_LEVEL_FIELDS),
        Table::new(Header::Fixed("experimental".into()), experiments()).about(EXPERIMENTAL_ABOUT),
        Table::of(Header::Fixed("ui".into()), UiConfig::FIELDS),
        Table::new(
            Header::Fixed("ui.tool_output_lines".into()),
            tool_output_lines(),
        )
        .about(TOOL_OUTPUT_LINES_ABOUT),
        Table::of(Header::Fixed("agent".into()), AgentConfig::FIELDS),
        Table::of(
            Header::Fixed("agent.messaging".into()),
            MessagingConfig::FIELDS,
        ),
        Table::of(
            Header::Fixed("agent.shell_env".into()),
            ShellEnvConfig::FIELDS,
        )
        .about(SHELL_ENV_ABOUT),
        Table::of(
            Header::Fixed("agent.steering".into()),
            SteeringConfig::FIELDS,
        )
        .about(STEERING_ABOUT),
    ];
    tables.extend(SteeringRulesConfig::RULES.iter().map(|rule| {
        Table::of(
            Header::Fixed(format!("agent.steering.rules.{}", rule.name)),
            SteeringRule::COMMON_FIELDS.iter().chain(rule.fields),
        )
        .about(rule.description)
    }));
    tables.extend([
        Table::of(Header::Fixed("provider".into()), ProviderConfig::FIELDS),
        Table::of(Header::Fixed("models".into()), ModelsConfig::FIELDS),
        Table::of(Header::Fixed("storage".into()), StorageConfig::FIELDS),
        Table::of(
            Header::Fixed("storage.retention".into()),
            RetentionConfig::FIELDS,
        )
        .about(RETENTION_ABOUT),
        Table::of(
            Header::Fixed("storage.snapshots".into()),
            SnapshotsConfig::FIELDS,
        )
        .about(SNAPSHOTS_ABOUT),
        Table::of(Header::Fixed("telemetry".into()), TelemetryConfig::FIELDS)
            .about(TELEMETRY_ABOUT),
        Table::of(Header::Fixed("worktrees".into()), WorktreesConfig::FIELDS),
        Table::of(
            Header::Fixed(CODE_INTEL_TABLE.into()),
            CodeIntelConfig::FIELDS,
        )
        .about(CODE_INTEL_ABOUT),
        Table::of(Header::Fixed(IMAGES_TABLE.into()), ImagesConfig::FIELDS).about(IMAGES_ABOUT),
        Table::of(Header::Fixed("decisions".into()), DecisionsConfig::FIELDS)
            .about(DECISIONS_ABOUT),
        Table::new(
            Header::Fixed("decisions.features".into()),
            decision_features(),
        )
        .about(DECISION_FEATURES_ABOUT),
        Table::of(
            Header::Fixed("decisions.thresholds".into()),
            DecisionThresholds::FIELDS,
        )
        .about(THRESHOLDS_ABOUT),
        Table::of(Header::Fixed("hooks".into()), HooksConfig::FIELDS).about(HOOKS_ABOUT),
        Table::of(Header::Fixed(APPS_TABLE.into()), AppsConfig::FIELDS).about(APPS_ABOUT),
        Table::of(Header::Fixed("autopilot".into()), AutopilotConfig::FIELDS)
            .about(AUTOPILOT_ABOUT),
        Table::of(Header::Fixed("web".into()), WebConfig::FIELDS).about(WEB_ABOUT),
        Table::of(Header::Fixed("serve".into()), ServeConfig::FIELDS).about(SERVE_ABOUT),
        Table::of(Header::Fixed(LINK_TABLE.into()), LinkConfig::FIELDS).about(LINK_ABOUT),
        Table::of(Header::Fixed(CONNECT_TABLE.into()), ConnectConfig::FIELDS).about(CONNECT_ABOUT),
        Table::of(Header::Fixed(PUSH_TABLE.into()), PushConfig::FIELDS).about(PUSH_ABOUT),
        Table::of(Header::Fixed(MEMORY_TABLE.into()), MemoryConfig::FIELDS).about(MEMORY_ABOUT),
        Table::of(
            Header::RecordArray(COLLECTIONS_TABLE.into()),
            MemoryConfig::COLLECTION_FIELDS,
        )
        .about(COLLECTIONS_ABOUT),
        Table::of(Header::Fixed(PROJECTS_TABLE.into()), ProjectsConfig::FIELDS)
            .about(PROJECTS_ABOUT),
        Table::of(Header::Fixed(BROWSER_TABLE.into()), BrowserConfig::FIELDS).about(BROWSER_ABOUT),
        Table::of(Header::Fixed(WEBSEARCH_KEY.into()), WebsearchConfig::FIELDS)
            .about(WEBSEARCH_ABOUT),
    ]);
    tables.extend(
        WebsearchBackendName::ALL
            .into_iter()
            .filter(|backend| !backend.fields().is_empty())
            .map(|backend| {
                Table::of(
                    Header::Fixed(format!("{WEBSEARCH_KEY}.{backend}")),
                    backend.fields(),
                )
                .about(format!("Settings of the {} backend.", backend.label()))
            }),
    );
    tables.push(Table::new(Header::Fixed("plugins".into()), Vec::new()).about(plugins_about()));
    tables.extend(
        NATIVE_PLUGIN_OPTIONS
            .iter()
            .map(|(plugin, fields)| Table::of(Header::Fixed(format!("plugins.{plugin}")), *fields)),
    );
    tables
}

fn experiments() -> Vec<Entry> {
    Feature::ALL
        .into_iter()
        .map(|feature| {
            Entry::new(
                feature.key(),
                BOOL,
                ConfigValue::Bool(FeatureFlags::default().enabled(feature)),
                format!("Turn on {}.", feature.subject()),
            )
        })
        .collect()
}

fn tool_output_lines() -> Vec<Entry> {
    ToolOutputLines::FIELD_DEFAULTS
        .iter()
        .map(|&(name, default)| {
            let tools = ToolOutputLines::FIELD_TOOLS
                .iter()
                .find(|(field, _)| *field == name)
                .map_or(&[][..], |(_, tools)| *tools);
            Entry {
                min: Some(MIN_TOOL_OUTPUT_LINES as u64),
                ..Entry::new(
                    name,
                    LINE_COUNT,
                    ConfigValue::U64(default as u64),
                    format!("Rows for {}.", code_list(tools)),
                )
            }
        })
        .collect()
}

fn decision_features() -> Vec<Entry> {
    DecisionFeatures::ALL
        .iter()
        .map(|feature| {
            let modes: Vec<&str> = feature.modes.iter().map(FeatureMode::as_str).collect();
            Entry::new(
                feature.name,
                STRING,
                ConfigValue::Str(feature.default.as_str()),
                format!("{} Modes: {}.", feature.description, modes.join(", ")),
            )
        })
        .collect()
}

fn plugins_about() -> String {
    format!(
        "Bundled tools are on by default. Turn one off with `enabled = false` in its own table, \
         such as [plugins.websearch]. Names: {}.",
        DEFAULT_BUILTINS.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::document;
    use crate::config_file::GlobalConfigFile;
    use crate::example::Render;
    use crate::experimental::FeatureFlags;
    use crate::interpolation::Lookup;
    use crate::{Config, RawConfig};
    use toml::Value;

    const MODEL: &str = "provider/model";

    fn defaults() -> Config {
        RawConfig::default().into_config(false).unwrap()
    }

    fn settings(config: &Config) -> String {
        format!(
            "{:?}",
            (
                (config.always_yolo, config.always_auto, config.always_fast),
                &config.always_thinking,
                &config.ui,
                &config.agent,
                &config.provider,
                &config.storage,
                &config.telemetry,
                &config.worktrees,
                &config.hooks,
                (&config.web, &config.websearch),
                &config.decisions,
                &config.plugins,
            )
        )
    }

    #[test]
    fn the_reference_is_a_global_config_that_changes_nothing() {
        let reference =
            GlobalConfigFile::parse(&document().render(Render::Reference), Lookup::Refused)
                .unwrap();
        assert_eq!(reference.features, FeatureFlags::default());
        let config = reference.settings.into_config(false).unwrap();
        assert_eq!(settings(&config), settings(&defaults()));
    }

    #[test]
    fn every_stated_default_is_the_built_in_one() {
        let live = document().render(Render::Live { defaults: true });
        let example = GlobalConfigFile::parse(&live, Lookup::Refused).unwrap();
        assert_eq!(example.features, FeatureFlags::default());
        let mut config = example.settings.into_config(false).unwrap();
        let defaults = defaults();
        assert_eq!(
            serde_json::to_value(config.agent.steering.resolve(MODEL)).unwrap(),
            serde_json::to_value(defaults.agent.steering.resolve(MODEL)).unwrap()
        );
        config.agent.steering = defaults.agent.steering.clone();
        config.agent.memory = defaults.agent.memory.clone();
        let stated = (
            &config.ui,
            &config.agent,
            &config.provider,
            &config.storage,
            &config.hooks,
            &config.web,
            &config.decisions,
        );
        let built_in = (
            &defaults.ui,
            &defaults.agent,
            &defaults.provider,
            &defaults.storage,
            &defaults.hooks,
            &defaults.web,
            &defaults.decisions,
        );
        assert_eq!(format!("{stated:?}"), format!("{built_in:?}"));
    }

    #[test]
    fn reference_holds_no_endpoint_and_activates_nothing() {
        let live = document().render(Render::Live { defaults: true });
        let example: Value = toml::from_str(&live).unwrap();
        let decisions = example["decisions"].as_table().unwrap();
        for moved in ["base_url", "protocol", "model", "api_key_env", "allow_http"] {
            assert!(!decisions.contains_key(moved), "{moved}");
        }
        let config = GlobalConfigFile::parse(&live, Lookup::Refused)
            .unwrap()
            .settings
            .into_config(false)
            .unwrap();
        assert!(config.decisions.endpoint.is_none());
        assert_eq!(config.decisions.features, Default::default());
    }

    #[test]
    fn update_reference_matches_defaults() {
        let live = document().render(Render::Live { defaults: true });
        let example: Value = toml::from_str(&live).unwrap();
        let config = defaults();
        assert_eq!(
            example["ui"]["update_check"].as_bool(),
            Some(config.ui.update_check)
        );
        assert_eq!(
            example["ui"]["update_channel"].as_str(),
            Some(config.ui.update_channel.to_string().as_str())
        );
        assert_eq!(
            example["ui"]["changelog_on_update"].as_bool(),
            Some(config.ui.changelog_on_update)
        );
    }

    #[test]
    fn messaging_reference_lists_opt_in_and_inbound_defaults() {
        let live = document().render(Render::Live { defaults: true });
        let example: Value = toml::from_str(&live).unwrap();
        assert_eq!(
            example["experimental"]["agent_messaging"].as_bool(),
            Some(false)
        );
        assert_eq!(
            example["agent"]["messaging"]["inbound"].as_str(),
            Some("auto")
        );
        assert!(
            example["agent"]["messaging"]
                .get("project_inbound")
                .is_none()
        );
        assert!(
            !document()
                .render(Render::Reference)
                .contains("project_inbound")
        );
    }
}
