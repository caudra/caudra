//! One provider of `providers.toml` as an editor on another machine changes
//! it: the keys its form shows and which providers read each, the values a
//! form sends, and the provider's tables as written, comments included,
//! with a key written out hidden.

use std::collections::{BTreeMap, HashMap};
use std::{fmt, fs, str};

use caudra_storage::paths;
use serde::{Deserialize, Deserializer, Serialize};
use thiserror::Error;
use toml_edit::{
    ArrayOfTables, DocumentMut, InlineTable, Item, RawString, Table, TableLike, TomlError, Value,
};
use url::Url;

use super::provider_accounts::{ACCOUNTS_KEY, SWITCHING_KEY};
use super::{
    BUILTIN_IGNORED_FIELDS, BUILTIN_MODEL_FIELDS, ModelDef, ModelFields, ModelPurpose,
    PROVIDERS_FORMAT, PURPOSE_FIELDS, Protocol, ProviderDef, ProvidersConfig, ProvidersFile,
    ProvidersFileError, ProvidersParseError, PurposeModels, RESERVED_KEYS, deserialize_providers,
    deserialize_purposes, providers_file_path,
};
use crate::api_key::ApiKeySetting;
use crate::interpolation::is_whole_reference;
use crate::toml_document::{reposition, set_value};
use crate::{ConfigField, atomic_file, migration};

/// What a provider's text and form show in place of an `api_key` written
/// out, and what keeps that key when a save sends it back as the key.
pub const HIDDEN_API_KEY: &str = "<hidden>";
pub const API_KEY_FIELD: &str = "api_key";
/// The keys whose value the form only writes: no answer holds it.
const WRITE_ONLY: [&str; 1] = [API_KEY_FIELD];
const COMMENT_START: char = '#';
const MODEL_DEFAULTS_FIELD: &str = "model_defaults";
const MODELS_FIELD: &str = "models";
const PURPOSES_FIELD: &str = "purposes";
/// Keys the form leaves to others: the accounts page edits the first
/// two, and each of the rest serves only Aperture, opencode, or a built-in
/// plan, so the text alone edits them.
const NOT_IN_FORM: [&str; 5] = [
    ACCOUNTS_KEY,
    SWITCHING_KEY,
    "overrides",
    "enable_free_models",
    "plan",
];
const LINE_BREAK: char = '\n';
/// The deepest a provider's text may nest arrays and inline tables, far
/// below what parsing it needs a stack for and far above any provider.
const MAX_TEXT_NESTING: usize = 64;
const BASIC_QUOTE: u8 = b'"';
const LITERAL_QUOTE: u8 = b'\'';
const ESCAPE: u8 = b'\\';
/// How many quotes beyond its closing three a multi-line string may end with.
const EXTRA_CLOSING_QUOTES: usize = 2;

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
    /// Whether the form only writes the value: no answer holds it, so the
    /// form shows whether one is set and takes a new one.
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
            secret: WRITE_ONLY.contains(&field.name),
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

/// The keys of a provider the form edits. Printed with its `api_key` hidden.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderForm {
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub protocol: Option<Protocol>,
    #[serde(default)]
    pub base_url: Option<String>,
    /// What older clients send for the variable the key comes from: `"X"`
    /// writes `api_key = "{env:X}"`, and `null` or blank drops such a key.
    /// Answers name `X` while the key is exactly `{env:X}`.
    #[serde(default, deserialize_with = "sent_variable")]
    pub api_key_env: Option<Option<String>>,
    /// Write only: absent or [`HIDDEN_API_KEY`] keeps the key written,
    /// `null` removes it, and blank writes `api_key = ""`, no key.
    #[serde(default, skip_serializing, deserialize_with = "sent")]
    pub api_key: SentKey,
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
fn sent<'de, D: Deserializer<'de>>(deserializer: D) -> Result<SentKey, D::Error> {
    Option::deserialize(deserializer).map(|sent| SentKey(Some(sent)))
}

fn sent_variable<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error> {
    Option::deserialize(deserializer).map(Some)
}

/// The `api_key` a form sent: `None` when it sent none, `Some(None)` for
/// `null`. Printed hidden.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SentKey(pub Option<Option<String>>);

impl fmt::Debug for SentKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let hidden = self
            .0
            .as_ref()
            .map(|sent| sent.as_ref().map(|_| HIDDEN_API_KEY));
        hidden.fmt(formatter)
    }
}

/// What a save does with a provider's `api_key`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyEdit {
    /// Keeps the key written, if any.
    Kept,
    /// Writes the key the save sent.
    Given,
    /// Writes no key.
    Removed,
}

/// Whether a provider whose base URL moves from `before` to `after` sends
/// its requests, and so its key, to another origin: another scheme, host,
/// or port. A base URL that does not parse, such as a reference, compares
/// by its text, and `None` stands for a built-in's own address.
pub fn moves_origin(before: Option<&str>, after: Option<&str>) -> bool {
    origin(before) != origin(after)
}

fn origin(base_url: Option<&str>) -> Option<String> {
    let base_url = base_url?.trim();
    Some(
        Url::parse(base_url)
            .ok()
            .map(|url| url.origin())
            .filter(|origin| origin.is_tuple())
            .map_or_else(
                || base_url.to_owned(),
                |origin| origin.ascii_serialization(),
            ),
    )
}

impl ProviderForm {
    /// What the form shows of `def`, its key left out.
    pub fn of(def: &ProviderDef) -> Self {
        Self {
            display_name: def.display_name.clone(),
            protocol: def.protocol,
            base_url: def.base_url.clone(),
            api_key_env: Some(
                def.api_key
                    .as_ref()
                    .and_then(ApiKeySetting::env_name)
                    .map(str::to_owned),
            ),
            api_key: SentKey::default(),
            default_model: def.default_model.clone(),
            discover_models: def.discover_models,
            purposes: def.purposes.clone(),
            model_defaults: def.model_defaults.clone(),
            models: def.models.clone(),
        }
    }

    /// What the save does with the key.
    pub fn key_edit(&self) -> KeyEdit {
        match &self.api_key.0 {
            None => KeyEdit::Kept,
            Some(Some(key)) if key == HIDDEN_API_KEY => KeyEdit::Kept,
            Some(Some(_)) => KeyEdit::Given,
            Some(None) => KeyEdit::Removed,
        }
    }

    /// Whether the form sent [`HIDDEN_API_KEY`] as the key.
    pub fn sends_hidden_key(&self) -> bool {
        self.api_key.0.as_ref().and_then(Option::as_deref) == Some(HIDDEN_API_KEY)
    }

    /// `existing` with the form's keys in place of its own: the keys the form
    /// leaves out stay as written, and so does the key unless the form sent
    /// one other than [`HIDDEN_API_KEY`]. A blank key writes `api_key = ""`,
    /// and any other blank text counts as none.
    pub fn apply(self, existing: Option<&ProviderDef>) -> ProviderDef {
        let key_edit = self.key_edit();
        let ProviderDef {
            display_name: _,
            protocol: _,
            base_url: _,
            plan,
            api_key,
            default_model: _,
            discover_models: _,
            enable_free_models,
            overrides,
            model_defaults: _,
            purposes: _,
            models: _,
            switching,
            accounts,
        } = existing.cloned().unwrap_or_default();
        ProviderDef {
            display_name: filled(self.display_name),
            protocol: self.protocol,
            base_url: filled(self.base_url),
            plan,
            api_key: match key_edit {
                KeyEdit::Kept => variable_key(api_key, self.api_key_env),
                KeyEdit::Given | KeyEdit::Removed => self
                    .api_key
                    .0
                    .flatten()
                    .map(|key| ApiKeySetting::from(key.trim())),
            },
            default_model: filled(self.default_model),
            discover_models: self.discover_models,
            enable_free_models,
            overrides,
            model_defaults: self.model_defaults,
            purposes: self.purposes,
            models: self.models,
            switching,
            accounts,
        }
    }
}

/// `written`, the key a save keeps, as an older client's `api_key_env`
/// changes it: a variable other than the one `written` names replaces it,
/// and none drops a key that names one.
fn variable_key(
    written: Option<ApiKeySetting>,
    sent: Option<Option<String>>,
) -> Option<ApiKeySetting> {
    let Some(sent) = sent else {
        return written;
    };
    let named = written.as_ref().and_then(ApiKeySetting::env_name);
    match filled(sent) {
        Some(variable) if Some(variable.as_str()) != named => Some(ApiKeySetting::env(&variable)),
        None if named.is_some() => None,
        _ => written,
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
    /// Where alone, as the line can hold a key.
    #[error("The text is not valid TOML at line {line}, column {column}")]
    Syntax { line: usize, column: usize },
    #[error("The text must hold the provider's own table")]
    Missing,
    #[error("The text may hold only this provider's tables, and `{key}` is not one of them")]
    Foreign { key: String },
    #[error("`{key}` is edited with the provider's accounts, so leave it out of the text")]
    Elsewhere { key: &'static str },
    #[error("`{key}` is not a key a provider table takes")]
    Unknown { key: String },
    #[error(
        "The text keeps the hidden API key, but this provider has no API key written. Enter the key or remove the line"
    )]
    Placeholder,
    #[error(
        "`{key}` holds the hidden key placeholder, which only `api_key` takes. Write the value it should hold"
    )]
    HiddenElsewhere { key: String },
    #[error("The text nests arrays and inline tables more than {MAX_TEXT_NESTING} deep")]
    TooDeep,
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
    /// One whole `{env:}` or `{file:}` reference, shown as written.
    Reference,
    /// `""`: no key. Answered as unset, the value older clients know.
    #[serde(rename = "unset")]
    Disabled,
}

impl ApiKeyState {
    /// What `key`, as written, is. Only a whole reference and `""` show:
    /// anything else may hold a key.
    pub fn of(key: Option<&str>) -> Self {
        match key {
            None => Self::Unset,
            Some("") => Self::Disabled,
            Some(key) if is_whole_reference(key) => Self::Reference,
            Some(_) => Self::Set,
        }
    }

    /// `key` as written when it holds no key to hide: one whole reference,
    /// or `""`.
    pub fn shown(key: Option<&str>) -> Option<&str> {
        key.filter(|key| matches!(Self::of(Some(key)), Self::Reference | Self::Disabled))
    }

    fn of_item(key: Option<&Item>) -> Self {
        key.map_or(Self::Unset, |key| {
            key.as_str().map_or(Self::Set, |key| Self::of(Some(key)))
        })
    }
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

    /// Writes the latest format's version first in a file that names none,
    /// as a save does, so [`Self::check_loads`] reads what the save writes.
    pub fn declare_latest_version(&mut self) {
        self.declare_version(&PROVIDERS_FORMAT);
    }

    /// Whether the file as edited loads as [`ProvidersConfig::load`] reads
    /// it, references expanded. A parse error is told without the line it
    /// failed on, and a reference that does not expand without its value.
    pub fn check_loads(&self) -> Result<(), ProvidersCheckError> {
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
    /// accounts and switching and with an `api_key` shown as
    /// [`HIDDEN_API_KEY`] unless it is one whole reference. `None` when the
    /// file has no such table.
    pub fn provider_text(&self, slug: &str) -> Option<String> {
        let mut table = self.document.get(slug)?.clone().into_table().ok()?;
        table.remove(ACCOUNTS_KEY);
        table.remove(SWITCHING_KEY);
        if ApiKeyState::of_item(table.get(API_KEY_FIELD)) == ApiKeyState::Set {
            set_value(&mut table, API_KEY_FIELD, Value::from(HIDDEN_API_KEY));
        }
        let mut document = DocumentMut::new();
        document.insert(slug, Item::Table(table));
        Some(document.to_string().trim_start().to_owned())
    }

    /// What `slug`'s table writes as its `api_key`, read from the document
    /// so a table set aside answers too.
    pub fn api_key_state(&self, slug: &str) -> ApiKeyState {
        ApiKeyState::of_item(self.written_api_key(slug))
    }

    /// `slug`'s `api_key` as written when [`ApiKeyState::shown`] shows it.
    pub fn shown_api_key(&self, slug: &str) -> Option<&str> {
        ApiKeyState::shown(self.written_api_key(slug).and_then(Item::as_str))
    }

    fn written_api_key(&self, slug: &str) -> Option<&Item> {
        self.document
            .get(slug)
            .and_then(|table| table.get(API_KEY_FIELD))
    }

    /// `slug`'s provider as far as its table loads: each key, each key of
    /// a table below it, and each entry of an array of tables that loads
    /// alone. For a table set aside, which the file does not load, so a
    /// save can tell what it changes. `None` when the file has no such table.
    pub fn lenient_provider(&self, slug: &str) -> Option<ProviderDef> {
        let written = self.document.get(slug)?.as_table_like()?;
        let mut kept = Table::new();
        for (key, item) in written.iter() {
            if let Some(item) = lenient_item(key, item) {
                kept.insert(key, item);
            }
        }
        toml::from_str(&DocumentMut::from(kept).to_string()).ok()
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
    /// nothing else, without accounts or switching, which stay as
    /// written. An `api_key` of [`HIDDEN_API_KEY`] keeps the key written, and
    /// no other value may be it. A comment after the text's last key stays
    /// in the file before the table that follows. Answers what the text
    /// does with the key.
    pub fn replace_provider_text(
        &mut self,
        slug: &str,
        text: &str,
    ) -> Result<KeyEdit, ProviderTextError> {
        if nesting(text) > MAX_TEXT_NESTING {
            return Err(ProviderTextError::TooDeep);
        }
        let mut fragment: DocumentMut = text
            .parse()
            .map_err(|error: TomlError| syntax_error(text, &error))?;
        if let Some((key, _)) = fragment.iter().find(|(key, _)| *key != slug) {
            return Err(ProviderTextError::Foreign {
                key: key.to_owned(),
            });
        }
        let mut table = fragment
            .remove(slug)
            .and_then(|item| item.into_table().ok())
            .ok_or(ProviderTextError::Missing)?;
        if let Some(key) = [ACCOUNTS_KEY, SWITCHING_KEY]
            .into_iter()
            .find(|key| table.contains_key(key))
        {
            return Err(ProviderTextError::Elsewhere { key });
        }
        if let Some(key) = unknown_keys(&table).into_iter().next() {
            return Err(ProviderTextError::Unknown { key });
        }
        if let Some(key) = hidden_elsewhere(&table) {
            return Err(ProviderTextError::HiddenElsewhere { key });
        }
        toml::from_str::<Fragment>(text)
            .map_err(|error| ProviderTextError::Invalid(error.message().to_owned()))?;
        let previous = self.document.get(slug);
        let key_edit = match table.get(API_KEY_FIELD).map(Item::as_str) {
            None => KeyEdit::Removed,
            Some(Some(HIDDEN_API_KEY)) => {
                let written = previous
                    .and_then(|previous| previous.get(API_KEY_FIELD))
                    .and_then(Item::as_value)
                    .cloned()
                    .ok_or(ProviderTextError::Placeholder)?;
                set_value(&mut table, API_KEY_FIELD, written);
                KeyEdit::Kept
            }
            Some(_) => KeyEdit::Given,
        };
        for key in [ACCOUNTS_KEY, SWITCHING_KEY] {
            if let Some(kept) = previous.and_then(|previous| previous.get(key)) {
                table.insert(key, kept.clone());
            }
        }
        let position = previous.and_then(first_position);
        place(&mut table, position);
        let replaced = self.document.insert(slug, Item::Table(table));
        match Self::parse(&self.render()) {
            Ok(parsed) => {
                self.config = parsed.config;
                if let Some(footer) = fragment.trailing().as_str()
                    && footer.contains(COMMENT_START)
                {
                    self.keep_footer(position, footer);
                }
                Ok(key_edit)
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

    /// Puts `footer`, the comments after a provider's last key, above the
    /// first table after the provider's at `position`, or at the end of the
    /// file when none follows.
    fn keep_footer(&mut self, position: Option<isize>, footer: &str) {
        let following = position.and_then(|position| {
            let mut positions = Vec::new();
            header_positions(self.document.as_table(), &mut positions);
            positions
                .into_iter()
                .filter(|later| *later > position)
                .min()
        });
        let following = following.and_then(|later| table_at(self.document.as_table_mut(), later));
        match following {
            Some(table) => {
                let prefix = raw_text(table.decor().prefix());
                table.decor_mut().set_prefix(format!("{footer}{prefix}"));
            }
            None => {
                let trailing = raw_text(Some(self.document.trailing()));
                self.document.set_trailing(format!("{footer}{trailing}"));
            }
        }
    }
}

/// How deep `text` nests arrays and inline tables, its strings and
/// comments skipped, read before it parses.
fn nesting(text: &str) -> usize {
    let bytes = text.as_bytes();
    let (mut depth, mut deepest, mut at) = (0_usize, 0_usize, 0_usize);
    while let Some(&byte) = bytes.get(at) {
        at += 1;
        match byte {
            b'[' | b'{' => {
                depth += 1;
                deepest = deepest.max(depth);
            }
            b']' | b'}' => depth = depth.saturating_sub(1),
            byte if char::from(byte) == COMMENT_START => {
                at = past(bytes, at, &[LINE_BREAK as u8], false);
            }
            BASIC_QUOTE | LITERAL_QUOTE => {
                let escapes = byte == BASIC_QUOTE;
                let triple = [byte; 3];
                at = if bytes[at - 1..].starts_with(&triple) {
                    let mut end = past(bytes, at + 2, &triple, escapes);
                    for _ in 0..EXTRA_CLOSING_QUOTES {
                        if bytes.get(end) == Some(&byte) {
                            end += 1;
                        }
                    }
                    end
                } else {
                    past(bytes, at, &[byte], escapes)
                };
            }
            _ => {}
        }
    }
    deepest
}

/// Where the first `end` from `at` on ends, an escaped byte skipped when
/// `escapes`, else the end of `bytes`.
fn past(bytes: &[u8], mut at: usize, end: &[u8], escapes: bool) -> usize {
    while at < bytes.len() {
        if escapes && bytes[at] == ESCAPE {
            at += 2;
        } else if bytes[at..].starts_with(end) {
            return at + end.len();
        } else {
            at += 1;
        }
    }
    bytes.len()
}

fn raw_text(raw: Option<&RawString>) -> String {
    raw.and_then(RawString::as_str)
        .unwrap_or_default()
        .to_owned()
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
    let prefix = raw_text(table.decor().prefix());
    if !prefix.starts_with(LINE_BREAK) {
        table
            .decor_mut()
            .set_prefix(format!("{LINE_BREAK}{prefix}"));
    }
    reposition(table, position);
}

/// Where a text failed to parse, without the line, which can hold a key.
fn syntax_error(text: &str, error: &TomlError) -> ProviderTextError {
    let before = error
        .span()
        .and_then(|span| text.get(..span.start))
        .unwrap_or_default();
    let column = before
        .rsplit(LINE_BREAK)
        .next()
        .map_or(0, |line| line.chars().count());
    ProviderTextError::Syntax {
        line: before.matches(LINE_BREAK).count() + 1,
        column: column + 1,
    }
}

/// The path of a value other than the provider's own `api_key` that is
/// [`HIDDEN_API_KEY`].
fn hidden_elsewhere(table: &Table) -> Option<String> {
    table
        .iter()
        .filter(|(key, _)| *key != API_KEY_FIELD)
        .find_map(|(key, item)| hidden_in_item(item).map(|below| format!("{key}{below}")))
}

fn hidden_in_item(item: &Item) -> Option<String> {
    match item {
        Item::Value(value) => hidden_in_value(value),
        Item::Table(table) => hidden_in_table(table),
        Item::ArrayOfTables(tables) => tables.iter().enumerate().find_map(|(index, table)| {
            hidden_in_table(table).map(|below| format!("[{index}]{below}"))
        }),
        Item::None => None,
    }
}

fn hidden_in_table(table: &dyn TableLike) -> Option<String> {
    table
        .iter()
        .find_map(|(key, item)| hidden_in_item(item).map(|below| format!(".{key}{below}")))
}

fn hidden_in_value(value: &Value) -> Option<String> {
    match value {
        Value::String(text) if text.value() == HIDDEN_API_KEY => Some(String::new()),
        Value::Array(values) => values.iter().enumerate().find_map(|(index, value)| {
            hidden_in_value(value).map(|below| format!("[{index}]{below}"))
        }),
        Value::InlineTable(table) => hidden_in_inline(table),
        _ => None,
    }
}

fn hidden_in_inline(table: &InlineTable) -> Option<String> {
    table
        .iter()
        .find_map(|(key, value)| hidden_in_value(value).map(|below| format!(".{key}{below}")))
}

/// `item`, the value of a provider's `key`, as far as it loads: whole, else
/// a table's keys or an array's tables that load alone.
fn lenient_item(key: &str, item: &Item) -> Option<Item> {
    if provider_loads(key, item) {
        return Some(item.clone());
    }
    match item {
        Item::Table(table) => {
            let mut kept = Table::new();
            for (name, value) in table.iter() {
                let mut alone = Table::new();
                alone.insert(name, value.clone());
                if provider_loads(key, &Item::Table(alone)) {
                    kept.insert(name, value.clone());
                }
            }
            Some(Item::Table(kept))
        }
        Item::ArrayOfTables(tables) => {
            let mut kept = ArrayOfTables::new();
            for table in tables.iter() {
                let mut alone = ArrayOfTables::new();
                alone.push(table.clone());
                if provider_loads(key, &Item::ArrayOfTables(alone)) {
                    kept.push(table.clone());
                }
            }
            Some(Item::ArrayOfTables(kept))
        }
        Item::None | Item::Value(_) => None,
    }
}

/// Whether a provider whose table holds `key` set to `item` alone loads.
fn provider_loads(key: &str, item: &Item) -> bool {
    let mut table = Table::new();
    table.insert(key, item.clone());
    toml::from_str::<ProviderDef>(&DocumentMut::from(table).to_string()).is_ok()
}

/// Each table of `table` and below that renders a header, by where it
/// stands in the file.
fn header_positions(table: &Table, positions: &mut Vec<isize>) {
    for (_, child) in table.iter() {
        let children: Vec<&Table> = match child {
            Item::Table(child) => vec![child],
            Item::ArrayOfTables(children) => children.iter().collect(),
            Item::None | Item::Value(_) => Vec::new(),
        };
        for child in children {
            if !child.is_implicit() && !child.is_dotted() {
                positions.extend(child.position());
            }
            header_positions(child, positions);
        }
    }
}

/// The table below `table` with a header at `position`.
fn table_at(table: &mut Table, position: isize) -> Option<&mut Table> {
    table.iter_mut().find_map(|(_, child)| {
        let children: Vec<&mut Table> = match child {
            Item::Table(child) => vec![child],
            Item::ArrayOfTables(children) => children.iter_mut().collect(),
            Item::None | Item::Value(_) => Vec::new(),
        };
        children.into_iter().find_map(|child| {
            if child.position() == Some(position) && !child.is_implicit() && !child.is_dotted() {
                Some(child)
            } else {
                table_at(child, position)
            }
        })
    })
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const SLUG: &str = "ninfer-4090";
    const KEY: &str = "sk-written-key";
    const NINFER: &str = r#"version = 6

[other]
protocol = "openai"
base_url = "http://127.0.0.1:9000/v1"

[ninfer-4090]
display_name = "Custom (ninfer-4090)"
protocol = "openai-responses"
base_url = "http://127.0.0.1:8080/v1"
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

[[ninfer-4090.accounts]]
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
    const MODELS: &str = r#"version = 6

[ninfer-4090]
protocol = "openai"
base_url = "http://127.0.0.1:8080/v1"

# The first model.
[[ninfer-4090.models]]
id = "first"
context_window = 1000

# The second model.
[[ninfer-4090.models]]
id = "second"
context_window = 2000
"#;
    const FIRST_MODEL_NOTE: &str = "# The first model.";
    const SECOND_MODEL_NOTE: &str = "# The second model.";
    const SECOND_MODEL: &str = "second";
    const ADDED_MODEL: &str = "added";
    const INLINE_URL: &str = "http://127.0.0.1:8080/v1";
    const INLINE: &str = "version = 6\nninfer-4090 = { protocol = \"openai\", base_url = \"http://127.0.0.1:8080/v1\" }\n";
    const DOTTED: &str = "version = 6\nninfer-4090.protocol = \"openai\"\nninfer-4090.base_url = \"http://127.0.0.1:8080/v1\"\n";
    const LAST: &str = "last";
    const DISCOVER: &str = "discover_models = true\n";
    const HIDDEN_KEY_LINE: &str = "api_key = \"<hidden>\"";
    const FOOTER: &str = "\n# Kept below the provider.\n";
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
    fn the_text_holds_the_provider_as_written_without_accounts() {
        let text = file(NINFER).provider_text(SLUG).unwrap();

        assert_eq!(text, format!("{}{NINFER_TEXT}", header()));
    }

    #[test_case(&format!("api_key = \"{KEY}\""), HIDDEN_KEY_LINE, ApiKeyState::Set, None ; "written_out")]
    #[test_case("api_key = \"{env:NINFER_KEY}\"", "api_key = \"{env:NINFER_KEY}\"", ApiKeyState::Reference, Some("{env:NINFER_KEY}") ; "a_reference")]
    #[test_case("api_key = \"{file:~/ninfer.key}\"", "api_key = \"{file:~/ninfer.key}\"", ApiKeyState::Reference, Some("{file:~/ninfer.key}") ; "a_file_reference")]
    #[test_case("api_key = \"\"", "api_key = \"\"", ApiKeyState::Disabled, Some("") ; "no_key")]
    #[test_case(&format!("api_key = \"{KEY}{{env:NINFER_KEY}}\""), HIDDEN_KEY_LINE, ApiKeyState::Set, None ; "a_key_before_a_reference")]
    #[test_case(&format!("api_key = \"{{env:NINFER_KEY}}{KEY}\""), HIDDEN_KEY_LINE, ApiKeyState::Set, None ; "a_key_after_a_reference")]
    #[test_case(&format!("api_key = \"{{env:NINFER_KEY {KEY}\""), HIDDEN_KEY_LINE, ApiKeyState::Set, None ; "a_malformed_reference")]
    fn the_text_shows_a_key_only_as_one_whole_reference_or_none(
        written: &str,
        shown: &str,
        state: ApiKeyState,
        shown_key: Option<&str>,
    ) {
        let source = NINFER.replace(DISCOVER, &format!("{DISCOVER}{written}\n"));
        let file = file(&source);

        let text = file.provider_text(SLUG).unwrap();

        assert!(text.contains(shown), "{text}");
        assert!(!text.contains(KEY), "{text}");
        assert_eq!(file.api_key_state(SLUG), state);
        assert_eq!(file.shown_api_key(SLUG), shown_key);
    }

    #[test]
    fn a_syntax_error_says_where_without_the_line() {
        let text = format!("[{SLUG}]\napi_key = \"{KEY}\" stray\n");
        let mut edited = file(NINFER);

        let error = edited.replace_provider_text(SLUG, &text).unwrap_err();

        assert!(
            matches!(error, ProviderTextError::Syntax { line: 2, .. }),
            "{error:?}"
        );
        assert!(!error.to_string().contains(KEY), "{error}");
    }

    #[test_case("", 0 ; "no_text")]
    #[test_case("[a]\nb = [[1], { c = [2] }]\n", 3 ; "arrays_and_inline_tables")]
    #[test_case("a = \"[[[\" # [[[\nb = '[[[' \n", 0 ; "brackets_in_strings_and_comments")]
    #[test_case("a = [\"]\", [\"]\", [\"\\\"]\"]]]\n", 3 ; "closing_brackets_in_strings")]
    #[test_case("a = \"\"\"x]\"\"\"\"\nb = [[1]]\n", 2 ; "a_multiline_string_ending_in_a_quote")]
    #[test_case("a = '''x]''''\nb = [[1]]\n", 2 ; "a_literal_multiline_string_ending_in_a_quote")]
    fn nesting_counts_only_structure(text: &str, deepest: usize) {
        assert_eq!(nesting(text), deepest);
    }

    #[test]
    fn a_text_nested_too_deep_is_refused_before_it_parses() {
        let deep = MAX_TEXT_NESTING + 1;
        let text = format!(
            "[{SLUG}]\nprotocol = {}1{}\n",
            "[".repeat(deep),
            "]".repeat(deep)
        );
        let mut edited = file(NINFER);

        let error = edited.replace_provider_text(SLUG, &text).unwrap_err();

        assert!(matches!(error, ProviderTextError::TooDeep), "{error:?}");
    }

    #[test_case("[ninfer-4090]\nprotocol = \"openai\"\nbase_url = \"<hidden>\"\n", "base_url" ; "the_base_url")]
    #[test_case("[ninfer-4090]\nprotocol = \"openai\"\nbase_url = \"http://127.0.0.1:8080/v1\"\n[[ninfer-4090.models]]\nid = \"<hidden>\"\n", "models[0].id" ; "a_model_id")]
    fn the_hidden_key_stands_only_for_the_key(text: &str, path: &str) {
        let mut edited = file(NINFER);

        let error = edited.replace_provider_text(SLUG, text).unwrap_err();

        assert!(
            matches!(&error, ProviderTextError::HiddenElsewhere { key } if key == path),
            "{error:?}"
        );
        assert_eq!(edited.render(), NINFER);
    }

    #[test_case(HIDDEN_KEY_LINE, KeyEdit::Kept ; "hidden")]
    #[test_case("api_key = \"sk-new\"", KeyEdit::Given ; "a_new_key")]
    #[test_case("", KeyEdit::Removed ; "no_key")]
    fn the_text_says_what_it_does_with_the_key(line: &str, edit: KeyEdit) {
        let source = NINFER.replace(DISCOVER, &format!("{DISCOVER}api_key = \"{KEY}\"\n"));
        let mut edited = file(&source);
        let text = format!(
            "[{SLUG}]\nprotocol = \"openai\"\nbase_url = \"http://127.0.0.1:8080/v1\"\n{line}\n"
        );

        assert_eq!(edited.replace_provider_text(SLUG, &text).unwrap(), edit);
    }

    #[test]
    fn a_comment_after_the_last_key_stays_before_the_next_table() {
        let mut edited = file(NINFER);
        let text = format!("{}{FOOTER}", edited.provider_text(SLUG).unwrap());

        edited.replace_provider_text(SLUG, &text).unwrap();

        assert_eq!(
            edited.render(),
            NINFER.replace("\n[last]", &format!("{FOOTER}\n[last]")),
            "{COMMENT_LOST}"
        );
    }

    #[test]
    fn a_comment_after_the_last_provider_stays_at_the_end() {
        let mut edited = file(NINFER);
        let text = format!("{}{FOOTER}", edited.provider_text(LAST).unwrap());

        edited.replace_provider_text(LAST, &text).unwrap();

        assert_eq!(
            edited.render(),
            format!("{NINFER}{FOOTER}"),
            "{COMMENT_LOST}"
        );
    }

    #[test_case(INLINE ; "an_inline_table")]
    #[test_case(DOTTED ; "dotted_keys")]
    fn a_provider_not_written_as_a_table_comes_back_from_its_text(source: &str) {
        let mut edited = file(source);
        let text = edited.provider_text(SLUG).unwrap();

        edited.replace_provider_text(SLUG, &text).unwrap();

        let saved = file(&edited.render());
        assert_eq!(
            saved.get(SLUG).unwrap().base_url.as_deref(),
            Some(INLINE_URL)
        );
        assert_eq!(saved.provider_text(SLUG).unwrap(), text);
    }

    #[test]
    fn models_keep_their_comments_as_models_come_go_and_move() {
        let mut edited = file(MODELS);
        let mut def = edited.get(SLUG).unwrap().clone();
        let added = ModelDef {
            id: ADDED_MODEL.to_owned(),
            ..def.models[0].clone()
        };
        def.models.remove(0);
        def.models.insert(0, added);
        def.models.reverse();

        edited.upsert(SLUG.to_owned(), def).unwrap();

        let rendered = edited.render();
        assert!(!rendered.contains(FIRST_MODEL_NOTE), "{rendered}");
        assert!(
            rendered.contains(&format!(
                "{SECOND_MODEL_NOTE}\n[[{SLUG}.models]]\nid = \"{SECOND_MODEL}\""
            )),
            "{COMMENT_LOST}: {rendered}"
        );
        let saved = file(&rendered);
        let ids: Vec<&str> = saved
            .get(SLUG)
            .unwrap()
            .models
            .iter()
            .map(|model| model.id.as_str())
            .collect();
        assert_eq!(ids, [SECOND_MODEL, ADDED_MODEL]);
    }

    #[test]
    fn a_broken_table_reads_as_far_as_it_loads() {
        let source = format!(
            "{NINFER}\n[anthropic]\nbase_url = \"https://proxy.example.test\"\n\n[anthropic.model_defaults]\nsupports_vision = true\n\n[[anthropic.model_defaults.reasoning_options]]\ntype = \"loud\"\n"
        );
        let (apart, _) = ProvidersFile::parse_apart(&source).unwrap();

        let read = apart.lenient_provider("anthropic").unwrap();

        assert_eq!(read.base_url.as_deref(), Some("https://proxy.example.test"));
        let defaults = read.model_defaults.unwrap();
        assert_eq!(defaults.supports_vision, Some(true));
        assert!(defaults.reasoning_options.is_none());
    }

    #[test_case(Some("https://a.example.test/v1"), Some("https://a.example.test/v2/"), false ; "another_path")]
    #[test_case(Some("https://a.example.test/v1"), Some("https://A.example.test:443/v1"), false ; "the_default_port_spelt_out")]
    #[test_case(Some("https://a.example.test/v1"), Some("https://b.example.test/v1"), true ; "another_host")]
    #[test_case(Some("https://a.example.test/v1"), Some("http://a.example.test/v1"), true ; "another_scheme")]
    #[test_case(Some("http://127.0.0.1:8080/v1"), Some("http://127.0.0.1:8081/v1"), true ; "another_port")]
    #[test_case(None, Some("https://a.example.test/v1"), true ; "off_the_builtin_address")]
    #[test_case(Some("{env:A}"), Some("{env:B}"), true ; "another_reference")]
    fn an_origin_is_scheme_host_and_port(before: Option<&str>, after: Option<&str>, moves: bool) {
        assert_eq!(moves_origin(before, after), moves);
    }

    #[test]
    fn a_form_prints_its_key_hidden() {
        let form = ProviderForm {
            api_key: SentKey(Some(Some(KEY.to_owned()))),
            ..ProviderForm::default()
        };

        let printed = format!("{form:?}");

        assert!(!printed.contains(KEY), "{printed}");
        assert!(printed.contains(HIDDEN_API_KEY), "{printed}");
    }

    #[test]
    fn a_changed_model_default_keeps_every_comment_and_the_accounts() {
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
        assert_eq!(edited.get(SLUG).unwrap().accounts.len(), 1);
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
        assert_eq!(
            edited
                .get(SLUG)
                .unwrap()
                .api_key
                .as_ref()
                .map(ApiKeySetting::as_written),
            Some(KEY)
        );
    }

    #[test]
    fn a_new_provider_follows_the_last_table() {
        let mut edited = file(NINFER);
        let text = "[added]\nprotocol = \"openai\"\nbase_url = \"http://127.0.0.1:9002/v1\"\n";

        edited.replace_provider_text("added", text).unwrap();

        assert_eq!(edited.render(), format!("{NINFER}\n{text}"));
        assert!(edited.get("added").is_some());
    }

    #[test_case("[other]\nprotocol = \"openai\"\n", |error| matches!(error, ProviderTextError::Foreign { .. }) ; "another_provider")]
    #[test_case("top = 1\n", |error| matches!(error, ProviderTextError::Foreign { .. }) ; "a_top_level_key")]
    #[test_case("[ninfer-4090\n", |error| matches!(error, ProviderTextError::Syntax { .. }) ; "not_toml")]
    #[test_case("", |error| matches!(error, ProviderTextError::Missing) ; "nothing")]
    #[test_case("[[ninfer-4090.accounts]]\nname = \"work\"\n", |error| matches!(error, ProviderTextError::Elsewhere { .. }) ; "accounts")]
    #[test_case("[ninfer-4090]\nprotocl = \"openai\"\n", |error| matches!(error, ProviderTextError::Unknown { .. }) ; "a_misspelt_key")]
    #[test_case("[ninfer-4090.model_defaults]\ncontext_windw = 1\n", |error| matches!(error, ProviderTextError::Unknown { .. }) ; "a_misspelt_model_key")]
    #[test_case("[[ninfer-4090.model_defaults.reasoning_options]]\ntype = \"loud\"\n", |error| matches!(error, ProviderTextError::Invalid(_)) ; "invalid_reasoning_options")]
    #[test_case("[ninfer-4090]\napi_key = \"<hidden>\"\n", |error| matches!(error, ProviderTextError::Placeholder) ; "a_hidden_key_never_written")]
    fn a_text_that_is_not_one_provider_changes_nothing(
        text: &str,
        refused: fn(&ProviderTextError) -> bool,
    ) {
        let mut edited = file(NINFER);

        let error = edited.replace_provider_text(SLUG, text).unwrap_err();

        assert!(refused(&error), "{error:?}");
        assert_eq!(edited.render(), NINFER);
    }

    #[test]
    fn the_form_keeps_what_it_leaves_out_and_the_key_unless_sent() {
        let source = NINFER.replace(DISCOVER, &format!("{DISCOVER}api_key = \"{KEY}\"\n"));
        let written = file(&source).get(SLUG).unwrap().clone();
        let kept = ProviderForm::of(&written);
        let hidden = ProviderForm {
            api_key: SentKey(Some(Some(HIDDEN_API_KEY.to_owned()))),
            ..ProviderForm::of(&written)
        };
        let removed = ProviderForm {
            api_key: SentKey(Some(None)),
            display_name: Some(" ".to_owned()),
            ..ProviderForm::of(&written)
        };

        assert_eq!(kept.key_edit(), KeyEdit::Kept);
        assert_eq!(hidden.key_edit(), KeyEdit::Kept);
        assert_eq!(removed.key_edit(), KeyEdit::Removed);
        let kept = kept.apply(Some(&written));
        let hidden = hidden.apply(Some(&written));
        let removed = removed.apply(Some(&written));

        assert_eq!(
            kept.api_key.as_ref().map(ApiKeySetting::as_written),
            Some(KEY)
        );
        assert_eq!(
            hidden.api_key.as_ref().map(ApiKeySetting::as_written),
            Some(KEY)
        );
        assert_eq!(kept.accounts.len(), 1);
        assert!(kept.switching.is_some());
        assert_eq!(removed.api_key, None);
        assert_eq!(removed.display_name, None);
    }

    #[test_case(None, None ; "null_removes_it")]
    #[test_case(Some(""), Some("") ; "blank_writes_no_key")]
    #[test_case(Some("  "), Some("") ; "spaces_write_no_key")]
    #[test_case(Some(" {file:~/ninfer.key} "), Some("{file:~/ninfer.key}") ; "a_reference_is_written_as_sent")]
    fn a_sent_key_replaces_the_written_one(sent: Option<&str>, expected: Option<&str>) {
        let written = ProviderDef {
            api_key: Some(ApiKeySetting::from(KEY)),
            ..ProviderDef::default()
        };
        let form = ProviderForm {
            api_key: SentKey(Some(sent.map(str::to_owned))),
            ..ProviderForm::of(&written)
        };

        let applied = form.apply(Some(&written));

        assert_eq!(
            applied.api_key.as_ref().map(ApiKeySetting::as_written),
            expected
        );
    }

    #[test_case(Some("{env:OLD}"), Some(Some("NEW")), Some("{env:NEW}") ; "another_variable_replaces_the_reference")]
    #[test_case(None, Some(Some("NEW")), Some("{env:NEW}") ; "a_variable_writes_a_reference")]
    #[test_case(Some("{env:OLD}"), Some(None), None ; "null_drops_the_reference")]
    #[test_case(Some("{env:OLD}"), Some(Some(" ")), None ; "blank_drops_the_reference")]
    #[test_case(Some("{env:OLD}"), Some(Some("OLD")), Some("{env:OLD}") ; "the_same_variable_keeps_it")]
    #[test_case(Some("sk-{env:OLD}"), Some(None), Some("sk-{env:OLD}") ; "null_keeps_a_partial_reference")]
    #[test_case(Some(KEY), Some(None), Some(KEY) ; "null_keeps_a_key_written_out")]
    #[test_case(Some("{env:OLD}"), None, Some("{env:OLD}") ; "nothing_sent_keeps_it")]
    fn an_older_clients_variable_edits_the_kept_key(
        written: Option<&str>,
        sent: Option<Option<&str>>,
        expected: Option<&str>,
    ) {
        let written = ProviderDef {
            api_key: written.map(|key| ApiKeySetting::from(key.to_owned())),
            ..ProviderDef::default()
        };
        let form = ProviderForm {
            api_key_env: sent.map(|sent| sent.map(str::to_owned)),
            ..ProviderForm::of(&written)
        };

        let applied = form.apply(Some(&written));

        assert_eq!(
            applied.api_key.as_ref().map(ApiKeySetting::as_written),
            expected
        );
    }

    #[test_case("{env:NINFER_KEY}", Some("NINFER_KEY") ; "a_whole_reference")]
    #[test_case("sk-{env:NINFER_KEY}", None ; "a_partial_reference")]
    #[test_case(KEY, None ; "a_key_written_out")]
    fn the_form_names_the_variable_only_of_a_whole_reference(key: &str, expected: Option<&str>) {
        let def = ProviderDef {
            api_key: Some(ApiKeySetting::from(key.to_owned())),
            ..ProviderDef::default()
        };

        assert_eq!(
            ProviderForm::of(&def).api_key_env,
            Some(expected.map(str::to_owned))
        );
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
    fn the_schema_leaves_accounts_to_their_page_and_says_what_a_builtin_reads() {
        let schema = provider_schema();
        let applies = |fields: &[FieldSchema], name: &str| {
            fields
                .iter()
                .find(|field| field.name == name)
                .map(|field| field.applies_to)
        };

        assert_eq!(applies(&schema.provider, ACCOUNTS_KEY), None);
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
