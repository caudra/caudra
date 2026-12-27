//! Embedding endpoints: `[embeddings.<name>]` tables of the global
//! `providers.toml`, each a server that turns text into vectors.

use caudra_storage::auth::{NameError, validate_name};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use url::Url;

use crate::api_key::{API_KEY_CONFIG_FIELD, ApiKeySetting};
use crate::named_endpoint::{
    self, ApiKey, BaseUrlError, Destination, INVALID_BASE_URL_MESSAGE, USAGE_PROVIDER_FIELD,
    resolve_api_key,
};
use crate::{ConfigField, ConfigValue};

/// The `providers.toml` table holding named embedding endpoints.
pub const EMBEDDINGS_TABLE: &str = "embeddings";
pub const EMBEDDINGS_PATH: &str = "/embeddings";
/// The widest vector a `dimensions` setting may ask for.
pub const MAX_DIMENSIONS: u32 = 65_536;
const OPENAI_API_KEY_ENV: &str = "OPENAI_API_KEY";
const FULL_ENDPOINT_MESSAGE: &str = "Caudra appends /embeddings; set base_url to the versioned API base, such as https://api.openai.com/v1";
const PLAIN_HTTP_MESSAGE: &str = "non-loopback HTTP endpoints send text and credentials without TLS; set allow_http = true on this endpoint to opt in";
const MODEL_MESSAGE: &str = "must be nonempty and contain no control characters";
const DIMENSIONS_MESSAGE: &str = "must be between 1 and 65536";
const BASE_URL_FIELD: &str = "base_url";
const ALLOW_HTTP_FIELD: &str = "allow_http";
const MODEL_FIELD: &str = "model";
const DIMENSIONS_FIELD: &str = "dimensions";
/// Where Voyage AI and Mistral read a vector width.
const OUTPUT_DIMENSION_FIELD: &str = "output_dimension";

/// How an embedding endpoint is spoken to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EmbeddingProtocol {
    /// `POST <base_url>/embeddings` with `{"model", "input"}`, as OpenAI and
    /// the servers compatible with it take it.
    #[default]
    OpenAI,
}

impl EmbeddingProtocol {
    pub const ALL: [Self; 1] = [Self::OpenAI];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenAI => "openai",
        }
    }

    /// The path Caudra appends to `base_url`.
    pub const fn endpoint_path(self) -> &'static str {
        match self {
            Self::OpenAI => EMBEDDINGS_PATH,
        }
    }
}

/// What a text is embedded for. A search query and the documents it is
/// compared with embed differently on many models.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbeddingRole {
    Query,
    Document,
}

/// How a server is told a text's [`EmbeddingRole`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoleField {
    pub name: &'static str,
    pub query: &'static str,
    pub document: &'static str,
}

impl RoleField {
    pub const fn value(&self, role: EmbeddingRole) -> &'static str {
        match role {
            EmbeddingRole::Query => self.query,
            EmbeddingRole::Document => self.document,
        }
    }
}

/// A ready-made endpoint the login flows offer by name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbeddingPreset {
    pub name: &'static str,
    pub display_name: &'static str,
    pub protocol: EmbeddingProtocol,
    pub base_url: &'static str,
    pub model: &'static str,
    /// The variable an endpoint at this preset's server reads its key from
    /// when it has neither a saved key nor an `api_key`. `None` for a
    /// keyless local server.
    pub fallback_env: Option<&'static str>,
    /// Where to get a key for it.
    pub key_url: Option<&'static str>,
    /// The request field the server reads a vector width from.
    pub width_field: &'static str,
    /// The request field that tells the server a text's role, for a server
    /// that takes one.
    pub role_field: Option<RoleField>,
    /// The provider whose usage the endpoint's spend counts under.
    pub usage_provider: Option<&'static str>,
}

pub static EMBEDDING_PRESETS: [EmbeddingPreset; 6] = [
    EmbeddingPreset {
        name: "openai",
        display_name: "OpenAI",
        protocol: EmbeddingProtocol::OpenAI,
        base_url: "https://api.openai.com/v1",
        model: "text-embedding-3-small",
        fallback_env: Some(OPENAI_API_KEY_ENV),
        key_url: Some("https://platform.openai.com/api-keys"),
        width_field: DIMENSIONS_FIELD,
        role_field: None,
        usage_provider: Some("openai"),
    },
    EmbeddingPreset {
        name: "gemini",
        display_name: "Google Gemini",
        protocol: EmbeddingProtocol::OpenAI,
        base_url: "https://generativelanguage.googleapis.com/v1beta/openai",
        model: "gemini-embedding-2",
        fallback_env: Some("GEMINI_API_KEY"),
        key_url: Some("https://aistudio.google.com/apikey"),
        width_field: DIMENSIONS_FIELD,
        role_field: None,
        usage_provider: Some("google"),
    },
    EmbeddingPreset {
        name: "mistral",
        display_name: "Mistral",
        protocol: EmbeddingProtocol::OpenAI,
        base_url: "https://api.mistral.ai/v1",
        model: "mistral-embed",
        fallback_env: Some("MISTRAL_API_KEY"),
        key_url: Some("https://console.mistral.ai"),
        width_field: OUTPUT_DIMENSION_FIELD,
        role_field: None,
        usage_provider: Some("mistral"),
    },
    EmbeddingPreset {
        name: "voyage",
        display_name: "Voyage AI",
        protocol: EmbeddingProtocol::OpenAI,
        base_url: "https://api.voyageai.com/v1",
        model: "voyage-4",
        fallback_env: Some("VOYAGE_API_KEY"),
        key_url: Some("https://docs.voyageai.com/docs/api-key-and-installation"),
        width_field: OUTPUT_DIMENSION_FIELD,
        role_field: Some(RoleField {
            name: "input_type",
            query: "query",
            document: "document",
        }),
        usage_provider: None,
    },
    EmbeddingPreset {
        name: "jina",
        display_name: "Jina AI",
        protocol: EmbeddingProtocol::OpenAI,
        base_url: "https://api.jina.ai/v1",
        model: "jina-embeddings-v5-text-small",
        fallback_env: Some("JINA_API_KEY"),
        key_url: Some("https://jina.ai/api-dashboard/key-manager"),
        width_field: DIMENSIONS_FIELD,
        role_field: Some(RoleField {
            name: "task",
            query: "retrieval.query",
            document: "retrieval.passage",
        }),
        usage_provider: None,
    },
    EmbeddingPreset {
        name: "ollama",
        display_name: "Ollama (local)",
        protocol: EmbeddingProtocol::OpenAI,
        base_url: "http://127.0.0.1:11434/v1",
        model: "embeddinggemma",
        fallback_env: None,
        key_url: None,
        width_field: DIMENSIONS_FIELD,
        role_field: None,
        usage_provider: Some("ollama"),
    },
];

impl EmbeddingPreset {
    pub fn find(name: &str) -> Option<&'static Self> {
        EMBEDDING_PRESETS.iter().find(|preset| preset.name == name)
    }

    /// The preset whose server an endpoint speaking `protocol` at
    /// `base_url` reaches.
    pub fn serving(protocol: EmbeddingProtocol, base_url: &str) -> Option<&'static Self> {
        let destination = Destination {
            protocol: protocol.as_str(),
            base_url,
        };
        EMBEDDING_PRESETS.iter().find(|preset| {
            Destination {
                protocol: preset.protocol.as_str(),
                base_url: preset.base_url,
            }
            .same_as(&destination)
        })
    }

    pub fn def(&self) -> EmbeddingEndpointDef {
        EmbeddingEndpointDef {
            protocol: self.protocol,
            base_url: self.base_url.into(),
            model: self.model.into(),
            dimensions: None,
            api_key: None,
            allow_http: None,
            usage_provider: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum EmbeddingEndpointError {
    #[error("[{EMBEDDINGS_TABLE}.{name}]: {source}")]
    Name {
        name: String,
        #[source]
        source: NameError,
    },
    #[error("[{EMBEDDINGS_TABLE}.{name}]: {field} {message}")]
    Invalid {
        name: String,
        field: &'static str,
        message: &'static str,
    },
    #[error("[{EMBEDDINGS_TABLE}.{name}]: {message}")]
    Key { name: String, message: String },
}

/// One `[embeddings.<name>]` table of the global `providers.toml`, as
/// written. Configuring it is the consent to send text to it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EmbeddingEndpointDef {
    pub protocol: EmbeddingProtocol,
    pub base_url: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dimensions: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<ApiKeySetting>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_http: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_provider: Option<String>,
}

/// A resolved, validated embedding endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbeddingEndpoint {
    pub name: String,
    pub protocol: EmbeddingProtocol,
    pub base_url: Url,
    pub model: String,
    /// The vector width to ask for; `None` takes the model's own.
    pub dimensions: Option<u32>,
    pub api_key: Option<ApiKeySetting>,
    pub allow_http: bool,
    /// Lent by the hub that manages this machine, so its key comes only
    /// from the hub's lease, never from this machine's keys or variables.
    pub lent: bool,
}

impl EmbeddingEndpointDef {
    pub fn resolve(&self, name: &str) -> Result<EmbeddingEndpoint, EmbeddingEndpointError> {
        validate_name(name).map_err(|source| EmbeddingEndpointError::Name {
            name: name.into(),
            source,
        })?;
        let base_url = self.resolve_base_url(name)?;
        let invalid = |field, message| EmbeddingEndpointError::Invalid {
            name: name.into(),
            field,
            message,
        };
        if self.model.trim().is_empty() || self.model.chars().any(char::is_control) {
            return Err(invalid(MODEL_FIELD, MODEL_MESSAGE));
        }
        if self
            .dimensions
            .is_some_and(|dimensions| !(1..=MAX_DIMENSIONS).contains(&dimensions))
        {
            return Err(invalid(DIMENSIONS_FIELD, DIMENSIONS_MESSAGE));
        }
        Ok(EmbeddingEndpoint {
            name: name.into(),
            protocol: self.protocol,
            base_url,
            model: self.model.clone(),
            dimensions: self.dimensions,
            api_key: self.api_key.clone(),
            allow_http: self.allow_http.unwrap_or(false),
            lent: false,
        })
    }

    /// `base_url` checked alone, so a form can flag it before the model is
    /// filled in.
    pub fn resolve_base_url(&self, name: &str) -> Result<Url, EmbeddingEndpointError> {
        parse_base_url(
            &self.base_url,
            self.protocol,
            self.allow_http.unwrap_or(false),
        )
        .map_err(|(field, message)| EmbeddingEndpointError::Invalid {
            name: name.into(),
            field,
            message,
        })
    }

    /// Whether `base_url` resolves only with `allow_http`, which is plain
    /// HTTP to a non-loopback host. Login flows ask for consent exactly then.
    pub fn needs_allow_http(&self) -> bool {
        named_endpoint::needs_allow_http(&self.base_url)
    }
}

impl EmbeddingEndpoint {
    pub const FIELDS: &[ConfigField] = &[
        ConfigField {
            name: "protocol",
            ty: "string",
            default: ConfigValue::Required("\"openai\""),
            min: None,
            max: None,
            env: None,
            choices: &["openai"],
            description: "Embedding wire protocol. `openai` covers OpenAI's `/embeddings` and every server compatible with it, such as Gemini, Mistral, Voyage AI, Jina AI, Ollama, vLLM, llama.cpp or LM Studio.",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "base_url",
            ty: "string",
            default: ConfigValue::Required("\"https://api.openai.com/v1\""),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "Versioned API base URL, such as `https://api.openai.com/v1`. Caudra appends `/embeddings`, and a full endpoint is rejected. HTTPS is required, except for numeric loopback HTTP or with `allow_http`. No credentials, query, fragment, whitespace, or control characters.",
            secret: true,
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "model",
            ty: "string",
            default: ConfigValue::Required("\"text-embedding-3-small\""),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "Embedding model identifier, nonblank and without control characters.",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "dimensions",
            ty: "integer",
            default: ConfigValue::Unset,
            min: Some(1),
            max: Some(MAX_DIMENSIONS as u64),
            env: None,
            choices: &[],
            description: "Vector width to ask for, checked against each answer. Unset takes the model's own width. Set it only for a model trained for shorter vectors (Matryoshka), such as `text-embedding-3-small`. When a server ignores the width, Caudra shortens the vectors of models it knows to be trained for it, and refuses the answer of any other.",
            ..ConfigField::GLOBAL
        },
        API_KEY_CONFIG_FIELD,
        ConfigField {
            name: "allow_http",
            ty: "boolean",
            default: ConfigValue::Bool(false),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "Opt-in for plain HTTP to a non-loopback host. Use only with transport protection you control, such as a trusted encrypted tunnel.",
            ..ConfigField::GLOBAL
        },
        USAGE_PROVIDER_FIELD,
    ];

    /// The URL requests go to: `base_url` with the protocol's path appended.
    pub fn endpoint(&self) -> Url {
        let mut endpoint = self.base_url.clone();
        endpoint.set_path(&format!(
            "{}{}",
            self.base_url.path().trim_end_matches('/'),
            self.protocol.endpoint_path()
        ));
        endpoint
    }

    /// The preset whose server this endpoint reaches.
    pub fn preset(&self) -> Option<&'static EmbeddingPreset> {
        EmbeddingPreset::serving(self.protocol, self.base_url.as_str())
    }

    /// The request field its server reads a vector width from.
    pub fn width_field(&self) -> &'static str {
        self.preset()
            .map_or(DIMENSIONS_FIELD, |preset| preset.width_field)
    }

    /// The variable the key falls back to: the preset's at its server.
    pub fn fallback_env(&self) -> Option<&'static str> {
        self.preset()?.fallback_env
    }

    /// Whether it looks for a key, so going without one is an error.
    pub fn expects_key(&self) -> bool {
        named_endpoint::expects_key(self.api_key.as_ref(), self.fallback_env())
    }

    /// The first of the saved key, `api_key` and [`Self::fallback_env`]
    /// that yields one. A keyless endpoint, such as a loopback server,
    /// answers `None`.
    pub fn api_key(
        &self,
        stored: Option<String>,
    ) -> Result<Option<ApiKey>, EmbeddingEndpointError> {
        resolve_api_key(stored, self.api_key.as_ref(), self.fallback_env()).map_err(|error| {
            EmbeddingEndpointError::Key {
                name: self.name.clone(),
                message: error.to_string(),
            }
        })
    }
}

fn parse_base_url(
    base_url: &str,
    protocol: EmbeddingProtocol,
    allow_http: bool,
) -> Result<Url, (&'static str, &'static str)> {
    let url = named_endpoint::parse_base_url(base_url, true)
        .map_err(|_| (BASE_URL_FIELD, INVALID_BASE_URL_MESSAGE))?;
    if url
        .path()
        .trim_end_matches('/')
        .ends_with(protocol.endpoint_path())
    {
        return Err((BASE_URL_FIELD, FULL_ENDPOINT_MESSAGE));
    }
    named_endpoint::parse_base_url(base_url, allow_http).map_err(|error| match error {
        BaseUrlError::Invalid => (BASE_URL_FIELD, INVALID_BASE_URL_MESSAGE),
        BaseUrlError::PlainHttp => (ALLOW_HTTP_FIELD, PLAIN_HTTP_MESSAGE),
    })
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{
        DIMENSIONS_MESSAGE, EMBEDDING_PRESETS, EmbeddingEndpointDef, EmbeddingEndpointError,
        EmbeddingPreset, EmbeddingProtocol, FULL_ENDPOINT_MESSAGE, MODEL_MESSAGE,
        PLAIN_HTTP_MESSAGE,
    };
    use crate::api_key::ApiKeySetting;
    use crate::named_endpoint::{INVALID_CREDENTIAL_MESSAGE, KeySource};

    const NAME: &str = "local";
    const OPENAI_BASE: &str = "https://api.openai.com/v1";
    const STORED_KEY: &str = "stored-embedding-key";
    const KEY_VARIABLE: &str = "TEST_CAUDRA_EMBEDDING_ENDPOINT_KEY";

    fn def(base_url: &str) -> EmbeddingEndpointDef {
        EmbeddingEndpointDef {
            protocol: EmbeddingProtocol::OpenAI,
            base_url: base_url.into(),
            model: "text-embedding-3-small".into(),
            dimensions: None,
            api_key: None,
            allow_http: None,
            usage_provider: None,
        }
    }

    fn message(error: EmbeddingEndpointError) -> &'static str {
        match error {
            EmbeddingEndpointError::Invalid { message, .. } => message,
            EmbeddingEndpointError::Name { .. } => "name",
            EmbeddingEndpointError::Key { .. } => "key",
        }
    }

    #[test]
    fn every_preset_resolves_under_its_own_name() {
        for preset in &EMBEDDING_PRESETS {
            let endpoint = preset.def().resolve(preset.name).unwrap();
            assert_eq!(endpoint.model, preset.model);
            assert!(endpoint.endpoint().path().ends_with("/embeddings"));
        }
    }

    #[test]
    fn preset_names_are_unique() {
        let mut names: Vec<_> = EMBEDDING_PRESETS.iter().map(|preset| preset.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), EMBEDDING_PRESETS.len());
    }

    #[test_case("https://api.openai.com/v1", "https://api.openai.com/v1/embeddings" ; "versioned")]
    #[test_case("https://api.openai.com/v1/", "https://api.openai.com/v1/embeddings" ; "trailing_slash")]
    #[test_case("http://127.0.0.1:8080", "http://127.0.0.1:8080/embeddings" ; "root")]
    fn the_endpoint_appends_the_protocol_path(base_url: &str, expected: &str) {
        let endpoint = def(base_url).resolve(NAME).unwrap();
        assert_eq!(endpoint.endpoint().as_str(), expected);
    }

    #[test_case("https://api.openai.com/v1/embeddings", None, FULL_ENDPOINT_MESSAGE ; "full_endpoint")]
    #[test_case("http://192.0.2.1/v1", None, PLAIN_HTTP_MESSAGE ; "remote_http")]
    fn bad_base_urls_are_refused(base_url: &str, allow_http: Option<bool>, expected: &str) {
        let mut def = def(base_url);
        def.allow_http = allow_http;
        assert_eq!(message(def.resolve(NAME).unwrap_err()), expected);
    }

    #[test]
    fn remote_http_resolves_with_consent() {
        let mut def = def("http://192.0.2.1/v1");
        assert!(def.needs_allow_http());
        def.allow_http = Some(true);
        assert!(def.resolve(NAME).unwrap().allow_http);
    }

    #[test_case(Some(0), Some(DIMENSIONS_MESSAGE) ; "zero")]
    #[test_case(Some(65_537), Some(DIMENSIONS_MESSAGE) ; "too_wide")]
    #[test_case(Some(256), None ; "narrowed")]
    #[test_case(None, None ; "model_default")]
    fn dimensions_stay_in_range(dimensions: Option<u32>, expected: Option<&str>) {
        let mut def = def(OPENAI_BASE);
        def.dimensions = dimensions;
        assert_eq!(def.resolve(NAME).err().map(message), expected);
    }

    #[test_case("https://api.voyageai.com/v1/", "output_dimension" ; "at_voyage")]
    #[test_case("https://api.mistral.ai/v1", "output_dimension" ; "at_mistral")]
    #[test_case(OPENAI_BASE, "dimensions" ; "at_openai")]
    #[test_case("http://127.0.0.1:9000/v1", "dimensions" ; "at_an_own_server")]
    fn a_width_goes_in_the_field_the_server_reads(base_url: &str, expected: &str) {
        let mut def = def(base_url);
        def.dimensions = Some(256);
        assert_eq!(def.resolve(NAME).unwrap().width_field(), expected);
    }

    #[test_case(" " ; "blank")]
    #[test_case("model\n" ; "control")]
    fn the_model_must_be_named(model: &str) {
        let mut def = def(OPENAI_BASE);
        def.model = model.into();
        assert_eq!(message(def.resolve(NAME).unwrap_err()), MODEL_MESSAGE);
    }

    #[test]
    fn unknown_keys_are_refused() {
        let error = toml::from_str::<EmbeddingEndpointDef>(
            "protocol = \"openai\"\nbase_url = \"https://api.openai.com/v1\"\nmodel = \"m\"\ninput_type = \"query\"\n",
        );
        assert!(error.is_err());
    }

    #[test_case(Some(STORED_KEY), Some((STORED_KEY, KeySource::Stored)) ; "stored")]
    #[test_case(None, None ; "keyless")]
    fn the_stored_key_wins(stored: Option<&str>, expected: Option<(&str, KeySource)>) {
        let mut def = EmbeddingPreset::find("ollama").unwrap().def();
        def.api_key = Some(ApiKeySetting::env(KEY_VARIABLE));
        let endpoint = def.resolve(NAME).unwrap();
        let key = endpoint.api_key(stored.map(Into::into)).unwrap();
        assert_eq!(
            key.map(|key| (key.value, key.source)),
            expected.map(|(value, source)| (value.to_owned(), source))
        );
    }

    #[test]
    fn a_blank_stored_key_is_refused() {
        let endpoint = def(OPENAI_BASE).resolve(NAME).unwrap();
        let error = endpoint.api_key(Some(String::new())).unwrap_err();
        assert!(
            matches!(&error, EmbeddingEndpointError::Key { message, .. } if message.ends_with(INVALID_CREDENTIAL_MESSAGE)),
            "{error}"
        );
    }

    #[test_case("https://generativelanguage.googleapis.com/v1beta/openai", Some("google") ; "gemini")]
    #[test_case(OPENAI_BASE, Some("openai") ; "openai")]
    #[test_case("https://api.voyageai.com/v1", None ; "voyage_has_no_provider")]
    #[test_case("http://127.0.0.1:9000/v1", None ; "own_server")]
    fn a_preset_names_the_provider_its_spend_counts_under(base_url: &str, provider: Option<&str>) {
        assert_eq!(
            EmbeddingPreset::serving(EmbeddingProtocol::OpenAI, base_url)
                .and_then(|preset| preset.usage_provider),
            provider
        );
    }
}
