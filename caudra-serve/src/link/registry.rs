//! `serve/nodes.json`: the nodes this hub paired, each by the keys it proved
//! at pairing, which it must prove again on every reconnect. A revoked node
//! keeps its record, so it never links again. A removed node leaves only its
//! id and when, so it is told so until a new invitation pairs it again.

#[cfg_attr(not(caudra_computers), expect(dead_code))]
pub(super) mod computers;

use std::collections::BTreeSet;
use std::path::Path;
#[cfg(test)]
use std::sync::OnceLock;
use std::sync::{Mutex, MutexGuard, PoisonError, Weak};

use caudra_link::identity::Locator;
use caudra_link::{CloseCode, LinkError, Management, PublicIdentity, PublicKey};
use caudra_storage::id::{Node, canonical_id};
use caudra_storage::private_file::{PrivateFile, PrivateFileError, PrivateFileSnapshot};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use self::computers::{ComputerPermit, ComputerTrust};
use crate::access::Scope;

/// v2 types each node's scopes and grants `mail` and `mail:wake`, which a
/// node paired under v1 gets on upgrade, as it messaged and woke then. v3
/// adds `memory`, which every node paired before gets, as a node paired now
/// does. v4 keeps the nodes removed, which an older build would not know.
/// v5 names nodes by `node_` ids, which an older build would not match. v6
/// may grant `mail:control`, which an older build would not read and no
/// upgrade grants.
pub(crate) const NODES_VERSION: u32 = 9;
const FIRST_COMPUTERS_VERSION: u32 = 7;
const UNSCOPED_NODES_VERSION: u32 = 1;
const PRE_MEMORY_NODES_VERSION: u32 = 2;
const PRE_REMOVAL_NODES_VERSION: u32 = 3;
const PRE_NODE_ID_NODES_VERSION: u32 = 4;
const NODES_FILE: &str = "nodes.json";
pub(super) const NODES_FILE_NAME: &str = "serve/nodes.json";
const REGISTRY_LIMIT: usize = 1024 * 1024;
const VERSION_FIELD: &str = "version";
const NODES_FIELD: &str = "nodes";
const REMOVED_FIELD: &str = "removed";
const ID_FIELD: &str = "id";
const SCOPES_FIELD: &str = "scopes";
/// The scope that once let a node's TUI open sessions through the hub, which
/// a v1 record may still hold.
const RETIRED_TUI_SCOPE: &str = "tui";
/// What a v1 record never held, which its node did all the same.
const UNSCOPED_GRANTS: [Scope; 2] = [Scope::Mail, Scope::MailWake];
pub(super) const DEFAULT_LABEL: &str = "Linked node";

/// One paired node. Its credential is the digest of the keys it proves at
/// every handshake, never a bearer token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct NodeRecord {
    pub id: String,
    /// What the hub renamed the node, or the name its first hello gave,
    /// once either did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(flatten)]
    pub identity: PublicIdentity,
    pub credential_sha256: PublicKey,
    pub scopes: BTreeSet<Scope>,
    pub created_at: u64,
    pub last_seen: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<u64>,
    /// Whether the node let this hub manage it, as it last told.
    #[serde(default, skip_serializing_if = "Management::is_operational")]
    pub management: Management,
    /// The tenure of this hub's management of the node, as it last told,
    /// while it lets this hub manage it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenure: Option<Locator>,
    /// The invitation the node last paired with, `None` for a node paired
    /// before the hub noted it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invitation_id: Option<String>,
}

/// What the invitation a node pairs with grants it: by default every
/// scope but `mail:control`, under the name the node gives itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Grant {
    pub invitation_id: Option<String>,
    pub scopes: BTreeSet<Scope>,
    /// What the hub lists the node as, over the name the node gives itself.
    pub label: Option<String>,
}

impl Default for Grant {
    fn default() -> Self {
        Self {
            invitation_id: None,
            scopes: Scope::paired(),
            label: None,
        }
    }
}

impl NodeRecord {
    pub(crate) fn label(&self) -> &str {
        self.label.as_deref().unwrap_or(DEFAULT_LABEL)
    }

    /// The tenure in which the node lets this hub manage it, as it last
    /// told, `None` while it does not or once it was revoked.
    pub(crate) fn managed_in(&self) -> Option<&Locator> {
        self.tenure
            .as_ref()
            .filter(|_| self.revoked_at.is_none() && self.management == Management::Managing)
    }

    fn trusts(&self, identity: &PublicIdentity, now_ms: u64) -> Result<(), LinkError> {
        if self.revoked_at.is_some() || self.expires_at.is_some_and(|expiry| expiry <= now_ms) {
            return Err(LinkError::Closed(CloseCode::Revoked));
        }
        if self.identity != *identity || self.credential_sha256 != identity.credential_sha256() {
            return Err(LinkError::Authentication);
        }
        Ok(())
    }
}

/// What the hub keeps of a node it removed: enough to tell the node so,
/// whether it has yet to take back what it lent the node, and a revocation
/// that came as it was removed, which bans the node's key for good.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RemovedNode {
    id: String,
    removed_at: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    taking_back: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    revoked_at: Option<u64>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Registry {
    version: u32,
    nodes: Vec<NodeRecord>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    computers: Vec<ComputerTrust>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    removed: Vec<RemovedNode>,
}

/// What [`NodeRegistry::remove`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Removal {
    /// The node is removed, and the hub has yet to take back what it lent
    /// it, then call [`NodeRegistry::taken_back`].
    Removed,
    /// No node has that id.
    Unknown,
    /// The node was revoked, which removing never undoes.
    Revoked,
}

/// The paired nodes, and the revocations not yet saved, which deny every
/// link in memory until one is saved. Every call reads or writes the file,
/// so async code calls it off the runtime's workers.
pub(crate) struct NodeRegistry {
    file: PrivateFile,
    unsaved_revocations: Mutex<BTreeSet<String>>,
    /// Held by each write, so two writes of this process never meet at the
    /// file's lock, which refuses the second as busy.
    writing: Mutex<Vec<Weak<ComputerPermit>>>,
    /// Runs before every read of the file, as a slow disk would stall it.
    #[cfg(test)]
    pub(super) stall: OnceLock<Box<dyn Fn() + Send + Sync>>,
    /// Runs once a revocation found its node, before it saves the ban.
    #[cfg(test)]
    revoking: OnceLock<Box<dyn Fn() + Send + Sync>>,
}

impl NodeRegistry {
    pub(crate) fn open(serve_directory: &Path) -> Result<Self, LinkError> {
        Ok(Self {
            file: PrivateFile::new(serve_directory.join(NODES_FILE), REGISTRY_LIMIT)?,
            unsaved_revocations: Mutex::default(),
            writing: Mutex::default(),
            #[cfg(test)]
            stall: OnceLock::new(),
            #[cfg(test)]
            revoking: OnceLock::new(),
        })
    }

    pub(crate) fn list(&self) -> Result<Vec<NodeRecord>, LinkError> {
        Ok(self.read()?.nodes)
    }

    /// Trusts the node `identity` proved at pairing with `grant`, once
    /// saved, and answers its record. A node paired before keeps its record
    /// and notes the invitation; a revoked one stays revoked; a removed one
    /// starts a new record, once the hub took back what it lent it, and
    /// fails `Busy` until then.
    pub(crate) fn trust(
        &self,
        identity: &PublicIdentity,
        now_ms: u64,
        grant: &Grant,
    ) -> Result<NodeRecord, LinkError> {
        identity.verify()?;
        self.save_revocations(now_ms)?;
        let id = identity.node_id().to_string();
        self.update(|registry| {
            if registry
                .computers
                .iter()
                .any(|entry| entry.owns(identity.node_id()))
            {
                return Err(LinkError::Closed(CloseCode::PolicyDenied));
            }
            if let Some(removed) = registry.removed.iter().find(|removed| removed.id == id) {
                if removed.revoked_at.is_some() {
                    return Err(LinkError::Closed(CloseCode::Revoked));
                }
                if removed.taking_back {
                    return Err(PrivateFileError::Busy.into());
                }
            }
            registry.removed.retain(|removed| removed.id != id);
            let nodes = &mut registry.nodes;
            if let Some(known) = nodes.iter_mut().find(|node| node.id == id) {
                known.trusts(identity, now_ms)?;
                known.last_seen = now_ms;
                if grant.invitation_id.is_some() {
                    known.invitation_id.clone_from(&grant.invitation_id);
                }
                return Ok(known.clone());
            }
            let record = NodeRecord {
                id: id.clone(),
                label: grant.label.clone(),
                identity: identity.clone(),
                credential_sha256: identity.credential_sha256(),
                scopes: grant.scopes.clone(),
                created_at: now_ms,
                last_seen: now_ms,
                expires_at: None,
                revoked_at: None,
                management: Management::Operational,
                tenure: None,
                invitation_id: grant.invitation_id.clone(),
            };
            nodes.push(record.clone());
            Ok(record)
        })
    }

    /// The record of the node `identity` names while it may link: the very
    /// keys it paired with, neither revoked nor expired, and no revocation
    /// left unsaved. A node removed is told so, or that it was revoked once
    /// it was since.
    pub(crate) fn authorize(
        &self,
        identity: &PublicIdentity,
        now_ms: u64,
    ) -> Result<NodeRecord, LinkError> {
        self.save_revocations(now_ms)?;
        let id = identity.node_id().to_string();
        let registry = self.read()?;
        if let Some(removed) = registry.removed.iter().find(|removed| removed.id == id) {
            return Err(LinkError::Closed(match removed.revoked_at {
                Some(_) => CloseCode::Revoked,
                None => CloseCode::Removed,
            }));
        }
        let record = registry
            .nodes
            .into_iter()
            .find(|node| node.id == id)
            .ok_or(LinkError::Authentication)?;
        record.trusts(identity, now_ms)?;
        Ok(record)
    }

    /// Notes when node `id` last linked.
    pub(crate) fn seen(&self, id: &str, now_ms: u64) -> Result<(), LinkError> {
        self.update(|Registry { nodes, .. }| {
            if let Some(node) = nodes.iter_mut().find(|node| node.id == id) {
                node.last_seen = now_ms;
            }
            Ok(())
        })
    }

    /// Names node `id` `label` and grants it `scopes`, each when given, in
    /// one write, and answers its record, or `None` when no node has that
    /// id.
    pub(crate) fn change(
        &self,
        id: &str,
        label: Option<&str>,
        scopes: Option<&BTreeSet<Scope>>,
    ) -> Result<Option<NodeRecord>, LinkError> {
        self.update(|Registry { nodes, .. }| {
            Ok(nodes.iter_mut().find(|node| node.id == id).map(|node| {
                if let Some(label) = label {
                    node.label = Some(label.to_owned());
                }
                if let Some(scopes) = scopes {
                    node.scopes.clone_from(scopes);
                }
                node.clone()
            }))
        })
    }

    /// Notes what node `id` told of itself: whether it lets this hub manage
    /// it, and in which tenure, unless it was revoked, and `label`, its
    /// name, unless it has a name already, so the name a node gives itself
    /// sticks from its first link, and a rename here wins over it.
    pub(crate) fn told(
        &self,
        id: &str,
        label: Option<&str>,
        management: Management,
        tenure: Option<&Locator>,
    ) -> Result<(), LinkError> {
        self.update(|Registry { nodes, .. }| {
            if let Some(node) = nodes.iter_mut().find(|node| node.id == id) {
                if let Some(label) = label {
                    node.label.get_or_insert_with(|| label.to_owned());
                }
                if node.revoked_at.is_none() {
                    node.management = management;
                    node.tenure = tenure
                        .filter(|_| management == Management::Managing)
                        .cloned();
                }
            }
            Ok(())
        })
    }

    /// Revokes node `id`: denied at once, and for good once saved. Until a
    /// revocation is saved, no node links. False when no node has that id.
    /// A removal saved between the two keeps the revocation, so the node's
    /// key never pairs again.
    pub(crate) fn revoke(&self, id: &str, now_ms: u64) -> Result<bool, LinkError> {
        if !self.list()?.iter().any(|node| node.id == id) {
            return Ok(false);
        }
        #[cfg(test)]
        if let Some(checked) = self.revoking.get() {
            checked();
        }
        self.unsaved().insert(id.to_owned());
        self.save_revocations(now_ms)?;
        Ok(true)
    }

    /// Removes node `id`: forgets its record, keeping only that it was
    /// removed, so it is told so until a new invitation pairs it again. A
    /// revoked node stays revoked. A node removed whose lends the hub has
    /// yet to take back is answered `Removed` again, so the hub tries again.
    pub(crate) fn remove(&self, id: &str, now_ms: u64) -> Result<Removal, LinkError> {
        self.save_revocations(now_ms)?;
        if self.unsaved().contains(id) {
            return Ok(Removal::Revoked);
        }
        self.update(|registry| {
            if let Some(removed) = registry.removed.iter().find(|removed| removed.id == id) {
                return Ok(match removed {
                    RemovedNode {
                        revoked_at: Some(_),
                        ..
                    } => Removal::Revoked,
                    RemovedNode {
                        taking_back: true, ..
                    } => Removal::Removed,
                    _ => Removal::Unknown,
                });
            }
            let Some(index) = registry.nodes.iter().position(|node| node.id == id) else {
                return Ok(Removal::Unknown);
            };
            if registry.nodes[index].revoked_at.is_some() {
                return Ok(Removal::Revoked);
            }
            registry.revoke_computers(id, now_ms);
            registry.nodes.remove(index);
            registry.removed.push(RemovedNode {
                id: id.to_owned(),
                removed_at: now_ms,
                taking_back: true,
                revoked_at: None,
            });
            Ok(Removal::Removed)
        })
    }

    /// Notes that the hub took back all it lent node `id`, which it removed,
    /// so a new invitation may pair it again.
    pub(crate) fn taken_back(&self, id: &str) -> Result<(), LinkError> {
        self.update(|Registry { removed, .. }| {
            for node in removed.iter_mut().filter(|node| node.id == id) {
                node.taking_back = false;
            }
            Ok(())
        })
    }

    /// The nodes removed whose lends the hub has yet to take back.
    pub(crate) fn taking_back(&self) -> Result<Vec<String>, LinkError> {
        Ok(self
            .read()?
            .removed
            .into_iter()
            .filter(|node| node.taking_back)
            .map(|node| node.id)
            .collect())
    }

    /// Whether node `id` was revoked, saved or not.
    pub(crate) fn revoked(&self, id: &str) -> bool {
        self.unsaved().contains(id)
            || self.read().map_or(true, |registry| {
                registry
                    .nodes
                    .iter()
                    .any(|node| node.id == id && node.revoked_at.is_some())
                    || registry
                        .removed
                        .iter()
                        .any(|node| node.id == id && node.revoked_at.is_some())
            })
    }

    fn save_revocations(&self, now_ms: u64) -> Result<(), LinkError> {
        let mut unsaved = self.unsaved();
        if unsaved.is_empty() {
            return Ok(());
        }
        self.update(|registry| {
            for id in unsaved.iter() {
                registry.revoke_computers(id, now_ms);
            }
            let Registry { nodes, removed, .. } = registry;
            for node in nodes.iter_mut().filter(|node| unsaved.contains(&node.id)) {
                node.revoked_at.get_or_insert(now_ms);
                node.management = Management::Operational;
                node.tenure = None;
            }
            for node in removed.iter_mut().filter(|node| unsaved.contains(&node.id)) {
                node.revoked_at.get_or_insert(now_ms);
            }
            Ok(())
        })?;
        unsaved.clear();
        Ok(())
    }

    fn read(&self) -> Result<Registry, LinkError> {
        decode(self.load()?.data.as_deref())
    }

    fn update<T>(
        &self,
        mut change: impl FnMut(&mut Registry) -> Result<T, LinkError>,
    ) -> Result<T, LinkError> {
        let mut routes = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            let snapshot = self.load()?;
            let mut registry = decode(snapshot.data.as_deref())?;
            let changed = change(&mut registry)?;
            routes.retain(|route| route.upgrade().is_some_and(|route| route.retain(&registry)));
            match self
                .file
                .compare_exchange(&snapshot.revision, Some(&serde_json::to_vec(&registry)?))
            {
                Ok(_) => return Ok(changed),
                Err(PrivateFileError::Conflict) => {}
                Err(error) => return Err(error.into()),
            }
        }
    }

    fn load(&self) -> Result<PrivateFileSnapshot, PrivateFileError> {
        #[cfg(test)]
        if let Some(stall) = self.stall.get() {
            stall();
        }
        self.file.load()
    }

    fn unsaved(&self) -> MutexGuard<'_, BTreeSet<String>> {
        self.unsaved_revocations
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

fn decode(data: Option<&[u8]>) -> Result<Registry, LinkError> {
    let Some(data) = data else {
        return Ok(Registry {
            version: NODES_VERSION,
            nodes: Vec::new(),
            computers: Vec::new(),
            removed: Vec::new(),
        });
    };
    let mut stored: Value = serde_json::from_slice(data).map_err(corrupt)?;
    let version = stored[VERSION_FIELD]
        .as_u64()
        .and_then(|version| u32::try_from(version).ok())
        .ok_or_else(|| corrupt(()))?;
    if version == UNSCOPED_NODES_VERSION {
        upgrade_unscoped(&mut stored).ok_or_else(|| corrupt(()))?;
    }
    if (UNSCOPED_NODES_VERSION..=PRE_MEMORY_NODES_VERSION).contains(&version) {
        grant_memory(&mut stored).ok_or_else(|| corrupt(()))?;
    } else if !(PRE_REMOVAL_NODES_VERSION..=NODES_VERSION).contains(&version) {
        return Err(LinkError::StoreVersion {
            file: NODES_FILE_NAME,
            version,
        });
    }
    if version <= PRE_NODE_ID_NODES_VERSION {
        name_by_node_ids(&mut stored).ok_or_else(|| corrupt(()))?;
    }
    stored[VERSION_FIELD] = Value::from(NODES_VERSION);
    let registry: Registry = serde_json::from_value(stored).map_err(corrupt)?;
    if version < FIRST_COMPUTERS_VERSION && !registry.computers.is_empty() {
        return Err(corrupt(()));
    }
    registry.validate_computers(version)?;
    for node in &registry.nodes {
        node.identity.verify().map_err(corrupt)?;
    }
    Ok(registry)
}

fn corrupt<E>(_: E) -> LinkError {
    LinkError::CorruptStore(NODES_FILE_NAME)
}

/// Brings a v1 registry to v2: each node drops the retired `tui` scope and
/// gains the mail grants it acted under without a scope.
fn upgrade_unscoped(stored: &mut Value) -> Option<()> {
    for node in stored.get_mut(NODES_FIELD)?.as_array_mut()? {
        let scopes = node.get_mut(SCOPES_FIELD)?.as_array_mut()?;
        scopes.retain(|scope| scope != RETIRED_TUI_SCOPE);
    }
    grant(stored, &UNSCOPED_GRANTS)
}

/// Grants every node `scopes` too.
fn grant(stored: &mut Value, scopes: &[Scope]) -> Option<()> {
    for node in stored.get_mut(NODES_FIELD)?.as_array_mut()? {
        let held = node.get_mut(SCOPES_FIELD)?.as_array_mut()?;
        held.extend(scopes.iter().map(|scope| Value::from(scope.name())));
    }
    Some(())
}

/// Brings a v4 registry to v5: each node, removed ones too, goes by the
/// `node_` id its legacy id names.
fn name_by_node_ids(stored: &mut Value) -> Option<()> {
    for field in [NODES_FIELD, REMOVED_FIELD] {
        let Some(nodes) = stored.get_mut(field) else {
            continue;
        };
        for node in nodes.as_array_mut()? {
            let id = node.get_mut(ID_FIELD)?;
            *id = Value::from(canonical_id::<Node>(id.as_str()?));
        }
    }
    Some(())
}

/// Brings a v2 registry to v3: a node that still holds every scope a v2
/// pairing granted gains `memory`, as a node paired now does. A node whose
/// scopes the owner narrowed keeps them as they are.
fn grant_memory(stored: &mut Value) -> Option<()> {
    for node in stored.get_mut(NODES_FIELD)?.as_array_mut()? {
        let held = node.get_mut(SCOPES_FIELD)?.as_array_mut()?;
        let whole = Scope::paired()
            .iter()
            .filter(|scope| **scope != Scope::Memory)
            .all(|scope| held.iter().any(|name| name == scope.name()));
        if whole {
            held.push(Value::from(Scope::Memory.name()));
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::fs::Permissions;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Barrier};
    use std::thread;

    use caudra_link::NodeIdentity;
    #[cfg(caudra_computers)]
    use caudra_storage::computer_history::Retention;
    use caudra_storage::id::ComputerId;
    #[cfg(caudra_computers)]
    use caudra_storage::usage_ledger::inference::{Amounts, Quota};
    use tempfile::{Builder, TempDir};
    use test_case::test_case;

    use super::computers::ComputerBinding;
    #[cfg(caudra_computers)]
    use super::computers::funding::{Access, Initiation, Selection};
    use super::*;

    const PAIRED_AT: u64 = 1_000;
    const LATER: u64 = 2_000;
    const LABEL: &str = "Build box";
    const SELF_NAMED: &str = "gpu-01";
    const OTHER_NAME: &str = "gpu-02";
    const FIRST_INVITATION: &str = "first-invitation";
    const SECOND_INVITATION: &str = "second-invitation";
    #[cfg(unix)]
    const PRIVATE_MODE: u32 = 0o700;
    const V1_SCOPES: &[&str] = &["sessions", "workbench", "terminal", "browser", "tui"];
    const V2_SCOPES: &[&str] = &[
        "sessions",
        "workbench",
        "terminal",
        "browser",
        "mail",
        "mail:wake",
    ];

    const V5_SCOPES: &[&str] = &[
        "sessions",
        "workbench",
        "terminal",
        "browser",
        "mail",
        "mail:wake",
        "memory",
    ];
    const PAIRED: &[Scope] = &[
        Scope::Sessions,
        Scope::Workbench,
        Scope::Terminal,
        Scope::Browser,
        Scope::Mail,
        Scope::MailWake,
        Scope::Memory,
    ];
    /// The nodes.json version before `mail:control`, which loads unchanged.
    const PRE_CONTROL_NODES_VERSION: u32 = 5;
    const BEFORE_COMPUTERS: u32 = 6;
    #[cfg(caudra_computers)]
    const BEFORE_FUNDING: u32 = 8;

    const NARROWED_NAMES: &[&str] = &["sessions", "mail"];
    const NARROWED: &[Scope] = &[Scope::Sessions, Scope::Mail];

    fn private_directory() -> TempDir {
        let builder = &mut Builder::new();
        #[cfg(unix)]
        builder.permissions(Permissions::from_mode(PRIVATE_MODE));
        builder.tempdir().unwrap()
    }

    fn registry() -> (TempDir, NodeRegistry) {
        let directory = private_directory();
        let registry = NodeRegistry::open(&directory.path().canonicalize().unwrap()).unwrap();
        (directory, registry)
    }

    fn identity() -> PublicIdentity {
        NodeIdentity::generate().unwrap().public().clone()
    }

    fn binding(host: &PublicIdentity) -> ComputerBinding {
        ComputerBinding {
            hub: identity().node_id(),
            host: host.node_id(),
            computer: ComputerId::generate(),
            revision: 1,
            boot: 1,
            expires_at: None,
        }
    }

    #[cfg(caudra_computers)]
    #[test]
    fn remote_stage_preserves_the_guest_and_fences_old_confirmations() {
        const FIRST: [u8; 32] = [3; 32];
        const NEXT: [u8; 32] = [5; 32];
        let (directory, registry) = registry();
        let host = identity();
        let guest = identity();
        registry.trust(&host, PAIRED_AT, &Grant::default()).unwrap();
        let mut vm = binding(&host);
        let revision = vm.revision;
        registry.reserve(&vm, Some(FIRST), PAIRED_AT).unwrap();
        assert!(
            registry
                .check_remote_stage(&vm, revision, NEXT, false, LATER)
                .is_err()
        );
        registry.confirm_remote(&vm, FIRST, LATER).unwrap();
        let snapshot = registry.load().unwrap();
        let mut stored: Value = serde_json::from_slice(snapshot.data.as_deref().unwrap()).unwrap();
        stored[VERSION_FIELD] = Value::from(BEFORE_COMPUTERS);
        assert!(decode(Some(&serde_json::to_vec(&stored).unwrap())).is_err());
        stored[VERSION_FIELD] = Value::from(FIRST_COMPUTERS_VERSION);
        registry
            .file
            .compare_exchange(
                &snapshot.revision,
                Some(&serde_json::to_vec(&stored).unwrap()),
            )
            .unwrap();
        registry.activate_computer(&vm, LATER).unwrap();
        registry.pair_computer(&vm, &guest, LATER).unwrap();
        registry
            .confirm_remote_stage(&vm, revision, NEXT, false, LATER)
            .unwrap();
        let reopened = NodeRegistry::open(&directory.path().canonicalize().unwrap()).unwrap();
        reopened
            .confirm_remote_stage(&vm, revision, NEXT, false, LATER)
            .unwrap();
        assert!(
            reopened
                .confirm_remote_stage(&vm, revision + 1, FIRST, true, LATER)
                .is_err()
        );
        assert!(reopened.activate_computer(&vm, LATER).is_err());
        assert!(
            reopened
                .confirm_remote_stage(&vm, revision, FIRST, false, LATER)
                .is_err()
        );
        assert_eq!(
            reopened.remote_computers(vm.hub, LATER).unwrap(),
            [(vm.clone(), NEXT)]
        );
        let stopped = vm.clone();
        vm.boot += 1;
        reopened
            .confirm_remote_stage(&vm, revision + 1, FIRST, true, LATER)
            .unwrap();
        let reopened = NodeRegistry::open(&directory.path().canonicalize().unwrap()).unwrap();
        assert!(!reopened.activate_computer(&vm, LATER).unwrap());
        assert!(
            reopened
                .confirm_remote_stage(&stopped, revision + 1, FIRST, false, LATER)
                .is_err()
        );
        reopened
            .confirm_remote_stage(&vm, revision + 1, FIRST, true, LATER)
            .unwrap();
        assert!(!reopened.activate_computer(&vm, LATER).unwrap());
        assert!(
            reopened
                .confirm_remote_stage(&vm, revision, NEXT, false, LATER)
                .is_err()
        );
        reopened.authorize_computer(&vm, &guest, LATER).unwrap();
    }

    #[cfg(caudra_computers)]
    #[test_case(false; "lost_confirmation")]
    #[test_case(true; "revoked_before_confirmation")]
    fn remote_reservation_cannot_launch_before_confirmation(cancel: bool) {
        const DIGEST: [u8; 32] = [8; 32];
        const DIFFERENT: [u8; 32] = [4; 32];
        let (directory, registry) = registry();
        let host = identity();
        registry.trust(&host, PAIRED_AT, &Grant::default()).unwrap();
        let vm = binding(&host);
        registry.reserve(&vm, Some(DIGEST), PAIRED_AT).unwrap();
        let reopened = NodeRegistry::open(&directory.path().canonicalize().unwrap()).unwrap();
        assert!(reopened.remote_computers(vm.hub, LATER).unwrap().is_empty());
        assert!(reopened.activate_computer(&vm, LATER).is_err());
        assert!(
            reopened
                .next_computer_boot(&vm, vm.boot + 1, LATER)
                .is_err()
        );
        assert!(reopened.reserve(&vm, Some(DIFFERENT), LATER).is_err());
        assert!(reopened.confirm_remote(&vm, DIFFERENT, LATER).is_err());
        reopened.reserve(&vm, Some(DIGEST), LATER).unwrap();
        let next = ComputerBinding {
            boot: vm.boot + 1,
            ..vm.clone()
        };
        reopened.reserve(&next, Some(DIGEST), LATER).unwrap();
        assert!(reopened.reserve(&vm, Some(DIGEST), LATER).is_err());
        assert!(reopened.confirm_remote(&vm, DIGEST, LATER).is_err());
        let vm = next;
        if cancel {
            let keys = BTreeSet::from([(vm.computer, vm.revision)]);
            reopened
                .revoke_computer_bindings(vm.hub, vm.host, &keys, LATER)
                .unwrap();
            assert!(reopened.confirm_remote(&vm, DIGEST, LATER).is_err());
            assert!(reopened.activate_computer(&vm, LATER).is_err());
            assert_eq!(
                reopened.revoked_computers(vm.hub, vm.host, &keys).unwrap(),
                keys
            );
            assert!(
                reopened
                    .revoked_computers(vm.host, vm.hub, &keys)
                    .unwrap()
                    .is_empty()
            );
        } else {
            reopened.confirm_remote(&vm, DIGEST, LATER).unwrap();
            assert!(reopened.activate_computer(&vm, LATER).unwrap());
            reopened.confirm_remote(&vm, DIGEST, LATER).unwrap();
            assert_eq!(
                reopened.remote_computers(vm.hub, LATER).unwrap(),
                [(vm, DIGEST)]
            );
        }
    }

    #[cfg(caudra_computers)]
    fn access() -> Access {
        let quota = |tokens, attempts| Quota {
            maximum: Amounts {
                tokens,
                cost_micros: tokens,
            },
            attempts,
            concurrent: 1,
        };
        Access {
            initiation: Initiation::Guest,
            retention: Retention::Hub,
            models: vec![Selection {
                model: "fixture/model".to_owned(),
                account: "work".to_owned(),
                output_cap: 10,
            }],
            daily: quota(1_000, 20),
            parent: quota(100, 5),
        }
    }

    #[cfg(caudra_computers)]
    fn paired_computer(registry: &NodeRegistry) -> (ComputerBinding, PublicIdentity) {
        let guest = identity();
        let mut vm = binding(&identity());
        vm.hub = vm.host;
        registry.enable_computer(&vm, PAIRED_AT).unwrap();
        registry.pair_computer(&vm, &guest, PAIRED_AT).unwrap();
        (vm, guest)
    }

    #[cfg(caudra_computers)]
    #[test]
    fn funding_follows_only_the_review_the_owner_saw() {
        let (directory, registry) = registry();
        let (vm, _) = paired_computer(&registry);
        let inspect = |registry: &NodeRegistry| {
            registry
                .inspect_funding(vm.hub, vm.host, vm.computer, vm.revision)
                .unwrap()
        };
        let first = inspect(&registry);
        assert_eq!((first.review.revision, &first.access), (0, &None));
        let permit = registry.computer_permit(vm.clone(), LATER).unwrap();
        let funding = permit.funding();
        let grant = |review, access| registry.set_funding(vm.hub, review, Some((&permit, access)));

        let mut wrong_guest = first.review.clone();
        wrong_guest.guest = identity().node_id();
        let mut wrong_boot = first.review.clone();
        wrong_boot.binding.boot += 1;
        for review in [&wrong_guest, &wrong_boot] {
            assert!(grant(review, access()).is_err());
            assert!(registry.set_funding(vm.hub, review, None).is_err());
        }
        assert!(
            registry
                .set_funding(identity().node_id(), &first.review, None)
                .is_err()
        );
        assert!(!funding.has_changed().unwrap());

        let granted = grant(&first.review, access()).unwrap();
        assert_eq!(granted.access, Some(access()));
        assert_eq!(*funding.borrow(), granted.review.revision);
        let repeated = grant(&first.review, access()).unwrap();
        assert_eq!(repeated.review.revision, granted.review.revision);
        let mut wider = access();
        wider.daily.attempts += 1;
        assert!(grant(&first.review, wider).is_err());

        let disabled = registry.set_funding(vm.hub, &granted.review, None).unwrap();
        assert_eq!(disabled.access, None);
        assert_eq!(*funding.borrow(), disabled.review.revision);
        let restored = grant(&disabled.review, access()).unwrap();
        assert!(registry.set_funding(vm.hub, &granted.review, None).is_err());
        assert!(grant(&first.review, access()).is_err());

        let reopened = NodeRegistry::open(&directory.path().canonicalize().unwrap()).unwrap();
        let saved = inspect(&reopened);
        assert_eq!(saved.review.revision, restored.review.revision);
        assert_eq!(saved.access, Some(access()));
    }

    #[cfg(caudra_computers)]
    #[test]
    fn a_stopped_computer_can_lose_its_funding_but_not_gain_it() {
        let (_directory, registry) = registry();
        let (vm, _) = paired_computer(&registry);
        let inspect = || registry.inspect_funding(vm.hub, vm.host, vm.computer, vm.revision);
        let permit = registry.computer_permit(vm.clone(), LATER).unwrap();
        let review = inspect().unwrap().review;
        let granted = registry
            .set_funding(vm.hub, &review, Some((&permit, access())))
            .unwrap();
        registry.stop_computer(&vm).unwrap();

        let disabled = registry.set_funding(vm.hub, &granted.review, None).unwrap();
        assert_eq!(disabled.access, None);
        assert!(
            registry
                .set_funding(vm.hub, &disabled.review, Some((&permit, access())))
                .is_err()
        );

        let revoked = BTreeSet::from([(vm.computer, vm.revision)]);
        registry
            .revoke_computer_bindings(vm.hub, vm.host, &revoked, LATER)
            .unwrap();
        assert!(inspect().is_err());
        let next = ComputerBinding {
            revision: vm.revision + 1,
            ..vm.clone()
        };
        registry.enable_computer(&next, LATER).unwrap();
        registry.pair_computer(&next, &identity(), LATER).unwrap();
        let view = registry
            .inspect_funding(next.hub, next.host, next.computer, next.revision)
            .unwrap();
        assert_eq!((view.review.revision, view.access), (0, None));
    }

    #[cfg(caudra_computers)]
    #[test_case(|a| a.models.clear() ; "no_model")]
    #[test_case(|a| a.models.push(a.models[0].clone()) ; "repeated_model")]
    #[test_case(|a| a.models[0].model = "model".to_owned() ; "model_without_a_provider")]
    #[test_case(|a| a.models[0].account.clear() ; "no_account")]
    #[test_case(|a| a.models[0].output_cap = 0 ; "no_output_limit")]
    #[test_case(|a| a.models[0].output_cap = 101 ; "output_past_the_turn")]
    #[test_case(|a| a.retention = Retention::Incognito ; "incognito")]
    #[test_case(|a| a.parent.maximum.cost_micros = 0 ; "no_cost_limit")]
    #[test_case(|a| a.parent.maximum.tokens = a.daily.maximum.tokens + 1 ; "turn_past_the_day")]
    #[test_case(|a| a.daily.concurrent = a.daily.attempts + 1 ; "more_at_once_than_in_all")]
    #[test_case(|a| a.daily.maximum.cost_micros = u64::MAX ; "unbounded_cost")]
    fn unusable_funding_is_neither_granted_nor_read(spoil: fn(&mut Access)) {
        let (_directory, registry) = registry();
        let (vm, _) = paired_computer(&registry);
        let permit = registry.computer_permit(vm.clone(), LATER).unwrap();
        let review = registry
            .inspect_funding(vm.hub, vm.host, vm.computer, vm.revision)
            .unwrap()
            .review;
        let mut spoiled = access();
        spoil(&mut spoiled);
        assert!(
            registry
                .set_funding(vm.hub, &review, Some((&permit, spoiled.clone())))
                .is_err()
        );

        registry
            .set_funding(vm.hub, &review, Some((&permit, access())))
            .unwrap();
        let mut stored: Value =
            serde_json::from_slice(registry.load().unwrap().data.as_deref().unwrap()).unwrap();
        stored["computers"][0]["funding"]["access"] = serde_json::to_value(spoiled).unwrap();
        assert!(decode(Some(&serde_json::to_vec(&stored).unwrap())).is_err());
    }

    #[cfg(caudra_computers)]
    #[test]
    fn an_older_registry_funds_no_computer() {
        let (_directory, registry) = registry();
        let (vm, guest) = paired_computer(&registry);
        let inspect = || registry.inspect_funding(vm.hub, vm.host, vm.computer, vm.revision);
        let stored = || -> Value {
            serde_json::from_slice(registry.load().unwrap().data.as_deref().unwrap()).unwrap()
        };
        let mut older = stored();
        older[VERSION_FIELD] = Value::from(BEFORE_FUNDING);
        registry
            .file
            .compare_exchange(
                &registry.load().unwrap().revision,
                Some(&serde_json::to_vec(&older).unwrap()),
            )
            .unwrap();

        registry.authorize_computer(&vm, &guest, LATER).unwrap();
        let review = inspect().unwrap().review;
        assert_eq!(review.revision, 0);
        let permit = registry.computer_permit(vm.clone(), LATER).unwrap();
        registry
            .set_funding(vm.hub, &review, Some((&permit, access())))
            .unwrap();

        let mut funded = stored();
        assert_eq!(funded[VERSION_FIELD], Value::from(NODES_VERSION));
        funded[VERSION_FIELD] = Value::from(BEFORE_FUNDING);
        assert!(decode(Some(&serde_json::to_vec(&funded).unwrap())).is_err());
    }

    #[test_case(true; "local")]
    #[test_case(false; "remote")]
    fn computer_keys_are_never_ordinary_node_credentials(local: bool) {
        let (directory, registry) = registry();
        let host = identity();
        let guest = identity();
        let ordinary = identity();
        let mut vm = binding(&host);
        if local {
            vm.hub = vm.host;
        } else {
            registry.trust(&host, PAIRED_AT, &Grant::default()).unwrap();
        }
        registry
            .trust(&ordinary, PAIRED_AT, &Grant::default())
            .unwrap();
        registry.enable_computer(&vm, PAIRED_AT).unwrap();
        for peer in [&ordinary, &host] {
            assert!(registry.pair_computer(&vm, peer, LATER).is_err());
        }
        registry.pair_computer(&vm, &guest, LATER).unwrap();
        let reopened = NodeRegistry::open(&directory.path().canonicalize().unwrap()).unwrap();
        reopened.authorize_computer(&vm, &guest, LATER).unwrap();
        assert!(reopened.authorize(&guest, LATER).is_err());
        assert!(reopened.trust(&guest, LATER, &Grant::default()).is_err());
        assert!(reopened.pair_computer(&vm, &identity(), LATER).is_err());
        assert!(reopened.authorize_computer(&vm, &ordinary, LATER).is_err());
        let mut other = vm.clone();
        other.computer = ComputerId::generate();
        assert!(reopened.authorize_computer(&other, &guest, LATER).is_err());
        reopened.stop_computer(&vm).unwrap();
        assert!(reopened.authorize_computer(&vm, &guest, LATER).is_err());
        let next = reopened
            .next_computer_boot(&vm, vm.boot + 1, LATER)
            .unwrap();
        reopened.authorize_computer(&next, &guest, LATER).unwrap();
        assert!(reopened.authorize_computer(&vm, &guest, LATER).is_err());
        assert!(reopened.stop_computer(&vm).is_err());
        let revoked = BTreeSet::from([(vm.computer, vm.revision)]);
        assert!(
            reopened
                .revoke_computer_bindings(vm.hub, ordinary.node_id(), &revoked, LATER)
                .unwrap()
                .is_empty()
        );
        reopened.authorize_computer(&next, &guest, LATER).unwrap();
        let mut batch = revoked.clone();
        if !local {
            batch.insert((vm.computer, vm.revision + 1));
        }
        assert_eq!(
            reopened
                .revoke_computer_bindings(vm.hub, vm.host, &batch, LATER)
                .unwrap(),
            revoked
        );
        assert!(reopened.authorize_computer(&next, &guest, LATER).is_err());
        assert!(reopened.enable_computer(&vm, LATER).is_err());
        vm.revision += 1;
        reopened.enable_computer(&vm, LATER).unwrap();
        assert!(reopened.pair_computer(&vm, &guest, LATER).is_err());
        let next_guest = identity();
        reopened.pair_computer(&vm, &next_guest, LATER).unwrap();
        reopened
            .revoke_computer_bindings(vm.hub, vm.host, &revoked, LATER)
            .unwrap();
        reopened
            .authorize_computer(&vm, &next_guest, LATER)
            .unwrap();
    }

    #[test]
    fn an_interrupted_local_enrollment_cannot_pair_after_removal() {
        let (_dir, registry) = registry();
        let mut vm = binding(&identity());
        vm.hub = vm.host;
        let revoked = BTreeSet::from([(vm.computer, vm.revision)]);
        assert_eq!(
            registry
                .revoke_computer_bindings(vm.hub, vm.host, &revoked, LATER)
                .unwrap(),
            revoked
        );
        assert!(registry.reserve_computer(&vm, LATER).is_err());
        vm.revision += 1;
        registry.reserve_computer(&vm, LATER).unwrap();
        assert!(registry.pair_computer(&vm, &identity(), LATER).is_err());
        registry.next_computer_boot(&vm, vm.boot, LATER).unwrap();
        registry.stop_computer(&vm).unwrap();
        assert!(registry.next_computer_boot(&vm, vm.boot, LATER).is_err());
    }

    #[test_case("expiry")]
    #[test_case("revocation")]
    #[test_case("removal")]
    #[test_case("scope")]
    fn host_or_deadline_fences_a_computer(event: &str) {
        let (_directory, registry) = registry();
        let host = identity();
        let guest = identity();
        let mut vm = binding(&host);
        if event == "expiry" {
            vm.expires_at = Some(LATER);
        }
        let id = registry
            .trust(&host, PAIRED_AT, &Grant::default())
            .unwrap()
            .id;
        registry.enable_computer(&vm, PAIRED_AT).unwrap();
        registry.pair_computer(&vm, &guest, PAIRED_AT).unwrap();
        let permit = registry.computer_permit(vm.clone(), PAIRED_AT).unwrap();
        permit.check(PAIRED_AT).unwrap();
        match event {
            "scope" => {
                registry.change(&id, None, Some(&BTreeSet::new())).unwrap();
            }
            "revocation" => {
                registry.revoke(&id, LATER).unwrap();
            }
            "removal" => {
                registry.remove(&id, LATER).unwrap();
                registry.taken_back(&id).unwrap();
                registry.trust(&host, LATER, &Grant::default()).unwrap();
            }
            _ => (),
        }
        assert!(permit.check(LATER).is_err());
        assert!(registry.authorize_computer(&vm, &guest, LATER).is_err());
        assert!(
            registry
                .next_computer_boot(&vm, vm.boot + 1, LATER)
                .is_err()
        );
    }

    #[test]
    fn replacing_an_invitation_fences_a_redemption_already_in_flight() {
        let (_directory, registry) = registry();
        let mut vm = binding(&identity());
        vm.host = vm.hub;
        registry.enable_computer(&vm, PAIRED_AT).unwrap();
        let first = registry.computer_permit(vm.clone(), PAIRED_AT).unwrap();
        let replacement = registry.computer_permit(vm.clone(), PAIRED_AT).unwrap();
        assert!(registry.commit_guest(&first, &identity(), LATER).is_err());
        registry
            .commit_guest(&replacement, &identity(), LATER)
            .unwrap();
        replacement.check(LATER).unwrap();
        registry.stop_computer(&vm).unwrap();
        assert!(replacement.check(LATER).is_err());
    }

    #[test]
    fn paired_node_is_trusted_by_its_keys_across_reopening() {
        let (directory, registry) = registry();
        let node = identity();

        let record = registry.trust(&node, PAIRED_AT, &Grant::default()).unwrap();
        let reopened = NodeRegistry::open(&directory.path().canonicalize().unwrap()).unwrap();

        assert_eq!(record.id, node.node_id().to_string());
        assert_eq!(record.credential_sha256, node.credential_sha256());
        assert_eq!(reopened.authorize(&node, LATER).unwrap(), record);
    }

    /// A new node takes what its invitation grants, which a reopened
    /// registry still holds; pairing again only notes the new invitation.
    #[test]
    fn an_invitations_grant_holds_across_reopening() {
        let (directory, registry) = registry();
        let node = identity();
        let grant = Grant {
            invitation_id: Some(FIRST_INVITATION.to_owned()),
            scopes: NARROWED.iter().copied().collect(),
            label: Some(LABEL.to_owned()),
        };
        let again = Grant {
            invitation_id: Some(SECOND_INVITATION.to_owned()),
            ..Grant::default()
        };

        registry.trust(&node, PAIRED_AT, &grant).unwrap();
        let reopened = NodeRegistry::open(&directory.path().canonicalize().unwrap()).unwrap();
        let first = reopened.authorize(&node, LATER).unwrap();
        let repaired = reopened.trust(&node, LATER, &again).unwrap();

        assert_eq!(first.invitation_id.as_deref(), Some(FIRST_INVITATION));
        assert_eq!(first.scopes, grant.scopes);
        assert_eq!(first.label(), LABEL);
        assert_eq!(repaired.invitation_id.as_deref(), Some(SECOND_INVITATION));
        assert_eq!(repaired.scopes, grant.scopes);
    }

    #[test]
    fn unpaired_node_is_refused() {
        let (_directory, registry) = registry();

        let refused = registry.authorize(&identity(), PAIRED_AT).unwrap_err();

        assert!(matches!(refused, LinkError::Authentication), "{refused:?}");
    }

    #[test_case(false ; "while_linked")]
    #[test_case(true ; "on_pairing_again")]
    fn revoked_node_never_links_again(pair_again: bool) {
        let (_directory, registry) = registry();
        let node = identity();
        let record = registry.trust(&node, PAIRED_AT, &Grant::default()).unwrap();

        assert!(registry.revoke(&record.id, LATER).unwrap());
        let refused = if pair_again {
            registry.trust(&node, LATER, &Grant::default()).unwrap_err()
        } else {
            registry.authorize(&node, LATER).unwrap_err()
        };

        assert_eq!(refused.close_code(), CloseCode::Revoked);
        assert!(registry.revoked(&record.id));
        assert_eq!(registry.list().unwrap()[0].revoked_at, Some(LATER));
    }

    #[test]
    fn a_removed_node_is_told_so_until_a_new_invitation_pairs_it_afresh() {
        let (_directory, registry) = registry();
        let node = identity();
        let record = registry.trust(&node, PAIRED_AT, &Grant::default()).unwrap();
        registry
            .change(
                &record.id,
                Some(LABEL),
                Some(&BTreeSet::from([Scope::Mail])),
            )
            .unwrap();
        registry
            .told(&record.id, None, Management::Managing, None)
            .unwrap();

        let removed = registry.remove(&record.id, LATER).unwrap();
        registry.taken_back(&record.id).unwrap();
        let refused = registry.authorize(&node, LATER).unwrap_err();
        let listed = registry.list().unwrap();
        let paired = registry.trust(&node, LATER, &Grant::default()).unwrap();

        assert_eq!(removed, Removal::Removed);
        assert_eq!(refused.close_code(), CloseCode::Removed);
        assert!(listed.is_empty());
        assert_eq!(paired.label, None);
        assert_eq!(paired.scopes, Scope::paired());
        assert_eq!(paired.management, Management::Operational);
        assert_eq!(paired.created_at, LATER);
        assert_eq!(registry.authorize(&node, LATER).unwrap(), paired);
    }

    /// A hook that holds its thread the first time it runs, until the test
    /// passes the barrier twice: once to know it is held, once to let it go.
    fn hold_once(barrier: &Arc<Barrier>) -> Box<dyn Fn() + Send + Sync> {
        let (held, done) = (Arc::clone(barrier), AtomicBool::new(false));
        Box::new(move || {
            if !done.swap(true, Ordering::SeqCst) {
                held.wait();
                held.wait();
            }
        })
    }

    /// A revocation checks the node is known, then saves its ban; a removal
    /// checks for a ban, then writes its tombstone. Whichever lands inside
    /// the other, both answer as done and the ban holds on the tombstone,
    /// so the key never pairs again, after a restart too.
    #[test_case(true ; "a_removal_inside_a_revocation")]
    #[test_case(false ; "a_revocation_inside_a_removal")]
    fn a_revocation_racing_a_removal_bans_the_key_for_good(removal_inside: bool) {
        let (directory, registry) = registry();
        let node = identity();
        let record = registry.trust(&node, PAIRED_AT, &Grant::default()).unwrap();
        let held = Arc::new(Barrier::new(2));
        let checked = Arc::new(Barrier::new(2));
        if removal_inside {
            assert!(registry.revoking.set(hold_once(&held)).is_ok());
        } else {
            // A removal's first read is the one it writes its tombstone on.
            assert!(registry.stall.set(hold_once(&held)).is_ok());
            let found = Arc::clone(&checked);
            assert!(
                registry
                    .revoking
                    .set(Box::new(move || {
                        found.wait();
                    }))
                    .is_ok()
            );
        }

        let (revoked, removal) = thread::scope(|scope| {
            if removal_inside {
                let revoking = scope.spawn(|| registry.revoke(&record.id, LATER));
                held.wait();
                let removal = registry.remove(&record.id, LATER).unwrap();
                held.wait();
                (revoking.join().unwrap().unwrap(), removal)
            } else {
                let removing = scope.spawn(|| registry.remove(&record.id, LATER));
                held.wait();
                let revoking = scope.spawn(|| registry.revoke(&record.id, LATER));
                checked.wait();
                held.wait();
                (
                    revoking.join().unwrap().unwrap(),
                    removing.join().unwrap().unwrap(),
                )
            }
        });
        let reopened = NodeRegistry::open(&directory.path().canonicalize().unwrap()).unwrap();

        assert!(revoked);
        assert_eq!(removal, Removal::Removed);
        assert!(reopened.list().unwrap().is_empty());
        assert!(reopened.revoked(&record.id));
        assert_eq!(
            reopened
                .trust(&node, LATER, &Grant::default())
                .unwrap_err()
                .close_code(),
            CloseCode::Revoked
        );
        assert_eq!(
            reopened.authorize(&node, LATER).unwrap_err().close_code(),
            CloseCode::Revoked
        );
        assert_eq!(
            reopened.remove(&record.id, LATER).unwrap(),
            Removal::Revoked
        );
    }

    /// A removal stays pending, after a restart too, until the hub took
    /// back what it lent the node: no invitation pairs it meanwhile, and a
    /// second removal is answered as the first, so the hub tries again.
    #[test]
    fn a_removed_node_pairs_again_only_once_its_lends_were_taken_back() {
        let (directory, registry) = registry();
        let node = identity();
        let record = registry.trust(&node, PAIRED_AT, &Grant::default()).unwrap();

        let removal = registry.remove(&record.id, LATER).unwrap();
        let reopened = NodeRegistry::open(&directory.path().canonicalize().unwrap()).unwrap();
        let pending = reopened.taking_back().unwrap();
        let refused = reopened.trust(&node, LATER, &Grant::default()).unwrap_err();
        let again = reopened.remove(&record.id, LATER).unwrap();
        reopened.taken_back(&record.id).unwrap();

        assert_eq!(removal, Removal::Removed);
        assert_eq!(pending, vec![record.id.clone()]);
        assert!(
            matches!(refused, LinkError::Storage(PrivateFileError::Busy)),
            "{refused:?}"
        );
        assert_eq!(again, Removal::Removed);
        assert!(reopened.taking_back().unwrap().is_empty());
        assert_eq!(
            reopened.remove(&record.id, LATER).unwrap(),
            Removal::Unknown
        );
        assert_eq!(
            reopened
                .trust(&node, LATER, &Grant::default())
                .unwrap()
                .created_at,
            LATER
        );
    }

    #[test_case(true ; "revoked")]
    #[test_case(false ; "unknown")]
    fn removing_never_clears_a_revocation_nor_finds_a_stranger(revoked: bool) {
        let (_directory, registry) = registry();
        let node = identity();
        let record = registry.trust(&node, PAIRED_AT, &Grant::default()).unwrap();
        let id = if revoked {
            registry.revoke(&record.id, LATER).unwrap();
            record.id
        } else {
            identity().node_id().to_string()
        };

        let removal = registry.remove(&id, LATER).unwrap();

        let expected = if revoked {
            Removal::Revoked
        } else {
            Removal::Unknown
        };
        assert_eq!(removal, expected);
        assert_eq!(registry.list().unwrap().len(), 1);
        assert_eq!(registry.revoked(&registry.list().unwrap()[0].id), revoked);
    }

    #[test]
    fn unknown_node_is_neither_revoked_nor_relabelled() {
        let (_directory, registry) = registry();
        let unknown = identity().node_id().to_string();

        assert!(!registry.revoke(&unknown, LATER).unwrap());
        assert_eq!(registry.change(&unknown, Some(LABEL), None).unwrap(), None);
    }

    #[test]
    fn relabelled_node_keeps_its_new_label() {
        let (_directory, registry) = registry();
        let node = identity();
        let record = registry.trust(&node, PAIRED_AT, &Grant::default()).unwrap();

        registry.change(&record.id, Some(LABEL), None).unwrap();

        assert_eq!(registry.authorize(&node, LATER).unwrap().label(), LABEL);
    }

    #[test_case(&[SELF_NAMED, OTHER_NAME], SELF_NAMED ; "the_first_name_a_node_gives")]
    #[test_case(&[], DEFAULT_LABEL ; "the_default_until_it_names_itself")]
    fn a_node_is_named_once_by_itself(names: &[&str], expected: &str) {
        let (_directory, registry) = registry();
        let node = identity();
        let record = registry.trust(&node, PAIRED_AT, &Grant::default()).unwrap();

        for name in names {
            registry
                .told(&record.id, Some(name), Management::Operational, None)
                .unwrap();
        }

        assert_eq!(registry.authorize(&node, LATER).unwrap().label(), expected);
    }

    #[test]
    fn a_rename_wins_over_the_name_a_node_gives_itself() {
        let (_directory, registry) = registry();
        let node = identity();
        let record = registry.trust(&node, PAIRED_AT, &Grant::default()).unwrap();

        registry
            .told(&record.id, Some(SELF_NAMED), Management::Operational, None)
            .unwrap();
        registry.change(&record.id, Some(LABEL), None).unwrap();
        registry
            .told(&record.id, Some(OTHER_NAME), Management::Operational, None)
            .unwrap();

        assert_eq!(registry.authorize(&node, LATER).unwrap().label(), LABEL);
    }

    #[test_case(UNSCOPED_NODES_VERSION, V1_SCOPES, PAIRED ; "a_v1_node_keeps_its_mail_and_drops_its_tui_grant")]
    #[test_case(PRE_MEMORY_NODES_VERSION, V2_SCOPES, PAIRED ; "a_v2_node_gains_memory")]
    #[test_case(PRE_CONTROL_NODES_VERSION, V5_SCOPES, PAIRED ; "a_v5_node_gains_no_mail_control")]
    #[test_case(BEFORE_COMPUTERS, NARROWED_NAMES, NARROWED ; "a_v6_node_gains_no_computer_binding")]
    #[test_case(PRE_MEMORY_NODES_VERSION, NARROWED_NAMES, NARROWED ; "a_narrowed_v2_node_keeps_its_scopes")]
    #[test_case(PRE_MEMORY_NODES_VERSION, &[], &[] ; "a_v2_node_granted_nothing_gains_nothing")]
    #[test_case(PRE_REMOVAL_NODES_VERSION, NARROWED_NAMES, NARROWED ; "a_v3_node_keeps_its_scopes")]
    fn an_older_registry_grants_what_its_nodes_held_then(
        version: u32,
        scopes: &[&str],
        granted: &[Scope],
    ) {
        let (_directory, registry) = registry();
        registry
            .trust(&identity(), PAIRED_AT, &Grant::default())
            .unwrap();
        let snapshot = registry.load().unwrap();
        let mut stored: Value = serde_json::from_slice(snapshot.data.as_deref().unwrap()).unwrap();
        stored[VERSION_FIELD] = Value::from(version);
        stored[NODES_FIELD][0][SCOPES_FIELD] = Value::from(scopes.to_vec());
        registry
            .file
            .compare_exchange(
                &snapshot.revision,
                Some(&serde_json::to_vec(&stored).unwrap()),
            )
            .unwrap();

        registry
            .seen(&registry.list().unwrap()[0].id, LATER)
            .unwrap();
        let saved: Value =
            serde_json::from_slice(registry.load().unwrap().data.as_deref().unwrap()).unwrap();

        assert_eq!(
            registry.list().unwrap()[0].scopes,
            granted.iter().copied().collect()
        );
        assert_eq!(saved[VERSION_FIELD], Value::from(NODES_VERSION));
    }

    #[test]
    fn a_v4_registry_names_its_nodes_removed_or_not_by_node_ids() {
        let (_directory, registry) = registry();
        let (paired, removed) = (identity(), identity());
        registry
            .trust(&paired, PAIRED_AT, &Grant::default())
            .unwrap();
        let gone = registry
            .trust(&removed, PAIRED_AT, &Grant::default())
            .unwrap();
        registry.remove(&gone.id, LATER).unwrap();
        let snapshot = registry.load().unwrap();
        let mut stored: Value = serde_json::from_slice(snapshot.data.as_deref().unwrap()).unwrap();
        stored[VERSION_FIELD] = Value::from(PRE_NODE_ID_NODES_VERSION);
        stored[NODES_FIELD][0][ID_FIELD] = Value::from(paired.fingerprint().to_string());
        stored[REMOVED_FIELD][0][ID_FIELD] = Value::from(removed.fingerprint().to_string());
        registry
            .file
            .compare_exchange(
                &snapshot.revision,
                Some(&serde_json::to_vec(&stored).unwrap()),
            )
            .unwrap();

        registry.seen(&paired.node_id().to_string(), LATER).unwrap();
        let saved: Value =
            serde_json::from_slice(registry.load().unwrap().data.as_deref().unwrap()).unwrap();

        assert_eq!(saved[VERSION_FIELD], Value::from(NODES_VERSION));
        assert_eq!(
            saved[NODES_FIELD][0][ID_FIELD],
            Value::from(paired.node_id().to_string())
        );
        assert_eq!(
            saved[REMOVED_FIELD][0][ID_FIELD],
            Value::from(removed.node_id().to_string())
        );
    }

    #[test]
    fn a_node_keeps_the_scopes_it_was_granted() {
        let (directory, registry) = registry();
        let node = identity();
        let record = registry.trust(&node, PAIRED_AT, &Grant::default()).unwrap();
        let granted = BTreeSet::from([Scope::Sessions, Scope::Mail]);

        let changed = registry
            .change(&record.id, None, Some(&granted))
            .unwrap()
            .unwrap();
        let reopened = NodeRegistry::open(&directory.path().canonicalize().unwrap()).unwrap();

        assert_eq!(changed.scopes, granted);
        assert_eq!(changed.label, None);
        assert_eq!(reopened.authorize(&node, LATER).unwrap().scopes, granted);
    }

    #[test_case(Management::Managing ; "managing")]
    #[test_case(Management::OptedOut ; "opted_out")]
    fn a_node_keeps_the_management_it_last_told(management: Management) {
        let (directory, registry) = registry();
        let node = identity();
        let record = registry.trust(&node, PAIRED_AT, &Grant::default()).unwrap();

        registry
            .told(&record.id, None, Management::Managing, None)
            .unwrap();
        registry.told(&record.id, None, management, None).unwrap();
        let reopened = NodeRegistry::open(&directory.path().canonicalize().unwrap()).unwrap();

        assert_eq!(
            reopened.authorize(&node, LATER).unwrap().management,
            management
        );
    }

    #[test]
    fn revoking_a_node_takes_its_management_for_good() {
        let (_directory, registry) = registry();
        let record = registry
            .trust(&identity(), PAIRED_AT, &Grant::default())
            .unwrap();
        registry
            .told(&record.id, None, Management::Managing, None)
            .unwrap();

        registry.revoke(&record.id, LATER).unwrap();
        registry
            .told(&record.id, None, Management::Managing, None)
            .unwrap();

        let listed = registry.list().unwrap().remove(0);
        assert_eq!(listed.management, Management::Operational);
    }

    #[test]
    fn manage_is_never_a_stored_grant() {
        let stored = serde_json::to_value(Scope::Manage.name()).unwrap();

        assert!(serde_json::from_value::<Scope>(stored).is_err());
    }

    #[test]
    fn other_keys_under_a_paired_fingerprint_are_refused() {
        let (_directory, registry) = registry();
        let node = identity();
        registry.trust(&node, PAIRED_AT, &Grant::default()).unwrap();
        let impostor = PublicIdentity {
            x25519_public: identity().x25519_public,
            ..node
        };

        assert!(registry.authorize(&impostor, LATER).is_err());
    }
}
