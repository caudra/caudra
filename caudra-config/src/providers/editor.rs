//! One provider of `providers.toml` as an editor on another machine changes
//! it: the keys its form shows and which providers read each, the values a
//! form sends, and the provider's tables as written, comments included,
//! with a key written out hidden.

use std::collections::{BTreeMap, HashMap};
use std::{fs, str};

use caudra_storage::paths;
use serde::{Deserialize, Deserializer, Serialize};
use thiserror::Error;
use toml_edit::{DocumentMut, Item, Table, TableLike, TomlError, Value};

use super::credentials::{CREDENTIALS_KEY, SWITCHING_KEY};
use super::{
    BUILTIN_IGNORED_FIELDS, BUILTIN_MODEL_FIELDS, ModelDef, ModelFields, ModelPurpose,
    PROVIDERS_FORMAT, PURPOSE_FIELDS, Protocol, ProviderDef, ProvidersConfig, ProvidersFile,
    ProvidersFileError, ProvidersParseError, PurposeModels, RESERVED_KEYS, deserialize_providers,
    deserialize_purposes, providers_file_path,
};
use crate::interpolation::holds_reference;
use crate::toml_document::set_value;
use crate::{ConfigField, atomic_file, migration};

/// What a provider's text shows in place of an `api_key` written out, and
/// what keeps that key when the text comes back holding it.
pub const HIDDEN_API_KEY: &str = "<hidden>";
pub const API_KEY_FIELD: &str = "api_key";
const MODEL_DEFAULTS_FIELD: &str = "model_defaults";
const MODELS_FIELD: &str = "models";
const PURPOSES_FIELD: &str = "purposes";
/// Keys the form leaves to others: the credentials page edits the first
/// two, and each of the rest serves only Aperture, opencode, or a built-in
/// plan, so the text alone edits them.
const NOT_IN_FORM: [&str; 5] = [
    CREDENTIALS_KEY,
    SWITCHING_KEY,
    "overrides",
    "enable_free_models",
    "plan",
];
const LINE_BREAK: char = '\n';

/// Which providers read a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AppliesTo {
    Custom,
    Builtin,
    Both,
}

/// One key of the provider form.
#[derive(Debug, Clone, Serialize)]
pub struct FieldSchema {
    pub name: &'static str,
    #[serde(rename = "type")]
    pub ty: &'static str,
    pub default: String,
    pub min: Option<u64>,
    pub max: Option<u64>,
    pub choices: &'static [&'static str],
    pub description: &'static str,
    /// Whether the value can be a credential, so it is written and never read back.
    pub secret: bool,
    pub applies_to: AppliesTo,
}

impl FieldSchema {
    fn of(field: &ConfigField, applies_to: AppliesTo) -> Self {
        Self {
            name: field.name,
            ty: field.ty,
            default: field.default.format_default(),
            min: field.min,
            max: field.max,
            choices: field.choices,
            description: field.description,
            secret: field.secret,
            applies_to,
        }
    }
}

/// The provider form: the keys of a provider's own table, of its
/// `purposes`, of `model_defaults` and of each `models` entry, and the key
/// that names a `models` entry.
#[derive(Debug, Clone, Serialize)]
pub struct ProviderSchema {
    pub provider: Vec<FieldSchema>,
    pub purposes: Vec<FieldSchema>,
    pub model: Vec<FieldSchema>,
    pub model_entry: Vec<FieldSchema>,
}

/// The provider form, from the tables the docs list every key of. A
/// built-in reads what [`BUILTIN_IGNORED_FIELDS`] and
/// [`BUILTIN_MODEL_FIELDS`] leave it.
pub fn provider_schema() -> ProviderSchema {
    ProviderSchema {
        provider: ProviderDef::FIELDS
            .iter()
            .filter(|field| !NOT_IN_FORM.contains(&field.name))
            .map(|field| FieldSchema::of(field, provider_key_applies(field.name)))
            .collect(),
        purposes: PURPOSE_FIELDS
            .iter()
            .map(|field| FieldSchema::of(field, AppliesTo::Both))
            .collect(),
        model: ModelFields::FIELDS
            .iter()
            .map(|field| FieldSchema::of(field, model_key_applies(field.name)))
            .collect(),
        model_entry: ModelDef::FIELDS
            .iter()
            .map(|field| FieldSchema::of(field, AppliesTo::Both))
            .collect(),
    }
}

fn provider_key_applies(name: &str) -> AppliesTo {
    match BUILTIN_IGNORED_FIELDS.contains(&name) {
        true => AppliesTo::Custom,
        false => AppliesTo::Both,
    }
}

fn model_key_applies(name: &str) -> AppliesTo {
    match BUILTIN_MODEL_FIELDS.contains(&name) {
        true => AppliesTo::Both,
        false => AppliesTo::Custom,
    }
}

/// The keys of a provider the form edits. Never printed: `api_key` may hold
/// a key.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderForm {
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub protocol: Option<Protocol>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub api_key_env: Option<String>,
    /// Write only: absent keeps the key written, `null` removes it.
    #[serde(default, skip_serializing, deserialize_with = "sent")]
    pub api_key: Option<Option<String>>,
    #[serde(default)]
    pub default_model: Option<String>,
    #[serde(default)]
    pub discover_models: bool,
    #[serde(default, deserialize_with = "deserialize_purposes")]
    pub purposes: HashMap<ModelPurpose, PurposeModels>,
    #[serde(default)]
    pub model_defaults: Option<ModelFields>,
    #[serde(default)]
    pub models: Vec<ModelDef>,
}

/// A value that was sent, `null` included.
fn sent<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Option<String>>, D::Error> {
    Option::deserialize(deserializer).map(Some)
}

impl ProviderForm {
    /// What the form shows of `def`, its key left out.
    pub fn of(def: &ProviderDef) -> Self {
        Self {
            display_name: def.display_name.clone(),
            protocol: def.protocol,
            base_url: def.base_url.clone(),
            api_key_env: def.api_key_env.clone(),
            api_key: None,
            default_model: def.default_model.clone(),
            discover_models: def.discover_models,
            purposes: def.purposes.clone(),
            model_defaults: def.model_defaults.clone(),
            models: def.models.clone(),
        }
    }

    /// `existing` with the form's keys in place of its own: the keys the form
    /// leaves out stay as written, and so does the key unless the form sent
    /// one. A blank text counts as none.
    pub fn apply(self, existing: Option<&ProviderDef>) -> ProviderDef {
        let ProviderDef {
            display_name: _,
            protocol: _,
            base_url: _,
            plan,
            api_key_env: _,
            api_key,
            default_model: _,
            discover_models: _,
            enable_free_models,
            overrides,
            model_defaults: _,
            purposes: _,
            models: _,
            switching,
            credentials,
        } = existing.cloned().unwrap_or_default();
        ProviderDef {
            display_name: filled(self.display_name),
            protocol: self.protocol,
            base_url: filled(self.base_url),
            plan,
            api_key_env: filled(self.api_key_env),
            api_key: self.api_key.map_or(api_key, filled),
            default_model: filled(self.default_model),
            discover_models: self.discover_models,
            enable_free_models,
            overrides,
            model_defaults: self.model_defaults,
            purposes: self.purposes,
            models: self.models,
            switching,
            credentials,
        }
    }
}

fn filled(text: Option<String>) -> Option<String> {
    text.map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

/// Why a parse failed, without the line it failed on, which can hold a key.
fn parse_message(error: &ProvidersParseError) -> String {
    match error {
        ProvidersParseError::Config(error) => error.message().to_owned(),
        ProvidersParseError::Document(error) => error.message().to_owned(),
        ProvidersParseError::Format(error) => error.to_string(),
    }
}

/// Why a provider's text was not taken.
#[derive(Debug, Error)]
pub enum ProviderTextError {
    #[error("The text is not valid TOML: {0}")]
    Syntax(String),
    #[error("The text must hold the provider's own table")]
    Missing,
    #[error("The text may hold only this provider's tables, and `{key}` is not one of them")]
    Foreign { key: String },
    #[error("`{key}` is edited with the provider's credentials, so leave it out of the text")]
    Elsewhere { key: &'static str },
    #[error("`{key}` is not a key a provider table takes")]
    Unknown { key: String },
    #[error(
        "The text keeps the hidden API key, but this provider has no API key written. Enter the key or remove the line"
    )]
    Placeholder,
    #[error("The provider does not load: {0}")]
    Invalid(String),
    #[error("The provider does not fit the rest of providers.toml")]
    Conflicting,
}

/// Why `providers.toml` as edited would not load.
#[derive(Debug, Error)]
pub enum ProvidersCheckError {
    #[error("providers.toml would not load: {0}")]
    Invalid(String),
    #[error("An {{env:}} or {{file:}} reference in providers.toml does not expand on this machine")]
    Reference,
}

/// What a provider's table writes as its `api_key`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiKeyState {
    Set,
    Unset,
    /// An `{env:}` or `{file:}` reference, shown as written.
    Reference,
}

/// The provider tables of `providers.toml` that do not load, by slug, each
/// with why.
pub type SetAside = BTreeMap<String, String>;

/// The provider tables a text holds, parsed as `providers.toml` parses them.
#[derive(Deserialize)]
struct Fragment(
    #[serde(deserialize_with = "deserialize_providers")]
    #[expect(dead_code, reason = "parsed only to check the text")]
    HashMap<String, ProviderDef>,
);

impl ProvidersFile {
    /// [`Self::load`], but each provider table that does not load is set
    /// aside rather than failing the file, so an editor can show it and
    /// replace it. The other tables load as [`Self::load`] reads them.
    pub fn load_for_editing() -> Result<(Self, SetAside), ProvidersFileError> {
        match Self::load() {
            Err(error @ ProvidersFileError::Invalid { .. }) => Self::set_aside(error),
            loaded => loaded.map(|file| (file, SetAside::new())),
        }
    }

    /// The file `error` failed to load, its broken provider tables set
    /// aside, else `error` when the rest does not load either.
    fn set_aside(error: ProvidersFileError) -> Result<(Self, SetAside), ProvidersFileError> {
        let ProvidersFileError::Invalid { path, .. } = &error else {
            return Err(error);
        };
        let Ok(bytes) = fs::read(path) else {
            return Err(error);
        };
        match str::from_utf8(&bytes).ok().and_then(Self::parse_apart) {
            Some((file, broken)) => Ok((
                Self {
                    revision: Some(atomic_file::revision_of(Some(&bytes))),
                    ..file
                },
                broken,
            )),
            None => Err(error),
        }
    }

    /// `text` parsed with each provider table that does not load left out
    /// of the parsed providers, though not of the document. `None` when every
    /// table loads, or when the rest does not.
    fn parse_apart(text: &str) -> Option<(Self, SetAside)> {
        let loaded = migration::upgrade_text(text.to_owned(), &PROVIDERS_FORMAT).ok()?;
        let document: DocumentMut = loaded.text.parse().ok()?;
        let broken: SetAside = document
            .iter()
            .filter(|(key, item)| item.is_table_like() && !RESERVED_KEYS.contains(key))
            .filter_map(|(slug, item)| {
                let mut alone = DocumentMut::new();
                alone.insert(slug, item.clone());
                toml::from_str::<Fragment>(&alone.to_string())
                    .err()
                    .map(|error| (slug.to_owned(), error.message().to_owned()))
            })
            .collect();
        if broken.is_empty() {
            return None;
        }
        let mut rest = document.clone();
        for slug in broken.keys() {
            rest.remove(slug);
        }
        let config = toml::from_str(&rest.to_string()).ok()?;
        Some((
            Self {
                document,
                config,
                revision: None,
            },
            broken,
        ))
    }

    /// Whether the file as edited loads as [`ProvidersConfig::load`] reads
    /// it, references expanded. A parse error is told without the line it
    /// failed on, and a reference that does not expand without its value.
    pub fn check_loads(&mut self) -> Result<(), ProvidersCheckError> {
        self.declare_version(&PROVIDERS_FORMAT);
        let text = self.render();
        Self::parse(&text).map_err(|error| ProvidersCheckError::Invalid(parse_message(&error)))?;
        ProvidersConfig::validate(&providers_file_path(paths::config_dir_path()), &text)
            .map_err(|_| ProvidersCheckError::Reference)
    }

    /// The slug of each provider table, in the order the file writes them.
    pub fn provider_slugs(&self) -> Vec<String> {
        self.document
            .iter()
            .filter(|(key, item)| item.is_table_like() && !RESERVED_KEYS.contains(key))
            .map(|(slug, _)| slug.to_owned())
            .collect()
    }

    /// `slug`'s tables as written, comments included, but for its
    /// credentials and switching and with an `api_key` written out shown as
    /// [`HIDDEN_API_KEY`]. `None` when the file has no such table.
    pub fn provider_text(&self, slug: &str) -> Option<String> {
        let mut table = self.document.get(slug)?.clone().into_table().ok()?;
        table.remove(CREDENTIALS_KEY);
        table.remove(SWITCHING_KEY);
        if table
            .get(API_KEY_FIELD)
            .is_some_and(|key| !key.as_str().is_some_and(holds_reference))
        {
            set_value(&mut table, API_KEY_FIELD, Value::from(HIDDEN_API_KEY));
        }
        let mut document = DocumentMut::new();
        document.insert(slug, Item::Table(table));
        Some(document.to_string().trim_start().to_owned())
    }

    /// What `slug`'s table writes as its `api_key`, read from the document
    /// so a table set aside answers too.
    pub fn api_key_state(&self, slug: &str) -> ApiKeyState {
        match self
            .document
            .get(slug)
            .and_then(|table| table.get(API_KEY_FIELD))
        {
            None => ApiKeyState::Unset,
            Some(key) if key.as_str().is_some_and(holds_reference) => ApiKeyState::Reference,
            Some(_) => ApiKeyState::Set,
        }
    }

    /// The keys of `slug`'s tables that no field reads, such as a misspelt
    /// one, by their path below the provider.
    pub fn unknown_provider_keys(&self, slug: &str) -> Vec<String> {
        self.document
            .get(slug)
            .and_then(Item::as_table_like)
            .map(unknown_keys)
            .unwrap_or_default()
    }

    /// Replaces `slug`'s tables with `text` as written, comments included,
    /// in the place the old ones stood. The text holds `slug`'s tables and
    /// nothing else, without credentials or switching, which stay as
    /// written. An `api_key` of [`HIDDEN_API_KEY`] keeps the key written.
    pub fn replace_provider_text(
        &mut self,
        slug: &str,
        text: &str,
    ) -> Result<(), ProviderTextError> {
        let mut fragment: DocumentMut = text
            .parse()
            .map_err(|error: TomlError| ProviderTextError::Syntax(error.to_string()))?;
        if let Some((key, _)) = fragment.iter().find(|(key, _)| *key != slug) {
            return Err(ProviderTextError::Foreign {
                key: key.to_owned(),
            });
        }
        let mut table = fragment
            .remove(slug)
            .and_then(|item| item.into_table().ok())
            .ok_or(ProviderTextError::Missing)?;
        if let Some(key) = [CREDENTIALS_KEY, SWITCHING_KEY]
            .into_iter()
            .find(|key| table.contains_key(key))
        {
            return Err(ProviderTextError::Elsewhere { key });
        }
        if let Some(key) = unknown_keys(&table).into_iter().next() {
            return Err(ProviderTextError::Unknown { key });
        }
        toml::from_str::<Fragment>(text)
            .map_err(|error| ProviderTextError::Invalid(error.message().to_owned()))?;
        let previous = self.document.get(slug);
        if table.get(API_KEY_FIELD).and_then(Item::as_str) == Some(HIDDEN_API_KEY) {
            let written = previous
                .and_then(|previous| previous.get(API_KEY_FIELD))
                .and_then(Item::as_value)
                .cloned()
                .ok_or(ProviderTextError::Placeholder)?;
            set_value(&mut table, API_KEY_FIELD, written);
        }
        for key in [CREDENTIALS_KEY, SWITCHING_KEY] {
            if let Some(kept) = previous.and_then(|previous| previous.get(key)) {
                table.insert(key, kept.clone());
            }
        }
        place(&mut table, previous.and_then(first_position));
        let replaced = self.document.insert(slug, Item::Table(table));
        match Self::parse(&self.render()) {
            Ok(parsed) => {
                self.config = parsed.config;
                Ok(())
            }
            Err(_) => {
                match replaced {
                    Some(replaced) => self.document.insert(slug, replaced),
                    None => self.document.remove(slug),
                };
                Err(ProviderTextError::Conflicting)
            }
        }
    }
}

/// The keys of a provider table no field reads, by their path below it.
fn unknown_keys(table: &dyn TableLike) -> Vec<String> {
    let mut unknown = Vec::new();
    for (key, item) in table.iter() {
        match key {
            MODEL_DEFAULTS_FIELD => {
                if let Some(defaults) = item.as_table_like() {
                    unknown.extend(model_keys(defaults, false).map(|name| format!("{key}.{name}")));
                }
            }
            MODELS_FIELD => {
                for (index, model) in tables_of(item).into_iter().enumerate() {
                    unknown.extend(
                        model_keys(model, true).map(|name| format!("{key}[{index}].{name}")),
                    );
                }
            }
            PURPOSES_FIELD => {
                if let Some(purposes) = item.as_table_like() {
                    unknown.extend(
                        purposes
                            .iter()
                            .map(|(name, _)| name)
                            .filter(|name| !named(PURPOSE_FIELDS, name))
                            .map(|name| format!("{key}.{name}")),
                    );
                }
            }
            _ if !named(ProviderDef::FIELDS, key) => unknown.push(key.to_owned()),
            _ => {}
        }
    }
    unknown
}

fn model_keys(table: &dyn TableLike, entry: bool) -> impl Iterator<Item = &str> {
    table.iter().map(|(name, _)| name).filter(move |name| {
        !named(ModelFields::FIELDS, name) && !(entry && named(ModelDef::FIELDS, name))
    })
}

fn named(fields: &[ConfigField], name: &str) -> bool {
    fields.iter().any(|field| field.name == name)
}

/// Each table of an array of tables, or of an array of inline tables.
fn tables_of(item: &Item) -> Vec<&dyn TableLike> {
    match item {
        Item::ArrayOfTables(tables) => tables.iter().map(|table| table as &dyn TableLike).collect(),
        Item::Value(Value::Array(values)) => values
            .iter()
            .filter_map(Value::as_inline_table)
            .map(|table| table as &dyn TableLike)
            .collect(),
        _ => Vec::new(),
    }
}

/// Where the first of `item`'s tables stands in the file.
fn first_position(item: &Item) -> Option<isize> {
    match item {
        Item::Table(table) => table_position(table),
        Item::ArrayOfTables(tables) => tables.iter().filter_map(table_position).min(),
        Item::None | Item::Value(_) => None,
    }
}

fn table_position(table: &Table) -> Option<isize> {
    table
        .position()
        .into_iter()
        .chain(table.iter().filter_map(|(_, child)| first_position(child)))
        .min()
}

/// Puts `table` and every table below it at `position`, so they render
/// together in the order the text gave them, after the tables before it,
/// or after the last table when `position` is `None`. A table header that
/// starts the text gets the blank line before it a table takes.
fn place(table: &mut Table, position: Option<isize>) {
    let prefix = table
        .decor()
        .prefix()
        .and_then(|prefix| prefix.as_str())
        .unwrap_or_default()
        .to_owned();
    if !prefix.starts_with(LINE_BREAK) {
        table
            .decor_mut()
            .set_prefix(format!("{LINE_BREAK}{prefix}"));
    }
    reposition(table, position);
}

fn reposition(table: &mut Table, position: Option<isize>) {
    table.set_position(position);
    for (_, child) in table.iter_mut() {
        match child {
            Item::Table(child) => reposition(child, position),
            Item::ArrayOfTables(children) => children
                .iter_mut()
                .for_each(|child| reposition(child, position)),
            Item::None | Item::Value(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const SLUG: &str = "ninfer-4090";
    const KEY: &str = "sk-written-key";
    const NINFER: &str = r#"version = 4

[other]
protocol = "openai"
base_url = "http://127.0.0.1:9000/v1"

[ninfer-4090]
display_name = "Custom (ninfer-4090)"
protocol = "openai-responses"
base_url = "http://127.0.0.1:8080/v1"
api_key_env = "NINFER_4090_API_KEY"
discover_models = true

# Under model_defaults rather than a per-id entry so these survive the served
# model being renamed.
[ninfer-4090.model_defaults]
supports_thinking = true
# context + output sum to the model's native 262144.
context_window = 262144 #229376
max_output_tokens = 32768
supports_cache_breakpoints = true
# supports_vision = false

# The levels the loaded chat template accepts.
[[ninfer-4090.model_defaults.reasoning_options]]
type = "effort"
values = ["none", "low", "medium", "xhigh"]

[[ninfer-4090.credentials]]
name = "work"

[ninfer-4090.switching]
strategy = "drain"

[last]
protocol = "openai"
base_url = "http://127.0.0.1:9001/v1"
"#;
    const NINFER_TEXT: &str = r#"display_name = "Custom (ninfer-4090)"
protocol = "openai-responses"
base_url = "http://127.0.0.1:8080/v1"
api_key_env = "NINFER_4090_API_KEY"
discover_models = true

# Under model_defaults rather than a per-id entry so these survive the served
# model being renamed.
[ninfer-4090.model_defaults]
supports_thinking = true
# context + output sum to the model's native 262144.
context_window = 262144 #229376
max_output_tokens = 32768
supports_cache_breakpoints = true
# supports_vision = false

# The levels the loaded chat template accepts.
[[ninfer-4090.model_defaults.reasoning_options]]
type = "effort"
values = ["none", "low", "medium", "xhigh"]
"#;
    const CHANGED_OUTPUT: &str = "max_output_tokens = 16384";
    const OUTPUT: &str = "max_output_tokens = 32768";
    const COMMENT_LOST: &str = "a comment in providers.toml was dropped";

    fn file(text: &str) -> ProvidersFile {
        ProvidersFile::parse(text).unwrap()
    }

    fn header() -> String {
        format!("[{SLUG}]\n")
    }

    #[test]
    fn the_text_holds_the_provider_as_written_without_credentials() {
        let text = file(NINFER).provider_text(SLUG).unwrap();

        assert_eq!(text, format!("{}{NINFER_TEXT}", header()));
    }

    #[test_case(&format!("api_key = \"{KEY}\""), &format!("api_key = \"{HIDDEN_API_KEY}\"") ; "written_out")]
    #[test_case("api_key = \"{env:NINFER_KEY}\"", "api_key = \"{env:NINFER_KEY}\"" ; "a_reference")]
    fn the_text_hides_a_key_written_out(written: &str, shown: &str) {
        let source = NINFER.replace(
            "discover_models = true\n",
            &format!("discover_models = true\n{written}\n"),
        );

        let text = file(&source).provider_text(SLUG).unwrap();

        assert!(text.contains(shown), "{text}");
        assert!(!text.contains(KEY), "{text}");
    }

    #[test]
    fn a_changed_model_default_keeps_every_comment_and_the_credentials() {
        let mut edited = file(NINFER);
        let mut def = edited.get(SLUG).unwrap().clone();
        def.model_defaults.as_mut().unwrap().max_output_tokens = Some(16384);

        edited.upsert(SLUG.to_owned(), def).unwrap();

        assert_eq!(
            edited.render(),
            NINFER.replace(OUTPUT, CHANGED_OUTPUT),
            "{COMMENT_LOST}"
        );
    }

    #[test]
    fn the_text_comes_back_in_place_with_its_comments() {
        let mut edited = file(NINFER);
        let text = edited
            .provider_text(SLUG)
            .unwrap()
            .replace(OUTPUT, CHANGED_OUTPUT);

        edited.replace_provider_text(SLUG, &text).unwrap();

        assert_eq!(
            edited.render(),
            NINFER.replace(OUTPUT, CHANGED_OUTPUT),
            "{COMMENT_LOST}"
        );
        assert_eq!(
            edited
                .get(SLUG)
                .unwrap()
                .model_defaults
                .as_ref()
                .unwrap()
                .max_output_tokens,
            Some(16384)
        );
        assert_eq!(edited.get(SLUG).unwrap().credentials.len(), 1);
    }

    #[test]
    fn the_hidden_key_keeps_the_key_written() {
        let source = NINFER.replace(
            "discover_models = true\n",
            &format!("discover_models = true\napi_key = \"{KEY}\"\n"),
        );
        let mut edited = file(&source);
        let text = edited.provider_text(SLUG).unwrap();

        edited.replace_provider_text(SLUG, &text).unwrap();

        assert_eq!(edited.render(), source);
        assert_eq!(edited.get(SLUG).unwrap().api_key.as_deref(), Some(KEY));
    }

    #[test]
    fn a_new_provider_follows_the_last_table() {
        let mut edited = file(NINFER);
        let text = "[added]\nprotocol = \"openai\"\nbase_url = \"http://127.0.0.1:9002/v1\"\n";

        edited.replace_provider_text("added", text).unwrap();

        assert_eq!(edited.render(), format!("{NINFER}\n{text}"));
        assert!(edited.get("added").is_some());
    }

    #[test_case("[other]\nprotocol = \"openai\"\n", "Foreign" ; "another_provider")]
    #[test_case("top = 1\n", "Foreign" ; "a_top_level_key")]
    #[test_case("[ninfer-4090\n", "Syntax" ; "not_toml")]
    #[test_case("", "Missing" ; "nothing")]
    #[test_case("[[ninfer-4090.credentials]]\nname = \"work\"\n", "Elsewhere" ; "credentials")]
    #[test_case("[ninfer-4090]\nprotocl = \"openai\"\n", "Unknown" ; "a_misspelt_key")]
    #[test_case("[ninfer-4090.model_defaults]\ncontext_windw = 1\n", "Unknown" ; "a_misspelt_model_key")]
    #[test_case("[[ninfer-4090.model_defaults.reasoning_options]]\ntype = \"loud\"\n", "Invalid" ; "invalid_reasoning_options")]
    #[test_case("[ninfer-4090]\napi_key = \"<hidden>\"\n", "Placeholder" ; "a_hidden_key_never_written")]
    fn a_text_that_is_not_one_provider_changes_nothing(text: &str, refusal: &str) {
        let mut edited = file(NINFER);

        let error = edited.replace_provider_text(SLUG, text).unwrap_err();

        assert!(format!("{error:?}").starts_with(refusal), "{error:?}");
        assert_eq!(edited.render(), NINFER);
    }

    #[test]
    fn the_form_keeps_what_it_leaves_out_and_the_key_unless_sent() {
        let source = NINFER.replace(
            "discover_models = true\n",
            &format!("discover_models = true\napi_key = \"{KEY}\"\n"),
        );
        let written = file(&source).get(SLUG).unwrap().clone();
        let kept = ProviderForm::of(&written);
        let removed = ProviderForm {
            api_key: Some(None),
            display_name: Some(" ".to_owned()),
            ..ProviderForm::of(&written)
        };

        let kept = kept.apply(Some(&written));
        let removed = removed.apply(Some(&written));

        assert_eq!(kept.api_key.as_deref(), Some(KEY));
        assert_eq!(kept.credentials.len(), 1);
        assert!(kept.switching.is_some());
        assert_eq!(removed.api_key, None);
        assert_eq!(removed.display_name, None);
    }

    #[test]
    fn unknown_keys_are_named_by_their_path() {
        let source = NINFER
            .replace(
                "discover_models = true\n",
                "discover_models = true\nlabel = 1\n",
            )
            .replace(OUTPUT, &format!("{OUTPUT}\nwindow = 1"));

        assert_eq!(
            file(&source).unknown_provider_keys(SLUG),
            ["label", "model_defaults.window"]
        );
    }

    #[test]
    fn a_provider_that_does_not_load_is_set_aside_from_the_rest() {
        let source = NINFER.replace("type = \"effort\"", "type = \"loud\"");

        let (apart, broken) = ProvidersFile::parse_apart(&source).unwrap();

        assert_eq!(broken.keys().collect::<Vec<_>>(), [SLUG]);
        assert!(apart.get(SLUG).is_none());
        assert!(apart.get("other").is_some());
        assert_eq!(apart.render(), source);
        assert!(ProvidersFile::parse_apart(NINFER).is_none());
    }

    #[test]
    fn the_schema_leaves_credentials_to_their_page_and_says_what_a_builtin_reads() {
        let schema = provider_schema();
        let applies = |fields: &[FieldSchema], name: &str| {
            fields
                .iter()
                .find(|field| field.name == name)
                .map(|field| field.applies_to)
        };

        assert_eq!(applies(&schema.provider, CREDENTIALS_KEY), None);
        assert_eq!(applies(&schema.provider, SWITCHING_KEY), None);
        assert_eq!(
            applies(&schema.provider, "protocol"),
            Some(AppliesTo::Custom)
        );
        assert_eq!(applies(&schema.provider, "base_url"), Some(AppliesTo::Both));
        assert_eq!(
            applies(&schema.model, "context_window"),
            Some(AppliesTo::Both)
        );
        assert_eq!(
            applies(&schema.model, "supports_vision"),
            Some(AppliesTo::Custom)
        );
    }
}
