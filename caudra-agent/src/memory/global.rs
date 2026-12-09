//! The global memory collections a project sees, the one it writes to first.
//!
//! Every project sees the fallback collection. Collections a project cannot
//! see are never opened for it, so their notes cannot reach its view, recall
//! or reranker.

use std::sync::Arc;

use caudra_storage::StateDir;
use caudra_storage::memory_collections::Collection;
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
}

impl GlobalMemory {
    /// The collections a project sees. A collection whose store cannot open
    /// is logged and left out.
    pub fn open(state: &StateDir) -> Self {
        let collections = visible()
            .into_iter()
            .filter_map(|collection| {
                MemoryStore::global(state, &collection)
                    .inspect_err(
                        |error| warn!(%collection, %error, "memory collection unavailable"),
                    )
                    .ok()
                    .map(|store| GlobalStore { collection, store })
            })
            .collect();
        Self { collections }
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

    /// The collections the decision engine may read: never one whose folder
    /// is missing.
    pub fn for_decisions(&self) -> impl Iterator<Item = &GlobalStore> {
        self.collections
            .iter()
            .filter(|global| global.store.available())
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
        self.collections.len() == other.collections.len()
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

/// The collections a project sees, write target first.
pub fn visible() -> Vec<Collection> {
    vec![Collection::fallback()]
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;

    use caudra_storage::memory_collections::DEFAULT_COLLECTION;
    use caudra_storage::memory_journal::EntryOrigin;
    use tempfile::TempDir;

    use super::*;
    use crate::memory::store::collection_dir;

    const WORK: &str = "work";
    pub(crate) const PRIVATE: &str = "private";
    const NOTES_PAST_THE_ROOM: usize = 200;
    const LAST_NOTE: &str = "last.md";
    const NOTE_BODY: &str = "# Heading\nbody\n";
    const BEFORE: &str = "instructions\n";
    const AFTER: &str = "\nmore instructions\n";
    pub(crate) const PRIVATE_NAME: &str = "private-release.md";
    pub(crate) const PRIVATE_TEXT: &str = "private-release-secret";
    pub(crate) const SHARED_NAME: &str = "team-release.md";
    const SHARED_RELEASE: &str = "# Release tags\nSign the release tags with the team key.";

    fn write_note(store: &MemoryStore, name: &str) {
        store
            .write(name, NOTE_BODY, &EntryOrigin::External)
            .unwrap();
    }

    /// Release notes in the collection a project sees, and in one it does
    /// not, whose note must never reach it.
    pub(crate) fn adversarial(state: &StateDir) -> GlobalMemory {
        let private = format!("# Release tags\nSign the release tags with {PRIVATE_TEXT}.");
        let notes = [
            (DEFAULT_COLLECTION, SHARED_NAME, SHARED_RELEASE),
            (PRIVATE, PRIVATE_NAME, private.as_str()),
        ];
        for (collection, name, content) in notes {
            MemoryStore::global(state, &Collection::new(collection).unwrap())
                .unwrap()
                .write(name, content, &EntryOrigin::External)
                .unwrap();
        }
        GlobalMemory::open(state)
    }

    fn names(global: &GlobalMemory) -> Vec<&str> {
        global
            .collections()
            .iter()
            .map(|global| global.collection.as_str())
            .collect()
    }

    #[test]
    fn a_project_opens_only_the_fallback() {
        let state = TempDir::new().unwrap();

        let global = GlobalMemory::open(&StateDir::from_path(state.path().to_path_buf()));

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
        let state = StateDir::from_path(state.path().to_path_buf());
        let [work, private] = [WORK, PRIVATE].map(|name| {
            let collection = Collection::new(name).unwrap();
            let store = MemoryStore::global(&state, &collection).unwrap();
            GlobalStore { collection, store }
        });
        for index in 0..NOTES_PAST_THE_ROOM {
            write_note(&work.store, &format!("note-{index}.md"));
        }
        write_note(&private.store, LAST_NOTE);
        let global = GlobalMemory {
            collections: vec![work, private],
        };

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
        let state = StateDir::from_path(state.path().to_path_buf());
        let global = GlobalMemory::open(&state);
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
        let state = StateDir::from_path(state.path().to_path_buf());
        let global = GlobalMemory::open(&state);
        let target = &global.collections()[0];
        write_note(&target.store, LAST_NOTE);
        fs::remove_dir_all(collection_dir(&state, &target.collection)).unwrap();

        let sections = global.view();
        let rendered = render(&sections).unwrap();

        assert!(rendered.contains(FOLDER_MISSING));
        assert!(!rendered.contains(LAST_NOTE));
        assert_eq!(sections[0].through, 1);
    }

    #[test]
    fn collections_without_notes_add_nothing_to_the_view() {
        let state = TempDir::new().unwrap();
        let state = StateDir::from_path(state.path().to_path_buf());
        let global = GlobalMemory::open(&state);

        assert_eq!(render(&global.view()), None);
    }
}
