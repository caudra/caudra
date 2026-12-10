//! The same working-directory context is used by the operator's selector and
//! the worker. A project ID alone cannot distinguish targeted subdirectories.

use caudra_storage::StateDir;
use caudra_storage::learning::LearningStore;
use caudra_storage::memory_collections::{Collection, CollectionMeta, LOCAL_COLLECTION};
use caudra_storage::memory_journal::MemoryJournal;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::Place;
use crate::memory::store::{MemoryError, MemoryStore};
use crate::memory::visibility;

#[derive(PartialEq, Eq)]
pub struct Row {
    pub meta: CollectionMeta,
    pub members: BTreeSet<String>,
    pub mirrored: bool,
}

impl Row {
    pub fn place(&self) -> Place {
        Collection::from_scope(&self.meta.scope)
            .map(Place::Collection)
            .unwrap_or(Place::Project)
    }
    pub fn label(&self) -> String {
        Collection::from_scope(&self.meta.scope)
            .map_or_else(|| LOCAL_COLLECTION.to_owned(), |c| c.to_string())
    }
    pub fn metadata(&self) -> Value {
        let mut v = json!(self.meta.draft());
        v["members"] = json!(self.members);
        v
    }
}

pub type Catalog = BTreeMap<String, Row>;

/// A repository-wide learning feed cannot grant access to placement bodies:
/// another linked checkout or subpath may have a different audience.
pub fn may_inspect(state: &StateDir, cwd: &Path, learning: &LearningStore, run: i64) -> bool {
    match learning.placement_context(run) {
        Ok(None) => true,
        Ok(Some((project, scopes))) if cwd == Path::new(&project) && !scopes.is_empty() => {
            catalog(state, cwd).is_ok_and(|rows| scopes.iter().all(|s| rows.contains_key(s)))
        }
        _ => false,
    }
}

pub fn catalog(state: &StateDir, cwd: &Path) -> Result<Catalog, MemoryError> {
    let local = MemoryStore::for_cwd(state, cwd)?;
    let journal = MemoryJournal::open(state)?;
    let mut catalog = Catalog::new();
    if let Some(meta) = journal.collections().get(local.scope())? {
        catalog.insert(
            meta.scope.clone(),
            Row {
                meta,
                members: BTreeSet::new(),
                mirrored: false,
            },
        );
    }
    for meta in visibility::shared_rows(state, cwd)? {
        let Some(collection) = Collection::from_scope(&meta.scope) else {
            continue;
        };
        let members = journal.sync_members(collection.as_str())?;
        let mirrored = journal.mirrors(collection.as_str())?;
        catalog.insert(
            meta.scope.clone(),
            Row {
                meta,
                members,
                mirrored,
            },
        );
    }
    Ok(catalog)
}

/// A narrowing must be provable: uncertain target/alias overlaps and remote
/// audiences cost a proposal, never an unsolicited disclosure.
pub fn widens(from: &Row, to: &Row) -> bool {
    match (from.place(), to.place()) {
        (Place::Project, Place::Collection(_)) => true,
        _ if from.meta.sensitive && !to.meta.sensitive => true,
        (_, Place::Project) => true,
        _ => {
            to.mirrored
                || !to.members.is_subset(&from.members)
                || (!from.meta.everywhere
                    && (to.meta.everywhere
                        || !to
                            .meta
                            .targets
                            .iter()
                            .all(|target| from.meta.targets.contains(target))))
        }
    }
}
