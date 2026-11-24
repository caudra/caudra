//! The global memory collections a project sees, the one it writes to first.
//!
//! Rules in the global config map project roots to collections; a project no
//! rule maps sees the fallback. Collections a project cannot see are never
//! opened for it, so their notes cannot reach its view, recall or reranker.

use std::path::Path;
use std::sync::Arc;

use caudra_config::MemoryConfig;
use caudra_storage::StateDir;
use caudra_storage::memory_collections::Collection;
use caudra_storage::projects::state_root;
use tracing::warn;

use super::store::MemoryStore;

/// One visible collection and its store.
#[derive(Clone)]
pub struct GlobalStore {
    pub collection: Collection,
    pub store: Arc<MemoryStore>,
}

/// The collections a project sees, write target first. Empty for a remote
/// session, which never reads global notes.
#[derive(Clone, Default)]
pub struct GlobalMemory {
    collections: Vec<GlobalStore>,
    /// Whether the decision engine may read these notes.
    decisions: bool,
}

impl GlobalMemory {
    /// The collections `config` lets the project at `cwd` see, keyed on its
    /// state root so a linked worktree sees what its main checkout sees. A
    /// collection whose store cannot open is logged and left out.
    pub fn open(state: &StateDir, config: &MemoryConfig, cwd: &Path) -> Self {
        let collections = visible(config, cwd)
            .into_iter()
            .filter_map(|collection| {
                MemoryStore::global(state, &collection, config.global_dir.as_deref())
                    .inspect_err(
                        |error| warn!(%collection, %error, "memory collection unavailable"),
                    )
                    .ok()
                    .map(|store| GlobalStore { collection, store })
            })
            .collect();
        Self {
            collections,
            decisions: config.global_decisions,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.collections.is_empty()
    }

    /// Every visible collection, write target first.
    pub fn collections(&self) -> &[GlobalStore] {
        &self.collections
    }

    /// Where global notes are written.
    pub fn target(&self) -> Option<&GlobalStore> {
        self.collections.first()
    }

    pub fn find(&self, collection: &Collection) -> Option<&GlobalStore> {
        self.collections
            .iter()
            .find(|global| &global.collection == collection)
    }

    /// The collection whose journal scope is `scope`, when visible.
    pub fn by_scope(&self, scope: &str) -> Option<&GlobalStore> {
        self.find(&Collection::from_scope(scope)?)
    }

    /// The collections the decision engine may read: none unless the user
    /// allowed it, and never one whose folder is missing.
    pub fn for_decisions(&self) -> impl Iterator<Item = &GlobalStore> {
        self.collections
            .iter()
            .filter(|global| self.decisions && global.store.available())
    }

    pub fn decisions_allowed(&self) -> bool {
        self.decisions
    }

    /// Whether both name the same collections in the same stores.
    pub fn same(&self, other: &Self) -> bool {
        self.decisions == other.decisions
            && self.collections.len() == other.collections.len()
            && self
                .collections
                .iter()
                .zip(&other.collections)
                .all(|(own, other)| Arc::ptr_eq(&own.store, &other.store))
    }
}

/// The collections the project at `cwd` sees, write target first.
pub fn visible(config: &MemoryConfig, cwd: &Path) -> Vec<Collection> {
    config.visible(&state_root(cwd))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;

    use caudra_config::CollectionRule;
    use caudra_storage::memory_collections::DEFAULT_COLLECTION;
    use tempfile::TempDir;

    use super::*;

    const WORK: &str = "work";
    const PRIVATE: &str = "private";
    const MAIN: &str = "main";
    const LINKED: &str = "linked";
    const OTHER: &str = "elsewhere";

    pub(crate) fn rules(rules: &[(&str, &str)]) -> MemoryConfig {
        MemoryConfig {
            collections: rules
                .iter()
                .map(|(name, pattern)| CollectionRule {
                    collection: Collection::new(name).unwrap(),
                    projects: vec![(*pattern).to_owned()],
                })
                .collect(),
            ..MemoryConfig::default()
        }
    }

    fn names(global: &GlobalMemory) -> Vec<&str> {
        global
            .collections()
            .iter()
            .map(|global| global.collection.as_str())
            .collect()
    }

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args(["-c", "user.name=test", "-c", "user.email=test@example.test"])
            .args(args)
            .current_dir(dir)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    /// A main checkout and a worktree linked to it, canonical.
    fn linked_pair(base: &Path) -> (PathBuf, PathBuf) {
        let main = base.join(MAIN);
        fs::create_dir_all(&main).unwrap();
        git(&main, &["init", "-q"]);
        git(&main, &["commit", "-q", "--allow-empty", "-m", "init"]);
        let linked = base.join(LINKED);
        git(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                linked.to_str().unwrap(),
            ],
        );
        (main.canonicalize().unwrap(), linked.canonicalize().unwrap())
    }

    #[test]
    fn a_linked_worktree_sees_what_its_main_checkout_sees() {
        let state = TempDir::new().unwrap();
        let base = TempDir::new().unwrap();
        let (main, linked) = linked_pair(base.path());
        let config = rules(&[(WORK, &main.to_string_lossy())]);
        let state = StateDir::from_path(state.path().to_path_buf());

        let from_main = GlobalMemory::open(&state, &config, &main);
        let from_linked = GlobalMemory::open(&state, &config, &linked);

        assert_eq!(names(&from_main), [WORK]);
        assert!(from_main.same(&from_linked));
    }

    #[test]
    fn a_project_no_rule_maps_opens_only_the_fallback() {
        let state = TempDir::new().unwrap();
        let project = TempDir::new().unwrap();
        let config = rules(&[(PRIVATE, &format!("/{OTHER}/**"))]);

        let global = GlobalMemory::open(
            &StateDir::from_path(state.path().to_path_buf()),
            &config,
            project.path(),
        );

        assert_eq!(names(&global), [DEFAULT_COLLECTION]);
        assert!(global.find(&Collection::new(PRIVATE).unwrap()).is_none());
        assert!(
            global
                .by_scope(&Collection::new(PRIVATE).unwrap().scope())
                .is_none()
        );
    }

    #[test]
    fn the_engine_reads_no_collection_unless_allowed() {
        let state = TempDir::new().unwrap();
        let project = TempDir::new().unwrap();
        let state = StateDir::from_path(state.path().to_path_buf());
        let mut config = MemoryConfig::default();

        let denied = GlobalMemory::open(&state, &config, project.path());
        config.global_decisions = true;
        let allowed = GlobalMemory::open(&state, &config, project.path());

        assert_eq!(denied.for_decisions().count(), 0);
        assert_eq!(allowed.for_decisions().count(), 1);
    }
}
