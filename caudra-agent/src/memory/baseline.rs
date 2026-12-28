//! The memory view a session's system prompt carries, pinned.
//!
//! Notes change while a session runs, in this session and in others. Taking
//! the view again on every turn would re-cache the whole conversation each
//! time anyone saved a note, so the view stays put and what other sessions
//! wrote since arrives as a standing reminder. The view is taken again only
//! where the prompt is cold anyway: at runtime start, on a change of
//! directory, and when a new compaction summary heads the conversation.
//! Memory that leaves the session takes it again at once, and the prompt
//! with it, so its name and notes stop reaching the model.

use std::collections::HashMap;
use std::fmt::Write;
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use caudra_config::MemoryConfig;
use caudra_config::spaces::SpaceContext;
use caudra_providers::{HistoryItem, ItemId};
use caudra_storage::StateDir;
use caudra_storage::memory_collections::Collection;
use caudra_storage::memory_journal::{EntryMeta, EntryOrigin};
use tracing::warn;

use super::collections::Collections;
use super::store::{MemoryStore, leaf_kind};
use super::tree::{Block, Part};
use crate::agent::{History, last_announced};
use crate::prompt::{
    ENTRIES_SLOT, MEMORY_REFRESHED_PROMPT, MEMORY_UPDATED_MARKER, MEMORY_UPDATED_PROMPT,
};

const MAX_ROWS: usize = 20;
const MAX_ROWS_BYTES: usize = 4 * 1024;
const COLLECTION_ROW_PREFIX: &str = "[";

#[derive(Clone, Default)]
pub struct MemoryBaseline {
    collections: Collections,
    view: Option<String>,
    /// How many of the project's entries the view accounts for.
    through: u64,
    /// The same for each shared collection.
    shared_through: HashMap<Collection, u64>,
    key: Option<ItemId>,
    /// Whether the view opens with the project's topic index.
    index: bool,
}

impl MemoryBaseline {
    /// Takes the view as it is now, the project's lines headed by its topic
    /// index when `index`. Reads the disk and the database. The index
    /// changes only here, where the prompt is rebuilt anyway, and never in a
    /// reminder.
    pub fn adopt(collections: Collections, key: Option<ItemId>, index: bool) -> Self {
        let view = collections.view(index);
        Self {
            through: view.local.as_ref().map_or(0, Block::through),
            shared_through: view
                .sections
                .iter()
                .map(|section| (section.collection.clone(), section.through))
                .collect(),
            view: view.render(),
            collections,
            key,
            index,
        }
    }

    pub fn view(&self) -> Option<&str> {
        self.view.as_deref()
    }

    pub fn store(&self) -> Option<&Arc<MemoryStore>> {
        self.collections.local()
    }

    pub fn collections(&self) -> &Collections {
        &self.collections
    }

    /// The `# Memory updated` reminder this turn carries: the entries other
    /// sessions wrote since the view was taken, the withdrawal of an earlier
    /// reminder once the view covers it, or `None`. Follows [`Self::renew`]
    /// first. `announced` is the transcript's last memory reminder. Reads
    /// the disk and the database.
    pub fn drift(
        &mut self,
        key: Option<ItemId>,
        session: Option<&str>,
        announced: Option<&str>,
    ) -> Option<String> {
        self.renew(key);
        self.notice(session, announced)
    }

    /// Takes the view again, of the collections opened again, when `key`
    /// moved or the session may do something else with a collection, say
    /// none after its space lost it, so the prompt stops carrying its name
    /// and notes. Otherwise reconciles the notes. Whether the view was taken
    /// again.
    fn renew(&mut self, key: Option<ItemId>) -> bool {
        if key != self.key || self.collections.revisit() {
            *self = Self::adopt(mem::take(&mut self.collections).reopened(), key, self.index);
            return true;
        }
        for store in self.collections.stores() {
            if let Err(error) = store.reconcile() {
                warn!(scope = store.scope(), %error, "memory notes not reconciled");
            }
        }
        false
    }

    fn notice(&self, session: Option<&str>, announced: Option<&str>) -> Option<String> {
        self.view.as_ref()?;
        let mut foreign: Vec<(Option<&Collection>, EntryMeta)> = Vec::new();
        if let Some(store) = self.collections.local() {
            let entries = foreign_entries(store, self.through, session)?;
            foreign.extend(entries.into_iter().map(|meta| (None, meta)));
        }
        for shared in self.collections.shared() {
            let Some(through) = self.shared_through.get(&shared.collection) else {
                continue;
            };
            if !shared.store.available() {
                continue;
            }
            let entries = foreign_entries(&shared.store, *through, session).unwrap_or_default();
            foreign.extend(
                entries
                    .into_iter()
                    .map(|meta| (Some(&shared.collection), meta)),
            );
        }
        if foreign.is_empty() {
            return announced
                .is_some_and(|text| text != MEMORY_REFRESHED_PROMPT)
                .then(|| MEMORY_REFRESHED_PROMPT.to_owned());
        }
        Some(MEMORY_UPDATED_PROMPT.replace(ENTRIES_SLOT, &rows(&foreign)))
    }

    /// Opens the memory a runtime of `space` sees at `cwd` and takes its
    /// view, off the executor. A runtime without a state directory has none.
    pub async fn open(
        state: Option<StateDir>,
        cwd: PathBuf,
        config: &MemoryConfig,
        history: &History,
        space: &SpaceContext,
    ) -> Self {
        let key = compaction_key(history.active_items());
        let config = config.clone();
        let space = space.clone();
        smol::unblock(move || {
            let collections = state
                .map(|state| {
                    let local = open_store(&state, &cwd);
                    Collections::open(&state, &cwd, local, &space)
                })
                .unwrap_or_default();
            Self::adopt(collections, key, config.index)
        })
        .await
    }

    /// [`Self::drift`] for the turn about to run on `history`, off the
    /// executor, taking the view again of the collections opened again first
    /// when `retake`, for a turn whose request rebuilds the cached prefix
    /// anyway. A turn dropped while it runs keeps the baseline it had.
    pub async fn refresh(
        &mut self,
        history: &History,
        session: Option<&str>,
        retake: bool,
    ) -> Refreshed {
        let key = compaction_key(history.active_items());
        let announced =
            last_announced(history.as_slice(), &[MEMORY_UPDATED_MARKER]).map(str::to_owned);
        let session = session.map(str::to_owned);
        let mut next = self.clone();
        let (next, refreshed) = smol::unblock(move || {
            if retake {
                let index = next.index;
                next = Self::adopt(mem::take(&mut next.collections).reopened(), key, index);
            }
            let retaken = next.renew(key) || retake;
            let notice = next.notice(session.as_deref(), announced.as_deref());
            (next, Refreshed { notice, retaken })
        })
        .await;
        *self = next;
        refreshed
    }
}

/// What [`MemoryBaseline::refresh`] found for one turn.
pub struct Refreshed {
    /// The `# Memory updated` reminder the turn carries, if any.
    pub notice: Option<String>,
    /// Whether the view was taken again, which a cached prefix holding the
    /// old one must follow.
    pub retaken: bool,
}

/// The memory of the project at `cwd`, under the runtime's own state
/// directory so a test runtime never opens the user's. `None`, logged, when
/// it cannot be opened.
pub fn open_store(state: &StateDir, cwd: &Path) -> Option<Arc<MemoryStore>> {
    MemoryStore::for_cwd(state, cwd)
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
            let _ = write!(row, "{COLLECTION_ROW_PREFIX}{collection}] ");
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

    use std::fs;

    use caudra_storage::memory_collections::{
        CollectionDraft, CollectionPatch, CreatedBy, DEFAULT_COLLECTION,
    };
    use caudra_storage::memory_index::IndexRow;
    use caudra_storage::memory_journal::MemoryJournal;
    use caudra_storage::project_registry::DecidedBy;
    use caudra_storage::spaces::{Access, GENERAL, ItemKind};

    use super::*;
    use crate::memory::collections::tests::{
        PRIVATE, PRIVATE_NAME, PRIVATE_TEXT, SHARED_NAME, adversarial, everywhere_in,
    };
    use crate::memory::store::{Source, collection_dir};
    use crate::spaces::tests::Fixture as Spaces;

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
    const TEAM: &str = "team";
    const TEAM_DESCRIPTION: &str = "What the team agreed";
    const PROJECT_NOTE: &str = "project.md";
    const TEAM_ROW: &str = "- team (shared, 1 note)";

    struct Fixture {
        state: TempDir,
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
            store: Arc::new(store),
        }
    }

    impl Fixture {
        fn state_dir(&self) -> StateDir {
            StateDir::from_path(self.state.path().to_path_buf())
        }

        fn local(&self) -> Collections {
            Collections::local_only(Arc::clone(&self.store))
        }

        /// The project's store beside the shared collections it sees.
        fn with_shared(&self) -> Collections {
            Collections::open(
                &self.state_dir(),
                Path::new(SCOPE),
                Some(Arc::clone(&self.store)),
                &SpaceContext::detached(),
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
        let mut baseline = MemoryBaseline::adopt(fixture.local(), None, false);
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
        let mut baseline = MemoryBaseline::adopt(fixture.local(), None, true);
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
        let mut baseline = MemoryBaseline::adopt(fixture.local(), None, false);

        fixture.write("mine.md", OWN);

        assert_eq!(baseline.drift(None, Some(OWN), None), None);
    }

    #[test]
    fn a_new_compaction_takes_the_view_again_and_withdraws_the_reminder() {
        let fixture = fixture();
        let mut baseline = MemoryBaseline::adopt(fixture.local(), None, false);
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
        let mut baseline = MemoryBaseline::adopt(Collections::default(), None, false);

        assert_eq!(baseline.view(), None);
        assert_eq!(baseline.drift(compacted(), None, None), None);
    }

    #[test_case(3, 3, false ; "all_listed")]
    #[test_case(MAX_ROWS + 5, MAX_ROWS, true ; "newest_listed")]
    fn rows_are_capped(entries: usize, listed: usize, omitted: bool) {
        let fixture = fixture();
        let mut baseline = MemoryBaseline::adopt(fixture.local(), None, false);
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
        let collections = fixture.with_shared();
        let target = collections.shared().next().unwrap().store.clone();
        target
            .write(FIRST_GLOBAL, BODY, &EntryOrigin::Session(OTHER.to_owned()))
            .unwrap();
        let mut baseline = MemoryBaseline::adopt(collections, None, false);
        let view = baseline.view().unwrap().to_owned();

        target
            .write(LATER_GLOBAL, BODY, &EntryOrigin::Session(OTHER.to_owned()))
            .unwrap();
        let notice = baseline.drift(None, Some(OWN), None).unwrap();

        assert!(view.contains(FIRST_GLOBAL));
        assert_eq!(baseline.view(), Some(view.as_str()));
        assert!(notice.contains(&format!(
            "- {COLLECTION_ROW_PREFIX}{DEFAULT_COLLECTION}] 1+1 note {LATER_GLOBAL}: Heading"
        )));
        assert!(!notice.contains(&format!("note {FIRST_GLOBAL}")));
    }

    #[test]
    fn a_collection_the_project_cannot_see_never_reaches_the_view() {
        let fixture = fixture();
        fixture.write("project.md", OTHER);
        adversarial(&fixture.state_dir());
        let mut baseline = MemoryBaseline::adopt(fixture.with_shared(), None, false);

        let private =
            MemoryStore::global(&fixture.state_dir(), &Collection::new(PRIVATE).unwrap()).unwrap();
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

    #[test]
    fn a_collection_made_sensitive_leaves_a_running_session() {
        let fixture = fixture();
        let state = fixture.state_dir();
        let collection = Collection::new(TEAM).unwrap();
        let journal = MemoryJournal::open(&state).unwrap();
        let draft = CollectionDraft {
            description: TEAM_DESCRIPTION.to_owned(),
            belongs: TEAM_DESCRIPTION.to_owned(),
            everywhere: true,
            ..CollectionDraft::default()
        };
        let row = journal
            .collections()
            .create(&collection, &draft, CreatedBy::Operator, GENERAL)
            .unwrap();
        fs::create_dir_all(collection_dir(&state, &collection)).unwrap();
        let team = MemoryStore::global(&state, &collection).unwrap();
        let mut baseline = MemoryBaseline::adopt(fixture.with_shared(), None, false);
        let sees_team = |baseline: &MemoryBaseline| {
            baseline
                .collections()
                .shared()
                .any(|shared| shared.collection == collection)
        };
        assert!(sees_team(&baseline));
        assert!(baseline.view().unwrap().contains(TEAM_DESCRIPTION));
        let sensitive = CollectionPatch {
            sensitive: Some(true),
            ..CollectionPatch::default()
        };
        journal
            .collections()
            .update(&row.scope, row.revision, &sensitive, true)
            .unwrap();
        team.write(LATER_GLOBAL, BODY, &EntryOrigin::Session(OTHER.to_owned()))
            .unwrap();

        let notice = baseline.drift(None, Some(OWN), None);

        assert_eq!(notice, None);
        assert!(!sees_team(&baseline));
        assert!(!baseline.view().unwrap().contains(TEAM_DESCRIPTION));
        baseline.drift(compacted(), Some(OWN), None);
        assert!(!sees_team(&baseline));
        assert!(!baseline.view().unwrap().contains(LATER_GLOBAL));
    }

    #[test_case(ItemKind::Memory, None, SHARED_NAME ; "a_collection")]
    #[test_case(ItemKind::Project, None, PROJECT_NOTE ; "the_project")]
    #[test_case(ItemKind::Memory, Some(Access::Read), TEAM_ROW ; "use_to_read")]
    fn lost_access_reaches_the_next_turn(kind: ItemKind, left: Option<Access>, lost: &str) {
        let spaces = Spaces::new(DecidedBy::Operator);
        let write = |store: &MemoryStore, name| {
            store.write(name, BODY, &EntryOrigin::External).unwrap();
        };
        write(
            &everywhere_in(&spaces.state, TEAM, spaces.home),
            SHARED_NAME,
        );
        let local = open_store(&spaces.state, &spaces.cwd);
        write(local.as_ref().unwrap(), PROJECT_NOTE);
        let project = &*spaces.project.to_string();
        for (kind, item) in [(ItemKind::Memory, TEAM), (ItemKind::Project, project)] {
            spaces.share(kind, item, Some(Access::Use));
        }
        let borrower = spaces.context(spaces.other);
        let collections = Collections::open(&spaces.state, &spaces.cwd, local, &borrower);
        let mut baseline = MemoryBaseline::adopt(collections, None, false);
        assert!(baseline.view().unwrap().contains(lost));

        let item = if kind == ItemKind::Memory {
            TEAM
        } else {
            project
        };
        spaces.share(kind, item, left);
        baseline.drift(None, Some(OWN), None);

        assert!(!baseline.view().unwrap().contains(lost));
    }
}
