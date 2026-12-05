//! The settings of the global `caudra.toml` that Caudra changes key by key, apart from any UI:
//! the sections a settings page shows and the tables each one edits, what every key takes and
//! when a change applies, the stored value of a key, the layer its value in force comes from,
//! and a typed edit checked before it is written. `/settings` renders it in the terminal, and a
//! node serves it as JSON.

mod field;
mod labels;
mod overrides;
mod precedence;
mod timing;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use toml_edit::Item;

use crate::atomic_file::Locking;
use crate::decisions::{DecisionFeatures, DecisionThresholds, DecisionsConfig};
use crate::global_file::GlobalFileError;
use crate::interpolation::is_whole_reference;
use crate::settings_file::{GlobalSettingsFile, KeyChange, ProjectSettings};
use crate::websearch::{WEBSEARCH_KEY, WebsearchBackendName, WebsearchConfig};
use crate::apps::APPS_TABLE;
use crate::{
    AgentConfig, AppsConfig, AutomationsConfig, AutopilotConfig, ConfigField, FieldScope, MessagingConfig,
    ProviderConfig, RetentionConfig, SKILL_OPTIONS, SnapshotsConfig, StorageConfig,
    TOP_LEVEL_FIELDS, UiConfig, WebConfig, WorktreesConfig,
};
pub(crate) use field::REDACTED;
pub use field::{
    FieldKind, LIST_ITEM_SEPARATOR, SettingValue, TABLE_SEPARATOR, ValueError, checked_list,
    current_bool, current_choice, current_list, editable_fields, key_path, list_value, next_choice,
    written_text,
};
use labels::field_label;
pub use overrides::{CommandLine, FromEnv, env_switch, env_whole_number};
pub use precedence::{EnvReader, InForce, Overrides, Source};
pub use timing::{Applies, ApplyTiming, NOW_KEYS, apply_timing, timing_of};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SectionId {
    Web,
    Websearch,
    General,
    Ui,
    Agent,
    Skills,
    Provider,
    Storage,
    Worktrees,
    Autopilot,
    Automations,
    Decisions,
}

/// One page of settings and the tables it edits. The first table is the page's own; a later
/// one goes under a heading.
#[derive(Debug)]
pub struct Section {
    pub id: SectionId,
    pub title: &'static str,
    pub tables: &'static [SettingsTable],
}

/// One table of `caudra.toml`, empty for the top level, and the section of the configuration
/// reference that documents it, as `/docs` takes it.
#[derive(Debug)]
pub struct SettingsTable {
    pub path: &'static [&'static str],
    pub fields: &'static [ConfigField],
    pub docs: &'static str,
    /// What a settings page calls the table, and one line on what it holds.
    pub title: &'static str,
    pub summary: &'static str,
}

const WEB: Section = Section {
    id: SectionId::Web,
    title: "Web",
    tables: &[SettingsTable {
        path: &["web"],
        fields: WebConfig::FIELDS,
        docs: "configuration#web",
        title: "Web access",
        summary: "How webfetch and websearch reach the web.",
    }],
};
/// Served to a node's settings page only: the terminal edits `[websearch]` on its Web tab with
/// controls of its own.
const WEBSEARCH: Section = Section {
    id: SectionId::Websearch,
    title: "Web search",
    tables: &[
        SettingsTable {
            path: &[WEBSEARCH_KEY],
            fields: WebsearchConfig::FIELDS,
            docs: "configuration#websearch",
            title: "Web search",
            summary: "Which search backends answer, and in what order.",
        },
        SettingsTable {
            path: &[WEBSEARCH_KEY, "searxng"],
            fields: WebsearchBackendName::Searxng.fields(),
            docs: "configuration#websearch-searxng",
            title: "SearXNG",
            summary: "A SearXNG instance, and how to sign in to it.",
        },
        SettingsTable {
            path: &[WEBSEARCH_KEY, "exa"],
            fields: WebsearchBackendName::Exa.fields(),
            docs: "configuration#websearch-exa",
            title: "Exa",
            summary: "Exa's search API.",
        },
        SettingsTable {
            path: &[WEBSEARCH_KEY, "brave"],
            fields: WebsearchBackendName::Brave.fields(),
            docs: "configuration#websearch-brave",
            title: "Brave Search",
            summary: "Brave's search API.",
        },
        SettingsTable {
            path: &[WEBSEARCH_KEY, "kagi"],
            fields: WebsearchBackendName::Kagi.fields(),
            docs: "configuration#websearch-kagi",
            title: "Kagi",
            summary: "Kagi's search API.",
        },
        SettingsTable {
            path: &[WEBSEARCH_KEY, "serpapi"],
            fields: WebsearchBackendName::Serpapi.fields(),
            docs: "configuration#websearch-serpapi",
            title: "SerpApi",
            summary: "Google or Bing results through SerpApi.",
        },
    ],
};
const GENERAL: Section = Section {
    id: SectionId::General,
    title: "General",
    tables: &[SettingsTable {
        path: &[],
        fields: TOP_LEVEL_FIELDS,
        docs: "configuration#top-level",
        title: "Session defaults",
        summary: "The modes every new session starts in.",
    }],
};
const UI: Section = Section {
    id: SectionId::Ui,
    title: "UI",
    tables: &[SettingsTable {
        path: &["ui"],
        fields: UiConfig::FIELDS,
        docs: "configuration#ui",
        title: "Terminal UI",
        summary: "How the terminal UI looks and behaves.",
    }],
};
const AGENT: Section = Section {
    id: SectionId::Agent,
    title: "Agent",
    tables: &[
        SettingsTable {
            path: &["agent"],
            fields: AgentConfig::FIELDS,
            docs: "configuration#agent",
            title: "Agent",
            summary: "Tool limits, reminders, and what the agent does in the background.",
        },
        SettingsTable {
            path: &["agent", "messaging"],
            fields: MessagingConfig::FIELDS,
            docs: "configuration#agent-messaging",
            title: "Messaging",
            summary: "Limits on messages between agent sessions, and the hub's message history.",
        },
    ],
};
const SKILLS: Section = Section {
    id: SectionId::Skills,
    title: "Skills",
    tables: &[SettingsTable {
        path: &["plugins", "skill"],
        fields: SKILL_OPTIONS,
        docs: "configuration#plugins-skill",
        title: "Built-in skills",
        summary: "The skills Caudra offers the model without an install.",
    }],
};
const PROVIDER: Section = Section {
    id: SectionId::Provider,
    title: "Provider",
    tables: &[SettingsTable {
        path: &["provider"],
        fields: ProviderConfig::FIELDS,
        docs: "configuration#provider",
        title: "Models",
        summary: "The default model, which models may run, and request timeouts.",
    }],
};
const STORAGE: Section = Section {
    id: SectionId::Storage,
    title: "Storage",
    tables: &[
        SettingsTable {
            path: &["storage"],
            fields: StorageConfig::FIELDS,
            docs: "configuration#storage",
            title: "Logs and sessions",
            summary: "Log files, session loading, and input history.",
        },
        SettingsTable {
            path: &["storage", "snapshots"],
            fields: SnapshotsConfig::FIELDS,
            docs: "configuration#storage-snapshots",
            title: "File change records",
            summary: "What a file revert can undo.",
        },
        SettingsTable {
            path: &["storage", "retention"],
            fields: RetentionConfig::FIELDS,
            docs: "configuration#storage-retention",
            title: "Retention",
            summary: "How often old sessions are swept.",
        },
    ],
};
const WORKTREES: Section = Section {
    id: SectionId::Worktrees,
    title: "Worktrees",
    tables: &[SettingsTable {
        path: &["worktrees"],
        fields: WorktreesConfig::FIELDS,
        docs: "configuration#worktrees",
        title: "Worktrees",
        summary: "What creates worktrees for /worktree, and where they go.",
    }],
};
const AUTOPILOT: Section = Section {
    id: SectionId::Autopilot,
    title: "Autopilot",
    tables: &[SettingsTable {
        path: &["autopilot"],
        fields: AutopilotConfig::FIELDS,
        docs: "configuration#autopilot",
        title: "Autopilot limits",
        summary: "Caps on one autopilot engagement.",
    }],
};
const AUTOMATIONS: Section = Section {
    id: SectionId::Automations,
    title: "Automations",
    tables: &[
        SettingsTable {
            path: &["automations"],
            fields: AutomationsConfig::FIELDS,
            docs: "configuration#automations",
            title: "Automations",
            summary: "What automations may start and reach.",
        },
        SettingsTable {
            path: &[APPS_TABLE],
            fields: AppsConfig::FIELDS,
            docs: "configuration#apps",
            title: "Apps",
            summary: "How long, how large and how far one call of an app's tool may go.",
        },
    ],
};
/// Served to a node's settings page only: the terminal tunes decisions on its `/decisions` page.
const DECISIONS: Section = Section {
    id: SectionId::Decisions,
    title: "Decisions",
    tables: &[
        SettingsTable {
            path: &["decisions"],
            fields: DecisionsConfig::FIELDS,
            docs: "configuration#decisions",
            title: "Decisions",
            summary: "How long a decision may take, and whether decisions are logged.",
        },
        SettingsTable {
            path: &["decisions", "features"],
            fields: DecisionFeatures::FIELDS,
            docs: "configuration#decisions-features",
            title: "Features",
            summary: "What each feature does with the decision model's answers.",
        },
        SettingsTable {
            path: &["decisions", "thresholds"],
            fields: DecisionThresholds::FIELDS,
            docs: "configuration#decisions-thresholds",
            title: "Thresholds",
            summary: "The probability at which each feature acts.",
        },
    ],
};

impl SectionId {
    /// The sections the terminal's `/settings` shows, in its order.
    pub const ALL: [Self; 10] = [
        Self::Web,
        Self::General,
        Self::Ui,
        Self::Agent,
        Self::Skills,
        Self::Provider,
        Self::Storage,
        Self::Worktrees,
        Self::Autopilot,
        Self::Automations,
    ];

    pub const fn section(self) -> &'static Section {
        match self {
            Self::Web => &WEB,
            Self::General => &GENERAL,
            Self::Ui => &UI,
            Self::Agent => &AGENT,
            Self::Skills => &SKILLS,
            Self::Provider => &PROVIDER,
            Self::Storage => &STORAGE,
            Self::Worktrees => &WORKTREES,
            Self::Autopilot => &AUTOPILOT,
            Self::Automations => &AUTOMATIONS,
            Self::Websearch => &WEBSEARCH,
            Self::Decisions => &DECISIONS,
        }
    }

    /// Every section a node serves, in the order a settings page lists them: [`Self::ALL`]
    /// with web search after Web and decisions after Provider.
    pub const SERVED: [Self; 12] = [
        Self::Web,
        Self::Websearch,
        Self::General,
        Self::Ui,
        Self::Agent,
        Self::Skills,
        Self::Provider,
        Self::Decisions,
        Self::Storage,
        Self::Worktrees,
        Self::Autopilot,
        Self::Automations,
    ];
}

/// Every table a section a node serves edits, in section order.
pub fn tables() -> impl Iterator<Item = &'static SettingsTable> {
    SectionId::SERVED
        .into_iter()
        .flat_map(|id| id.section().tables)
}

/// One key a settings page can change: its table and its metadata.
#[derive(Debug, Clone, Copy)]
pub struct SettingKey {
    pub table: &'static [&'static str],
    pub field: &'static ConfigField,
}

impl SettingKey {
    /// The key a dotted path such as `agent.messaging.inbound` names, among the keys a page
    /// can change.
    pub fn find(path: &str) -> Option<Self> {
        tables()
            .flat_map(|table| {
                editable_fields(table.fields).map(|field| Self {
                    table: table.path,
                    field,
                })
            })
            .find(|key| key.path() == path)
    }

    pub fn path(self) -> String {
        key_path(self.table, self.field)
    }

    pub fn kind(self) -> Option<FieldKind> {
        FieldKind::of(self.field)
    }

    pub fn timing(self) -> ApplyTiming {
        timing_of(self.table, self.field.name)
    }

    /// What the global file holds for the key, `None` while it is unset.
    pub fn stored(self, file: &GlobalSettingsFile) -> Option<Stored> {
        file.get(self.table, self.field.name)
            .map(|item| Stored::of(self.field, item))
    }

    /// What a project file sets the key to, `None` while it leaves it or only the global file
    /// may set it.
    pub fn in_project(self, project: &ProjectSettings) -> Option<Stored> {
        if self.field.scope == FieldScope::Global {
            return None;
        }
        let value = project.get(self.table, self.field.name)?;
        let item = value.to_string().parse().map_or(Item::None, Item::Value);
        Some(Stored::of(self.field, &item))
    }

    /// The default as a stored value, `None` for a secret key or one only prose states.
    pub fn default_value(self) -> Option<Stored> {
        SettingValue::default_of(self.field)
            .filter(|_| !self.field.secret)
            .map(|value| Stored::Value { value })
    }
}

/// A written value as it may leave the file: a credential only as the reference that reads it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Stored {
    Value {
        value: SettingValue,
    },
    /// A secret key's `{env:NAME}` or `{file:PATH}` reference, as written.
    Reference {
        reference: String,
    },
    /// A secret key's literal value, or a value of a shape its key does not take, which is
    /// never shown.
    Hidden,
    /// A table key's value, as TOML.
    Raw {
        toml: String,
    },
}

impl Stored {
    pub fn of(field: &ConfigField, item: &Item) -> Self {
        if field.secret {
            return match item.as_str() {
                Some(text) if is_whole_reference(text) => Self::Reference {
                    reference: text.to_owned(),
                },
                _ => Self::Hidden,
            };
        }
        match (FieldKind::of(field), SettingValue::of(item)) {
            (Some(kind), Some(value)) if kind.holds(field, &value) => Self::Value { value },
            (None, _) if FieldKind::is_table(field) => Self::Raw {
                toml: item.to_string().trim().to_owned(),
            },
            _ => Self::Hidden,
        }
    }
}

/// A change to one key, as a client sends it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum SettingEdit {
    Set {
        key: String,
        value: SettingValue,
    },
    /// Removes the key, so the default applies.
    Unset {
        key: String,
    },
}

impl SettingEdit {
    pub fn key(&self) -> &str {
        match self {
            Self::Set { key, .. } | Self::Unset { key } => key,
        }
    }
}

/// Why an edit was not written. No message repeats a submitted value.
#[derive(Debug, Error)]
pub enum SettingsError {
    #[error("{key} is not a setting that can be changed here")]
    UnknownKey { key: String },
    #[error("{key}: {source}")]
    Invalid {
        key: String,
        #[source]
        source: ValueError,
    },
    #[error("the global caudra.toml would not load with this change")]
    Refused,
    #[error(transparent)]
    File(GlobalFileError),
}

impl From<GlobalFileError> for SettingsError {
    /// A refusal's message can quote the value, so it is dropped.
    fn from(error: GlobalFileError) -> Self {
        match error {
            GlobalFileError::Invalid { .. } | GlobalFileError::Unparseable { .. } => Self::Refused,
            error => Self::File(error),
        }
    }
}

/// Writes every edit to the global file at once, each checked against its key first, or none.
pub fn apply(
    file: &GlobalSettingsFile,
    edits: Vec<SettingEdit>,
    locking: Locking,
) -> Result<GlobalSettingsFile, SettingsError> {
    let changes = edits
        .into_iter()
        .map(|edit| {
            let key = SettingKey::find(edit.key()).ok_or_else(|| SettingsError::UnknownKey {
                key: edit.key().to_owned(),
            })?;
            let value = match edit {
                SettingEdit::Set { key: path, value } => {
                    let kind = key
                        .kind()
                        .ok_or(SettingsError::UnknownKey { key: path.clone() })?;
                    Some(
                        kind.check(key.field, value)
                            .map_err(|source| SettingsError::Invalid { key: path, source })?,
                    )
                }
                SettingEdit::Unset { .. } => None,
            };
            Ok(KeyChange {
                table: key.table,
                key: key.field.name,
                value,
            })
        })
        .collect::<Result<Vec<_>, SettingsError>>()?;
    Ok(file.edit_all(changes, locking)?)
}

/// A section as a client renders it.
#[derive(Debug, Serialize)]
pub struct SectionSchema {
    pub id: SectionId,
    pub title: &'static str,
    pub tables: Vec<TableSchema>,
}

#[derive(Debug, Serialize)]
pub struct TableSchema {
    pub path: &'static [&'static str],
    pub docs: &'static str,
    pub title: &'static str,
    pub summary: &'static str,
    pub fields: Vec<FieldSchema>,
}

#[derive(Debug, Serialize)]
pub struct FieldSchema {
    /// The dotted path an edit names the key by.
    pub key: String,
    pub name: &'static str,
    /// What a settings page calls the key, its `name` when no label is listed.
    pub label: &'static str,
    pub kind: FieldKind,
    /// The default as a value, `None` when only `default_text` can state it or the key is
    /// secret.
    pub default: Option<SettingValue>,
    /// `None` for a secret key.
    pub default_text: Option<String>,
    pub min: Option<u64>,
    pub max: Option<u64>,
    pub choices: &'static [&'static str],
    pub env: Option<&'static str>,
    /// Whether `env` wins over the files, else it only stands in for a key the global file
    /// leaves unset.
    pub env_overrides: bool,
    pub description: &'static str,
    pub secret: bool,
    pub scope: FieldScope,
    pub applies: Applies,
}

/// Every section with the keys a settings page can change.
pub fn schema() -> Vec<SectionSchema> {
    SectionId::SERVED
        .into_iter()
        .map(|id| {
            let section = id.section();
            SectionSchema {
                id,
                title: section.title,
                tables: section.tables.iter().map(table_schema).collect(),
            }
        })
        .collect()
}

fn table_schema(table: &'static SettingsTable) -> TableSchema {
    let fields = editable_fields(table.fields)
        .filter_map(|field| {
            let key = SettingKey {
                table: table.path,
                field,
            };
            let path = key.path();
            Some(FieldSchema {
                label: field_label(&path).unwrap_or(field.name),
                key: path,
                name: field.name,
                kind: key.kind()?,
                default: SettingValue::default_of(field).filter(|_| !field.secret),
                default_text: (!field.secret).then(|| field.default.format_default()),
                min: field.min,
                max: field.max,
                choices: field.choices,
                env: field.env,
                env_overrides: key.env_overrides(),
                description: field.description,
                secret: field.secret,
                scope: field.scope,
                applies: key.timing().applies(),
            })
        })
        .collect();
    TableSchema {
        path: table.path,
        docs: table.docs,
        title: table.title,
        summary: table.summary,
        fields,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;
    use toml_edit::Value;

    use super::*;
    use crate::ConfigValue;
    use crate::atomic_file::AtomicFileError;
    use crate::config_file::{CONFIG_FILE, CONFIG_VERSION};
    use crate::example::Entry;
    use crate::files::examples;
    use crate::global_file::Position;

    const THEME: &str = "ui.theme";
    const UPDATE_CHECK: &str = "ui.update_check";
    const INBOUND: &str = "agent.messaging.inbound";
    const REFUSE: &str = "refuse";
    const PSTACK: &str = "plugins.skill.pstack";
    const MAX_EAGER_LOAD: &str = "storage.max_eager_load_mb";
    const USER_AGENT: &str = "web.user_agent";
    const HEADER_BREAKING_AGENT: &str = "agent\r\nX-Injected: 1";
    const NOT_A_SETTING: &str = "ui.no_such_key";
    const RELEVANCE_FLOOR: &str = "decisions.thresholds.relevance_floor";
    const DECISION_TIMEOUT: &str = "decisions.timeout_ms";
    const THRESHOLD: f64 = 0.7;
    const ABOVE_ANY_PROBABILITY: f64 = 1.5;
    /// Every key that can hold a credential, by its path in the reference examples: a key,
    /// token or password, a URL that can carry one in its user information or query, headers,
    /// a command's arguments and environment, and a table that holds any of these.
    const CREDENTIAL_KEYS: [&str; 27] = [
        "agent.shell_env.set",
        "telemetry.endpoint",
        "telemetry.headers",
        "telemetry.metrics_endpoint",
        "telemetry.metrics_headers",
        "telemetry.logs_endpoint",
        "telemetry.logs_headers",
        "connect.relay",
        "browser.filter_lists",
        "websearch.searxng.api_key",
        "websearch.searxng.bearer_token",
        "websearch.searxng.user",
        "websearch.searxng.password",
        "websearch.exa.api_key",
        "websearch.brave.api_key",
        "websearch.kagi.api_key",
        "websearch.serpapi.api_key",
        "mcp.filesystem.command",
        "mcp.filesystem.environment",
        "mcp.analytics.url",
        "mcp.analytics.headers",
        "mcp.analytics.oauth",
        "mcp.analytics.oauth.client_secret",
        "my-provider.base_url",
        "my-provider.api_key",
        "decisions.my-endpoint.base_url",
        "images.my-images.base_url",
    ];
    const CANARY: &str = "sk-canary-6f1d";
    /// The line of a two-line table that [`written`] puts below its `version`.
    const CANARY_LINE: usize = 3;
    const SECTION_ID: &str = "id";
    const TABLES: &str = "tables";
    const TABLE_PATH: &str = "path";
    const FIELDS: &str = "fields";
    const FIELD_KEY: &str = "key";
    const MESSAGING_TABLE: &[&str] = &["agent", "messaging"];
    const HISTORY_DAYS: &str = "agent.messaging.history_days";
    static SECRET_TABLE: SettingsTable = SettingsTable {
        path: &["test"],
        fields: &[ConfigField {
            name: "token",
            ty: "string",
            default: ConfigValue::Str(CANARY),
            secret: true,
            ..ConfigField::GLOBAL
        }],
        docs: "",
        title: "",
        summary: "",
    };
    /// A global `caudra.toml` with [`CANARY`] in every credential key it can hold.
    fn canary_config() -> String {
        format!(
            r#"
[agent.shell_env]
set = {{ TOKEN = "{CANARY}" }}

[telemetry]
endpoint = "https://collector.example/?key={CANARY}"
headers = {{ Authorization = "Bearer {CANARY}" }}
metrics_headers = {{ Authorization = "Bearer {CANARY}" }}
logs_headers = {{ Authorization = "Bearer {CANARY}" }}

[connect]
relay = "https://relay.example/?token={CANARY}"

[browser]
filter_lists = ["https://lists.example/{CANARY}.txt"]

[websearch.searxng]
url = "https://search.example"
api_key = "{CANARY}"

[websearch.exa]
api_key = "{CANARY}"
"#
        )
    }

    fn written(contents: &str) -> (TempDir, PathBuf) {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join(CONFIG_FILE);
        fs::write(&path, format!("version = {CONFIG_VERSION}\n{contents}")).unwrap();
        (directory, path)
    }

    fn set(key: &str, value: SettingValue) -> SettingEdit {
        SettingEdit::Set {
            key: key.to_owned(),
            value,
        }
    }

    fn entries() -> Vec<(String, Entry)> {
        examples()
            .filter_map(|file| file.example)
            .flat_map(|document| document().tables)
            .flat_map(|table| {
                let path = table.header.path().to_owned();
                table
                    .entries
                    .into_iter()
                    .map(move |entry| (format!("{path}.{}", entry.name), entry))
            })
            .collect()
    }

    #[test]
    fn every_key_that_can_hold_a_credential_is_secret() {
        let entries = entries();
        let unmarked: Vec<&str> = CREDENTIAL_KEYS
            .into_iter()
            .filter(|key| {
                !entries
                    .iter()
                    .any(|(path, entry)| path == key && entry.secret)
            })
            .collect();
        assert!(unmarked.is_empty(), "unmarked or missing: {unmarked:?}");
    }

    #[test]
    fn no_section_or_schema_shows_a_credential() {
        let (_directory, path) = written(&canary_config());
        let file = GlobalSettingsFile::load(&path).unwrap();
        let stored: Vec<Stored> = tables()
            .flat_map(|table| {
                table.fields.iter().filter_map(|field| {
                    file.get(table.path, field.name)
                        .map(|item| Stored::of(field, item))
                })
            })
            .collect();
        let shown = [
            serde_json::to_string(&stored).unwrap(),
            format!("{stored:?}"),
            serde_json::to_string(&schema()).unwrap(),
        ];
        for text in shown {
            assert!(!text.contains(CANARY), "{text}");
        }
    }

    #[test_case(Value::from(CANARY); "a_literal")]
    #[test_case(Value::from(format!("Bearer {CANARY}")); "a_literal_with_a_prefix")]
    #[test_case(Value::from_iter([("Authorization", CANARY)]); "an_inline_table")]
    #[test_case(Value::from_iter(["--token", CANARY]); "a_list")]
    #[test_case(Value::from(format!("{{env:{CANARY}")); "an_unclosed_reference")]
    #[test_case(Value::from(format!("{{env:A}}{CANARY}")); "a_reference_and_a_literal")]
    fn a_secret_in_any_shape_never_shows(value: Value) {
        let field = ConfigField {
            name: "headers",
            ty: "table",
            secret: true,
            ..ConfigField::GLOBAL
        };
        let stored = Stored::of(&field, &Item::Value(value));
        let shown = [
            serde_json::to_string(&stored).unwrap(),
            format!("{stored:?}"),
        ];
        for text in shown {
            assert!(!text.contains(CANARY), "{text}");
        }
    }

    #[test]
    fn no_debug_print_shows_a_value() {
        let (_directory, path) = written(&canary_config());
        let file = GlobalSettingsFile::load(&path).unwrap();
        let edits = [
            set(USER_AGENT, SettingValue::Text(CANARY.into())),
            set(USER_AGENT, SettingValue::List(vec![CANARY.into()])),
        ];
        let change = KeyChange {
            table: &[],
            key: USER_AGENT,
            value: Some(Value::from(CANARY)),
        };
        for text in [
            format!("{file:?}"),
            format!("{edits:?}"),
            format!("{change:?}"),
        ] {
            assert!(!text.contains(CANARY), "{text}");
        }
    }

    #[test_case(format!("[ui]\nscrollbar = \"{CANARY}\"\n"); "a_value_of_the_wrong_type")]
    #[test_case(format!("[ui]\ntheme = \"{CANARY}\n"); "an_unclosed_string")]
    #[test_case(format!("[ui]\ntheme = \"{{env:{CANARY}\"\n"); "a_malformed_reference")]
    fn a_file_that_does_not_load_is_placed_but_never_quoted(contents: String) {
        let (_directory, path) = written(&contents);
        let error = GlobalSettingsFile::load(&path).unwrap_err();
        let message = error.to_string();
        assert!(!message.contains(CANARY), "{message}");
        assert!(
            matches!(
                error,
                GlobalFileError::Unparseable {
                    at: Some(Position {
                        line: CANARY_LINE,
                        ..
                    }),
                    ..
                }
            ),
            "{message}"
        );
    }

    #[test_case(INBOUND, "inbound"; "a_nested_table")]
    #[test_case(PSTACK, "pstack"; "a_plugin_option")]
    #[test_case("always_fast", "always_fast"; "a_top_level_key")]
    fn a_path_finds_its_key(path: &str, name: &str) {
        let key = SettingKey::find(path).unwrap();
        assert_eq!((key.field.name, key.path()), (name, path.to_owned()));
    }

    #[test]
    fn a_secret_variable_never_shows() {
        let key = SettingKey {
            table: SECRET_TABLE.path,
            field: &SECRET_TABLE.fields[0],
        };
        assert_eq!(key.from_env(CANARY), Some(FromEnv::Value(Stored::Hidden)));
        assert_eq!(key.default_value(), None);
    }

    #[test]
    fn a_project_file_shows_what_it_sets_for_keys_it_may_set() {
        let (_directory, path) = written(&format!("[ui]\ntheme = \"{REFUSE}\"\n"));
        let project = ProjectSettings::load(&path).unwrap();
        let theme = SettingKey::find(THEME).unwrap();
        let global_only = SettingKey {
            table: &["ui"],
            field: &ConfigField {
                name: "theme",
                ty: "string",
                ..ConfigField::GLOBAL
            },
        };
        assert_eq!(
            theme.in_project(&project),
            Some(Stored::Value {
                value: SettingValue::Text(REFUSE.into())
            })
        );
        assert_eq!(global_only.in_project(&project), None);
        assert_eq!(
            SettingKey::find(UPDATE_CHECK).unwrap().in_project(&project),
            None
        );
    }

    #[test]
    fn a_key_no_page_edits_is_not_found() {
        assert!(SettingKey::find("always_thinking").is_none());
        assert!(SettingKey::find(NOT_A_SETTING).is_none());
    }

    #[test]
    fn the_schema_serves_each_key_with_its_metadata() {
        let schema = serde_json::to_value(schema()).unwrap();
        let find = |list: &serde_json::Value, key: &str, value: serde_json::Value| {
            list.as_array()
                .unwrap()
                .iter()
                .find(|item| item[key] == value)
                .cloned()
                .unwrap()
        };
        let agent = find(&schema, SECTION_ID, json!(SectionId::Agent));
        let messaging = find(&agent[TABLES], TABLE_PATH, json!(MESSAGING_TABLE));
        let history = find(&messaging[FIELDS], FIELD_KEY, json!(HISTORY_DAYS));
        assert_eq!(
            (
                &history["scope"],
                &history["applies"],
                &history["kind"],
                &history["secret"]
            ),
            (
                &json!(FieldScope::Global),
                &json!(Applies::Now),
                &json!(FieldKind::Integer),
                &json!(false)
            )
        );
    }

    #[test]
    fn every_served_key_and_table_has_a_label_of_its_own() {
        let unlabelled: Vec<String> = tables()
            .flat_map(|table| {
                editable_fields(table.fields).map(|field| key_path(table.path, field))
            })
            .filter(|path| field_label(path).is_none())
            .chain(
                tables()
                    .filter(|table| table.title.is_empty() || table.summary.is_empty())
                    .map(|table| table.docs.to_owned()),
            )
            .collect();
        assert_eq!(unlabelled, Vec::<String>::new());
    }

    #[test]
    fn the_schema_states_no_default_of_a_secret_key() {
        let schema = serde_json::to_string(&table_schema(&SECRET_TABLE)).unwrap();
        assert!(!schema.contains(CANARY), "{schema}");
    }

    #[test_case(Value::from("{env:EXA_API_KEY}"), Stored::Reference { reference: "{env:EXA_API_KEY}".into() }; "a_reference")]
    #[test_case(Value::from("{file:~/key}"), Stored::Reference { reference: "{file:~/key}".into() }; "a_file_reference")]
    #[test_case(Value::from("{file:~/{env:PROFILE}/key}"), Stored::Reference { reference: "{file:~/{env:PROFILE}/key}".into() }; "a_file_reference_that_names_a_variable")]
    #[test_case(Value::from("sk-{env:SUFFIX}"), Stored::Hidden; "a_literal_with_a_reference")]
    #[test_case(Value::from("{env:A}{env:B}"), Stored::Hidden; "two_references")]
    #[test_case(Value::from("{file:a}{env:B}"), Stored::Hidden; "a_file_and_an_env_reference")]
    #[test_case(Value::from("{env:"), Stored::Hidden; "a_bare_opener")]
    #[test_case(Value::from("{env:}"), Stored::Hidden; "an_empty_name")]
    #[test_case(Value::from("{env:A B}"), Stored::Hidden; "a_name_with_a_space")]
    #[test_case(Value::from("{file: key}"), Stored::Hidden; "a_path_that_starts_with_a_space")]
    #[test_case(Value::from("sk-123"), Stored::Hidden; "a_literal")]
    fn a_secret_shows_only_its_reference(value: Value, expected: Stored) {
        let field = ConfigField {
            name: "api_key",
            ty: "string",
            secret: true,
            ..ConfigField::GLOBAL
        };
        assert_eq!(Stored::of(&field, &Item::Value(value)), expected);
    }

    #[test]
    fn edits_are_written_together_and_read_back() {
        let (_directory, path) = written("[ui]\ntheme = \"dark\"\n");
        let file = GlobalSettingsFile::load(&path).unwrap();
        let edits: Vec<SettingEdit> = serde_json::from_value(json!([
            { "op": "set", "key": UPDATE_CHECK, "value": false },
            { "op": "set", "key": INBOUND, "value": REFUSE },
            { "op": "unset", "key": THEME },
        ]))
        .unwrap();
        let edited = apply(&file, edits, Locking::BestEffort).unwrap();
        let read = |path: &str| SettingKey::find(path).unwrap().stored(&edited);
        assert_eq!(
            read(UPDATE_CHECK),
            Some(Stored::Value {
                value: SettingValue::Bool(false)
            })
        );
        assert_eq!(
            read(INBOUND),
            Some(Stored::Value {
                value: SettingValue::Text(REFUSE.into())
            })
        );
        assert_eq!(read(THEME), None);
        assert_ne!(edited.revision(), file.revision());
    }

    #[test]
    fn one_bad_edit_writes_nothing() {
        let (_directory, path) = written("");
        let before = fs::read_to_string(&path).unwrap();
        let file = GlobalSettingsFile::load(&path).unwrap();
        let error = apply(
            &file,
            vec![
                set(UPDATE_CHECK, SettingValue::Bool(false)),
                set(MAX_EAGER_LOAD, SettingValue::Text("large".into())),
            ],
            Locking::BestEffort,
        )
        .unwrap_err();
        assert!(matches!(
            error,
            SettingsError::Invalid {
                source: ValueError::WrongKind(FieldKind::Integer),
                ..
            }
        ));
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
    }

    #[test_case(set(NOT_A_SETTING, SettingValue::Bool(true)); "an_unknown_key")]
    #[test_case(set(USER_AGENT, SettingValue::Text(HEADER_BREAKING_AGENT.into())); "a_value_the_config_refuses")]
    fn a_refusal_never_repeats_the_value(edit: SettingEdit) {
        let (_directory, path) = written("");
        let file = GlobalSettingsFile::load(&path).unwrap();
        let error = apply(&file, vec![edit], Locking::BestEffort).unwrap_err();
        let message = error.to_string();
        assert!(!message.contains(HEADER_BREAKING_AGENT), "{message}");
        assert!(!message.contains("X-Injected"), "{message}");
    }

    #[test]
    fn a_threshold_is_a_probability_a_page_sets_and_resets() {
        let key = SettingKey::find(RELEVANCE_FLOOR).unwrap();
        assert_eq!(
            (key.kind(), key.field.min, key.field.max),
            (Some(FieldKind::Float), Some(0), Some(1))
        );
        let (_directory, path) = written("");
        let file = GlobalSettingsFile::load(&path).unwrap();
        let edited = apply(
            &file,
            vec![set(RELEVANCE_FLOOR, SettingValue::Float(THRESHOLD))],
            Locking::BestEffort,
        )
        .unwrap();
        assert_eq!(
            key.stored(&edited),
            Some(Stored::Value {
                value: SettingValue::Float(THRESHOLD)
            })
        );
        let unset = SettingEdit::Unset {
            key: RELEVANCE_FLOOR.into(),
        };
        let reset = apply(&edited, vec![unset], Locking::BestEffort).unwrap();
        assert_eq!(key.stored(&reset), None);
    }

    #[test_case(set(RELEVANCE_FLOOR, SettingValue::Float(ABOVE_ANY_PROBABILITY)), ValueError::AboveMax(1); "a_threshold_above_one")]
    #[test_case(set(DECISION_TIMEOUT, SettingValue::Integer(0)), ValueError::BelowMin(1); "a_zero_deadline")]
    fn a_decision_value_out_of_range_is_refused(edit: SettingEdit, expected: ValueError) {
        let (_directory, path) = written("");
        let file = GlobalSettingsFile::load(&path).unwrap();
        let error = apply(&file, vec![edit], Locking::BestEffort).unwrap_err();
        assert!(
            matches!(&error, SettingsError::Invalid { source, .. } if *source == expected),
            "{error:?}"
        );
    }

    #[test]
    fn an_edit_against_a_changed_file_is_a_conflict() {
        let (_directory, path) = written("");
        let file = GlobalSettingsFile::load(&path).unwrap();
        apply(
            &file,
            vec![set(UPDATE_CHECK, SettingValue::Bool(false))],
            Locking::BestEffort,
        )
        .unwrap();
        let error = apply(
            &file,
            vec![set(UPDATE_CHECK, SettingValue::Bool(true))],
            Locking::BestEffort,
        )
        .unwrap_err();
        assert!(matches!(
            error,
            SettingsError::File(GlobalFileError::File(AtomicFileError::Conflict { .. }))
        ));
    }
}
