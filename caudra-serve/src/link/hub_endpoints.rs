//! The hub's own decision and embedding endpoints, which it lends to the
//! nodes it manages. A node gets an endpoint's definition, read from the
//! hub's `providers.toml` as written, and a lease of its key, both in
//! memory only: the key stays in the hub's store. `GET /api/hub-models`
//! lists every endpoint with the nodes it is lent to, and `GET` and `PUT
//! /api/nodes/{id}/hub-models` read and replace one node's, in the file
//! [`super::hub_provider_accounts`] keeps.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use caudra_agent::named_endpoints::{DecisionEndpoints, EmbeddingEndpoints, EndpointClass};
use caudra_config::interpolation::holds_reference;
use caudra_config::providers::{EndpointTable, ProvidersFile, ProvidersFileError};
use caudra_link::LinkError;
use caudra_link::control::{
    HUB_ENDPOINT_VERSION, HubEndpoint, LeaseGrant, LeaseOutcome, LeasedSecret, ModelClass,
    REFUSED_DEFINITION, REFUSED_STALE_DEFINITION, RefusedEndpoint,
};
use caudra_link::identity::Locator;
use caudra_providers::provider_accounts::hub::key_digest;
use caudra_storage::StateDir;
use caudra_storage::id::{Node, canonical_id};
use http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};

use super::hub_provider_accounts::{
    Failure, LEASE_FAILED, LEASE_NOT_ASSIGNED, LEASE_NOT_LEASABLE, LEASE_NOT_MANAGING, fits,
    known_node, lent_mcp, lent_variables, managed_in, tenures, unreadable,
};
use super::hub_providers::{Exports, REFERENCE_KIND};
use super::{LinkHub, blocking};
use crate::auth::Principal;
use crate::precondition::{if_match_counter, refused, with_etag};
use crate::routes::AppState;

pub(crate) const HUB_MODELS_PATH: &str = "/api/hub-models";
pub(crate) const NODE_HUB_MODELS_PATH: &str = "/api/nodes/{id}/hub-models";
/// Why an endpoint may not leave the hub now: its key comes from a
/// variable that is not set on the hub.
pub(crate) const KEY_UNSET_KIND: &str = "key_unset";
/// Why an endpoint may not leave the hub: its key could not be read.
const KEY_UNREADABLE_KIND: &str = "key_unreadable";
/// Why an endpoint may not leave the hub: its key does not fit in the one
/// link message that would lend it.
const KEY_TOO_LARGE_KIND: &str = "key_too_large";
/// Why the hub lends a node an endpoint it was given no more: the hub's
/// `providers.toml` no longer defines it.
const REMOVED_KIND: &str = "removed";
const REMOVED: &str = "The hub no longer defines this endpoint, so the node cannot use it";
/// Why an endpoint may not leave the hub: it sends the hub's own account
/// sign-in rather than a key.
pub(crate) const SIGNS_IN_KIND: &str = "signs_in";
const SIGNS_IN: &str = "It signs in with the hub's own Copilot account, which never leaves the hub";
const REFERENCE: &str = "Its base URL or model reads a variable or a file, which never leaves the hub. Write them out in providers.toml to lend it";
const KEY_UNSET: &str = "It expects a key, and none is saved, written in providers.toml, or set in its variable where the hub runs. Save the key on the hub's Models page, or set the variable there, to lend it";
const KEY_UNREADABLE: &str = "The hub could not read its key; see the server's log";
const KEY_TOO_LARGE: &str = "Its key is too long to lend in one message to a node";
const UNSAFE: &str = "Its base URL or model is not one a node takes: the base URL must be http or https with no user name, password, query, or fragment";
const REVISION_REQUIRED: &str = "Send the ETag the list was read with in If-Match";
const STALE: &str = "The node's hub models changed since they were read. Read them again";
const INVALID_BODY: &str =
    "Send {\"assigned\": [{\"class\": ..., \"name\": ..., \"keyless\": ...}]}";
const INVALID_BODY_KIND: &str = "invalid_body";

/// One of the hub's endpoints a node may use, by class and name.
/// `keyless` names an endpoint lent without a key, so a key saved for it
/// later is lent only once it is assigned again.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EndpointAssignment {
    pub class: ModelClass,
    pub name: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub keyless: bool,
}

fn is_false(value: &bool) -> bool {
    !value
}

/// One of the hub's endpoints as `providers.toml` writes it, and what a
/// node gets of it: the definition with a digest of its key, or why it
/// stays on the hub.
struct Exported {
    protocol: &'static str,
    model: String,
    lent: Result<(HubEndpoint, Option<String>), &'static str>,
    /// The key the digest was read from, in memory only.
    key: Option<String>,
}

/// What the hub may lend of each of its own decision and embedding
/// endpoints, read from `providers.toml` as written, so no reference is
/// ever expanded.
#[derive(Default)]
pub(super) struct EndpointExports(BTreeMap<(ModelClass, String), Exported>);

impl EndpointExports {
    pub(super) fn read(state_dir: &StateDir) -> Result<Self, ProvidersFileError> {
        let file = ProvidersFile::load()?;
        let written = file.written();
        let decisions = written.decisions.iter().map(|(name, def)| {
            let model = def
                .model
                .clone()
                .unwrap_or_else(|| def.protocol.default_model().to_owned());
            let shape = Shape {
                model,
                dimensions: None,
                images: def.images,
                allow_http: def.allow_http.unwrap_or(false),
            };
            exported::<DecisionEndpoints>(ModelClass::Decisions, name, def, shape, state_dir)
        });
        let embeddings = written.embeddings.iter().map(|(name, def)| {
            let shape = Shape {
                model: def.model.clone(),
                dimensions: def.dimensions,
                images: None,
                allow_http: def.allow_http.unwrap_or(false),
            };
            exported::<EmbeddingEndpoints>(ModelClass::Embeddings, name, def, shape, state_dir)
        });
        Ok(Self(decisions.chain(embeddings).collect()))
    }

    /// The definition a node gets for `held`, with its key's digest, while
    /// it may leave the hub and is still keyed as it was assigned.
    pub(super) fn lendable(
        &self,
        held: &EndpointAssignment,
    ) -> Option<(&HubEndpoint, Option<&str>)> {
        let exported = self.0.get(&(held.class, held.name.clone()))?;
        let (endpoint, digest) = exported.lent.as_ref().ok()?;
        (endpoint.keyed != held.keyless).then_some((endpoint, digest.as_deref()))
    }

    /// The definition and key a node is lent for `held`, while it may leave
    /// the hub keyed.
    fn lendable_key(&self, held: &EndpointAssignment) -> Option<(&HubEndpoint, &str)> {
        let (endpoint, _) = self.lendable(held)?;
        let key = self
            .0
            .get(&(held.class, held.name.clone()))?
            .key
            .as_deref()?;
        Some((endpoint, key))
    }

    /// Whether `class`'s endpoint `name` may leave the hub, and keyed, or
    /// why it stays; `None` when the hub defines no such endpoint.
    pub(super) fn offered(
        &self,
        class: ModelClass,
        name: &str,
    ) -> Option<Result<bool, &'static str>> {
        let exported = self.0.get(&(class, name.to_owned()))?;
        Some(
            exported
                .lent
                .as_ref()
                .map(|(endpoint, _)| endpoint.keyed)
                .map_err(|code| *code),
        )
    }

    /// The definitions a node gets for each of `held` it may use now.
    pub(super) fn lendable_all(&self, held: &[EndpointAssignment]) -> Vec<HubEndpoint> {
        held.iter()
            .filter_map(|held| self.lendable(held))
            .map(|(endpoint, _)| endpoint.clone())
            .collect()
    }
}

/// What a table names beside where it sends, by class.
struct Shape {
    model: String,
    dimensions: Option<u32>,
    images: Option<bool>,
    allow_http: bool,
}

fn exported<C: EndpointClass>(
    class: ModelClass,
    name: &str,
    def: &C::Def,
    shape: Shape,
    state_dir: &StateDir,
) -> ((ModelClass, String), Exported) {
    let (lent, key) = match lent::<C>(class, name, def, &shape, state_dir) {
        Ok((endpoint, key)) => {
            let digest = key.as_deref().map(|key| key_digest(key, None));
            (Ok((endpoint, digest)), key)
        }
        Err(code) => (Err(code), None),
    };
    (
        (class, name.to_owned()),
        Exported {
            protocol: def.destination().protocol,
            model: shape.model,
            lent,
            key,
        },
    )
}

/// What a node gets of `def`, the table `name` as written, with its key,
/// or why it stays on the hub: a reference, a shape a node refuses, or a
/// key the hub cannot read now. The key is the first of the one saved on
/// the hub, its `api_key` and its fallback variable that yields one, read on
/// the hub each time.
fn lent<C: EndpointClass>(
    class: ModelClass,
    name: &str,
    def: &C::Def,
    shape: &Shape,
    state_dir: &StateDir,
) -> Result<(HubEndpoint, Option<String>), &'static str> {
    if def.signs_in() {
        return Err(SIGNS_IN_KIND);
    }
    let destination = def.destination();
    if [name, destination.base_url, &shape.model]
        .into_iter()
        .any(holds_reference)
    {
        return Err(REFERENCE_KIND);
    }
    let mut endpoint = HubEndpoint {
        version: HUB_ENDPOINT_VERSION,
        class,
        name: name.to_owned(),
        protocol: destination.protocol.to_owned(),
        base_url: destination.base_url.to_owned(),
        model: shape.model.clone(),
        dimensions: shape.dimensions,
        images: shape.images,
        allow_http: shape.allow_http,
        keyed: false,
        origin: None,
    };
    if let Some(code) = endpoint.problem() {
        return Err(code);
    }
    let resolved = C::resolve(def, name).map_err(|_| REFUSED_DEFINITION)?;
    let stored = C::load_key(state_dir, name).map_err(|error| {
        tracing::warn!(class = class.as_str(), endpoint = %name, %error, "could not read a model endpoint's key to lend it");
        KEY_UNREADABLE_KIND
    })?;
    let key = C::api_key(&resolved, stored).map_err(|error| {
        tracing::warn!(class = class.as_str(), endpoint = %name, %error, "a model endpoint's key on the hub is not one it sends");
        KEY_UNREADABLE_KIND
    })?;
    if key.is_none() && def.expects_key() {
        return Err(KEY_UNSET_KIND);
    }
    if key
        .as_ref()
        .is_some_and(|key| !key_grant(key.value.clone()).fits())
    {
        return Err(KEY_TOO_LARGE_KIND);
    }
    endpoint.keyed = key.is_some();
    Ok((endpoint, key.map(|key| key.value)))
}

/// What a user reads of why the hub keeps an endpoint to itself.
pub(super) fn unlendable_message(reason: &str) -> &'static str {
    match reason {
        REFERENCE_KIND => REFERENCE,
        KEY_UNSET_KIND => KEY_UNSET,
        KEY_UNREADABLE_KIND => KEY_UNREADABLE,
        KEY_TOO_LARGE_KIND => KEY_TOO_LARGE,
        REMOVED_KIND => REMOVED,
        SIGNS_IN_KIND => SIGNS_IN,
        _ => UNSAFE,
    }
}

/// The key the hub lends node `id` for `class`'s endpoint `name`: refused
/// unless the node may use it now, keyed, and `definition` names the
/// digest of the definition the hub lends now.
pub(super) fn lend(
    links: &LinkHub,
    id: &str,
    class: ModelClass,
    name: &str,
    definition: Option<&str>,
) -> LeaseOutcome {
    let generation = links.hub_provider_accounts.generation(id);
    let mut lent = may_lend(links, id, class, name, definition);
    if links.hub_provider_accounts.generation(id) != generation
        && let Ok((_, tenure)) = &lent
    {
        lent = match may_lend(links, id, class, name, definition) {
            Ok((key, still)) if still == *tenure => Ok((key, still)),
            Ok(_) => Err(LEASE_NOT_MANAGING),
            Err(code) => Err(code),
        };
    }
    match lent {
        Ok((key, tenure)) => LeaseOutcome::Granted {
            grant: key_grant(key),
            tenure,
        },
        Err(code) => {
            tracing::warn!(node = %id, class = class.as_str(), endpoint = %name, code, "refused a model endpoint key lease");
            LeaseOutcome::Refused {
                code: code.to_owned(),
            }
        }
    }
}

/// The grant that lends `key`, which [`lent`] checks fits before the hub
/// offers the endpoint or leases its key.
fn key_grant(key: String) -> LeaseGrant {
    LeaseGrant::ApiKey {
        key: LeasedSecret::new(key),
        host: None,
    }
}

/// The key of `class`'s endpoint `name` node `id` may be lent now, with the
/// tenure of this hub's management it is lent in, or the code that refuses
/// it. The key is lent only with the definition the node named, and only
/// while it is the key that definition was read with.
fn may_lend(
    links: &LinkHub,
    id: &str,
    class: ModelClass,
    name: &str,
    definition: Option<&str>,
) -> Result<(String, Locator), &'static str> {
    let Some(tenure) = managed_in(links, id).ok().flatten() else {
        return Err(LEASE_NOT_MANAGING);
    };
    if !links
        .hub_provider_accounts
        .allows_endpoint(id, &tenure, class, name)
    {
        return Err(LEASE_NOT_ASSIGNED);
    }
    let exports = EndpointExports::read(&links.store).map_err(|_| LEASE_FAILED)?;
    let held = EndpointAssignment {
        class,
        name: name.to_owned(),
        keyless: false,
    };
    let Some((endpoint, key)) = exports.lendable_key(&held) else {
        return Err(LEASE_NOT_LEASABLE);
    };
    if definition != Some(endpoint.digest().as_str()) {
        return Err(REFUSED_STALE_DEFINITION);
    }
    Ok((key.to_owned(), tenure))
}

/// One of the hub's endpoints, as the hub's own list shows it.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize, PartialEq))]
pub(crate) struct ListedEndpoint {
    pub class: ModelClass,
    pub name: String,
    pub protocol: String,
    pub model: String,
    /// Where it sends, only while it may leave the hub, as a base URL it
    /// keeps otherwise may carry a secret.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    pub keyed: bool,
    pub lendable: bool,
    /// Why the hub keeps it to itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unlendable: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl ListedEndpoint {
    fn of(class: ModelClass, name: &str, exported: &Exported) -> Self {
        let (lent, unlendable) = match &exported.lent {
            Ok((endpoint, _)) => (Some(endpoint), None),
            Err(code) => (None, Some(*code)),
        };
        Self {
            class,
            name: name.to_owned(),
            protocol: exported.protocol.to_owned(),
            model: exported.model.clone(),
            base_url: lent.map(|endpoint| endpoint.base_url.clone()),
            keyed: lent.is_some_and(|endpoint| endpoint.keyed),
            lendable: lent.is_some(),
            unlendable: unlendable.map(str::to_owned),
            reason: unlendable.map(|code| unlendable_message(code).to_owned()),
        }
    }
}

/// One of the hub's endpoints across the fleet, with the nodes it is lent
/// to.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct FleetEndpoint {
    #[serde(flatten)]
    pub endpoint: ListedEndpoint,
    pub nodes: Vec<String>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct FleetModelsReply {
    pub endpoints: Vec<FleetEndpoint>,
}

/// One of the hub's endpoints, as a node's page lists it.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct NodeEndpoint {
    #[serde(flatten)]
    pub endpoint: ListedEndpoint,
    /// The node may use it.
    pub assigned: bool,
    /// It was assigned without its key, as a form sends it back unchanged:
    /// a key the hub saved for it since is lent only once it is assigned
    /// again with its key.
    #[serde(default, skip_serializing_if = "is_false")]
    pub assigned_keyless: bool,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct NodeModelsReply {
    pub revision: String,
    /// Whether this hub manages the node, without which it lends it nothing.
    pub managed: bool,
    /// Every endpoint the hub defines, and those the node was given that it
    /// no longer does, which it cannot lend.
    pub endpoints: Vec<NodeEndpoint>,
    /// The hub's endpoints the node last refused, with why.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub refused: Vec<RefusedEndpoint>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Replace {
    assigned: Vec<EndpointAssignment>,
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(HUB_MODELS_PATH, get(fleet))
        .route(NODE_HUB_MODELS_PATH, get(read).put(replace))
}

/// `GET /api/hub-models`: every decision and embedding endpoint the hub
/// defines, whether it may leave the hub, and which nodes it is lent to.
async fn fleet(State(state): State<Arc<AppState>>) -> Response {
    let links = match super::api::links(&state) {
        Ok(links) => Arc::clone(links),
        Err(refusal) => return *refusal,
    };
    let answered = blocking(move || -> Result<FleetModelsReply, Failure> {
        let lent = links
            .hub_provider_accounts
            .current_endpoints(&tenures(&links)?)?;
        let exports = EndpointExports::read(&links.store)?;
        let endpoints = exports
            .0
            .iter()
            .map(|((class, name), exported)| FleetEndpoint {
                endpoint: ListedEndpoint::of(*class, name, exported),
                nodes: lent
                    .iter()
                    .filter(|(_, held)| {
                        held.iter()
                            .any(|held| held.class == *class && held.name == *name)
                    })
                    .map(|(node, _)| node.clone())
                    .collect(),
            })
            .collect();
        Ok(FleetModelsReply { endpoints })
    })
    .await;
    match answered {
        Ok(Ok(reply)) => Json(reply).into_response(),
        Ok(Err(failure)) => failure.into_response(),
        Err(error) => unreadable(&error),
    }
}

/// `GET /api/nodes/{id}/hub-models`.
async fn read(State(state): State<Arc<AppState>>, UrlPath(id): UrlPath<String>) -> Response {
    let id = canonical_id::<Node>(&id);
    let links = match super::api::links(&state) {
        Ok(links) => Arc::clone(links),
        Err(refusal) => return *refusal,
    };
    answer(blocking(move || listing(&links, &id)).await)
}

/// `PUT /api/nodes/{id}/hub-models` with `If-Match`: replaces the hub
/// endpoints node `id` may use. Each link of the node hears of it at once,
/// and an endpoint it lost takes its key's lease with it. Each endpoint
/// lent or withdrawn is audited by name, never with its key or address.
async fn replace(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let id = canonical_id::<Node>(&id);
    let links = match super::api::links(&state) {
        Ok(links) => Arc::clone(links),
        Err(refusal) => return *refusal,
    };
    let expected = match if_match_counter(&headers) {
        Ok(expected) => expected,
        Err(unmet) => return unmet.refusal(REVISION_REQUIRED, STALE),
    };
    let Ok(Replace { assigned }) = serde_json::from_slice::<Replace>(&body) else {
        return refused(StatusCode::BAD_REQUEST, INVALID_BODY, INVALID_BODY_KIND);
    };
    answer(
        blocking(move || {
            let _turn = links.granting();
            known_node(&links, &id)?;
            let tenure = managed_in(&links, &id)?;
            if !assigned.is_empty() && tenure.is_none() {
                return Err(Failure::NotManaging);
            }
            let (_, before) = links.hub_provider_accounts.endpoints(&id, tenure.as_ref())?;
            let exports = EndpointExports::read(&links.store)?;
            for wanted in assigned.iter().filter(|wanted| !before.contains(wanted)) {
                let exported = exports
                    .0
                    .get(&(wanted.class, wanted.name.clone()))
                    .ok_or(Failure::UnknownEndpoint)?;
                match &exported.lent {
                    Err(reason) => return Err(Failure::EndpointNotLendable(reason)),
                    Ok((endpoint, _)) if endpoint.keyed == wanted.keyless => {
                        return Err(Failure::UnknownEndpoint);
                    }
                    Ok(_) => {}
                }
            }
            let (_, provider_accounts) = links.hub_provider_accounts.assigned(&id, tenure.as_ref())?;
            let mcp = lent_mcp(&links, &id, tenure.as_ref())?;
            let variables = lent_variables(&links, &id, tenure.as_ref())?;
            if !fits(
                &provider_accounts,
                &Exports::read()?,
                exports.lendable_all(&assigned),
                mcp,
                variables,
            ) {
                return Err(Failure::TooMany);
            }
            let (before, after): (BTreeSet<_>, BTreeSet<_>) =
                (before.into_iter().collect(), assigned.iter().cloned().collect());
            links
                .hub_provider_accounts
                .replace_endpoints(&id, expected, tenure.as_ref(), assigned)?
                .ok_or(Failure::Stale)?;
            for held in after.difference(&before) {
                tracing::info!(acting = ?principal.acting(), node = %id, class = held.class.as_str(), endpoint = %held.name, keyless = held.keyless, "lent a hub model endpoint to a node");
            }
            for held in before.difference(&after) {
                tracing::info!(acting = ?principal.acting(), node = %id, class = held.class.as_str(), endpoint = %held.name, keyless = held.keyless, "withdrew a hub model endpoint from a node");
            }
            listing(&links, &id)
        })
        .await,
    )
}

fn answer(answered: Result<Result<NodeModelsReply, Failure>, LinkError>) -> Response {
    match answered {
        Ok(Ok(reply)) => with_etag(&reply.revision.clone(), Json(reply)),
        Ok(Err(failure)) => failure.into_response(),
        Err(error) => unreadable(&error),
    }
}

fn listing(links: &LinkHub, id: &str) -> Result<NodeModelsReply, Failure> {
    known_node(links, id)?;
    let tenures = tenures(links)?;
    let (revision, assigned) = links.hub_provider_accounts.endpoints(id, tenures.get(id))?;
    let exports = EndpointExports::read(&links.store)?;
    let mut endpoints: Vec<NodeEndpoint> = exports
        .0
        .iter()
        .map(|((class, name), exported)| {
            let held = assigned
                .iter()
                .find(|held| held.class == *class && held.name == *name);
            NodeEndpoint {
                endpoint: ListedEndpoint::of(*class, name, exported),
                assigned: held.is_some(),
                assigned_keyless: held.is_some_and(|held| held.keyless),
            }
        })
        .collect();
    endpoints.extend(
        assigned
            .iter()
            .filter(|held| !exports.0.contains_key(&(held.class, held.name.clone())))
            .map(|held| NodeEndpoint {
                endpoint: ListedEndpoint {
                    class: held.class,
                    name: held.name.clone(),
                    protocol: String::new(),
                    model: String::new(),
                    base_url: None,
                    keyed: !held.keyless,
                    lendable: false,
                    unlendable: Some(REMOVED_KIND.to_owned()),
                    reason: Some(REMOVED.to_owned()),
                },
                assigned: true,
                assigned_keyless: held.keyless,
            }),
    );
    Ok(NodeModelsReply {
        revision: revision.to_string(),
        managed: tenures.contains_key(id),
        endpoints,
        refused: links.hub_provider_accounts.refused(id).endpoints,
    })
}

#[cfg(test)]
mod tests {
    use caudra_agent::named_endpoints::{DecisionEndpoints, EndpointClass};
    use caudra_config::decisions::{DecisionEndpointDef, DecisionProtocol};
    use caudra_link::control::{MAX_CONTROL_MESSAGE, ModelClass};
    use caudra_storage::StateDir;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{KEY_TOO_LARGE_KIND, Shape, lent};

    const NAME: &str = "judge";
    const BASE_URL: &str = "https://models.example.com/v1";
    const MODEL: &str = "jev-1";
    const KEY_BYTE: &str = "k";
    const SHORT_KEY_BYTES: usize = 32;

    /// A key the one link message that would lend it cannot hold leaves
    /// the endpoint on the hub, so no node is offered what it cannot lease.
    #[test_case(SHORT_KEY_BYTES => Ok(true) ; "a_key_that_fits")]
    #[test_case(MAX_CONTROL_MESSAGE => Err(KEY_TOO_LARGE_KIND) ; "a_key_as_long_as_a_message")]
    fn an_endpoint_is_offered_only_with_a_key_that_fits(
        key_bytes: usize,
    ) -> Result<bool, &'static str> {
        let state = TempDir::new().unwrap();
        let state_dir = StateDir::from_path(state.path().to_path_buf());
        DecisionEndpoints::save_key(&state_dir, NAME, &KEY_BYTE.repeat(key_bytes)).unwrap();
        let def = DecisionEndpointDef {
            protocol: DecisionProtocol::OpenAI,
            base_url: BASE_URL.to_owned(),
            model: Some(MODEL.to_owned()),
            api_key: None,
            allow_http: None,
            images: None,
            usage_provider: None,
        };
        let shape = Shape {
            model: MODEL.to_owned(),
            dimensions: None,
            images: None,
            allow_http: false,
        };

        lent::<DecisionEndpoints>(ModelClass::Decisions, NAME, &def, &shape, &state_dir)
            .map(|(endpoint, _)| endpoint.keyed)
    }
}
