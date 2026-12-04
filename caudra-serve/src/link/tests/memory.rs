//! Global memory collections a hub shares with two nodes, each a TUI's
//! linked process with a state of its own. A collection syncs once the hub
//! shares it with a node and the node accepted it; the files stay the truth
//! on every machine.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;

use caudra_agent::memory::store::{MemoryStore, collection_dir};
use caudra_agent::memory::sync::{
    Held, MEMORY_SYNC_VERSION, NodeSync, Refusal, SyncFrame, read_frame, tell_changed, text_hash,
    write_frame,
};
use caudra_config::LinkService;
use caudra_link::control::{Counter, MEMORY_FEATURE, Policy, ProcessKind};
use caudra_link::identity::random_id;
use caudra_link::{Channel, ChannelKind, CloseCode, Link, LinkError, LinkOptions, OpenHeader};
use caudra_storage::StateDir;
use caudra_storage::memory_collections::Collection;
use caudra_storage::memory_journal::{EntryOrigin, MemoryJournal};
use caudra_storage::memory_sync::Queued;
use futures_lite::io::AsyncWriteExt;
use http::{Method, StatusCode};
use serde_json::Value;
use tempfile::TempDir;
use test_case::test_case;
use tokio::runtime::Handle;
use tokio::{task, time};

use super::headless::{parts, state_dir};
use super::hub_assignments::hold;
use super::relay::{Paired, Process, refusal};
use super::{FIRST_EPOCH, HUB_LABEL, Rig, TestNode, WAIT, eventually, link_hub};
use crate::access::Scope;
use crate::link::dial::{Hub, LinkStore};
use crate::link::headless::{LinkedProcess, NodeParts, pair_hub};
use crate::link::hub_accounts::Pause;
use crate::link::memory::{MAX_MANIFEST_NOTES, NodeMemory};
use crate::link::memory_api::{COLLECTIONS_PATH, CollectionView, NoteText};
use crate::link::registry::node_id;
use crate::link::{LinkHub, hello};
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
const NEVER_DECIDED: &str = "the node neither opened a memory channel nor stopped";
const NEVER_REFUSED: &str = "the hub never refused the change";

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
        pair_hub(&store, &rig.invite(), Some(HUB_LABEL), true).unwrap();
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
    fn queued(&self, name: &str) -> Vec<Queued> {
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

/// Says hello as a node that accepted [`TEAM`], and answers the welcome.
async fn greet(channel: &mut Channel) -> SyncFrame {
    let hello = SyncFrame::Hello {
        v: MEMORY_SYNC_VERSION,
        accepted: BTreeSet::from([TEAM.to_owned()]),
    };
    write_frame(channel, &hello).await.unwrap();
    next(channel).await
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

/// Change `id` of [`NAME`], sent while it is the oldest change waiting.
fn put(id: u64, base: Option<u64>, body: &str) -> SyncFrame {
    put_above(id, id, base, body)
}

/// Change `id` of [`NAME`], sent while change `low` is the oldest waiting.
fn put_above(id: u64, low: u64, base: Option<u64>, body: &str) -> SyncFrame {
    SyncFrame::Change {
        id,
        low,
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
        let welcome = greet(&mut channel).await;
        let wire = Self {
            state,
            hub,
            process,
            channel,
        };
        (wire, welcome)
    }

    /// Ends the channel, as a link that broke does, and opens another once
    /// the hub let the first go.
    async fn reopen(&mut self) {
        self.channel.close().await.unwrap();
        let hub = Arc::clone(&self.hub);
        let node = self.process.key.clone();
        task::block_in_place(|| eventually(STILL_SYNCING, || !hub.syncs_memory(&node)));
        self.channel = open_memory(&self.process).await.unwrap();
        greet(&mut self.channel).await;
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

    fn held(&self, notes: &[&str]) -> BTreeMap<String, Held> {
        notes
            .iter()
            .map(|note| {
                let held = Held {
                    version: Some(self.version(note)),
                    erased: None,
                };
                ((*note).to_owned(), held)
            })
            .collect()
    }

    /// Sends a manifest of [`TEAM`] in `pages`, and answers what the hub
    /// sent back before [`SyncFrame::Synced`].
    async fn manifest(&mut self, pages: &[BTreeMap<String, Held>]) -> Vec<SyncFrame> {
        for (page, held) in pages.iter().enumerate() {
            let manifest = SyncFrame::Manifest {
                collection: TEAM.to_owned(),
                held: held.clone(),
                missing: BTreeSet::new(),
                done: page + 1 == pages.len(),
            };
            write_frame(&mut self.channel, &manifest).await.unwrap();
        }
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

/// Every note of `store` with its text.
fn notes(store: &MemoryStore) -> BTreeMap<String, String> {
    store
        .listing()
        .unwrap()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|stat| Some((stat.name.clone(), store.file(&stat.name).unwrap()?)))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_sent_again_on_a_new_channel_after_its_answer_was_lost_gets_the_same_answer() {
    let (mut wire, _) = Wire::hello(true).await;
    let first = wire.send(&put(1, None, BODY)).await;
    wire.reopen().await;

    let again = wire.send(&put(1, None, BODY)).await;
    let altered = wire.send(&put(1, None, FIRST_EDIT)).await;

    assert!(
        matches!(
            first,
            SyncFrame::Applied {
                id: 1,
                version: Some(_),
                sibling: None,
            }
        ),
        "{first:?}"
    );
    assert_eq!(again, first);
    assert_eq!(
        altered,
        SyncFrame::Refused {
            id: 1,
            code: Refusal::Invalid
        }
    );
    assert_eq!(
        notes(&wire.store()),
        BTreeMap::from([(NAME.to_owned(), BODY.to_owned())])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_below_the_oldest_one_the_node_waits_on_is_refused() {
    let (mut wire, _) = Wire::hello(true).await;
    wire.send(&put(1, None, BODY)).await;
    let version = wire.version(NAME);
    wire.send(&put_above(2, 2, Some(version), FIRST_EDIT)).await;

    let replayed = wire.send(&put_above(1, 2, None, BODY)).await;

    assert_eq!(
        replayed,
        SyncFrame::Refused {
            id: 1,
            code: Refusal::Invalid
        }
    );
    assert_eq!(
        wire.store().file(NAME).unwrap().as_deref(),
        Some(FIRST_EDIT)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_manifest_in_pages_is_answered_once_its_last_page_came() {
    let (mut wire, _) = Wire::hello(true).await;
    let store = wire.store();
    for note in [NAME, OTHER, SETTLED] {
        written(&store, note, BODY);
    }
    let sync = wire.hub.memory_sync().unwrap();
    sync.refresh(&collection(TEAM)).unwrap();
    let pages = [wire.held(&[NAME]), wire.held(&[OTHER])];

    let frames = wire.manifest(&pages).await;

    assert!(
        matches!(&frames[..], [SyncFrame::Note { name, .. }] if name == SETTLED),
        "{frames:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_manifest_over_the_cap_across_its_pages_closes_the_channel() {
    let (mut wire, _) = Wire::hello(true).await;
    let half = MAX_MANIFEST_NOTES / 2 + 1;
    for page in 0..2 {
        let held = (0..half)
            .map(|note| (format!("{page}-{note}.md"), Held::default()))
            .collect();
        let manifest = SyncFrame::Manifest {
            collection: TEAM.to_owned(),
            held,
            missing: BTreeSet::new(),
            done: false,
        };
        write_frame(&mut wire.channel, &manifest).await.unwrap();
    }

    time::timeout(WAIT, async {
        while let Ok(Some(_)) = read_frame(&mut wire.channel).await {}
    })
    .await
    .expect(STILL_SYNCING);
    let hub = Arc::clone(&wire.hub);
    let node = wire.process.key.clone();
    task::block_in_place(|| eventually(STILL_SYNCING, || !hub.syncs_memory(&node)));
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
    let held = wire.held(&[NAME, OTHER]);
    store
        .delete(OTHER, &EntryOrigin::Session(SESSION.to_owned()))
        .unwrap();
    store.forget(NAME).unwrap();

    let frames = wire.manifest(&[held]).await;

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
        siblings = notes(&rig.hub_store(TEAM))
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
            .any(|change| change.name == NAME && change.hash == Some(text_hash(SECOND_EDIT))),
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
    let files = notes(&rig.hub_store(TEAM));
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
    let witness = Node::paired(&rig);
    joined(&rig, &node, &[TEAM]);
    joined(&rig, &witness, &[TEAM]);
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
    holds(&witness, TEAM, NAME, Some(BODY));

    assert_eq!(node.file(TEAM, NAME), None);
    assert!(!rig.hub.server.links().unwrap().syncs_memory(&node.id));
    assert_eq!(rig.hub_store(TEAM).file(OTHER).unwrap(), None);
    node.serve(LinkService::ALL.into());
    holds(&node, TEAM, NAME, Some(BODY));
    hub_holds(&rig, TEAM, OTHER, Some(FIRST_EDIT));
}

#[test]
fn a_revoked_node_gets_nothing_more_and_keeps_its_copy() {
    let rig = sharing_hub();
    let node = Node::paired(&rig);
    let witness = Node::paired(&rig);
    written(&rig.hub_store(TEAM), NAME, BODY);
    joined(&rig, &node, &[TEAM]);
    joined(&rig, &witness, &[TEAM]);
    holds(&node, TEAM, NAME, Some(BODY));

    assert_eq!(rig.revoke(&node.id), StatusCode::NO_CONTENT);
    rig.syncs(&node, false);
    written(&rig.hub_store(TEAM), NAME, FIRST_EDIT);
    holds(&witness, TEAM, NAME, Some(FIRST_EDIT));
    let sync = rig.hub.server.links().unwrap().memory_sync().unwrap();

    assert_eq!(node.file(TEAM, NAME).as_deref(), Some(BODY));
    assert!(node.journal().mirrors(TEAM).unwrap());
    assert!(!sync.collections().unwrap()[&collection(TEAM)].contains(&node.id));
}

/// A share that found the node paired before a removal took its turn saves
/// first, and the removal takes it back, so the node, paired again, is no
/// member.
#[test]
fn a_share_checked_before_a_removal_is_gone_once_the_node_pairs_again() {
    let rig = sharing_hub();
    let node = TestNode::local(Arc::default());
    let open = node.pair(&rig.invite()).unwrap();
    let id = node.id();
    let links = Arc::clone(rig.hub.server.links().unwrap());
    let checked = hold(&links, Pause::Checked);
    let removing = hold(&links, Pause::Removing);

    let (shared, removed) = thread::scope(|scope| {
        let sharing = scope.spawn(|| rig.send(Method::PUT, &member_path(TEAM, &id), None).status);
        checked.wait();
        let removal = scope.spawn(|| rig.remove(&id));
        removing.wait();
        removing.wait();
        checked.wait();
        (sharing.join().unwrap(), removal.join().unwrap())
    });
    node.ended(open);
    let _open = node.pair(&rig.invite()).unwrap();

    assert_eq!(shared, StatusCode::NO_CONTENT);
    assert_eq!(removed, StatusCode::NO_CONTENT);
    let members = links.memory_sync().unwrap().collections().unwrap();
    assert!(
        !members
            .get(&collection(TEAM))
            .is_some_and(|members| members.contains(&id)),
        "{members:?}"
    );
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

#[test]
fn a_forget_the_hub_cannot_take_yet_waits_and_goes_once_it_can() {
    let rig = sharing_hub();
    let node = Node::paired(&rig);
    written(&rig.hub_store(TEAM), NAME, BODY);
    joined(&rig, &node, &[TEAM, TRAIL]);
    holds(&node, TEAM, NAME, Some(BODY));
    let folder = rig.hub_store(TEAM).source().dir().unwrap();
    let aside = folder.with_file_name(MOVED_ASIDE);
    fs::rename(&folder, &aside).unwrap();

    node.store(TEAM).forget(NAME).unwrap();
    trail(&rig, &node, OTHER);
    eventually(NEVER_REFUSED, || {
        node.journal().outbox(TRAIL).unwrap().is_empty()
    });
    let waiting = node.journal().outbox(TEAM).unwrap();
    fs::rename(&aside, &folder).unwrap();
    tell_changed();

    hub_holds(&rig, TEAM, NAME, None);
    assert!(
        waiting
            .iter()
            .any(|change| change.name == NAME && change.forget),
        "{waiting:?}"
    );
    eventually(NEVER_GONE, || {
        node.journal().outbox(TEAM).unwrap().is_empty()
            && entries_of(&MemoryJournal::open(&rig.hub_state()).unwrap(), NAME) == 0
    });
}

#[test]
fn a_node_that_joins_after_a_forget_keeps_its_own_note_of_that_name() {
    let rig = sharing_hub();
    let witness = Node::paired(&rig);
    let node = Node::paired(&rig);
    written(&rig.hub_store(TEAM), NAME, BODY);
    joined(&rig, &witness, &[TEAM]);
    holds(&witness, TEAM, NAME, Some(BODY));
    rig.hub_store(TEAM).forget(NAME).unwrap();
    holds(&witness, TEAM, NAME, None);
    written(&node.store(TEAM), NAME, SECOND_EDIT);

    joined(&rig, &node, &[TEAM]);

    hub_holds(&rig, TEAM, NAME, Some(SECOND_EDIT));
    holds(&witness, TEAM, NAME, Some(SECOND_EDIT));
    assert_eq!(node.file(TEAM, NAME).as_deref(), Some(SECOND_EDIT));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revoked_node_loses_its_memory_channel_and_cannot_open_another() {
    let (mut wire, _) = Wire::hello(true).await;
    wire.send(&put(1, None, BODY)).await;

    assert!(wire.hub.revoke(&wire.process.key).await.unwrap());
    time::timeout(WAIT, async {
        while let Ok(Some(_)) = read_frame(&mut wire.channel).await {}
    })
    .await
    .expect(STILL_SYNCING);

    assert!(open_memory(&wire.process).await.is_err());
    assert!(
        wire.hub
            .memory_sync()
            .unwrap()
            .offered(&wire.process.key)
            .unwrap()
            .is_empty()
    );
    assert_eq!(wire.store().file(NAME).unwrap().as_deref(), Some(BODY));
}

/// A node's link to a server that offers memory sync when `offers`, and
/// serves nothing on it: the server's end, then the node's.
async fn bare_link(offers: bool) -> (Link, Link, TempDir) {
    let state = private_dir();
    let hub = Arc::new(link_hub(&state.path().canonicalize().unwrap()));
    let paired = Paired::with(&hub).await;
    let options = |hello| LinkOptions {
        addresses: Vec::new(),
        hello,
        link_epoch: Counter(FIRST_EPOCH),
        authorize: Arc::new(|_| Ok(())),
    };
    let mut server_hello = hello(
        paired.hub_session.local_identity(),
        random_id().unwrap(),
        ProcessKind::Server,
    );
    if !offers {
        server_hello.features.remove(MEMORY_FEATURE);
    }
    let node_hello = hello(
        paired.identity.public(),
        random_id().unwrap(),
        ProcessKind::Headless,
    );
    let (server, server_driver) = Link::start(paired.hub_session, options(server_hello)).unwrap();
    let (node, node_driver) = Link::start(paired.node_session, options(node_hello)).unwrap();
    tokio::spawn(server_driver);
    tokio::spawn(node_driver);
    (server, node, paired.state)
}

#[test_case(true ; "a_server_that_offers_memory_gets_a_memory_channel")]
#[test_case(false ; "a_server_without_memory_gets_none")]
#[tokio::test(flavor = "multi_thread")]
async fn a_node_opens_a_memory_channel_only_to_a_server_that_offers_memory(offers: bool) {
    let (server, node, state) = bare_link(offers).await;
    let policy = parts(
        &state_dir(&state),
        state.path(),
        LinkService::ALL.into(),
        false,
    )
    .policy;
    let hub = Hub::Paired {
        id: HUB_LABEL.to_owned(),
        label: HUB_LABEL.to_owned(),
    };
    let mut syncing = NodeMemory::new(state_dir(&state))
        .open(&hub, &node, CONTROLLER.to_owned(), &policy)
        .unwrap();

    let opened = time::timeout(WAIT, async {
        tokio::select! {
            opened = server.accept() => Some(opened.unwrap().0.kind),
            ended = &mut syncing => {
                ended.unwrap();
                None
            }
        }
    })
    .await
    .expect(NEVER_DECIDED);

    syncing.abort();
    assert_eq!(
        opened.as_deref(),
        offers.then_some(ChannelKind::Memory.as_str())
    );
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
