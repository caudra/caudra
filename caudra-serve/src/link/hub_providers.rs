//! `POST /api/hub-credentials/providers`: adds a custom provider to the hub's
//! own `providers.toml`, as `caudra auth login` does, so its credentials can
//! be lent. A key for it is an ordinary credential, signed in to through the
//! hub's logins; a provider saved without one runs with no key.

use std::collections::BTreeMap;
use std::fmt::Display;
use std::str::FromStr;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use caudra_config::atomic_file::AtomicFileError;
use caudra_config::interpolation::holds_reference;
use caudra_config::providers::{
    Protocol, ProviderDef, ProvidersFile, ProvidersFileError, custom_provider_def,
    custom_provider_slug,
};
use caudra_link::control::{HUB_PROVIDER_VERSION, HubProvider};
use caudra_providers::credentials::hub::{CustomProvider, custom_provider, names_own_provider};
use http::StatusCode;
use serde::{Deserialize, Serialize};

use super::blocking;
use crate::auth::Principal;
use crate::precondition::refused;
use crate::routes::AppState;

pub(crate) const HUB_PROVIDERS_PATH: &str = "/api/hub-credentials/providers";
const INVALID_BODY: &str = "the body must name a provider, its protocol, and its base URL";
const INVALID_BODY_KIND: &str = "invalid_body";
const TAKEN: &str = "a provider already answers to this name";
const TAKEN_KIND: &str = "taken";
const INVALID_DEFINITION: &str = "a node would refuse this provider";
const REFERENCE: &str =
    "a hub provider's name, base URL, and models cannot read a variable or a file";
/// Why a definition may not leave the hub: a field reads a variable or a
/// file.
pub(crate) const REFERENCE_KIND: &str = "reference";
const NOT_SAVED: &str = "could not save providers.toml";
const BUSY: &str = "providers.toml kept changing while the provider was saved; try again";
const BUSY_KIND: &str = "busy";
/// How many times a save reads the file again after another edit changed it.
const SAVE_ATTEMPTS: usize = 3;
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

/// `POST /api/hub-credentials/providers`: saves a new custom provider under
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
    let defined = HubProvider {
        version: HUB_PROVIDER_VERSION,
        slug: slug.clone(),
        name: name.clone(),
        protocol: asked.protocol.clone(),
        base_url: base_url.clone(),
        models: models.clone(),
    };
    if references(&defined) {
        return refused(StatusCode::UNPROCESSABLE_ENTITY, REFERENCE, REFERENCE_KIND);
    }
    let protocol = match (defined.problem(), Protocol::from_str(&asked.protocol)) {
        (None, Ok(protocol)) => protocol,
        (problem, _) => {
            return refused(
                StatusCode::UNPROCESSABLE_ENTITY,
                INVALID_DEFINITION,
                problem.unwrap_or(INVALID_BODY_KIND),
            );
        }
    };
    let definition = custom_provider_def(&slug, name, protocol, base_url, models, asked.keyed);
    let saved = blocking(move || save_new(&slug, &definition).map(|()| slug)).await;
    match saved {
        Ok(Ok(provider)) => {
            tracing::info!(acting = ?principal.acting(), %provider, keyed = asked.keyed, "added a custom provider to the hub");
            (StatusCode::CREATED, Json(Added { provider })).into_response()
        }
        Ok(Err(NotAdded::Taken)) => refused(StatusCode::CONFLICT, TAKEN, TAKEN_KIND),
        Ok(Err(NotAdded::Busy)) => refused(StatusCode::CONFLICT, BUSY, BUSY_KIND),
        Ok(Err(NotAdded::File(error))) => not_saved(&error.redacted()),
        Err(error) => not_saved(&error),
    }
}

enum NotAdded {
    Taken,
    /// Other edits kept changing the file between each read and its save.
    Busy,
    File(ProvidersFileError),
}

/// Saves `definition` under `slug` unless a provider answers to it,
/// against the file as it was read, so of two requests for one slug the
/// second finds it taken, and one for another slug reads the file again.
fn save_new(slug: &str, definition: &ProviderDef) -> Result<(), NotAdded> {
    for _ in 0..SAVE_ATTEMPTS {
        let mut file = ProvidersFile::load().map_err(NotAdded::File)?;
        if names_own_provider(slug) || file.get(slug).is_some() {
            return Err(NotAdded::Taken);
        }
        file.upsert(slug.to_owned(), definition.clone())
            .map_err(NotAdded::File)?;
        match file.save() {
            Ok(()) => return Ok(()),
            Err(ProvidersFileError::File(AtomicFileError::Conflict { .. })) => {}
            Err(error) => return Err(NotAdded::File(error)),
        }
    }
    Err(NotAdded::Busy)
}

/// What the hub may tell a node of each of its own custom providers, read
/// from `providers.toml` as written, so no reference is ever expanded: the
/// definition, or the code that says why none may leave the hub.
#[derive(Default)]
pub(super) struct Exports(BTreeMap<String, Result<HubProvider, &'static str>>);

impl Exports {
    pub(super) fn read() -> Result<Self, ProvidersFileError> {
        let file = ProvidersFile::load()?;
        let written = file.written();
        Ok(Self(
            written
                .providers
                .keys()
                .filter_map(|slug| custom_provider(written, slug))
                .map(|defined| (defined.slug.clone(), exported(defined)))
                .collect(),
        ))
    }

    /// The definition a node gets for `slug`, `None` for a provider that
    /// is not one of the hub's own or that may not leave the hub.
    pub(super) fn definition(&self, slug: &str) -> Option<&HubProvider> {
        self.0.get(slug).and_then(|exported| exported.as_ref().ok())
    }

    /// Why the hub keeps `slug`'s definition, and so its credentials, to
    /// itself.
    pub(super) fn refusal(&self, slug: &str) -> Option<&'static str> {
        self.0
            .get(slug)
            .and_then(|exported| exported.as_ref().err().copied())
    }
}

fn exported(defined: CustomProvider) -> Result<HubProvider, &'static str> {
    let provider = HubProvider {
        version: HUB_PROVIDER_VERSION,
        protocol: defined.protocol.as_str().to_owned(),
        slug: defined.slug,
        name: defined.name,
        base_url: defined.base_url,
        models: defined.models,
    };
    if references(&provider) {
        return Err(REFERENCE_KIND);
    }
    provider.problem().map_or(Ok(provider), Err)
}

/// Whether a field a node would get reads a variable or a file.
fn references(provider: &HubProvider) -> bool {
    [&provider.name, &provider.base_url]
        .into_iter()
        .chain(&provider.models)
        .any(|field| holds_reference(field))
}

fn not_saved(error: &dyn Display) -> Response {
    tracing::error!(%error, "{NOT_SAVED}");
    refused(StatusCode::INTERNAL_SERVER_ERROR, NOT_SAVED, NOT_SAVED_KIND)
}
