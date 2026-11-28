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
use super::tree::Block;

/// Most bytes the lines of every visible collection share in the view.
pub const GLOBAL_VIEW: usize = 4 * 1024;
const GLOBAL_DOC: &str = include_str!("../prompts/memory_global.md");
const COLLECTION_SLOT: &str = "{collection}";
const SECTION_OPEN: &str = "\n<memory collection=\"";
const SECTION_OPEN_END: &str = "\">\n";
const SECTION_CLOSE: &str = "</memory>\n";
const FOLDER_MISSING: &str =
    "(This collection's folder is missing, so its notes are left out until it returns.)\n";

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

    /// Each visible collection's lines, write target first, sharing
    /// [`GLOBAL_VIEW`] bytes in that order. A collection the room left over
    /// cannot hold shows no lines. Reconciles first. Reads the disk and the
    /// database.
    pub fn view(&self) -> Vec<Section> {
        let mut room = GLOBAL_VIEW;
        self.collections
            .iter()
            .map(|global| {
                let store = &global.store;
                if let Err(error) = store.reconcile() {
                    warn!(scope = store.scope(), %error, "memory notes not reconciled");
                }
                let collection = global.collection.clone();
                if !store.available() {
                    return Section {
                        collection,
                        block: None,
                        through: store.journal().len(store.scope()).unwrap_or_default(),
                    };
                }
                let mut block = store
                    .view_within(room)
                    .inspect_err(
                        |error| warn!(scope = store.scope(), %error, "memory view unavailable"),
                    )
                    .unwrap_or_default();
                let through = block.through();
                if block.size() > room {
                    block = Block::default();
                }
                room -= block.size();
                Section {
                    collection,
                    block: Some(block),
                    through,
                }
            })
            .collect()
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

/// A visible collection's part of the view: its lines, or `None` while its
/// folder is missing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub collection: Collection,
    pub block: Option<Block>,
    /// How many entries the view accounts for, shown or not.
    pub through: u64,
}

impl Section {
    fn shown(&self) -> bool {
        self.block.as_ref().is_none_or(|block| !block.is_empty())
    }
}

/// The global part of the view, after the project's block: one section per
/// collection holding notes or missing its folder. `None` when no section
/// would show.
pub fn render(sections: &[Section]) -> Option<String> {
    let target = sections.first()?;
    let shown: Vec<&Section> = sections.iter().filter(|section| section.shown()).collect();
    if shown.is_empty() {
        return None;
    }
    let mut out = GLOBAL_DOC.replace(COLLECTION_SLOT, target.collection.as_str());
    for section in shown {
        out.push_str(SECTION_OPEN);
        out.push_str(section.collection.as_str());
        out.push_str(SECTION_OPEN_END);
        match &section.block {
            Some(block) => block.write_rows(&mut out),
            None => out.push_str(FOLDER_MISSING),
        }
        out.push_str(SECTION_CLOSE);
    }
    Some(out)
}

/// Bytes a rendered global part takes at the start of `text`; 0 when none
/// starts there.
pub fn extent(text: &str) -> usize {
    let Some(doc_end) = GLOBAL_DOC.find(COLLECTION_SLOT) else {
        return 0;
    };
    if !text.starts_with(&GLOBAL_DOC[..doc_end]) {
        return 0;
    }
    let Some(first) = text.find(SECTION_OPEN) else {
        return 0;
    };
    let mut end = first;
    while text[end..].starts_with(SECTION_OPEN) {
        let Some(close) = text[end..].find(SECTION_CLOSE) else {
            break;
        };
        end += close + SECTION_CLOSE.len();
    }
    end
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
    use caudra_storage::memory_journal::EntryOrigin;
    use tempfile::TempDir;

    use super::*;
    use crate::memory::store::collection_dir;

    const WORK: &str = "work";
    pub(crate) const PRIVATE: &str = "private";
    const MAIN: &str = "main";
    const LINKED: &str = "linked";
    const OTHER: &str = "elsewhere";
    const NOTES_PAST_THE_ROOM: usize = 200;
    const LAST_NOTE: &str = "last.md";
    const NOTE_BODY: &str = "# Heading\nbody\n";
    const BEFORE: &str = "instructions\n";
    const AFTER: &str = "\nmore instructions\n";
    const PATTERN_MATCHES_BOTH: &str = "both rules match the project";
    pub(crate) const PRIVATE_NAME: &str = "private-release.md";
    pub(crate) const PRIVATE_TEXT: &str = "private-release-secret";
    pub(crate) const SHARED_NAME: &str = "team-release.md";
    const SHARED_RELEASE: &str = "# Release tags\nSign the release tags with the team key.";

    fn write_note(store: &MemoryStore, name: &str) {
        store
            .write(name, NOTE_BODY, &EntryOrigin::External)
            .unwrap();
    }

    /// Release notes in the collection the project at `project` sees, and in
    /// one no rule lets it see, whose note must never reach it.
    pub(crate) fn adversarial(state: &StateDir, project: &Path, decisions: bool) -> GlobalMemory {
        let mut config = rules(&[(PRIVATE, &format!("/{OTHER}/**"))]);
        config.global_decisions = decisions;
        let private = format!("# Release tags\nSign the release tags with {PRIVATE_TEXT}.");
        let notes = [
            (DEFAULT_COLLECTION, SHARED_NAME, SHARED_RELEASE),
            (PRIVATE, PRIVATE_NAME, private.as_str()),
        ];
        for (collection, name, content) in notes {
            MemoryStore::global(state, &Collection::new(collection).unwrap(), None)
                .unwrap()
                .write(name, content, &EntryOrigin::External)
                .unwrap();
        }
        GlobalMemory::open(state, &config, project)
    }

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
    fn collections_share_the_room_write_target_first() {
        let state = TempDir::new().unwrap();
        let project = TempDir::new().unwrap();
        let state = StateDir::from_path(state.path().to_path_buf());
        let root = project.path().canonicalize().unwrap();
        let pattern = root.to_string_lossy();
        let config = rules(&[(WORK, &pattern), (PRIVATE, &pattern)]);
        let global = GlobalMemory::open(&state, &config, project.path());
        let [work, private] = global.collections() else {
            panic!("{PATTERN_MATCHES_BOTH}");
        };
        for index in 0..NOTES_PAST_THE_ROOM {
            write_note(&work.store, &format!("note-{index}.md"));
        }
        write_note(&private.store, LAST_NOTE);

        let sections = global.view();

        let sizes: Vec<usize> = sections
            .iter()
            .map(|section| section.block.as_ref().unwrap().size())
            .collect();
        assert!(sizes.iter().sum::<usize>() <= GLOBAL_VIEW);
        assert!(sizes[0] > sizes[1]);
        assert_eq!(sections[1].through, 1);
    }

    #[test]
    fn the_global_part_renders_after_the_block_and_is_found_again() {
        let state = TempDir::new().unwrap();
        let project = TempDir::new().unwrap();
        let state = StateDir::from_path(state.path().to_path_buf());
        let global = GlobalMemory::open(&state, &MemoryConfig::default(), project.path());
        write_note(&global.collections()[0].store, LAST_NOTE);
        let system = format!(
            "{BEFORE}{}{}{AFTER}",
            Block::default().render(),
            render(&global.view()).unwrap()
        );

        let range = Block::view_range(&system).unwrap();

        assert!(system[range.clone()].contains(LAST_NOTE));
        assert_eq!(&system[..range.start], BEFORE);
        assert_eq!(&system[range.end..], AFTER);
    }

    #[test]
    fn a_missing_folder_shows_a_status_line_instead_of_notes() {
        let state = TempDir::new().unwrap();
        let project = TempDir::new().unwrap();
        let state = StateDir::from_path(state.path().to_path_buf());
        let global = GlobalMemory::open(&state, &MemoryConfig::default(), project.path());
        let target = &global.collections()[0];
        write_note(&target.store, LAST_NOTE);
        fs::remove_dir_all(collection_dir(&state, &target.collection, None)).unwrap();

        let sections = global.view();
        let rendered = render(&sections).unwrap();

        assert!(rendered.contains(FOLDER_MISSING));
        assert!(!rendered.contains(LAST_NOTE));
        assert_eq!(sections[0].through, 1);
    }

    #[test]
    fn collections_without_notes_add_nothing_to_the_view() {
        let state = TempDir::new().unwrap();
        let project = TempDir::new().unwrap();
        let state = StateDir::from_path(state.path().to_path_buf());
        let global = GlobalMemory::open(&state, &MemoryConfig::default(), project.path());

        assert_eq!(render(&global.view()), None);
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
