//! Global memory collections a hub shares with two nodes, each a TUI's
//! linked process with a state of its own. A collection syncs once the hub
//! shares it with a node and the node accepted it; the files stay the truth
//! on every machine.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use caudra_agent::memory::store::{MemoryStore, collection_dir};
use caudra_agent::memory::sync::{
    MEMORY_SYNC_VERSION, NodeChange, NodeSync, Refusal, SyncFrame, read_frame, tell_changed,
    write_frame,
};
use caudra_config::LinkService;
use caudra_link::control::{MEMORY_FEATURE, Policy};
use caudra_link::identity::random_id;
use caudra_link::{Channel, ChannelKind, CloseCode, LinkError, OpenHeader};
use caudra_storage::StateDir;
use caudra_storage::memory_collections::Collection;
use caudra_storage::memory_journal::{EntryOrigin, MemoryJournal};
use caudra_storage::memory_sync::Outgoing;
use http::{Method, StatusCode};
use serde_json::Value;
use tempfile::TempDir;
use test_case::test_case;
use tokio::runtime::Handle;
use tokio::{task, time};

use super::headless::{parts, state_dir};
use super::relay::{Process, refusal};
use super::{HUB_LABEL, Rig, WAIT, eventually, link_hub};
use crate::access::Scope;
use crate::link::LinkHub;
use crate::link::dial::LinkStore;
use crate::link::headless::{LinkedProcess, NodeParts, pair_hub};
use crate::link::memory_api::{COLLECTIONS_PATH, CollectionView, NoteText};
use crate::link::registry::node_id;
use crate::test_server::{TestServer, private_dir};
use crate::{
    Access, CollectionsError, accept_collection, collection_lines, leave_collection,
    share_collection,
};

const TEAM: &str = "team";
/// Sorts after [`TEAM`], so a node syncs it last on every wake.
const TRAIL: &str = "trail";
const NAME: &str = "release.md";
const OTHER: &str = "deploy.md";
const SETTLED: &str = "settled.md";
const BODY: &str = "# Release\nTag from main.";
const FIRST_EDIT: &str = "# Release\nTag from main, after the changelog.";
const SECOND_EDIT: &str = "# Release\nTag from the release branch.";
const MARK: &str = "# Trail\nThe node synced this far.";
const CONFLICT: &str = "release.conflict-";
const SESSION: &str = "ses_memory_sync";
const CONTROLLER: &str = "controller";
const MOVED_ASIDE: &str = "memories-unmounted";
const NEVER_SYNCED: &str = "the note never synced";
const NEVER_GONE: &str = "the note never went";
const NEVER_WELCOMED: &str = "the hub never welcomed the memory channel";
const NEVER_ANSWERED: &str = "the hub never answered";
const STILL_SYNCING: &str = "the node's memory channel never closed";
const NEVER_SYNCING: &str = "the node never opened its memory channel";
const NEVER_ONLINE: &str = "the hub never showed the older process online";

fn collection(name: &str) -> Collection {
    Collection::new(name).unwrap()
}

fn written(store: &MemoryStore, name: &str, body: &str) {
    store
        .write(name, body, &EntryOrigin::Session(SESSION.to_owned()))
        .unwrap();
}

/// A hub that shares memory, as `caudra serve` does without `global_dir`.
fn sharing_hub() -> Rig {
    Rig::around(TestServer::start_with_access(Access {
        memory: true,
        ..Access::default()
    }))
}

impl Rig {
    fn hub_state(&self) -> StateDir {
        StateDir::from_path(self.hub.state_dir.persistent_path().canonicalize().unwrap())
    }

    fn hub_store(&self, name: &str) -> Arc<MemoryStore> {
        MemoryStore::global(&self.hub_state(), &collection(name), None).unwrap()
    }

    fn share(&self, name: &str, node: &Node) -> StatusCode {
        self.send(Method::PUT, &member_path(name, &node.id), None)
            .status
    }

    fn syncs(&self, node: &Node, syncing: bool) {
        let links = self.hub.server.links().unwrap();
        let what = if syncing {
            NEVER_SYNCING
        } else {
            STILL_SYNCING
        };
        eventually(what, || links.syncs_memory(&node.id) == syncing);
    }
}

fn member_path(name: &str, node: &str) -> String {
    format!("{COLLECTIONS_PATH}/{name}/members/{node}")
}

/// A machine paired with the hub, whose TUI links there.
struct Node {
    id: String,
    linked: Option<LinkedProcess>,
    state: TempDir,
}

impl Node {
    fn paired(rig: &Rig) -> Self {
        let state = private_dir();
        let store = LinkStore::open(state.path()).unwrap();
        pair_hub(&store, &rig.invite(), Some(HUB_LABEL)).unwrap();
        let mut node = Self {
            id: node_id(store.identity().public()),
            linked: None,
            state,
        };
        node.link(rig);
        node
    }

    fn link(&mut self, rig: &Rig) {
        self.link_serving(rig, LinkService::ALL.into());
    }

    fn link_serving(&mut self, rig: &Rig, services: BTreeSet<LinkService>) {
        let parts = parts(&state_dir(&self.state), self.state.path(), services, false);
        let store = LinkStore::open(self.state.path()).unwrap();
        let process = LinkedProcess::tui(
            store,
            NodeParts {
                memory: true,
                ..parts
            },
        )
        .unwrap();
        self.linked = Some(process);
        rig.until_online(&self.id, true);
    }

    fn unlink(&mut self, rig: &Rig) {
        self.linked.take().unwrap().disconnect().unwrap();
        rig.until_online(&self.id, false);
    }

    fn serve(&self, services: BTreeSet<LinkService>) {
        let linked = self.linked.as_ref().unwrap();
        let policy = linked.policy().snapshot().policy.clone();
        linked
            .update_policy(
                crate::link::headless::NodePolicy { services, ..policy },
                false,
            )
            .unwrap();
    }

    fn state(&self) -> StateDir {
        state_dir(&self.state)
    }

    fn store(&self, name: &str) -> Arc<MemoryStore> {
        MemoryStore::global(&self.state(), &collection(name), None).unwrap()
    }

    fn journal(&self) -> MemoryJournal {
        MemoryJournal::open(&self.state()).unwrap()
    }

    fn accept(&self, name: &str) {
        accept_collection(&self.state(), name, None).unwrap();
    }

    fn file(&self, name: &str, note: &str) -> Option<String> {
        self.store(name).file(note).unwrap()
    }

    /// Queues what changed in collection `name` while this node was not
    /// linked, as its next link does first, and answers its outbox.
    fn queued(&self, name: &str) -> Vec<Outgoing> {
        let hub = self
            .journal()
            .accepted_collections()
            .unwrap()
            .into_iter()
            .find(|(accepted, _)| accepted == name)
            .unwrap()
            .1;
        let sync = NodeSync::open(self.state(), hub).unwrap();
        sync.collect(&collection(name)).unwrap();
        sync.outbox(&collection(name)).unwrap()
    }
}

/// `node` and the hub agree on `names`, and the node synced each.
fn joined(rig: &Rig, node: &Node, names: &[&str]) {
    for name in names {
        assert_eq!(rig.share(name, node), StatusCode::NO_CONTENT);
        node.accept(name);
    }
}

/// Waits until `node` holds `body` as `note` of `name`, or none when `None`.
fn holds(node: &Node, name: &str, note: &str, body: Option<&str>) {
    let what = if body.is_some() {
        NEVER_SYNCED
    } else {
        NEVER_GONE
    };
    eventually(what, || node.file(name, note).as_deref() == body);
}

fn hub_holds(rig: &Rig, name: &str, note: &str, body: Option<&str>) {
    let what = if body.is_some() {
        NEVER_SYNCED
    } else {
        NEVER_GONE
    };
    eventually(what, || {
        rig.hub_store(name).file(note).unwrap().as_deref() == body
    });
}

/// Writes a new mark into [`TRAIL`] on `node`, and waits until the hub took
/// it: everything the node had to send of [`TEAM`] before reached the hub,
/// and the node applied everything the hub sent of it before.
fn trail(rig: &Rig, node: &Node, mark: &str) {
    written(&node.store(TRAIL), mark, MARK);
    hub_holds(rig, TRAIL, mark, Some(MARK));
}

#[test_case(true, false ; "an_offer_alone_sends_nothing")]
#[test_case(false, true ; "an_acceptance_alone_sends_nothing")]
#[test_case(true, true ; "an_offer_and_an_acceptance_sync")]
fn a_collection_syncs_only_once_both_sides_agree(offered: bool, accepted: bool) {
    let rig = sharing_hub();
    let node = Node::paired(&rig);
    written(&rig.hub_store(TEAM), NAME, BODY);
    written(&rig.hub_store(TRAIL), NAME, MARK);
    if offered {
        assert_eq!(rig.share(TEAM, &node), StatusCode::NO_CONTENT);
    }
    if accepted {
        node.accept(TEAM);
    }

    joined(&rig, &node, &[TRAIL]);
    holds(&node, TRAIL, NAME, Some(MARK));

    let synced = offered && accepted;
    assert_eq!(node.file(TEAM, NAME).as_deref(), synced.then_some(BODY));
}

async fn open_memory(process: &Process) -> Result<Channel, LinkError> {
    let header = OpenHeader::new(
        ChannelKind::Memory,
        random_id().unwrap().to_string(),
        CONTROLLER.to_owned(),
    );
    time::timeout(WAIT, process.link.open(header))
        .await
        .expect(NEVER_ANSWERED)
}

async fn next(channel: &mut Channel) -> SyncFrame {
    time::timeout(WAIT, read_frame(channel))
        .await
        .expect(NEVER_ANSWERED)
        .unwrap()
        .expect(NEVER_ANSWERED)
}

fn memory_policy(services: &[LinkService]) -> Policy {
    Policy {
        services: services
            .iter()
            .map(|service| service.name().to_owned())
            .collect(),
        ..Policy::default()
    }
}

fn put(id: u64, base: Option<u64>, body: &str) -> SyncFrame {
    SyncFrame::Change {
        id,
        collection: TEAM.to_owned(),
        name: NAME.to_owned(),
        base,
        body: Some(body.to_owned()),
    }
}

/// A hub that shares memory, and the memory channel of one node, which the
/// test speaks frame by frame.
struct Wire {
    state: TempDir,
    hub: Arc<LinkHub>,
    process: Process,
    channel: Channel,
}

impl Wire {
    /// Links a node, shares [`TEAM`] with it when `shared`, and says hello
    /// as a node that accepted it. Answers the hub's welcome too.
    async fn hello(shared: bool) -> (Self, SyncFrame) {
        let state = private_dir();
        let hub = Arc::new(link_hub(&state.path().canonicalize().unwrap()));
        hub.share_memory();
        let process = Process::link_under(&hub, memory_policy(&[LinkService::Memory])).await;
        if shared {
            hub.memory_sync()
                .unwrap()
                .share(&collection(TEAM), &process.key)
                .unwrap();
        }
        let mut channel = open_memory(&process).await.unwrap();
        let hello = SyncFrame::Hello {
            v: MEMORY_SYNC_VERSION,
            accepted: BTreeSet::from([TEAM.to_owned()]),
            low: 1,
        };
        write_frame(&mut channel, &hello).await.unwrap();
        let welcome = next(&mut channel).await;
        let wire = Self {
            state,
            hub,
            process,
            channel,
        };
        (wire, welcome)
    }

    fn state(&self) -> StateDir {
        StateDir::from_path(self.state.path().canonicalize().unwrap())
    }

    fn store(&self) -> Arc<MemoryStore> {
        MemoryStore::global(&self.state(), &collection(TEAM), None).unwrap()
    }

    fn version(&self, note: &str) -> u64 {
        MemoryJournal::open(&self.state())
            .unwrap()
            .synced_note(TEAM, note)
            .unwrap()
            .unwrap()
            .version
    }

    /// Sends a manifest of [`TEAM`] holding `held`, and answers what the
    /// hub sent back before [`SyncFrame::Synced`].
    async fn manifest(&mut self, held: BTreeMap<String, u64>) -> Vec<SyncFrame> {
        let manifest = SyncFrame::Manifest {
            collection: TEAM.to_owned(),
            held,
            missing: BTreeSet::new(),
            done: true,
        };
        write_frame(&mut self.channel, &manifest).await.unwrap();
        let mut frames = Vec::new();
        loop {
            match next(&mut self.channel).await {
                SyncFrame::Synced { .. } => return frames,
                frame => frames.push(frame),
            }
        }
    }

    /// Sends `change`, and answers the hub's answer to it, past any note
    /// the hub pushed meanwhile.
    async fn send(&mut self, change: &SyncFrame) -> SyncFrame {
        write_frame(&mut self.channel, change).await.unwrap();
        loop {
            let frame = next(&mut self.channel).await;
            if matches!(frame, SyncFrame::Applied { .. } | SyncFrame::Refused { .. }) {
                return frame;
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_from_a_node_the_collection_is_not_shared_with_is_refused() {
    let (mut wire, welcome) = Wire::hello(false).await;

    let answer = wire.send(&put(1, None, BODY)).await;

    assert!(
        matches!(&welcome, SyncFrame::Welcome { offered, .. } if offered.is_empty()),
        "{NEVER_WELCOMED}: {welcome:?}"
    );
    assert_eq!(
        answer,
        SyncFrame::Refused {
            id: 1,
            code: Refusal::NotMember
        }
    );
    assert_eq!(wire.store().file(NAME).unwrap(), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_dropped_from_a_collection_is_told_at_once_and_refused() {
    let (mut wire, _) = Wire::hello(true).await;

    wire.hub
        .memory_sync()
        .unwrap()
        .drop_node(&wire.process.key)
        .unwrap();
    let welcome = next(&mut wire.channel).await;
    let answer = wire.send(&put(1, None, BODY)).await;

    assert!(
        matches!(&welcome, SyncFrame::Welcome { offered, .. } if offered.is_empty()),
        "{welcome:?}"
    );
    assert_eq!(
        answer,
        SyncFrame::Refused {
            id: 1,
            code: Refusal::NotMember
        }
    );
    assert_eq!(wire.store().file(NAME).unwrap(), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_sent_again_after_its_answer_was_lost_gets_the_same_answer() {
    let (mut wire, _) = Wire::hello(true).await;
    let first = wire.send(&put(1, None, BODY)).await;

    let again = wire.send(&put(1, None, BODY)).await;

    assert!(
        matches!(
            first,
            SyncFrame::Applied {
                id: 1,
                version: Some(_)
            }
        ),
        "{first:?}"
    );
    assert_eq!(again, first);
    assert_eq!(
        wire.store().files().unwrap().unwrap(),
        BTreeMap::from([(NAME.to_owned(), BODY.to_owned())])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_manifest_is_answered_with_forgets_then_tombstones_then_notes() {
    let (mut wire, _) = Wire::hello(true).await;
    let store = wire.store();
    for note in [NAME, OTHER, SETTLED] {
        written(&store, note, BODY);
    }
    let sync = wire.hub.memory_sync().unwrap();
    sync.refresh(&collection(TEAM)).unwrap();
    let held = BTreeMap::from([
        (NAME.to_owned(), wire.version(NAME)),
        (OTHER.to_owned(), wire.version(OTHER)),
    ]);
    store
        .delete(OTHER, &EntryOrigin::Session(SESSION.to_owned()))
        .unwrap();
    store.forget(NAME).unwrap();

    let frames = wire.manifest(held).await;

    let order: Vec<(&str, Option<&str>)> = frames
        .iter()
        .map(|frame| match frame {
            SyncFrame::Forgotten { name, .. } => (name.as_str(), None),
            SyncFrame::Note { name, body, .. } => (name.as_str(), body.as_deref()),
            frame => panic!("{frame:?}"),
        })
        .collect();
    assert!(
        matches!(frames[0], SyncFrame::Forgotten { .. }),
        "{frames:?}"
    );
    assert_eq!(order, [(NAME, None), (OTHER, None), (SETTLED, Some(BODY))]);
}

#[test_case(&[Scope::Sessions, Scope::Mail], true ; "a_node_without_the_memory_grant")]
#[test_case(&Scope::ALL, false ; "a_hub_that_shares_no_memory")]
#[tokio::test(flavor = "multi_thread")]
async fn a_memory_channel_needs_the_grant_and_a_sharing_hub(scopes: &[Scope], shares: bool) {
    let state = private_dir();
    let hub = Arc::new(link_hub(&state.path().canonicalize().unwrap()));
    if shares {
        hub.share_memory();
    }
    let policy = memory_policy(&[LinkService::Memory]);
    let paired = Process::link_under(&hub, policy.clone()).await;
    let granted = scopes.iter().copied().collect();
    hub.change(&paired.key, None, Some(granted))
        .await
        .unwrap()
        .unwrap();
    let process = paired.relinked(&hub, policy).await;

    assert_eq!(
        refusal(open_memory(&process).await),
        CloseCode::PolicyDenied
    );
}

#[test]
fn concurrent_edits_from_one_version_both_stay_visible() {
    let rig = sharing_hub();
    let mut first = Node::paired(&rig);
    let mut second = Node::paired(&rig);
    written(&rig.hub_store(TEAM), NAME, BODY);
    for node in [&first, &second] {
        joined(&rig, node, &[TEAM]);
        holds(node, TEAM, NAME, Some(BODY));
    }
    first.unlink(&rig);
    second.unlink(&rig);
    written(&first.store(TEAM), NAME, FIRST_EDIT);
    written(&second.store(TEAM), NAME, SECOND_EDIT);

    first.link(&rig);
    hub_holds(&rig, TEAM, NAME, Some(FIRST_EDIT));
    second.link(&rig);

    let mut siblings = Vec::new();
    eventually(NEVER_SYNCED, || {
        siblings = rig
            .hub_store(TEAM)
            .files()
            .unwrap()
            .unwrap()
            .into_iter()
            .filter(|(name, _)| name.starts_with(CONFLICT))
            .collect();
        !siblings.is_empty()
    });
    let (sibling, body) = &siblings[0];
    assert_eq!(siblings.len(), 1, "{siblings:?}");
    assert_eq!(body, SECOND_EDIT);
    hub_holds(&rig, TEAM, NAME, Some(FIRST_EDIT));
    for node in [&first, &second] {
        holds(node, TEAM, NAME, Some(FIRST_EDIT));
        holds(node, TEAM, sibling, Some(SECOND_EDIT));
    }
}

#[test]
fn a_delete_travels_as_a_tombstone() {
    let rig = sharing_hub();
    let first = Node::paired(&rig);
    let second = Node::paired(&rig);
    written(&rig.hub_store(TEAM), NAME, BODY);
    for node in [&first, &second] {
        joined(&rig, node, &[TEAM]);
        holds(node, TEAM, NAME, Some(BODY));
    }

    first
        .store(TEAM)
        .delete(NAME, &EntryOrigin::Session(SESSION.to_owned()))
        .unwrap();

    hub_holds(&rig, TEAM, NAME, None);
    holds(&second, TEAM, NAME, None);
}

#[test]
fn a_file_missing_from_a_mirror_comes_back() {
    let rig = sharing_hub();
    let node = Node::paired(&rig);
    written(&rig.hub_store(TEAM), NAME, BODY);
    joined(&rig, &node, &[TEAM, TRAIL]);
    holds(&node, TEAM, NAME, Some(BODY));

    fs::remove_file(note_path(&node, NAME)).unwrap();
    tell_changed();

    holds(&node, TEAM, NAME, Some(BODY));
    trail(&rig, &node, OTHER);
    assert_eq!(
        rig.hub_store(TEAM).file(NAME).unwrap().as_deref(),
        Some(BODY)
    );
}

fn note_path(node: &Node, note: &str) -> PathBuf {
    collection_dir(&node.state(), &collection(TEAM), None).join(note)
}

#[test]
fn an_unmounted_mirror_deletes_nothing() {
    let rig = sharing_hub();
    let node = Node::paired(&rig);
    written(&rig.hub_store(TEAM), NAME, BODY);
    joined(&rig, &node, &[TEAM, TRAIL]);
    holds(&node, TEAM, NAME, Some(BODY));
    trail(&rig, &node, SETTLED);
    let folder = note_path(&node, NAME).parent().unwrap().to_path_buf();
    let aside = folder.with_file_name(MOVED_ASIDE);

    fs::rename(&folder, &aside).unwrap();
    trail(&rig, &node, OTHER);
    fs::rename(&aside, &folder).unwrap();

    assert_eq!(
        rig.hub_store(TEAM).file(NAME).unwrap().as_deref(),
        Some(BODY)
    );
    holds(&node, TEAM, NAME, Some(BODY));
}

/// How many of note `name`'s entries still hold text: a Forget blanks them.
fn entries_of(journal: &MemoryJournal, name: &str) -> usize {
    journal
        .entries(&collection(TEAM).scope(), 0)
        .unwrap()
        .iter()
        .filter(|entry| entry.name == name && !entry.forgotten)
        .count()
}

#[test]
fn a_forget_purges_the_note_and_its_journal_on_every_machine() {
    let rig = sharing_hub();
    let first = Node::paired(&rig);
    let second = Node::paired(&rig);
    written(&rig.hub_store(TEAM), NAME, BODY);
    for node in [&first, &second] {
        joined(&rig, node, &[TEAM]);
        holds(node, TEAM, NAME, Some(BODY));
    }

    first.store(TEAM).forget(NAME).unwrap();

    hub_holds(&rig, TEAM, NAME, None);
    holds(&second, TEAM, NAME, None);
    let hub_journal = MemoryJournal::open(&rig.hub_state()).unwrap();
    eventually(NEVER_GONE, || {
        entries_of(&hub_journal, NAME) == 0 && entries_of(&second.journal(), NAME) == 0
    });
    assert_eq!(entries_of(&first.journal(), NAME), 0);
}

#[test]
fn an_offline_node_applies_the_forget_first_and_its_queued_edit_never_returns() {
    let rig = sharing_hub();
    let first = Node::paired(&rig);
    let mut second = Node::paired(&rig);
    written(&rig.hub_store(TEAM), NAME, BODY);
    for node in [&first, &second] {
        joined(&rig, node, &[TEAM, TRAIL]);
        holds(node, TEAM, NAME, Some(BODY));
    }
    second.unlink(&rig);
    written(&second.store(TEAM), NAME, SECOND_EDIT);
    let queued = second.queued(TEAM);
    first.store(TEAM).forget(NAME).unwrap();
    hub_holds(&rig, TEAM, NAME, None);
    written(&rig.hub_store(TEAM), OTHER, BODY);

    second.link(&rig);

    holds(&second, TEAM, NAME, None);
    holds(&second, TEAM, OTHER, Some(BODY));
    trail(&rig, &second, OTHER);
    assert!(
        queued
            .iter()
            .any(|change| change.name == NAME && change.body.as_deref() == Some(SECOND_EDIT)),
        "{queued:?}"
    );
    assert!(second.journal().outbox(TEAM).unwrap().is_empty());
    assert_eq!(rig.hub_store(TEAM).file(NAME).unwrap(), None);
    assert_eq!(entries_of(&second.journal(), NAME), 0);
}

#[test]
fn a_forget_made_on_the_hub_reaches_every_linked_node_and_the_sync_goes_on() {
    let rig = sharing_hub();
    let first = Node::paired(&rig);
    let second = Node::paired(&rig);
    written(&rig.hub_store(TEAM), NAME, BODY);
    for node in [&first, &second] {
        joined(&rig, node, &[TEAM, TRAIL]);
        holds(node, TEAM, NAME, Some(BODY));
    }

    rig.hub_store(TEAM).forget(NAME).unwrap();

    for node in [&first, &second] {
        holds(node, TEAM, NAME, None);
        eventually(NEVER_GONE, || entries_of(&node.journal(), NAME) == 0);
    }
    written(&rig.hub_store(TRAIL), OTHER, MARK);
    for node in [&first, &second] {
        holds(node, TRAIL, OTHER, Some(MARK));
    }
    trail(&rig, &first, SETTLED);
}

#[test]
fn a_note_forgotten_and_written_again_offline_comes_back_only_as_its_new_text() {
    let rig = sharing_hub();
    let mut first = Node::paired(&rig);
    let second = Node::paired(&rig);
    written(&rig.hub_store(TEAM), NAME, BODY);
    for node in [&first, &second] {
        joined(&rig, node, &[TEAM]);
        holds(node, TEAM, NAME, Some(BODY));
    }
    first.unlink(&rig);
    first.store(TEAM).forget(NAME).unwrap();
    written(&first.store(TEAM), NAME, SECOND_EDIT);

    first.link(&rig);

    hub_holds(&rig, TEAM, NAME, Some(SECOND_EDIT));
    holds(&second, TEAM, NAME, Some(SECOND_EDIT));
    let hub_journal = MemoryJournal::open(&rig.hub_state()).unwrap();
    assert_eq!(entries_of(&hub_journal, NAME), 1);
    let files = rig.hub_store(TEAM).files().unwrap().unwrap();
    assert!(
        !files.keys().any(|name| name.starts_with(CONFLICT)),
        "{files:?}"
    );
    assert_eq!(first.file(TEAM, NAME).as_deref(), Some(SECOND_EDIT));
}

#[test]
fn leaving_memory_out_of_the_services_stops_both_directions() {
    let rig = sharing_hub();
    let node = Node::paired(&rig);
    joined(&rig, &node, &[TEAM]);
    rig.syncs(&node, true);
    let without: BTreeSet<_> = LinkService::ALL
        .into_iter()
        .filter(|service| *service != LinkService::Memory)
        .collect();

    node.serve(without);
    rig.syncs(&node, false);
    written(&rig.hub_store(TEAM), NAME, BODY);
    written(&node.store(TEAM), OTHER, FIRST_EDIT);
    tell_changed();

    assert_eq!(node.file(TEAM, NAME), None);
    assert_eq!(rig.hub_store(TEAM).file(OTHER).unwrap(), None);
    node.serve(LinkService::ALL.into());
    holds(&node, TEAM, NAME, Some(BODY));
    hub_holds(&rig, TEAM, OTHER, Some(FIRST_EDIT));
}

#[test]
fn a_revoked_node_gets_nothing_more_and_keeps_its_copy() {
    let rig = sharing_hub();
    let node = Node::paired(&rig);
    written(&rig.hub_store(TEAM), NAME, BODY);
    joined(&rig, &node, &[TEAM]);
    holds(&node, TEAM, NAME, Some(BODY));

    assert_eq!(rig.revoke(&node.id), StatusCode::NO_CONTENT);
    rig.syncs(&node, false);
    written(&rig.hub_store(TEAM), NAME, FIRST_EDIT);
    let sync = rig.hub.server.links().unwrap().memory_sync().unwrap();
    let change = NodeChange {
        id: 1,
        collection: collection(TEAM),
        name: NAME.to_owned(),
        base: Some(1),
        body: Some(SECOND_EDIT.to_owned()),
        forget: false,
    };
    let refused = sync.change(&node.id, HUB_LABEL, &change).unwrap();

    assert_eq!(
        refused,
        [SyncFrame::Refused {
            id: 1,
            code: Refusal::NotMember
        }]
    );
    assert_eq!(node.file(TEAM, NAME).as_deref(), Some(BODY));
    assert!(node.journal().mirrors(TEAM).unwrap());
    assert!(sync.collections().unwrap()[&collection(TEAM)].is_empty());
}

#[test]
fn the_api_needs_a_device_and_reads_the_hubs_files() {
    let rig = sharing_hub();
    let node = Node::paired(&rig);
    written(&rig.hub_store(TEAM), NAME, BODY);
    joined(&rig, &node, &[TEAM]);
    let note_path = format!("{COLLECTIONS_PATH}/{TEAM}/notes/{NAME}");

    let anonymous = rig
        .hub
        .send(Method::GET, COLLECTIONS_PATH, |request| request);
    let listed: Vec<CollectionView> =
        serde_json::from_str(&rig.send(Method::GET, COLLECTIONS_PATH, None).body).unwrap();
    let note: NoteText =
        serde_json::from_str(&rig.send(Method::GET, &note_path, None).body).unwrap();

    assert_eq!(anonymous.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        listed,
        [CollectionView {
            name: TEAM.to_owned(),
            members: BTreeSet::from([node.id.clone()]),
        }]
    );
    assert_eq!(note.body, BODY);
    assert!(
        MemoryJournal::open(&rig.hub_state())
            .unwrap()
            .accepted_collections()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn sharing_with_an_unknown_node_is_refused() {
    let rig = sharing_hub();

    let reply = rig.send(Method::PUT, &member_path(TEAM, "node-unknown"), None);

    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    let listed: Value =
        serde_json::from_str(&rig.send(Method::GET, COLLECTIONS_PATH, None).body).unwrap();
    assert_eq!(listed, Value::Array(Vec::new()));
}

#[test]
fn the_command_line_shares_accepts_and_lists_a_collection() {
    let rig = sharing_hub();
    let mut node = Node::paired(&rig);
    written(&rig.hub_store(TEAM), NAME, BODY);
    let unknown = share_collection(&rig.hub_state(), TEAM, CONTROLLER, true);

    share_collection(&rig.hub_state(), TEAM, &node.id, true).unwrap();
    node.accept(TEAM);
    holds(&node, TEAM, NAME, Some(BODY));
    let hub_lines = collection_lines(&rig.hub_state()).unwrap();
    let node_lines = collection_lines(&node.state()).unwrap();
    node.unlink(&rig);
    leave_collection(&node.state(), TEAM).unwrap();

    assert!(
        matches!(unknown, Err(CollectionsError::NoSuchNode(_))),
        "{unknown:?}"
    );
    assert!(
        hub_lines.contains(&format!("{TEAM}: {}", node.id)),
        "{hub_lines}"
    );
    assert!(
        node_lines.contains(&format!("{TEAM} from {HUB_LABEL}")),
        "{node_lines}"
    );
    assert!(node.journal().accepted_collections().unwrap().is_empty());
    assert_eq!(node.file(TEAM, NAME).as_deref(), Some(BODY));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_process_without_the_memory_feature_still_links() {
    let state = private_dir();
    let hub = Arc::new(link_hub(&state.path().canonicalize().unwrap()));
    hub.share_memory();

    let process = Process::link_older(&hub, MEMORY_FEATURE).await;

    let negotiated = process.link.ready().await.unwrap();
    assert!(negotiated.peer.features.contains(MEMORY_FEATURE));
    let runtime = Handle::current();
    task::block_in_place(|| {
        eventually(NEVER_ONLINE, || {
            runtime
                .block_on(hub.views())
                .unwrap()
                .iter()
                .any(|view| view.id == process.key && view.online)
        });
    });
}
