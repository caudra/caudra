//! `/memory`: the inspector's side of the conversation with the project's
//! memory. Every read and every change goes to the store from a task of its
//! own and lands on a later tick, so the loop never waits on the journal. The
//! notes belong to the `memory` tool and the summaries to the summarizer.

use std::iter;
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(test)]
use std::time::Duration;

use caudra_agent::decisions::memory_scope::{self, NoteScope, ScopeAdvice, ScopedNote};
use caudra_agent::memory::global;
use caudra_agent::memory::search::Hit;
use caudra_agent::memory::snapshot::MemorySnapshot;
use caudra_agent::memory::store::{MemoryStore, collection_dir, note_name};
use caudra_agent::memory::sync;
use caudra_storage::StateDir;
use caudra_storage::memory_collections::Collection;
use caudra_storage::memory_journal::EntryOrigin;
use caudra_storage::projects::{project_document_dirs, state_root};
use serde_json::json;
use tracing::warn;

use super::App;
use crate::components::document_view::COPIED_SELECTION;
use crate::components::memory_inspector::MemoryAction;
use crate::components::{Action, escape_terminal_controls};
use crate::repaint::{Cadence, Dirty};

const UNRESOLVED: &str = "Cannot resolve memory directory";
const NOTE_GONE: &str = "Note is already gone";
const DELETED: &str = "Deleted ";
const DELETE_FAILED: &str = "Delete failed: ";
const FORGOT: &str = "Forgot ";
const FORGET_FAILED: &str = "Forget failed: ";
const MOVED: &str = "Moved ";
const MOVE_FAILED: &str = "Move failed: ";
const ACCEPTED_FROM_HUB: &str = "Accepted ";
const SYNCS_FROM_HUB: &str = ". It syncs from the hub";
const NOT_OFFERED: &str = "No hub shares ";
const OFFERED_BY_MANY: &str = " is shared by more than one hub: caudra memory collections accept ";
const LEFT: &str = "Left ";
const NOTES_STAY: &str = ". Its notes stay";
const NOT_ACCEPTED: &str = " was not accepted from a hub";
const MEMBERSHIP_FAILED: &str = "Collection not changed: ";
const KEPT_ELSEWHERE: &str =
    "Global memory lives in [memory] global_dir, which never syncs through a hub";
const SURFACE_KEY: &str = "surface";
const SURFACE: &str = "memory_inspector";
#[cfg(test)]
const REPLY_WAIT: Duration = Duration::from_secs(30);
#[cfg(test)]
const REPLY_MISSING: &str = "the memory store must answer a request in flight";

/// Where the memory the inspector opened on lives.
#[derive(Clone)]
enum MemoryPlace {
    Project(StateDir, PathBuf),
    /// A global collection the project sees, under `[memory] global_dir`
    /// when set.
    Collection(StateDir, Collection, Option<PathBuf>),
}

impl MemoryPlace {
    fn open(&self) -> Result<Arc<MemoryStore>, String> {
        match self {
            Self::Project(state, cwd) => MemoryStore::for_cwd(state, cwd),
            Self::Collection(state, collection, global_dir) => {
                MemoryStore::global(state, collection, global_dir.as_deref())
            }
        }
        .map_err(|error| error.to_string())
    }

    fn collection(&self) -> Option<&Collection> {
        match self {
            Self::Collection(_, collection, _) => Some(collection),
            Self::Project(..) => None,
        }
    }

    /// Where the engine would say this note lives now.
    fn note_scope(&self) -> NoteScope {
        match self {
            Self::Project(..) => NoteScope::Project,
            Self::Collection(_, collection, _) => NoteScope::Collection(collection.clone()),
        }
    }
}

/// What the store answered.
enum MemoryReply {
    Snapshot(Result<Box<MemorySnapshot>, String>),
    Body(u64, Result<Option<String>, String>),
    Hits(String, Result<Vec<Hit>, String>),
    /// A delete, a forget or a move went to the journal; the words report how.
    Changed(String),
    Advice(String, Option<ScopeAdvice>),
}

/// The channel answers come back through, drained each tick, each with the
/// scope it was asked in.
pub(crate) struct MemoryReads {
    tx: flume::Sender<(usize, MemoryReply)>,
    rx: flume::Receiver<(usize, MemoryReply)>,
    /// The project's memory, then each global collection it sees.
    places: Vec<MemoryPlace>,
    /// The index in `places` the inspector shows.
    scope: usize,
    /// The journal changed since the inspector's last read.
    stale: bool,
}

impl Default for MemoryReads {
    fn default() -> Self {
        let (tx, rx) = flume::unbounded();
        Self {
            tx,
            rx,
            places: Vec::new(),
            scope: 0,
            stale: false,
        }
    }
}

impl MemoryReads {
    /// Whether a request is in flight: its task holds a sender until it has answered.
    fn awaited(&self) -> bool {
        self.rx.sender_count() > 1
    }

    fn collections(&self) -> impl Iterator<Item = &Collection> {
        self.places.iter().filter_map(MemoryPlace::collection)
    }
}

impl App {
    pub(super) fn open_memory_inspector(&mut self) -> Vec<Action> {
        let cwd = PathBuf::from(&self.state.session.cwd);
        let collections =
            global::visible(&self.memory_config, &cwd)
                .into_iter()
                .map(|collection| {
                    MemoryPlace::Collection(
                        self.storage.clone(),
                        collection,
                        self.memory_config.global_dir.clone(),
                    )
                });
        self.memory_reads.places = iter::once(MemoryPlace::Project(self.storage.clone(), cwd))
            .chain(collections)
            .collect();
        self.memory_reads.scope = 0;
        self.memory_reads.stale = false;
        let prompt = self.main_prompt();
        self.memory_inspector.open(
            prompt.as_deref().map(|prompt| prompt.system.as_str()),
            self.state.session.id.to_string(),
            self.summarize_memory,
        );
        let collections = self.memory_reads.collections().map(Collection::to_string);
        self.memory_inspector
            .offer_collections(collections.collect());
        self.read_memory();
        Vec::new()
    }

    /// `/memory accept` or `/memory leave`: syncs `collection` from the hub
    /// that shares it, or stops, off the loop, and flashes the outcome.
    pub(super) fn change_memory_membership(
        &mut self,
        collection: &str,
        accept: bool,
    ) -> Vec<Action> {
        if accept && self.memory_config.global_dir.is_some() {
            self.flash(KEPT_ELSEWHERE.to_owned());
            return Vec::new();
        }
        let state = self.storage.clone();
        let collection = collection.to_owned();
        let replies = self.memory_reads.tx.clone();
        let scope = self.memory_reads.scope;
        smol::spawn(async move {
            let report = smol::unblock(move || membership(&state, &collection, accept)).await;
            let _ = replies.send((scope, MemoryReply::Changed(report)));
        })
        .detach();
        Vec::new()
    }

    /// The memory the inspector opened on.
    fn memory_place(&self) -> Option<MemoryPlace> {
        self.memory_place_at(self.memory_reads.scope)
    }

    fn memory_place_at(&self, scope: usize) -> Option<MemoryPlace> {
        self.memory_reads.places.get(scope).cloned()
    }

    /// Reads the files first, so an edit made outside Caudra shows, then the
    /// entries, the nodes and the fold.
    fn read_memory(&mut self) {
        self.ask_memory(|store| {
            if let Err(error) = store.reconcile() {
                warn!(scope = store.scope(), %error, "memory notes not reconciled for /memory");
            }
            MemoryReply::Snapshot(
                MemorySnapshot::load(store)
                    .map(Box::new)
                    .map_err(|error| error.to_string()),
            )
        });
    }

    fn ask_memory(&mut self, work: impl FnOnce(&MemoryStore) -> MemoryReply + Send + 'static) {
        let Some(place) = self.memory_place() else {
            self.flash(UNRESOLVED.into());
            self.land_memory(
                self.memory_reads.scope,
                MemoryReply::Snapshot(Err(UNRESOLVED.into())),
            );
            return;
        };
        let scope = self.memory_reads.scope;
        let replies = self.memory_reads.tx.clone();
        smol::spawn(async move {
            let reply = smol::unblock(move || match place.open() {
                Ok(store) => work(&store),
                Err(error) => MemoryReply::Snapshot(Err(error)),
            })
            .await;
            let _ = replies.send((scope, reply));
        })
        .detach();
    }

    /// Lands the store's answers, and reads the journal again once it changed
    /// or while the view waits on a summarizer.
    pub(super) fn poll_memory(&mut self) -> Dirty {
        let mut dirty = Dirty::NO;
        while let Ok((scope, reply)) = self.memory_reads.rx.try_recv() {
            self.land_memory(scope, reply);
            dirty = Dirty::YES;
        }
        let due = self.memory_reads.stale || self.memory_inspector.reload_due();
        if self.memory_inspector.is_open() && due && !self.memory_reads.awaited() {
            self.memory_reads.stale = false;
            self.read_memory();
        }
        dirty
    }

    /// A request in flight is looked at on the pending frame, so its answer
    /// lands without waiting for a key.
    pub(super) fn memory_cadence(&self) -> Cadence {
        Cadence::when(self.memory_reads.awaited(), Cadence::PENDING)
    }

    /// The summarizer wrote a line, which an open inspector reads again.
    pub(super) fn memory_changed(&mut self) {
        self.memory_reads.stale |= self.memory_inspector.is_open();
    }

    /// Lands `reply` unless it reads a scope the inspector left since; the
    /// words a change reports always show.
    fn land_memory(&mut self, scope: usize, reply: MemoryReply) {
        let action = match reply {
            MemoryReply::Changed(report) => {
                self.flash(escape_terminal_controls(&report));
                self.memory_reads.stale = true;
                MemoryAction::Consumed
            }
            _ if scope != self.memory_reads.scope => MemoryAction::Consumed,
            MemoryReply::Snapshot(snapshot) => {
                let prompt = self.main_prompt();
                self.memory_inspector.fill(
                    snapshot.map(|snapshot| *snapshot),
                    prompt.as_deref().map(|prompt| prompt.system.as_str()),
                )
            }
            MemoryReply::Body(seq, body) => {
                self.memory_inspector.fill_body(seq, body);
                MemoryAction::Consumed
            }
            MemoryReply::Hits(query, hits) => self.memory_inspector.fill_hits(&query, hits),
            MemoryReply::Advice(name, advice) => {
                self.memory_inspector.fill_advice(name, advice);
                MemoryAction::Consumed
            }
        };
        self.handle_memory_action(action);
    }

    pub(super) fn handle_memory_action(&mut self, action: MemoryAction) -> Vec<Action> {
        match action {
            MemoryAction::Consumed => {}
            MemoryAction::Close => self.memory_inspector.close(),
            MemoryAction::Copy { text, label } => self.copy_labelled(&text, label),
            MemoryAction::Cut { text, query } => {
                self.copy_labelled(&text, COPIED_SELECTION);
                if let Some(query) = query {
                    self.search_memory(query);
                }
            }
            MemoryAction::Flash(message) => self.flash(message.into()),
            MemoryAction::LoadBody(seq) => {
                self.ask_memory(move |store| MemoryReply::Body(seq, read_body(store, seq)));
            }
            MemoryAction::Search(query) => self.search_memory(query),
            MemoryAction::Open(name) => self.open_memory_entry(&name),
            MemoryAction::Delete(name) => {
                self.ask_memory(move |store| MemoryReply::Changed(delete_note(store, &name)));
            }
            MemoryAction::Forget(name) => {
                self.ask_memory(move |store| MemoryReply::Changed(forget_note(store, &name)));
            }
            MemoryAction::Scope(scope) => {
                self.memory_reads.scope = scope;
                self.read_memory();
            }
            MemoryAction::Advise(name) => self.advise_scope(name),
            MemoryAction::Move { name, target } => self.move_memory_note(name, target),
        }
        Vec::new()
    }

    /// The user moves a note; the store writes it there and deletes it here
    /// in one step.
    fn move_memory_note(&mut self, name: String, target: usize) {
        let Some(target) = self.memory_place_at(target) else {
            self.flash(UNRESOLVED.into());
            return;
        };
        self.ask_memory(move |store| {
            MemoryReply::Changed(match target.open() {
                Ok(target) => move_note(store, &name, &target),
                Err(error) => format!("{MOVE_FAILED}{error}"),
            })
        });
    }

    /// Asks the decision engine where the note belongs. Only advice: the
    /// inspector shows it beside a move and never moves anything itself. A
    /// global note goes to the engine only under `[memory] global_decisions`.
    fn advise_scope(&mut self, name: String) {
        let (Some(decisions), Some(place)) = (self.permissions.decisions(), self.memory_place())
        else {
            return;
        };
        let current = place.note_scope();
        if place.collection().is_some() && !self.memory_config.global_decisions {
            return;
        }
        let collections: Vec<Collection> = self.memory_reads.collections().cloned().collect();
        let project = state_root(&self.permissions.project_cwd())
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let context = self
            .permissions
            .decision_context(json!({ SURFACE_KEY: SURFACE }));
        let scope = self.memory_reads.scope;
        let replies = self.memory_reads.tx.clone();
        smol::spawn(async move {
            let read = name.clone();
            let text = smol::unblock(move || live_body(&place, &read)).await;
            let advice = match text {
                Some(text) => {
                    let note = ScopedNote {
                        project: &project,
                        current: &current,
                        name: &name,
                        text: &text,
                    };
                    memory_scope::advise(&decisions, &note, &collections, &context).await
                }
                None => None,
            };
            let _ = replies.send((scope, MemoryReply::Advice(name, advice)));
        })
        .detach();
    }

    fn search_memory(&mut self, query: String) {
        self.ask_memory(move |store| {
            let hits = store.search(&query).map_err(|error| error.to_string());
            MemoryReply::Hits(query, hits)
        });
    }

    fn open_memory_entry(&mut self, name: &str) {
        match self.locate_note(name) {
            Ok(path) => self.open_memory_note(&path),
            Err(error) => self.flash(error),
        }
    }

    /// The file holding the note's newest version.
    fn locate_note(&self, name: &str) -> Result<PathBuf, String> {
        match self.memory_place() {
            Some(MemoryPlace::Project(state, cwd)) => {
                let [_, notes] = project_document_dirs(&state, &cwd);
                note_file(&notes, name)
            }
            Some(MemoryPlace::Collection(state, collection, global_dir)) => note_file(
                &collection_dir(&state, &collection, global_dir.as_deref()),
                name,
            ),
            None => Err(UNRESOLVED.to_owned()),
        }
    }

    /// Blocks until the store answers a request in flight, and lands the answer.
    #[cfg(test)]
    pub(crate) fn await_memory_reply(&mut self) {
        let (scope, reply) = self
            .memory_reads
            .rx
            .recv_timeout(REPLY_WAIT)
            .expect(REPLY_MISSING);
        self.land_memory(scope, reply);
    }
}

fn note_file(notes: &Path, name: &str) -> Result<PathBuf, String> {
    note_name(name)
        .ok()
        .map(|name| notes.join(name))
        .filter(|path| path.is_file())
        .ok_or_else(|| NOTE_GONE.to_owned())
}

/// The note's live text, for the engine to judge.
fn live_body(place: &MemoryPlace, name: &str) -> Option<String> {
    let store = place.open().ok()?;
    let entry = store.journal().live(store.scope(), name).ok()??;
    Some(entry.body)
}

/// Moved as an edit made outside Caudra: the user, not a session, did it.
fn move_note(store: &MemoryStore, name: &str, target: &MemoryStore) -> String {
    match store.move_to(name, target, &EntryOrigin::External) {
        Ok(Some(_)) => format!("{MOVED}{name}"),
        Ok(None) => NOTE_GONE.to_owned(),
        Err(error) => format!("{MOVE_FAILED}{error}"),
    }
}

fn read_body(store: &MemoryStore, seq: u64) -> Result<Option<String>, String> {
    let entry = store.journal().entry(store.scope(), seq);
    entry
        .map(|entry| entry.map(|entry| entry.body))
        .map_err(|error| error.to_string())
}

/// Deleted as an edit made outside Caudra: the user, not a session, did it.
fn delete_note(store: &MemoryStore, name: &str) -> String {
    match store.delete(name, &EntryOrigin::External) {
        Ok(Some(_)) => format!("{DELETED}{name}"),
        Ok(None) => NOTE_GONE.to_owned(),
        Err(error) => format!("{DELETE_FAILED}{error}"),
    }
}

fn forget_note(store: &MemoryStore, name: &str) -> String {
    match store.forget(name) {
        Ok(report) => format!(
            "{FORGOT}{name}: {} {} and {} {} purged",
            report.entries,
            plural(report.entries, "entry", "entries"),
            report.nodes,
            plural(report.nodes, "line", "lines"),
        ),
        Err(error) => format!("{FORGET_FAILED}{error}"),
    }
}

fn membership(state: &StateDir, collection: &str, accept: bool) -> String {
    let collection = match Collection::new(collection) {
        Ok(collection) => collection,
        Err(error) => return format!("{MEMBERSHIP_FAILED}{error}"),
    };
    let changed = match accept {
        true => sync::accept_offered(state, &collection).map(|hubs| match hubs.len() {
            0 => format!("{NOT_OFFERED}{collection}"),
            1 => format!("{ACCEPTED_FROM_HUB}{collection}{SYNCS_FROM_HUB}"),
            _ => format!("{collection}{OFFERED_BY_MANY}{collection} --hub <hub>"),
        }),
        false => sync::leave(state, &collection).map(|left| match left {
            true => format!("{LEFT}{collection}{NOTES_STAY}"),
            false => format!("{collection}{NOT_ACCEPTED}"),
        }),
    };
    changed.unwrap_or_else(|error| format!("{MEMBERSHIP_FAILED}{error}"))
}

fn plural<'a>(count: usize, one: &'a str, many: &'a str) -> &'a str {
    match count {
        1 => one,
        _ => many,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;

    use caudra_storage::StateDir;
    use caudra_storage::memory_journal::MemoryJournal;
    use test_case::test_case;

    use super::{
        ACCEPTED_FROM_HUB, Collection, EntryOrigin, KEPT_ELSEWHERE, LEFT, MOVED, MemoryAction,
        MemoryStore, NOT_OFFERED, NOTE_GONE, OFFERED_BY_MANY, collection_dir, membership,
    };
    use crate::app::tests::test_app;

    const NOTE: &str = "note.md";
    /// The fallback collection every project sees without a rule.
    const COLLECTION_SCOPE: usize = 1;
    const MOVED_CONTENT: &str = "moved note";
    const SHARED: &str = "team";
    const HUBS: [&str; 2] = ["hub-one", "hub-two"];

    #[test_case(0, NOT_OFFERED, false ; "a_collection_no_hub_shares")]
    #[test_case(1, ACCEPTED_FROM_HUB, true ; "a_collection_one_hub_shares")]
    #[test_case(2, OFFERED_BY_MANY, false ; "a_collection_two_hubs_share")]
    fn accepting_takes_a_collection_only_from_the_one_hub_sharing_it(
        offering: usize,
        flashed: &str,
        accepted: bool,
    ) {
        let root = tempfile::tempdir().expect("tempdir");
        let state = StateDir::from_path(root.path().join("state"));
        let journal = MemoryJournal::open(&state).expect("journal");
        for hub in &HUBS[..offering] {
            journal
                .set_offers(hub, &BTreeSet::from([SHARED.to_owned()]))
                .expect("offer");
        }

        let report = membership(&state, SHARED, true);
        let left = membership(&state, SHARED, false);

        assert!(report.contains(flashed), "{report}");
        assert_eq!(left.starts_with(LEFT), accepted, "{left}");
    }

    #[test]
    fn a_moved_note_leaves_the_project_and_opens_from_the_collection() {
        let root = tempfile::tempdir().expect("tempdir");
        let state = StateDir::from_path(root.path().join("state"));
        let project = root.path().join("project");
        fs::create_dir_all(&project).expect("project dir");
        MemoryStore::for_cwd(&state, &project)
            .expect("project store")
            .write(NOTE, MOVED_CONTENT, &EntryOrigin::External)
            .expect("note");
        let mut app = test_app();
        app.state.session_mut().cwd = project.to_string_lossy().into_owned();
        app.storage = state.clone();

        app.open_memory_inspector();
        app.await_memory_reply();
        app.handle_memory_action(MemoryAction::Move {
            name: NOTE.to_owned(),
            target: COLLECTION_SCOPE,
        });
        app.await_memory_reply();

        let flash = app.status_bar.flash_text().unwrap_or_default();
        assert!(flash.starts_with(MOVED), "{flash}");
        assert_eq!(app.locate_note(NOTE), Err(NOTE_GONE.to_owned()));
        app.handle_memory_action(MemoryAction::Scope(COLLECTION_SCOPE));
        app.await_memory_reply();
        let moved = collection_dir(&state, &Collection::fallback(), None).join(NOTE);
        assert_eq!(app.locate_note(NOTE), Ok(moved.clone()));
        assert_eq!(fs::read_to_string(moved).expect("moved"), MOVED_CONTENT);
    }

    #[test]
    fn a_machine_with_a_global_dir_accepts_no_collection() {
        let root = tempfile::tempdir().expect("tempdir");
        let state = StateDir::from_path(root.path().join("state"));
        let journal = MemoryJournal::open(&state).expect("journal");
        journal
            .set_offers(HUBS[0], &BTreeSet::from([SHARED.to_owned()]))
            .expect("offer");
        let mut app = test_app();
        app.storage = state;
        app.memory_config.global_dir = Some(root.path().join("global"));

        app.change_memory_membership(SHARED, true);

        assert_eq!(app.status_bar.flash_text(), Some(KEPT_ELSEWHERE));
        assert!(journal.accepted_collections().expect("accepted").is_empty());
    }
}
