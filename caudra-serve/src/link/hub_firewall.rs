//! The firewall profiles a hub keeps to assign the nodes it manages and its own machine, at
//! `/api/hub-firewall`: each a name and a normalized policy, with a revision that moves on with
//! each edit and the digest of its rules. `/api/hub-assignments` gives a profile to a node, and
//! a profile for all nodes reaches every node the hub manages and the hub's own machine. The
//! hub keeps in memory what each holder last said of each profile, which the listing reads as
//! its status.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Not;
use std::path::Path;
use std::slice;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use axum::body::{Bytes, to_bytes};
use axum::extract::{Path as UrlPath, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Extension, Json, Router};
use caudra_computer::firewall::{FirewallError, Policy, Preset, presets};
use caudra_computer::registry::{
    AdoptedProfile, ComputerOutcome, HubProfile, MirrorOutcome, MirrorReport,
};
use caudra_link::LinkError;
use caudra_storage::auth::now_millis;
use caudra_storage::computers::FirewallProfileId;
use caudra_storage::id::{ComputerId, HubFirewallProfileId};
use caudra_storage::private_file::{PrivateFile, PrivateFileError};
use http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};

use super::hub_assignments::{NodeOutcome, UNKNOWN_FIREWALL_PROFILE_KIND, change_firewall};
use super::hub_provider_accounts::{Failure, StoreError, tenures};
use super::{LinkHub, blocking};
use crate::auth::Principal;
use crate::computers::FIREWALLS_PATH;
use crate::manage::LOCK_UNAVAILABLE_KIND;
use crate::node::{Caller, SELF_NODE};
use crate::precondition::{STALE_KIND, if_match_counter, refused, with_etag};
use crate::routes::{AppState, get_from_node};

pub(crate) const HUB_FIREWALL_PATH: &str = "/api/hub-firewall";
pub(crate) const HUB_FIREWALL_PROFILES_PATH: &str = "/api/hub-firewall/profiles";
pub(crate) const HUB_FIREWALL_PROFILE_PATH: &str = "/api/hub-firewall/profiles/{id}";
pub(crate) const HUB_FIREWALL_IMPORT_PATH: &str = "/api/hub-firewall/import";
/// The version of the file.
pub(crate) const HUB_FIREWALL_PROFILES_VERSION: u32 = 1;
const HUB_FIREWALL_PROFILES_FILE: &str = "hub-firewall-profiles.json";
const HUB_FIREWALL_PROFILES_FILE_NAME: &str = "serve/hub-firewall-profiles.json";
const HUB_FIREWALL_PROFILES_LIMIT: usize = 8 * 1024 * 1024;
/// How many profiles the hub keeps, which bounds what one sync frame carries.
pub(crate) const MAX_PROFILES: usize = 128;
const MAX_NAME_CHARS: usize = 80;
/// How much of a holder's reason the hub keeps.
const MAX_REASON_CHARS: usize = 512;
/// How many computers of one holder's report the hub keeps for each profile.
const MAX_REPORTED_COMPUTERS: usize = 256;
const MAX_STATUS_CHARS: usize = 32;
/// How many computers, over every machine, one save of a profile names as reviewed.
const MAX_REVIEWED: usize = 1024;
const IMPORT_WITHIN: Duration = Duration::from_secs(30);
/// The kind of source a machine's own profile names in its listing.
const LOCAL_SOURCE: &str = "local";
const REVISION_REQUIRED: &str = "Send the ETag the firewall profiles were read with in If-Match";
const STALE: &str = "The hub's firewall profiles changed since they were read, so nothing was saved. Read them again";
const INVALID_BODY: &str = "Send {\"name\": ..., \"policy\": {...}} or {\"name\": ..., \"presets\": \"id@version+...\"}, with \"all_nodes\" optional";
const INVALID_BODY_KIND: &str = "invalid_body";
const ONE_SOURCE: &str = "Send either a policy or presets, not both";
const UNKNOWN: &str = "The hub keeps no firewall profile with this id";
const NAME_TAKEN: &str = "Another hub firewall profile has this name";
const NAME_TAKEN_KIND: &str = "name_taken";
const INVALID_NAME_KIND: &str = "invalid_name";
const INVALID_POLICY_KIND: &str = "invalid_policy";
const TOO_MANY_KIND: &str = "too_many";
const NOT_LOCAL: &str =
    "Only one of the node's own firewall profiles moves to the hub, at the revision it lists";
const NOT_LOCAL_KIND: &str = "not_local";
const NODE_REPLY: &str = "The node's answer did not list its firewall profiles";
const NODE_REPLY_KIND: &str = "node_reply";
const UNREADABLE: &str = "The hub's firewall profiles could not be read. See the server's log";
const UNREADABLE_KIND: &str = "unreadable";
const LOCK_UNAVAILABLE: &str =
    "Another process was saving the hub's firewall profiles, so nothing was saved. Try again";
/// Another process writes the profiles file for moments, so a write it holds up is tried again
/// this often, this long apart, before it fails.
const BUSY_TRIES: u32 = 20;
const BUSY_WAIT: Duration = Duration::from_millis(50);

/// One of the hub's firewall profiles. `imported_from` names the node's own profile it moved
/// from, which that node adopts in place.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HubFirewallProfile {
    pub id: HubFirewallProfileId,
    pub name: String,
    pub policy: Policy,
    /// The presets it was made of, `id@version` joined by `+`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presets: Option<String>,
    pub revision: u64,
    pub digest: String,
    pub updated_ms: u64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub all_nodes: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imported_from: Option<ImportedFrom>,
    /// The computers of each machine, by node, someone reviewed taking these rules. A machine
    /// holds back rules that let a computer reach more unless every computer following its copy
    /// is among them.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub reviewed: BTreeMap<String, Vec<ComputerId>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ImportedFrom {
    pub node: String,
    pub profile: FirewallProfileId,
    pub revision: u64,
}

impl HubFirewallProfile {
    /// The profile as `node` takes it, naming the node's own profile to adopt when it moved
    /// from there.
    pub(super) fn wire(&self, node: &str) -> HubProfile {
        HubProfile {
            id: self.id,
            name: self.name.clone(),
            revision: self.revision,
            digest: self.digest.clone(),
            policy: self.policy.clone(),
            presets: self.presets.clone(),
            adopt: self
                .imported_from
                .as_ref()
                .filter(|imported| imported.node == node)
                .map(|imported| AdoptedProfile {
                    profile: imported.profile,
                    revision: imported.revision,
                }),
            reviewed: self.reviewed.get(node).cloned().unwrap_or_default(),
        }
    }
}

fn is_false(value: &bool) -> bool {
    !value
}

/// What a holder last said of one profile, in the tenure the hub managed it in, `""` for the
/// hub's own machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HolderReport {
    pub tenure: String,
    pub revision: u64,
    pub outcome: MirrorOutcome,
    pub at_ms: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Stored {
    version: u32,
    pub revision: u64,
    pub profiles: Vec<HubFirewallProfile>,
}

/// What each holder said last of the profiles it holds, by node and profile, kept in memory apart
/// from the profiles, so no report grows their file or holds up an edit. A holder says it again
/// each time its sync opens. Each report is bounded, and a holder's replaces what it said before.
#[derive(Default)]
pub(crate) struct HolderReports(
    Mutex<HashMap<String, HashMap<HubFirewallProfileId, HolderReport>>>,
);

impl HolderReports {
    fn held(&self) -> MutexGuard<'_, HashMap<String, HashMap<HubFirewallProfileId, HolderReport>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keeps what `node`, in `tenure`, said of the whole set it was sent, in place of what it
    /// said before.
    pub(crate) fn note(&self, node: &str, tenure: &str, reports: Vec<MirrorReport>) {
        let at_ms = now_millis();
        let kept = reports
            .into_iter()
            .map(|report| {
                let held = HolderReport {
                    tenure: tenure.to_owned(),
                    revision: report.revision,
                    outcome: bounded(report.outcome),
                    at_ms,
                };
                (report.id, held)
            })
            .collect();
        self.held().insert(node.to_owned(), kept);
    }

    fn of(&self, node: &str, profile: HubFirewallProfileId) -> Option<HolderReport> {
        self.held()
            .get(node)
            .and_then(|reports| reports.get(&profile))
            .cloned()
    }
}

/// `outcome` as the hub keeps it: each text clipped, and at most [`MAX_REPORTED_COMPUTERS`]
/// computers, each once.
fn bounded(outcome: MirrorOutcome) -> MirrorOutcome {
    match outcome {
        MirrorOutcome::Failed { reason, retrying } => MirrorOutcome::Failed {
            reason: clipped(reason, MAX_REASON_CHARS),
            retrying,
        },
        MirrorOutcome::Applied { computers } => MirrorOutcome::Applied {
            computers: bounded_computers(computers),
        },
        MirrorOutcome::Unreviewed { computers } => MirrorOutcome::Unreviewed {
            computers: bounded_computers(computers),
        },
    }
}

fn bounded_computers(computers: Vec<ComputerOutcome>) -> Vec<ComputerOutcome> {
    let mut seen = HashSet::new();
    computers
        .into_iter()
        .filter(|computer| seen.insert(computer.id))
        .take(MAX_REPORTED_COMPUTERS)
        .map(|computer| ComputerOutcome {
            id: computer.id,
            name: clipped(computer.name, MAX_NAME_CHARS),
            status: clipped(computer.status, MAX_STATUS_CHARS),
            error: computer.error.map(|error| clipped(error, MAX_REASON_CHARS)),
        })
        .collect()
}

fn clipped(text: String, chars: usize) -> String {
    match text.char_indices().nth(chars) {
        Some((end, _)) => text[..end].to_owned(),
        None => text,
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum FirewallStoreError {
    #[error(transparent)]
    File(#[from] PrivateFileError),
    #[error(
        "{HUB_FIREWALL_PROFILES_FILE_NAME} is not a hub firewall profiles file this server reads"
    )]
    Corrupt,
    #[error("{HUB_FIREWALL_PROFILES_FILE_NAME} is version {0}, which this server does not read")]
    Version(u32),
}

/// The hub's firewall profiles, in one owner-only file.
pub(crate) struct HubFirewallStore {
    file: PrivateFile,
    writing: Mutex<()>,
}

impl HubFirewallStore {
    pub(crate) fn open(serve_directory: &Path) -> Result<Self, LinkError> {
        Ok(Self {
            file: PrivateFile::new(
                serve_directory.join(HUB_FIREWALL_PROFILES_FILE),
                HUB_FIREWALL_PROFILES_LIMIT,
            )?,
            writing: Mutex::default(),
        })
    }

    fn writing(&self) -> MutexGuard<'_, ()> {
        self.writing.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn read(&self) -> Result<Stored, FirewallStoreError> {
        decode(self.file.load()?.data.as_deref())
    }

    /// Saves what `change` made of the store, unless it answered `None`, with the revision
    /// moved on, and answers the store as saved. A write another process holds up for moments
    /// is tried again a few times before it fails.
    fn save(
        &self,
        mut change: impl FnMut(&mut Stored) -> Result<Option<()>, FirewallFailure>,
    ) -> Result<Option<Stored>, FirewallFailure> {
        let _writing = self.writing();
        let mut tries = 1;
        loop {
            let snapshot = self.file.load().map_err(FirewallStoreError::from)?;
            let mut stored = decode(snapshot.data.as_deref())?;
            if change(&mut stored)?.is_none() {
                return Ok(None);
            }
            stored.revision += 1;
            let bytes = serde_json::to_vec(&stored).map_err(|_| FirewallStoreError::Corrupt)?;
            match self.file.compare_exchange(&snapshot.revision, Some(&bytes)) {
                Ok(_) => return Ok(Some(stored)),
                Err(PrivateFileError::Conflict) => {}
                Err(PrivateFileError::Busy) if tries < BUSY_TRIES => {
                    tries += 1;
                    thread::sleep(BUSY_WAIT);
                }
                Err(error) => return Err(FirewallStoreError::from(error).into()),
            }
        }
    }

    /// Adds a profile while the store is at `expected`, or at any revision without one.
    pub(super) fn create(
        &self,
        expected: Option<u64>,
        name: &str,
        rules: Rules,
        all_nodes: bool,
        imported_from: Option<ImportedFrom>,
    ) -> Result<(u64, HubFirewallProfile), FirewallFailure> {
        let name = checked_name(name)?;
        let digest = rules.policy.digest().map_err(FirewallFailure::invalid)?;
        let profile = HubFirewallProfile {
            id: HubFirewallProfileId::generate(),
            name,
            policy: rules.policy,
            presets: rules.presets,
            revision: 1,
            digest,
            updated_ms: now_millis(),
            all_nodes,
            imported_from,
            reviewed: BTreeMap::new(),
        };
        let saved = self.save(|stored| {
            if expected.is_some_and(|expected| expected != stored.revision) {
                return Err(FirewallFailure::Stale);
            }
            if stored.profiles.len() >= MAX_PROFILES {
                return Err(FirewallFailure::TooMany);
            }
            if let Some(held) = stored
                .profiles
                .iter()
                .find(|held| held.name == profile.name)
            {
                return Err(FirewallFailure::NameTaken(held.id));
            }
            stored.profiles.push(profile.clone());
            Ok(Some(()))
        })?;
        Ok((saved.map_or(0, |stored| stored.revision), profile))
    }

    /// Changes profile `id` as `change` asks while the store is at `expected`. Its revision
    /// moves on when its name, rules, or reviewed computers changed, so each holder's report of
    /// the last revision reads as on its way until the holder took the change.
    pub(super) fn update(
        &self,
        expected: u64,
        id: &str,
        change: &ProfileChange,
    ) -> Result<(u64, HubFirewallProfile), FirewallFailure> {
        let name = change.name.as_deref().map(checked_name).transpose()?;
        let rules = change.rules()?;
        if change
            .reviewed
            .as_ref()
            .is_some_and(|reviewed| reviewed.values().map(Vec::len).sum::<usize>() > MAX_REVIEWED)
        {
            return Err(FirewallFailure::TooManyReviewed);
        }
        let digest = rules
            .as_ref()
            .map(|rules| rules.policy.digest().map_err(FirewallFailure::invalid))
            .transpose()?;
        let mut changed = None;
        let saved = self.save(|stored| {
            if stored.revision != expected {
                return Err(FirewallFailure::Stale);
            }
            if let Some(name) = &name
                && let Some(held) = stored
                    .profiles
                    .iter()
                    .find(|held| held.name == *name && held.id.to_string() != id)
            {
                return Err(FirewallFailure::NameTaken(held.id));
            }
            let profile = stored
                .profiles
                .iter_mut()
                .find(|profile| profile.id.to_string() == id)
                .ok_or(FirewallFailure::Unknown)?;
            let mut edited = profile.clone();
            if let Some(name) = &name {
                edited.name.clone_from(name);
            }
            if let (Some(rules), Some(digest)) = (&rules, &digest) {
                edited.policy = rules.policy.clone();
                edited.presets.clone_from(&rules.presets);
                edited.digest.clone_from(digest);
            }
            match &change.reviewed {
                Some(reviewed) => edited.reviewed.clone_from(reviewed),
                None if edited.digest != profile.digest => edited.reviewed.clear(),
                None => {}
            }
            if edited.name != profile.name
                || edited.digest != profile.digest
                || edited.reviewed != profile.reviewed
            {
                edited.revision += 1;
                edited.updated_ms = now_millis();
            }
            if let Some(all_nodes) = change.all_nodes {
                edited.all_nodes = all_nodes;
            }
            if edited == *profile {
                changed = Some(edited);
                return Ok(None);
            }
            *profile = edited.clone();
            changed = Some(edited);
            Ok(Some(()))
        })?;
        let profile = changed.ok_or(FirewallFailure::Unknown)?;
        Ok((saved.map_or(expected, |stored| stored.revision), profile))
    }

    /// Removes profile `id` while the store is at `expected`.
    pub(super) fn remove(
        &self,
        expected: u64,
        id: &str,
    ) -> Result<(u64, HubFirewallProfile), FirewallFailure> {
        let mut removed = None;
        let saved = self.save(|stored| {
            if stored.revision != expected {
                return Err(FirewallFailure::Stale);
            }
            let at = stored
                .profiles
                .iter()
                .position(|profile| profile.id.to_string() == id)
                .ok_or(FirewallFailure::Unknown)?;
            removed = Some(stored.profiles.remove(at));
            Ok(Some(()))
        })?;
        let profile = removed.ok_or(FirewallFailure::Unknown)?;
        Ok((saved.map_or(expected, |stored| stored.revision), profile))
    }
}

fn decode(data: Option<&[u8]>) -> Result<Stored, FirewallStoreError> {
    let Some(data) = data else {
        return Ok(Stored {
            version: HUB_FIREWALL_PROFILES_VERSION,
            ..Stored::default()
        });
    };
    let stored: Stored = serde_json::from_slice(data).map_err(|_| FirewallStoreError::Corrupt)?;
    match stored.version {
        HUB_FIREWALL_PROFILES_VERSION => Ok(stored),
        version => Err(FirewallStoreError::Version(version)),
    }
}

fn checked_name(name: &str) -> Result<String, FirewallFailure> {
    let name = name.trim();
    if name.is_empty()
        || name.chars().count() > MAX_NAME_CHARS
        || name.chars().any(char::is_control)
    {
        return Err(FirewallFailure::InvalidName);
    }
    Ok(name.to_owned())
}

/// A profile's rules: a normalized policy, and the presets it was made of.
pub(crate) struct Rules {
    pub policy: Policy,
    pub presets: Option<String>,
}

impl Rules {
    fn of(
        policy: Option<Policy>,
        presets: Option<String>,
    ) -> Result<Option<Self>, FirewallFailure> {
        match (policy, presets) {
            (Some(_), Some(_)) => Err(FirewallFailure::Invalid(ONE_SOURCE.to_owned())),
            (Some(policy), None) => Ok(Some(Self {
                policy: policy.normalize().map_err(FirewallFailure::invalid)?.policy,
                presets: None,
            })),
            (None, Some(presets)) => Ok(Some(Self {
                policy: Policy::from_presets(&presets).map_err(FirewallFailure::invalid)?,
                presets: Some(presets),
            })),
            (None, None) => Ok(None),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NewProfile {
    name: String,
    #[serde(default)]
    policy: Option<Policy>,
    #[serde(default)]
    presets: Option<String>,
    #[serde(default)]
    all_nodes: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProfileChange {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub policy: Option<Policy>,
    #[serde(default)]
    pub presets: Option<String>,
    #[serde(default)]
    pub all_nodes: Option<bool>,
    /// The computers of each machine, by node, the person saving reviewed taking the rules.
    /// Without it, a change of rules leaves none reviewed.
    #[serde(default)]
    pub reviewed: Option<BTreeMap<String, Vec<ComputerId>>>,
}

impl ProfileChange {
    fn rules(&self) -> Result<Option<Rules>, FirewallFailure> {
        Rules::of(self.policy.clone(), self.presets.clone())
    }
}

/// A node's own profile `profile`, at `revision`, to move to the hub.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Import {
    node: String,
    profile: FirewallProfileId,
    revision: u64,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    all_nodes: bool,
}

/// A node's firewall listing, of which an import reads the profiles.
#[derive(Debug, Deserialize)]
pub(super) struct NodeFirewalls {
    pub profiles: Vec<NodeProfile>,
}

#[derive(Debug, Deserialize)]
pub(super) struct NodeProfile {
    pub id: FirewallProfileId,
    pub name: String,
    pub revision: u64,
    pub policy: Policy,
    #[serde(default)]
    source: Option<NodeProfileSource>,
}

/// Where a node's profile comes from, read by its kind alone, so a kind a later build adds
/// still reads.
#[derive(Debug, Deserialize)]
struct NodeProfileSource {
    kind: String,
}

impl NodeProfile {
    /// Whether the node made the profile itself rather than took it from a hub.
    pub(super) fn is_local(&self) -> bool {
        self.source
            .as_ref()
            .is_none_or(|source| source.kind == LOCAL_SOURCE)
    }
}

/// How a holder stands with a profile: it applied or could not apply its revision now, it held
/// it back as it lets computers nobody reviewed reach more, its sync is open and it has not said
/// so yet, or it is not linked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HolderStatus {
    Applied,
    Failed,
    Unreviewed,
    Updating,
    Offline,
}

/// One node that holds a profile, given it by name or for all nodes, and how it stands, with
/// what it last said.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Holder {
    pub node: String,
    pub assigned: bool,
    pub status: HolderStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reported_revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Whether the holder, linked now, tries again a while after it failed.
    #[serde(skip_serializing_if = "Not::not", default)]
    pub retrying: bool,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub computers: Vec<ComputerOutcome>,
    /// The computers among `computers` that keep the old rules until someone reviews them.
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub unreviewed: Vec<ComputerId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ListedProfile {
    pub profile: HubFirewallProfile,
    pub holders: Vec<Holder>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct HubFirewallReply {
    pub revision: String,
    pub profiles: Vec<ListedProfile>,
    /// The presets this build offers, which a hub that runs no computers lists too.
    #[serde(skip_deserializing)]
    pub presets: &'static [Preset],
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(Deserialize))]
pub(crate) struct ProfileReply {
    pub revision: String,
    pub profile: HubFirewallProfile,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub results: Vec<NodeOutcome>,
}

/// Why a request changed nothing.
#[derive(Debug)]
pub(super) enum FirewallFailure {
    Accounts(Failure),
    Store(FirewallStoreError),
    Stale,
    Unknown,
    /// Another profile, this one, has the name.
    NameTaken(HubFirewallProfileId),
    InvalidName,
    Invalid(String),
    TooMany,
    TooManyReviewed,
    NotLocal,
    NodeReply,
}

impl FirewallFailure {
    fn invalid(error: FirewallError) -> Self {
        Self::Invalid(error.to_string())
    }
}

impl From<FirewallStoreError> for FirewallFailure {
    fn from(error: FirewallStoreError) -> Self {
        Self::Store(error)
    }
}

impl From<StoreError> for FirewallFailure {
    fn from(error: StoreError) -> Self {
        Self::Accounts(error.into())
    }
}

impl From<LinkError> for FirewallFailure {
    fn from(error: LinkError) -> Self {
        Self::Accounts(error.into())
    }
}

impl From<Failure> for FirewallFailure {
    fn from(failure: Failure) -> Self {
        Self::Accounts(failure)
    }
}

impl IntoResponse for FirewallFailure {
    fn into_response(self) -> Response {
        match self {
            Self::Accounts(failure) => failure.into_response(),
            Self::Store(FirewallStoreError::File(
                error @ (PrivateFileError::Busy | PrivateFileError::LockUnavailable(_)),
            )) => {
                tracing::warn!(%error, "could not save the hub's firewall profiles");
                refused(
                    StatusCode::SERVICE_UNAVAILABLE,
                    LOCK_UNAVAILABLE,
                    LOCK_UNAVAILABLE_KIND,
                )
            }
            Self::Store(error) => {
                tracing::error!(%error, "could not read the hub's firewall profiles");
                refused(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    UNREADABLE,
                    UNREADABLE_KIND,
                )
            }
            Self::Stale => refused(StatusCode::PRECONDITION_FAILED, STALE, STALE_KIND),
            Self::Unknown => refused(
                StatusCode::NOT_FOUND,
                UNKNOWN,
                UNKNOWN_FIREWALL_PROFILE_KIND,
            ),
            Self::NameTaken(held) => refused(
                StatusCode::CONFLICT,
                &format!("{NAME_TAKEN}: {held}"),
                NAME_TAKEN_KIND,
            ),
            Self::InvalidName => refused(
                StatusCode::BAD_REQUEST,
                &format!("Name the profile with 1 to {MAX_NAME_CHARS} characters"),
                INVALID_NAME_KIND,
            ),
            Self::Invalid(error) => refused(StatusCode::BAD_REQUEST, &error, INVALID_POLICY_KIND),
            Self::TooMany => refused(
                StatusCode::CONFLICT,
                &format!("The hub keeps at most {MAX_PROFILES} firewall profiles"),
                TOO_MANY_KIND,
            ),
            Self::TooManyReviewed => refused(
                StatusCode::BAD_REQUEST,
                &format!("Review at most {MAX_REVIEWED} computers in one save"),
                TOO_MANY_KIND,
            ),
            Self::NotLocal => refused(StatusCode::CONFLICT, NOT_LOCAL, NOT_LOCAL_KIND),
            Self::NodeReply => refused(StatusCode::BAD_GATEWAY, NODE_REPLY, NODE_REPLY_KIND),
        }
    }
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(HUB_FIREWALL_PATH, get(read))
        .route(HUB_FIREWALL_PROFILES_PATH, post(create))
        .route(HUB_FIREWALL_PROFILE_PATH, put(update).delete(remove))
        .route(HUB_FIREWALL_IMPORT_PATH, post(import))
}

/// Runs `work` on the hub's links off the runtime, answering what it answers.
async fn answered<T: IntoResponse + Send + 'static>(
    state: &AppState,
    work: impl FnOnce(&LinkHub) -> Result<T, FirewallFailure> + Send + 'static,
) -> Response {
    let links = match super::api::links(state) {
        Ok(links) => Arc::clone(links),
        Err(refusal) => return *refusal,
    };
    match blocking(move || work(&links)).await {
        Ok(Ok(answer)) => answer.into_response(),
        Ok(Err(failure)) => failure.into_response(),
        Err(error) => FirewallFailure::from(error).into_response(),
    }
}

fn invalid_body() -> Response {
    refused(StatusCode::BAD_REQUEST, INVALID_BODY, INVALID_BODY_KIND)
}

fn expected(headers: &HeaderMap) -> Result<u64, Response> {
    if_match_counter(headers).map_err(|unmet| unmet.refusal(REVISION_REQUIRED, STALE))
}

fn profile_reply(
    revision: u64,
    profile: HubFirewallProfile,
    results: Vec<NodeOutcome>,
) -> Response {
    let revision = revision.to_string();
    with_etag(
        &revision.clone(),
        Json(ProfileReply {
            revision,
            profile,
            results,
        }),
    )
}

/// `GET /api/hub-firewall`: every profile, each holder and how it stands, with the store's
/// revision in `ETag`.
async fn read(State(state): State<Arc<AppState>>) -> Response {
    answered(&state, |links| {
        let reply = listing(links)?;
        Ok(with_etag(&reply.revision.clone(), Json(reply)))
    })
    .await
}

/// `POST /api/hub-firewall/profiles`: adds a profile of a policy or of presets.
async fn create(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    body: Bytes,
) -> Response {
    let Ok(new) = serde_json::from_slice::<NewProfile>(&body) else {
        return invalid_body();
    };
    answered(&state, move |links| {
        let rules = Rules::of(new.policy, new.presets)?
            .ok_or_else(|| FirewallFailure::Invalid(INVALID_BODY.to_owned()))?;
        let (revision, profile) =
            links
                .firewall()
                .store
                .create(None, &new.name, rules, new.all_nodes, None)?;
        tracing::info!(acting = ?principal.acting(), profile = %profile.id, name = %profile.name, revision = profile.revision, all_nodes = profile.all_nodes, "added a hub firewall profile");
        links.firewall_changed();
        Ok((
            StatusCode::CREATED,
            profile_reply(revision, profile, Vec::new()),
        ))
    })
    .await
}

/// `PUT /api/hub-firewall/profiles/{id}` with `If-Match`: renames a profile, replaces its
/// rules, or sets whether it reaches all nodes.
async fn update(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let expected = match expected(&headers) {
        Ok(expected) => expected,
        Err(refusal) => return refusal,
    };
    let Ok(change) = serde_json::from_slice::<ProfileChange>(&body) else {
        return invalid_body();
    };
    answered(&state, move |links| {
        let (revision, profile) = links.firewall().store.update(expected, &id, &change)?;
        tracing::info!(acting = ?principal.acting(), profile = %profile.id, name = %profile.name, revision = profile.revision, all_nodes = profile.all_nodes, "changed a hub firewall profile");
        links.firewall_changed();
        Ok(profile_reply(revision, profile, Vec::new()))
    })
    .await
}

/// `DELETE /api/hub-firewall/profiles/{id}` with `If-Match`: removes a profile and withdraws it
/// from every holder, whose copy detaches and keeps its rules.
async fn remove(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
) -> Response {
    let expected = match expected(&headers) {
        Ok(expected) => expected,
        Err(refusal) => return refusal,
    };
    answered(&state, move |links| {
        let (revision, profile) = links.firewall().store.remove(expected, &id)?;
        tracing::info!(acting = ?principal.acting(), profile = %profile.id, name = %profile.name, "removed a hub firewall profile");
        let withdrawn = links.hub_provider_accounts.withdraw_firewall(&id);
        links.firewall_changed();
        for node in &withdrawn? {
            tracing::info!(acting = ?principal.acting(), %node, profile = %profile.id, revision = profile.revision, "withdrew hub firewall profile");
        }
        Ok(profile_reply(revision, profile, Vec::new()))
    })
    .await
}

/// `POST /api/hub-firewall/import`: reads `node`'s own profile `profile` at `revision` through
/// the node's API as `principal`, adds it to the hub, and assigns it back to the node, which
/// then holds its own profile as the hub's copy, its computers untouched.
async fn import(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    body: Bytes,
) -> Response {
    let Ok(import) = serde_json::from_slice::<Import>(&body) else {
        return invalid_body();
    };
    let caller = Caller {
        principal: Some(principal.clone()),
        same_origin: true,
        session: None,
    };
    let reply = get_from_node(
        &state.nodes,
        caller,
        &import.node,
        FIREWALLS_PATH,
        IMPORT_WITHIN,
    )
    .await;
    if reply.status() != StatusCode::OK {
        return reply;
    }
    let Some(listed) = to_bytes(reply.into_body(), HUB_FIREWALL_PROFILES_LIMIT)
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice::<NodeFirewalls>(&bytes).ok())
    else {
        return FirewallFailure::NodeReply.into_response();
    };
    let Some(own) = listed.profiles.into_iter().find(|profile| {
        profile.id == import.profile && profile.revision == import.revision && profile.is_local()
    }) else {
        return FirewallFailure::NotLocal.into_response();
    };
    answered(&state, move |links| {
        let rules = Rules {
            policy: own.policy.normalize().map_err(FirewallFailure::invalid)?.policy,
            presets: None,
        };
        let imported_from = ImportedFrom {
            node: import.node.clone(),
            profile: own.id,
            revision: own.revision,
        };
        let name = import.name.unwrap_or(own.name);
        let (revision, profile) = links.firewall().store.create(
            None,
            &name,
            rules,
            import.all_nodes,
            Some(imported_from),
        )?;
        tracing::info!(acting = ?principal.acting(), node = %import.node, profile = %profile.id, name = %profile.name, revision = profile.revision, from = %own.id, "moved a node's firewall profile to the hub");
        let results = match import.all_nodes {
            true => Vec::new(),
            false => change_firewall(
                links,
                &principal,
                &profile.id.to_string(),
                slice::from_ref(&import.node),
                &[],
            )?,
        };
        links.firewall_changed();
        Ok((
            StatusCode::CREATED,
            profile_reply(revision, profile, results),
        ))
    })
    .await
}

/// Every profile, with each holder: each node the hub manages and the hub itself, given the
/// profile by name or for all nodes.
pub(super) fn listing(links: &LinkHub) -> Result<HubFirewallReply, FirewallFailure> {
    let tenures = tenures(links)?;
    let (_, held) = links.hub_provider_accounts.held(&tenures)?;
    let stored = links.firewall().store.read()?;
    let syncing = links.firewall().syncing_now();
    let reports = &links.firewall().reports;
    let tenure_of = |node: &str| match node == SELF_NODE {
        true => Some(String::new()),
        false => tenures.get(node).map(ToString::to_string),
    };
    let profiles = stored
        .profiles
        .iter()
        .map(|profile| {
            let id = profile.id.to_string();
            let mut holders: BTreeMap<&str, bool> = held
                .iter()
                .filter(|(_, held)| held.firewall.contains(&id))
                .map(|(node, _)| (node.as_str(), true))
                .collect();
            if profile.all_nodes {
                for node in tenures.keys().map(String::as_str).chain([SELF_NODE]) {
                    holders.entry(node).or_insert(false);
                }
            }
            let holders = holders
                .into_iter()
                .map(|(node, assigned)| {
                    let report = reports
                        .of(node, profile.id)
                        .filter(|report| tenure_of(node).as_deref() == Some(&report.tenure));
                    holder(
                        node,
                        assigned,
                        profile,
                        report.as_ref(),
                        syncing.contains(node),
                    )
                })
                .collect();
            ListedProfile {
                profile: profile.clone(),
                holders,
            }
        })
        .collect();
    Ok(HubFirewallReply {
        revision: stored.revision.to_string(),
        profiles,
        presets: presets(),
    })
}

fn holder(
    node: &str,
    assigned: bool,
    profile: &HubFirewallProfile,
    report: Option<&HolderReport>,
    syncing: bool,
) -> Holder {
    let current = report.filter(|report| report.revision == profile.revision);
    let status = match (current.map(|report| &report.outcome), syncing) {
        (Some(MirrorOutcome::Applied { .. }), _) => HolderStatus::Applied,
        (Some(MirrorOutcome::Failed { .. }), _) => HolderStatus::Failed,
        (Some(MirrorOutcome::Unreviewed { .. }), _) => HolderStatus::Unreviewed,
        (None, true) => HolderStatus::Updating,
        (None, false) => HolderStatus::Offline,
    };
    let (reason, retrying, computers) = match report.map(|report| &report.outcome) {
        Some(MirrorOutcome::Failed { reason, retrying }) => {
            (Some(reason.clone()), *retrying && syncing, Vec::new())
        }
        Some(MirrorOutcome::Applied { computers } | MirrorOutcome::Unreviewed { computers }) => {
            (None, false, computers.clone())
        }
        None => (None, false, Vec::new()),
    };
    let reviewed = profile.reviewed.get(node);
    let unreviewed = match status {
        HolderStatus::Unreviewed => computers
            .iter()
            .map(|computer| computer.id)
            .filter(|id| !reviewed.is_some_and(|ids| ids.contains(id)))
            .collect(),
        _ => Vec::new(),
    };
    Holder {
        node: node.to_owned(),
        assigned,
        status,
        reported_revision: report.map(|report| report.revision),
        reason,
        retrying,
        computers,
        unreviewed,
        at_ms: report.map(|report| report.at_ms),
    }
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;

    use axum::response::IntoResponse;
    use caudra_computer::firewall::Policy;
    use caudra_computer::registry::{ComputerOutcome, MirrorOutcome, MirrorReport};
    use caudra_storage::id::{ComputerId, HubFirewallProfileId};
    use caudra_storage::private_file::PrivateFileError;
    use http::StatusCode;
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        FirewallFailure, FirewallStoreError, HolderReport, HolderReports, HolderStatus,
        HubFirewallStore, MAX_NAME_CHARS, MAX_REASON_CHARS, MAX_REPORTED_COMPUTERS,
        MAX_STATUS_CHARS, NodeProfile, ProfileChange, Rules, holder,
    };

    const NODE: &str = "node_one";
    const TENURE: &str = "tenure";
    /// Two bytes in UTF-8, so clipping by bytes would cut it.
    const LONG: &str = "é";
    const NAME: &str = "Build";
    const OTHER_NAME: &str = "Deploy";
    const PRESETS: &str = "github@1";
    const UNKNOWN_PRESETS: &str = "github@9";
    const REASON: &str = "the disk is full";

    fn store() -> (TempDir, HubFirewallStore) {
        let temp = TempDir::new().unwrap();
        let store = HubFirewallStore::open(temp.path()).unwrap();
        (temp, store)
    }

    fn offline() -> Rules {
        Rules {
            policy: Policy::offline(),
            presets: None,
        }
    }

    #[test]
    fn an_edit_moves_the_revision_on_only_when_the_name_or_rules_change() {
        let (_temp, store) = store();
        let (revision, created) = store.create(None, NAME, offline(), false, None).unwrap();
        assert_eq!(created.digest, Policy::offline().digest().unwrap());

        let (revision, unchanged) = store
            .update(
                revision,
                &created.id.to_string(),
                &ProfileChange {
                    all_nodes: Some(true),
                    ..ProfileChange::default()
                },
            )
            .unwrap();
        assert_eq!(unchanged.revision, created.revision);
        assert!(unchanged.all_nodes);

        let (_, from_presets) = store
            .update(
                revision,
                &created.id.to_string(),
                &ProfileChange {
                    presets: Some(PRESETS.to_owned()),
                    ..ProfileChange::default()
                },
            )
            .unwrap();
        assert_eq!(from_presets.revision, created.revision + 1);
        assert_eq!(from_presets.presets.as_deref(), Some(PRESETS));
        assert_ne!(from_presets.digest, created.digest);
    }

    #[test_case(json!({}) => true ; "without_a_source")]
    #[test_case(json!({ "source": { "kind": "local" } }) => true ; "local")]
    #[test_case(json!({ "source": { "kind": "hub", "hub": "node_hub", "tenure": "t", "profile": "fwp_x" } }) => false ; "from_a_hub")]
    #[test_case(json!({ "source": { "kind": "shared" } }) => false ; "of_a_kind_a_later_build_adds")]
    fn a_node_profile_is_its_own_only_when_its_source_says_local(source: Value) -> bool {
        let mut listed =
            json!({ "id": 1, "name": NAME, "revision": 1, "policy": Policy::offline() });
        listed
            .as_object_mut()
            .unwrap()
            .extend(source.as_object().unwrap().clone());

        serde_json::from_value::<NodeProfile>(listed)
            .unwrap()
            .is_local()
    }

    #[test_case(None ; "any_revision")]
    #[test_case(Some(0) ; "the_revision_read")]
    fn a_second_profile_of_a_name_is_refused(expected: Option<u64>) {
        let (_temp, store) = store();
        store
            .create(expected, NAME, offline(), false, None)
            .unwrap();

        let again = store.create(None, NAME, offline(), false, None);

        assert!(matches!(again, Err(FirewallFailure::NameTaken(_))));
        assert!(
            store
                .create(None, OTHER_NAME, offline(), false, None)
                .is_ok()
        );
    }

    #[test]
    fn an_edit_at_another_revision_is_stale() {
        let (_temp, store) = store();
        let (revision, created) = store.create(None, NAME, offline(), false, None).unwrap();

        let stale = store.remove(revision + 1, &created.id.to_string());

        assert!(matches!(stale, Err(FirewallFailure::Stale)));
    }

    fn reported(computers: Vec<ComputerOutcome>) -> MirrorReport {
        MirrorReport {
            id: HubFirewallProfileId::generate(),
            revision: 1,
            outcome: MirrorOutcome::Applied { computers },
        }
    }

    #[test]
    fn a_report_keeps_each_computer_once_clipped_and_replaces_the_last() {
        let reports = HolderReports::default();
        let computer = |id| ComputerOutcome {
            id,
            name: LONG.repeat(MAX_NAME_CHARS),
            status: LONG.repeat(MAX_STATUS_CHARS + 1),
            error: Some(LONG.repeat(MAX_REASON_CHARS + 1)),
        };
        let repeated = ComputerId::generate();
        let mut computers = vec![computer(repeated); 2];
        computers.extend((0..MAX_REPORTED_COMPUTERS).map(|_| computer(ComputerId::generate())));
        let first = reported(computers);
        reports.note(NODE, TENURE, vec![first.clone()]);
        let second = reported(Vec::new());

        let kept = reports.of(NODE, first.id).unwrap();
        reports.note(NODE, TENURE, vec![second.clone()]);

        let MirrorOutcome::Applied { computers } = kept.outcome else {
            panic!("{kept:?}");
        };
        assert_eq!(computers.len(), MAX_REPORTED_COMPUTERS);
        assert_eq!(
            computers.iter().filter(|kept| kept.id == repeated).count(),
            1
        );
        assert_eq!(computers[0].name.chars().count(), MAX_NAME_CHARS);
        assert_eq!(computers[0].status.chars().count(), MAX_STATUS_CHARS);
        assert_eq!(
            computers[0].error.as_ref().unwrap().chars().count(),
            MAX_REASON_CHARS
        );
        assert_eq!(reports.of(NODE, first.id), None);
        assert!(reports.of(NODE, second.id).is_some());
    }

    #[test_case(true, true => true ; "linked")]
    #[test_case(true, false => false ; "unlinked")]
    #[test_case(false, true => false ; "for_a_cause_that_does_not_pass")]
    fn a_failed_holder_retries_only_while_linked_and_the_cause_can_pass(
        retrying: bool,
        syncing: bool,
    ) -> bool {
        let (_temp, store) = store();
        let (_, profile) = store.create(None, NAME, offline(), false, None).unwrap();
        let report = HolderReport {
            tenure: TENURE.to_owned(),
            revision: profile.revision,
            outcome: MirrorOutcome::Failed {
                reason: REASON.to_owned(),
                retrying,
            },
            at_ms: 0,
        };

        let held = holder(NODE, true, &profile, Some(&report), syncing);

        assert_eq!(held.status, HolderStatus::Failed);
        assert_eq!(held.reason.as_deref(), Some(REASON));
        held.retrying
    }

    #[test_case(PrivateFileError::Busy => StatusCode::SERVICE_UNAVAILABLE ; "another_writer_keeps_it")]
    #[test_case(PrivateFileError::LockUnavailable(ErrorKind::Unsupported) => StatusCode::SERVICE_UNAVAILABLE ; "the_filesystem_refuses_the_lock")]
    #[test_case(PrivateFileError::UnsafePath => StatusCode::INTERNAL_SERVER_ERROR ; "the_file_does_not_read")]
    fn a_save_held_up_by_another_writer_answers_unavailable(error: PrivateFileError) -> StatusCode {
        let failure = FirewallFailure::Store(FirewallStoreError::File(error));

        failure.into_response().status()
    }

    #[test]
    fn presets_this_build_does_not_know_are_refused() {
        let refused = Rules::of(None, Some(UNKNOWN_PRESETS.to_owned()));

        assert!(matches!(refused, Err(FirewallFailure::Invalid(_))));
    }
}
