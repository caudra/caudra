//! `POST /api/hub-accounts/providers`: adds a custom provider to the hub's
//! own `providers.toml`, as `caudra auth login` does, so its accounts can
//! be lent. A key for it is an ordinary account, signed in to through the
//! hub's logins; a provider saved without one runs with no key.

use std::fmt::Display;
use std::str::FromStr;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use caudra_config::providers::{
    Protocol, custom_provider_def, custom_provider_slug, save_custom_provider,
};
use caudra_link::control::{HUB_PROVIDER_VERSION, HubProvider};
use caudra_providers::accounts::hub::names_own_provider;
use http::StatusCode;
use serde::{Deserialize, Serialize};

use super::blocking;
use crate::auth::Principal;
use crate::precondition::refused;
use crate::routes::AppState;

pub(crate) const HUB_PROVIDERS_PATH: &str = "/api/hub-accounts/providers";
const INVALID_BODY: &str = "the body must name a provider, its protocol, and its base URL";
const INVALID_BODY_KIND: &str = "invalid_body";
const TAKEN: &str = "a provider already answers to this name";
const TAKEN_KIND: &str = "taken";
const INVALID_DEFINITION: &str = "a node would refuse this provider";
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

/// `POST /api/hub-accounts/providers`: saves a new custom provider under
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
    let saved = blocking(move || {
        if names_own_provider(&slug) {
            return Ok(None);
        }
        let definition = custom_provider_def(&slug, name, protocol, base_url, models, asked.keyed);
        save_custom_provider(slug.clone(), definition).map(|()| Some(slug))
    })
    .await;
    match saved {
        Ok(Ok(Some(provider))) => {
            tracing::info!(acting = ?principal.acting(), %provider, keyed = asked.keyed, "added a custom provider to the hub");
            (StatusCode::CREATED, Json(Added { provider })).into_response()
        }
        Ok(Ok(None)) => refused(StatusCode::CONFLICT, TAKEN, TAKEN_KIND),
        Ok(Err(error)) => not_saved(&error),
        Err(error) => not_saved(&error),
    }
}

fn not_saved(error: &dyn Display) -> Response {
    tracing::error!(%error, "{NOT_SAVED}");
    refused(StatusCode::INTERNAL_SERVER_ERROR, NOT_SAVED, NOT_SAVED_KIND)
}
