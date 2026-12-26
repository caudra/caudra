//! Global memory collections a hub shares with two nodes, each a TUI's
//! linked process with a state of its own. A collection syncs as soon as the
//! hub shares it with a node; the files stay the truth on every machine.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;

use caudra_agent::memory::store::{MemoryStore, collection_dir};
use caudra_agent::memory::sync::{
    Held, HubSync, MEMORY_SYNC_VERSION, NodeSync, Refusal, SharedMeta, SyncFrame,
    create_collection, read_frame, tell_changed, text_hash, write_frame,
};
use caudra_agent::projects::sync as projects_sync;
use caudra_config::LinkService;
use caudra_link::control::{Counter, Hello, MEMORY_FEATURE, Policy, ProcessKind};
use caudra_link::identity::random_id;
use caudra_link::{Channel, ChannelKind, CloseCode, Link, LinkError, LinkOptions, OpenHeader};
use caudra_storage::id::SpaceId;
use caudra_storage::memory_collections::{
    Collection, CollectionDraft, CollectionMeta, CollectionPatch, CollectionStoreError,
    CreateRefusal, CreatedBy,
};
use caudra_storage::memory_journal::{EntryOrigin, MemoryJournal};
use caudra_storage::memory_sync::Queued;
use caudra_storage::project_identity::Target;
use caudra_storage::project_registry::{LOCAL_NODE, ProjectKind};
use caudra_storage::sessions::SessionDatabase;
use caudra_storage::spaces::limits::Limits;
use caudra_storage::spaces::{ALL_SPACES, GENERAL, ItemKind};
use caudra_storage::{StateClass, StateDir};
use futures_lite::io::AsyncWriteExt;
use http::header::IF_MATCH;
use http::{Method, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::test_case;
use tokio::runtime::Handle;
use tokio::{task, time};

use super::headless::{parts, state_dir};
use super::hub_assignments::hold;
use super::relay::{Paired, Process, refusal};
use super::spaces::{ACTOR, NEVER_APPLIED, database, space};
use super::{FIRST_EPOCH, HUB_LABEL, Rig, TestNode, WAIT, eventually, link_hub};
use crate::access::Scope;
use crate::link::dial::{Hub, LinkStore};
use crate::link::headless::{LinkedProcess, pair_hub};
use crate::link::hub_provider_accounts::Pause;
use crate::link::memory::{MAX_MANIFEST_NOTES, NodeMemory};
use crate::link::memory_api::{ASSIGNMENTS_PATH, Assigned, Assignments, MemberOutcome};
use crate::link::{LinkHub, hello};
use crate::test_server::{Reply, TestServer, private_dir};
use crate::{Access, collection_lines};

pub(super) const TEAM: &str = "team";
/// Sorts after [`TEAM`], so a node syncs it last on every wake.
pub(super) const TRAIL: &str = "trail";
pub(super) const NAME: &str = "release.md";
pub(super) const OTHER: &str = "deploy.md";
pub(super) const SETTLED: &str = "settled.md";
pub(super) const BODY: &str = "# Release\nTag from main.";
pub(super) const FIRST_EDIT: &str = "# Release\nTag from main, after the changelog.";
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
pub(super) const NEVER_MIRRORED: &str = "the node never mirrored the collection";
pub(super) const NEVER_REMOVED: &str = "the node never removed the collection";
const NEVER_CREATED: &str = "the hub never created the collection";
const NEVER_TOLD: &str = "the hub never told the node";
/// A collection a node creates.
pub(super) const FRESH: &str = "fresh";
/// The stem of the collections that fill a hub to its cap.
pub(super) const FULL: &str = "full-";
pub(super) const DESCRIPTION: &str = "Release notes the team keeps";
pub(super) const OTHER_DESCRIPTION: &str = "How the team ships";
const CHANGES_FIELD: &str = "changes";
const COLLECTION_FIELD: &str = "collection";
const ADD_FIELD: &str = "add";
pub(super) const REMOVE_FIELD: &str = "remove";

pub(super) fn collection(name: &str) -> Collection {
    Collection::new(name).unwrap()
}

pub(super) fn written(store: &MemoryStore, name: &str, body: &str) {
    store
        .write(name, body, &EntryOrigin::Session(SESSION.to_owned()))
        .unwrap();
}

/// A hub that shares memory, as `caudra serve` does.
pub(super) fn sharing_hub() -> Rig {
    Rig::around(TestServer::start_with_access(Access {
        memory: true,
        ..Access::default()
    }))
}

impl Rig {
    pub(super) fn hub_state(&self) -> StateDir {
        StateDir::from_path(self.hub.state_dir.persistent_path().canonicalize().unwrap())
    }

    pub(super) fn hub_store(&self, name: &str) -> Arc<MemoryStore> {
        MemoryStore::global(&self.hub_state(), &collection(name)).unwrap()
    }

    fn share(&self, name: &str, node: &Node) -> MemberOutcome {
        self.assign(name, &node.id, true)
    }

    fn unshare(&self, name: &str, node: &Node) -> MemberOutcome {
        self.assign(name, &node.id, false)
    }

    /// Adds node `id` to collection `name`'s members, or removes it, at the
    /// catalog's revision, giving the collection its row first.
    pub(super) fn assign(&self, name: &str, id: &str, adding: bool) -> MemberOutcome {
        self.hub_store(name);
        let field = match adding {
            true => ADD_FIELD,
            false => REMOVE_FIELD,
        };
        let changes = json!({ CHANGES_FIELD: [{ COLLECTION_FIELD: name, field: [id] }] });
        let reply = self.matching(
            Method::POST,
            ASSIGNMENTS_PATH,
            &self.catalog_revision(),
            Some(changes),
        );
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let assigned: Assigned = serde_json::from_str(&reply.body).unwrap();
        let [result] = &assigned.results[..] else {
            panic!("{assigned:?}");
        };
        result.outcome
    }

    /// The revision of the hub's memory collections as they stand.
    pub(super) fn catalog_revision(&self) -> String {
        let reply = self.send(Method::GET, ASSIGNMENTS_PATH, None);
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        serde_json::from_str::<Assignments>(&reply.body)
            .unwrap()
            .revision
    }

    /// Sends `method` for `path` with `If-Match` naming `revision`.
    pub(super) fn matching(
        &self,
        method: Method,
        path: &str,
        revision: &str,
        body: Option<Value>,
    ) -> Reply {
        self.hub.send(method, path, |request| {
            let request = request
                .bearer_auth(&self.token)
                .header(IF_MATCH, format!("\"{revision}\""));
            match body {
                Some(body) => request.json(&body),
                None => request,
            }
        })
    }

    pub(super) fn hub_journal(&self) -> MemoryJournal {
        MemoryJournal::open(&self.hub_state()).unwrap()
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

/// A machine paired with the hub, whose TUI links there.
pub(super) struct Node {
    pub(super) id: String,
    linked: Option<LinkedProcess>,
    state: TempDir,
}

impl Node {
    pub(super) fn paired(rig: &Rig) -> Self {
        let state = private_dir();
        let store = LinkStore::open(state.path()).unwrap();
        pair_hub(&store, &rig.invite(), Some(HUB_LABEL), true).unwrap();
        let mut node = Self {
            id: store.identity().public().node_id().to_string(),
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
        let process = LinkedProcess::headless(store, parts).unwrap();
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
        MemoryStore::global(&self.state(), &collection(name)).unwrap()
    }

    fn journal(&self) -> MemoryJournal {
        MemoryJournal::open(&self.state()).unwrap()
    }

    pub(super) fn mirrors(&self, name: &str) -> bool {
        self.journal().mirrors(name).unwrap()
    }

    fn create(&self, name: &str, space: SpaceId) {
        create_collection(
            &self.state(),
            &collection(name),
            &CollectionDraft::default(),
            CreatedBy::Agent,
            space,
        )
        .unwrap();
    }

    fn file(&self, name: &str, note: &str) -> Option<String> {
        self.store(name).file(note).unwrap()
    }

    /// The hub this node mirrors collection `name` from.
    fn hub_of(&self, name: &str) -> String {
        let accepted = self.journal().accepted_collections().unwrap();
        let mirrored = accepted.into_iter().find(|(mirrored, _)| mirrored == name);
        mirrored.unwrap().1
    }

    /// Queues what changed in collection `name` while this node was not
    /// linked, as its next link does first, and answers its outbox.
    fn queued(&self, name: &str) -> Vec<Queued> {
        let sync = NodeSync::open(self.state(), self.hub_of(name)).unwrap();
        sync.collect(&collection(name)).unwrap();
        sync.outbox(&collection(name)).unwrap()
    }
}

/// The hub shares `names` with `node`, which mirrors each.
pub(super) fn joined(rig: &Rig, node: &Node, names: &[&str]) {
    for name in names {
        assert_eq!(rig.share(name, node), MemberOutcome::Added);
        eventually(NEVER_MIRRORED, || node.mirrors(name));
    }
}

/// Waits until `node` holds `body` as `note` of `name`, or none when `None`.
pub(super) fn holds(node: &Node, name: &str, note: &str, body: Option<&str>) {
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

#[test_case(true ; "a_shared_collection_syncs")]
#[test_case(false ; "a_collection_not_shared_sends_nothing")]
fn a_collection_syncs_as_soon_as_the_hub_shares_it(shared: bool) {
    let rig = sharing_hub();
    let node = Node::paired(&rig);
    written(&rig.hub_store(TEAM), NAME, BODY);
    if shared {
        assert_eq!(rig.share(TEAM, &node), MemberOutcome::Added);
    }

    joined(&rig, &node, &[TRAIL]);
    written(&rig.hub_store(TRAIL), NAME, MARK);
    holds(&node, TRAIL, NAME, Some(MARK));

    assert_eq!(node.file(TEAM, NAME).as_deref(), shared.then_some(BODY));
    assert_eq!(node.mirrors(TEAM), shared);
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

/// Says hello, and answers the welcome.
async fn greet(channel: &mut Channel) -> SyncFrame {
    let hello = SyncFrame::Hello {
        v: MEMORY_SYNC_VERSION,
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
        epoch: 1,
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
    /// Links a node, shares [`TEAM`] with it when `shared`, and says hello.
    /// Answers the hub's welcome too.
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
            describe(&hub_state(&state), TEAM, DESCRIPTION);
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
        hub_state(&self.state)
    }

    fn store(&self) -> Arc<MemoryStore> {
        MemoryStore::global(&self.state(), &collection(TEAM)).unwrap()
    }

    fn journal(&self) -> MemoryJournal {
        MemoryJournal::open(&self.state()).unwrap()
    }

    /// Sends `frame`, and answers the next frame the hub sends that is no
    /// note it pushed meanwhile.
    async fn ask(&mut self, frame: &SyncFrame) -> SyncFrame {
        write_frame(&mut self.channel, frame).await.unwrap();
        self.told().await
    }

    /// The next frame the hub sends that is no note it pushed meanwhile.
    async fn told(&mut self) -> SyncFrame {
        loop {
            let frame = next(&mut self.channel).await;
            if !matches!(frame, SyncFrame::Note { .. } | SyncFrame::Forgotten { .. }) {
                return frame;
            }
        }
    }

    fn version(&self, note: &str) -> u64 {
        self.journal()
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
        matches!(&welcome, SyncFrame::Welcome { collections, .. } if collections.is_empty()),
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
    let told = wire.told().await;
    let answer = wire.send(&put(1, None, BODY)).await;

    assert_eq!(
        told,
        SyncFrame::Removed {
            collection: TEAM.to_owned()
        }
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

fn hub_state(root: &TempDir) -> StateDir {
    StateDir::from_path(root.path().canonicalize().unwrap())
}

/// Gives collection `name`'s row on the machine of `state` `description`.
fn describe(state: &StateDir, name: &str, description: &str) {
    let journal = MemoryJournal::open(state).unwrap();
    let rows = journal.collections();
    let scope = collection(name).scope();
    let revision = rows.get(&scope).unwrap().unwrap().revision;
    let patch = CollectionPatch {
        description: Some(description.to_owned()),
        ..CollectionPatch::default()
    };
    rows.update(&scope, revision, &patch, true).unwrap();
}

fn note_path(node: &Node, note: &str) -> PathBuf {
    collection_dir(&node.state(), &collection(TEAM)).join(note)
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

/// How many of note `name`'s entries in [`TEAM`] still hold text: a Forget
/// blanks them.
fn entries_of(journal: &MemoryJournal, name: &str) -> usize {
    entries_in(journal, TEAM, name)
}

/// How many of note `name`'s entries in collection `of` still hold text.
fn entries_in(journal: &MemoryJournal, of: &str, name: &str) -> usize {
    journal
        .entries(&collection(of).scope(), 0)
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
        let sharing = scope.spawn(|| rig.assign(TEAM, &id, true));
        checked.wait();
        let removal = scope.spawn(|| rig.remove(&id));
        removing.wait();
        removing.wait();
        checked.wait();
        (sharing.join().unwrap(), removal.join().unwrap())
    });
    node.ended(open);
    let _open = node.pair(&rig.invite()).unwrap();

    assert_eq!(shared, MemberOutcome::Added);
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
fn the_list_names_each_shared_collections_members_on_the_hub_and_its_hub_on_a_node() {
    let rig = sharing_hub();
    let node = Node::paired(&rig);

    joined(&rig, &node, &[TEAM]);
    let hub_lines = collection_lines(&rig.hub_state()).unwrap();
    let node_lines = collection_lines(&node.state()).unwrap();

    assert!(
        hub_lines.contains(&format!("{TEAM}: {}", node.id)),
        "{hub_lines}"
    );
    assert!(
        node_lines.contains(&format!("{TEAM} from {HUB_LABEL}")),
        "{node_lines}"
    );
}

#[test]
fn a_forget_the_hub_cannot_take_yet_waits_and_goes_once_it_can() {
    let rig = sharing_hub();
    let node = Node::paired(&rig);
    written(&rig.hub_store(TEAM), NAME, BODY);
    joined(&rig, &node, &[TEAM, TRAIL]);
    holds(&node, TEAM, NAME, Some(BODY));
    let folder = rig.hub_store(TEAM).source().dir();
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
    let fallback = Collection::fallback();
    let name = fallback.as_str();
    written(&rig.hub_store(name), NAME, BODY);
    joined(&rig, &witness, &[name]);
    holds(&witness, name, NAME, Some(BODY));
    rig.hub_store(name).forget(NAME).unwrap();
    holds(&witness, name, NAME, None);
    written(&node.store(name), NAME, SECOND_EDIT);

    joined(&rig, &node, &[name]);

    hub_holds(&rig, name, NAME, Some(SECOND_EDIT));
    holds(&witness, name, NAME, Some(SECOND_EDIT));
    assert_eq!(node.file(name, NAME).as_deref(), Some(SECOND_EDIT));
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
            .shared_with(&wire.process.key)
            .unwrap()
            .is_empty()
    );
    assert_eq!(wire.store().file(NAME).unwrap().as_deref(), Some(BODY));
}

/// A node's link to a server that serves nothing on it, where `says` changes
/// both hellos: the server's end, then the node's.
pub(super) async fn bare_link(says: impl Fn(&mut Hello)) -> (Link, Link, TempDir) {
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
    let mut node_hello = hello(
        paired.identity.public(),
        random_id().unwrap(),
        ProcessKind::Headless,
    );
    says(&mut server_hello);
    says(&mut node_hello);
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
    let (server, node, state) = bare_link(|hello| {
        if !offers {
            hello.features.remove(MEMORY_FEATURE);
        }
    })
    .await;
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

/// Collection `name`'s row on the hub. Reading its notes through a store
/// would give the hub a row of its own.
pub(super) fn hub_row(rig: &Rig, name: &str) -> Option<CollectionMeta> {
    rig.hub_journal()
        .collections()
        .get(&collection(name).scope())
        .unwrap()
}

/// The row a node asks the hub to create collection `name` with.
pub(super) fn asked(name: &str) -> SharedMeta {
    SharedMeta {
        epoch: 1,
        name: name.to_owned(),
        description: DESCRIPTION.to_owned(),
        belongs: String::new(),
        excludes: String::new(),
        sensitive: false,
        everywhere: true,
        targets: Vec::new(),
        created_by: CreatedBy::Agent,
        origin_node: None,
        created_ms: 0,
        updated_ms: 0,
        revision: 0,
        space: None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_welcome_carries_the_row_of_each_collection_shared_with_the_node() {
    let (_wire, welcome) = Wire::hello(true).await;

    let SyncFrame::Welcome { v, collections } = welcome else {
        panic!("{NEVER_WELCOMED}: {welcome:?}");
    };
    assert_eq!(v, MEMORY_SYNC_VERSION);
    let [meta] = &collections[..] else {
        panic!("{collections:?}");
    };
    assert_eq!(meta.name, TEAM);
    assert_eq!(meta.description, DESCRIPTION);
    assert_eq!(meta.origin_node, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_row_changed_on_the_hub_reaches_the_node_at_once() {
    let (mut wire, _) = Wire::hello(true).await;

    describe(&wire.state(), TEAM, OTHER_DESCRIPTION);
    let told = wire.told().await;

    assert!(
        matches!(&told, SyncFrame::Meta { collection } if collection.name == TEAM && collection.description == OTHER_DESCRIPTION),
        "{NEVER_TOLD}: {told:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_collection_a_node_asks_for_is_created_and_shared_with_it_alone() {
    let (mut wire, _) = Wire::hello(false).await;
    let node = wire.process.key.clone();

    let answer = wire
        .ask(&SyncFrame::Create {
            collection: SharedMeta {
                created_by: CreatedBy::Operator,
                ..asked(FRESH)
            },
        })
        .await;
    let told = wire.told().await;

    assert_eq!(
        answer,
        SyncFrame::Created {
            collection: FRESH.to_owned(),
            epoch: 1
        }
    );
    assert!(
        matches!(&told, SyncFrame::Meta { collection } if collection.name == FRESH && collection.created_by == CreatedBy::Agent && collection.origin_node.as_deref() == Some(node.as_str()) && collection.description == DESCRIPTION),
        "{NEVER_TOLD}: {told:?}"
    );
    assert_eq!(
        wire.journal().sync_members(FRESH).unwrap(),
        BTreeSet::from([node])
    );
}

#[test_case(CreateRefusal::NameTaken ; "a_name_the_hub_holds")]
#[test_case(CreateRefusal::UnknownProject ; "a_space_of_a_hub_that_does_not_manage_the_node")]
#[test_case(CreateRefusal::CapReached ; "a_hub_at_its_cap")]
#[tokio::test(flavor = "multi_thread")]
async fn a_create_the_hub_cannot_take_is_refused_with_why(reason: CreateRefusal) {
    let (mut wire, _) = Wire::hello(false).await;
    let journal = wire.journal();
    let rows = journal.collections();
    let mut asked = asked(FRESH);
    match reason {
        CreateRefusal::NameTaken => {
            rows.create(
                &collection(FRESH),
                &CollectionDraft::default(),
                CreatedBy::Operator,
                GENERAL,
            )
            .unwrap();
        }
        CreateRefusal::UnknownProject => {
            asked.space = Some(made_space(&wire.state(), TEAM));
        }
        _ => {
            for made in 0.. {
                let name = collection(&format!("{FULL}{made}"));
                match rows.create(
                    &name,
                    &CollectionDraft::default(),
                    CreatedBy::Operator,
                    GENERAL,
                ) {
                    Ok(_) => {}
                    Err(CollectionStoreError::CapReached) => break,
                    Err(error) => panic!("{error}"),
                }
            }
        }
    }

    let answer = wire.ask(&SyncFrame::Create { collection: asked }).await;

    assert_eq!(
        answer,
        SyncFrame::NotCreated {
            collection: FRESH.to_owned(),
            reason
        }
    );
    assert!(journal.sync_members(FRESH).unwrap().is_empty());
}

/// Space `name`, made in the state directory `state`.
fn made_space(state: &StateDir, name: &str) -> SpaceId {
    space(
        &database(state.persistent_path()),
        name,
        ALL_SPACES,
        Limits::default(),
    )
}

fn home(journal: &MemoryJournal, name: &str) -> SpaceId {
    let spaces = journal.spaces().tree().unwrap();
    spaces.home(ItemKind::Memory, name)
}

/// Puts the hub's collection `name` into `space`.
fn place(rig: &Rig, name: &str, space: SpaceId) {
    rig.hub_store(name);
    let journal = rig.hub_journal();
    journal
        .spaces()
        .set_home(ItemKind::Memory, name, space, ACTOR)
        .unwrap();
}

/// A node with the spaces of the hub that manages it, and one of them.
fn divided() -> (Rig, Node, SpaceId) {
    let rig = sharing_hub();
    let space = made_space(&rig.hub_state(), TEAM);
    let node = Node::paired(&rig);
    eventually(NEVER_APPLIED, || {
        let spaces = node.journal().spaces().tree().unwrap();
        spaces.get(space).is_some()
    });
    (rig, node, space)
}

#[test]
fn a_collection_made_in_a_space_stays_in_it_on_the_hub() {
    let (rig, node, space) = divided();

    node.create(FRESH, space);
    eventually(NEVER_MIRRORED, || node.mirrors(FRESH));

    assert_eq!(home(&rig.hub_journal(), FRESH), space);
    assert_eq!(home(&node.journal(), FRESH), space);
}

#[test]
fn a_shared_collection_arrives_in_its_space() {
    let (rig, node, space) = divided();
    place(&rig, TEAM, space);

    joined(&rig, &node, &[TEAM]);
    assert_eq!(home(&node.journal(), TEAM), space);

    rig.unshare(TEAM, &node);
    eventually(NEVER_REMOVED, || !node.mirrors(TEAM));
    assert_eq!(home(&node.journal(), TEAM), GENERAL);
}

#[test]
fn a_collection_that_comes_before_its_space_arrives_in_it() {
    let (rig, node, _) = divided();
    let space = made_space(&rig.hub_state(), TRAIL);
    place(&rig, TEAM, space);
    written(&rig.hub_store(TEAM), NAME, BODY);

    joined(&rig, &node, &[TEAM]);

    holds(&node, TEAM, NAME, Some(BODY));
    assert_eq!(home(&node.journal(), TEAM), space);
}

/// Whoever uses the other space would read them.
#[test_case(true ; "written_by_an_agent")]
#[test_case(false ; "put_there_by_hand")]
fn a_node_keeps_its_default_notes_out_of_another_space(written_here: bool) {
    let (rig, node, space) = divided();
    let fallback = Collection::fallback();
    let name = fallback.as_str();
    if written_here {
        written(&node.store(name), NAME, BODY);
    } else {
        let folder = collection_dir(&node.state(), &fallback);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join(NAME), BODY).unwrap();
    }
    place(&rig, name, space);

    assert_eq!(rig.share(name, &node), MemberOutcome::Added);
    joined(&rig, &node, &[TRAIL]);
    trail(&rig, &node, OTHER);

    assert_eq!(
        node.journal().refused_creates().unwrap(),
        [(name.to_owned(), CreateRefusal::NameTaken.to_string())]
    );
    assert!(!node.mirrors(name));
    assert_eq!(rig.hub_store(name).file(NAME).unwrap(), None);
}

#[test]
fn a_reconnect_keeps_the_mirror_and_unsent_notes() {
    let (rig, mut node, space) = divided();
    place(&rig, TEAM, space);
    written(&rig.hub_store(TEAM), NAME, BODY);
    joined(&rig, &node, &[TEAM]);
    holds(&node, TEAM, NAME, Some(BODY));
    node.unlink(&rig);
    written(&node.store(TEAM), OTHER, FIRST_EDIT);

    let moved = made_space(&rig.hub_state(), TRAIL);
    place(&rig, TEAM, moved);
    node.link(&rig);

    hub_holds(&rig, TEAM, OTHER, Some(FIRST_EDIT));
    eventually(NEVER_APPLIED, || home(&node.journal(), TEAM) == moved);
    assert_eq!(node.file(TEAM, NAME).as_deref(), Some(BODY));
}

#[test_case(true ; "online")]
#[test_case(false ; "offline")]
fn a_collection_a_node_creates_reaches_the_hub_before_its_notes(online: bool) {
    let rig = sharing_hub();
    let mut node = Node::paired(&rig);
    if !online {
        node.unlink(&rig);
    }

    node.create(FRESH, GENERAL);
    written(&node.store(FRESH), NAME, BODY);
    if !online {
        node.link(&rig);
    }
    eventually(NEVER_CREATED, || hub_row(&rig, FRESH).is_some());

    hub_holds(&rig, FRESH, NAME, Some(BODY));
    let row = hub_row(&rig, FRESH).unwrap();
    assert_eq!(row.origin_node.as_deref(), Some(node.id.as_str()));
    assert_eq!(
        rig.hub_journal().sync_members(FRESH).unwrap(),
        BTreeSet::from([node.id.clone()])
    );
    let hub = node.journal().acceptance(FRESH).unwrap().unwrap().hub;
    assert!(node.journal().pending_creates(&hub).unwrap().is_empty());
}

#[test_case(false ; "after_projects_change")]
#[test_case(true ; "edited_before_the_next_link")]
fn an_unknown_project_create_retries_and_stores_the_canonical_target(relink: bool) {
    let rig = sharing_hub();
    let mut node = Node::paired(&rig);
    joined(&rig, &node, &[TRAIL]);
    let database =
        SessionDatabase::open_state(&node.state().for_class(StateClass::Persistent)).unwrap();
    // Synced, so the node never offers them on its projects channel. One it
    // offered after the refusal would let its next create through, and the
    // hub learns `offered` only from the alias this test adds.
    let offered = database
        .project_registry()
        .create(TEAM, ProjectKind::Git, LOCAL_NODE, true)
        .unwrap();
    let target = Target {
        project: offered.id,
        subpath: Some(TRAIL.parse().unwrap()),
    };
    let first = if relink {
        let earlier = database
            .project_registry()
            .create(TRAIL, ProjectKind::Git, LOCAL_NODE, true)
            .unwrap();
        Target {
            project: earlier.id,
            subpath: None,
        }
    } else {
        target.clone()
    };
    create_collection(
        &node.state(),
        &collection(FRESH),
        &CollectionDraft {
            targets: vec![first],
            ..CollectionDraft::default()
        },
        CreatedBy::Agent,
        GENERAL,
    )
    .unwrap();
    eventually(NEVER_REFUSED, || {
        node.journal().refused_creates().unwrap()
            == [(FRESH.to_owned(), CreateRefusal::UnknownProject.to_string())]
    });
    assert!(
        collection_lines(&node.state())
            .unwrap()
            .contains(CreateRefusal::UnknownProject.as_str())
    );
    assert!(hub_row(&rig, FRESH).is_none());
    if relink {
        node.unlink(&rig);
        let journal = node.journal();
        let rows = journal.collections();
        let scope = collection(FRESH).scope();
        let revision = rows.get(&scope).unwrap().unwrap().revision;
        rows.update(
            &scope,
            revision,
            &CollectionPatch {
                targets: Some(vec![target.clone()]),
                ..CollectionPatch::default()
            },
            true,
        )
        .unwrap();
    }
    let hub =
        SessionDatabase::open_state(&rig.hub_state().for_class(StateClass::Persistent)).unwrap();
    let registry = hub.project_registry();
    let canonical = registry
        .create(TEAM, ProjectKind::Git, LOCAL_NODE, true)
        .unwrap()
        .id;
    registry.add_alias(offered.id, canonical).unwrap();
    if relink {
        node.link(&rig);
    } else {
        projects_sync::tell_changed();
    }
    eventually(NEVER_MIRRORED, || node.mirrors(FRESH));
    assert_eq!(
        hub_row(&rig, FRESH).unwrap().targets,
        [Target {
            project: canonical,
            ..target
        }]
    );
    assert!(node.journal().refused_creates().unwrap().is_empty());
}

#[test]
fn a_node_whose_create_the_hub_refuses_keeps_its_notes_and_never_asks_again() {
    let rig = sharing_hub();
    let mut node = Node::paired(&rig);
    joined(&rig, &node, &[TRAIL]);
    rig.hub_journal()
        .collections()
        .create(
            &collection(FRESH),
            &CollectionDraft::default(),
            CreatedBy::Operator,
            GENERAL,
        )
        .unwrap();

    node.create(FRESH, GENERAL);
    written(&node.store(FRESH), NAME, BODY);
    eventually(NEVER_REFUSED, || {
        !node.journal().refused_creates().unwrap().is_empty()
    });
    node.unlink(&rig);
    rig.share(FRESH, &node);
    node.link(&rig);
    trail(&rig, &node, OTHER);

    assert_eq!(
        node.journal().refused_creates().unwrap(),
        [(FRESH.to_owned(), CreateRefusal::NameTaken.to_string())]
    );
    assert_eq!(node.file(FRESH, NAME).as_deref(), Some(BODY));
    assert!(!node.mirrors(FRESH));
    assert_eq!(rig.hub_store(FRESH).file(NAME).unwrap(), None);
    assert!(
        rig.hub_journal()
            .sync_members(FRESH)
            .unwrap()
            .contains(&node.id)
    );
}

#[test_case(false ; "unshared")]
#[test_case(true ; "shared_again")]
fn offline_membership_changes_keep_forgets_but_discard_edits(reshared: bool) {
    let rig = sharing_hub();
    let mut node = Node::paired(&rig);
    written(&rig.hub_store(TEAM), NAME, BODY);
    written(&rig.hub_store(TEAM), OTHER, FIRST_EDIT);
    joined(&rig, &node, &[TEAM]);
    holds(&node, TEAM, NAME, Some(BODY));
    holds(&node, TEAM, OTHER, Some(FIRST_EDIT));
    node.unlink(&rig);
    node.store(TEAM).forget(NAME).unwrap();
    written(&node.store(TEAM), OTHER, SECOND_EDIT);
    assert!(!node.queued(TEAM).is_empty());
    rig.unshare(TEAM, &node);
    if reshared {
        rig.share(TEAM, &node);
    }
    node.link(&rig);
    hub_holds(&rig, TEAM, NAME, None);
    if reshared {
        holds(&node, TEAM, OTHER, Some(FIRST_EDIT));
    }
    assert_eq!(
        rig.hub_store(TEAM).file(OTHER).unwrap().as_deref(),
        Some(FIRST_EDIT)
    );
}

#[test]
fn a_forget_goes_once_the_hub_deleted_its_collection() {
    let rig = sharing_hub();
    let mut node = Node::paired(&rig);
    written(&rig.hub_store(TEAM), NAME, BODY);
    joined(&rig, &node, &[TEAM]);
    holds(&node, TEAM, NAME, Some(BODY));
    let hub = node.hub_of(TEAM);
    node.unlink(&rig);
    node.store(TEAM).forget(NAME).unwrap();
    assert!(!node.queued(TEAM).is_empty());
    let scope = collection(TEAM).scope();
    let revision = {
        let journal = rig.hub_journal();
        let row = journal.collections().get(&scope).unwrap().unwrap();
        row.revision
    };
    let sync = HubSync::open(rig.hub_state()).unwrap();
    sync.delete(&collection(TEAM), revision, true)
        .unwrap()
        .unwrap();

    node.link(&rig);

    eventually(NEVER_REMOVED, || !node.mirrors(TEAM));
    eventually(NEVER_ANSWERED, || {
        node.journal().detached_forgets(&hub).unwrap().is_empty()
    });
}

#[test_case(true ; "while_linked")]
#[test_case(false ; "while_offline")]
fn a_collection_no_longer_shared_goes_from_the_node_with_its_queued_changes(online: bool) {
    let rig = sharing_hub();
    let mut node = Node::paired(&rig);
    written(&rig.hub_store(TEAM), NAME, BODY);
    joined(&rig, &node, &[TEAM]);
    holds(&node, TEAM, NAME, Some(BODY));
    let folder = note_path(&node, NAME).parent().unwrap().to_path_buf();
    if !online {
        node.unlink(&rig);
        written(&node.store(TEAM), NAME, FIRST_EDIT);
        assert!(!node.queued(TEAM).is_empty());
    }

    assert_eq!(rig.unshare(TEAM, &node), MemberOutcome::Removed);
    if !online {
        node.link(&rig);
    }

    eventually(NEVER_REMOVED, || !node.mirrors(TEAM));
    let journal = node.journal();
    assert!(!folder.exists());
    assert!(journal.outbox(TEAM).unwrap().is_empty());
    assert_eq!(entries_of(&journal, NAME), 0);
    assert_eq!(
        journal
            .collections()
            .get(&collection(TEAM).scope())
            .unwrap(),
        None
    );
    assert_eq!(
        rig.hub_store(TEAM).file(NAME).unwrap().as_deref(),
        Some(BODY)
    );
}

#[test]
fn sharing_a_collection_the_node_already_holds_merges_both() {
    let rig = sharing_hub();
    let node = Node::paired(&rig);
    let fallback = Collection::fallback();
    let name = fallback.as_str();
    written(&node.store(name), OTHER, SECOND_EDIT);
    written(&rig.hub_store(name), NAME, BODY);

    joined(&rig, &node, &[name]);

    holds(&node, name, NAME, Some(BODY));
    hub_holds(&rig, name, OTHER, Some(SECOND_EDIT));
    assert_eq!(node.file(name, OTHER).as_deref(), Some(SECOND_EDIT));
}

#[test_case(false ; "source_empty")]
#[test_case(true ; "source_reused")]
fn a_move_on_the_hub_reaches_nodes_as_a_delete_and_a_note_and_its_forget_follows_the_lineage(
    reused: bool,
) {
    let rig = sharing_hub();
    let both = Node::paired(&rig);
    let source_only = Node::paired(&rig);
    written(&rig.hub_store(TEAM), NAME, BODY);
    joined(&rig, &both, &[TEAM, TRAIL]);
    joined(&rig, &source_only, &[TEAM]);
    for node in [&both, &source_only] {
        holds(node, TEAM, NAME, Some(BODY));
    }

    rig.hub_store(TEAM)
        .move_to(NAME, &rig.hub_store(TRAIL), &EntryOrigin::External)
        .unwrap();

    holds(&both, TRAIL, NAME, Some(BODY));
    for node in [&both, &source_only] {
        holds(node, TEAM, NAME, None);
    }
    assert!(!source_only.mirrors(TRAIL));

    if reused {
        written(&rig.hub_store(TEAM), NAME, FIRST_EDIT);
        for node in [&both, &source_only] {
            holds(node, TEAM, NAME, Some(FIRST_EDIT));
        }
    }

    rig.hub_store(TRAIL).forget(NAME).unwrap();

    holds(&both, TRAIL, NAME, None);
    eventually(NEVER_GONE, || {
        entries_in(&both.journal(), TRAIL, NAME) == 0
            && entries_of(&both.journal(), NAME) == usize::from(reused)
            && entries_of(&source_only.journal(), NAME) == usize::from(reused)
    });
}
