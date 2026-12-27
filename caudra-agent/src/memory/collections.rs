//! The memory collections a session sees, and the view of them its system
//! prompt carries.
//!
//! A session sees its project's own `local` collection, then the shared
//! ones [`visibility`] picks, and may write to those its space may change.
//! Notes it cannot see never reach its view, recall or reranker.

use std::collections::HashMap;
use std::fmt::Write;
use std::iter;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use caudra_config::spaces::{SpaceContext, SpaceView};
use caudra_storage::StateDir;
use caudra_storage::memory_collections::{
    Collection, CollectionMeta, LOCAL_COLLECTION, LOCAL_DESCRIPTION,
};
use caudra_storage::memory_journal::MemoryJournal;
use caudra_storage::projects::project_subdir;
use caudra_storage::spaces::{Access, ItemKind};
use tracing::warn;

use super::audience::Audience;
use super::store::{MemoryError, MemoryStore, local_id_of_scope};
use super::tree::{Block, VIEW};
use super::visibility::{self, RecordedProjects, local_access, session_resolver};
use crate::decisions::memory_placement::{Choice, Placement};
use crate::projects::{BoundFolders, ProjectsError, bound_folders};

/// What the agent calls its project's own collection.
pub const LOCAL: &str = LOCAL_COLLECTION;
/// Most bytes the catalog's rows take in the view.
pub const CATALOG: usize = 2 * 1024;
/// Fewest bytes of the view the local collection's lines keep.
pub const LOCAL_ROOM: usize = 20 * 1024;
/// Most bytes the shared collections' lines share in the view.
pub const SHARED_VIEW: usize = VIEW - CATALOG - LOCAL_ROOM;
const CATALOG_DOC: &str = include_str!("../prompts/memory_catalog.md");
const CATALOG_OPEN: &str = "<memory-collections>\n";
const CATALOG_CLOSE: &str = "</memory-collections>\n\n";
const SHARED_DOC: &str = include_str!("../prompts/memory_global.md");
const SECTION_OPEN: &str = "\n<memory collection=\"";
const SECTION_OPEN_END: &str = "\">\n";
const SECTION_CLOSE: &str = "</memory>\n";
const FOLDER_MISSING: &str =
    "(This collection's folder is missing, so its notes are left out until it returns.)\n";
const LOCAL_KIND: &str = "local";
const SHARED_KIND: &str = "shared";
const READ_ONLY: &str = ", read-only";
const ROW_PREFIX: &str = "- ";
const DESCRIPTION_SEPARATOR: &str = ": ";
const CLIPPED: &str = "…";
const OMITTED_PREFIX: &str = "- and ";
const OMITTED_SUFFIX: &str = " more collections";
/// Most bytes of note names and headings one shared collection lists for
/// a learner.
pub const NOTE_LIST: usize = 1024;
/// Most bytes one field of a row takes in the placement catalog.
const PLACEMENT_FIELD: usize = 400;
const SEEN_EVERYWHERE: &str = "seen everywhere";
const SENSITIVE: &str = "sensitive";
const MIRRORED: &str = "mirrored from a hub";
const BELONGS: &str = "belongs";
const EXCLUDES: &str = "excludes";
const NOTES: &str = "notes";
const NOTE_SEPARATOR: &str = "; ";

/// One visible shared collection and its store.
#[derive(Clone)]
pub struct SharedStore {
    pub collection: Collection,
    pub store: Arc<MemoryStore>,
}

#[derive(Clone)]
struct Visible {
    meta: CollectionMeta,
    access: Access,
    shared: SharedStore,
}

impl Visible {
    /// The collection `meta` describes, for a session `view` holds for, on
    /// the store `open` finds.
    fn new(
        view: &SpaceView,
        meta: CollectionMeta,
        open: impl FnOnce(&Collection) -> Option<Arc<MemoryStore>>,
    ) -> Option<Self> {
        let collection = Collection::from_scope(&meta.scope)?;
        Some(Self {
            access: view.access(ItemKind::Memory, collection.as_str())?,
            meta,
            shared: SharedStore {
                store: open(&collection)?,
                collection,
            },
        })
    }
}

/// Where a session that sees shared collections runs, and for which space.
#[derive(Clone)]
struct Seat {
    state: StateDir,
    cwd: PathBuf,
    space: SpaceContext,
}

impl Seat {
    /// What holds in the space now. `None` when that cannot be told, which
    /// hides every collection.
    fn view(&self) -> Option<Arc<SpaceView>> {
        self.space
            .current()
            .inspect_err(|error| warn!(%error, "no memory is visible"))
            .ok()
    }
}

/// The project's own memory, then the shared collections it sees in
/// visibility order, each with what its space may do with it. Holds no
/// shared collection for a remote session, which never reads them.
#[derive(Clone, Default)]
pub struct Collections {
    /// Kept while the session does not see it, for when it does again.
    local: Option<Arc<MemoryStore>>,
    /// What the session may do with `local`, `None` while it does not see it.
    access: Option<Access>,
    visible: Vec<Visible>,
    seat: Option<Seat>,
}

impl Collections {
    pub fn open_read_only(state: &StateDir, cwd: &Path, space: &SpaceContext) -> Self {
        Self::try_open_read_only(state, cwd, space).unwrap_or_default()
    }

    pub(crate) fn try_open_read_only(
        state: &StateDir,
        cwd: &Path,
        space: &SpaceContext,
    ) -> Result<Self, MemoryError> {
        let journal = Arc::new(Mutex::new(MemoryJournal::open_read_only(state)?));
        let read = |subdir: PathBuf| MemoryStore::read_only(state, subdir, Arc::clone(&journal));
        let local = read(project_subdir(cwd));
        let projects = RecordedProjects(&local);
        let (rows, reads) = rows_now(&local)?;
        let selected = visibility::select(&projects, cwd, space, rows, &reads);
        let Ok(view) = space.current() else {
            return Ok(Self::default());
        };
        let visible = selected
            .into_iter()
            .filter_map(|meta| Visible::new(&view, meta, |own| Some(read(own.subdir()))))
            .collect();
        let folders = || Ok(BoundFolders::read(&local.journal().project_registry())?);
        Ok(Self {
            access: notes_access(folders, cwd, Some(&local), space),
            local: Some(local),
            visible,
            seat: None,
        })
    }

    /// Only the project's own memory.
    #[cfg(test)]
    pub(crate) fn local_only(local: Arc<MemoryStore>) -> Self {
        Self {
            local: Some(local),
            access: Some(Access::Home),
            ..Self::default()
        }
    }

    /// `local`, then the shared collections, as a session of `space` at
    /// `cwd` sees them. A collection whose store cannot open is logged and
    /// left out.
    pub fn open(
        state: &StateDir,
        cwd: &Path,
        local: Option<Arc<MemoryStore>>,
        space: &SpaceContext,
    ) -> Self {
        let seat = Seat {
            state: state.clone(),
            cwd: cwd.to_path_buf(),
            space: space.clone(),
        };
        let store = |collection: &Collection| {
            MemoryStore::global(state, collection)
                .inspect_err(|error| warn!(%collection, %error, "memory collection unavailable"))
                .ok()
        };
        let selected = visibility::visible(state, cwd, space);
        let visible = seat.view().map_or_else(Vec::new, |view| {
            selected
                .into_iter()
                .filter_map(|meta| Visible::new(&view, meta, store))
                .collect()
        });
        Self {
            access: notes_access(|| bound_folders(state), cwd, local.as_ref(), space),
            local,
            visible,
            seat: Some(seat),
        }
    }

    /// Only the project's own memory, for a run that must not read what
    /// other projects share.
    pub fn without_shared(self) -> Self {
        Self {
            visible: Vec::new(),
            seat: None,
            ..self
        }
    }

    /// Only the collections that belong to the session's space, which are
    /// the ones its learner and dreamer work on.
    pub fn own(mut self) -> Self {
        self.access = self.access.filter(|access| *access == Access::Home);
        self.visible
            .retain(|visible| visible.access == Access::Home);
        self
    }

    /// These collections opened again, so one the session has come to see
    /// joins and one it no longer sees goes. Those opened without a space
    /// stay as they are.
    pub fn reopened(self) -> Self {
        match self.seat {
            Some(seat) => Self::open(&seat.state, &seat.cwd, self.local, &seat.space),
            None => self,
        }
    }

    /// Drops each collection the session no longer sees, as the rows and
    /// its space say now, say one made sensitive or no longer shared, and
    /// takes the rows of the rest and what the session may do with each.
    /// Never adds a shared one: that waits for [`Self::reopened`]. Reads the
    /// database. Whether the session may do anything else than before.
    pub fn revisit(&mut self) -> bool {
        let Some(seat) = &self.seat else {
            return false;
        };
        let before = self.accesses();
        let folders = || bound_folders(&seat.state);
        self.access = notes_access(folders, &seat.cwd, self.local.as_ref(), &seat.space);
        let resolver = session_resolver(&seat.state);
        let selected = self.visible.first().map_or_else(Vec::new, |first| {
            rows_now(&first.shared.store)
                .map(|(rows, reads)| {
                    visibility::select(&*resolver, &seat.cwd, &seat.space, rows, &reads)
                })
                .unwrap_or_else(|error| {
                    warn!(%error, "memory collections unreadable, every shared one is left out");
                    Vec::new()
                })
        });
        let view = seat.view();
        self.visible.retain_mut(|visible| {
            let meta = selected
                .iter()
                .find(|meta| meta.scope == visible.meta.scope);
            let access = view
                .as_ref()
                .and_then(|view| view.access(ItemKind::Memory, visible.shared.collection.as_str()));
            match meta.zip(access) {
                Some((meta, access)) => {
                    visible.meta = meta.clone();
                    visible.access = access;
                    true
                }
                None => false,
            }
        });
        self.accesses() != before
    }

    /// What the session may do with the project's memory, then with each
    /// visible shared collection.
    fn accesses(&self) -> Vec<Option<Access>> {
        iter::once(self.access)
            .chain(self.visible.iter().map(|visible| Some(visible.access)))
            .collect()
    }

    /// The folder of the project's notes, and what the session may do there.
    pub fn local_folder(&self) -> Option<(PathBuf, Access)> {
        Some((self.local()?.source().dir(), self.access?))
    }

    /// The same for each visible shared collection.
    pub fn shared_folders(&self) -> impl Iterator<Item = (PathBuf, Access)> {
        self.visible
            .iter()
            .map(|visible| (visible.shared.store.source().dir(), visible.access))
    }

    /// The collection a call names `name`, and what the session may do with
    /// it. `None` when it sees none of that name.
    pub fn named(&self, name: &str) -> Option<(&Arc<MemoryStore>, Access)> {
        if name == LOCAL {
            return self.local().zip(self.access);
        }
        self.visible
            .iter()
            .find(|visible| visible.shared.collection.as_str() == name)
            .map(|visible| (&visible.shared.store, visible.access))
    }

    /// The names of the visible collections, `local` first.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.local()
            .map(|_| LOCAL)
            .into_iter()
            .chain(self.shared().map(|shared| shared.collection.as_str()))
    }

    /// The project's own memory, while the session sees it.
    pub fn local(&self) -> Option<&Arc<MemoryStore>> {
        self.local.as_ref().filter(|_| self.access.is_some())
    }

    /// Every visible shared collection, in visibility order.
    pub fn shared(&self) -> impl Iterator<Item = &SharedStore> {
        self.visible.iter().map(|visible| &visible.shared)
    }

    /// Every visible shared collection with its row, in visibility order.
    pub fn shared_rows(&self) -> impl Iterator<Item = (&CollectionMeta, &SharedStore)> {
        self.visible
            .iter()
            .map(|visible| (&visible.meta, &visible.shared))
    }

    /// The project's store, then each shared collection's.
    pub fn stores(&self) -> impl Iterator<Item = &Arc<MemoryStore>> {
        self.local()
            .into_iter()
            .chain(self.shared().map(|shared| &shared.store))
    }

    /// The project's store, then each shared one whose folder is not
    /// missing, with its collection: what a search, a duplicate check and a
    /// recall read.
    pub fn tagged(&self) -> impl Iterator<Item = (Option<&Collection>, &Arc<MemoryStore>)> {
        let shared = self.shared().filter(|shared| shared.store.available());
        self.local()
            .into_iter()
            .map(|store| (None, store))
            .chain(shared.map(|shared| (Some(&shared.collection), &shared.store)))
    }

    /// Each collection the session may write a note to, local first, as its
    /// metadata describes it. Reads the database.
    pub fn choices(&self) -> Vec<Choice> {
        let writable = |access: Access| access != Access::Read;
        let local = self.local().filter(|_| self.access.is_some_and(writable));
        let local = local.into_iter().map(|store| {
            let (description, belongs, excludes) = local_meta(store)
                .map(|meta| (meta.description, meta.belongs, meta.excludes))
                .unwrap_or_default();
            Choice {
                placement: Placement::Local,
                description,
                belongs,
                excludes,
            }
        });
        let shared = self
            .visible
            .iter()
            .filter(|visible| writable(visible.access));
        let shared = shared.map(|visible| Choice {
            placement: Placement::Collection(visible.shared.collection.clone()),
            description: visible.meta.description.clone(),
            belongs: visible.meta.belongs.clone(),
            excludes: visible.meta.excludes.clone(),
        });
        local.chain(shared).collect()
    }

    /// One row per collection, local first, within `cap` bytes: its name,
    /// kind, whether the session may only read it, live notes and the first
    /// line of its description. Descriptions share the room; rows past it
    /// are counted instead. Reads the database.
    pub fn catalog(&self, cap: usize) -> Vec<String> {
        let row = |name: &str, kind, access, store, description: &str| {
            let limit = if access == Some(Access::Read) {
                READ_ONLY
            } else {
                ""
            };
            (
                format!("{ROW_PREFIX}{name} ({kind}{limit}, {})", note_count(store)),
                description.lines().next().unwrap_or_default().to_owned(),
            )
        };
        let local = self.local().map(|store| {
            let meta = local_meta(store);
            let description = meta
                .as_ref()
                .map_or(LOCAL_DESCRIPTION, |meta| &meta.description);
            row(LOCAL, LOCAL_KIND, self.access, store, description)
        });
        let shared = self.visible.iter().map(|visible| {
            row(
                visible.shared.collection.as_str(),
                SHARED_KIND,
                Some(visible.access),
                &visible.shared.store,
                &visible.meta.description,
            )
        });
        fit(local.into_iter().chain(shared).collect(), cap)
    }

    /// One entry per collection a learner or dreamer may place notes in,
    /// local first: its name, kind, whom it shows to, whether it is
    /// sensitive or mirrored from a hub, its live notes, and what its row
    /// says belongs in it and stays out. With `notes`, a shared one also
    /// lists its notes' names and headings within [`NOTE_LIST`] bytes.
    /// Reads the database.
    pub fn placement(&self, notes: bool) -> String {
        let mut out = String::new();
        if let Some(store) = self.local() {
            let meta = local_meta(store);
            let description = meta
                .as_ref()
                .map_or(LOCAL_DESCRIPTION, |meta| meta.description.as_str());
            let _ = writeln!(
                out,
                "- `{LOCAL}` ({LOCAL_KIND}, {}): {}",
                note_count(store),
                one_line(description)
            );
            if let Some(meta) = &meta {
                rules(&mut out, meta);
            }
        }
        let audience = self
            .seat
            .as_ref()
            .map(|seat| Audience::read(&seat.state, &seat.cwd, &seat.space))
            .unwrap_or_default();
        for visible in &self.visible {
            let (meta, store) = (&visible.meta, &visible.shared.store);
            let mut traits = vec![SHARED_KIND.to_owned()];
            traits.push(if meta.everywhere {
                SEEN_EVERYWHERE.to_owned()
            } else {
                format!("seen by {}", audience.targets(&meta.targets))
            });
            if let Ok(members) = store
                .journal()
                .sync_members(visible.shared.collection.as_str())
                && !members.is_empty()
            {
                traits.push(audience.members(members.iter().map(String::as_str)));
            }
            if meta.sensitive {
                traits.push(SENSITIVE.to_owned());
            }
            if store
                .journal()
                .mirrors(visible.shared.collection.as_str())
                .unwrap_or(true)
            {
                traits.push(MIRRORED.to_owned());
            }
            traits.push(note_count(store));
            let _ = writeln!(
                out,
                "- `{}` ({}): {}",
                visible.shared.collection,
                traits.join(", "),
                one_line(&meta.description)
            );
            rules(&mut out, meta);
            if notes {
                note_list(&mut out, store);
            }
        }
        out
    }

    /// Bytes of the view the project's lines get once the catalog and the
    /// shared collections took theirs. Reads the disk and the database.
    pub fn local_room(&self) -> usize {
        let (catalog, sections) = self.shared_part();
        local_room(&catalog, &sections)
    }

    /// The view as it is now: the catalog, the project's lines in at least
    /// [`LOCAL_ROOM`] bytes, headed by its topic index when `index`, then each
    /// shared collection's in the room left, nearest first. A collection's
    /// unused room goes to the next one, and the last one's to the project.
    /// Reconciles first. Reads the disk and the database.
    pub fn view(&self, index: bool) -> View {
        let (catalog, sections) = self.shared_part();
        let room = local_room(&catalog, &sections);
        let local = self.local().and_then(|store| {
            match index {
                true => store.view_indexed(room),
                false => store.view_within(room),
            }
            .inspect_err(|error| warn!(scope = store.scope(), %error, "memory view unavailable"))
            .ok()
        });
        View {
            catalog,
            local,
            sections,
        }
    }

    fn shared_part(&self) -> (Vec<String>, Vec<Section>) {
        for store in self.stores() {
            if let Err(error) = store.reconcile() {
                warn!(scope = store.scope(), %error, "memory notes not reconciled");
            }
        }
        if self.visible.is_empty() {
            return (Vec::new(), Vec::new());
        }
        let catalog = self.catalog(CATALOG);
        let mut room = VIEW - rows_size(&catalog) - LOCAL_ROOM;
        let count = self.visible.len();
        let sections = self
            .visible
            .iter()
            .enumerate()
            .map(|(at, visible)| {
                let section = section(&visible.shared, room / (count - at));
                room -= section.size();
                section
            })
            .collect();
        (catalog, sections)
    }
}

/// What a session of `space` at `cwd` may do with the notes in `local`.
fn notes_access(
    folders: impl FnOnce() -> Result<BoundFolders, ProjectsError>,
    cwd: &Path,
    local: Option<&Arc<MemoryStore>>,
    space: &SpaceContext,
) -> Option<Access> {
    local_access(folders, cwd, local_id_of_scope(local?.scope())?, space)
}

/// Every shared row and when each collection's notes were last read.
fn rows_now(
    store: &MemoryStore,
) -> Result<(Vec<CollectionMeta>, HashMap<String, i64>), MemoryError> {
    let journal = store.journal();
    Ok((journal.collections().list_shared()?, journal.last_reads()?))
}

/// The project's own row, `None` before anyone described it or when it is
/// unreadable.
fn local_meta(store: &MemoryStore) -> Option<CollectionMeta> {
    store
        .journal()
        .collections()
        .get(store.scope())
        .ok()
        .flatten()
}

/// How many live notes `store` holds, as a row says it.
fn note_count(store: &MemoryStore) -> String {
    let notes = store
        .journal()
        .live_count(store.scope())
        .inspect_err(|error| warn!(scope = store.scope(), %error, "memory notes uncounted"))
        .unwrap_or_default();
    let noun = if notes == 1 { "note" } else { "notes" };
    format!("{notes} {noun}")
}

/// `text` as one line of at most [`PLACEMENT_FIELD`] bytes.
pub(super) fn one_line(text: &str) -> String {
    clip(
        &text.split_whitespace().collect::<Vec<_>>().join(" "),
        PLACEMENT_FIELD,
    )
}

/// What `meta` says belongs in its collection and stays out, a line each.
fn rules(out: &mut String, meta: &CollectionMeta) {
    for (label, text) in [(BELONGS, &meta.belongs), (EXCLUDES, &meta.excludes)] {
        if !text.trim().is_empty() {
            let _ = writeln!(out, "  {label}: {}", one_line(text));
        }
    }
}

/// The names and headings of `store`'s live notes, as many as
/// [`NOTE_LIST`] bytes hold.
fn note_list(out: &mut String, store: &MemoryStore) {
    let entries = store
        .current()
        .inspect_err(|error| warn!(scope = store.scope(), %error, "memory notes unlisted"))
        .unwrap_or_default();
    if entries.is_empty() {
        return;
    }
    let mut listed = String::new();
    let mut left = entries.len();
    for entry in &entries {
        let item = format!("`{}` {}", entry.meta.name, one_line(&entry.meta.heading));
        if listed.len() + item.len() + NOTE_SEPARATOR.len() > NOTE_LIST {
            break;
        }
        if !listed.is_empty() {
            listed.push_str(NOTE_SEPARATOR);
        }
        listed.push_str(item.trim_end());
        left -= 1;
    }
    let _ = write!(out, "  {NOTES}: {listed}");
    if left > 0 {
        let _ = write!(out, "{NOTE_SEPARATOR}{left} more");
    }
    out.push('\n');
}

/// A shared collection's lines within `room`, none when they cannot fit.
fn section(shared: &SharedStore, room: usize) -> Section {
    let store = &shared.store;
    let collection = shared.collection.clone();
    if !store.available() {
        return Section {
            collection,
            block: None,
            through: store.journal().len(store.scope()).unwrap_or_default(),
        };
    }
    let mut block = store
        .view_within(room)
        .inspect_err(|error| warn!(scope = store.scope(), %error, "memory view unavailable"))
        .unwrap_or_default();
    let through = block.through();
    if block.size() > room {
        block = Block::default();
    }
    Section {
        collection,
        block: Some(block),
        through,
    }
}

fn local_room(catalog: &[String], sections: &[Section]) -> usize {
    VIEW - rows_size(catalog) - sections.iter().map(Section::size).sum::<usize>()
}

fn rows_size(rows: &[String]) -> usize {
    rows.iter().map(|row| row.len() + 1).sum()
}

/// Each row's head and as much of its description as its share of `cap`
/// holds, a share a shorter row leaves going to the rows after it. Rows
/// whose head alone no longer fits are counted in a last row instead.
fn fit(rows: Vec<(String, String)>, cap: usize) -> Vec<String> {
    let count = rows.len();
    let mut room = cap;
    let mut fitted: Vec<String> = Vec::with_capacity(count);
    for (at, (head, description)) in rows.into_iter().enumerate() {
        let share = room / (count - at);
        let mut row = head;
        let left = share.saturating_sub(row.len() + DESCRIPTION_SEPARATOR.len() + 1);
        if !description.is_empty() && left > CLIPPED.len() {
            row.push_str(DESCRIPTION_SEPARATOR);
            row.push_str(&clip(&description, left));
        }
        if row.len() + 1 > room {
            break;
        }
        room -= row.len() + 1;
        fitted.push(row);
    }
    let mut omitted = count - fitted.len();
    if omitted == 0 {
        return fitted;
    }
    let mut last = omitted_row(omitted);
    while last.len() + 1 > room {
        let Some(dropped) = fitted.pop() else {
            return fitted;
        };
        room += dropped.len() + 1;
        omitted += 1;
        last = omitted_row(omitted);
    }
    fitted.push(last);
    fitted
}

fn omitted_row(omitted: usize) -> String {
    format!("{OMITTED_PREFIX}{omitted}{OMITTED_SUFFIX}")
}

/// `text` within `max` bytes, marked where it was cut.
fn clip(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let end = text.floor_char_boundary(max - CLIPPED.len());
    format!("{}{CLIPPED}", text[..end].trim_end())
}

/// The view a session's system prompt carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    /// The catalog's rows; none while no shared collection is visible.
    pub catalog: Vec<String>,
    /// The project's lines; `None` while the session does not see them.
    pub local: Option<Block>,
    /// Each shared collection's part, in visibility order.
    pub sections: Vec<Section>,
}

impl View {
    /// The catalog, the project's block, which stays empty for a session
    /// that sees shared collections alone, and the shared part. `None` when
    /// it sees no collection.
    pub fn render(&self) -> Option<String> {
        if self.local.is_none() && self.catalog.is_empty() {
            return None;
        }
        let mut out = String::new();
        if !self.catalog.is_empty() {
            out.push_str(CATALOG_DOC);
            out.push_str(CATALOG_OPEN);
            for row in &self.catalog {
                out.push_str(row);
                out.push('\n');
            }
            out.push_str(CATALOG_CLOSE);
        }
        let empty = Block::default();
        out.push_str(&self.local.as_ref().unwrap_or(&empty).render());
        out.extend(render_sections(&self.sections));
        Some(out)
    }
}

/// A visible shared collection's part of the view: its lines, or `None`
/// while its folder is missing.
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

    fn size(&self) -> usize {
        self.block.as_ref().map_or(0, Block::size)
    }
}

/// The shared part of the view, after the project's block: one section per
/// collection holding notes or missing its folder. `None` when no section
/// would show.
fn render_sections(sections: &[Section]) -> Option<String> {
    let shown: Vec<&Section> = sections.iter().filter(|section| section.shown()).collect();
    if shown.is_empty() {
        return None;
    }
    let mut out = SHARED_DOC.to_owned();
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

/// Where the whole memory view sits in a system prompt: the catalog before
/// the project's block, the block, and the shared part after it.
pub fn view_range(system: &str) -> Option<Range<usize>> {
    let block = Block::range(system)?;
    let start = system[..block.start]
        .rfind(CATALOG_DOC)
        .filter(|start| system[*start..block.start].ends_with(CATALOG_CLOSE))
        .unwrap_or(block.start);
    Some(start..block.end + extent(&system[block.end..]))
}

/// Bytes a rendered shared part takes at the start of `text`; 0 when none
/// starts there.
fn extent(text: &str) -> usize {
    if !text.starts_with(SHARED_DOC) {
        return 0;
    }
    let mut end = SHARED_DOC.len();
    while text[end..].starts_with(SECTION_OPEN) {
        let Some(close) = text[end..].find(SECTION_CLOSE) else {
            break;
        };
        end += close + SECTION_CLOSE.len();
    }
    end
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;

    use caudra_storage::id::SpaceId;
    use caudra_storage::memory_collections::{
        CollectionDraft, CreatedBy, DEFAULT_COLLECTION, DEFAULT_DESCRIPTION,
    };
    use caudra_storage::memory_journal::{EntryOrigin, MemoryJournal};
    use caudra_storage::project_identity::{ProjectId, Target};
    use caudra_storage::project_registry::DecidedBy;
    use caudra_storage::sessions::SessionDatabase;
    use caudra_storage::spaces::GENERAL;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::memory::store::{Source, collection_dir};
    use crate::projects;
    use crate::spaces::tests::{Fixture, space};
    use crate::worktree::git::fixture::{Repository, git};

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
    const TEAM: &str = "team";
    const LOCAL_SCOPE: &str = "projects/test";
    const CWD: &str = "/checkout";
    const ROW_HEAD: &str = "- name (shared, 3 notes)";
    const LONG_DESCRIPTION_BYTES: usize = 400;
    const MANY_ROWS: usize = 40;
    const OPENED_EVERYWHERE: &str = "a project must open every collection seen everywhere \
         by name, and a folder without a row as one";

    /// Creates `name` in `owner`, whose projects all see it.
    pub(crate) fn everywhere_in(state: &StateDir, name: &str, owner: SpaceId) -> Arc<MemoryStore> {
        let draft = CollectionDraft {
            everywhere: true,
            ..CollectionDraft::default()
        };
        create_in(state, name, owner, &draft)
    }

    /// Creates `name` in `owner`, which shows in `projects` alone.
    pub(crate) fn shown_in(state: &StateDir, name: &str, owner: SpaceId, projects: &[ProjectId]) {
        let targets = projects.iter().map(|project| Target {
            project: *project,
            subpath: None,
        });
        let draft = CollectionDraft {
            targets: targets.collect(),
            ..CollectionDraft::default()
        };
        create_in(state, name, owner, &draft);
    }

    fn create_in(
        state: &StateDir,
        name: &str,
        owner: SpaceId,
        draft: &CollectionDraft,
    ) -> Arc<MemoryStore> {
        let collection = Collection::new(name).unwrap();
        MemoryJournal::open(state)
            .unwrap()
            .collections()
            .create(&collection, draft, CreatedBy::Operator, owner)
            .unwrap();
        fs::create_dir_all(collection_dir(state, &collection)).unwrap();
        MemoryStore::global(state, &collection).unwrap()
    }

    /// Gives `name` a row that no project sees.
    fn hidden(state: &StateDir, name: &str) {
        MemoryJournal::open(state)
            .unwrap()
            .collections()
            .create(
                &Collection::new(name).unwrap(),
                &CollectionDraft::default(),
                CreatedBy::Operator,
                GENERAL,
            )
            .unwrap();
    }

    fn write_note(store: &MemoryStore, name: &str) {
        store
            .write(name, NOTE_BODY, &EntryOrigin::External)
            .unwrap();
    }

    pub(crate) fn open(state: &StateDir) -> Collections {
        Collections::open(state, Path::new(CWD), None, &SpaceContext::detached())
    }

    fn local_store(state: &StateDir, dir: &Path) -> Arc<MemoryStore> {
        Arc::new(
            MemoryStore::open(
                state,
                LOCAL_SCOPE.to_owned(),
                Source::Local(dir.join(LOCAL_SCOPE)),
            )
            .unwrap(),
        )
    }

    pub(crate) fn open_with(state: &StateDir, local: Arc<MemoryStore>) -> Collections {
        Collections::open(
            state,
            Path::new(CWD),
            Some(local),
            &SpaceContext::detached(),
        )
    }

    /// Release notes in the collection a project sees, and in one it does
    /// not, whose note must never reach it.
    pub(crate) fn adversarial(state: &StateDir) -> Collections {
        hidden(state, PRIVATE);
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
        open(state)
    }

    fn names(collections: &Collections) -> Vec<&str> {
        collections
            .shared()
            .map(|shared| shared.collection.as_str())
            .collect()
    }

    fn state() -> (TempDir, StateDir) {
        let dir = TempDir::new().unwrap();
        let state = StateDir::from_path(dir.path().to_path_buf());
        (dir, state)
    }

    #[test]
    fn a_project_opens_only_the_fallback() {
        let (_dir, state) = state();

        let collections = open(&state);

        assert_eq!(names(&collections), [DEFAULT_COLLECTION]);
    }

    #[test_case(true ; "local_only")]
    #[test_case(false ; "visible_shared_collections")]
    fn incognito_reads_the_journal_without_reconciling_or_registering_folders(local_only: bool) {
        let (dir, state) = state();
        let cwd = dir.path();
        let store = MemoryStore::for_cwd(&state, cwd).unwrap();
        write_note(&store, LAST_NOTE);
        fs::write(store.source().dir().join(LAST_NOTE), PRIVATE_TEXT).unwrap();
        let team = Collection::new(TEAM).unwrap();
        let shared = MemoryStore::global(&state, &team).unwrap();
        write_note(&shared, SHARED_NAME);
        fs::create_dir_all(collection_dir(&state, &Collection::new(WORK).unwrap())).unwrap();
        let mut snapshot = Collections::open_read_only(&state, cwd, &SpaceContext::detached());
        if local_only {
            snapshot = snapshot.without_shared();
        }
        let rendered = snapshot.view(false).render().unwrap();
        assert!(rendered.contains(LAST_NOTE));
        assert!(!rendered.contains(PRIVATE_TEXT));
        assert_eq!(rendered.contains(SHARED_NAME), !local_only);
        assert_eq!(store.journal().len(store.scope()).unwrap(), 1);
        assert_eq!(
            store.journal().collections().list_shared().unwrap().len(),
            1
        );
    }

    #[test]
    fn a_project_opens_every_collection_seen_everywhere() {
        let (_dir, state) = state();
        hidden(&state, PRIVATE);
        for name in [WORK, PRIVATE, TEAM] {
            fs::create_dir_all(collection_dir(&state, &Collection::new(name).unwrap())).unwrap();
        }
        MemoryJournal::open(&state)
            .unwrap()
            .collections()
            .ensure_shared(&Collection::new(TEAM).unwrap(), CreatedBy::System, None)
            .unwrap();

        let collections = open(&state);

        assert_eq!(
            names(&collections),
            [DEFAULT_COLLECTION, TEAM, WORK],
            "{OPENED_EVERYWHERE}"
        );
    }

    #[test]
    fn a_collection_this_machine_stopped_using_leaves_its_sessions() {
        let (_dir, state) = state();
        let journal = MemoryJournal::open(&state).unwrap();
        let team = Collection::new(TEAM).unwrap();
        journal
            .collections()
            .ensure_shared(&team, CreatedBy::System, None)
            .unwrap();
        let mut revisited = open(&state);
        assert_eq!(names(&revisited), [DEFAULT_COLLECTION, TEAM]);

        journal
            .collections()
            .set_used_here(&team.scope(), false)
            .unwrap();
        let dropped = revisited.revisit();

        assert!(dropped);
        assert!(!revisited.revisit());
        assert_eq!(names(&open(&state)), [DEFAULT_COLLECTION]);
        assert_eq!(names(&revisited), [DEFAULT_COLLECTION]);
    }

    #[test]
    fn the_catalog_lists_local_first_with_its_description() {
        let (dir, state) = state();
        let local = local_store(&state, dir.path());
        write_note(&local, LAST_NOTE);
        let collections = open_with(&state, local);

        let catalog = collections.catalog(CATALOG);

        assert_eq!(
            catalog,
            [
                format!("- {LOCAL} (local, 1 note): {LOCAL_DESCRIPTION}"),
                format!("- {DEFAULT_COLLECTION} (shared, 0 notes): {DEFAULT_DESCRIPTION}"),
            ]
        );
    }

    #[test_case(1, true ; "one_row_keeps_a_clipped_description")]
    #[test_case(MANY_ROWS, false ; "rows_past_the_cap_are_counted")]
    fn catalog_rows_fit_the_cap(count: usize, whole_rows: bool) {
        let rows = vec![(ROW_HEAD.to_owned(), "x".repeat(LONG_DESCRIPTION_BYTES)); count];
        let cap = LONG_DESCRIPTION_BYTES;

        let fitted = fit(rows, cap);

        assert!(rows_size(&fitted) <= cap);
        assert_eq!(fitted.len() == count, whole_rows);
        assert!(fitted[0].starts_with(ROW_HEAD));
        match whole_rows {
            true => assert!(fitted[0].ends_with(CLIPPED)),
            false => {
                let omitted = count - (fitted.len() - 1);
                assert_eq!(fitted.last().unwrap(), &omitted_row(omitted));
            }
        }
    }

    #[test]
    fn shared_collections_split_the_room_and_return_what_they_leave() {
        let (dir, state) = state();
        let local = local_store(&state, dir.path());
        write_note(&local, LAST_NOTE);
        let [work, team] = [WORK, TEAM].map(|name| {
            let collection = Collection::new(name).unwrap();
            fs::create_dir_all(collection_dir(&state, &collection)).unwrap();
            MemoryStore::global(&state, &collection).unwrap()
        });
        for index in 0..NOTES_PAST_THE_ROOM {
            write_note(&work, &format!("note-{index}.md"));
        }
        write_note(&team, LAST_NOTE);
        let collections = open_with(&state, local);

        let view = collections.view(false);

        let catalog = rows_size(&view.catalog);
        let sizes: Vec<usize> = view.sections.iter().map(Section::size).collect();
        let shared: usize = sizes.iter().sum();
        let room = collections.local_room();
        assert!(catalog <= CATALOG);
        assert!(shared <= SHARED_VIEW);
        assert_eq!(room, VIEW - catalog - shared);
        assert!(room >= LOCAL_ROOM);
        assert!(view.local.as_ref().unwrap().size() <= room);
        assert_eq!(
            names(&collections),
            [DEFAULT_COLLECTION, TEAM, WORK],
            "{OPENED_EVERYWHERE}"
        );
        assert_eq!(sizes[0], 0);
        assert!(sizes[2] > sizes[1]);
        assert!(sizes[2] > SHARED_VIEW / 3);
    }

    #[test]
    fn the_whole_view_renders_and_is_found_again() {
        let (dir, state) = state();
        let collections = open_with(&state, local_store(&state, dir.path()));
        write_note(&collections.shared().next().unwrap().store, LAST_NOTE);
        let rendered = collections.view(false).render().unwrap();
        let system = format!("{BEFORE}{rendered}{AFTER}");

        let range = view_range(&system).unwrap();

        assert_eq!(&system[range.clone()], rendered);
        assert!(rendered.starts_with(CATALOG_DOC));
        assert!(rendered.contains(LAST_NOTE));
        assert_eq!(&system[..range.start], BEFORE);
        assert_eq!(&system[range.end..], AFTER);
    }

    #[test]
    fn a_missing_folder_shows_a_status_line_instead_of_notes() {
        let (dir, state) = state();
        let collections = open_with(&state, local_store(&state, dir.path()));
        let shared = collections.shared().next().unwrap();
        write_note(&shared.store, LAST_NOTE);
        fs::remove_dir_all(collection_dir(&state, &shared.collection)).unwrap();

        let view = collections.view(false);
        let rendered = view.render().unwrap();

        assert!(rendered.contains(FOLDER_MISSING));
        assert!(!rendered.contains(LAST_NOTE));
        assert_eq!(view.sections[0].through, 1);
    }

    #[test]
    fn collections_without_notes_show_in_the_catalog_alone() {
        let (dir, state) = state();
        let collections = open_with(&state, local_store(&state, dir.path()));

        let rendered = collections.view(false).render().unwrap();

        assert!(rendered.contains(DEFAULT_COLLECTION));
        assert!(!rendered.contains(SHARED_DOC));
    }

    #[test]
    fn shared_memory_renders_without_local_notes() {
        let (dir, state) = state();
        let owner = space(&state, WORK);
        write_note(&everywhere_in(&state, TEAM, owner), SHARED_NAME);
        let local = local_store(&state, dir.path());
        write_note(&local, LAST_NOTE);
        let space = SpaceContext::enter(&state, None, owner).unwrap();
        let collections = Collections::open(&state, Path::new(CWD), Some(local), &space);

        let rendered = collections.view(false).render().unwrap();

        assert!(rendered.contains(SHARED_NAME));
        assert!(!rendered.contains(LAST_NOTE));
        assert_eq!(view_range(&rendered), Some(0..rendered.len()));
        assert_eq!(collections.names().collect::<Vec<_>>(), [TEAM]);
    }

    #[test]
    fn notes_of_a_folder_stay_with_general_when_a_repository_claims_it() {
        let spaces = Fixture::new(DecidedBy::Operator);
        let repository = Repository::new();
        let (state, main) = (&spaces.state, &repository.root);
        projects::bind(state, main, spaces.project, DecidedBy::Operator).unwrap();
        let folder = repository.sibling(WORK);
        fs::create_dir(&folder).unwrap();
        let notes = MemoryStore::for_cwd(state, &folder).unwrap();
        let mut sessions = [GENERAL, spaces.home].map(|space| {
            let space = spaces.context(space);
            Collections::open(state, &folder, Some(Arc::clone(&notes)), &space)
        });
        let mut opened = || {
            sessions.each_mut().map(|collections| {
                collections.revisit();
                collections.local().is_some()
            })
        };
        assert_eq!(opened(), [true, false]);

        let claimed = folder.to_str().unwrap();
        git(main, &["worktree", "add", "--quiet", "--detach", claimed]);

        assert_eq!(opened(), [true, false]);
    }

    #[test_case(Access::Home, "", true, true ; "its_own")]
    #[test_case(Access::Use, "", true, false ; "one_shared_for_use")]
    #[test_case(Access::Read, READ_ONLY, false, false ; "one_shared_to_read")]
    fn a_session_changes_and_learns_from_what_its_space_may(
        access: Access,
        marked: &str,
        written: bool,
        own: bool,
    ) {
        let (_dir, state) = state();
        let [owner, reader] = [WORK, PRIVATE].map(|name| space(&state, name));
        everywhere_in(&state, TEAM, owner);
        let session = if access == Access::Home {
            owner
        } else {
            reader
        };
        if session == reader {
            SessionDatabase::open_state(&state)
                .unwrap()
                .spaces()
                .share(ItemKind::Memory, TEAM, reader, Some(access), WORK)
                .unwrap();
        }
        let space = SpaceContext::enter(&state, None, session).unwrap();
        let collections = Collections::open(&state, Path::new(CWD), None, &space);

        let row = format!("- {TEAM} (shared{marked}, 0 notes)");
        assert_eq!(collections.catalog(CATALOG), [row]);
        assert_eq!(!collections.choices().is_empty(), written);
        assert_eq!(!names(&collections.own()).is_empty(), own);
    }

    #[test]
    fn without_shared_collections_the_view_is_the_local_block() {
        let (dir, state) = state();
        let local = local_store(&state, dir.path());
        write_note(&local, LAST_NOTE);
        let collections = Collections::local_only(local);

        let view = collections.view(false);

        assert!(view.catalog.is_empty());
        assert_eq!(view.render(), view.local.as_ref().map(Block::render));
    }
}
