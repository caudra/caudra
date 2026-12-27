//! Which backend serves an image call and what it signs with. The built-in
//! backends reuse the chat providers' provider accounts where they can; a custom
//! `[images.<name>]` endpoint has a key of its own or none.

use caudra_config::api_key::ApiKeySetting;
use caudra_config::global_env_value;
use caudra_config::images::{
    IMAGE_BACKENDS, ImageBackendPreset, ImageCredential, ImageEndpoint as ConfiguredEndpoint,
    ImageSpec, ImageWire,
};
use caudra_config::limits::{Blocked, EffectiveLimits, LimitPart, ModelUse, Refusal};
use caudra_config::providers::ProvidersConfig;
use caudra_models::ImageModel;
use caudra_storage::StateDir;
use caudra_storage::auth::load_image_credentials;
use caudra_storage::images::read_selected_image_model;
use futures::future::join_all;
use jiff::Timestamp;
use tracing::warn;

use super::{ImageEndpoint, image_entry, image_pricing, price_summary, responses};
use crate::AgentError;
use crate::endpoint_models::{image_models, lists_image_models};
use crate::model::Billing;
use crate::provider_accounts::{api_key_provider_account, no_account, oauth_provider_account};

pub const NO_IMAGE_BACKEND: &str = "no image backend is signed in; sign in to a ChatGPT subscription with `caudra auth login openai`, save a key with `caudra auth login --image`, or set an API key such as OPENAI_API_KEY, GEMINI_API_KEY, OPENROUTER_API_KEY, BFL_API_KEY or FAL_KEY";
const UNKNOWN_BACKEND: &str = "is not an image backend; use one of chatgpt, openai, google, openrouter, xai, bfl, fal, or an [images.<name>] endpoint in providers.toml";
const KEYLESS_PROVIDER_ACCOUNT: &str = "";
/// What limits call the account behind a key one image backend has for itself.
const IMAGE_KEY_ACCOUNT: &str = "images";

/// A built-in backend or a configured endpoint.
#[derive(Debug, Clone)]
pub enum ImageBackend {
    Preset(&'static ImageBackendPreset),
    Custom(ConfiguredEndpoint),
}

impl ImageBackend {
    pub fn name(&self) -> &str {
        match self {
            Self::Preset(preset) => preset.name,
            Self::Custom(endpoint) => &endpoint.name,
        }
    }

    pub fn display_name(&self) -> &str {
        match self {
            Self::Preset(preset) => preset.display_name,
            Self::Custom(endpoint) => &endpoint.name,
        }
    }

    pub fn wire(&self) -> ImageWire {
        match self {
            Self::Preset(preset) => preset.wire,
            Self::Custom(endpoint) => endpoint.wire,
        }
    }

    /// What to do when its credential is missing.
    pub fn login_hint(&self) -> String {
        match self {
            Self::Preset(preset) => preset.login_hint.to_owned(),
            Self::Custom(endpoint) => endpoint
                .api_key
                .as_ref()
                .and_then(ApiKeySetting::env_name)
                .map_or_else(
                    || format!("run `caudra auth login --image {}`", endpoint.name),
                    |variable| {
                        format!(
                            "run `caudra auth login --image {}`, or set {variable}",
                            endpoint.name
                        )
                    },
                ),
        }
    }

    /// Every built-in backend, then the valid endpoints of `providers.toml`.
    pub fn all(providers: &ProvidersConfig) -> Vec<Self> {
        IMAGE_BACKENDS
            .iter()
            .map(Self::Preset)
            .chain(
                providers
                    .images
                    .iter()
                    .filter_map(|(name, def)| match def.resolve(name) {
                        Ok(endpoint) => Some(Self::Custom(endpoint)),
                        Err(error) => {
                            warn!(%error, "skipping invalid image endpoint");
                            None
                        }
                    }),
            )
            .collect()
    }

    pub fn find(name: &str, providers: &ProvidersConfig) -> Result<Self, AgentError> {
        Self::all(providers)
            .into_iter()
            .find(|backend| backend.name() == name)
            .ok_or_else(|| AgentError::Config {
                message: format!("`{name}` {UNKNOWN_BACKEND}"),
            })
    }

    /// The models it offers: the model file's for its name, default first,
    /// then a custom endpoint's own list.
    pub fn models(&self) -> Vec<String> {
        let current = crate::model_data::current();
        let mut catalog: Vec<&ImageModel> = current
            .image_models
            .iter()
            .filter(|entry| entry.backend == self.name())
            .collect();
        catalog.sort_by_key(|entry| !entry.default);
        let mut models: Vec<String> = catalog.into_iter().map(|entry| entry.id.clone()).collect();
        if let Self::Custom(endpoint) = self {
            for model in &endpoint.models {
                if !models.contains(model) {
                    models.push(model.clone());
                }
            }
        }
        models
    }

    /// Whether a credential is at hand, without refreshing or sending
    /// anything.
    pub fn ready(&self, dir: &StateDir) -> bool {
        self.ready_within(dir, None)
    }

    /// [`Self::ready`] with a credential that `limits` allow.
    fn ready_within(&self, dir: &StateDir, limits: Option<&EffectiveLimits>) -> bool {
        let own_key = || limits.is_none_or(|limits| check_own_key(limits, self.name()).is_ok());
        match self {
            Self::Preset(preset) => match preset.credential {
                ImageCredential::Subscription { provider } => {
                    oauth_provider_account(provider, limits).is_some()
                }
                ImageCredential::ProviderKey { provider } => {
                    api_key_provider_account(provider, limits).is_some()
                        || (stored_key(dir, preset.name).is_some() && own_key())
                }
                ImageCredential::OwnKey { env } => {
                    (stored_key(dir, preset.name).is_some() || env_key(env).is_some()) && own_key()
                }
            },
            Self::Custom(endpoint) => {
                match stored_key(dir, &endpoint.name).is_some()
                    || endpoint.configured_key().is_ok_and(|key| key.is_some())
                {
                    true => own_key(),
                    false => !endpoint.expects_key(),
                }
            }
        }
    }
}

/// Whether `limits` allow the key that `backend` alone uses.
fn check_own_key(limits: &EffectiveLimits, backend: &str) -> Result<(), Blocked> {
    let account = format!("{backend}:{IMAGE_KEY_ACCOUNT}");
    limits.check(LimitPart::ProviderAccount, &account)
}

/// Signs `backend` in with an account `limits` allow, refreshing a
/// subscription's token when it is due. Blocking: call it off the executor.
pub fn resolve_backend(
    dir: &StateDir,
    backend: &ImageBackend,
    limits: &EffectiveLimits,
) -> Result<ImageEndpoint, AgentError> {
    let wire = backend.wire();
    let endpoint = |base_url: &str, key: Option<String>, provider_account: String| ImageEndpoint {
        backend: backend.name().to_owned(),
        wire,
        base_url: base_url.trim_end_matches('/').to_owned(),
        headers: key.map(|key| auth_headers(wire, &key)).unwrap_or_default(),
        billing: Billing::Api,
        provider_account,
    };
    let missing = || AgentError::Config {
        message: format!(
            "image backend `{}` has no credential; {}",
            backend.name(),
            backend.login_hint()
        ),
    };
    match backend {
        ImageBackend::Preset(preset) => match preset.credential {
            ImageCredential::Subscription { provider } => {
                let (headers, provider_account) = responses::subscription_auth(provider, limits)?;
                Ok(ImageEndpoint {
                    headers,
                    billing: Billing::Subscription,
                    ..endpoint(preset.base_url, None, provider_account)
                })
            }
            ImageCredential::ProviderKey { provider } => {
                let own_key = stored_key(dir, preset.name)
                    .map(|key| check_own_key(limits, preset.name).map(|()| key));
                let unusable = match own_key {
                    Some(Ok(key)) => {
                        return Ok(endpoint(
                            preset.base_url,
                            Some(key),
                            KEYLESS_PROVIDER_ACCOUNT.into(),
                        ));
                    }
                    Some(Err(blocked)) => Refusal::from(blocked).into(),
                    None => missing(),
                };
                let provider_account = api_key_provider_account(provider, Some(limits))
                    .ok_or_else(|| {
                        no_account(limits, api_key_provider_account(provider, None), unusable)
                    })?;
                let key = provider_account.optional_api_key().ok_or_else(missing)?;
                Ok(endpoint(
                    preset.base_url,
                    Some(key.to_owned()),
                    provider_account.id.name.to_string(),
                ))
            }
            ImageCredential::OwnKey { env } => {
                let key = stored_key(dir, preset.name)
                    .or_else(|| env_key(env))
                    .ok_or_else(missing)?;
                check_own_key(limits, preset.name).map_err(Refusal::from)?;
                Ok(endpoint(
                    preset.base_url,
                    Some(key),
                    KEYLESS_PROVIDER_ACCOUNT.into(),
                ))
            }
        },
        ImageBackend::Custom(configured) => {
            let key = match stored_key(dir, &configured.name) {
                Some(key) => Some(key),
                None => configured
                    .configured_key()
                    .map_err(|error| AgentError::Config {
                        message: format!("image backend `{}`: {error}", configured.name),
                    })?,
            };
            match key {
                Some(_) => check_own_key(limits, &configured.name).map_err(Refusal::from)?,
                None if configured.expects_key() => return Err(missing()),
                None => {}
            }
            Ok(endpoint(
                configured.base_url.as_str(),
                key,
                KEYLESS_PROVIDER_ACCOUNT.into(),
            ))
        }
    }
}

/// How each wire carries a key.
fn auth_headers(wire: ImageWire, key: &str) -> Vec<(String, String)> {
    let (name, value) = match wire {
        ImageWire::Responses | ImageWire::Openai | ImageWire::Openrouter => {
            ("authorization", format!("Bearer {key}"))
        }
        ImageWire::Gemini => ("x-goog-api-key", key.to_owned()),
        ImageWire::Bfl => ("x-key", key.to_owned()),
        ImageWire::Fal => ("authorization", format!("Key {key}")),
    };
    vec![(name.to_owned(), value)]
}

fn stored_key(dir: &StateDir, name: &str) -> Option<String> {
    load_image_credentials(dir, name)
        .unwrap_or_else(|error| {
            warn!(%error, backend = name, "cannot read the saved image key");
            None
        })
        .map(|credentials| credentials.api_key)
        .filter(|key| !key.trim().is_empty())
}

fn env_key(variable: &str) -> Option<String> {
    global_env_value(variable)
        .ok()
        .flatten()
        .filter(|key| !key.trim().is_empty())
}

/// Where the model behind an image call was chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionSource {
    /// On the Images page of `/model`.
    Picked,
    /// By `[images] model`.
    Configured,
    /// The first signed-in backend's default.
    Automatic,
}

#[derive(Debug, Clone)]
pub struct ImageSelection {
    pub spec: ImageSpec,
    pub backend: ImageBackend,
    pub source: SelectionSource,
}

fn picked(dir: &StateDir) -> Option<ImageSpec> {
    read_selected_image_model(dir)?
        .parse()
        .inspect_err(|error| warn!(%error, "ignoring the picked image model"))
        .ok()
}

/// The model the next image call runs: the one picked in `/model`, else
/// `configured`, unless `limits` block it, else the first allowed one of a
/// backend that is signed in. Without an allowed one it is the model that
/// would run without limits, which the call is then refused.
pub fn select(
    dir: &StateDir,
    configured: Option<&ImageSpec>,
    providers: &ProvidersConfig,
    limits: &EffectiveLimits,
) -> Result<ImageSelection, AgentError> {
    let allowed =
        |spec: &ImageSpec| limits.allows(LimitPart::Model(ModelUse::Image), &spec.to_string());
    let explicit = picked(dir)
        .map(|spec| (spec, SelectionSource::Picked))
        .or_else(|| configured.map(|spec| (spec.clone(), SelectionSource::Configured)));
    let explicit = match explicit {
        Some((spec, source)) => Some(ImageSelection {
            backend: ImageBackend::find(&spec.backend, providers)?,
            spec,
            source,
        }),
        None => None,
    };
    if let Some(selection) = explicit.as_ref().filter(|choice| allowed(&choice.spec)) {
        return Ok(selection.clone());
    }
    let backends = ImageBackend::all(providers);
    let offered = |limits| {
        let ready = backends
            .iter()
            .filter(move |backend| backend.ready_within(dir, limits));
        ready.flat_map(|backend| {
            backend.models().into_iter().map(|model| ImageSelection {
                spec: ImageSpec::new(backend.name(), model),
                backend: backend.clone(),
                source: SelectionSource::Automatic,
            })
        })
    };
    offered(Some(limits))
        .find(|choice| allowed(&choice.spec))
        .or(explicit)
        .or_else(|| offered(None).next())
        .ok_or_else(|| AgentError::Config {
            message: NO_IMAGE_BACKEND.into(),
        })
}

/// Whether an image call could run at all: a model was picked, or some
/// backend has a credential. Sends nothing.
pub fn images_available(dir: &StateDir, providers: &ProvidersConfig) -> bool {
    read_selected_image_model(dir).is_some()
        || ImageBackend::all(providers)
            .iter()
            .any(|backend| backend.ready(dir))
}

/// One row of the Images page.
#[derive(Debug, Clone)]
pub struct ImageChoice {
    pub spec: ImageSpec,
    pub backend_display: String,
    pub entry: Option<ImageModel>,
    /// `None` when the backend is signed in, else what to do about it.
    pub login_hint: Option<String>,
}

impl ImageChoice {
    fn new(backend: &ImageBackend, model: String, login_hint: Option<String>) -> Self {
        Self {
            entry: image_entry(backend.name(), &[&model]),
            spec: ImageSpec::new(backend.name(), model),
            backend_display: backend.display_name().to_owned(),
            login_hint,
        }
    }

    /// The model file's name for the model, else its id. An id the file
    /// only prices, by the entry of a shorter one, stays as it is.
    pub fn label(&self) -> &str {
        self.entry
            .as_ref()
            .filter(|entry| entry.id == self.spec.model)
            .map_or(&self.spec.model, |entry| &entry.display_name)
    }

    /// Its list price in force now, in a few words.
    pub fn price(&self) -> Option<String> {
        let entry = self.entry.as_ref()?;
        price_summary(image_pricing(entry, Timestamp::now()))
    }
}

/// Every model of every backend, signed-in backends first, and the one
/// picked when only its backend's own list holds it.
pub fn choices(dir: &StateDir, providers: &ProvidersConfig) -> Vec<ImageChoice> {
    let picked = picked(dir);
    let mut rows: Vec<ImageChoice> = ImageBackend::all(providers)
        .into_iter()
        .flat_map(|backend| {
            let login_hint = (!backend.ready(dir)).then(|| backend.login_hint());
            let mut models = backend.models();
            if let Some(spec) = &picked
                && spec.backend == backend.name()
                && !models.contains(&spec.model)
            {
                models.push(spec.model.clone());
            }
            models
                .into_iter()
                .map(|model| ImageChoice::new(&backend, model, login_hint.clone()))
                .collect::<Vec<_>>()
        })
        .collect();
    rows.sort_by_key(|row| row.login_hint.is_some());
    rows
}

/// The image models the signed-in backends list beyond [`choices`].
#[derive(Debug, Default)]
pub struct DiscoveredImages {
    pub choices: Vec<ImageChoice>,
    /// Each backend that did not list its models, by display name, and why.
    pub failures: Vec<(String, String)>,
}

/// Asks every signed-in backend that has a list for its image models.
/// [`select`] never takes one of these unasked. No limits apply: the user
/// asks, never an agent.
pub async fn discover(dir: &StateDir, providers: &ProvidersConfig) -> DiscoveredImages {
    let known = choices(dir, providers);
    discover_from(dir, ImageBackend::all(providers), &known).await
}

async fn discover_from(
    dir: &StateDir,
    backends: Vec<ImageBackend>,
    known: &[ImageChoice],
) -> DiscoveredImages {
    let asked = backends
        .into_iter()
        .filter(|backend| lists_image_models(backend.wire()) && backend.ready(dir))
        .map(|backend| async move {
            let listed = match resolve_backend(dir, &backend, &EffectiveLimits::default()) {
                Ok(endpoint) => image_models(&endpoint, matches!(backend, ImageBackend::Custom(_)))
                    .await
                    .map_err(|error| error.to_string()),
                Err(error) => Err(error.to_string()),
            };
            (backend, listed)
        });
    let mut discovered = DiscoveredImages::default();
    for (backend, listed) in join_all(asked).await {
        match listed {
            Ok(models) => {
                discovered.choices.extend(
                    models
                        .into_iter()
                        .map(|model| ImageChoice::new(&backend, model.id, None))
                        .filter(|choice| {
                            known.iter().all(|known| known.spec != choice.spec)
                                && choice.spec.to_string().parse::<ImageSpec>().is_ok()
                        }),
                );
            }
            Err(error) => {
                warn!(backend = backend.name(), %error, "an image backend did not list its models");
                discovered
                    .failures
                    .push((backend.display_name().to_owned(), error));
            }
        }
    }
    discovered
}

/// Whether `spec`'s backend exists and is signed in, for `/model` to say so
/// before a call fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendStatus {
    Ready,
    SignedOut(String),
    Unknown(String),
}

pub fn backend_status(
    dir: &StateDir,
    spec: &ImageSpec,
    providers: &ProvidersConfig,
) -> BackendStatus {
    match ImageBackend::find(&spec.backend, providers) {
        Ok(backend) if backend.ready(dir) => BackendStatus::Ready,
        Ok(backend) => BackendStatus::SignedOut(backend.login_hint()),
        Err(error) => BackendStatus::Unknown(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use caudra_config::images::{ImageSpec, ImageWire};
    use caudra_config::limits::{EffectiveLimits, Level, LevelOwner};
    use caudra_config::providers::ProvidersConfig;
    use caudra_storage::StateDir;
    use caudra_storage::auth::save_image_credentials;
    use caudra_storage::images::persist_selected_image_model;
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        ImageBackend, SelectionSource, UNKNOWN_BACKEND, auth_headers, choices, discover_from,
        resolve_backend, select,
    };
    use crate::AgentError;
    use crate::providers::test_support::serve;

    const KEY: &str = "test-image-key";
    const PICKED: &str = "bfl/flux-2-pro";
    const STATUS_OK: u16 = 200;
    const STATUS_UNAVAILABLE: u16 = 503;
    const CONFIGURED: &str = "openai/gpt-image-2.5-flare";
    const LOCAL: &str = "[images.local]\nwire = \"openai\"\nbase_url = \"http://127.0.0.1:8080/v1/\"\nmodels = [\"sd-turbo\"]\n";
    const DECLARED: &str = "local/sd-turbo";
    const DISCOVERED: &str = "local/flux-new";

    fn held_to(limits: Value) -> EffectiveLimits {
        let limits = serde_json::from_value(limits).unwrap();
        let level = Level::new(LevelOwner::Task("test".into()), limits).unwrap();
        EffectiveLimits::new(vec![Arc::new(level)])
    }

    fn state() -> (TempDir, StateDir) {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        (tmp, dir)
    }

    fn providers(tables: &str) -> ProvidersConfig {
        toml::from_str(&format!("version = 1\n{tables}")).unwrap()
    }

    #[test_case(ImageWire::Openai, "authorization", "Bearer test-image-key"; "openai")]
    #[test_case(ImageWire::Openrouter, "authorization", "Bearer test-image-key"; "openrouter")]
    #[test_case(ImageWire::Gemini, "x-goog-api-key", KEY; "gemini")]
    #[test_case(ImageWire::Bfl, "x-key", KEY; "bfl")]
    #[test_case(ImageWire::Fal, "authorization", "Key test-image-key"; "fal")]
    fn each_wire_carries_the_key_its_own_way(wire: ImageWire, header: &str, value: &str) {
        assert_eq!(
            auth_headers(wire, KEY),
            vec![(header.to_owned(), value.to_owned())]
        );
    }

    #[test_case(Some(PICKED), Some(CONFIGURED), PICKED, SelectionSource::Picked; "picked_wins")]
    #[test_case(None, Some(CONFIGURED), CONFIGURED, SelectionSource::Configured; "configured")]
    fn an_explicit_choice_is_taken_as_is(
        picked: Option<&str>,
        configured: Option<&str>,
        expected: &str,
        source: SelectionSource,
    ) {
        let (_tmp, dir) = state();
        persist_selected_image_model(&dir, picked).unwrap();
        let configured: Option<ImageSpec> = configured.map(|spec| spec.parse().unwrap());
        let selection = select(
            &dir,
            configured.as_ref(),
            &ProvidersConfig::default(),
            &EffectiveLimits::default(),
        )
        .unwrap();
        assert_eq!(selection.spec.to_string(), expected);
        assert_eq!(selection.source, source);
    }

    #[test]
    fn an_unknown_backend_is_named() {
        let (_tmp, dir) = state();
        let configured: ImageSpec = "midjourney/v8".parse().unwrap();
        let error = select(
            &dir,
            Some(&configured),
            &ProvidersConfig::default(),
            &EffectiveLimits::default(),
        )
        .unwrap_err();
        assert!(error.to_string().contains(UNKNOWN_BACKEND), "{error}");
    }

    #[test_case(PICKED, "local/*", DECLARED, SelectionSource::Automatic; "another_is_allowed")]
    #[test_case(DISCOVERED, DECLARED, DECLARED, SelectionSource::Automatic; "only_its_backend_lists_it")]
    #[test_case(PICKED, "nobody/*", PICKED, SelectionSource::Picked; "none_is_allowed")]
    fn a_blocked_choice_gives_way_to_an_allowed_model(
        picked: &str,
        allowed: &str,
        expected: &str,
        source: SelectionSource,
    ) {
        let (_tmp, dir) = state();
        persist_selected_image_model(&dir, Some(picked)).unwrap();
        let limits = held_to(json!({"models": {"images": {"only": [allowed]}}}));
        let selection = select(&dir, None, &providers(LOCAL), &limits).unwrap();
        assert_eq!(selection.spec.to_string(), expected);
        assert_eq!(selection.source, source);
    }

    #[test_case("bfl"; "of_a_backend_that_only_draws")]
    #[test_case("openai"; "of_a_chat_provider")]
    fn a_space_blocks_the_key_an_image_backend_has_for_itself(name: &str) {
        let (_tmp, dir) = state();
        save_image_credentials(&dir, name, KEY).unwrap();
        let backend = ImageBackend::find(name, &ProvidersConfig::default()).unwrap();
        let limits = held_to(json!({"provider_accounts": {"except": [format!("{name}:*")]}}));
        assert!(backend.ready(&dir));
        assert!(!backend.ready_within(&dir, Some(&limits)));
        assert!(matches!(
            resolve_backend(&dir, &backend, &limits),
            Err(AgentError::Refused(_))
        ));
    }

    #[test]
    fn a_saved_key_signs_an_own_key_backend() {
        let (_tmp, dir) = state();
        save_image_credentials(&dir, "bfl", KEY).unwrap();
        let backend = ImageBackend::find("bfl", &ProvidersConfig::default()).unwrap();
        assert!(backend.ready(&dir));
        let endpoint = resolve_backend(&dir, &backend, &EffectiveLimits::default()).unwrap();
        assert_eq!(endpoint.headers, auth_headers(ImageWire::Bfl, KEY));
        assert_eq!(endpoint.base_url, "https://api.bfl.ai/v1");
    }

    #[test_case(STATUS_OK, &["local/flux-new"], 0; "listed")]
    #[test_case(STATUS_UNAVAILABLE, &[], 1; "refused")]
    fn discovery_adds_the_labelled_models_a_backend_lists_beyond_its_own(
        status: u16,
        expected: &[&str],
        failures: usize,
    ) {
        let (_tmp, dir) = state();
        let reply = serde_json::json!({"data": [
            {"id": "sd-turbo", "supported_endpoints": ["/v1/images/generations"]},
            {"id": "flux-new", "supported_endpoints": ["/v1/images/generations"]},
            {"id": "white space", "supported_endpoints": ["/v1/images/generations"]},
            {"id": "chat", "supported_endpoints": ["/v1/chat/completions"]},
            {"id": "silent-image"}
        ]});
        let (base_url, _requests) = serve(status, &reply.to_string());
        let providers = providers(&format!(
            "[images.local]\nwire = \"openai\"\nbase_url = \"{base_url}\"\nmodels = [\"sd-turbo\"]\n"
        ));
        let local = ImageBackend::find("local", &providers).unwrap();
        let known = choices(&dir, &providers);
        let discovered = smol::block_on(discover_from(&dir, vec![local], &known));
        let specs: Vec<String> = discovered
            .choices
            .iter()
            .map(|choice| choice.spec.to_string())
            .collect();
        assert_eq!(specs, expected);
        assert_eq!(discovered.failures.len(), failures);
    }

    #[test]
    fn a_picked_model_only_its_backend_lists_stays_a_choice() {
        let (_tmp, dir) = state();
        let providers = providers(
            "[images.local]\nwire = \"openai\"\nbase_url = \"http://127.0.0.1:9/v1\"\nmodels = [\"sd-turbo\"]\n",
        );
        let offered = || {
            choices(&dir, &providers)
                .iter()
                .any(|choice| choice.spec.to_string() == DISCOVERED)
        };
        assert!(!offered());

        persist_selected_image_model(&dir, Some(DISCOVERED)).unwrap();

        assert!(offered());
    }

    #[test]
    fn a_keyless_custom_endpoint_sends_no_credential() {
        let (_tmp, dir) = state();
        let backend = ImageBackend::find("local", &providers(LOCAL)).unwrap();
        assert_eq!(backend.models(), ["sd-turbo"]);
        let endpoint = resolve_backend(&dir, &backend, &EffectiveLimits::default()).unwrap();
        assert!(endpoint.headers.is_empty());
        assert_eq!(endpoint.base_url, "http://127.0.0.1:8080/v1");
    }

    #[test]
    fn a_custom_endpoint_without_its_key_is_refused() {
        let (_tmp, dir) = state();
        let providers = providers(
            "[images.together]\nwire = \"openai\"\nbase_url = \"https://api.together.xyz/v1\"\napi_key = \"{env:CAUDRA_TEST_UNSET_IMAGE_KEY}\"\n",
        );
        let backend = ImageBackend::find("together", &providers).unwrap();
        assert!(!backend.ready(&dir));
        let error = resolve_backend(&dir, &backend, &EffectiveLimits::default()).unwrap_err();
        assert!(
            error.to_string().contains("CAUDRA_TEST_UNSET_IMAGE_KEY"),
            "{error}"
        );
    }

    #[test]
    fn an_unreadable_key_file_is_named() {
        let (tmp, dir) = state();
        let path = tmp.path().display().to_string();
        let providers = providers(&format!(
            "[images.together]\nwire = \"openai\"\nbase_url = \"https://api.together.xyz/v1\"\napi_key = \"{{file:{path}}}\"\n"
        ));
        let backend = ImageBackend::find("together", &providers).unwrap();
        assert!(!backend.ready(&dir));
        let error = resolve_backend(&dir, &backend, &EffectiveLimits::default()).unwrap_err();
        assert!(error.to_string().contains(&path), "{error}");
    }
}
