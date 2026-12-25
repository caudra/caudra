//! The same working-directory context is used by the operator's selector and
//! the worker. A project ID alone cannot distinguish targeted subdirectories.

use caudra_config::spaces::SpaceContext;
use caudra_storage::StateDir;
use caudra_storage::learning::LearningStore;
use caudra_storage::memory_collections::{
    Collection, CollectionMeta, CollectionStoreError, LOCAL_COLLECTION,
};
use caudra_storage::memory_journal::MemoryJournal;
use caudra_storage::project_identity::ProjectResolver;
use caudra_storage::projects::local_project_id;
use caudra_storage::spaces::{GENERAL, ItemKind, SpaceTree};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use super::Place;
use crate::memory::collections::Collections;
use crate::memory::store::{MemoryError, MemoryStore};
use crate::memory::visibility;
use crate::projects::BoundFolders;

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
/// another linked checkout or subpath may have a different audience. Which
/// space the project is in by now does not matter to its owner.
pub fn may_inspect(state: &StateDir, cwd: &Path, learning: &LearningStore, run: i64) -> bool {
    match learning.placement_context(run) {
        Ok(None) => true,
        Ok(Some((project, scopes))) if cwd == Path::new(&project) && !scopes.is_empty() => {
            let local = MemoryStore::for_cwd(state, cwd).ok();
            let seen = Collections::open(state, cwd, local, &SpaceContext::detached());
            scopes
                .iter()
                .all(|scope| seen.stores().any(|store| store.scope() == scope))
        }
        _ => false,
    }
}

/// Those of the shared `rows` a review at `cwd` covers: the ones the folder
/// sees that belong to the space its own notes are in, as only that space's
/// dreamer moves those. The selector and the worker both read this.
pub fn reviewed(
    tree: &SpaceTree,
    folders: &BoundFolders,
    resolver: &dyn ProjectResolver,
    cwd: &Path,
    rows: Vec<CollectionMeta>,
) -> Vec<CollectionMeta> {
    let space = folders
        .keeper_at(cwd, &local_project_id(cwd))
        .map_or(GENERAL, |project| {
            tree.home(ItemKind::Project, &project.to_string())
        });
    let every_space = SpaceContext::detached().held();
    let mut rows = visibility::select(resolver, cwd, &every_space, rows, &HashMap::new());
    rows.retain(|meta| {
        Collection::from_scope(&meta.scope)
            .is_some_and(|collection| tree.home(ItemKind::Memory, collection.as_str()) == space)
    });
    rows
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
    let (rows, _) = visibility::shared_rows(state)?;
    let tree = journal
        .spaces()
        .tree()
        .map_err(CollectionStoreError::from)?;
    let folders = BoundFolders::among(&tree, &journal.project_registry())
        .map_err(CollectionStoreError::from)?;
    let resolver = visibility::session_resolver(state);
    for meta in reviewed(&tree, &folders, &*resolver, cwd, rows) {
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
