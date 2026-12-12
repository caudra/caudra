//! `POST /api/hub-provider-accounts/providers`: adds a custom provider to the hub's
//! own `providers.toml`, as `caudra auth login` does, so its provider accounts can
//! be lent. A key for it is an ordinary provider account, signed in to through the
//! hub's logins; a provider saved without one runs with no key. Also what
//! the hub tells a node of its own custom providers, and what a node builds
//! from it.

use std::collections::BTreeMap;
use std::fmt::Display;
use std::str::FromStr;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use caudra_config::interpolation::holds_reference;
use caudra_config::providers::{
    ModelDef, ModelFields, ModelPurpose, Protocol, ProviderDef, ProvidersFile, ProvidersFileError,
    PurposeModels, custom_provider_def, custom_provider_slug,
};
use caudra_link::control::{
    HUB_PROVIDER_VERSION, HubModel, HubModelFields, HubProvider, REFUSED_PROTOCOL, REFUSED_PURPOSES,
};
use caudra_providers::provider_accounts::hub::{
    CustomProvider, custom_provider, names_own_provider,
};
use http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::blocking;
use crate::auth::Principal;
use crate::manage::ManageGuard;
use crate::manage::providers::{Refusal, save_provider};
use crate::precondition::refused;
use crate::routes::AppState;

pub(crate) const HUB_PROVIDERS_PATH: &str = "/api/hub-provider-accounts/providers";
const INVALID_BODY: &str = "the body must name a provider, its protocol, and its base URL";
const INVALID_BODY_KIND: &str = "invalid_body";
const INVALID_DEFINITION: &str = "a node would refuse this provider";
const REFERENCE: &str = "no field of a provider the hub lends can read a variable or a file";
/// Why a definition may not leave the hub: a field reads a variable or a
/// file.
pub(crate) const REFERENCE_KIND: &str = "reference";
const NOT_SAVED: &str = "could not save providers.toml";
const NOT_SAVED_KIND: &str = "not_saved";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Add {
    name: String,
    protocol: String,
    base_url: String,
    #[serde(default)]
    models: Vec<String>,
    /// Whether it signs in with a key, which the hub's logins store next.
    #[serde(default)]
    keyed: bool,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct Added {
    pub provider: String,
}

/// `POST /api/hub-provider-accounts/providers`: saves a new custom provider under
/// the slug its name gives, refused when a provider already answers to it
/// or when a node would refuse its definition.
pub(super) async fn add(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    body: Bytes,
) -> Response {
    if let Err(refusal) = super::api::links(&state) {
        return *refusal;
    }
    let Ok(asked) = serde_json::from_slice::<Add>(&body) else {
        return refused(StatusCode::BAD_REQUEST, INVALID_BODY, INVALID_BODY_KIND);
    };
    let name = asked.name.trim().to_owned();
    let slug = match custom_provider_slug(&name) {
        Ok(slug) => slug,
        Err(error) => {
            return refused(
                StatusCode::UNPROCESSABLE_ENTITY,
                &error.to_string(),
                INVALID_BODY_KIND,
            );
        }
    };
    let models: Vec<String> = asked
        .models
        .iter()
        .map(|model| model.trim().to_owned())
        .filter(|model| !model.is_empty())
        .collect();
    let base_url = asked.base_url.trim().to_owned();
    let Ok(protocol) = Protocol::from_str(&asked.protocol) else {
        return refused(
            StatusCode::UNPROCESSABLE_ENTITY,
            INVALID_DEFINITION,
            REFUSED_PROTOCOL,
        );
    };
    let definition = custom_provider_def(&slug, name, protocol, base_url, models, asked.keyed);
    if let Err(code) =
        CustomProvider::of(&slug, &definition).map_or(Err(INVALID_BODY_KIND), exported)
    {
        let message = if code == REFERENCE_KIND {
            REFERENCE
        } else {
            INVALID_DEFINITION
        };
        return refused(StatusCode::UNPROCESSABLE_ENTITY, message, code);
    }
    let saved = blocking(move || save_new(&slug, &definition).map(|()| slug)).await;
    match saved {
        Ok(Ok(provider)) => {
            tracing::info!(acting = ?principal.acting(), %provider, keyed = asked.keyed, "added a custom provider to the hub");
            (StatusCode::CREATED, Json(Added { provider })).into_response()
        }
        Ok(Err(refusal)) => refusal.into(),
        Err(error) => not_saved(&error),
    }
}

/// Saves `definition` under `slug` unless a provider answers to it,
/// against the file as it was read, so of two requests for one slug the
/// second finds it taken, and one for another slug reads the file again.
fn save_new(slug: &str, definition: &ProviderDef) -> Result<(), Refusal> {
    save_provider(slug, None, &ManageGuard::Own, |file, broken| {
        if names_own_provider(slug) || file.get(slug).is_some() || broken.contains_key(slug) {
            return Err(Refusal::Taken);
        }
        file.upsert(slug.to_owned(), definition.clone())
            .map_err(Refusal::File)
    })
    .map(|((), _)| ())
}

/// What the hub may tell a node of each of its own custom providers, read
/// from `providers.toml` as written, so no reference is ever expanded: the
/// definition, or the code that says why none may leave the hub.
#[derive(Default)]
pub(super) struct Exports(BTreeMap<String, Result<HubProvider, &'static str>>);

impl Exports {
    pub(super) fn read() -> Result<Self, ProvidersFileError> {
        Ok(Self::of(&ProvidersFile::load()?))
    }

    /// What `file` lends, as edited before it is saved.
    pub(super) fn of(file: &ProvidersFile) -> Self {
        let written = file.written();
        Self(
            written
                .providers
                .keys()
                .filter_map(|slug| custom_provider(written, slug))
                .map(|defined| (defined.slug.clone(), exported(defined)))
                .collect(),
        )
    }

    /// The definition a node gets for `slug`, `None` for a provider that
    /// is not one of the hub's own or that may not leave the hub.
    pub(super) fn definition(&self, slug: &str) -> Option<&HubProvider> {
        self.0.get(slug).and_then(|exported| exported.as_ref().ok())
    }

    /// Why the hub keeps `slug`'s definition, and so its provider accounts, to
    /// itself.
    pub(super) fn refusal(&self, slug: &str) -> Option<&'static str> {
        self.0
            .get(slug)
            .and_then(|exported| exported.as_ref().err().copied())
    }
}

/// `defined` as a node gets it, or the code that keeps it on the hub.
pub(super) fn exported(defined: CustomProvider) -> Result<HubProvider, &'static str> {
    let provider = wire(defined);
    if references(&provider) {
        return Err(REFERENCE_KIND);
    }
    provider.problem().map_or(Ok(provider), Err)
}

/// `defined` as the link spells it.
fn wire(defined: CustomProvider) -> HubProvider {
    let CustomProvider {
        slug,
        name,
        protocol,
        base_url,
        discover_models,
        default_model,
        purposes,
        model_defaults,
        models,
    } = defined;
    HubProvider {
        version: HUB_PROVIDER_VERSION,
        slug,
        name,
        protocol: protocol.as_str().to_owned(),
        base_url,
        discover_models,
        default_model,
        purposes: purposes
            .into_iter()
            .map(|(purpose, models)| {
                let models = models.iter().map(str::to_owned).collect();
                (purpose.as_str().to_owned(), models)
            })
            .collect(),
        model_defaults: model_defaults.map(wire_fields),
        model_list: models
            .into_iter()
            .map(|model| HubModel {
                id: model.id,
                fields: wire_fields(model.fields),
            })
            .collect(),
        origin: None,
        unknown: BTreeMap::new(),
    }
}

/// The provider a node builds from `told`, which
/// [`HubProvider::problem`] took, or the code that refuses it.
pub(super) fn received(told: HubProvider) -> Result<CustomProvider, &'static str> {
    let protocol = Protocol::from_str(&told.protocol).map_err(|_| REFUSED_PROTOCOL)?;
    let purposes = told
        .purposes
        .into_iter()
        .map(|(purpose, models)| {
            ModelPurpose::from_str(&purpose)
                .ok()
                .filter(|purpose| ModelPurpose::CLASSES.contains(purpose))
                .zip(PurposeModels::new(models))
                .ok_or(REFUSED_PURPOSES)
        })
        .collect::<Result<_, _>>()?;
    Ok(CustomProvider {
        slug: told.slug,
        name: told.name,
        protocol,
        base_url: told.base_url,
        discover_models: told.discover_models,
        default_model: told.default_model,
        purposes,
        model_defaults: told.model_defaults.map(model_fields),
        models: told
            .model_list
            .into_iter()
            .map(|model| ModelDef {
                id: model.id,
                fields: model_fields(model.fields),
            })
            .collect(),
    })
}

fn wire_fields(fields: ModelFields) -> HubModelFields {
    let ModelFields {
        context_window,
        max_output_tokens,
        supports_tool_examples,
        supports_thinking,
        requires_thinking,
        supports_vision,
        supports_pdf,
        supports_cache_breakpoints,
        reasoning_options,
        pricing_input,
        pricing_output,
        pricing_cache_write,
        pricing_cache_read,
        pricing_fast_input,
        pricing_fast_output,
    } = fields;
    HubModelFields {
        context_window,
        max_output_tokens,
        supports_tool_examples,
        supports_thinking,
        requires_thinking,
        supports_vision,
        supports_pdf,
        supports_cache_breakpoints,
        reasoning_options,
        pricing_input,
        pricing_output,
        pricing_cache_write,
        pricing_cache_read,
        pricing_fast_input,
        pricing_fast_output,
        unknown: BTreeMap::new(),
    }
}

/// What a node declares of a model from what the hub told, whose
/// `unknown` [`HubProvider::problem`] refused.
fn model_fields(fields: HubModelFields) -> ModelFields {
    let HubModelFields {
        context_window,
        max_output_tokens,
        supports_tool_examples,
        supports_thinking,
        requires_thinking,
        supports_vision,
        supports_pdf,
        supports_cache_breakpoints,
        reasoning_options,
        pricing_input,
        pricing_output,
        pricing_cache_write,
        pricing_cache_read,
        pricing_fast_input,
        pricing_fast_output,
        unknown: _,
    } = fields;
    ModelFields {
        context_window,
        max_output_tokens,
        supports_tool_examples,
        supports_thinking,
        requires_thinking,
        supports_vision,
        supports_pdf,
        supports_cache_breakpoints,
        reasoning_options,
        pricing_input,
        pricing_output,
        pricing_cache_write,
        pricing_cache_read,
        pricing_fast_input,
        pricing_fast_output,
    }
}

/// Whether any text of `provider` reads a variable or a file, as a
/// definition that does not serialize is taken to: the hub never sends
/// one, and a node never takes one.
pub(super) fn references(provider: &HubProvider) -> bool {
    serde_json::to_value(provider).map_or(true, |value| reads_reference(&value))
}

fn reads_reference(value: &Value) -> bool {
    match value {
        Value::String(text) => holds_reference(text),
        Value::Array(items) => items.iter().any(reads_reference),
        Value::Object(fields) => fields.values().any(reads_reference),
        Value::Null | Value::Bool(_) | Value::Number(_) => false,
    }
}

fn not_saved(error: &dyn Display) -> Response {
    tracing::error!(%error, "{NOT_SAVED}");
    refused(StatusCode::INTERNAL_SERVER_ERROR, NOT_SAVED, NOT_SAVED_KIND)
}

#[cfg(test)]
pub(super) mod tests {
    use std::collections::HashMap;

    use caudra_link::control::HUB_PROVIDER_PURPOSES;
    use caudra_storage::thinking::{ReasoningOption, ReasoningOptions};
    use test_case::test_case;

    use super::*;

    pub(in crate::link) const NINFER: &str = "ninfer-4090";
    pub(in crate::link) const NINFER_MODEL: &str = "qwen3.8-27b";
    pub(in crate::link) const NINFER_EFFORTS: [&str; 4] = ["none", "low", "medium", "xhigh"];
    pub(in crate::link) const NINFER_WINDOW: u32 = 262_144;
    pub(in crate::link) const NINFER_OUTPUT: u32 = 32_768;
    const NINFER_NAME: &str = "Custom (ninfer-4090)";
    const NINFER_URL: &str = "https://ninfer.example.com/v1";
    const NINFER_KEY_ENV: &str = "NINFER_4090_API_KEY";
    const NINFER_KEY: &str = "sk-canary-ninfer";
    const FAST_MODEL: &str = "qwen3.8-4b";
    const FALLBACK_MODEL: &str = "qwen3.8-14b";
    const MODEL_WINDOW: u32 = 131_072;
    const MODEL_OUTPUT: u32 = 8_192;
    const BUDGET_FLOOR: u32 = 1_024;
    const PRICE: f64 = 0.4;
    const REFERENCE_TEXT: &str = "{env:NINFER_4090_API_KEY}";

    /// The `ninfer-4090` table of a hub's `providers.toml`: every field it
    /// lends set, and the key and variable it never lends.
    pub(in crate::link) fn ninfer() -> ProviderDef {
        let purpose = |models: &[&str]| {
            PurposeModels::new(models.iter().map(|model| (*model).to_owned()).collect()).unwrap()
        };
        ProviderDef {
            display_name: Some(NINFER_NAME.to_owned()),
            protocol: Some(Protocol::OpenaiResponses),
            base_url: Some(NINFER_URL.to_owned()),
            api_key_env: Some(NINFER_KEY_ENV.to_owned()),
            api_key: Some(NINFER_KEY.to_owned()),
            default_model: Some(format!("{NINFER}/{NINFER_MODEL}")),
            discover_models: true,
            model_defaults: Some(ModelFields {
                context_window: Some(NINFER_WINDOW),
                max_output_tokens: Some(NINFER_OUTPUT),
                supports_thinking: Some(true),
                supports_cache_breakpoints: Some(true),
                reasoning_options: Some(ReasoningOptions::new(vec![ReasoningOption::Effort {
                    values: NINFER_EFFORTS.map(str::to_owned).to_vec(),
                }])),
                ..ModelFields::default()
            }),
            purposes: HashMap::from([
                (ModelPurpose::Fast, purpose(&[FAST_MODEL])),
                (ModelPurpose::Best, purpose(&[NINFER_MODEL, FALLBACK_MODEL])),
            ]),
            models: vec![ModelDef {
                id: FAST_MODEL.to_owned(),
                fields: ModelFields {
                    context_window: Some(MODEL_WINDOW),
                    max_output_tokens: Some(MODEL_OUTPUT),
                    supports_tool_examples: Some(true),
                    supports_thinking: Some(true),
                    requires_thinking: Some(false),
                    supports_vision: Some(false),
                    supports_pdf: Some(true),
                    supports_cache_breakpoints: Some(false),
                    reasoning_options: Some(ReasoningOptions::new(vec![
                        ReasoningOption::Toggle,
                        ReasoningOption::BudgetTokens {
                            min: Some(BUDGET_FLOOR),
                            max: Some(MODEL_OUTPUT),
                        },
                    ])),
                    pricing_input: Some(PRICE),
                    pricing_output: Some(PRICE),
                    pricing_cache_write: Some(PRICE),
                    pricing_cache_read: Some(PRICE),
                    pricing_fast_input: Some(PRICE),
                    pricing_fast_output: Some(PRICE),
                },
            }],
            ..ProviderDef::default()
        }
    }

    pub(in crate::link) fn told(definition: &ProviderDef) -> Result<HubProvider, &'static str> {
        exported(CustomProvider::of(NINFER, definition).unwrap())
    }

    /// Every field the hub lends reaches the node as the hub wrote it, and
    /// neither the key nor the variable that holds it leaves the hub.
    #[test]
    fn a_definition_crosses_the_link_whole_but_for_how_it_signs_in() {
        let wire = serde_json::to_string(&told(&ninfer()).unwrap()).unwrap();

        let held = received(serde_json::from_str(&wire).unwrap())
            .unwrap()
            .definition();

        let expected = ProviderDef {
            api_key_env: None,
            api_key: None,
            ..ninfer()
        };
        assert_eq!(
            serde_json::to_value(held).unwrap(),
            serde_json::to_value(expected).unwrap()
        );
        for secret in [NINFER_KEY_ENV, NINFER_KEY] {
            assert!(!wire.contains(secret), "{secret} in {wire}");
        }
    }

    #[test]
    fn the_link_names_the_purposes_a_provider_classifies_models_by() {
        assert_eq!(
            HUB_PROVIDER_PURPOSES,
            ModelPurpose::CLASSES.map(ModelPurpose::as_str)
        );
    }

    #[test_case(|definition| definition.display_name = Some(REFERENCE_TEXT.to_owned()) ; "name")]
    #[test_case(|definition| definition.default_model = Some(REFERENCE_TEXT.to_owned()) ; "default_model")]
    #[test_case(|definition| { definition.purposes.insert(ModelPurpose::Fast, PurposeModels::new(vec![REFERENCE_TEXT.to_owned()]).unwrap()); } ; "purpose_model")]
    #[test_case(|definition| definition.models[0].id = REFERENCE_TEXT.to_owned() ; "model_id")]
    #[test_case(|definition| definition.model_defaults.as_mut().unwrap().reasoning_options = Some(ReasoningOptions::new(vec![ReasoningOption::Effort { values: vec![REFERENCE_TEXT.to_owned()] }])) ; "effort_level")]
    fn a_definition_that_reads_a_variable_stays_on_the_hub(change: fn(&mut ProviderDef)) {
        let mut definition = ninfer();
        change(&mut definition);

        assert_eq!(told(&definition), Err(REFERENCE_KIND));
    }
}
