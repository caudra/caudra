//! `serve/nodes.json`: the nodes this hub paired, each by the keys it proved
//! at pairing, which it must prove again on every reconnect. A revoked node
//! keeps its record, so it never links again.

use std::collections::BTreeSet;
use std::path::Path;
#[cfg(test)]
use std::sync::OnceLock;
use std::sync::{Mutex, MutexGuard, PoisonError};

use caudra_link::{CloseCode, LinkError, PublicIdentity, PublicKey};
use caudra_storage::private_file::{PrivateFile, PrivateFileError, PrivateFileSnapshot};
use serde::{Deserialize, Serialize};

pub(crate) const NODES_VERSION: u32 = 1;
const NODES_FILE: &str = "nodes.json";
const NODES_FILE_NAME: &str = "serve/nodes.json";
const REGISTRY_LIMIT: usize = 1024 * 1024;
/// What a paired node may serve the hub until a node policy narrows it.
pub(crate) const DEFAULT_SCOPES: [&str; 4] = ["sessions", "workbench", "terminal", "browser"];
/// The scope that lets a node's TUI open sessions through the hub. Pairing
/// never grants it.
pub(crate) const TUI_GRANT: &str = "tui";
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
    pub scopes: BTreeSet<String>,
    pub created_at: u64,
    pub last_seen: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<u64>,
}

impl NodeRecord {
    pub(crate) fn label(&self) -> &str {
        self.label.as_deref().unwrap_or(DEFAULT_LABEL)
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

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Registry {
    version: u32,
    nodes: Vec<NodeRecord>,
}

/// The paired nodes, and the revocations not yet saved, which deny every
/// link in memory until one is saved. Every call reads or writes the file,
/// so async code calls it off the runtime's workers.
pub(crate) struct NodeRegistry {
    file: PrivateFile,
    unsaved_revocations: Mutex<BTreeSet<String>>,
    /// Held by each write, so two writes of this process never meet at the
    /// file's lock, which refuses the second as busy.
    writing: Mutex<()>,
    /// Runs before every read of the file, as a slow disk would stall it.
    #[cfg(test)]
    pub(super) stall: OnceLock<Box<dyn Fn() + Send + Sync>>,
}

impl NodeRegistry {
    pub(crate) fn open(serve_directory: &Path) -> Result<Self, LinkError> {
        Ok(Self {
            file: PrivateFile::new(serve_directory.join(NODES_FILE), REGISTRY_LIMIT)?,
            unsaved_revocations: Mutex::default(),
            writing: Mutex::default(),
            #[cfg(test)]
            stall: OnceLock::new(),
        })
    }

    pub(crate) fn list(&self) -> Result<Vec<NodeRecord>, LinkError> {
        Ok(decode(self.load()?.data.as_deref())?.nodes)
    }

    /// Trusts the node `identity` proved at pairing, once saved, and answers
    /// its record. A node paired before keeps its record; a revoked one
    /// stays revoked.
    pub(crate) fn trust(
        &self,
        identity: &PublicIdentity,
        now_ms: u64,
    ) -> Result<NodeRecord, LinkError> {
        identity.verify()?;
        self.save_revocations(now_ms)?;
        let id = node_id(identity);
        self.update(|nodes| {
            if let Some(known) = nodes.iter_mut().find(|node| node.id == id) {
                known.trusts(identity, now_ms)?;
                known.last_seen = now_ms;
                return Ok(known.clone());
            }
            let record = NodeRecord {
                id: id.clone(),
                label: None,
                identity: identity.clone(),
                credential_sha256: identity.credential_sha256(),
                scopes: DEFAULT_SCOPES.map(str::to_owned).into(),
                created_at: now_ms,
                last_seen: now_ms,
                expires_at: None,
                revoked_at: None,
            };
            nodes.push(record.clone());
            Ok(record)
        })
    }

    /// The record of the node `identity` names while it may link: the very
    /// keys it paired with, neither revoked nor expired, and no revocation
    /// left unsaved.
    pub(crate) fn authorize(
        &self,
        identity: &PublicIdentity,
        now_ms: u64,
    ) -> Result<NodeRecord, LinkError> {
        self.save_revocations(now_ms)?;
        let id = node_id(identity);
        let record = self
            .list()?
            .into_iter()
            .find(|node| node.id == id)
            .ok_or(LinkError::Authentication)?;
        record.trusts(identity, now_ms)?;
        Ok(record)
    }

    /// Notes when node `id` last linked.
    pub(crate) fn seen(&self, id: &str, now_ms: u64) -> Result<(), LinkError> {
        self.update(|nodes| {
            if let Some(node) = nodes.iter_mut().find(|node| node.id == id) {
                node.last_seen = now_ms;
            }
            Ok(())
        })
    }

    /// Names node `id` `label`, and answers its record, or `None` when no
    /// node has that id.
    pub(crate) fn relabel(&self, id: &str, label: &str) -> Result<Option<NodeRecord>, LinkError> {
        self.update(|nodes| {
            Ok(nodes.iter_mut().find(|node| node.id == id).map(|node| {
                node.label = Some(label.to_owned());
                node.clone()
            }))
        })
    }

    /// Names node `id` `label` unless it has a name already, so the name a
    /// node gives itself sticks from its first link, and a rename here
    /// wins over it.
    pub(crate) fn name(&self, id: &str, label: &str) -> Result<(), LinkError> {
        self.update(|nodes| {
            if let Some(node) = nodes.iter_mut().find(|node| node.id == id) {
                node.label.get_or_insert_with(|| label.to_owned());
            }
            Ok(())
        })
    }

    /// Revokes node `id`: denied at once, and for good once saved. Until a
    /// revocation is saved, no node links. False when no node has that id.
    pub(crate) fn revoke(&self, id: &str, now_ms: u64) -> Result<bool, LinkError> {
        if !self.list()?.iter().any(|node| node.id == id) {
            return Ok(false);
        }
        self.unsaved().insert(id.to_owned());
        self.save_revocations(now_ms)?;
        Ok(true)
    }

    /// Whether node `id` holds `scope` and was never revoked.
    pub(crate) fn grants(&self, id: &str, scope: &str) -> Result<bool, LinkError> {
        Ok(!self.unsaved().contains(id)
            && self.list()?.iter().any(|node| {
                node.id == id && node.revoked_at.is_none() && node.scopes.contains(scope)
            }))
    }

    /// Gives node `id` the [`TUI_GRANT`], or takes it away, and answers its record, or `None`
    /// when no node has that id.
    pub(crate) fn grant_tui(
        &self,
        id: &str,
        granted: bool,
    ) -> Result<Option<NodeRecord>, LinkError> {
        self.update(|nodes| {
            Ok(nodes.iter_mut().find(|node| node.id == id).map(|node| {
                if granted {
                    node.scopes.insert(TUI_GRANT.to_owned());
                } else {
                    node.scopes.remove(TUI_GRANT);
                }
                node.clone()
            }))
        })
    }

    /// Whether node `id` was revoked, saved or not.
    pub(crate) fn revoked(&self, id: &str) -> bool {
        self.unsaved().contains(id)
            || self.list().map_or(true, |nodes| {
                nodes
                    .iter()
                    .any(|node| node.id == id && node.revoked_at.is_some())
            })
    }

    fn save_revocations(&self, now_ms: u64) -> Result<(), LinkError> {
        let mut unsaved = self.unsaved();
        if unsaved.is_empty() {
            return Ok(());
        }
        self.update(|nodes| {
            for node in nodes.iter_mut().filter(|node| unsaved.contains(&node.id)) {
                node.revoked_at.get_or_insert(now_ms);
            }
            Ok(())
        })?;
        unsaved.clear();
        Ok(())
    }

    fn update<T>(
        &self,
        mut change: impl FnMut(&mut Vec<NodeRecord>) -> Result<T, LinkError>,
    ) -> Result<T, LinkError> {
        let _writing = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            let snapshot = self.load()?;
            let mut registry = decode(snapshot.data.as_deref())?;
            let changed = change(&mut registry.nodes)?;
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

/// The id a node's key gives it, in the hub's URLs and its registry.
pub(crate) fn node_id(identity: &PublicIdentity) -> String {
    identity.fingerprint().to_string()
}

fn decode(data: Option<&[u8]>) -> Result<Registry, LinkError> {
    let Some(data) = data else {
        return Ok(Registry {
            version: NODES_VERSION,
            nodes: Vec::new(),
        });
    };
    let registry: Registry =
        serde_json::from_slice(data).map_err(|_| LinkError::CorruptStore(NODES_FILE_NAME))?;
    if registry.version != NODES_VERSION {
        return Err(LinkError::StoreVersion {
            file: NODES_FILE_NAME,
            version: registry.version,
        });
    }
    for node in &registry.nodes {
        node.identity
            .verify()
            .map_err(|_| LinkError::CorruptStore(NODES_FILE_NAME))?;
    }
    Ok(registry)
}

#[cfg(test)]
mod tests {
    use std::fs::Permissions;
    use std::os::unix::fs::PermissionsExt;

    use caudra_link::NodeIdentity;
    use tempfile::{Builder, TempDir};
    use test_case::test_case;

    use super::*;

    const PAIRED_AT: u64 = 1_000;
    const LATER: u64 = 2_000;
    const LABEL: &str = "Build box";
    const SELF_NAMED: &str = "gpu-01";
    const OTHER_NAME: &str = "gpu-02";
    const PRIVATE_MODE: u32 = 0o700;

    fn private_directory() -> TempDir {
        Builder::new()
            .permissions(Permissions::from_mode(PRIVATE_MODE))
            .tempdir()
            .unwrap()
    }

    fn registry() -> (TempDir, NodeRegistry) {
        let directory = private_directory();
        let registry = NodeRegistry::open(&directory.path().canonicalize().unwrap()).unwrap();
        (directory, registry)
    }

    fn identity() -> PublicIdentity {
        NodeIdentity::generate().unwrap().public().clone()
    }

    #[test]
    fn paired_node_is_trusted_by_its_keys_across_reopening() {
        let (directory, registry) = registry();
        let node = identity();

        let record = registry.trust(&node, PAIRED_AT).unwrap();
        let reopened = NodeRegistry::open(&directory.path().canonicalize().unwrap()).unwrap();

        assert_eq!(record.id, node_id(&node));
        assert_eq!(record.credential_sha256, node.credential_sha256());
        assert_eq!(reopened.authorize(&node, LATER).unwrap(), record);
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
        let record = registry.trust(&node, PAIRED_AT).unwrap();

        assert!(registry.revoke(&record.id, LATER).unwrap());
        let refused = if pair_again {
            registry.trust(&node, LATER).unwrap_err()
        } else {
            registry.authorize(&node, LATER).unwrap_err()
        };

        assert_eq!(refused.close_code(), CloseCode::Revoked);
        assert!(registry.revoked(&record.id));
        assert_eq!(registry.list().unwrap()[0].revoked_at, Some(LATER));
    }

    #[test]
    fn unknown_node_is_neither_revoked_nor_relabelled() {
        let (_directory, registry) = registry();
        let unknown = node_id(&identity());

        assert!(!registry.revoke(&unknown, LATER).unwrap());
        assert_eq!(registry.relabel(&unknown, LABEL).unwrap(), None);
    }

    #[test]
    fn relabelled_node_keeps_its_new_label() {
        let (_directory, registry) = registry();
        let node = identity();
        let record = registry.trust(&node, PAIRED_AT).unwrap();

        registry.relabel(&record.id, LABEL).unwrap();

        assert_eq!(registry.authorize(&node, LATER).unwrap().label(), LABEL);
    }

    #[test_case(&[SELF_NAMED, OTHER_NAME], SELF_NAMED ; "the_first_name_a_node_gives")]
    #[test_case(&[], DEFAULT_LABEL ; "the_default_until_it_names_itself")]
    fn a_node_is_named_once_by_itself(names: &[&str], expected: &str) {
        let (_directory, registry) = registry();
        let node = identity();
        let record = registry.trust(&node, PAIRED_AT).unwrap();

        for name in names {
            registry.name(&record.id, name).unwrap();
        }

        assert_eq!(registry.authorize(&node, LATER).unwrap().label(), expected);
    }

    #[test]
    fn a_rename_wins_over_the_name_a_node_gives_itself() {
        let (_directory, registry) = registry();
        let node = identity();
        let record = registry.trust(&node, PAIRED_AT).unwrap();

        registry.name(&record.id, SELF_NAMED).unwrap();
        registry.relabel(&record.id, LABEL).unwrap();
        registry.name(&record.id, OTHER_NAME).unwrap();

        assert_eq!(registry.authorize(&node, LATER).unwrap().label(), LABEL);
    }

    #[test]
    fn other_keys_under_a_paired_fingerprint_are_refused() {
        let (_directory, registry) = registry();
        let node = identity();
        registry.trust(&node, PAIRED_AT).unwrap();
        let impostor = PublicIdentity {
            x25519_public: identity().x25519_public,
            ..node
        };

        assert!(registry.authorize(&impostor, LATER).is_err());
    }
}
