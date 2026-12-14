use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::process;
use std::str::FromStr;
use std::sync::{Mutex, PoisonError};

use serde::de::{DeserializeOwned, Error as _, IgnoredAny, MapAccess, Visitor};
use serde::ser::Error as _;
use serde::{Deserialize, Deserializer, Serialize};
use thiserror::Error;
use toml::de::Error as TomlError;
use toml_edit::{DocumentMut, Item, Table};
use tracing::debug;

use caudra_storage::endpoint_usage::ENDPOINT_SEPARATOR;
use caudra_storage::paths;
use caudra_storage::private_file::FileRevision;
use caudra_storage::thinking::ReasoningOptions;

use crate::api_key::{API_KEY_CONFIG_FIELD, ApiKeySetting, DEFERRED_KEYS};
use crate::atomic_file::{self, AtomicFileError, Locking};
use crate::config_version::{CONFIG_VERSION_KEY, ConfigVersion};
use crate::decisions::{DECISIONS_TABLE, DecisionEndpointDef, DecisionPreset, DecisionProtocol};
use crate::embeddings::{EMBEDDINGS_TABLE, EmbeddingEndpointDef, EmbeddingPreset};
use crate::images::{IMAGES_TABLE, ImageEndpointDef};
use crate::interpolation::{self, ConfigTextError, Lookup};
use crate::migration::{self, ConfigFormat, MigrationError, ReadError, Step, Upgrade};
use crate::named_endpoint::{self, Destination, KeyOrigin};
use crate::toml_document::{merge_item, to_table};
use crate::{ConfigField, ConfigValue};

mod api_key_upgrade;
mod editor;
mod hub_defined;
mod provider_accounts;
mod renaming;

pub use editor::{
    API_KEY_FIELD, ApiKeyState, AppliesTo, FieldSchema, HIDDEN_API_KEY, KeyEdit, ProviderForm,
    ProviderSchema, ProviderTextError, ProvidersCheckError, SentKey, SetAside, moves_origin,
    provider_schema,
};
pub use hub_defined::{hub_defined, replace_hub_defined};
pub use renaming::{GlobalConfigRenamed, rename_provider_in_global_config};

use provider_accounts::ACCOUNTS_KEY;
pub use provider_accounts::{
    DEFAULT_PREFER_BELOW, DEFAULT_SWITCH_BELOW, GlobalSwitchingDef, MIN_PROVIDER_ORDER,
    ProviderAccountDef, ProviderAccountsConfigError, QuotaWindowName, SWITCHING_KEY,
    SwitchStrategy, SwitchingDef,
};

pub const PROVIDERS_FILE: &str = "providers.toml";
pub(crate) const PROVIDERS_VERSION: u32 = 6;
pub const PROVIDERS_FORMAT: ConfigFormat = ConfigFormat {
    file: PROVIDERS_FILE,
    latest: PROVIDERS_VERSION,
    steps: &[
        Step {
            from: 1,
            why: None,
            apply: upgrade_from_1,
        },
        Step {
            from: 2,
            why: None,
            apply: upgrade_from_2,
        },
        Step {
            from: 3,
            why: None,
            apply: upgrade_from_3,
        },
        Step {
            from: 4,
            why: Some(ACCOUNTS_WHY),
            apply: upgrade_from_4,
        },
        Step {
            from: 5,
            why: Some(api_key_upgrade::API_KEY_WHY),
            apply: api_key_upgrade::upgrade_from_5,
        },
    ],
    requires_version: false,
};
/// Why a version 1 file with a provider named `embeddings` stops the upgrade:
/// renaming it would strand its saved keys and every model that names it.
const EMBEDDINGS_PROVIDER_REFUSED: &str = "version 2 keeps embedding endpoints under `[embeddings]`, so a provider can no longer be named `embeddings`: rename that provider and the models that name it, start Caudra again, then log in to the renamed provider, because its saved keys stay under the old name";
const ACCOUNTS_WHY: &str = "a provider's credentials are now called accounts";
/// What version 4 called a provider's `accounts`.
const CREDENTIALS_KEY: &str = "credentials";
const ENDPOINT_SEPARATOR_MESSAGE: &str = "skipped a provider whose slug holds `:`, which usage reports keep for model endpoints such as `decisions:<name>`. Rename its table in providers.toml to use it";
/// Top-level keys of `providers.toml` that are not provider slugs.
pub const RESERVED_KEYS: [&str; 5] = [
    CONFIG_VERSION_KEY,
    DECISIONS_TABLE,
    EMBEDDINGS_TABLE,
    IMAGES_TABLE,
    SWITCHING_KEY,
];
const BAD_CONFIG_EXIT_CODE: i32 = 2;
/// The only built-in that reads `enable_free_models`.
const OPENCODE_SLUG: &str = "opencode";
/// Keys a built-in slug ignores, because built-ins keep their compiled
/// protocol, model catalog and auth wiring. Opencode reads the last one.
pub const BUILTIN_IGNORED_FIELDS: [&str; 3] = ["protocol", "discover_models", "enable_free_models"];
/// The model keys a built-in slug reads from `model_defaults` and `models`.
/// The rest describe what the built-in already knows about its models.
pub const BUILTIN_MODEL_FIELDS: [&str; 2] = ["context_window", "max_output_tokens"];
const DISCOVERED_OR_PROTOCOL: &str = "discovered, or the protocol default";
const OFF_UNLESS_DECLARED: &str = "false";
const UNPRICED: &str = "0";
const PROTOCOL_CHOICES: &[&str] = &[
    Protocol::Openai.as_str(),
    Protocol::OpenaiResponses.as_str(),
    Protocol::Anthropic.as_str(),
    Protocol::Google.as_str(),
];

/// The slugs holding [`ENDPOINT_SEPARATOR`] already warned about, since the
/// file is read on every lookup.
static SKIPPED_SLUGS: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
/// The last `providers.toml` this process parsed, which a broken edit falls
/// back to.
static LAST_GOOD: Mutex<LastGood> = Mutex::new(LastGood {
    config: None,
    warned: None,
});

/// The keys of a `[SLUG.purposes]` table.
pub(crate) const PURPOSE_FIELDS: &[ConfigField] = &[
    ConfigField {
        name: ModelPurpose::Fast.as_str(),
        ty: "string | string[]",
        default: ConfigValue::Unset,
        min: None,
        max: None,
        env: None,
        choices: &[],
        description: "Model id prefixes for small, fast models, best first. A prefix covers every id that starts with it, and the first one also names the model that fills the slot, so it has to be a real id",
        ..ConfigField::GLOBAL
    },
    ConfigField {
        name: ModelPurpose::Best.as_str(),
        ty: "string | string[]",
        default: ConfigValue::Unset,
        min: None,
        max: None,
        env: None,
        choices: &[],
        description: "Model id prefixes for flagship models, best first. A prefix cannot also be in `fast`. A model a job is bound to in the picker wins over both lists",
        ..ConfigField::GLOBAL
    },
];

/// A workload slot a model can be bound to. A purpose records what the user
/// wants a model used for, never a claim about what the model is capable of.
///
/// Lives here rather than in caudra-providers so the config layer can validate
/// bindings without depending on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelPurpose {
    Chat,
    Plan,
    Subagent,
    Compact,
    Title,
    Goal,
    Extract,
    Memory,
    Learn,
    Dream,
    Autopilot,
    Browser,
    Fast,
    Best,
}

impl ModelPurpose {
    pub const ALL: [Self; 14] = [
        Self::Chat,
        Self::Plan,
        Self::Subagent,
        Self::Compact,
        Self::Title,
        Self::Goal,
        Self::Extract,
        Self::Memory,
        Self::Learn,
        Self::Dream,
        Self::Autopilot,
        Self::Browser,
        Self::Fast,
        Self::Best,
    ];

    /// The purposes that select a size lane and may classify provider models.
    pub const CLASSES: [Self; 2] = [Self::Fast, Self::Best];

    /// Purposes that make useful binding targets in the model picker.
    pub const TARGETS: [Self; 4] = [Self::Chat, Self::Plan, Self::Fast, Self::Best];

    /// Title-cased name for pickers and docs. `Display` stays lowercase so it
    /// matches what the config and state rows hold.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Chat => "Chat",
            Self::Plan => "Plan",
            Self::Subagent => "Subagent",
            Self::Compact => "Compact",
            Self::Title => "Title",
            Self::Goal => "Goal",
            Self::Extract => "Extract",
            Self::Memory => "Memory",
            Self::Learn => "Learn",
            Self::Dream => "Dream",
            Self::Autopilot => "Autopilot",
            Self::Browser => "Browser",
            Self::Fast => "Fast",
            Self::Best => "Best",
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Plan => "plan",
            Self::Subagent => "subagent",
            Self::Compact => "compact",
            Self::Title => "title",
            Self::Goal => "goal",
            Self::Extract => "extract",
            Self::Memory => "memory",
            Self::Learn => "learn",
            Self::Dream => "dream",
            Self::Autopilot => "autopilot",
            Self::Browser => "browser",
            Self::Fast => "fast",
            Self::Best => "best",
        }
    }
}

impl std::fmt::Display for ModelPurpose {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ModelPurpose {
    type Err = UnknownPurpose;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|purpose| purpose.as_str() == s)
            .ok_or_else(|| UnknownPurpose(s.to_string()))
    }
}

#[derive(Debug, thiserror::Error)]
#[error(
    "unknown model purpose '{0}', expected one of: chat, plan, subagent, compact, title, goal, extract, memory, learn, dream, autopilot, browser, fast, best"
)]
pub struct UnknownPurpose(pub String);

fn deserialize_purposes<'de, D>(
    deserializer: D,
) -> Result<HashMap<ModelPurpose, PurposeModels>, D::Error>
where
    D: Deserializer<'de>,
{
    let purposes: HashMap<ModelPurpose, PurposeModels> = HashMap::deserialize(deserializer)?;
    if let Some(purpose) = ModelPurpose::ALL
        .into_iter()
        .find(|purpose| purposes.contains_key(purpose) && !ModelPurpose::CLASSES.contains(purpose))
    {
        return Err(serde::de::Error::custom(format!(
            "model purpose '{purpose}' cannot classify provider models; expected fast or best"
        )));
    }
    if let (Some(fast), Some(best)) = (
        purposes.get(&ModelPurpose::Fast),
        purposes.get(&ModelPurpose::Best),
    ) && let Some(prefix) = fast
        .iter()
        .find(|fast_prefix| best.iter().any(|best_prefix| best_prefix == *fast_prefix))
    {
        return Err(serde::de::Error::custom(format!(
            "model prefix '{prefix}' cannot be assigned to both fast and best"
        )));
    }
    Ok(purposes)
}

/// Model id prefixes a provider offers for one purpose, best first.
///
/// Accepts a bare string or a list so the common single-model case stays a
/// one-liner. Entries match by prefix, and the first one also names the model
/// that wins the slot, so it has to be a real id. That is the same contract the
/// built-in tables keep: a curated entry lists prefixes and resolves its default
/// from the first of them.
///
/// Prefixes are what make a server full of fine-tune variants declarable. One
/// `qwen3.8-27b` covers every `qwen3.8-27b-*` the endpoint loads, without the
/// config needing an edit each time a new one appears.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "OneOrMany", into = "OneOrMany")]
pub struct PurposeModels(OneOrMany);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
enum OneOrMany {
    One(String),
    Many(Vec<String>),
}

impl OneOrMany {
    fn as_slice(&self) -> &[String] {
        match self {
            Self::One(id) => std::slice::from_ref(id),
            Self::Many(ids) => ids,
        }
    }
}

#[derive(Debug, thiserror::Error)]
enum InvalidPurposeModels {
    #[error("a model purpose must declare at least one model prefix")]
    Empty,
    #[error("model purpose prefix at index {0} must not be empty or whitespace-only")]
    EmptyPrefix(usize),
}

impl TryFrom<OneOrMany> for PurposeModels {
    type Error = InvalidPurposeModels;

    fn try_from(value: OneOrMany) -> Result<Self, Self::Error> {
        let prefixes = value.as_slice();
        if prefixes.is_empty() {
            return Err(InvalidPurposeModels::Empty);
        }
        if let Some(index) = prefixes.iter().position(|prefix| prefix.trim().is_empty()) {
            return Err(InvalidPurposeModels::EmptyPrefix(index));
        }
        Ok(Self(value))
    }
}

/// Round-trips back to the shape the operator wrote, so caudra rewriting this
/// file on upsert does not reformat a hand-written one-liner into a list.
impl From<PurposeModels> for OneOrMany {
    fn from(value: PurposeModels) -> Self {
        value.0
    }
}

impl PurposeModels {
    /// `prefixes` as the file writes them, a bare string for one, `None`
    /// for none or for a blank one.
    pub fn new(prefixes: Vec<String>) -> Option<Self> {
        let value = match <[String; 1]>::try_from(prefixes) {
            Ok([prefix]) => OneOrMany::One(prefix),
            Err(prefixes) => OneOrMany::Many(prefixes),
        };
        Self::try_from(value).ok()
    }

    /// The id that wins the slot when several are declared.
    pub fn preferred(&self) -> Option<&str> {
        self.0.as_slice().first().map(String::as_str)
    }

    /// Whether `model_id` is one this purpose covers. Prefix, not equality, so a
    /// family of fine-tunes is one line rather than one line each.
    pub fn matches(&self, model_id: &str) -> bool {
        self.0
            .as_slice()
            .iter()
            .any(|prefix| model_id.starts_with(prefix))
    }

    pub fn iter(&self) -> impl Iterator<Item = &str> {
        self.0.as_slice().iter().map(String::as_str)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelDef {
    pub id: String,
    #[serde(flatten)]
    pub fields: ModelFields,
}

impl ModelDef {
    /// The keys beside the flattened [`ModelFields::FIELDS`].
    pub(crate) const FIELDS: &[ConfigField] = &[ConfigField {
        name: "id",
        ty: "string",
        default: ConfigValue::Required("\"my-model\""),
        min: None,
        max: None,
        env: None,
        choices: &[],
        description: "The model id, which makes the spec `SLUG/ID`",
        ..ConfigField::GLOBAL
    }];
}

/// Facts declarable per model, or for every model of a provider at once via
/// [`ProviderDef::model_defaults`]. Facts only: which workload a model serves is
/// a binding, declared in [`ProviderDef::purposes`].
///
/// Every field is optional so absence means "inherit" rather than "reset to the
/// default": a non-optional field would make an exact entry silently outrank a
/// provider default it never mentioned.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModelFields {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_tool_examples: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_thinking: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires_thinking: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_vision: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_pdf: Option<bool>,
    /// The endpoint honours OpenAI's explicit `prompt_cache_breakpoint` on a
    /// Responses input block, so the system prompt closes with one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_cache_breakpoints: Option<bool>,
    /// Reasoning controls this model accepts, in the models.dev shape. Declared
    /// here for a model no catalog describes, so a level it never advertised is
    /// snapped into this list instead of being sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_options: Option<ReasoningOptions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_input: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_output: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_cache_write: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_cache_read: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_fast_input: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_fast_output: Option<f64>,
}

impl ModelFields {
    pub(crate) const FIELDS: &[ConfigField] = &[
        ConfigField {
            name: "context_window",
            ty: "integer",
            default: ConfigValue::Varies(DISCOVERED_OR_PROTOCOL),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "Tokens of context",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "max_output_tokens",
            ty: "integer",
            default: ConfigValue::Varies(DISCOVERED_OR_PROTOCOL),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "The most tokens one response may hold",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "supports_tool_examples",
            ty: "bool",
            default: ConfigValue::Varies(OFF_UNLESS_DECLARED),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "Send tool examples as a structured field. It is off unless declared, because the protocol says nothing about the model behind it",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "supports_thinking",
            ty: "bool",
            default: ConfigValue::Varies(DISCOVERED_OR_PROTOCOL),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "The model accepts extended thinking. On `openai` and `openai-responses`, the default is on only when `reasoning_options` declares levels",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "requires_thinking",
            ty: "bool",
            default: ConfigValue::Varies(OFF_UNLESS_DECLARED),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "For an API that rejects requests with thinking off. It implies `supports_thinking` and raises thinking to minimal effort when it is off, compaction included",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "supports_vision",
            ty: "bool",
            default: ConfigValue::Varies(OFF_UNLESS_DECLARED),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "The model accepts images. When false, image input and `view_image` are off",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "supports_pdf",
            ty: "bool",
            default: ConfigValue::Varies(OFF_UNLESS_DECLARED),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "`anthropic` and `openai-responses` only. The model reads a PDF that `webfetch` attaches inside its tool result. When it is off, `webfetch` returns the text of the PDF instead",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "supports_cache_breakpoints",
            ty: "bool",
            default: ConfigValue::Varies(OFF_UNLESS_DECLARED),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "`openai-responses` only. The endpoint honours an explicit `prompt_cache_breakpoint`, so the system prompt closes with one",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "reasoning_options",
            ty: "table[]",
            default: ConfigValue::Unset,
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "The reasoning controls the model takes, such as `[{ type = \"effort\", values = [\"low\", \"high\"] }]`. A `type` is `toggle`, `effort` with `values`, or `budget_tokens` with an optional `min` and `max`. `[]` declares that it takes none, so Caudra sends no reasoning level",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "pricing_input",
            ty: "float",
            default: ConfigValue::Varies(UNPRICED),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "USD per million input tokens",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "pricing_output",
            ty: "float",
            default: ConfigValue::Varies(UNPRICED),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "USD per million output tokens",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "pricing_cache_write",
            ty: "float",
            default: ConfigValue::Varies(UNPRICED),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "USD per million tokens written to the prompt cache",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "pricing_cache_read",
            ty: "float",
            default: ConfigValue::Varies(UNPRICED),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "USD per million tokens read from the prompt cache",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "pricing_fast_input",
            ty: "float",
            default: ConfigValue::Unset,
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "USD per million input tokens in fast mode",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "pricing_fast_output",
            ty: "float",
            default: ConfigValue::Unset,
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "USD per million output tokens in fast mode",
            ..ConfigField::GLOBAL
        },
    ];

    /// Any pricing field set means the user provided pricing (other fields default to 0).
    pub fn has_pricing(&self) -> bool {
        self.pricing_input.is_some()
            || self.pricing_output.is_some()
            || self.pricing_cache_write.is_some()
            || self.pricing_cache_read.is_some()
    }

    pub fn has_fast_pricing(&self) -> bool {
        self.pricing_fast_input.is_some() || self.pricing_fast_output.is_some()
    }

    /// The keys set here, which are exactly the ones that serialize.
    fn declared_keys(&self) -> Vec<String> {
        toml::Value::try_from(self)
            .ok()
            .and_then(|value| {
                value
                    .as_table()
                    .map(|table| table.keys().cloned().collect())
            })
            .unwrap_or_default()
    }

    /// Field-by-field override: whatever `self` declares wins, and `base` fills
    /// every gap.
    fn over(self, base: &Self) -> Self {
        Self {
            context_window: self.context_window.or(base.context_window),
            max_output_tokens: self.max_output_tokens.or(base.max_output_tokens),
            supports_tool_examples: self.supports_tool_examples.or(base.supports_tool_examples),
            supports_thinking: self.supports_thinking.or(base.supports_thinking),
            requires_thinking: self.requires_thinking.or(base.requires_thinking),
            supports_vision: self.supports_vision.or(base.supports_vision),
            supports_pdf: self.supports_pdf.or(base.supports_pdf),
            supports_cache_breakpoints: self
                .supports_cache_breakpoints
                .or(base.supports_cache_breakpoints),
            reasoning_options: self
                .reasoning_options
                .or_else(|| base.reasoning_options.clone()),
            pricing_input: self.pricing_input.or(base.pricing_input),
            pricing_output: self.pricing_output.or(base.pricing_output),
            pricing_cache_write: self.pricing_cache_write.or(base.pricing_cache_write),
            pricing_cache_read: self.pricing_cache_read.or(base.pricing_cache_read),
            pricing_fast_input: self.pricing_fast_input.or(base.pricing_fast_input),
            pricing_fast_output: self.pricing_fast_output.or(base.pricing_fast_output),
        }
    }
}

/// Normalize a provider name into a lowercase, hyphen-separated slug.
/// "My Cool Provider" -> "my-cool-provider"
pub fn slugify(name: &str) -> String {
    name.trim()
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ProviderSlugError {
    #[error("provider name cannot be empty")]
    Empty,
    #[error("`{key}` is reserved in {file}; choose another provider name", file = PROVIDERS_FILE)]
    Reserved { key: &'static str },
}

/// Slug for a new custom provider. Top-level keys of `providers.toml` are
/// slugs, so the file's own `version`, `decisions`, `embeddings`, `images`, and
/// `switching` keys cannot be one.
pub fn custom_provider_slug(name: &str) -> Result<String, ProviderSlugError> {
    let slug = slugify(name);
    if slug.is_empty() {
        return Err(ProviderSlugError::Empty);
    }
    match RESERVED_KEYS.into_iter().find(|key| *key == slug) {
        Some(key) => Err(ProviderSlugError::Reserved { key }),
        None => Ok(slug),
    }
}

/// The variable a custom provider falls back to for its key: `<SLUG>_API_KEY`.
pub fn custom_api_key_env(slug: &str) -> String {
    format!("{}_API_KEY", slug.to_uppercase().replace('-', "_"))
}

/// A new custom provider as `caudra auth login` and a hub's Accounts page
/// add it: `models` declared, or discovered from the endpoint when it lists
/// none. A `keyed` one falls back to [`custom_api_key_env`], and any other
/// writes `api_key = ""` to run with no key.
pub fn custom_provider_def(
    display_name: String,
    protocol: Protocol,
    base_url: String,
    models: Vec<String>,
    keyed: bool,
) -> ProviderDef {
    ProviderDef {
        display_name: Some(display_name),
        protocol: Some(protocol),
        base_url: Some(base_url),
        api_key: (!keyed).then_some(ApiKeySetting::Disabled),
        discover_models: models.is_empty(),
        models: models
            .into_iter()
            .map(|id| ModelDef {
                id,
                fields: ModelFields::default(),
            })
            .collect(),
        ..ProviderDef::default()
    }
}

/// Writes `definition` to the global `providers.toml` as the top-level
/// `[<slug>]` table, keeping the rest of the file as written.
pub fn save_custom_provider(
    slug: String,
    definition: ProviderDef,
) -> Result<(), ProvidersFileError> {
    let mut file = ProvidersFile::load()?;
    file.upsert(slug, definition)?;
    file.save()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Protocol {
    Openai,
    OpenaiResponses,
    Anthropic,
    Google,
}

impl Protocol {
    /// How `providers.toml` spells it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Openai => "openai",
            Self::OpenaiResponses => "openai-responses",
            Self::Anthropic => "anthropic",
            Self::Google => "google",
        }
    }
}

impl FromStr for Protocol {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "openai" => Ok(Self::Openai),
            "openai-responses" => Ok(Self::OpenaiResponses),
            "anthropic" => Ok(Self::Anthropic),
            "google" => Ok(Self::Google),
            _ => Err(format!("unknown protocol: {s}")),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct ProviderPlan {
    pub display_name: &'static str,
    pub base_url: &'static str,
    pub default_model: Option<&'static str>,
    pub login_url: Option<&'static str>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BuiltInProvider {
    pub slug: &'static str,
    pub display_name: &'static str,
    pub protocol: Protocol,
    pub default_base_url: &'static str,
    pub default_api_key_env: &'static str,
    pub default_model: &'static str,
    pub plans: Option<&'static [(&'static str, ProviderPlan)]>,
    pub login_url: Option<&'static str>,
    /// Whether the login flow should prompt for a base URL (e.g. local inference servers).
    pub needs_url: bool,
}

inventory::collect!(BuiltInProvider);

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OverrideFields {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_thinking: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_vision: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// Path prefix sent to the gateway, replacing the default (`/v1`, or
    /// `/v1beta` for Gemini routes). Set it to `""` when the upstream's base
    /// url already carries its own path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_prefix: Option<String>,
}

impl OverrideFields {
    pub(crate) const FIELDS: &[ConfigField] = &[
        ConfigField {
            name: "context_window",
            ty: "integer",
            default: ConfigValue::Unset,
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "Tokens of context",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "max_output_tokens",
            ty: "integer",
            default: ConfigValue::Unset,
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "The most tokens one response may hold",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "supports_thinking",
            ty: "bool",
            default: ConfigValue::Unset,
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "The models accept extended thinking",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "supports_vision",
            ty: "bool",
            default: ConfigValue::Unset,
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "The models accept images",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "base",
            ty: "string",
            default: ConfigValue::Unset,
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "The native provider an opaque upstream works like, such as `llama-cpp`, `google`, or `anthropic`. Caudra warns about a value it does not know and ignores it",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "path_prefix",
            ty: "string",
            default: ConfigValue::Varies(
                "`/v1`, `/v1beta` for Gemini routes, none for Anthropic and Z.AI",
            ),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "The path Caudra sends ahead of each request, which Aperture appends to the upstream base URL. Set it to `\"\"` when that URL already has its own path",
            ..ConfigField::GLOBAL
        },
    ];
}

/// Overrides for a single gateway provider (Aperture), keyed by its id (e.g.
/// `zai`, `ollama`, `ikora-openai`). Provider-level fields apply to every model
/// from that provider; `models` refine individual models.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProviderOverride {
    #[serde(flatten)]
    pub default: OverrideFields,
    #[serde(default)]
    pub models: HashMap<String, OverrideFields>,
}

impl ProviderOverride {
    /// The keys beside the flattened [`OverrideFields::FIELDS`].
    pub(crate) const FIELDS: &[ConfigField] = &[ConfigField {
        name: "models",
        ty: "table",
        default: ConfigValue::Toml("{}"),
        min: None,
        max: None,
        env: None,
        choices: &[],
        description: "Overrides for single models, keyed by model id, which win key by key. Quote an id that holds a dot, such as `models.\"qwen-3.6\"`",
        ..ConfigField::GLOBAL
    }];
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProviderDef {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<Protocol>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key: Option<ApiKeySetting>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub discover_models: bool,
    /// Opencode-only: when `Some(false)`, free catalog models are hidden
    /// entirely. Defaults to `false` when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enable_free_models: Option<bool>,
    /// Aperture-only: per-gateway-provider overrides for the routed native
    /// providers.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub overrides: HashMap<String, ProviderOverride>,
    /// Applied to every model of this provider, including ones only discovery
    /// knows about. A matching `models` entry overrides it field by field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_defaults: Option<ModelFields>,
    /// Which model ids are small or flagship choices for this provider.
    /// Checked-in defaults, outranked by an assignment made in the picker.
    #[serde(
        default,
        skip_serializing_if = "HashMap::is_empty",
        deserialize_with = "deserialize_purposes"
    )]
    pub purposes: HashMap<ModelPurpose, PurposeModels>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<ModelDef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub switching: Option<SwitchingDef>,
    /// The accounts to sign in with, highest priority first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accounts: Vec<ProviderAccountDef>,
}

impl ProviderDef {
    pub(crate) const FIELDS: &[ConfigField] = &[
        ConfigField {
            name: "display_name",
            ty: "string",
            default: ConfigValue::Varies("the built-in name, or the slug"),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "The provider's name in model pickers, usage, quotas, accounts and sign-in",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "protocol",
            ty: "string",
            default: ConfigValue::Required("\"openai\""),
            min: None,
            max: None,
            env: None,
            choices: PROTOCOL_CHOICES,
            description: "The wire format: `openai`, `openai-responses`, `anthropic`, or `google`",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "base_url",
            ty: "string",
            default: ConfigValue::Varies("the plan URL, or the built-in URL"),
            min: None,
            max: None,
            env: Some("<SLUG>_BASE_URL"),
            choices: &[],
            description: "The API origin. Caudra appends the protocol paths",
            secret: true,
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "plan",
            ty: "string",
            default: ConfigValue::Unset,
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "A built-in plan key, which sets the base URL and the default model",
            ..ConfigField::GLOBAL
        },
        API_KEY_CONFIG_FIELD,
        ConfigField {
            name: "default_model",
            ty: "string",
            default: ConfigValue::Unset,
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "The model to use after login when none is saved yet, such as `my-provider/my-model`",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "discover_models",
            ty: "bool",
            default: ConfigValue::Bool(false),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "Also list the models the provider's model endpoint reports",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "enable_free_models",
            ty: "bool",
            default: ConfigValue::Unset,
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "Opencode only. Show the free models of its catalog. Unset counts as `false`",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "overrides",
            ty: "table",
            default: ConfigValue::Unset,
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "Aperture only. Overrides for the upstream providers it routes, keyed by upstream id",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "model_defaults",
            ty: "table",
            default: ConfigValue::Unset,
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "Model keys for every model of the provider",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "purposes",
            ty: "table",
            default: ConfigValue::Unset,
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "Model id prefixes for the `fast` and `best` purposes",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "models",
            ty: "table[]",
            default: ConfigValue::Unset,
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "The models the provider serves",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "switching",
            ty: "table",
            default: ConfigValue::Unset,
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "When Auto moves a session to another of the provider's accounts",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: ACCOUNTS_KEY,
            ty: "table[]",
            default: ConfigValue::Unset,
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "The accounts to sign in with, highest priority first",
            ..ConfigField::GLOBAL
        },
    ];

    /// Whether the entry sets nothing beyond `accounts` and `switching`, so it
    /// tunes how Caudra signs in to the slug and neither declares a custom
    /// provider nor changes a built-in one. An empty table counts too.
    pub fn is_accounts_only(&self) -> bool {
        let Self {
            display_name,
            protocol,
            base_url,
            plan,
            api_key,
            default_model,
            discover_models,
            enable_free_models,
            overrides,
            model_defaults,
            purposes,
            models,
            switching: _,
            accounts: _,
        } = self;
        display_name.is_none()
            && protocol.is_none()
            && base_url.is_none()
            && plan.is_none()
            && api_key.is_none()
            && default_model.is_none()
            && !discover_models
            && enable_free_models.is_none()
            && overrides.is_empty()
            && model_defaults.is_none()
            && purposes.is_empty()
            && models.is_empty()
    }

    /// Effective declared settings for `model_id`.
    ///
    /// An exact `models` entry wins field by field over `model_defaults`, so a
    /// provider whose model ids churn keeps its context window and reasoning
    /// options without an entry per id.
    pub fn model_settings(&self, model_id: &str) -> ModelFields {
        let defaults = self.model_defaults.clone().unwrap_or_default();
        match self.models.iter().find(|m| m.id == model_id) {
            Some(declared) => declared.fields.clone().over(&defaults),
            None => defaults,
        }
    }

    pub fn declares(&self, model_id: &str) -> bool {
        self.models.iter().any(|m| m.id == model_id)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProvidersConfig {
    /// Named ahead of the flattened map, so the key never reads as a slug.
    version: ConfigVersion<PROVIDERS_VERSION>,
    /// Named decision endpoints, `[decisions.<name>]`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub decisions: BTreeMap<String, DecisionEndpointDef>,
    /// Named embedding endpoints, `[embeddings.<name>]`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub embeddings: BTreeMap<String, EmbeddingEndpointDef>,
    /// Named image endpoints, `[images.<name>]`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub images: BTreeMap<String, ImageEndpointDef>,
    /// The cross-provider order, `[switching]`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "provider_accounts::deserialize_global_switching"
    )]
    pub switching: Option<GlobalSwitchingDef>,
    #[serde(flatten, deserialize_with = "deserialize_providers")]
    pub providers: HashMap<String, ProviderDef>,
    /// The slugs of `providers` the managing hub defined, never the file.
    #[serde(skip)]
    hub_defined: BTreeSet<String>,
    /// The slugs the managing hub defined that the file defines too, which
    /// refuses the hub's definition and every account the hub lends for it.
    #[serde(skip)]
    hub_refused: BTreeSet<String>,
}

fn deserialize_providers<'de, D>(deserializer: D) -> Result<HashMap<String, ProviderDef>, D::Error>
where
    D: Deserializer<'de>,
{
    deserializer.deserialize_map(ProvidersVisitor)
}

/// A flattened table loses its place in the file, so each error names the
/// provider it came from. Account rules span a provider's entries, so they are
/// checked once it parsed. A slug holding [`ENDPOINT_SEPARATOR`], which older
/// builds took, is skipped with a warning rather than refused, so the file
/// still loads, and its table stays in the file for the user to rename.
struct ProvidersVisitor;

impl<'de> Visitor<'de> for ProvidersVisitor {
    type Value = HashMap<String, ProviderDef>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("provider tables keyed by slug")
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut providers = HashMap::new();
        while let Some(slug) = map.next_key::<String>()? {
            if slug.contains(ENDPOINT_SEPARATOR) {
                map.next_value::<IgnoredAny>()?;
                if SKIPPED_SLUGS
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(slug.clone())
                {
                    tracing::warn!(slug, "{ENDPOINT_SEPARATOR_MESSAGE}");
                }
                continue;
            }
            let def: ProviderDef = map
                .next_value()
                .map_err(|error| A::Error::custom(format!("{slug}: {error}")))?;
            provider_accounts::validate(&slug, &def).map_err(A::Error::custom)?;
            providers.insert(slug, def);
        }
        Ok(providers)
    }
}

struct LastGood {
    config: Option<ProvidersConfig>,
    /// The error already logged, since the file is read on every lookup.
    warned: Option<String>,
}

impl ProvidersConfig {
    /// Read and parse `providers.toml`, with its `{env:NAME}` references
    /// expanded. An edit that breaks the file keeps the last version that
    /// parsed in this process. Before one did, it hard-exits, so a typo in a
    /// purpose or pricing surfaces immediately instead of silently dropping
    /// every provider and starting caudra with an empty registry. The
    /// providers the managing hub defined fill the slugs the file leaves free.
    pub fn load() -> Self {
        let path = providers_file_path(paths::config_dir_path());
        let mut config = Self::load_from(&path, &LAST_GOOD).unwrap_or_else(|error| {
            eprintln!("error: invalid {}: {error}", path.display());
            process::exit(BAD_CONFIG_EXIT_CODE);
        });
        hub_defined::merge_into(&mut config);
        config
    }

    /// Why `providers.toml` as it is now does not parse, which [`Self::load`]
    /// covers by keeping the last version that did.
    pub fn check() -> Result<(), String> {
        let path = providers_file_path(paths::config_dir_path());
        Self::parse_file(&path)
            .map(drop)
            .map_err(|error| format!("{}: {error}", path.display()))
    }

    /// Whether `text`, the providers file at `path` in the latest format, loads.
    pub fn validate(path: &Path, text: &str) -> Result<(), String> {
        interpolation::from_str_deferring::<Self>(text, Lookup::Global(path), DEFERRED_KEYS)
            .map(drop)
            .map_err(|error| error.to_string())
    }

    fn parse_file(path: &Path) -> Result<Self, String> {
        match migration::read(path, &PROVIDERS_FORMAT) {
            Ok(Some(loaded)) => interpolation::from_str_deferring::<ProvidersConfig>(
                &loaded.text,
                Lookup::Global(path),
                DEFERRED_KEYS,
            )
            .map_err(|error| error.to_string()),
            Ok(None) => Ok(Self::default()),
            Err(ReadError::Io { source, .. }) => {
                tracing::warn!(path = %path.display(), error = %source, "cannot read providers.toml");
                Ok(Self::default())
            }
            Err(ReadError::Invalid { source, .. }) => Err(source.to_string()),
        }
    }

    fn load_from(path: &Path, last_good: &Mutex<LastGood>) -> Result<Self, String> {
        let parsed = Self::parse_file(path);
        let mut last_good = last_good.lock().unwrap_or_else(PoisonError::into_inner);
        match parsed {
            Ok(config) => {
                debug!(path = %path.display(), "loaded providers config");
                *last_good = LastGood {
                    config: Some(config.clone()),
                    warned: None,
                };
                Ok(config)
            }
            Err(error) => {
                let config = last_good.config.clone().ok_or_else(|| error.clone())?;
                if last_good.warned.as_ref() != Some(&error) {
                    tracing::warn!(path = %path.display(), %error, "invalid providers.toml, keeping the last valid one");
                    last_good.warned = Some(error);
                }
                Ok(config)
            }
        }
    }

    pub fn get(&self, slug: &str) -> Option<&ProviderDef> {
        self.providers.get(slug)
    }

    /// Whether `slug` is a provider the managing hub defined, which signs
    /// in only with what the hub lends.
    pub fn is_hub_defined(&self, slug: &str) -> bool {
        self.hub_defined.contains(slug)
    }

    /// Whether the managing hub defined `slug` while this machine's own
    /// `providers.toml` defines it too, so nothing the hub lends for it
    /// signs in here.
    pub fn refuses_hub_provider(&self, slug: &str) -> bool {
        self.hub_refused.contains(slug)
    }

    /// Whether `slug` has an entry that declares or changes a provider, as
    /// opposed to one that only lists its accounts.
    pub fn defines_provider(&self, slug: &str) -> bool {
        self.get(slug).is_some_and(|def| !def.is_accounts_only())
    }

    pub fn upsert(&mut self, slug: String, def: ProviderDef) {
        self.providers.insert(slug, def);
    }

    /// The providers Auto moves a conversation across, empty when it keeps
    /// every conversation on its provider.
    pub fn provider_order(&self) -> &[String] {
        self.switching
            .as_ref()
            .map_or(&[], |switching| switching.providers.as_slice())
    }
}

#[derive(Debug, Error)]
pub enum ProvidersFileError {
    #[error("read {}: {source}", path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("invalid {}: {source}", path.display())]
    Invalid {
        path: PathBuf,
        #[source]
        source: Box<ProvidersParseError>,
    },
    #[error(transparent)]
    File(#[from] AtomicFileError),
    #[error(transparent)]
    Format(#[from] MigrationError),
    #[error("render {PROVIDERS_FILE}: {0}")]
    Render(#[from] toml::ser::Error),
    #[error("{PROVIDERS_FILE}: {0}")]
    ProviderAccounts(#[from] ProviderAccountsConfigError),
    #[error("[{table}.{name}] in {PROVIDERS_FILE}: {source}")]
    Reference {
        table: &'static str,
        name: String,
        #[source]
        source: Box<ConfigTextError>,
    },
}

impl ProvidersFileError {
    /// What went wrong by kind alone, for a log line: a parse error quotes
    /// the line it failed on, which can hold a key or a URL with one.
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Read { .. } => "unreadable",
            Self::Invalid { .. } => "invalid",
            Self::File(_) => "file",
            Self::Format(_) => "format",
            Self::Render(_) => "render",
            Self::ProviderAccounts(_) => "provider_accounts",
            Self::Reference { .. } => "reference",
        }
    }

    /// The file the error is about.
    pub fn path(&self) -> PathBuf {
        match self {
            Self::Read { path, .. } | Self::Invalid { path, .. } => path.clone(),
            _ => providers_file_path(paths::config_dir_path()),
        }
    }

    /// The file and [`Self::kind`], all a log line or an answer may say.
    pub fn redacted(&self) -> String {
        format!("{}: {}", self.path().display(), self.kind())
    }
}

#[derive(Debug, Error)]
pub enum ProvidersParseError {
    #[error(transparent)]
    Config(#[from] TomlError),
    #[error(transparent)]
    Document(#[from] toml_edit::TomlError),
    #[error(transparent)]
    Format(#[from] MigrationError),
}

/// `providers.toml` as written, `{env:NAME}` references and comments included,
/// for the commands that change it. Saving what [`ProvidersConfig::load`]
/// returned would write every expanded secret into the file. Each edit
/// replaces only the table it names.
#[derive(Debug, Default, Clone)]
pub struct ProvidersFile {
    document: DocumentMut,
    config: ProvidersConfig,
    /// What the file held when [`Self::load`] read it, which a save needs it
    /// to hold still, so a concurrent edit is never lost. `None` for one
    /// built in memory, which saves over whatever the file holds.
    revision: Option<FileRevision>,
}

impl ProvidersFile {
    /// A file that cannot be read is an error rather than an empty one, since
    /// saving after that would drop every provider in it.
    pub fn load() -> Result<Self, ProvidersFileError> {
        Self::load_from(providers_file_path(paths::config_dir_path()))
    }

    fn load_from(path: PathBuf) -> Result<Self, ProvidersFileError> {
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Ok(Self {
                    revision: Some(atomic_file::revision_of(None)),
                    ..Self::default()
                });
            }
            Err(source) => return Err(ProvidersFileError::Read { path, source }),
        };
        let revision = atomic_file::revision_of(Some(&bytes));
        let content = String::from_utf8(bytes).map_err(|error| ProvidersFileError::Read {
            path: path.clone(),
            source: io::Error::new(ErrorKind::InvalidData, error),
        })?;
        let file = Self::parse(&content).map_err(|source| ProvidersFileError::Invalid {
            path,
            source: Box::new(source),
        })?;
        Ok(Self {
            revision: Some(revision),
            ..file
        })
    }

    /// Refuses to replace a file still waiting for its format upgrade, which the save would
    /// upgrade with neither a backup nor notes, and one another edit changed since
    /// [`Self::load`] read it, with [`AtomicFileError::Conflict`].
    pub fn save(&mut self) -> Result<(), ProvidersFileError> {
        self.save_with(Locking::BestEffort)
    }

    /// [`Self::save`], refused under [`Locking::Required`] where the file
    /// system takes no lock, for an edit another machine asked for.
    pub fn save_with(&mut self, locking: Locking) -> Result<(), ProvidersFileError> {
        self.save_to(
            &providers_file_path(paths::config_dir()),
            &PROVIDERS_FORMAT,
            locking,
        )
    }

    fn save_to(
        &mut self,
        path: &Path,
        format: &ConfigFormat,
        locking: Locking,
    ) -> Result<(), ProvidersFileError> {
        let on_disk = atomic_file::read(path)?;
        if let Some(bytes) = &on_disk {
            let document = String::from_utf8_lossy(bytes).parse().map_err(
                |source: toml_edit::TomlError| ProvidersFileError::Invalid {
                    path: path.to_path_buf(),
                    source: Box::new(source.into()),
                },
            )?;
            migration::ensure_current(&document, format)?;
        }
        self.declare_version(format);
        let expected = self
            .revision
            .clone()
            .unwrap_or_else(|| atomic_file::revision_of(on_disk.as_deref()));
        let saved = atomic_file::commit(path, &expected, self.render().as_bytes(), locking)?;
        self.revision = Some(saved);
        debug!(path = %path.display(), "saved providers config");
        Ok(())
    }

    /// Writes `format`'s latest version first in a document that names none.
    fn declare_version(&mut self, format: &ConfigFormat) {
        if self.document.contains_key(CONFIG_VERSION_KEY) {
            return;
        }
        self.document.insert(
            CONFIG_VERSION_KEY,
            Item::Value(i64::from(format.latest).into()),
        );
        self.document.sort_values_by(|key, _, other, _| {
            (key.get() != CONFIG_VERSION_KEY).cmp(&(other.get() != CONFIG_VERSION_KEY))
        });
    }

    /// Puts back `earlier`, this file as loaded before an edit saved over it,
    /// for a change that failed after that save. Refused with
    /// [`AtomicFileError::Conflict`] once another edit changed the file since.
    pub fn restore_with(
        &mut self,
        earlier: &Self,
        locking: Locking,
    ) -> Result<(), ProvidersFileError> {
        let path = providers_file_path(paths::config_dir());
        let expected = self.revision.clone().unwrap_or(FileRevision::Missing);
        let restored = atomic_file::commit(&path, &expected, earlier.render().as_bytes(), locking)?;
        *self = Self {
            revision: Some(restored),
            ..earlier.clone()
        };
        Ok(())
    }

    /// Edits land in the upgraded document, so a save writes the latest shape.
    fn parse(text: &str) -> Result<Self, ProvidersParseError> {
        let loaded = migration::upgrade_text(text.to_owned(), &PROVIDERS_FORMAT)?;
        Ok(Self {
            config: toml::from_str(&loaded.text)?,
            document: loaded.text.parse()?,
            revision: None,
        })
    }

    fn render(&self) -> String {
        self.document.to_string()
    }

    /// What the file held when it was loaded or last saved, `None` for one
    /// built in memory.
    pub fn revision(&self) -> Option<&FileRevision> {
        self.revision.as_ref()
    }

    pub fn get(&self, slug: &str) -> Option<&ProviderDef> {
        self.config.get(slug)
    }

    /// Every provider as the file writes it, with no reference expanded.
    pub fn written(&self) -> &ProvidersConfig {
        &self.config
    }

    /// Every provider and endpoint with its `{env:}` and `{file:}`
    /// references expanded, as [`ProvidersConfig::load`] reads them, for
    /// working out where an address leads. Never for writing back.
    pub fn resolved(&self) -> Result<ProvidersConfig, ConfigTextError> {
        let path = providers_file_path(paths::config_dir_path());
        interpolation::from_str_deferring(&self.render(), Lookup::Global(&path), DEFERRED_KEYS)
    }

    /// Puts back what `previous`, an earlier copy of this file, held, so the
    /// next save undoes a save since while it still checks the file holds
    /// what that save wrote.
    pub fn restore(&mut self, previous: Self) {
        self.document = previous.document;
        self.config = previous.config;
    }

    /// `name`'s endpoint with its `{env:}` and `{file:}` references
    /// expanded, for using it. The file keeps them as written, so an edit
    /// never writes a secret back. `None` when it has no such endpoint.
    pub fn expanded<T: EndpointTable>(&self, name: &str) -> Result<Option<T>, ProvidersFileError> {
        if !T::entries(&self.config).contains_key(name) {
            return Ok(None);
        }
        let path = providers_file_path(paths::config_dir_path());
        interpolation::table_from_str(
            &self.render(),
            &[T::TABLE, name],
            Lookup::Global(&path),
            DEFERRED_KEYS,
        )
        .map_err(|source| ProvidersFileError::Reference {
            table: T::TABLE,
            name: name.to_owned(),
            source: Box::new(source),
        })
    }

    pub fn provider_order(&self) -> &[String] {
        self.config.provider_order()
    }

    pub fn upsert(&mut self, slug: String, def: ProviderDef) -> Result<(), ProvidersFileError> {
        merge_item(
            self.document.as_table_mut(),
            &slug,
            rendered(self.config.get(&slug))?.as_ref(),
            &Item::Table(to_table(&def)?),
        );
        self.config.upsert(slug, def);
        Ok(())
    }

    pub fn remove(&mut self, slug: &str) -> bool {
        self.document.remove(slug);
        self.config.providers.remove(slug).is_some()
    }

    pub fn endpoints<T: EndpointTable>(&self) -> &BTreeMap<String, T> {
        T::entries(&self.config)
    }

    pub fn upsert_endpoint<T: EndpointTable>(
        &mut self,
        name: &str,
        def: &T,
    ) -> Result<(), ProvidersFileError> {
        let previous = rendered(T::entries(&self.config).get(name))?;
        let desired = Item::Table(to_table(def)?);
        let table = self
            .document
            .entry(T::TABLE)
            .or_insert_with(|| {
                let mut table = Table::new();
                table.set_implicit(true);
                Item::Table(table)
            })
            .as_table_like_mut()
            .ok_or_else(|| toml::ser::Error::custom(format!("`{}` must be a table", T::TABLE)))?;
        merge_item(table, name, previous.as_ref(), &desired);
        T::entries_mut(&mut self.config).insert(name.into(), def.clone());
        Ok(())
    }

    pub fn remove_endpoint<T: EndpointTable>(&mut self, name: &str) -> bool {
        if let Some(table) = self
            .document
            .get_mut(T::TABLE)
            .and_then(Item::as_table_like_mut)
        {
            table.remove(name);
            if table.is_empty() {
                self.document.remove(T::TABLE);
            }
        }
        T::entries_mut(&mut self.config).remove(name).is_some()
    }
}

/// A `providers.toml` table of named endpoints, such as `[decisions.<name>]`,
/// which [`ProvidersFile`] edits one entry at a time.
pub trait EndpointTable: Serialize + DeserializeOwned + Clone {
    const TABLE: &'static str;

    fn entries(config: &ProvidersConfig) -> &BTreeMap<String, Self>;

    fn entries_mut(config: &mut ProvidersConfig) -> &mut BTreeMap<String, Self>;

    fn destination(&self) -> Destination<'_>;

    fn api_key(&self) -> Option<&ApiKeySetting>;

    fn set_api_key(&mut self, key: Option<ApiKeySetting>);

    /// The variable its key falls back to: that of the preset whose server
    /// it reaches, if any.
    fn fallback_env(&self) -> Option<&'static str>;

    /// Whether the endpoint sends an account sign-in and never takes a key.
    fn signs_in(&self) -> bool {
        false
    }

    /// The variable a key may come from: the one its `api_key` names, else
    /// the fallback, which `api_key = ""` and a key written out leave unread.
    fn key_env(&self) -> Option<&str> {
        match self.api_key() {
            None | Some(ApiKeySetting::Reference(_)) => self
                .api_key()
                .and_then(ApiKeySetting::env_name)
                .or(self.fallback_env()),
            Some(ApiKeySetting::Literal(_) | ApiKeySetting::Disabled) => None,
        }
    }

    /// Whether it takes a key, so going without one is a problem: an
    /// `api_key` other than `""`, or a fallback that applies.
    fn expects_key(&self) -> bool {
        named_endpoint::expects_key(self.api_key(), self.fallback_env())
    }

    /// See [`named_endpoint::key_origin`].
    fn key_origin(&self) -> Option<KeyOrigin<'_>> {
        named_endpoint::key_origin(self.api_key(), self.fallback_env())
    }
}

impl EndpointTable for DecisionEndpointDef {
    const TABLE: &'static str = DECISIONS_TABLE;

    fn entries(config: &ProvidersConfig) -> &BTreeMap<String, Self> {
        &config.decisions
    }

    fn entries_mut(config: &mut ProvidersConfig) -> &mut BTreeMap<String, Self> {
        &mut config.decisions
    }

    fn destination(&self) -> Destination<'_> {
        Destination {
            protocol: self.protocol.as_str(),
            base_url: &self.base_url,
        }
    }

    fn api_key(&self) -> Option<&ApiKeySetting> {
        self.api_key.as_ref()
    }

    fn set_api_key(&mut self, key: Option<ApiKeySetting>) {
        self.api_key = key;
    }

    fn fallback_env(&self) -> Option<&'static str> {
        DecisionPreset::serving(&self.protocol, &self.base_url)?.fallback_env
    }

    fn signs_in(&self) -> bool {
        self.protocol == DecisionProtocol::Copilot
    }
}

impl EndpointTable for EmbeddingEndpointDef {
    const TABLE: &'static str = EMBEDDINGS_TABLE;

    fn entries(config: &ProvidersConfig) -> &BTreeMap<String, Self> {
        &config.embeddings
    }

    fn entries_mut(config: &mut ProvidersConfig) -> &mut BTreeMap<String, Self> {
        &mut config.embeddings
    }

    fn destination(&self) -> Destination<'_> {
        Destination {
            protocol: self.protocol.as_str(),
            base_url: &self.base_url,
        }
    }

    fn api_key(&self) -> Option<&ApiKeySetting> {
        self.api_key.as_ref()
    }

    fn set_api_key(&mut self, key: Option<ApiKeySetting>) {
        self.api_key = key;
    }

    fn fallback_env(&self) -> Option<&'static str> {
        EmbeddingPreset::serving(self.protocol, &self.base_url)?.fallback_env
    }
}

/// Version 2 reserves `embeddings` for embedding endpoints. Version 1 read
/// that key as a custom provider, which this upgrade refuses to guess about.
fn upgrade_from_1(upgrade: &mut Upgrade<'_>) -> Result<(), MigrationError> {
    if upgrade.document().contains_key(EMBEDDINGS_TABLE) {
        return Err(MigrationError::Refused {
            file: PROVIDERS_FILE,
            reason: EMBEDDINGS_PROVIDER_REFUSED,
        });
    }
    Ok(())
}

/// Version 3 lets an account entry say `lend_only`, which a build that reads
/// version 2 refuses as an unknown key. A version 2 file holds none, so only
/// its version changes.
fn upgrade_from_2(_: &mut Upgrade<'_>) -> Result<(), MigrationError> {
    Ok(())
}

/// Version 4 called a provider's `accounts` its `credentials`, which version 5
/// undoes, so a version 3 file, which still says `accounts`, keeps them.
fn upgrade_from_3(_: &mut Upgrade<'_>) -> Result<(), MigrationError> {
    Ok(())
}

/// Version 5 calls a provider's `credentials` its `accounts` again. Only
/// provider tables hold them: a decision or embedding endpoint may be named
/// `credentials`.
fn upgrade_from_4(upgrade: &mut Upgrade<'_>) -> Result<(), MigrationError> {
    let slugs: Vec<String> = upgrade
        .document()
        .iter()
        .filter(|(key, item)| item.is_table_like() && !RESERVED_KEYS.contains(key))
        .map(|(slug, _)| slug.to_owned())
        .collect();
    for slug in slugs {
        upgrade.rename_key(&[slug.as_str()], CREDENTIALS_KEY, ACCOUNTS_KEY)?;
    }
    Ok(())
}

/// What the file held for an entry before an edit, as serde renders it.
fn rendered(previous: Option<&impl Serialize>) -> Result<Option<Item>, toml::ser::Error> {
    previous
        .map(|previous| to_table(previous).map(Item::Table))
        .transpose()
}

/// The global `providers.toml`, which an [`ApiKeySetting`] reference resolves
/// against.
pub fn global_providers_path() -> PathBuf {
    providers_file_path(paths::config_dir_path())
}

fn providers_file_path(directory: Result<PathBuf, io::Error>) -> PathBuf {
    directory
        .unwrap_or_else(|_| PathBuf::from("."))
        .join(PROVIDERS_FILE)
}

pub fn builtin_provider(slug: &str) -> Option<&'static BuiltInProvider> {
    inventory::iter::<BuiltInProvider>()
        .into_iter()
        .find(|p| p.slug == slug)
}

/// In display-name order, so lists of providers do not change with the order
/// the binary happened to link them in.
pub fn all_builtins() -> Vec<&'static BuiltInProvider> {
    let mut builtins: Vec<_> = inventory::iter::<BuiltInProvider>().collect();
    builtins.sort_by_cached_key(|provider| provider.display_name.to_lowercase());
    builtins
}

/// The variable a provider reads a key from: the one a whole
/// `api_key = "{env:NAME}"` names, else the fallback, which its pool reads
/// after any other `api_key`. `None` when `api_key = ""` turns it off.
pub fn provider_key_env(slug: &str, def: Option<&ProviderDef>) -> Option<String> {
    let api_key = def.and_then(|def| def.api_key.as_ref());
    if api_key.is_some_and(ApiKeySetting::is_disabled) {
        return None;
    }
    if let Some(name) = api_key.and_then(ApiKeySetting::env_name) {
        return Some(name.to_owned());
    }
    match builtin_provider(slug) {
        Some(builtin) => Some(builtin.default_api_key_env.to_owned()).filter(|env| !env.is_empty()),
        None => Some(custom_api_key_env(slug)),
    }
}

/// The `<SLUG>_BASE_URL` env var name (e.g. `anthropic` -> `ANTHROPIC_BASE_URL`,
/// `my-proxy` -> `MY_PROXY_BASE_URL`). Ollama and llama.cpp never read it, they
/// take `OLLAMA_HOST` and `LLAMA_CPP_HOST`.
pub fn base_url_env_var(slug: &str) -> String {
    format!("{}_BASE_URL", slug.to_uppercase().replace('-', "_"))
}

/// The `<SLUG>_BASE_URL` override, or `None` when unset or empty.
pub fn base_url_override(slug: &str) -> Option<String> {
    std::env::var(base_url_env_var(slug))
        .ok()
        .filter(|url| !url.is_empty())
}

/// Env override then `providers.toml`, without the built-in default. Callers
/// that already carry a default (the openai-compat layer, whose static default
/// can be more specific than the inventory one) use this.
pub fn configured_base_url(slug: &str, def: Option<&ProviderDef>) -> Option<String> {
    if let Some(url) = base_url_override(slug) {
        return Some(url);
    }
    let def = def?;
    if let Some(url) = &def.base_url {
        return Some(url.clone());
    }
    let plan_name = def.plan.as_ref()?;
    builtin_provider(slug)?
        .plans?
        .iter()
        .find(|(key, _)| key == plan_name)
        .map(|(_, plan)| plan.base_url.to_string())
}

pub fn resolve_base_url(slug: &str, def: Option<&ProviderDef>) -> Option<String> {
    configured_base_url(slug, def)
        .or_else(|| builtin_provider(slug).map(|b| b.default_base_url.to_string()))
}

/// Fields a `providers.toml` entry sets that a built-in slug ignores, because
/// built-ins keep their compiled protocol, model catalog and auth wiring.
/// Model keys count when `model_defaults` or any `models` entry sets them.
/// Callers decide what counts as built-in (the inventory misses the `opencode`
/// slugs) and when to report it.
pub fn ignored_builtin_fields(slug: &str, def: &ProviderDef) -> Vec<&'static str> {
    let [protocol, discover_models, enable_free_models] = BUILTIN_IGNORED_FIELDS;
    let provider_fields = [
        (protocol, def.protocol.is_some()),
        (discover_models, def.discover_models),
        (
            enable_free_models,
            def.enable_free_models.is_some() && slug != OPENCODE_SLUG,
        ),
    ]
    .into_iter()
    .filter_map(|(field, set)| set.then_some(field));
    let declared: HashSet<String> = def
        .model_defaults
        .iter()
        .chain(def.models.iter().map(|model| &model.fields))
        .flat_map(ModelFields::declared_keys)
        .collect();
    let model_fields = ModelFields::FIELDS
        .iter()
        .map(|field| field.name)
        .filter(|name| !BUILTIN_MODEL_FIELDS.contains(name) && declared.contains(*name));
    provider_fields.chain(model_fields).collect()
}

pub fn resolve_protocol(slug: &str, def: Option<&ProviderDef>) -> Option<Protocol> {
    if let Some(d) = def
        && let Some(p) = &d.protocol
    {
        return Some(*p);
    }
    builtin_provider(slug).map(|b| b.protocol)
}

pub fn resolve_display_name(slug: &str, def: Option<&ProviderDef>) -> String {
    if let Some(d) = def
        && let Some(name) = &d.display_name
    {
        return name.clone();
    }
    builtin_provider(slug)
        .map(|b| b.display_name.to_string())
        .unwrap_or_else(|| slug.to_string())
}

pub fn resolve_default_model(slug: &str, def: Option<&ProviderDef>) -> Option<String> {
    if let Some(d) = def {
        if let Some(m) = &d.default_model {
            return Some(m.clone());
        }
        if let Some(plan_name) = &d.plan
            && let Some(builtin) = builtin_provider(slug)
            && let Some(plans) = builtin.plans
        {
            for (key, plan) in plans {
                if key == plan_name
                    && let Some(m) = &plan.default_model
                {
                    return Some(m.to_string());
                }
            }
        }
    }
    builtin_provider(slug).map(|b| b.default_model.to_string())
}

pub fn resolve_login_url(slug: &str, plan: Option<&str>) -> Option<String> {
    if let Some(plan_name) = plan
        && let Some(builtin) = builtin_provider(slug)
        && let Some(plans) = builtin.plans
    {
        for (key, plan) in plans {
            if *key == plan_name
                && let Some(url) = plan.login_url
            {
                return Some(url.to_string());
            }
        }
    }
    builtin_provider(slug).and_then(|b| b.login_url.map(|u| u.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config_version::ConfigVersionError;
    use crate::decisions::DECISION_PRESETS;
    use crate::embeddings::{EMBEDDING_PRESETS, EmbeddingPreset};
    use test_case::test_case;

    const UNKNOWN_PURPOSE: &str = "unknown variant `compaction`";
    const DECLARED_LEVELS_TOML: &str = r#"
[local]
protocol = "openai"
base_url = "http://127.0.0.1:8080/v1"
discover_models = true

[[local.models]]
id = "qwen3.8-27b"
context_window = 229376
max_output_tokens = 32768

[[local.models.reasoning_options]]
type = "effort"
values = ["none", "low", "medium", "xhigh"]
"#;

    const DECLARED_WINS: &str =
        "a level declared in providers.toml is the only description this model has";

    const ABSENT_MEANS_INHERIT: &str =
        "an absent field must inherit the provider default, not reset it";

    const DEFAULTS_TOML: &str = r#"
[local]
protocol = "openai"

[local.purposes]
fast = ["small", "small-draft"]
best = "qwen3.8-27b-lora"

[local.model_defaults]
context_window = 229376
max_output_tokens = 32768
supports_cache_breakpoints = true
reasoning_options = []

[[local.models]]
id = "qwen3.8-27b-lora"

[[local.models]]
id = "small"
context_window = 8192
"#;

    /// What the loader parses: the text upgraded to the latest format first.
    pub(super) fn parse_config(text: &str) -> Result<ProvidersConfig, TomlError> {
        let loaded = migration::upgrade_text(text.to_owned(), &PROVIDERS_FORMAT).unwrap();
        toml::from_str(&loaded.text)
    }

    macro_rules! submit_named {
        ($slug:literal, $name:literal) => {
            inventory::submit!(BuiltInProvider {
                slug: $slug,
                display_name: $name,
                protocol: Protocol::Openai,
                default_base_url: "",
                default_api_key_env: "",
                default_model: "",
                plans: None,
                login_url: None,
                needs_url: false,
            });
        };
    }

    submit_named!("order-test-zeta", "zeta");
    submit_named!("order-test-alpha", "Alpha");
    submit_named!("order-test-beta", "beta");

    #[test]
    fn builtins_come_in_display_name_order_whatever_the_link_order() {
        let names: Vec<_> = all_builtins()
            .into_iter()
            .map(|provider| provider.display_name)
            .collect();

        assert_eq!(names, ["Alpha", "beta", "zeta"]);
    }

    #[test_case("qwen3.8-27b-lora", Some(229_376) ; "exact_entry_inherits_what_it_omits")]
    #[test_case("small", Some(8_192) ; "exact_entry_overrides_field_by_field")]
    #[test_case("never-declared", Some(229_376) ; "discovered_model_gets_defaults")]
    fn model_defaults_apply_unless_an_exact_entry_overrides(model_id: &str, window: Option<u32>) {
        let parsed: ProvidersConfig = parse_config(DEFAULTS_TOML).unwrap();
        let settings = parsed.get("local").unwrap().model_settings(model_id);

        assert_eq!(settings.context_window, window, "{ABSENT_MEANS_INHERIT}");
        assert_eq!(settings.max_output_tokens, Some(32_768));
        assert_eq!(settings.supports_cache_breakpoints, Some(true));
    }

    #[test_case(ModelPurpose::Fast, "small" ; "list_prefers_its_first_entry")]
    #[test_case(ModelPurpose::Best, "qwen3.8-27b-lora" ; "bare_string_is_still_accepted")]
    fn declared_purposes_bind_a_model_id(purpose: ModelPurpose, expected: &str) {
        let parsed: ProvidersConfig = parse_config(DEFAULTS_TOML).unwrap();
        let def = parsed.get("local").unwrap();

        assert_eq!(
            def.purposes
                .get(&purpose)
                .and_then(PurposeModels::preferred),
            Some(expected)
        );
    }

    /// Every declared entry serves the purpose, not just the one that wins the
    /// slot, and each covers its whole family: a server that loads a dozen
    /// fine-tunes of one base must not need a dozen config lines.
    #[test_case("small", true ; "exact_entry")]
    #[test_case("small-draft", true ; "later_entry_still_counts")]
    #[test_case("small-v2-experimental", true ; "variant_matches_by_prefix")]
    #[test_case("qwen3.8-27b-lora", false ; "another_purposes_model_does_not")]
    #[test_case("tiny", false ; "unrelated_id_does_not")]
    fn declared_entries_cover_their_family(model_id: &str, expected: bool) {
        let parsed: ProvidersConfig = parse_config(DEFAULTS_TOML).unwrap();
        let fast = parsed
            .get("local")
            .unwrap()
            .purposes
            .get(&ModelPurpose::Fast)
            .unwrap();

        assert_eq!(fast.matches(model_id), expected);
    }

    #[test]
    fn undeclared_purposes_stay_absent_rather_than_defaulting() {
        let parsed: ProvidersConfig = parse_config(DEFAULTS_TOML).unwrap();
        let def = parsed.get("local").unwrap();

        assert_eq!(def.purposes.get(&ModelPurpose::Plan), None);
        assert_eq!(def.purposes.get(&ModelPurpose::Title), None);
    }

    /// `models` and `model_defaults` both flatten, and caudra rewrites this
    /// file on upsert, so a shape that parses but cannot be re-serialized would
    /// corrupt the user's config on the next write.
    #[test]
    #[expect(clippy::disallowed_methods, reason = "checks what serde renders")]
    fn defaults_and_models_survive_a_serialize_roundtrip() {
        let parsed: ProvidersConfig = parse_config(DEFAULTS_TOML).unwrap();
        let rewritten = toml::to_string_pretty(&parsed).unwrap();
        let reparsed: ProvidersConfig = parse_config(&rewritten).unwrap();

        let local = reparsed.get("local").unwrap();
        let settings = local.model_settings("small");
        assert_eq!(settings.context_window, Some(8_192));
        assert_eq!(settings.max_output_tokens, Some(32_768));
        assert_eq!(
            local
                .purposes
                .get(&ModelPurpose::Fast)
                .map(|models| models.iter().collect::<Vec<_>>()),
            Some(vec!["small", "small-draft"]),
            "a declared list must survive the rewrite caudra does on upsert"
        );
    }

    /// An empty list is a real declaration ("this endpoint takes no reasoning
    /// controls"), not an absent one, so it must survive the merge.
    #[test]
    fn empty_default_reasoning_options_are_declared_not_missing() {
        let parsed: ProvidersConfig = parse_config(DEFAULTS_TOML).unwrap();
        let settings = parsed
            .get("local")
            .unwrap()
            .model_settings("never-declared");

        assert!(settings.reasoning_options.expect(DECLARED_WINS).is_empty());
    }

    #[test]
    fn model_def_reads_declared_reasoning_options() {
        let parsed: ProvidersConfig = parse_config(DECLARED_LEVELS_TOML).unwrap();
        let model = &parsed.get("local").unwrap().models[0];

        assert_eq!(model.id, "qwen3.8-27b");
        assert_eq!(model.fields.context_window, Some(229_376));
        assert_eq!(model.fields.max_output_tokens, Some(32_768));
        let options = model.fields.reasoning_options.clone().expect(DECLARED_WINS);
        assert_eq!(
            options.efforts(),
            ["none", "low", "medium", "xhigh"],
            "{DECLARED_WINS}"
        );
        assert!(
            options.can_disable(),
            "a declared none is how off is spelled"
        );
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "checks what serde renders")]
    fn provider_def_roundtrip() {
        let mut config = ProvidersConfig::default();
        config.upsert(
            "my-provider".into(),
            ProviderDef {
                protocol: Some(Protocol::Openai),
                base_url: Some("https://api.example.com/v1".into()),
                api_key: Some(ApiKeySetting::env("MY_API_KEY")),
                discover_models: true,
                enable_free_models: Some(false),
                ..Default::default()
            },
        );
        let toml_str = toml::to_string_pretty(&config).unwrap();
        let parsed: ProvidersConfig = parse_config(&toml_str).unwrap();
        assert_eq!(
            parsed.get("my-provider").unwrap().protocol,
            Some(Protocol::Openai)
        );
        assert_eq!(
            parsed.get("my-provider").unwrap().base_url,
            Some("https://api.example.com/v1".into())
        );
        assert_eq!(
            parsed.get("my-provider").unwrap().enable_free_models,
            Some(false)
        );
    }

    const EMPTY_PROVIDER_DEF_TOML: &str = "";

    #[test]
    fn provider_def_enable_free_models_defaults_none() {
        let def: ProviderDef = toml::from_str(EMPTY_PROVIDER_DEF_TOML).unwrap();
        assert_eq!(def.enable_free_models, None);
    }

    const UNKNOWN_PURPOSE_TOML: &str = r#"[local.purposes]
compaction = "x"
"#;

    #[test]
    fn config_rejects_an_unknown_purpose() {
        let error = parse_config(UNKNOWN_PURPOSE_TOML).unwrap_err();
        assert!(error.to_string().contains(UNKNOWN_PURPOSE), "{error}");
    }

    const NON_CLASS_PURPOSE: &str = "cannot classify provider models; expected fast or best";
    const EMPTY_PURPOSE_MODELS: &str = "must declare at least one model prefix";
    const EMPTY_PURPOSE_PREFIX: &str = "must not be empty or whitespace-only";
    const DUPLICATE_PURPOSE_PREFIX: &str = "cannot be assigned to both fast and best";

    #[test_case("chat" ; "chat")]
    #[test_case("plan" ; "plan")]
    #[test_case("subagent" ; "subagent")]
    #[test_case("compact" ; "compact")]
    #[test_case("title" ; "title")]
    #[test_case("goal" ; "goal")]
    fn provider_purposes_reject_workload_keys(purpose: &str) {
        let input = format!("[local.purposes]\n{purpose} = \"model\"\n");
        let error = parse_config(&input).unwrap_err();

        assert!(error.to_string().contains(NON_CLASS_PURPOSE), "{error}");
    }

    #[test_case("fast = []", EMPTY_PURPOSE_MODELS ; "empty_list")]
    #[test_case("fast = \"\"", EMPTY_PURPOSE_PREFIX ; "empty_string")]
    #[test_case("fast = \"   \"", EMPTY_PURPOSE_PREFIX ; "whitespace_string")]
    #[test_case("fast = [\"small\", \"\\t\"]", EMPTY_PURPOSE_PREFIX ; "whitespace_list_entry")]
    fn provider_purposes_reject_empty_model_prefixes(declaration: &str, expected: &str) {
        let input = format!("[local.purposes]\n{declaration}\n");
        let error = parse_config(&input).unwrap_err();

        assert!(error.to_string().contains(expected), "{error}");
    }

    #[test]
    fn provider_purposes_reject_the_same_prefix_in_both_lanes() {
        let input = r#"
[local.purposes]
fast = ["shared", "small"]
best = ["large", "shared"]
"#;
        let error = parse_config(input).unwrap_err();

        assert!(
            error.to_string().contains(DUPLICATE_PURPOSE_PREFIX),
            "{error}"
        );
    }

    #[test]
    fn provider_purposes_allow_distinct_overlapping_prefixes() {
        let input = r#"
[local.purposes]
fast = "gpt-4"
best = "gpt-4.1"
"#;

        assert!(parse_config(input).is_ok());
    }

    #[test_case("\"model\"", false ; "one")]
    #[test_case("[\"model\"]", true ; "singleton_many")]
    #[test_case("[\"model\", \"other\"]", true ; "many")]
    fn purpose_models_preserve_their_one_or_many_shape(value: &str, expected_array: bool) {
        let input = format!("[local.purposes]\nfast = {value}\n");
        let parsed: ProvidersConfig = parse_config(&input).unwrap();
        #[expect(clippy::disallowed_methods, reason = "checks what serde renders")]
        let rewritten = toml::to_string_pretty(&parsed).unwrap();
        let rewritten_value: toml::Value = toml::from_str(&rewritten).unwrap();
        let fast = &rewritten_value["local"]["purposes"]["fast"];

        assert_eq!(fast.is_array(), expected_array, "{rewritten}");
        let reparsed: ProvidersConfig = parse_config(&rewritten).unwrap();
        assert_eq!(
            reparsed.get("local").unwrap().purposes[&ModelPurpose::Fast],
            parsed.get("local").unwrap().purposes[&ModelPurpose::Fast]
        );
    }

    #[test]
    fn purpose_models_validate_without_trimming_model_ids() {
        let input = "[local.purposes]\nfast = \" model \"\n";
        let parsed: ProvidersConfig = parse_config(input).unwrap();

        assert_eq!(
            parsed.get("local").unwrap().purposes[&ModelPurpose::Fast].preferred(),
            Some(" model ")
        );
    }

    #[test_case("chat", ModelPurpose::Chat ; "chat")]
    #[test_case("plan", ModelPurpose::Plan ; "plan")]
    #[test_case("subagent", ModelPurpose::Subagent ; "subagent")]
    #[test_case("compact", ModelPurpose::Compact ; "compact")]
    #[test_case("title", ModelPurpose::Title ; "title")]
    #[test_case("goal", ModelPurpose::Goal ; "goal")]
    #[test_case("extract", ModelPurpose::Extract ; "extract")]
    #[test_case("memory", ModelPurpose::Memory ; "memory")]
    #[test_case("learn", ModelPurpose::Learn ; "learn")]
    #[test_case("dream", ModelPurpose::Dream ; "dream")]
    #[test_case("autopilot", ModelPurpose::Autopilot ; "autopilot")]
    #[test_case("browser", ModelPurpose::Browser ; "browser")]
    #[test_case("fast", ModelPurpose::Fast ; "fast")]
    #[test_case("best", ModelPurpose::Best ; "best")]
    fn purpose_parses_and_renders_the_same_name(input: &str, expected: ModelPurpose) {
        assert_eq!(input.parse::<ModelPurpose>().unwrap(), expected);
        assert_eq!(expected.to_string(), input);
    }

    #[test]
    fn purpose_sets_keep_routing_order() {
        assert_eq!(
            ModelPurpose::ALL,
            [
                ModelPurpose::Chat,
                ModelPurpose::Plan,
                ModelPurpose::Subagent,
                ModelPurpose::Compact,
                ModelPurpose::Title,
                ModelPurpose::Goal,
                ModelPurpose::Extract,
                ModelPurpose::Memory,
                ModelPurpose::Learn,
                ModelPurpose::Dream,
                ModelPurpose::Autopilot,
                ModelPurpose::Browser,
                ModelPurpose::Fast,
                ModelPurpose::Best,
            ]
        );
        assert_eq!(
            ModelPurpose::CLASSES,
            [ModelPurpose::Fast, ModelPurpose::Best]
        );
        assert_eq!(
            ModelPurpose::TARGETS,
            [
                ModelPurpose::Chat,
                ModelPurpose::Plan,
                ModelPurpose::Fast,
                ModelPurpose::Best,
            ]
        );
    }

    #[test]
    fn purpose_from_str_rejects_an_unknown_name() {
        assert!("weak".parse::<ModelPurpose>().is_err());
    }

    #[test_case("anthropic", None => Some("ANTHROPIC_API_KEY".to_string()); "builtin_default")]
    #[test_case("my-custom", None => Some("MY_CUSTOM_API_KEY".to_string()); "custom_default")]
    #[test_case("my-custom", Some("{env:OWN_KEY}") => Some("OWN_KEY".to_string()); "named_variable")]
    #[test_case("my-custom", Some("sk-{env:OWN_KEY}") => Some("MY_CUSTOM_API_KEY".to_string()); "partial_reference_falls_back")]
    #[test_case("my-custom", Some("sk-literal") => Some("MY_CUSTOM_API_KEY".to_string()); "written_key_falls_back")]
    #[test_case("my-custom", Some("") => None; "keyless")]
    fn provider_key_env_names_the_variable_read(
        slug: &str,
        api_key: Option<&str>,
    ) -> Option<String> {
        let def = ProviderDef {
            api_key: api_key.map(ApiKeySetting::from),
            ..Default::default()
        };
        provider_key_env(slug, Some(&def))
    }

    #[test]
    fn resolve_base_url_prefers_def_over_none() {
        // Unique slug: `openai` would pick up a real OPENAI_BASE_URL from the shell.
        let slug = "caudra-test-def-over-none-slug";
        let def = ProviderDef {
            base_url: Some("http://proxy.local/v1".into()),
            ..Default::default()
        };
        assert_eq!(
            resolve_base_url(slug, Some(&def)).as_deref(),
            Some("http://proxy.local/v1")
        );
        assert_ne!(
            resolve_base_url(slug, Some(&def)),
            resolve_base_url(slug, None)
        );
    }

    #[test]
    fn resolve_base_url_empty_def_matches_none() {
        let slug = "caudra-test-empty-def-slug";
        let def = ProviderDef::default();
        assert_eq!(
            resolve_base_url(slug, Some(&def)),
            resolve_base_url(slug, None)
        );
    }

    #[test]
    fn resolve_base_url_custom_slug_uses_def() {
        let slug = "caudra-test-custom-base-url-slug";
        let def = ProviderDef {
            base_url: Some("http://xxxx:1234/v1".into()),
            ..Default::default()
        };
        assert_eq!(
            resolve_base_url(slug, Some(&def)).as_deref(),
            Some("http://xxxx:1234/v1")
        );
        assert_eq!(resolve_base_url(slug, None), None);
    }

    #[test]
    fn resolve_base_url_env_beats_def() {
        let slug = "caudra-test-env-base-url-slug";
        let env_var = base_url_env_var(slug);
        // SAFETY: unique test-only var; removed before the test returns.
        unsafe {
            std::env::set_var(&env_var, "http://env.local/v1");
        }
        let def = ProviderDef {
            base_url: Some("http://toml.local/v1".into()),
            ..Default::default()
        };
        let got = resolve_base_url(slug, Some(&def));
        unsafe {
            std::env::remove_var(&env_var);
        }
        assert_eq!(got.as_deref(), Some("http://env.local/v1"));
    }

    #[test]
    fn ignored_builtin_fields_lists_custom_only_fields() {
        let def = ProviderDef {
            base_url: Some("http://proxy.local/v1".into()),
            protocol: Some(Protocol::Openai),
            discover_models: true,
            ..Default::default()
        };
        assert_eq!(
            ignored_builtin_fields("anthropic", &def),
            ["protocol", "discover_models"]
        );
    }

    #[test]
    fn ignored_builtin_fields_keeps_opencode_free_models() {
        let def = ProviderDef {
            enable_free_models: Some(false),
            ..Default::default()
        };
        assert!(ignored_builtin_fields(OPENCODE_SLUG, &def).is_empty());
        assert_eq!(
            ignored_builtin_fields("openrouter", &def),
            ["enable_free_models"]
        );
    }

    const BUILTIN_READS_LIMITS: &str = "a built-in reads the window and output cap its models \
         declare, and only the other model keys are ignored";

    fn limit_fields() -> ModelFields {
        ModelFields {
            context_window: Some(200_000),
            max_output_tokens: Some(32_000),
            ..Default::default()
        }
    }

    fn vision_fields() -> ModelFields {
        ModelFields {
            supports_vision: Some(true),
            ..limit_fields()
        }
    }

    #[test_case(Some(limit_fields()), None, &[] ; "limits_in_model_defaults")]
    #[test_case(None, Some(limit_fields()), &[] ; "limits_in_a_models_entry")]
    #[test_case(Some(vision_fields()), None, &["supports_vision"] ; "vision_in_model_defaults")]
    #[test_case(None, Some(vision_fields()), &["supports_vision"] ; "vision_in_a_models_entry")]
    fn ignored_builtin_fields_reports_model_keys_beyond_the_limits(
        model_defaults: Option<ModelFields>,
        entry: Option<ModelFields>,
        expected: &[&str],
    ) {
        let def = ProviderDef {
            model_defaults,
            models: entry
                .map(|fields| ModelDef {
                    id: "claude-sonnet-4-6".into(),
                    fields,
                })
                .into_iter()
                .collect(),
            ..Default::default()
        };
        assert_eq!(
            ignored_builtin_fields("anthropic", &def),
            expected,
            "{BUILTIN_READS_LIMITS}"
        );
    }

    #[test_case("MyProvider", "myprovider"; "mixed_case")]
    #[test_case("My Cool Provider", "my-cool-provider"; "spaces")]
    #[test_case("  my-provider  ", "my-provider"; "trimmed")]
    #[test_case("My--Provider", "my-provider"; "double_dash")]
    #[test_case("-my-provider-", "my-provider"; "leading_trailing_dash")]
    #[test_case("My_Provider", "my-provider"; "underscores")]
    #[test_case("My.Cool@Provider!", "my-cool-provider"; "special_chars")]
    fn slugify_tests(input: &str, expected: &str) {
        assert_eq!(slugify(input), expected);
    }

    #[test_case("My Proxy", Ok("my-proxy".into()) ; "usable_name")]
    #[test_case("", Err(ProviderSlugError::Empty) ; "empty")]
    #[test_case(" -- ", Err(ProviderSlugError::Empty) ; "separators_only")]
    #[test_case(" Version ", Err(ProviderSlugError::Reserved { key: CONFIG_VERSION_KEY }) ; "reserved_after_slugify")]
    #[test_case("Decisions", Err(ProviderSlugError::Reserved { key: DECISIONS_TABLE }) ; "decisions_reserved")]
    #[test_case("Embeddings", Err(ProviderSlugError::Reserved { key: EMBEDDINGS_TABLE }) ; "embeddings_reserved")]
    #[test_case("Images", Err(ProviderSlugError::Reserved { key: IMAGES_TABLE }) ; "images_reserved")]
    #[test_case("Switching", Err(ProviderSlugError::Reserved { key: SWITCHING_KEY }) ; "switching_reserved")]
    fn custom_provider_slug_refuses_unusable_names(
        name: &str,
        expected: Result<String, ProviderSlugError>,
    ) {
        assert_eq!(custom_provider_slug(name), expected);
    }

    #[test]
    fn a_slug_holding_the_endpoint_separator_is_skipped_and_the_rest_loads() {
        let skipped = format!("local{ENDPOINT_SEPARATOR}ninfer");
        let config = parse_config(&format!(
            "[\"{skipped}\"]\nprotocol = \"openai\"\n\n[ninfer]\nprotocol = \"openai\"\nbase_url = \"http://127.0.0.1:8080/v1\"\n"
        ))
        .unwrap();
        assert!(config.get(&skipped).is_none());
        assert!(config.get("ninfer").is_some());
    }

    /// Caudra rewrites the whole file on save, in the current shape.
    #[test]
    #[expect(clippy::disallowed_methods, reason = "checks what serde renders")]
    fn saving_stamps_the_version_without_turning_it_into_a_provider() {
        let unversioned: ProvidersConfig = parse_config(DEFAULTS_TOML).unwrap();
        let rewritten = toml::to_string_pretty(&unversioned).unwrap();
        let document: toml::Table = toml::from_str(&rewritten).unwrap();
        let reparsed: ProvidersConfig = toml::from_str(&rewritten).unwrap();

        assert_eq!(
            document[CONFIG_VERSION_KEY].as_integer(),
            Some(i64::from(PROVIDERS_VERSION)),
            "{rewritten}"
        );
        assert_eq!(reparsed.providers.keys().collect::<Vec<_>>(), ["local"]);
    }

    #[test_case(
        format!("{CONFIG_VERSION_KEY} = {}\n", PROVIDERS_VERSION + 1),
        ConfigVersionError::Newer {
            found: i64::from(PROVIDERS_VERSION + 1),
            latest: PROVIDERS_VERSION,
        }
        ; "newer_version"
    )]
    #[test_case(
        format!("[{CONFIG_VERSION_KEY}]\nprotocol = \"openai\"\n"),
        ConfigVersionError::Invalid
        ; "provider_named_version"
    )]
    fn config_rejects_a_version_it_cannot_read(document: String, expected: ConfigVersionError) {
        let error = toml::from_str::<ProvidersConfig>(&document).unwrap_err();

        assert!(error.to_string().contains(&expected.to_string()), "{error}");
    }

    #[test]
    fn saving_keeps_references_as_written() {
        const REFERENCED: &str = "proxy";
        const ADDED: &str = "added";
        const API_KEY: &str = "{file:~/.secrets/proxy}";
        const BASE_URL: &str = "https://{env:PROXY_HOST}/v1";
        let mut file = ProvidersFile::parse(&format!(
            "[{REFERENCED}]\nprotocol = \"openai\"\napi_key = \"{API_KEY}\"\nbase_url = \"{BASE_URL}\"\n"
        ))
        .unwrap();
        file.upsert(ADDED.into(), ProviderDef::default()).unwrap();

        let reparsed = ProvidersFile::parse(&file.render()).unwrap();
        let referenced = reparsed.get(REFERENCED).unwrap();

        assert_eq!(
            referenced.api_key.as_ref().map(ApiKeySetting::as_written),
            Some(API_KEY)
        );
        assert_eq!(referenced.base_url.as_deref(), Some(BASE_URL));
        assert!(reparsed.get(ADDED).is_some());
    }

    const EDITED_FILE: &str = r#"# providers I use
version = 6

# my proxy, keep this note
[proxy]
protocol = "openai" # inline note
base_url = "https://{env:PROXY_HOST}/v1"

# the tunnel endpoint
[decisions.tunnel]
protocol = "openai"
base_url = "http://100.64.0.2:8080/v1"
allow_http = true

[untouched]
protocol = "anthropic"
"#;
    const FILE_COMMENT: &str = "# providers I use";
    const PROXY_COMMENT: &str = "# my proxy, keep this note";
    const TUNNEL_COMMENT: &str = "# the tunnel endpoint";
    const INLINE_COMMENT: &str = "# inline note";
    const UNTOUCHED_TABLE: &str = "[untouched]\nprotocol = \"anthropic\"\n";
    const TUNNEL: &str = "tunnel";

    fn assert_survives(rendered: &str, comments: &[&str]) {
        for kept in [FILE_COMMENT, UNTOUCHED_TABLE].iter().chain(comments) {
            assert!(rendered.contains(kept), "{kept} lost:\n{rendered}");
        }
    }

    #[test]
    fn decision_endpoints_are_not_providers() {
        let file = ProvidersFile::parse(EDITED_FILE).unwrap();

        assert!(file.get(DECISIONS_TABLE).is_none());
        assert!(
            file.endpoints::<DecisionEndpointDef>()[TUNNEL]
                .resolve(TUNNEL)
                .is_ok()
        );
        assert_eq!(file.config.providers.len(), 2);
    }

    #[test]
    fn a_version_1_provider_named_embeddings_stops_the_upgrade() {
        const VERSION_1: &str = "version = 1\n[embeddings]\nprotocol = \"openai\"\n";

        let error = migration::upgrade_text(VERSION_1.into(), &PROVIDERS_FORMAT).unwrap_err();

        assert!(
            error.to_string().contains(EMBEDDINGS_PROVIDER_REFUSED),
            "{error}"
        );
    }

    #[test]
    fn embedding_endpoints_round_trip_beside_providers() {
        const VERSION_1: &str = "[untouched]\nprotocol = \"anthropic\"\n";
        const NAME: &str = "local";
        let mut file = ProvidersFile::parse(VERSION_1).unwrap();
        let def = EmbeddingPreset::find("ollama").unwrap().def();

        file.upsert_endpoint(NAME, &def).unwrap();
        let reparsed = ProvidersFile::parse(&file.render()).unwrap();

        assert_eq!(reparsed.endpoints::<EmbeddingEndpointDef>()[NAME], def);
        assert!(reparsed.get(EMBEDDINGS_TABLE).is_none());
        assert_eq!(reparsed.config.providers.len(), 1);
        let mut file = reparsed;
        assert!(file.remove_endpoint::<EmbeddingEndpointDef>(NAME));
        assert!(!file.render().contains(EMBEDDINGS_TABLE));
    }

    #[test]
    fn image_endpoints_are_not_providers() {
        let file = ProvidersFile::parse(
            "[images.together]\nwire = \"openai\"\nbase_url = \"https://api.together.xyz/v1\"\napi_key_env = \"TOGETHER_API_KEY\"\nmodels = [\"black-forest-labs/FLUX.2-pro\"]\n\n[untouched]\nprotocol = \"anthropic\"\n",
        )
        .unwrap();

        assert!(file.get(IMAGES_TABLE).is_none());
        let endpoint = file.config.images["together"].resolve("together").unwrap();
        assert_eq!(endpoint.models, ["black-forest-labs/FLUX.2-pro"]);
        assert_eq!(file.config.providers.len(), 1);
    }

    #[test]
    fn allow_remote_is_unknown_in_decision_endpoints() {
        let error = parse_config(
            "[decisions.remote]\nprotocol = \"typesafe\"\nbase_url = \"https://api.typesafe.ai\"\nallow_remote = true\n",
        )
        .unwrap_err();

        assert!(
            error.to_string().contains("unknown field `allow_remote`"),
            "{error}"
        );
    }

    #[test_case(
        "version = 6\n[proxy]\nprotocol = 'openai' # inline note\nbase_url = \"https://{env:PROXY_HOST}/v1\"\n",
        "version = 6\n[proxy]\nprotocol = 'openai' # inline note\nbase_url = \"https://{env:PROXY_HOST}/v1\"\ndefault_model = \"model\"\n";
        "table"
    )]
    #[test_case(
        "version = 6\nproxy = { protocol = 'openai', base_url = 'https://example.test/v1' } # inline note\n",
        "version = 6\nproxy = { protocol = 'openai', base_url = 'https://example.test/v1', default_model = \"model\" } # inline note\n";
        "inline_table"
    )]
    fn a_provider_edit_changes_only_the_edited_key(source: &str, expected: &str) {
        let mut file = ProvidersFile::parse(source).unwrap();
        let mut proxy = file.get("proxy").unwrap().clone();
        proxy.default_model = Some("model".into());

        file.upsert("proxy".into(), proxy).unwrap();

        assert_eq!(file.render(), expected);
    }

    #[test]
    fn provider_edits_keep_comments_and_other_tables() {
        const ADDED: &str = "added";
        let mut file = ProvidersFile::parse(EDITED_FILE).unwrap();
        let mut proxy = file.get("proxy").unwrap().clone();
        proxy.default_model = Some("model".into());

        file.upsert("proxy".into(), proxy).unwrap();
        file.upsert(ADDED.into(), ProviderDef::default()).unwrap();
        let rendered = file.render();

        assert_survives(&rendered, &[PROXY_COMMENT, INLINE_COMMENT, TUNNEL_COMMENT]);
        let reparsed = ProvidersFile::parse(&rendered).unwrap();
        assert_eq!(
            reparsed.get("proxy").unwrap().default_model.as_deref(),
            Some("model")
        );
        assert!(reparsed.get(ADDED).is_some());
        assert!(
            reparsed
                .endpoints::<DecisionEndpointDef>()
                .contains_key(TUNNEL)
        );

        assert!(file.remove(ADDED));
        assert!(!file.remove(ADDED));
        let rendered = file.render();
        assert_survives(&rendered, &[PROXY_COMMENT, INLINE_COMMENT, TUNNEL_COMMENT]);
        assert!(
            ProvidersFile::parse(&rendered)
                .unwrap()
                .get(ADDED)
                .is_none()
        );
    }

    #[test]
    fn decision_endpoint_edits_keep_comments_and_other_tables() {
        let preset = &DECISION_PRESETS[1];
        let mut file = ProvidersFile::parse(EDITED_FILE).unwrap();

        file.upsert_endpoint(preset.name, &preset.def()).unwrap();
        let rendered = file.render();

        assert_survives(&rendered, &[PROXY_COMMENT, INLINE_COMMENT, TUNNEL_COMMENT]);
        assert!(
            !rendered.contains(&format!("[{DECISIONS_TABLE}]")),
            "{rendered}"
        );
        let reparsed = ProvidersFile::parse(&rendered).unwrap();
        assert_eq!(
            reparsed.endpoints::<DecisionEndpointDef>()[preset.name],
            preset.def()
        );
        assert!(
            reparsed
                .endpoints::<DecisionEndpointDef>()
                .contains_key(TUNNEL)
        );

        assert!(file.remove_endpoint::<DecisionEndpointDef>(TUNNEL));
        assert!(file.remove_endpoint::<DecisionEndpointDef>(preset.name));
        assert!(!file.remove_endpoint::<DecisionEndpointDef>(preset.name));
        let rendered = file.render();
        assert_survives(&rendered, &[PROXY_COMMENT, INLINE_COMMENT]);
        assert!(!rendered.contains(DECISIONS_TABLE), "{rendered}");
        assert!(
            ProvidersFile::parse(&rendered)
                .unwrap()
                .get("proxy")
                .is_some()
        );
    }

    #[test]
    fn decision_endpoint_upsert_into_an_empty_file() {
        let preset = &DECISION_PRESETS[0];
        let mut file = ProvidersFile::parse(&format!("version = {PROVIDERS_VERSION}\n")).unwrap();

        file.upsert_endpoint(preset.name, &preset.def()).unwrap();

        let reparsed = ProvidersFile::parse(&file.render()).unwrap();
        assert_eq!(
            reparsed.endpoints::<DecisionEndpointDef>()[preset.name],
            preset.def()
        );
    }

    #[test]
    fn api_keys_can_come_from_a_file_beside_the_config() {
        const KEY_FILE: &str = "proxy-key";
        const KEY: &str = "sk-from-file";
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PROVIDERS_FILE);
        fs::write(dir.path().join(KEY_FILE), format!("{KEY}\n")).unwrap();
        fs::write(
            &path,
            format!("[{KEPT_SLUG}]\nprotocol = \"openai\"\napi_key = \"{{file:{KEY_FILE}}}\"\n"),
        )
        .unwrap();

        let config = ProvidersConfig::parse_file(&path).unwrap();
        let api_key = config.get(KEPT_SLUG).unwrap().api_key.as_ref().unwrap();

        assert_eq!(api_key.as_written(), format!("{{file:{KEY_FILE}}}"));
        assert_eq!(api_key.resolve(&path).unwrap().as_deref(), Some(KEY));
    }

    /// One whole reference in every table that takes `api_key`.
    fn every_api_key(written: &str) -> String {
        format!(
            "version = {PROVIDERS_VERSION}\n[{KEPT_SLUG}]\nprotocol = \"openai\"\napi_key = \"{written}\"\n\
             [[{KEPT_SLUG}.accounts]]\nname = \"work\"\napi_key = \"{written}\"\n\
             [decisions.{JUDGE}]\nprotocol = \"openai\"\nbase_url = \"https://api.openai.com/v1\"\napi_key = \"{written}\"\n\
             [embeddings.{VECTORS}]\nprotocol = \"openai\"\nbase_url = \"https://api.openai.com/v1\"\nmodel = \"m\"\napi_key = \"{written}\"\n\
             [images.{PICTURES}]\nwire = \"openai\"\nbase_url = \"https://api.together.xyz/v1\"\napi_key = \"{written}\"\n"
        )
    }

    fn api_keys(config: &ProvidersConfig) -> Vec<&ApiKeySetting> {
        let provider = config.get(KEPT_SLUG).unwrap();
        [
            provider.api_key.as_ref(),
            provider.accounts[0].api_key.as_ref(),
            config.decisions[JUDGE].api_key.as_ref(),
            config.embeddings[VECTORS].api_key.as_ref(),
            config.images[PICTURES].api_key.as_ref(),
        ]
        .into_iter()
        .map(Option::unwrap)
        .collect()
    }

    #[test_case(UNSET_KEY_REFERENCE ; "unset_variable")]
    #[test_case(MISSING_KEY_FILE_REFERENCE ; "missing_file")]
    fn absent_references_load_and_give_no_key(written: &str) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PROVIDERS_FILE);
        fs::write(&path, every_api_key(written)).unwrap();

        let config = ProvidersConfig::parse_file(&path).unwrap();

        for api_key in api_keys(&config) {
            assert_eq!(api_key.as_written(), written);
            assert_eq!(api_key.resolve(&path).unwrap(), None);
        }
    }

    #[test]
    fn an_unreadable_key_file_fails_only_when_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PROVIDERS_FILE);
        fs::create_dir(dir.path().join(KEY_DIR)).unwrap();
        fs::write(&path, every_api_key(&format!("{{file:{KEY_DIR}}}"))).unwrap();

        let config = ProvidersConfig::parse_file(&path).unwrap();

        for api_key in api_keys(&config) {
            let message = api_key.resolve(&path).unwrap_err().to_string();
            assert!(message.contains(KEY_DIR), "{message}");
        }
    }

    #[test]
    fn a_reference_inside_a_key_waits_for_the_lookup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PROVIDERS_FILE);
        let written = format!("sk-{UNSET_KEY_REFERENCE}");
        fs::write(
            &path,
            format!(
                "version = {PROVIDERS_VERSION}\n[{KEPT_SLUG}]\nprotocol = \"openai\"\napi_key = \"{written}\"\n"
            ),
        )
        .unwrap();

        let config = ProvidersConfig::parse_file(&path).unwrap();
        let api_key = config.get(KEPT_SLUG).unwrap().api_key.as_ref().unwrap();

        assert_eq!(api_key.as_written(), written);
        assert_eq!(api_key.env_name(), None);
        assert_eq!(api_key.resolve(&path).unwrap(), None);
    }

    #[test]
    fn a_literal_key_never_shows_in_debug() {
        let def = ProviderDef {
            api_key: Some(CANARY_KEY.into()),
            ..ProviderDef::default()
        };

        let printed = format!("{def:?}");

        assert!(!printed.contains(CANARY_KEY), "{printed}");
    }

    #[test]
    fn keys_save_as_written() {
        let text = every_api_key(UNSET_KEY_REFERENCE);
        let config: ProvidersConfig = toml::from_str(&text).unwrap();
        let mut file = ProvidersFile::default();

        file.upsert(KEPT_SLUG.into(), config.get(KEPT_SLUG).unwrap().clone())
            .unwrap();
        file.upsert_endpoint(JUDGE, &config.decisions[JUDGE])
            .unwrap();

        let rendered = file.render();
        assert_eq!(
            rendered
                .matches(&format!("api_key = \"{UNSET_KEY_REFERENCE}\""))
                .count(),
            3,
            "{rendered}"
        );
    }

    const KEPT_SLUG: &str = "kept";
    const JUDGE: &str = "judge";
    const VECTORS: &str = "vectors";
    const PICTURES: &str = "pictures";
    const KEY_DIR: &str = "keys";
    const CANARY_KEY: &str = "sk-canary-debug-7c41";
    /// Unique to these tests, so neither the process nor a developer sets it.
    const UNSET_KEY_REFERENCE: &str = "{env:CAUDRA_TEST_PROVIDERS_UNSET_KEY}";
    const MISSING_KEY_FILE_REFERENCE: &str = "{file:missing-key}";
    const FIRST_EDIT: &str = "first-edit";
    const SECOND_EDIT: &str = "second-edit";
    const BROKEN_TOML: &str = "[kept\nprotocol = ";

    fn fresh_last_good() -> Mutex<LastGood> {
        Mutex::new(LastGood {
            config: None,
            warned: None,
        })
    }

    #[test_case(true ; "after_a_valid_load")]
    #[test_case(false ; "after_a_missing_file")]
    fn a_broken_edit_keeps_the_last_valid_file(written: bool) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PROVIDERS_FILE);
        let last_good = fresh_last_good();
        if written {
            fs::write(&path, format!("[{KEPT_SLUG}]\nprotocol = \"openai\"\n")).unwrap();
        }
        ProvidersConfig::load_from(&path, &last_good).unwrap();

        fs::write(&path, BROKEN_TOML).unwrap();
        let kept = ProvidersConfig::load_from(&path, &last_good).unwrap();

        assert_eq!(kept.get(KEPT_SLUG).is_some(), written);
    }

    #[test]
    fn a_broken_file_with_nothing_to_keep_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PROVIDERS_FILE);
        fs::write(&path, BROKEN_TOML).unwrap();

        assert!(ProvidersConfig::load_from(&path, &fresh_last_good()).is_err());
    }

    /// Of two edits that read the file at once, the one that saves second
    /// is refused rather than writing over the first.
    #[test]
    fn a_save_after_another_edit_since_the_read_is_refused() {
        const ON_DISK: &str = "version = 6\n";
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PROVIDERS_FILE);
        fs::write(&path, ON_DISK).unwrap();
        let mut first = ProvidersFile::load_from(path.clone()).unwrap();
        let mut second = ProvidersFile::load_from(path.clone()).unwrap();
        second
            .upsert(SECOND_EDIT.into(), ProviderDef::default())
            .unwrap();
        second
            .save_to(&path, &PROVIDERS_FORMAT, Locking::BestEffort)
            .unwrap();
        first
            .upsert(FIRST_EDIT.into(), ProviderDef::default())
            .unwrap();

        let error = first
            .save_to(&path, &PROVIDERS_FORMAT, Locking::BestEffort)
            .unwrap_err();

        assert!(
            matches!(
                error,
                ProvidersFileError::File(AtomicFileError::Conflict { .. })
            ),
            "{error}"
        );
        let saved = ProvidersFile::load_from(path).unwrap();
        assert!(saved.get(SECOND_EDIT).is_some());
        assert!(saved.get(FIRST_EDIT).is_none());
    }

    /// A file without `version` reads as version 1, where `[embeddings]`
    /// would be a provider, so a new file must name its version.
    #[test]
    fn a_new_file_saves_with_its_version_and_reads_back_its_embedding_endpoints() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PROVIDERS_FILE);
        let mut file = ProvidersFile::load_from(path.clone()).unwrap();
        let preset = &EMBEDDING_PRESETS[0];
        file.upsert_endpoint(preset.name, &preset.def()).unwrap();

        file.save_to(&path, &PROVIDERS_FORMAT, Locking::BestEffort)
            .unwrap();

        let saved = fs::read_to_string(&path).unwrap();
        assert!(
            saved.starts_with(&format!("{CONFIG_VERSION_KEY} = {PROVIDERS_VERSION}\n")),
            "{saved}"
        );
        let reloaded = ProvidersFile::load_from(path).unwrap();
        assert!(
            reloaded
                .endpoints::<EmbeddingEndpointDef>()
                .contains_key(preset.name)
        );
    }

    #[test]
    fn a_save_over_a_file_behind_its_format_is_refused() {
        const ON_DISK: &str = "version = 6\n[local]\nprotocol = \"openai\"\n";
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PROVIDERS_FILE);
        fs::write(&path, ON_DISK).unwrap();
        let mut file = ProvidersFile::parse(ON_DISK).unwrap();

        let ahead = ConfigFormat {
            latest: PROVIDERS_VERSION + 1,
            ..PROVIDERS_FORMAT
        };

        let error = file
            .save_to(&path, &ahead, Locking::BestEffort)
            .unwrap_err();

        assert!(
            matches!(
                error,
                ProvidersFileError::Format(MigrationError::Pending { .. })
            ),
            "{error}"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), ON_DISK);
        file.save_to(&path, &PROVIDERS_FORMAT, Locking::BestEffort)
            .unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), ON_DISK);
    }

    #[test]
    fn an_endpoint_in_an_inline_table_is_removed() {
        const INLINE: &str = "version = 6\nembeddings = { local = { protocol = \"openai\", base_url = \"http://127.0.0.1:11434/v1\", model = \"a\" }, other = { protocol = \"openai\", base_url = \"http://127.0.0.1:8080/v1\", model = \"b\" } }\n";
        let mut file = ProvidersFile::parse(INLINE).unwrap();

        assert!(file.remove_endpoint::<EmbeddingEndpointDef>("local"));
        let reparsed = ProvidersFile::parse(&file.render()).unwrap();
        assert!(file.remove_endpoint::<EmbeddingEndpointDef>("other"));
        let emptied = ProvidersFile::parse(&file.render()).unwrap();

        assert_eq!(
            reparsed
                .endpoints::<EmbeddingEndpointDef>()
                .keys()
                .collect::<Vec<_>>(),
            ["other"]
        );
        assert!(emptied.endpoints::<EmbeddingEndpointDef>().is_empty());
        assert!(!emptied.render().contains(EMBEDDINGS_TABLE));
    }

    #[test]
    fn an_endpoint_expands_its_own_references_and_keeps_them_written() {
        const VARIABLE: &str = "TEST_CAUDRA_PROVIDERS_EMBEDDING_URL";
        const UNSET: &str = "TEST_CAUDRA_PROVIDERS_UNSET_KEY";
        const BASE_URL: &str = "http://127.0.0.1:11434/v1";
        let text = format!(
            "version = 6\n[local]\nprotocol = \"openai\"\napi_key = \"{{env:{UNSET}}}\"\n[embeddings.ollama]\nprotocol = \"openai\"\nbase_url = \"{{env:{VARIABLE}}}\"\nmodel = \"m\"\n"
        );
        unsafe { std::env::set_var(VARIABLE, BASE_URL) };
        let file = ProvidersFile::parse(&text).unwrap();

        let expanded = file.expanded::<EmbeddingEndpointDef>("ollama");
        unsafe { std::env::remove_var(VARIABLE) };

        assert_eq!(expanded.unwrap().unwrap().base_url, BASE_URL);
        assert_eq!(
            file.endpoints::<EmbeddingEndpointDef>()["ollama"].base_url,
            format!("{{env:{VARIABLE}}}")
        );
        assert!(file.expanded::<EmbeddingEndpointDef>("ollama").is_err());
        assert!(
            file.expanded::<EmbeddingEndpointDef>("missing")
                .unwrap()
                .is_none()
        );
    }
}
