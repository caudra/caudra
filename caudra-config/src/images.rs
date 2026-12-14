//! Image generation settings. `[images] model` in `caudra.toml` names the
//! default image model as `<backend>/<model>`; `[images.<name>]` tables in
//! the global `providers.toml` add endpoints of their own.

use std::fmt;
use std::str::FromStr;

use caudra_config_macro::ConfigSection;
use caudra_storage::auth::{NameError, validate_name};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use url::Url;

use crate::api_key::{API_KEY_CONFIG_FIELD, ApiKeySetting};
use crate::named_endpoint::{
    self, BaseUrlError, Destination, INVALID_BASE_URL_MESSAGE, USAGE_PROVIDER_FIELD, is_env_name,
};
use crate::{ConfigError, ConfigField, ConfigValue, FieldScope};

/// The `providers.toml` table holding named image endpoints.
pub const IMAGES_TABLE: &str = "images";
const SPEC_SEPARATOR: char = '/';
const SPEC_MESSAGE: &str = "must be `<backend>/<model>`, such as `openai/gpt-image-2.5-sunburst`";
const PLAIN_HTTP_MESSAGE: &str = "non-loopback HTTP endpoints send prompts and credentials without TLS; set allow_http = true on this endpoint to opt in";
const API_KEY_ENV_MESSAGE: &str = "must be an environment variable name, not a credential";
const RESERVED_MESSAGE: &str = "is a built-in image backend; choose another name";
const API_KEY_ENV_FIELD: &str = "api_key_env";
const BASE_URL_FIELD: &str = "base_url";

/// How an image backend is spoken to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageWire {
    /// The hosted `image_generation` tool of a ChatGPT subscription.
    Responses,
    /// `POST /images/generations` and `/images/edits`, as OpenAI and many
    /// compatible servers serve them.
    Openai,
    Openrouter,
    Gemini,
    Bfl,
    Fal,
}

impl ImageWire {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Responses => "responses",
            Self::Openai => "openai",
            Self::Openrouter => "openrouter",
            Self::Gemini => "gemini",
            Self::Bfl => "bfl",
            Self::Fal => "fal",
        }
    }
}

/// Where a built-in backend's credential comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageCredential {
    /// The subscription account of a chat provider, such as ChatGPT.
    Subscription { provider: &'static str },
    /// A chat provider's API key: saved, configured or from its environment
    /// variable.
    ProviderKey { provider: &'static str },
    /// A key only image generation uses: saved for the backend, else `env`.
    OwnKey { env: &'static str },
}

/// A backend Caudra knows without configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageBackendPreset {
    pub name: &'static str,
    pub display_name: &'static str,
    pub wire: ImageWire,
    pub base_url: &'static str,
    pub credential: ImageCredential,
    /// What to run, or where to get a key, when the credential is missing.
    pub login_hint: &'static str,
}

/// In the order an unconfigured Caudra tries them: the ChatGPT subscription
/// first, since it needs no second credential, then the API keys.
pub static IMAGE_BACKENDS: [ImageBackendPreset; 7] = [
    ImageBackendPreset {
        name: "chatgpt",
        display_name: "ChatGPT subscription",
        wire: ImageWire::Responses,
        base_url: "https://chatgpt.com/backend-api/codex",
        credential: ImageCredential::Subscription { provider: "openai" },
        login_hint: "run `caudra auth login openai` and choose the subscription option",
    },
    ImageBackendPreset {
        name: "openai",
        display_name: "OpenAI API",
        wire: ImageWire::Openai,
        base_url: "https://api.openai.com/v1",
        credential: ImageCredential::ProviderKey { provider: "openai" },
        login_hint: "run `caudra auth login openai` with an API key, or set OPENAI_API_KEY",
    },
    ImageBackendPreset {
        name: "google",
        display_name: "Google Gemini",
        wire: ImageWire::Gemini,
        base_url: "https://generativelanguage.googleapis.com/v1beta",
        credential: ImageCredential::ProviderKey { provider: "google" },
        login_hint: "run `caudra auth login google`, or set GEMINI_API_KEY",
    },
    ImageBackendPreset {
        name: "openrouter",
        display_name: "OpenRouter",
        wire: ImageWire::Openrouter,
        base_url: "https://openrouter.ai/api/v1",
        credential: ImageCredential::ProviderKey {
            provider: "openrouter",
        },
        login_hint: "run `caudra auth login openrouter`, or set OPENROUTER_API_KEY",
    },
    ImageBackendPreset {
        name: "xai",
        display_name: "xAI",
        wire: ImageWire::Openai,
        base_url: "https://api.x.ai/v1",
        credential: ImageCredential::ProviderKey { provider: "xai" },
        login_hint: "run `caudra auth login xai` with an API key, or set XAI_API_KEY",
    },
    ImageBackendPreset {
        name: "bfl",
        display_name: "Black Forest Labs",
        wire: ImageWire::Bfl,
        base_url: "https://api.bfl.ai/v1",
        credential: ImageCredential::OwnKey { env: "BFL_API_KEY" },
        login_hint: "run `caudra auth login --image bfl`, or set BFL_API_KEY",
    },
    ImageBackendPreset {
        name: "fal",
        display_name: "fal",
        wire: ImageWire::Fal,
        base_url: "https://queue.fal.run",
        credential: ImageCredential::OwnKey { env: "FAL_KEY" },
        login_hint: "run `caudra auth login --image fal`, or set FAL_KEY",
    },
];

impl ImageBackendPreset {
    pub fn find(name: &str) -> Option<&'static Self> {
        IMAGE_BACKENDS.iter().find(|preset| preset.name == name)
    }

    /// The built-in backend an endpoint speaking `wire` at `base_url`
    /// reaches.
    pub fn serving(wire: ImageWire, base_url: &str) -> Option<&'static Self> {
        let destination = Destination {
            protocol: wire.as_str(),
            base_url,
        };
        IMAGE_BACKENDS.iter().find(|preset| {
            Destination {
                protocol: preset.wire.as_str(),
                base_url: preset.base_url,
            }
            .same_as(&destination)
        })
    }

    /// The chat provider whose credential the backend signs in with, which
    /// its spend counts under.
    pub const fn usage_provider(&self) -> Option<&'static str> {
        match self.credential {
            ImageCredential::Subscription { provider }
            | ImageCredential::ProviderKey { provider } => Some(provider),
            ImageCredential::OwnKey { .. } => None,
        }
    }
}

/// An image model as `<backend>/<model>`. The model id may itself hold
/// slashes, as fal's do: only the first one separates.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ImageSpec {
    pub backend: String,
    pub model: String,
}

impl ImageSpec {
    pub fn new(backend: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            backend: backend.into(),
            model: model.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("image model `{spec}` {SPEC_MESSAGE}")]
pub struct ImageSpecError {
    pub spec: String,
}

impl FromStr for ImageSpec {
    type Err = ImageSpecError;

    fn from_str(spec: &str) -> Result<Self, Self::Err> {
        spec.split_once(SPEC_SEPARATOR)
            .filter(|(backend, model)| {
                !backend.trim().is_empty()
                    && !model.trim().is_empty()
                    && !spec.chars().any(|c| c.is_control() || c.is_whitespace())
            })
            .map(|(backend, model)| Self::new(backend, model))
            .ok_or_else(|| ImageSpecError { spec: spec.into() })
    }
}

impl TryFrom<String> for ImageSpec {
    type Error = ImageSpecError;

    fn try_from(spec: String) -> Result<Self, Self::Error> {
        spec.parse()
    }
}

impl From<ImageSpec> for String {
    fn from(spec: ImageSpec) -> Self {
        spec.to_string()
    }
}

impl fmt::Display for ImageSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{SPEC_SEPARATOR}{}", self.backend, self.model)
    }
}

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq, Eq, ConfigSection)]
#[serde(default, deny_unknown_fields)]
#[config(section = "images", scope = "global")]
pub struct ImagesConfig {
    #[config(default = None, ty = "string", default_varies = "the first backend you are signed in to",
             desc = "Image model behind `image_generate`, as `<backend>/<model>`, such as `chatgpt/gpt-image-2.5-sunburst`, `openai/gpt-image-2.5-flare` or `bfl/flux-2-pro`. A model picked on the Images page of `/model` takes precedence")]
    pub model: Option<ImageSpec>,
}

impl ImagesConfig {
    pub(crate) fn merge(&mut self, overlay: Self) {
        if overlay.model.is_some() {
            self.model = overlay.model;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ImageEndpointError {
    #[error("[{IMAGES_TABLE}.{name}]: {source}")]
    Name {
        name: String,
        #[source]
        source: NameError,
    },
    #[error("[{IMAGES_TABLE}.{name}]: `{name}` {RESERVED_MESSAGE}")]
    Reserved { name: String },
    #[error("[{IMAGES_TABLE}.{name}]: {field} {message}")]
    Invalid {
        name: String,
        field: &'static str,
        message: &'static str,
    },
}

/// One `[images.<name>]` table of the global `providers.toml`, as written.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ImageEndpointDef {
    pub wire: ImageWire,
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<ApiKeySetting>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_http: Option<bool>,
    /// Model ids the Images page offers for this endpoint, its default first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_provider: Option<String>,
}

/// A resolved, validated `[images.<name>]` endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageEndpoint {
    pub name: String,
    pub wire: ImageWire,
    pub base_url: Url,
    pub api_key_env: Option<String>,
    pub api_key: Option<ApiKeySetting>,
    pub models: Vec<String>,
}

impl ImageEndpointDef {
    pub fn resolve(&self, name: &str) -> Result<ImageEndpoint, ImageEndpointError> {
        validate_name(name).map_err(|source| ImageEndpointError::Name {
            name: name.into(),
            source,
        })?;
        if ImageBackendPreset::find(name).is_some() {
            return Err(ImageEndpointError::Reserved { name: name.into() });
        }
        let invalid = |field, message| ImageEndpointError::Invalid {
            name: name.into(),
            field,
            message,
        };
        if let Some(variable) = &self.api_key_env
            && !is_env_name(variable)
        {
            return Err(invalid(API_KEY_ENV_FIELD, API_KEY_ENV_MESSAGE));
        }
        let base_url = parse_base_url(&self.base_url, self.allow_http.unwrap_or(false))
            .map_err(|message| invalid(BASE_URL_FIELD, message))?;
        Ok(ImageEndpoint {
            name: name.into(),
            wire: self.wire,
            base_url,
            api_key_env: self.api_key_env.clone(),
            api_key: self.api_key.clone(),
            models: self.models.clone(),
        })
    }
}

impl ImageEndpoint {
    pub const FIELDS: &[ConfigField] = &[
        ConfigField {
            name: "wire",
            ty: "string",
            default: ConfigValue::Required("\"openai\""),
            min: None,
            max: None,
            env: None,
            choices: &["openai", "openrouter", "gemini", "bfl", "fal"],
            description: "The API the endpoint speaks. `openai` covers any server with OpenAI's `/images/generations` and `/images/edits`, such as Together, DeepInfra, Z.AI, Alibaba Model Studio's compatible mode, LocalAI or stable-diffusion.cpp.",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "base_url",
            ty: "string",
            default: ConfigValue::Required("\"https://api.together.xyz/v1\""),
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "API base URL, such as `https://api.together.xyz/v1`. HTTPS is required, except for numeric loopback HTTP or with `allow_http`.",
            secret: true,
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "api_key_env",
            ty: "string",
            default: ConfigValue::Unset,
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "Environment variable holding the key when none is saved for this endpoint, never the key itself. A keyless endpoint, such as a local server, leaves it unset.",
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
            description: "Opt-in for plain HTTP to a non-loopback host.",
            ..ConfigField::GLOBAL
        },
        ConfigField {
            name: "models",
            ty: "string[]",
            default: ConfigValue::Unset,
            min: None,
            max: None,
            env: None,
            choices: &[],
            description: "Model ids the Images page of `/model` offers for this endpoint, its default first.",
            ..ConfigField::GLOBAL
        },
        USAGE_PROVIDER_FIELD,
    ];
}

fn parse_base_url(base_url: &str, allow_http: bool) -> Result<Url, &'static str> {
    named_endpoint::parse_base_url(base_url, allow_http).map_err(|error| match error {
        BaseUrlError::Invalid => INVALID_BASE_URL_MESSAGE,
        BaseUrlError::PlainHttp => PLAIN_HTTP_MESSAGE,
    })
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{
        API_KEY_ENV_MESSAGE, IMAGE_BACKENDS, ImageBackendPreset, ImageEndpointDef,
        ImageEndpointError, ImageSpec, ImageWire, PLAIN_HTTP_MESSAGE,
    };

    const TOGETHER: &str = "https://api.together.xyz/v1";

    fn def(base_url: &str) -> ImageEndpointDef {
        ImageEndpointDef {
            wire: ImageWire::Openai,
            base_url: base_url.into(),
            api_key_env: None,
            api_key: None,
            allow_http: None,
            models: Vec::new(),
            usage_provider: None,
        }
    }

    #[test_case("openai/gpt-image-2.5-sunburst", "openai", "gpt-image-2.5-sunburst"; "plain")]
    #[test_case("fal/fal-ai/flux-2/pro", "fal", "fal-ai/flux-2/pro"; "model_with_slashes")]
    fn specs_split_at_the_first_slash(spec: &str, backend: &str, model: &str) {
        let parsed: ImageSpec = spec.parse().unwrap();
        assert_eq!(parsed, ImageSpec::new(backend, model));
        assert_eq!(parsed.to_string(), spec);
    }

    #[test_case(""; "empty")]
    #[test_case("sunburst"; "no_backend")]
    #[test_case("openai/"; "no_model")]
    #[test_case("/model"; "blank_backend")]
    #[test_case("openai/gpt image"; "whitespace")]
    fn malformed_specs_are_rejected(spec: &str) {
        assert!(spec.parse::<ImageSpec>().is_err());
    }

    #[test]
    fn backend_names_are_unique() {
        let mut names: Vec<_> = IMAGE_BACKENDS.iter().map(|preset| preset.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), IMAGE_BACKENDS.len());
    }

    #[test_case("https://api.together.xyz/v1", None, true; "https")]
    #[test_case("http://127.0.0.1:8080/v1", None, true; "loopback_http")]
    #[test_case("http://gpu.lan:8080/v1", None, false; "remote_http")]
    #[test_case("http://gpu.lan:8080/v1", Some(true), true; "remote_http_opted_in")]
    fn base_urls_need_tls_unless_local_or_opted_in(
        base_url: &str,
        allow_http: Option<bool>,
        ok: bool,
    ) {
        let mut endpoint = def(base_url);
        endpoint.allow_http = allow_http;
        let result = endpoint.resolve("local");
        assert_eq!(result.is_ok(), ok, "{result:?}");
        if !ok {
            assert!(result.unwrap_err().to_string().contains(PLAIN_HTTP_MESSAGE));
        }
    }

    #[test]
    fn a_builtin_backend_name_is_reserved() {
        assert!(matches!(
            def(TOGETHER).resolve("openai"),
            Err(ImageEndpointError::Reserved { .. })
        ));
    }

    #[test]
    fn api_key_env_must_name_a_variable() {
        let mut endpoint = def(TOGETHER);
        endpoint.api_key_env = Some("sk-live-123".into());
        let error = endpoint.resolve("together").unwrap_err();
        assert!(error.to_string().contains(API_KEY_ENV_MESSAGE), "{error}");
    }

    #[test_case("chatgpt", Some("openai") ; "subscription")]
    #[test_case("google", Some("google") ; "provider_key")]
    #[test_case("bfl", None ; "own_key")]
    fn a_backend_counts_under_the_provider_it_signs_in_with(name: &str, provider: Option<&str>) {
        let backend = ImageBackendPreset::find(name).unwrap();
        assert_eq!(backend.usage_provider(), provider);
    }

    #[test_case(ImageWire::Openai, "https://api.openai.com/v1/", Some("openai") ; "openai")]
    #[test_case(ImageWire::Openai, TOGETHER, None ; "unknown_server")]
    #[test_case(ImageWire::Gemini, "https://api.openai.com/v1", None ; "other_wire")]
    fn an_endpoint_at_a_backend_address_is_that_backend(
        wire: ImageWire,
        base_url: &str,
        backend: Option<&str>,
    ) {
        assert_eq!(
            ImageBackendPreset::serving(wire, base_url).map(|preset| preset.name),
            backend
        );
    }
}
