//! `/api/hub-assignments`: which of the hub's provider accounts, model endpoints,
//! MCP servers, shell variables and library entries every paired node may
//! use, read and changed for many nodes at once. The hub itself holds library
//! entries too, as the node [`SELF_NODE`]. A
//! change adds one resource to some nodes and takes it off others, all in
//! one save of [`super::hub_provider_accounts::HubProviderAccountsStore`] at the revision the
//! client read, and answers what it did for each node. A node the hub
//! manages but cannot reach now gets what it was given when it links again.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use caudra_agent::secrets::check_name;
use caudra_link::control::{
    MAX_HUB_MCP_SERVERS, MAX_HUB_VARIABLE_ID_CHARS, RefusedEndpoint, RefusedMcpServer,
    RefusedProvider, RefusedVariable,
};
use caudra_link::{Acting, LinkError};
use caudra_providers::provider_accounts::hub::vault;
use http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};

use super::hub_endpoints::{EndpointAssignment, EndpointExports};
use super::hub_env::{
    CONFLICT_KIND, INVALID_NAME_KIND, TOO_MANY_KIND as TOO_MANY_ENTRIES_KIND, UNKNOWN_VARIABLE_KIND,
};
use super::hub_library::{OWN_ENTRY_KIND, UNKNOWN_ENTRY_KIND, same_names};
use super::hub_mcp::{McpAssignment, McpExports, McpHeld, UNKNOWN_MCP_KIND};
#[cfg(test)]
use super::hub_provider_accounts::Pause;
use super::hub_provider_accounts::{
    Assignment, Failure, Held, NO_NODE_KIND, NOT_LEASABLE_KIND, NOT_MANAGING_KIND, Refusals,
    TOO_MANY_KIND, UNKNOWN_ENDPOINT_KIND, UNKNOWN_PROVIDER_ACCOUNT_KIND, fits, tenures, unlendable,
    unreadable,
};
use super::hub_providers::Exports;
use super::lent_env::LentEnv;
use super::library_store::MAX_ENTRIES;
use super::{LinkHub, blocking};
use crate::auth::{Auth, Principal};
use crate::manage::library::store::{Kind, MAX_ENTRY_ID_BYTES, OwnId};
use crate::node::SELF_NODE;
use crate::precondition::{if_match_counter, refused, with_etag};
use crate::routes::AppState;

pub(crate) const HUB_ASSIGNMENTS_PATH: &str = "/api/hub-assignments";
/// Why a node was not given a resource: it refused it already, as `reason`
/// says with the node's own code.
/// Why a switch left a node holding the entry it was to take off: the
/// entry that was to replace it was refused, by the code under `reason`.
pub(crate) const SWITCH_REFUSED_KIND: &str = "switch_refused";
pub(crate) const NODE_REFUSED_KIND: &str = "node_refused";
const MAX_CHANGES: usize = 64;
pub(crate) const MAX_TARGETS: usize = 4096;
/// The longest node id, provider, model endpoint, or MCP server name a
/// change names.
pub(crate) const MAX_NAME_BYTES: usize = 128;
const REVISION_REQUIRED: &str = "Send the ETag the assignments were read with in If-Match";
const STALE: &str =
    "The hub's assignments changed since they were read, so nothing was saved. Read them again";
const INVALID_BODY: &str = "Send {\"changes\": [{\"resource\": {\"kind\": \"provider_account\", ...}, \"add\": [{\"node\": ...}], \"remove\": [...]}]}, each resource once, each node once per change, at most 64 changes";
pub(crate) const TOO_MANY_TARGETS: &str = "One save names at most 4,096 nodes across its changes";
pub(crate) const TOO_LONG: &str =
    "A node id, provider, model endpoint, or MCP server name in a change is at most 128 bytes";
const INVALID_BODY_KIND: &str = "invalid_body";
pub(crate) const UNKNOWN_FIREWALL_PROFILE_KIND: &str = "unknown_firewall_profile";

/// One of the hub's resources a node may be given: a provider account, or a
/// custom provider's keyless definition, by the same name a node's list
/// gives it, a model endpoint, or a remote MCP server. `keyless` is
/// explicit in each, so adding a resource never turns a keyless assignment
/// into a keyed one.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Resource {
    ProviderAccount(Assignment),
    Endpoint(EndpointAssignment),
    Mcp(McpAssignment),
    Variable(VariableAssignment),
    Skill(LibraryAssignment),
    Profile(LibraryAssignment),
    Command(LibraryAssignment),
    FirewallProfile(FirewallAssignment),
}

/// One of the hub's firewall profiles, by id.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FirewallAssignment {
    pub id: String,
}

/// One of the hub library's entries, by id, of the kind its resource names.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LibraryAssignment {
    pub id: String,
}

/// One of the hub's lent shell variables, by entry id.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct VariableAssignment {
    pub id: String,
}

/// The entry a node holds under the name of one it was not given, which
/// it holds at most one of.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct HeldVariable {
    pub id: String,
    pub label: String,
}

impl Resource {
    /// The kind and id of a library entry.
    pub(super) fn library(&self) -> Option<(Kind, &str)> {
        match self {
            Self::Skill(entry) => Some((Kind::Skill, &entry.id)),
            Self::Profile(entry) => Some((Kind::Profile, &entry.id)),
            Self::Command(entry) => Some((Kind::Command, &entry.id)),
            _ => None,
        }
    }

    /// Whether `held` holds it without its key, `None` when it does not
    /// hold it: a provider account as named, an endpoint with or without its key.
    fn held_by(&self, held: &Held) -> Option<bool> {
        match self {
            Self::ProviderAccount(provider_account) => held
                .provider_accounts
                .contains(provider_account)
                .then_some(provider_account.keyless),
            Self::Endpoint(endpoint) => held
                .endpoints
                .iter()
                .find(|given| same_endpoint(given, endpoint))
                .map(|given| given.keyless),
            Self::Mcp(server) => held
                .mcp
                .iter()
                .find(|given| given.name == server.name)
                .map(|given| given.keyless),
            Self::Variable(variable) => held.variables.contains(&variable.id).then_some(false),
            Self::Skill(entry) | Self::Profile(entry) | Self::Command(entry) => {
                held.library.contains(&entry.id).then_some(false)
            }
            Self::FirewallProfile(profile) => held.firewall.contains(&profile.id).then_some(false),
        }
    }

    /// Whether it names the same resource as `other`: an endpoint whether
    /// or not with its key.
    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::ProviderAccount(provider_account), Self::ProviderAccount(other)) => {
                provider_account == other
            }
            (Self::Endpoint(endpoint), Self::Endpoint(other)) => same_endpoint(endpoint, other),
            (Self::Mcp(server), Self::Mcp(other)) => server.name == other.name,
            (Self::Variable(variable), Self::Variable(other)) => variable == other,
            (Self::FirewallProfile(profile), Self::FirewallProfile(other)) => profile == other,
            _ => self
                .library()
                .is_some_and(|entry| other.library() == Some(entry)),
        }
    }

    fn name_too_long(&self) -> bool {
        match self {
            Self::ProviderAccount(provider_account) => {
                provider_account.provider.len() > MAX_NAME_BYTES
            }
            Self::Endpoint(endpoint) => endpoint.name.len() > MAX_NAME_BYTES,
            Self::Mcp(server) => server.name.len() > MAX_NAME_BYTES,
            Self::Variable(variable) => variable.id.len() > MAX_HUB_VARIABLE_ID_CHARS,
            Self::Skill(entry) | Self::Profile(entry) | Self::Command(entry) => {
                entry.id.len() > MAX_ENTRY_ID_BYTES
            }
            Self::FirewallProfile(profile) => profile.id.len() > MAX_NAME_BYTES,
        }
    }

    /// Gives it to `held`, as `by` asked.
    fn give(&self, held: &mut Held, by: Option<&Acting>) {
        match self {
            Self::ProviderAccount(provider_account) => {
                held.provider_accounts.push(provider_account.clone())
            }
            Self::Endpoint(endpoint) => held.endpoints.push(endpoint.clone()),
            Self::Mcp(server) => held.mcp.push(McpHeld {
                name: server.name.clone(),
                keyless: server.keyless,
                by: by.cloned(),
            }),
            Self::Variable(variable) => held.variables.push(variable.id.clone()),
            Self::Skill(entry) | Self::Profile(entry) | Self::Command(entry) => {
                held.library.push(entry.id.clone());
            }
            Self::FirewallProfile(profile) => held.firewall.push(profile.id.clone()),
        }
    }

    /// Takes it off `held`, answering whether `held` held it without its
    /// key, `None` when it did not hold it.
    fn take(&self, held: &mut Held) -> Option<bool> {
        let keyless = self.held_by(held)?;
        match self {
            Self::ProviderAccount(provider_account) => held
                .provider_accounts
                .retain(|given| given != provider_account),
            Self::Endpoint(endpoint) => held
                .endpoints
                .retain(|given| !same_endpoint(given, endpoint)),
            Self::Mcp(server) => held.mcp.retain(|given| given.name != server.name),
            Self::Variable(variable) => held.variables.retain(|given| *given != variable.id),
            Self::Skill(entry) | Self::Profile(entry) | Self::Command(entry) => {
                held.library.retain(|given| *given != entry.id);
            }
            Self::FirewallProfile(profile) => held.firewall.retain(|given| *given != profile.id),
        }
        Some(keyless)
    }

    /// The code a node last refused it with.
    fn refused_in<'a>(&self, refusals: &'a Refusals) -> Option<&'a str> {
        match self {
            Self::ProviderAccount(provider_account) => refusals
                .providers
                .iter()
                .find(|refusal| refusal.slug == provider_account.provider)
                .map(|refusal| refusal.code.as_str()),
            Self::Endpoint(endpoint) => refusals
                .endpoints
                .iter()
                .find(|refusal| refusal.class == endpoint.class && refusal.name == endpoint.name)
                .map(|refusal| refusal.code.as_str()),
            Self::Mcp(server) => refusals
                .mcp
                .iter()
                .find(|refusal| refusal.name == server.name)
                .map(|refusal| refusal.code.as_str()),
            Self::Variable(variable) => refusals
                .variables
                .iter()
                .find(|refusal| refusal.id == variable.id)
                .map(|refusal| refusal.code.as_str()),
            Self::Skill(_) | Self::Profile(_) | Self::Command(_) | Self::FirewallProfile(_) => None,
        }
    }

    /// Whether the hub itself may hold it: a library entry or a firewall profile.
    fn held_by_hub(&self) -> bool {
        self.library().is_some() || matches!(self, Self::FirewallProfile(_))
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

impl Change {
    fn targets(&self) -> impl Iterator<Item = &Target> {
        self.add.iter().chain(&self.remove)
    }
}

impl ChangeRequest {
    /// Why the hub does not apply it, `None` when it does: past a bound,
    /// or a resource named twice, or a node named twice in one change.
    fn problem(&self) -> Option<&'static str> {
        let targets: usize = self
            .changes
            .iter()
            .map(|change| change.targets().count())
            .sum();
        if targets > MAX_TARGETS {
            return Some(TOO_MANY_TARGETS);
        }
        if self.changes.iter().any(|change| {
            change.resource.name_too_long()
                || change
                    .targets()
                    .any(|Target::Node(node)| node.len() > MAX_NAME_BYTES)
        }) {
            return Some(TOO_LONG);
        }
        let unique = self.changes.iter().enumerate().all(|(index, change)| {
            let mut named = BTreeSet::new();
            self.changes[..index]
                .iter()
                .all(|earlier| !earlier.resource.same(&change.resource))
                && change.targets().all(|target| named.insert(target))
        });
        (self.changes.is_empty() || self.changes.len() > MAX_CHANGES || !unique)
            .then_some(INVALID_BODY)
    }

    fn adds(&self) -> bool {
        self.changes.iter().any(|change| !change.add.is_empty())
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
    /// The node holds another entry of the variable's name, which the same
    /// change does not take off it.
    Conflict,
}

/// What a change did for one node.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct NodeOutcome {
    pub resource: Resource,
    pub node: String,
    pub outcome: Outcome,
    /// Whether the node holds it, or held it, without its key, which may
    /// differ from what was asked: a node keeps a model endpoint as it was
    /// given until it is taken off. Absent where it neither holds nor held
    /// it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keyless: Option<bool>,
    /// Why it was refused.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// The code under `code`: why the hub keeps the resource, or the
    /// node's own code for a resource it refused.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The entry a [`Outcome::Conflict`] found the node holding.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub held: Option<HeldVariable>,
}

#[derive(Debug, Clone)]
struct Refusal {
    code: &'static str,
    reason: Option<String>,
    held: Option<HeldVariable>,
}

impl Refusal {
    fn of(code: &'static str) -> Self {
        Self {
            code,
            reason: None,
            held: None,
        }
    }

    fn because(code: &'static str, reason: &str) -> Self {
        Self {
            reason: Some(reason.to_owned()),
            ..Self::of(code)
        }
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
    pub provider_accounts: Vec<Assignment>,
    pub endpoints: Vec<EndpointAssignment>,
    /// The hub's MCP servers it holds, with who gave each.
    pub mcp: Vec<McpHeld>,
    /// The hub's custom providers, model endpoints, and MCP servers the
    /// node last refused.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub refused: Vec<RefusedProvider>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub refused_endpoints: Vec<RefusedEndpoint>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub refused_mcp: Vec<RefusedMcpServer>,
    /// The ids of the hub's shell variables it holds.
    pub variables: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub refused_variables: Vec<RefusedVariable>,
    /// The ids of the hub library's entries it holds.
    pub library: Vec<String>,
    /// The ids of the hub's firewall profiles it was given by name.
    pub firewall_profiles: Vec<String>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct AssignmentsReply {
    pub revision: String,
    pub nodes: Vec<NodeHolding>,
    /// The ids of the hub library's entries the hub holds itself.
    pub hub_library: Vec<String>,
    /// The ids of the hub's firewall profiles the hub's own machine was
    /// given by name.
    pub hub_firewall_profiles: Vec<String>,
    /// What the change answered did for each node it named.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub results: Vec<NodeOutcome>,
    /// Each library entry the change gave, with the holders it reached that
    /// keep an entry of their own of its kind and name.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub same_name_on_node: Vec<SameName>,
}

/// A library entry a holder got whose own entry of the same kind and name
/// it keeps too, which its sessions reach by the bare name, the hub's as
/// `hub:<name>`.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct SameName {
    pub id: String,
    pub kind: Kind,
    pub name: String,
    pub nodes: Vec<String>,
}

/// What a change checks each node against, read before it saves.
struct Known<'a> {
    paired: BTreeSet<String>,
    /// Why each resource may not be given, those that may not.
    unoffered: BTreeMap<Resource, Refusal>,
    refusals: BTreeMap<String, Refusals>,
    exports: &'a Exports,
    endpoints: &'a EndpointExports,
    mcp: &'a McpExports,
    /// The hub's lent shell variables, read for a change that adds.
    env: Option<&'a LentEnv>,
    auth: &'a Auth,
    /// Each variable a change takes off a node, by node and entry id.
    removing: BTreeSet<(String, String)>,
    /// Each of those another entry of its name replaces on the node in the
    /// same request, by node and entry id, with the replacing entry's id.
    switches: BTreeMap<(String, String), String>,
    /// Who asked for the change.
    by: Option<Acting>,
    /// The library entries every node the hub manages holds, read for a
    /// change that gives an entry.
    all_nodes: BTreeSet<String>,
}

impl Known<'_> {
    /// Whether `node` may hold `resource` at all: a paired node, or the hub
    /// itself a library entry or a firewall profile.
    fn holds_any(&self, resource: &Resource, node: &str) -> bool {
        self.paired.contains(node) || (node == SELF_NODE && resource.held_by_hub())
    }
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
        Ok(request) => match request.problem() {
            None => request,
            Some(problem) => return refused(StatusCode::BAD_REQUEST, problem, INVALID_BODY_KIND),
        },
        Err(_) => return refused(StatusCode::BAD_REQUEST, INVALID_BODY, INVALID_BODY_KIND),
    };
    let acting = principal.clone();
    let answered = blocking(move || {
        let results = applied(&links, &acting, Some(expected), &request)?;
        let given = given_library(&links, &results)?;
        Ok::<_, Failure>((listing(&links, results)?, given))
    })
    .await;
    let (mut reply, given) = match answered {
        Ok(Ok(answered)) => answered,
        Ok(Err(failure)) => return failure.into_response(),
        Err(error) => return unreadable(&error),
    };
    reply.same_name_on_node = same_names(&state, principal, given).await;
    with_etag(&reply.revision.clone(), Json(reply))
}

/// Each library entry `results` gave or found given, with every holder it
/// reached, for [`same_names`] to narrow.
fn given_library(links: &LinkHub, results: &[NodeOutcome]) -> Result<Vec<SameName>, Failure> {
    let mut given: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for result in results {
        if let Some((_, id)) = result.resource.library()
            && matches!(result.outcome, Outcome::Assigned | Outcome::AlreadyAssigned)
        {
            given.entry(id).or_default().push(result.node.clone());
        }
    }
    if given.is_empty() {
        return Ok(Vec::new());
    }
    let catalog = links.hub_library.catalog()?;
    Ok(given
        .into_iter()
        .filter_map(|(id, nodes)| {
            let entry = catalog.entry(id)?.entry;
            Some(SameName {
                id: entry.id.clone(),
                kind: entry.kind,
                name: entry.name.clone(),
                nodes,
            })
        })
        .collect())
}

/// Applies `request` in one save at `expected`, or at the revision it reads
/// when `None`, and audits and answers what it did for each node.
fn applied(
    links: &LinkHub,
    principal: &Principal,
    expected: Option<u64>,
    request: &ChangeRequest,
) -> Result<Vec<NodeOutcome>, Failure> {
    let _turn = links.granting();
    applied_in_turn(links, principal, expected, request)
}

/// [`applied`] for a caller that holds the hub's granting turn already.
fn applied_in_turn(
    links: &LinkHub,
    principal: &Principal,
    expected: Option<u64>,
    request: &ChangeRequest,
) -> Result<Vec<NodeOutcome>, Failure> {
    let tenures = tenures(links)?;
    let (exports, endpoints, mcp, env) = if request.adds() {
        (
            Exports::read()?,
            EndpointExports::read(&links.store)?,
            McpExports::read(links)?,
            Some(links.lent_env.read()?),
        )
    } else {
        Default::default()
    };
    let known = known(
        links,
        request,
        &exports,
        &endpoints,
        &mcp,
        env.as_ref(),
        principal.acting(),
    )?;
    #[cfg(test)]
    links.hub_provider_accounts.paused(Pause::Checked);
    let mut results = Vec::new();
    loop {
        let at = match expected {
            Some(expected) => expected,
            None => links.hub_provider_accounts.held(&tenures)?.0,
        };
        let saved = links
            .hub_provider_accounts
            .change_held(at, &tenures, |held| {
                results = apply(&request.changes, held, &known);
            })?;
        match saved {
            Some(_) => break,
            None if expected.is_none() => continue,
            None => return Err(Failure::Stale),
        }
    }
    let moved = |of: fn(&Resource) -> bool| {
        results.iter().any(|result| {
            of(&result.resource) && matches!(result.outcome, Outcome::Assigned | Outcome::Removed)
        })
    };
    let library_moved = moved(|resource| resource.library().is_some());
    let firewall_moved = moved(|resource| matches!(resource, Resource::FirewallProfile(_)));
    let firewall = if firewall_moved {
        firewall_revisions(links)?
    } else {
        BTreeMap::new()
    };
    audit(principal, &results, &firewall);
    if library_moved {
        links.library_changed();
    }
    #[cfg(caudra_computers)]
    if firewall_moved {
        links.firewall_changed();
    }
    Ok(results)
}

/// The revision of each of the hub's firewall profiles, by id.
#[cfg(caudra_computers)]
fn firewall_revisions(links: &LinkHub) -> Result<BTreeMap<String, u64>, Failure> {
    let stored = links
        .firewall()
        .store
        .read()
        .map_err(|error| Failure::Unreadable(error.to_string()))?;
    Ok(stored
        .profiles
        .iter()
        .map(|profile| (profile.id.to_string(), profile.revision))
        .collect())
}

/// None on a build without computers, which keeps no firewall profiles.
#[cfg(not(caudra_computers))]
fn firewall_revisions(_links: &LinkHub) -> Result<BTreeMap<String, u64>, Failure> {
    Ok(BTreeMap::new())
}

/// Gives the hub's firewall profile `id` to the nodes `add` names and takes it off those
/// `remove` names, at whatever revision the hub's assignments are at, as `principal` asked.
#[cfg(caudra_computers)]
pub(super) fn change_firewall(
    links: &LinkHub,
    principal: &Principal,
    id: &str,
    add: &[String],
    remove: &[String],
) -> Result<Vec<NodeOutcome>, Failure> {
    let target = |node: &String| Target::Node(node.clone());
    let changes = vec![Change {
        resource: Resource::FirewallProfile(FirewallAssignment { id: id.to_owned() }),
        add: add.iter().map(target).collect(),
        remove: remove.iter().map(target).collect(),
    }];
    applied(links, principal, None, &ChangeRequest { changes })
}

/// Gives the hub's shell variable `id` to the nodes `add` names and takes
/// it off those `remove` names, at whatever revision the hub's assignments
/// are at, as `principal` asked.
pub(super) fn change_variable(
    links: &LinkHub,
    principal: &Principal,
    id: &str,
    add: &[String],
    remove: &[String],
) -> Result<Vec<NodeOutcome>, Failure> {
    if add.is_empty() && remove.is_empty() {
        return Ok(Vec::new());
    }
    let changes = vec![variable_change(id, add, remove)];
    applied(links, principal, None, &ChangeRequest { changes })
}

/// Gives the hub's shell variable `id` to `node`, taking `from` off it in
/// the same change when given, as a switch, for a caller that holds the
/// hub's granting turn already.
pub(super) fn give_variable_in_turn(
    links: &LinkHub,
    principal: &Principal,
    id: &str,
    node: &str,
    from: Option<&str>,
) -> Result<Vec<NodeOutcome>, Failure> {
    let node = [node.to_owned()];
    let mut changes = vec![variable_change(id, &node, &[])];
    changes.extend(from.map(|from| variable_change(from, &[], &node)));
    applied_in_turn(links, principal, None, &ChangeRequest { changes })
}

/// Gives each library entry of `entries`, by kind and id, to every holder
/// of `holders`, or takes it off them, while the hub's assignments read at
/// revision `expected`, as `principal` asked, in one save. Answers what it
/// did for each entry and holder and, given, each entry with the holders
/// it reached for [`same_names`] to narrow.
pub(super) fn change_library(
    links: &LinkHub,
    principal: &Principal,
    entries: &[(Kind, String)],
    holders: &[String],
    adding: bool,
    expected: u64,
) -> Result<(Vec<NodeOutcome>, Vec<SameName>), Failure> {
    if entries.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let targets = || holders.iter().map(|holder| Target::Node(holder.clone()));
    let changes = entries
        .iter()
        .map(|(kind, id)| {
            let entry = LibraryAssignment { id: id.clone() };
            let (add, remove) = match adding {
                true => (targets().collect(), Vec::new()),
                false => (Vec::new(), targets().collect()),
            };
            Change {
                resource: match kind {
                    Kind::Skill => Resource::Skill(entry),
                    Kind::Profile => Resource::Profile(entry),
                    Kind::Command => Resource::Command(entry),
                },
                add,
                remove,
            }
        })
        .collect();
    let results = applied(links, principal, Some(expected), &ChangeRequest { changes })?;
    let given = given_library(links, &results)?;
    Ok((results, given))
}

fn variable_change(id: &str, add: &[String], remove: &[String]) -> Change {
    let target = |node: &String| Target::Node(node.clone());
    Change {
        resource: Resource::Variable(VariableAssignment { id: id.to_owned() }),
        add: add.iter().map(target).collect(),
        remove: remove.iter().map(target).collect(),
    }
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
    let (revision, mut held) = links.hub_provider_accounts.held(&tenures)?;
    let own = held.remove(SELF_NODE).unwrap_or_default();
    let nodes = links
        .pairing
        .registry
        .list()?
        .into_iter()
        .filter(|node| node.revoked_at.is_none())
        .map(|node| {
            let Held {
                provider_accounts,
                endpoints,
                mcp,
                variables,
                library,
                firewall,
            } = held.remove(&node.id).unwrap_or_default();
            let refusals = links.hub_provider_accounts.refused(&node.id);
            NodeHolding {
                label: node.label().to_owned(),
                managed: tenures.contains_key(&node.id),
                provider_accounts,
                endpoints,
                mcp,
                refused: refusals.providers,
                refused_endpoints: refusals.endpoints,
                refused_mcp: refusals.mcp,
                variables,
                refused_variables: refusals.variables,
                library,
                firewall_profiles: firewall,
                node: node.id,
            }
        })
        .collect();
    Ok(AssignmentsReply {
        revision: revision.to_string(),
        nodes,
        hub_library: own.library,
        hub_firewall_profiles: own.firewall,
        results,
        same_name_on_node: Vec::new(),
    })
}

/// What `request` is checked against: the paired nodes, why the hub
/// keeps any resource added, and what each node named refused. The hub
/// reads what it offers only for a request that adds.
fn known<'a>(
    links: &'a LinkHub,
    request: &ChangeRequest,
    exports: &'a Exports,
    endpoints: &'a EndpointExports,
    mcp: &'a McpExports,
    env: Option<&'a LentEnv>,
    by: Option<Acting>,
) -> Result<Known<'a>, Failure> {
    let changes = &request.changes;
    let stored = if request.adds() {
        vault(&links.store)?
    } else {
        Vec::new()
    };
    let gives_library = changes
        .iter()
        .any(|change| !change.add.is_empty() && change.resource.library().is_some());
    let catalog = if gives_library {
        Some(links.hub_library.catalog()?)
    } else {
        None
    };
    let gives_firewall = changes.iter().any(|change| {
        !change.add.is_empty() && matches!(change.resource, Resource::FirewallProfile(_))
    });
    let firewall = if gives_firewall {
        firewall_revisions(links)?
    } else {
        BTreeMap::new()
    };
    let unoffered = changes
        .iter()
        .filter(|change| !change.add.is_empty())
        .filter_map(|change| {
            let refusal = match &change.resource {
                Resource::ProviderAccount(wanted) => {
                    match stored
                        .iter()
                        .find(|provider_account| Assignment::of(provider_account) == *wanted)
                    {
                        None => Some(Refusal::of(UNKNOWN_PROVIDER_ACCOUNT_KIND)),
                        Some(provider_account) => unlendable(provider_account, exports)
                            .map(|reason| Refusal::because(NOT_LEASABLE_KIND, reason)),
                    }
                }
                Resource::Endpoint(wanted) => match endpoints.offered(wanted.class, &wanted.name) {
                    None => Some(Refusal::of(UNKNOWN_ENDPOINT_KIND)),
                    Some(Err(reason)) => Some(Refusal::because(NOT_LEASABLE_KIND, reason)),
                    Some(Ok(keyed)) if keyed == wanted.keyless => {
                        Some(Refusal::of(UNKNOWN_ENDPOINT_KIND))
                    }
                    Some(Ok(_)) => None,
                },
                Resource::Mcp(wanted) => match mcp.offered(&wanted.name) {
                    None => Some(Refusal::of(UNKNOWN_MCP_KIND)),
                    Some(Err(reason)) => Some(Refusal::because(NOT_LEASABLE_KIND, reason)),
                    Some(Ok(keyless)) if keyless != wanted.keyless => {
                        Some(Refusal::of(UNKNOWN_MCP_KIND))
                    }
                    Some(Ok(_)) => None,
                },
                Resource::Variable(wanted) => match env.and_then(|env| env.entry(&wanted.id)) {
                    None => Some(Refusal::of(UNKNOWN_VARIABLE_KIND)),
                    Some(entry) if check_name(&entry.name).is_err() => {
                        Some(Refusal::of(INVALID_NAME_KIND))
                    }
                    Some(_) => None,
                },
                Resource::Skill(_) | Resource::Profile(_) | Resource::Command(_) => {
                    let (kind, id) = change.resource.library()?;
                    match catalog
                        .as_ref()
                        .and_then(|catalog| catalog.entry(id))
                        .filter(|listing| listing.entry.kind == kind)
                    {
                        None => Some(Refusal::of(UNKNOWN_ENTRY_KIND)),
                        Some(listing) => listing.problem.map(|problem| Refusal::of(problem.kind)),
                    }
                }
                Resource::FirewallProfile(wanted) => (!firewall.contains_key(&wanted.id))
                    .then(|| Refusal::of(UNKNOWN_FIREWALL_PROFILE_KIND)),
            };
            refusal.map(|refusal| (change.resource.clone(), refusal))
        })
        .collect();
    let named: BTreeSet<&str> = changes
        .iter()
        .flat_map(|change| change.add.iter())
        .map(|Target::Node(node)| node.as_str())
        .collect();
    let removing: BTreeSet<(String, String)> = changes
        .iter()
        .filter_map(|change| match &change.resource {
            Resource::Variable(variable) => Some((change, &variable.id)),
            _ => None,
        })
        .flat_map(|(change, id)| {
            change
                .remove
                .iter()
                .map(|Target::Node(node)| (node.clone(), id.clone()))
        })
        .collect();
    let named_as = |id: &str| env.and_then(|env| env.entry(id)).map(|entry| &entry.name);
    let switches = changes
        .iter()
        .filter_map(|change| match &change.resource {
            Resource::Variable(variable) => Some((change, &variable.id)),
            _ => None,
        })
        .flat_map(|(change, id)| change.add.iter().map(move |Target::Node(node)| (node, id)))
        .flat_map(|(node, id)| {
            removing
                .iter()
                .filter(move |(removed_from, removed)| {
                    removed_from == node
                        && removed != id
                        && named_as(removed).is_some_and(|name| Some(name) == named_as(id))
                })
                .map(move |taken| (taken.clone(), id.clone()))
        })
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
            .map(|node| (node.to_owned(), links.hub_provider_accounts.refused(node)))
            .collect(),
        exports,
        endpoints,
        mcp,
        env,
        auth: &links.auth,
        removing,
        switches,
        by,
        all_nodes: catalog
            .map(|catalog| catalog.stored.all_nodes)
            .unwrap_or_default(),
    })
}

/// Applies `changes` to what each managed node holds, in order, and
/// answers what each did for each node it named. A switch takes an entry
/// off a node only once the entry of its name that replaces it was given,
/// so a refused add leaves the node as it was and refuses the removal too.
fn apply(changes: &[Change], held: &mut BTreeMap<String, Held>, known: &Known) -> Vec<NodeOutcome> {
    let mut results = Vec::new();
    let mut added: BTreeMap<(String, String), Result<(), &'static str>> = BTreeMap::new();
    let mut switching = Vec::new();
    for change in changes {
        let targets = change.add.iter().map(|target| (target, true));
        for (target, adding) in targets.chain(change.remove.iter().map(|target| (target, false))) {
            let Target::Node(node) = target;
            let replacing = match &change.resource {
                Resource::Variable(variable) => known
                    .switches
                    .get(&(node.clone(), variable.id.clone()))
                    .cloned(),
                _ => None,
            };
            let done = match (adding, replacing) {
                (true, _) => add(&change.resource, target, held, known),
                (false, Some(replacing)) => {
                    switching.push((results.len(), change, target, replacing));
                    Err(Refusal::of(SWITCH_REFUSED_KIND))
                }
                (false, None) => remove(&change.resource, target, held, known),
            };
            if let (true, Resource::Variable(variable)) = (adding, &change.resource) {
                let given = done.as_ref().map(drop).map_err(|refusal| refusal.code);
                added.insert((node.clone(), variable.id.clone()), given);
            }
            results.push(outcome_of(&change.resource, node, done));
        }
    }
    for (at, change, target, replacing) in switching {
        let Target::Node(node) = target;
        let done = match added.get(&(node.clone(), replacing)) {
            Some(Ok(())) => remove(&change.resource, target, held, known),
            Some(Err(code)) => Err(Refusal::because(SWITCH_REFUSED_KIND, code)),
            None => Err(Refusal::of(SWITCH_REFUSED_KIND)),
        };
        results[at] = outcome_of(&change.resource, node, done);
    }
    results
}

fn outcome_of(resource: &Resource, node: &str, done: Done) -> NodeOutcome {
    let (outcome, keyless, refusal) = match done {
        Ok((outcome, keyless)) => (outcome, keyless, None),
        Err(refusal) if refusal.held.is_some() => (Outcome::Conflict, None, Some(refusal)),
        Err(refusal) => (Outcome::Refused, None, Some(refusal)),
    };
    let (code, reason, held) = match refusal {
        Some(Refusal { code, reason, held }) => (Some(code.to_owned()), reason, held),
        None => (None, None, None),
    };
    NodeOutcome {
        resource: resource.clone(),
        node: node.to_owned(),
        outcome,
        keyless,
        code,
        reason,
        held,
    }
}

/// What a change did for one node, and whether the node holds the
/// resource, or held it, without its key.
type Done = Result<(Outcome, Option<bool>), Refusal>;

fn add(
    resource: &Resource,
    Target::Node(node): &Target,
    held: &mut BTreeMap<String, Held>,
    known: &Known,
) -> Done {
    if !known.holds_any(resource, node) {
        return Err(Refusal::of(NO_NODE_KIND));
    }
    if node == SELF_NODE
        && resource
            .library()
            .is_some_and(|(_, id)| OwnId::parse(id).is_some())
    {
        return Err(Refusal::of(OWN_ENTRY_KIND));
    }
    let holding = held.get_mut(node).ok_or(Refusal::of(NOT_MANAGING_KIND))?;
    if let Some(keyless) = resource.held_by(holding) {
        return Ok((Outcome::AlreadyAssigned, Some(keyless)));
    }
    if let Some(refusal) = known.unoffered.get(resource) {
        return Err(refusal.clone());
    }
    if let Some(code) = known
        .refusals
        .get(node)
        .and_then(|refusals| resource.refused_in(refusals))
    {
        return Err(Refusal::because(NODE_REFUSED_KIND, code));
    }
    if let Some((_, id)) = resource.library()
        && node != SELF_NODE
        && !known.all_nodes.contains(id)
        && known.all_nodes.len()
            + holding
                .library
                .iter()
                .filter(|held| !known.all_nodes.contains(*held))
                .count()
            >= MAX_ENTRIES
    {
        return Err(Refusal::of(TOO_MANY_ENTRIES_KIND));
    }
    if let Resource::Variable(variable) = resource
        && let Some(held) = conflicting(&variable.id, node, holding, known)
    {
        return Err(Refusal {
            held: Some(held),
            ..Refusal::of(CONFLICT_KIND)
        });
    }
    resource.give(holding, known.by.as_ref());
    let switched_off = |held: &String| match resource {
        Resource::Variable(variable) => known
            .switches
            .get(&(node.clone(), held.clone()))
            .is_some_and(|replacing| *replacing == variable.id),
        _ => false,
    };
    let kept: Vec<String> = holding
        .variables
        .iter()
        .filter(|held| !switched_off(held))
        .cloned()
        .collect();
    let variables = known
        .env
        .map(|env| env.wire(known.auth, &kept))
        .unwrap_or_default();
    if holding.mcp.len() > MAX_HUB_MCP_SERVERS
        || !fits(
            &holding.provider_accounts,
            known.exports,
            known.endpoints.lendable_all(&holding.endpoints),
            known.mcp.lendable_all(&holding.mcp),
            variables,
        )
    {
        resource.take(holding);
        return Err(Refusal::of(TOO_MANY_KIND));
    }
    Ok((Outcome::Assigned, resource.held_by(holding)))
}

/// The entry of `id`'s name that `holding` holds already, unless the same
/// change takes it off `node`.
fn conflicting(id: &str, node: &str, holding: &Held, known: &Known) -> Option<HeldVariable> {
    let env = known.env?;
    let name = &env.entry(id)?.name;
    holding
        .variables
        .iter()
        .filter(|other| {
            *other != id
                && !known
                    .removing
                    .contains(&(node.to_owned(), (*other).clone()))
        })
        .filter_map(|other| env.entry(other))
        .find(|other| other.name == *name)
        .map(|other| HeldVariable {
            id: other.id.clone(),
            label: other.label.clone(),
        })
}

fn remove(
    resource: &Resource,
    Target::Node(node): &Target,
    held: &mut BTreeMap<String, Held>,
    known: &Known,
) -> Done {
    if !known.holds_any(resource, node) {
        return Err(Refusal::of(NO_NODE_KIND));
    }
    Ok(
        match held
            .get_mut(node)
            .and_then(|holding| resource.take(holding))
        {
            Some(keyless) => (Outcome::Removed, Some(keyless)),
            None => (Outcome::NotAssigned, None),
        },
    )
}

/// Logs each node a change gave a resource or took one off, with the revision `firewall` names
/// for each firewall profile.
fn audit(principal: &Principal, results: &[NodeOutcome], firewall: &BTreeMap<String, u64>) {
    let acting = principal.acting();
    for result in results {
        if let Resource::FirewallProfile(profile) = &result.resource {
            let revision = firewall.get(&profile.id);
            match result.outcome {
                Outcome::Assigned => {
                    tracing::info!(?acting, node = %result.node, profile = %profile.id, revision, "assigned hub firewall profile")
                }
                Outcome::Removed => {
                    tracing::info!(?acting, node = %result.node, profile = %profile.id, revision, "withdrew hub firewall profile")
                }
                _ => {}
            }
            continue;
        }
        let change = match result.outcome {
            Outcome::Assigned => "assigned",
            Outcome::Removed => "removed",
            Outcome::AlreadyAssigned
            | Outcome::NotAssigned
            | Outcome::Refused
            | Outcome::Conflict => continue,
        };
        match &result.resource {
            Resource::ProviderAccount(provider_account) => tracing::info!(
                ?acting,
                node = %result.node,
                provider = %provider_account.provider,
                provider_account = %provider_account.provider_account,
                keyless = result.keyless,
                change,
                "changed which hub provider accounts a node may use"
            ),
            Resource::Endpoint(endpoint) => tracing::info!(
                ?acting,
                node = %result.node,
                class = endpoint.class.as_str(),
                endpoint = %endpoint.name,
                keyless = result.keyless,
                change,
                "changed which hub model endpoints a node may use"
            ),
            Resource::Mcp(server) => tracing::info!(
                ?acting,
                node = %result.node,
                server = %server.name,
                keyless = result.keyless,
                change,
                "changed which hub MCP servers a node may use"
            ),
            Resource::Variable(variable) => tracing::info!(
                ?acting,
                node = %result.node,
                variable = %variable.id,
                change,
                "changed which hub shell variables a node may use"
            ),
            Resource::Skill(entry) | Resource::Profile(entry) | Resource::Command(entry) => {
                tracing::info!(
                    ?acting,
                    node = %result.node,
                    entry = %entry.id,
                    kind = ?result.resource.library().map(|(kind, _)| kind.manifest_kind()),
                    change,
                    "changed which hub library entries a node holds"
                );
            }
            Resource::FirewallProfile(_) => {}
        }
    }
}
