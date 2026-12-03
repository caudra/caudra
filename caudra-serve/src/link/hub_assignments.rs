//! `/api/hub-assignments`: which of the hub's accounts and model endpoints
//! every paired node may use, read and changed for many nodes at once. A
//! change adds one resource to some nodes and takes it off others, all in
//! one save of [`super::hub_accounts::HubAccountsStore`] at the revision the
//! client read, and answers what it did for each node. A node the hub
//! manages but cannot reach now gets what it was given when it links again.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use caudra_link::LinkError;
use caudra_link::control::{RefusedEndpoint, RefusedProvider};
use caudra_providers::accounts::hub::vault;
use http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};

use super::hub_accounts::{
    Assignment, Failure, Held, NO_NODE_KIND, NOT_LEASABLE_KIND, NOT_MANAGING_KIND, Refusals,
    TOO_MANY_KIND, UNKNOWN_ACCOUNT_KIND, UNKNOWN_ENDPOINT_KIND, fits, tenures, unlendable,
    unreadable,
};
use super::hub_endpoints::{EndpointAssignment, EndpointExports};
use super::hub_providers::Exports;
use super::{LinkHub, blocking};
use crate::auth::Principal;
use crate::precondition::{if_match_counter, refused, with_etag};
use crate::routes::AppState;

pub(crate) const HUB_ASSIGNMENTS_PATH: &str = "/api/hub-assignments";
/// Why a node was not given a resource: it refused it already, as `reason`
/// says with the node's own code.
pub(crate) const NODE_REFUSED_KIND: &str = "node_refused";
const MAX_CHANGES: usize = 64;
const MAX_TARGETS: usize = 4096;
const REVISION_REQUIRED: &str = "Send the ETag the assignments were read with in If-Match";
const STALE: &str =
    "The hub's assignments changed since they were read, so nothing was saved. Read them again";
const INVALID_BODY: &str = "Send {\"changes\": [{\"resource\": {\"kind\": \"account\", ...}, \"add\": [{\"node\": ...}], \"remove\": [...]}]}, each resource once, no node both added and removed, at most 64 changes";
const INVALID_BODY_KIND: &str = "invalid_body";

/// One of the hub's resources a node may be given: an account, or a
/// custom provider's keyless definition, by the same name a node's list
/// gives it, or a model endpoint. `keyless` is explicit in both, so adding a
/// resource never turns a keyless assignment into a keyed one.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Resource {
    Account(Assignment),
    Endpoint(EndpointAssignment),
}

impl Resource {
    /// Whether `held` holds it already: an account as named, an endpoint
    /// with or without its key.
    fn held_by(&self, held: &Held) -> bool {
        match self {
            Self::Account(account) => held.accounts.contains(account),
            Self::Endpoint(endpoint) => held
                .endpoints
                .iter()
                .any(|given| same_endpoint(given, endpoint)),
        }
    }

    fn give(&self, held: &mut Held) {
        match self {
            Self::Account(account) => held.accounts.push(account.clone()),
            Self::Endpoint(endpoint) => held.endpoints.push(endpoint.clone()),
        }
    }

    /// Takes it off `held`, answering whether `held` held it.
    fn take(&self, held: &mut Held) -> bool {
        let before = (held.accounts.len(), held.endpoints.len());
        match self {
            Self::Account(account) => held.accounts.retain(|given| given != account),
            Self::Endpoint(endpoint) => held
                .endpoints
                .retain(|given| !same_endpoint(given, endpoint)),
        }
        before != (held.accounts.len(), held.endpoints.len())
    }

    /// The code a node last refused it with.
    fn refused_in<'a>(&self, refusals: &'a Refusals) -> Option<&'a str> {
        match self {
            Self::Account(account) => refusals
                .providers
                .iter()
                .find(|refusal| refusal.slug == account.provider)
                .map(|refusal| refusal.code.as_str()),
            Self::Endpoint(endpoint) => refusals
                .endpoints
                .iter()
                .find(|refusal| refusal.class == endpoint.class && refusal.name == endpoint.name)
                .map(|refusal| refusal.code.as_str()),
        }
    }
}

fn same_endpoint(given: &EndpointAssignment, endpoint: &EndpointAssignment) -> bool {
    given.class == endpoint.class && given.name == endpoint.name
}

/// Which nodes a change reaches: one node by id.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Target {
    Node(String),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    resource: Resource,
    #[serde(default)]
    add: Vec<Target>,
    #[serde(default)]
    remove: Vec<Target>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ChangeRequest {
    changes: Vec<Change>,
}

impl ChangeRequest {
    fn valid(&self) -> bool {
        let targets: usize = self
            .changes
            .iter()
            .map(|change| change.add.len() + change.remove.len())
            .sum();
        let resources: BTreeSet<&Resource> =
            self.changes.iter().map(|change| &change.resource).collect();
        !self.changes.is_empty()
            && self.changes.len() <= MAX_CHANGES
            && targets <= MAX_TARGETS
            && resources.len() == self.changes.len()
            && self.changes.iter().all(|change| {
                let added: BTreeSet<&Target> = change.add.iter().collect();
                change.remove.iter().all(|target| !added.contains(target))
            })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Assigned,
    AlreadyAssigned,
    Removed,
    NotAssigned,
    Refused,
}

/// What a change did for one node.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct NodeOutcome {
    pub resource: Resource,
    pub node: String,
    pub outcome: Outcome,
    /// Why it was refused.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// The code under `code`: why the hub keeps the resource, or the
    /// node's own code for a resource it refused.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone)]
struct Refusal {
    code: &'static str,
    reason: Option<String>,
}

impl Refusal {
    fn of(code: &'static str) -> Self {
        Self { code, reason: None }
    }
}

/// One paired node and what it holds.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct NodeHolding {
    pub node: String,
    pub label: String,
    /// Whether this hub manages the node, without which it may be given
    /// nothing.
    pub managed: bool,
    pub accounts: Vec<Assignment>,
    pub endpoints: Vec<EndpointAssignment>,
    /// The hub's custom providers and model endpoints the node last
    /// refused.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub refused: Vec<RefusedProvider>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub refused_endpoints: Vec<RefusedEndpoint>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct AssignmentsReply {
    pub revision: String,
    pub nodes: Vec<NodeHolding>,
    /// What the change answered did for each node it named.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub results: Vec<NodeOutcome>,
}

/// What a change checks each node against, read before it saves.
struct Known<'a> {
    paired: BTreeSet<String>,
    /// Why each resource may not be given, those that may not.
    unoffered: BTreeMap<Resource, Refusal>,
    refusals: BTreeMap<String, Refusals>,
    exports: &'a Exports,
    endpoints: &'a EndpointExports,
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new().route(HUB_ASSIGNMENTS_PATH, get(read).post(change))
}

/// `GET /api/hub-assignments`: every paired node, whether the hub manages
/// it, and what it holds, with the revision in `ETag`.
async fn read(State(state): State<Arc<AppState>>) -> Response {
    let links = match super::api::links(&state) {
        Ok(links) => Arc::clone(links),
        Err(refusal) => return *refusal,
    };
    answer(blocking(move || listing(&links, Vec::new())).await)
}

/// `POST /api/hub-assignments` with `If-Match`: applies every change in one
/// save at the revision read, or nothing at all at another, and answers
/// what it did for each node with the list after it. Each node that gains
/// or loses a resource is audited by name, never with a key or address.
async fn change(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let links = match super::api::links(&state) {
        Ok(links) => Arc::clone(links),
        Err(refusal) => return *refusal,
    };
    let expected = match if_match_counter(&headers) {
        Ok(expected) => expected,
        Err(unmet) => return unmet.refusal(REVISION_REQUIRED, STALE),
    };
    let request = match serde_json::from_slice::<ChangeRequest>(&body) {
        Ok(request) if request.valid() => request,
        _ => return refused(StatusCode::BAD_REQUEST, INVALID_BODY, INVALID_BODY_KIND),
    };
    answer(
        blocking(move || {
            let tenures = tenures(&links)?;
            let exports = Exports::read()?;
            let endpoints = EndpointExports::read(&links.store)?;
            let known = known(&links, &request.changes, &exports, &endpoints)?;
            let mut results = Vec::new();
            links
                .hub_accounts
                .change_held(expected, &tenures, |held| {
                    results = apply(&request.changes, held, &known);
                })?
                .ok_or(Failure::Stale)?;
            audit(&principal, &results);
            listing(&links, results)
        })
        .await,
    )
}

fn answer(answered: Result<Result<AssignmentsReply, Failure>, LinkError>) -> Response {
    match answered {
        Ok(Ok(reply)) => with_etag(&reply.revision.clone(), Json(reply)),
        Ok(Err(failure)) => failure.into_response(),
        Err(error) => unreadable(&error),
    }
}

fn listing(links: &LinkHub, results: Vec<NodeOutcome>) -> Result<AssignmentsReply, Failure> {
    let tenures = tenures(links)?;
    let (revision, mut held) = links.hub_accounts.held(&tenures)?;
    let nodes = links
        .pairing
        .registry
        .list()?
        .into_iter()
        .filter(|node| node.revoked_at.is_none())
        .map(|node| {
            let Held {
                accounts,
                endpoints,
            } = held.remove(&node.id).unwrap_or_default();
            let refusals = links.hub_accounts.refused(&node.id);
            NodeHolding {
                label: node.label().to_owned(),
                managed: tenures.contains_key(&node.id),
                accounts,
                endpoints,
                refused: refusals.providers,
                refused_endpoints: refusals.endpoints,
                node: node.id,
            }
        })
        .collect();
    Ok(AssignmentsReply {
        revision: revision.to_string(),
        nodes,
        results,
    })
}

/// What `changes` are checked against: the paired nodes, why the hub
/// keeps any resource added, and what each node named refused.
fn known<'a>(
    links: &LinkHub,
    changes: &[Change],
    exports: &'a Exports,
    endpoints: &'a EndpointExports,
) -> Result<Known<'a>, Failure> {
    let stored = vault(&links.store)?;
    let unoffered = changes
        .iter()
        .filter(|change| !change.add.is_empty())
        .filter_map(|change| {
            let refusal = match &change.resource {
                Resource::Account(wanted) => {
                    match stored
                        .iter()
                        .find(|account| Assignment::of(account) == *wanted)
                    {
                        None => Some(Refusal::of(UNKNOWN_ACCOUNT_KIND)),
                        Some(account) => unlendable(account, exports).map(|reason| Refusal {
                            code: NOT_LEASABLE_KIND,
                            reason: Some(reason.to_owned()),
                        }),
                    }
                }
                Resource::Endpoint(wanted) => match endpoints.offered(wanted.class, &wanted.name) {
                    None => Some(Refusal::of(UNKNOWN_ENDPOINT_KIND)),
                    Some(Err(reason)) => Some(Refusal {
                        code: NOT_LEASABLE_KIND,
                        reason: Some(reason.to_owned()),
                    }),
                    Some(Ok(keyed)) if keyed == wanted.keyless => {
                        Some(Refusal::of(UNKNOWN_ENDPOINT_KIND))
                    }
                    Some(Ok(_)) => None,
                },
            };
            refusal.map(|refusal| (change.resource.clone(), refusal))
        })
        .collect();
    let named: BTreeSet<&str> = changes
        .iter()
        .flat_map(|change| change.add.iter())
        .map(|Target::Node(node)| node.as_str())
        .collect();
    Ok(Known {
        paired: links
            .pairing
            .registry
            .list()?
            .into_iter()
            .filter(|node| node.revoked_at.is_none())
            .map(|node| node.id)
            .collect(),
        unoffered,
        refusals: named
            .into_iter()
            .map(|node| (node.to_owned(), links.hub_accounts.refused(node)))
            .collect(),
        exports,
        endpoints,
    })
}

/// Applies `changes` to what each managed node holds, in order, and
/// answers what each did for each node it named.
fn apply(changes: &[Change], held: &mut BTreeMap<String, Held>, known: &Known) -> Vec<NodeOutcome> {
    let mut results = Vec::new();
    for change in changes {
        let targets = change.add.iter().map(|target| (target, true));
        for (target, adding) in targets.chain(change.remove.iter().map(|target| (target, false))) {
            let done = if adding {
                add(&change.resource, target, held, known)
            } else {
                remove(&change.resource, target, held, known)
            };
            let (outcome, refusal) = match done {
                Ok(outcome) => (outcome, None),
                Err(refusal) => (Outcome::Refused, Some(refusal)),
            };
            let Target::Node(node) = target;
            results.push(NodeOutcome {
                resource: change.resource.clone(),
                node: node.clone(),
                outcome,
                code: refusal.as_ref().map(|refusal| refusal.code.to_owned()),
                reason: refusal.and_then(|refusal| refusal.reason),
            });
        }
    }
    results
}

fn add(
    resource: &Resource,
    Target::Node(node): &Target,
    held: &mut BTreeMap<String, Held>,
    known: &Known,
) -> Result<Outcome, Refusal> {
    if !known.paired.contains(node) {
        return Err(Refusal::of(NO_NODE_KIND));
    }
    let holding = held.get_mut(node).ok_or(Refusal::of(NOT_MANAGING_KIND))?;
    if resource.held_by(holding) {
        return Ok(Outcome::AlreadyAssigned);
    }
    if let Some(refusal) = known.unoffered.get(resource) {
        return Err(refusal.clone());
    }
    if let Some(code) = known
        .refusals
        .get(node)
        .and_then(|refusals| resource.refused_in(refusals))
    {
        return Err(Refusal {
            code: NODE_REFUSED_KIND,
            reason: Some(code.to_owned()),
        });
    }
    resource.give(holding);
    if !fits(
        &holding.accounts,
        known.exports,
        known.endpoints.lendable_all(&holding.endpoints),
    ) {
        resource.take(holding);
        return Err(Refusal::of(TOO_MANY_KIND));
    }
    Ok(Outcome::Assigned)
}

fn remove(
    resource: &Resource,
    Target::Node(node): &Target,
    held: &mut BTreeMap<String, Held>,
    known: &Known,
) -> Result<Outcome, Refusal> {
    if !known.paired.contains(node) {
        return Err(Refusal::of(NO_NODE_KIND));
    }
    let removed = held
        .get_mut(node)
        .is_some_and(|holding| resource.take(holding));
    Ok(if removed {
        Outcome::Removed
    } else {
        Outcome::NotAssigned
    })
}

fn audit(principal: &Principal, results: &[NodeOutcome]) {
    let acting = principal.acting();
    for result in results {
        let change = match result.outcome {
            Outcome::Assigned => "assigned",
            Outcome::Removed => "removed",
            Outcome::AlreadyAssigned | Outcome::NotAssigned | Outcome::Refused => continue,
        };
        match &result.resource {
            Resource::Account(account) => tracing::info!(
                ?acting,
                node = %result.node,
                provider = %account.provider,
                account = %account.account,
                keyless = account.keyless,
                change,
                "changed which hub accounts a node may use"
            ),
            Resource::Endpoint(endpoint) => tracing::info!(
                ?acting,
                node = %result.node,
                class = endpoint.class.as_str(),
                endpoint = %endpoint.name,
                keyless = endpoint.keyless,
                change,
                "changed which hub model endpoints a node may use"
            ),
        }
    }
}
