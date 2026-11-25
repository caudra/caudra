//! The memory view a session's system prompt carries, pinned.
//!
//! Notes change while a session runs, in this session and in others. Taking
//! the view again on every turn would re-cache the whole conversation each
//! time anyone saved a note, so the view stays put and what other sessions
//! wrote since arrives as a standing reminder. The view is taken again only
//! where the prompt is cold anyway: at runtime start, on a change of
//! directory, and when a new compaction summary heads the conversation.

use std::fmt::Write;
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use caudra_config::MemoryConfig;
use caudra_providers::{HistoryItem, ItemId};
use caudra_storage::StateDir;
use caudra_storage::local_documents::LocalDocumentStore;
use caudra_storage::memory_collections::Collection;
use caudra_storage::memory_journal::{EntryMeta, EntryOrigin};
use tracing::warn;

use super::global::{self, GlobalMemory, Section};
use super::store::{MemoryStore, leaf_kind};
use super::tree::{Block, Part, VIEW};
use crate::agent::{History, last_announced};
use crate::prompt::{
    ENTRIES_SLOT, MEMORY_REFRESHED_PROMPT, MEMORY_UPDATED_MARKER, MEMORY_UPDATED_PROMPT,
};

const MAX_ROWS: usize = 20;
const MAX_ROWS_BYTES: usize = 4 * 1024;
const GLOBAL_ROW_PREFIX: &str = "[global ";

#[derive(Clone, Default)]
pub struct MemoryBaseline {
    store: Option<Arc<MemoryStore>>,
    global: GlobalMemory,
    view: Option<String>,
    /// How many entries the view accounts for.
    through: u64,
    /// The same for each visible collection, in [`GlobalMemory`] order.
    global_through: Vec<u64>,
    key: Option<ItemId>,
    /// Whether the view opens with the project's topic index.
    index: bool,
}

/// The bytes of the view the project's lines get once the collections'
/// `sections` took theirs.
pub fn project_room(sections: &[Section]) -> usize {
    let global_size: usize = sections
        .iter()
        .filter_map(|section| section.block.as_ref())
        .map(Block::size)
        .sum();
    VIEW.saturating_sub(global_size)
}

impl MemoryBaseline {
    /// Takes the view as it is now: the collections' lines first, then the
    /// project's in the room they leave, headed by its topic index when
    /// `index`. Reads the disk and the database. The index changes only
    /// here, where the prompt is rebuilt anyway, and never in a reminder.
    pub fn adopt(
        store: Option<Arc<MemoryStore>>,
        global: GlobalMemory,
        key: Option<ItemId>,
        index: bool,
    ) -> Self {
        let sections = global.view();
        let room = project_room(&sections);
        let block = store.as_deref().and_then(|store| {
            if let Err(error) = store.reconcile() {
                warn!(scope = store.scope(), %error, "memory notes not reconciled");
            }
            match index {
                true => store.view_indexed(room),
                false => store.view_within(room),
            }
            .inspect_err(|error| warn!(scope = store.scope(), %error, "memory view unavailable"))
            .ok()
        });
        let view = block.as_ref().map(|block| {
            let mut view = block.render();
            view.extend(global::render(&sections));
            view
        });
        Self {
            through: block.as_ref().map_or(0, Block::through),
            global_through: sections.iter().map(|section| section.through).collect(),
            view,
            store,
            global,
            key,
            index,
        }
    }

    pub fn view(&self) -> Option<&str> {
        self.view.as_deref()
    }

    pub fn store(&self) -> Option<&Arc<MemoryStore>> {
        self.store.as_ref()
    }

    pub fn global(&self) -> &GlobalMemory {
        &self.global
    }

    /// The `# Memory updated` reminder this turn carries: the entries other
    /// sessions wrote since the view was taken, the withdrawal of an earlier
    /// reminder once the view covers it, or `None`. Takes the view again
    /// first when `key` moved. `announced` is the transcript's last memory
    /// reminder. Reads the disk and the database.
    pub fn drift(
        &mut self,
        key: Option<ItemId>,
        session: Option<&str>,
        announced: Option<&str>,
    ) -> Option<String> {
        if key != self.key {
            *self = Self::adopt(
                self.store.take(),
                mem::take(&mut self.global),
                key,
                self.index,
            );
        } else {
            let collections = self.global.collections().iter().map(|global| &global.store);
            for store in self.store.iter().chain(collections) {
                if let Err(error) = store.reconcile() {
                    warn!(scope = store.scope(), %error, "memory notes not reconciled");
                }
            }
        }
        let store = self.store.as_deref()?;
        let mut foreign: Vec<(Option<&Collection>, EntryMeta)> =
            foreign_entries(store, self.through, session)?
                .into_iter()
                .map(|meta| (None, meta))
                .collect();
        for (global, through) in self.global.collections().iter().zip(&self.global_through) {
            if !global.store.available() {
                continue;
            }
            let entries = foreign_entries(&global.store, *through, session).unwrap_or_default();
            foreign.extend(
                entries
                    .into_iter()
                    .map(|meta| (Some(&global.collection), meta)),
            );
        }
        if foreign.is_empty() {
            return announced
                .is_some_and(|text| text != MEMORY_REFRESHED_PROMPT)
                .then(|| MEMORY_REFRESHED_PROMPT.to_owned());
        }
        Some(MEMORY_UPDATED_PROMPT.replace(ENTRIES_SLOT, &rows(&foreign)))
    }

    /// Opens a runtime's memory and takes its view, off the executor. A
    /// local runtime with a state directory also sees the global collections
    /// `config` maps its project to; a remote one sees none.
    pub async fn open(
        documents: Option<Arc<LocalDocumentStore>>,
        state: Option<StateDir>,
        cwd: PathBuf,
        config: &MemoryConfig,
        history: &History,
    ) -> Self {
        let key = compaction_key(history.active_items());
        let config = config.clone();
        smol::unblock(move || {
            let global = match (&documents, &state) {
                (None, Some(state)) => GlobalMemory::open(state, &config, &cwd),
                _ => GlobalMemory::default(),
            };
            Self::adopt(
                open_store(documents.as_ref(), state.as_ref(), &cwd),
                global,
                key,
                config.index,
            )
        })
        .await
    }

    /// [`Self::drift`] for the turn about to run on `history`, off the
    /// executor, taking the view again first when `retake`, for a turn whose
    /// request rebuilds the cached prefix anyway. A turn dropped while it
    /// runs keeps the baseline it had.
    pub async fn refresh(
        &mut self,
        history: &History,
        session: Option<&str>,
        retake: bool,
    ) -> Option<String> {
        let key = compaction_key(history.active_items());
        let announced =
            last_announced(history.as_slice(), &[MEMORY_UPDATED_MARKER]).map(str::to_owned);
        let session = session.map(str::to_owned);
        let mut next = self.clone();
        let (next, notice) = smol::unblock(move || {
            if retake {
                let index = next.index;
                next = Self::adopt(next.store.take(), mem::take(&mut next.global), key, index);
            }
            let notice = next.drift(key, session.as_deref(), announced.as_deref());
            (next, notice)
        })
        .await;
        *self = next;
        notice
    }
}

/// A runtime's memory: a remote session's, kept by its document store, or
/// else the project's at `cwd`, under the runtime's own state directory so a
/// test runtime never opens the user's. `None`, logged when it cannot be
/// opened, and for a local runtime without a state directory.
pub fn open_store(
    documents: Option<&Arc<LocalDocumentStore>>,
    state: Option<&StateDir>,
    cwd: &Path,
) -> Option<Arc<MemoryStore>> {
    match (documents, state) {
        (Some(documents), _) => MemoryStore::for_documents(documents),
        (None, Some(state)) => MemoryStore::for_cwd(state, cwd),
        (None, None) => return None,
    }
    .inspect_err(|error| warn!(%error, "project memory unavailable"))
    .ok()
}

/// What takes the view again: the compaction summary heading the
/// conversation. Appends and rewinds within it keep the view.
pub fn compaction_key(items: &[HistoryItem]) -> Option<ItemId> {
    items
        .first()
        .filter(|item| item.supersedes.is_some())
        .map(|item| item.id)
}

/// The entries `store` holds past `through` that another session or an edit
/// made. `None`, logged, when the journal cannot be read.
fn foreign_entries(
    store: &MemoryStore,
    through: u64,
    session: Option<&str>,
) -> Option<Vec<EntryMeta>> {
    let entries = store
        .journal()
        .entries(store.scope(), through)
        .inspect_err(|error| warn!(scope = store.scope(), %error, "memory entries unreadable"))
        .ok()?;
    Some(
        entries
            .into_iter()
            .filter(|meta| {
                !matches!(&meta.origin, EntryOrigin::Session(id) if Some(id.as_str()) == session)
            })
            .collect(),
    )
}

/// One row per entry, newest kept when they do not all fit, a collection's
/// marked with its name. Rows carry no summaries, which change as the
/// compactor works, so the reminder stays the same until another entry
/// arrives.
fn rows(entries: &[(Option<&Collection>, EntryMeta)]) -> String {
    let mut rows: Vec<String> = Vec::new();
    let mut bytes = 0;
    for (collection, meta) in entries.iter().rev().take(MAX_ROWS) {
        let mut row = String::from("- ");
        if let Some(collection) = collection {
            let _ = write!(row, "{GLOBAL_ROW_PREFIX}{collection}] ");
        }
        let _ = write!(
            row,
            "{} {} {}",
            Part::leaf(meta.seq),
            leaf_kind(meta).as_str(),
            meta.name
        );
        if !meta.heading.is_empty() {
            let _ = write!(row, ": {}", meta.heading);
        }
        bytes += row.len() + 1;
        if bytes > MAX_ROWS_BYTES {
            break;
        }
        rows.push(row);
    }
    let omitted = entries.len() - rows.len();
    if omitted > 0 {
        rows.push(format!(
            "- and {omitted} earlier ones: `memory` with `command=\"view\"` shows the current view"
        ));
    }
    rows.reverse();
    rows.join("\n")
}

#[cfg(test)]
mod tests {
    use caudra_providers::Message;
    use tempfile::TempDir;
    use test_case::test_case;

    use caudra_storage::memory_collections::DEFAULT_COLLECTION;
    use caudra_storage::memory_index::IndexRow;

    use super::*;
    use crate::memory::global::tests::{
        PRIVATE, PRIVATE_NAME, PRIVATE_TEXT, SHARED_NAME, adversarial,
    };
    use crate::memory::store::Source;

    const SCOPE: &str = "projects/test";
    const OWN: &str = "own-session";
    const OTHER: &str = "other-session";
    const BODY: &str = "# Heading\nbody\n";
    const FIRST: &str = "first";
    const SUMMARY: &str = "summary";
    const FIRST_GLOBAL: &str = "first-global.md";
    const LATER_GLOBAL: &str = "later-global.md";
    /// Notes of a line each that hold more than the view.
    const FOLDING_NOTES: usize = 70;
    const LINE_BODY_BYTES: usize = 480;
    const FIRST_TOPIC: &str = "first-topic";
    const LATER_TOPIC: &str = "later-topic";
    const INDEX_CUE: &str = "a task that needs the first note";
    const INDEXED_NOTE: &str = "note-0.md";

    struct Fixture {
        state: TempDir,
        project: TempDir,
        store: Arc<MemoryStore>,
    }

    fn fixture() -> Fixture {
        let state = TempDir::new().unwrap();
        let store = MemoryStore::open(
            &StateDir::from_path(state.path().to_path_buf()),
            SCOPE.to_owned(),
            Source::Local(state.path().join("memories")),
        )
        .unwrap();
        Fixture {
            state,
            project: TempDir::new().unwrap(),
            store: Arc::new(store),
        }
    }

    impl Fixture {
        fn state_dir(&self) -> StateDir {
            StateDir::from_path(self.state.path().to_path_buf())
        }

        fn global(&self) -> GlobalMemory {
            GlobalMemory::open(
                &self.state_dir(),
                &MemoryConfig::default(),
                self.project.path(),
            )
        }

        fn write(&self, name: &str, session: &str) {
            self.store
                .write(name, BODY, &EntryOrigin::Session(session.to_owned()))
                .unwrap();
        }
    }

    fn compacted() -> Option<ItemId> {
        let mut history = History::new(vec![Message::user(FIRST.into())]);
        let seam = history.item_at_message_boundary(1);
        history.replace_superseding(vec![Message::user(SUMMARY.into())], seam);
        compaction_key(history.active_items())
    }

    #[test]
    fn the_view_stays_while_sessions_write_notes() {
        let fixture = fixture();
        fixture.write("old.md", OTHER);
        let mut baseline = MemoryBaseline::adopt(
            Some(Arc::clone(&fixture.store)),
            GlobalMemory::default(),
            None,
            false,
        );
        let view = baseline.view().unwrap().to_owned();

        fixture.write("mine.md", OWN);
        fixture.write("theirs.md", OTHER);
        let notice = baseline.drift(None, Some(OWN), None).unwrap();

        assert_eq!(baseline.view(), Some(view.as_str()));
        assert!(notice.contains("- 2+1 note theirs.md: Heading"));
        assert!(!notice.contains("mine.md"));
        assert_eq!(baseline.drift(None, Some(OWN), Some(&notice)), Some(notice));
    }

    #[test]
    fn the_index_changes_only_when_the_view_is_taken_again() {
        let fixture = fixture();
        let body = format!("# Heading\n{}\n", "x".repeat(LINE_BODY_BYTES));
        for index in 0..FOLDING_NOTES {
            fixture
                .store
                .write(
                    &format!("note-{index}.md"),
                    &body,
                    &EntryOrigin::Session(OTHER.to_owned()),
                )
                .unwrap();
        }
        let index = |topic: &str| {
            let row = IndexRow {
                topic: topic.to_owned(),
                cue: INDEX_CUE.to_owned(),
                names: vec![INDEXED_NOTE.to_owned()],
            };
            let read = fixture.store.live_seqs().unwrap();
            fixture
                .store
                .journal()
                .replace_index(SCOPE, &[row], &read, None)
                .unwrap();
        };
        index(FIRST_TOPIC);
        let mut baseline = MemoryBaseline::adopt(
            Some(Arc::clone(&fixture.store)),
            GlobalMemory::default(),
            None,
            true,
        );
        let view = baseline.view().unwrap().to_owned();

        index(LATER_TOPIC);

        assert!(view.contains(FIRST_TOPIC));
        assert_eq!(baseline.drift(None, Some(OWN), None), None);
        assert_eq!(baseline.view(), Some(view.as_str()));
        baseline.drift(compacted(), Some(OWN), None);
        assert!(baseline.view().unwrap().contains(LATER_TOPIC));
    }

    #[test]
    fn own_notes_alone_need_no_reminder() {
        let fixture = fixture();
        let mut baseline = MemoryBaseline::adopt(
            Some(Arc::clone(&fixture.store)),
            GlobalMemory::default(),
            None,
            false,
        );

        fixture.write("mine.md", OWN);

        assert_eq!(baseline.drift(None, Some(OWN), None), None);
    }

    #[test]
    fn a_new_compaction_takes_the_view_again_and_withdraws_the_reminder() {
        let fixture = fixture();
        let mut baseline = MemoryBaseline::adopt(
            Some(Arc::clone(&fixture.store)),
            GlobalMemory::default(),
            None,
            false,
        );
        fixture.write("theirs.md", OTHER);
        let notice = baseline.drift(None, Some(OWN), None).unwrap();

        let key = compacted();
        let withdrawal = baseline.drift(key, Some(OWN), Some(&notice));

        assert!(key.is_some());
        assert_eq!(withdrawal.as_deref(), Some(MEMORY_REFRESHED_PROMPT));
        assert!(baseline.view().unwrap().contains("0+1|note theirs.md"));
        assert_eq!(
            baseline.drift(key, Some(OWN), Some(MEMORY_REFRESHED_PROMPT)),
            None
        );
    }

    #[test]
    fn without_a_store_there_is_no_view_or_reminder() {
        let mut baseline = MemoryBaseline::adopt(None, GlobalMemory::default(), None, false);

        assert_eq!(baseline.view(), None);
        assert_eq!(baseline.drift(compacted(), None, None), None);
    }

    #[test_case(3, 3, false ; "all_listed")]
    #[test_case(MAX_ROWS + 5, MAX_ROWS, true ; "newest_listed")]
    fn rows_are_capped(entries: usize, listed: usize, omitted: bool) {
        let fixture = fixture();
        let mut baseline = MemoryBaseline::adopt(
            Some(Arc::clone(&fixture.store)),
            GlobalMemory::default(),
            None,
            false,
        );
        for index in 0..entries {
            fixture.write(&format!("note-{index}.md"), OTHER);
        }

        let notice = baseline.drift(None, Some(OWN), None).unwrap();

        let rows: Vec<&str> = notice
            .lines()
            .filter(|line| line.starts_with("- "))
            .collect();
        assert_eq!(rows.len(), listed + usize::from(omitted));
        assert!(notice.contains(&format!("note-{}.md", entries - 1)));
        assert_eq!(notice.contains("earlier ones"), omitted);
    }

    #[test]
    fn a_collection_note_keeps_the_view_and_arrives_marked() {
        let fixture = fixture();
        let global = fixture.global();
        let target = global.target().unwrap().store.clone();
        target
            .write(FIRST_GLOBAL, BODY, &EntryOrigin::Session(OTHER.to_owned()))
            .unwrap();
        let mut baseline =
            MemoryBaseline::adopt(Some(Arc::clone(&fixture.store)), global, None, false);
        let view = baseline.view().unwrap().to_owned();

        target
            .write(LATER_GLOBAL, BODY, &EntryOrigin::Session(OTHER.to_owned()))
            .unwrap();
        let notice = baseline.drift(None, Some(OWN), None).unwrap();

        assert!(view.contains(FIRST_GLOBAL));
        assert_eq!(baseline.view(), Some(view.as_str()));
        assert!(notice.contains(&format!(
            "- {GLOBAL_ROW_PREFIX}{DEFAULT_COLLECTION}] 1+1 note {LATER_GLOBAL}: Heading"
        )));
        assert!(!notice.contains(&format!("note {FIRST_GLOBAL}")));
    }

    #[test]
    fn a_collection_the_project_cannot_see_never_reaches_the_view() {
        let fixture = fixture();
        fixture.write("project.md", OTHER);
        let global = adversarial(&fixture.state_dir(), fixture.project.path(), true);
        let mut baseline =
            MemoryBaseline::adopt(Some(Arc::clone(&fixture.store)), global, None, false);

        let private = MemoryStore::global(
            &fixture.state_dir(),
            &Collection::new(PRIVATE).unwrap(),
            None,
        )
        .unwrap();
        private
            .write(LATER_GLOBAL, BODY, &EntryOrigin::Session(OTHER.to_owned()))
            .unwrap();
        let notice = baseline.drift(None, Some(OWN), None);

        let view = baseline.view().unwrap();
        assert!(view.contains(SHARED_NAME));
        for leaked in [PRIVATE_NAME, PRIVATE_TEXT] {
            assert!(!view.contains(leaked), "{leaked}");
        }
        assert_eq!(notice, None);
    }
}
