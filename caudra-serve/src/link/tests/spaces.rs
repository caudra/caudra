//! The spaces of a hub on the machines it manages, which machines get a
//! session while the hub uses spaces, what becomes of them on a machine that
//! it no longer manages, and what a machine tells its hub of the spaces of its
//! sessions and projects.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::path::Path;
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::extract::Request;
use caudra_agent::memory::sync as memory_sync;
use caudra_agent::peers::hub::WakeRequest;
use caudra_agent::projects::sync::{
    NodeProjects, PROJECTS_SYNC_VERSION, ProjectsFrame, SpacesReport, TreeRefusal, read_frame,
    tell_changed, write_frame,
};
use caudra_config::config_file::CONFIG_FILE;
use caudra_config::limits::{ModelUse, Refusal};
use caudra_config::spaces::{Price, SpaceContext};
use caudra_link::control::{Hello, Message, Policy, SPACES_FEATURE};
use caudra_link::identity::random_id;
use caudra_link::{Channel, ChannelKind, CloseCode, Link, Management, OpenHeader};
use caudra_storage::StateDir;
use caudra_storage::hub_managed::hub_managed_dir;
use caudra_storage::id::{SessionId, SessionRef, SpaceId};
use caudra_storage::project_identity::ProjectId;
use caudra_storage::project_registry::{LOCAL_NODE, ProjectKind};
use caudra_storage::secrets::{list_remembered_secrets, save_remembered_secret};
use caudra_storage::sessions::{SESSIONS_DB_FILE, Session, SessionDatabase};
use caudra_storage::spaces::limits::{Budget, BudgetPeriod, Limits};
use caudra_storage::spaces::{
    ALL_SPACES, GENERAL, HubTree, ItemKind, NewSpace, SpaceError, SpaceSpend, SpaceTree, scoped,
};
use futures_lite::io::{AsyncBufRead, AsyncReadExt, AsyncWriteExt, BufReader, empty, sink};
use http::header::IF_MATCH;
use http::{Method, StatusCode};
use rusqlite::Connection;
use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::{test_case, test_matrix};
use tokio::sync::oneshot::{self, error::TryRecvError};
use tokio::time;
use tracing::subscriber;

use super::hub_provider_accounts::{manage, managed, tell_management};
use super::memory::bare_link;
use super::native::Echo;
use super::projects::bound_folder;
use super::relay::{Paired, Process, ended, hub_hosting};
use super::{
    CWD, ID_FIELD, INITIALIZE, Linked, MODEL, NEVER_FETCHED, NODE_FIELD, NODES_EVENT, ONLINE_FIELD,
    POLL, PROBED_PATH, PROTOCOL_VERSION, Probe, Rig, SAVED_FIELD, Showing, StatusStream,
    StoredMessage, TREE_FIELD, TestNode, WAIT, eventually, link_hub, now_ms,
};
use crate::Access;
use crate::acp_socket::SOCKET_LIMITS;
use crate::events::PROJECTS_EVENT;
use crate::incognito::INCOGNITO_TICKET_PATH;
use crate::link::dial::LinkStore;
use crate::link::linked::{ID_PARAMETER, NODE_REFUSED};
use crate::link::projects::keep_projects;
use crate::link::spaces::UNREAD;
use crate::link::{HubSpaces, LinkHub, Selection, SpacesView};
use crate::manage::library::mirror::MirrorLock;
use crate::node::{AcpClient, Node, NodeLookup};
use crate::projects::PROJECTS_PATH;
use crate::spaces::SPACES_PATH;
use crate::take_over::TAKE_OVER_PATH;
use crate::test_server::{TestServer, private_dir};

pub(super) const ACTOR: &str = "test";
const NAME: &str = "Caudra";
const INNER: &str = "Mobile app";
const COMPUTER: &str = "pc_test";
const PROJECT: &str = "repo";
const SECRET: &str = "TOKEN";
const VALUE: &str = "not-a-real-token";
const EFFORT: &str = "low";
const SESSION_FIELD: &str = "session";
const SPACE_FIELD: &str = "space";
const NEVER_RELEASED: &str = "the machine never ended what its former hub decided";
pub(super) const NEVER_APPLIED: &str = "the machine never applied what its hub decided";
pub(super) const NEVER_SYNCED: &str = "the machine's project never reached its hub";
const NEVER_COUNTED: &str = "a hub and its machines never agreed on what was spent";
const NEVER_TOLD: &str = "the other side of the projects channel fell silent";
const NEVER_FOUND: &str = "the hub does not route to the machine";
const NEVER_ENDED: &str = "the machine kept a chat that the hub had to end";
const NEVER_HEARD: &str = "the prompt never reached the machine";
const NEVER_READY: &str = "the machine never got sessions again";
const NEVER_LOST: &str = "the hub never noticed that the machine's link ended";
const NEVER_LEFT: &str = "the hub never noticed that the machine's projects channel ended";
pub(super) const SPACES_FIELD: &str = "spaces";
const PROJECT_ID_FIELD: &str = "project_id";
const CONFIRMED_FIELD: &str = "confirmed";
pub(super) const BLOCKED_FIELD: &str = "blocked";
const MACHINE: &str = "studio";
const RENAMED: &str = "attic";
const REVISION: u64 = 3;
const PIPE_BYTES: usize = 1024;
const LOG: &str = "log";
const REVISIONS_TABLE: &str = "space_revisions";
const HIDDEN_TABLE: &str = "hidden_space_revisions";
const SAID: &[u8] = b"a prompt";
const WAITING: &str = "studio has not applied your spaces and limits yet. Try again in a moment. If that does not help, update Caudra on studio.";
const TOO_OLD: Unfit = Unfit {
    known: false,
    managed: true,
    refused: None,
    said: "Update Caudra on studio so that agents can work there. Its version does not know spaces and limits.",
};
const NOT_MANAGED: Unfit = Unfit {
    known: true,
    managed: false,
    refused: None,
    said: "Let this hub manage studio so that agents can work there. Spaces and limits apply only on machines that this hub manages.",
};
const OWN_SPACES: Unfit = Unfit {
    known: true,
    managed: true,
    refused: Some(TreeRefusal::OwnSpaces),
    said: "studio has spaces, limits or a permission mode of its own. To keep them, stop managing studio from this hub. To use the spaces of this hub there, stop managing it, delete or reset them there, then manage it again.",
};
const FAILED: Unfit = Unfit {
    known: true,
    managed: true,
    refused: Some(TreeRefusal::Failed),
    said: "studio could not apply the spaces and limits of this hub. It keeps the last ones it could read, and its log says why.",
};

pub(super) fn database(state: &Path) -> SessionDatabase {
    SessionDatabase::open_state(&StateDir::from_path(state.to_owned())).unwrap()
}

fn hub_database(rig: &Rig) -> SessionDatabase {
    database(rig.hub.state_dir.persistent_path())
}

/// Keeps the spaces in `state` from being read, or lets them be read again at
/// the revision they had.
pub(super) fn hide_spaces(state: &StateDir, hidden: bool) {
    let (from, to) = if hidden {
        (REVISIONS_TABLE, HIDDEN_TABLE)
    } else {
        (HIDDEN_TABLE, REVISIONS_TABLE)
    };
    let database = Connection::open(state.persistent_path().join(SESSIONS_DB_FILE)).unwrap();
    let rename = format!("ALTER TABLE {from} RENAME TO {to}");
    database.execute(&rename, []).unwrap();
}

fn tree(node: &TestNode) -> SpaceTree {
    database(node.root()).spaces().tree().unwrap()
}

/// At most `tokens` on each day.
fn at_most(tokens: u64) -> Limits {
    Limits {
        budget: Some(Budget {
            usd: None,
            tokens: Some(tokens),
            per: BudgetPeriod::Day,
        }),
        ..Limits::default()
    }
}

fn charge(database: &SessionDatabase, space: SpaceId, tokens: u64) {
    let spend = SpaceSpend { micros: 0, tokens };
    database.spaces().charge(space, spend).unwrap();
}

/// The tokens spent in `space` and below it.
fn spent(database: &SessionDatabase, space: SpaceId) -> u64 {
    let spaces = database.spaces();
    let within = spaces.tree().unwrap().within(space);
    spaces.spend(&within, 0..u32::MAX.into()).unwrap().tokens
}

/// What a version says that predates spaces.
pub(super) fn knows_no_spaces(hello: &mut Hello) {
    hello.features.remove(SPACES_FEATURE);
}

/// What [`MACHINE`] says of itself, whose version knows spaces when `known`
/// and which its hub manages when `managed`.
fn machine_says(known: bool, managed: bool) -> impl FnOnce(&mut Hello) {
    move |hello| {
        hello.label = Some(MACHINE.parse().unwrap());
        hello.policy = Policy {
            allow_new_sessions: true,
            roots: vec![CWD.to_owned()],
            paused: false,
            ..Policy::default()
        };
        if !known {
            knows_no_spaces(hello);
        }
        if managed {
            hello.management = Management::Managing;
            hello.tenure = Some(random_id().unwrap());
        }
    }
}

/// A hub and a machine it manages.
fn following() -> Linked {
    managed(TestNode::local(Arc::default()).with_store())
}

/// Gives `node` the spaces of the hub `rig` drives, which manages it, where the
/// node does not take them by itself. The lock waits for a settle that still saw
/// no hub manage the node.
fn install(rig: &Rig, node: &TestNode) -> Result<(), SpaceError> {
    let _held = MirrorLock::take(&hub_managed_dir(node.root())).unwrap();
    let (hub, _) = node.trust.managing_hub(now_ms()).unwrap().unwrap();
    let sent = hub_database(rig).spaces().tree_for(&node.id()).unwrap();
    database(node.root()).spaces().install(&hub, &sent)?;
    Ok(())
}

/// A machine with the spaces of the hub that manages it: General, which has
/// limits, and another one.
fn with_spaces() -> (Linked, SpaceId) {
    let linked = following();
    let hub = hub_database(&linked.rig);
    let spaces = hub.spaces();
    let space = spaces.made(NAME);
    spaces.changed(GENERAL, |general| {
        general.limits.effort = Some(EFFORT.into());
    });
    eventually(NEVER_APPLIED, || {
        let tree = tree(&linked.node);
        tree.get(GENERAL).unwrap().limits.effort.is_some()
    });
    (linked, space)
}

fn until_released(node: &TestNode) {
    eventually(NEVER_RELEASED, || {
        let database = database(node.root());
        database.spaces().managed_by().unwrap().is_none()
    });
}

#[test]
fn unlinking_pauses_and_a_lost_link_does_not() {
    let (linked, space) = with_spaces();
    let Linked {
        rig: _rig,
        node,
        open,
        ..
    } = linked;
    let installed = tree(&node);

    node.lose(open);
    let restarted = LinkStore::open(node.root()).unwrap();
    assert_eq!(tree(&node), installed);

    let hub = node.trust.list().unwrap().pop().unwrap();
    restarted.remove(&hub.id).unwrap();
    assert!(tree(&node).get(space).unwrap().paused);
}

#[test]
fn general_runs_on_after_unlinking() {
    let (linked, _) = with_spaces();
    let Linked {
        rig, node, open, ..
    } = &linked;
    let installed = tree(node);

    tell_management(rig, node, open, Management::OptedOut);
    until_released(node);

    assert_eq!(tree(node).get(GENERAL), installed.get(GENERAL));
}

#[test]
fn the_same_hub_takes_over_again_and_another_is_refused() {
    let (linked, space) = with_spaces();
    let Linked {
        rig, node, open, ..
    } = &linked;
    tell_management(rig, node, open, Management::OptedOut);
    until_released(node);

    manage(rig, node, open);
    eventually(NEVER_APPLIED, || !tree(node).get(space).unwrap().paused);

    let other = Rig::start();
    let other_open = node.pair(&other.invite()).unwrap();
    other.until_online(&linked.id, true);
    manage(&other, node, &other_open);
    until_released(node);
    assert!(matches!(install(&other, node), Err(SpaceError::OwnSpaces)));
    assert!(tree(node).get(space).unwrap().paused);
}

pub(super) fn project(database: &SessionDatabase) -> ProjectId {
    database
        .project_registry()
        .create(PROJECT, ProjectKind::Git, LOCAL_NODE, false)
        .unwrap()
        .id
}

/// The next `count` frames on `channel`.
async fn heard(channel: &mut Channel, count: usize) -> Vec<Value> {
    let mut frames = Vec::new();
    for _ in 0..count {
        let frame = time::timeout(WAIT, read_frame(channel))
            .await
            .expect(NEVER_TOLD);
        frames.push(serde_json::to_value(frame.unwrap()).unwrap());
    }
    frames
}

/// What the next `count` frames on `channel` are.
async fn told(channel: &mut Channel, count: usize) -> Vec<String> {
    let frames = heard(channel, count).await;
    let kinds = frames.iter().map(|frame| frame["type"].as_str().unwrap());
    kinds.map(str::to_owned).collect()
}

/// A machine that keeps its projects in step with a hub the test speaks for:
/// the hub's end of their link, the hub's id and the machine's state.
async fn keeping_projects() -> (Link, String, TempDir) {
    let (hub, machine, state) = bare_link(|_| {}).await;
    let root = state.path().canonicalize().unwrap();
    let store = Arc::new(LinkStore::open(&root).unwrap());
    let id = store.pins().unwrap().pop().unwrap().id;
    assert!(store.set_management(&id, Management::Managing).unwrap());
    let manager = id.clone();
    tokio::spawn(async move { keep_projects(&machine, &store, &manager).await });
    (hub, id, state)
}

/// The projects channel that a machine opens on `link`, whose hub welcomes it
/// and sends `tree`.
async fn welcomed(link: &Link, tree: HubTree) -> Channel {
    let opened = time::timeout(WAIT, link.accept()).await.expect(NEVER_TOLD);
    let mut channel = opened.unwrap().1.accept().await.unwrap();
    let welcome = ProjectsFrame::Welcome {
        v: PROJECTS_SYNC_VERSION,
    };
    for frame in [welcome, ProjectsFrame::Spaces(tree)] {
        write_frame(&mut channel, &frame).await.unwrap();
    }
    channel
}

/// Adds a space to the hub `id` that `machine` has too, and answers what the
/// hub sends of its spaces.
fn space_of_hub(id: &str, machine: &SessionDatabase) -> (SpaceId, HubTree) {
    let directory = private_dir();
    let hub = database(directory.path());
    let space = hub.spaces().made(NAME);
    let tree = hub.spaces().tree_for(MACHINE).unwrap();
    machine.spaces().install(id, &tree).unwrap();
    (space, tree)
}

/// A machine with a project that `hub` does not hold yet, its offer of the
/// project, and the channel it opens to offer it on, once the hub sent its
/// spaces there.
async fn offering(hub: &Arc<LinkHub>) -> (Process, ProjectsFrame, Channel) {
    let machine = Process::link_saying(hub, machine_says(true, true)).await;
    let state = StateDir::from_path(machine.state.as_ref().unwrap().path().to_owned());
    project(&database(state.persistent_path()));
    let node = NodeProjects::open(&state, machine.key.clone(), None).unwrap();
    let projects = node.offer(&BTreeSet::new(), false).unwrap();
    let channel = syncing(&machine).await;
    (machine, ProjectsFrame::Offer { projects }, channel)
}

/// The projects channel that `machine` opens, once the hub sent its spaces
/// there.
async fn syncing(machine: &Process) -> Channel {
    let header = OpenHeader::new(
        ChannelKind::Projects,
        random_id().unwrap().to_string(),
        machine.key.clone(),
    );
    let mut channel = machine.link.open(header).await.unwrap();
    let hello = ProjectsFrame::Hello {
        v: PROJECTS_SYNC_VERSION,
    };
    write_frame(&mut channel, &hello).await.unwrap();
    assert_eq!(told(&mut channel, 2).await, ["welcome", "spaces"]);
    channel
}

/// Otherwise the machine would hold a project in another space than the hub
/// does until the spaces reach it.
#[tokio::test(flavor = "multi_thread")]
async fn a_hub_tells_its_spaces_ahead_of_every_project_and_once() {
    let directory = private_dir();
    let hub = Arc::new(link_hub(&directory.path().canonicalize().unwrap()));
    let (machine, offer, mut channel) = offering(&hub).await;
    let database = SessionDatabase::open_state(&hub.store).unwrap();
    let change = |name| {
        let space = database.spaces().made(name);
        charge(&database, space, 1);
    };
    let decide = || assert!(hub.unbind_node_folder(&machine.key, PROJECT));
    let report = ProjectsFrame::Report {
        held: Vec::new(),
        folders: Vec::new(),
    };

    change(NAME);
    write_frame(&mut channel, &report).await.unwrap();
    assert_eq!(told(&mut channel, 3).await, ["spaces", "spent", "registry"]);

    change(INNER);
    decide();
    assert_eq!(told(&mut channel, 3).await, ["spaces", "spent", "unbind"]);

    change(PROJECT);
    write_frame(&mut channel, &offer).await.unwrap();
    assert_eq!(told(&mut channel, 3).await, ["spaces", "spent", "adopted"]);

    write_frame(&mut channel, &report).await.unwrap();
    decide();
    assert_eq!(told(&mut channel, 1).await, ["unbind"]);
}

/// It ignores the answer to its offer meanwhile, so it reports nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_machine_that_refuses_the_spaces_gets_the_ones_after_them() {
    let directory = private_dir();
    let hub = Arc::new(link_hub(&directory.path().canonicalize().unwrap()));
    let (_machine, offer, mut channel) = offering(&hub).await;
    let refusal = SpacesReport {
        refused: Some(TreeRefusal::Failed),
        ..SpacesReport::default()
    };
    for frame in [ProjectsFrame::SpacesReport(refusal), offer] {
        write_frame(&mut channel, &frame).await.unwrap();
    }
    assert_eq!(told(&mut channel, 1).await, ["adopted"]);

    let database = SessionDatabase::open_state(&hub.store).unwrap();
    database.spaces().made(NAME);
    tell_changed();

    assert_eq!(told(&mut channel, 1).await, ["spaces"]);
}

/// A version that does not know a limit leaves when it gets the spaces that
/// have it, and keeps to the ones before.
#[tokio::test(flavor = "multi_thread")]
async fn a_machine_that_leaves_before_it_applies_new_spaces_gets_no_session() {
    let directory = private_dir();
    let hub = Arc::new(link_hub(&directory.path().canonicalize().unwrap()));
    let database = SessionDatabase::open_state(&hub.store).unwrap();
    let change = |name| {
        database.spaces().made(name);
        assert!(hub.spaces().look());
    };

    change(NAME);
    let (machine, _, mut channel) = offering(&hub).await;
    let applied = SpacesReport {
        applied: Some(database.spaces().tree().unwrap().revision()),
        ..SpacesReport::default()
    };
    write_frame(&mut channel, &ProjectsFrame::SpacesReport(applied))
        .await
        .unwrap();
    assert_eq!(blocked_after(&hub, &machine, channel).await, None);

    let without_a_word = syncing(&machine).await;
    assert_eq!(blocked_after(&hub, &machine, without_a_word).await, None);

    change(INNER);
    let new_spaces = syncing(&machine).await;
    let blocked = blocked_after(&hub, &machine, new_spaces).await;
    assert_eq!(blocked.as_deref(), Some(WAITING));
}

/// Why `machine` gets no session once its projects `channel` ended.
async fn blocked_after(hub: &LinkHub, machine: &Process, mut channel: Channel) -> Option<String> {
    channel.close().await.unwrap();
    let left = async {
        while hub.syncs_projects(&machine.key) {
            time::sleep(POLL).await;
        }
    };
    time::timeout(WAIT, left).await.expect(NEVER_LEFT);
    hub.blocked(&machine.key)
}

/// Otherwise the hub would hold what a machine made in a space in General
/// until the report reaches it.
#[tokio::test(flavor = "multi_thread")]
async fn a_machine_tells_which_space_its_projects_are_in_before_it_offers_them() {
    let (hub, _, state) = keeping_projects().await;
    project(&database(state.path()));

    let mut channel = welcomed(&hub, HubTree::default()).await;

    assert_eq!(
        told(&mut channel, 3).await,
        ["hello", "spaces_report", "offer"]
    );
}

/// Its hub forgets a folder that a report leaves out.
#[tokio::test(flavor = "multi_thread")]
async fn the_first_report_of_a_machine_has_its_folders_of_every_space() {
    let (hub, id, state) = keeping_projects().await;
    let machine = database(state.path());
    let (space, tree) = space_of_hub(&id, &machine);
    let project = project(&machine);
    let registry = machine.project_registry();
    registry.place(project, space).unwrap();
    registry.mark_synced(project).unwrap();
    bound_folder(&StateDir::from_path(state.path().to_owned()), project);

    let mut channel = welcomed(&hub, tree).await;

    let opening = ["hello", "spaces_report", "spent"];
    assert_eq!(told(&mut channel, 3).await, opening);
    let report = heard(&mut channel, 1).await;
    assert_eq!(report[0]["folders"][0]["project"], project.to_string());
}

/// Its hub was restored from a backup that lacks a space, and then got the
/// space back.
#[tokio::test(flavor = "multi_thread")]
async fn a_machine_that_refuses_the_spaces_syncs_anew_once_they_apply() {
    let (hub, id, state) = keeping_projects().await;
    let (_, tree) = space_of_hub(&id, &database(state.path()));
    let opening = ["hello", "spaces_report", "spent", "report"];
    let mut channel = welcomed(&hub, HubTree::default()).await;
    assert_eq!(told(&mut channel, 4).await, opening);

    let registry = ProjectsFrame::Registry {
        aliases: Vec::new(),
        projects: Vec::new(),
    };
    for frame in [registry, ProjectsFrame::Spaces(tree.clone())] {
        write_frame(&mut channel, &frame).await.unwrap();
    }

    assert_eq!(told(&mut channel, 1).await, ["spaces_report"]);
    assert_eq!(read_frame(&mut channel).await.unwrap(), None);
    let mut channel = welcomed(&hub, tree).await;
    assert_eq!(told(&mut channel, 4).await, opening);
}

/// The machine's project reaches its hub whatever either knows of spaces, and
/// only after every frame before it.
#[test_case(|_| {}, |_| {}, true; "both know spaces")]
#[test_case(|_| {}, knows_no_spaces, false; "an older machine")]
#[test_case(knows_no_spaces, |_| {}, false; "an older hub")]
fn a_peer_without_the_feature_gets_no_new_frame(
    hub_says: fn(&mut Hello),
    machine_says: fn(&mut Hello),
    told: bool,
) {
    let rig = Rig::start();
    rig.hub.server.links().unwrap().say(hub_says);
    let node = TestNode::local(Arc::default()).with_store();
    let Linked {
        rig, node, open, ..
    } = Linked::around(rig, node.saying(machine_says));
    manage(&rig, &node, &open);
    let hub = hub_database(&rig);
    let spaces = hub.spaces();
    let first = spaces.made(NAME);
    install(&rig, &node).unwrap();
    let second = spaces.made(INNER);
    spaces.changed(second, |second| second.parent = Some(first));
    let machine = database(node.root());
    let homes = BTreeMap::from([(COMPUTER.to_owned(), first)]);
    machine
        .spaces()
        .take_homes(ItemKind::Computer, &homes, ACTOR)
        .unwrap();
    let project = project(&machine);

    node.lose(open);
    let _open = node.reconnect(&rig.hub).unwrap();
    eventually(NEVER_SYNCED, || {
        let synced = machine.project_registry().get(project).unwrap();
        synced.is_some_and(|project| project.synced)
    });

    let home = spaces.tree().unwrap().home(ItemKind::Computer, COMPUTER);
    assert_eq!(home == first, told);
    assert_eq!(tree(&node).get(second).is_some(), told);
}

/// Another process writes the change, so nothing tells the hub of it.
#[test]
fn a_change_on_the_hub_applies_on_the_machine() {
    let linked = following();
    let hub = hub_database(&linked.rig);
    let spaces = hub.spaces();
    let space = spaces.made(NAME);
    eventually(NEVER_APPLIED, || tree(&linked.node).get(space).is_some());

    spaces.changed(space, |space| space.limits.effort = Some(EFFORT.into()));
    eventually(NEVER_APPLIED, || {
        let tree = tree(&linked.node);
        tree.get(space).unwrap().limits.effort.as_deref() == Some(EFFORT)
    });
}

#[test]
fn applied_spaces_wake_the_collections_that_came_before_them() {
    let linked = following();
    let woken = memory_sync::changed();

    hub_database(&linked.rig).spaces().made(NAME);

    let woken = async { time::timeout(WAIT, woken).await.is_ok() };
    assert!(linked.rig.hub.block_on(woken), "{NEVER_APPLIED}");
}

#[test]
fn an_offline_machine_enforces_and_catches_up() {
    let Linked {
        rig, node, open, ..
    } = following();
    let hub = hub_database(&rig);
    let space = NewSpace {
        name: NAME.into(),
        parent: ALL_SPACES,
        limits: at_most(100),
        default_mode: None,
    };
    let space = hub.spaces().create(space, ACTOR).unwrap().id;
    charge(&hub, space, 40);
    tell_changed();
    let machine = database(node.root());
    eventually(NEVER_COUNTED, || spent(&machine, space) == 40);

    node.lose(open);
    let state = StateDir::from_path(node.root().to_owned());
    let agent = SpaceContext::enter(&state, None, space).unwrap();
    let ask = || agent.check_request(ModelUse::Chat, MODEL, Price::Known);
    ask().unwrap();
    charge(&machine, space, 60);
    assert!(matches!(ask(), Err(Refusal::Spent { .. })));

    hub.spaces()
        .changed(space, |space| space.limits = at_most(200));
    let _open = node.reconnect(&rig.hub).unwrap();
    eventually(NEVER_COUNTED, || spent(&hub, space) == 100);
    eventually(NEVER_APPLIED, || ask().is_ok());
}

#[test]
fn two_machines_spend_once() {
    let Linked {
        rig, node, open, ..
    } = following();
    let other = TestNode::local(Arc::default()).with_store();
    let other_open = other.pair(&rig.invite()).unwrap();
    rig.until_online(&other.id(), true);
    manage(&rig, &other, &other_open);
    let databases = [
        hub_database(&rig),
        database(node.root()),
        database(other.root()),
    ];
    let [hub, machine, second] = &databases;
    let spaces = hub.spaces();
    let [outer, inner] = [NAME, INNER].map(|name| spaces.made(name));
    spaces.changed(outer, |space| space.limits = at_most(1_000));
    spaces.changed(inner, |space| space.parent = Some(outer));
    let agree_on = |tokens| {
        eventually(NEVER_COUNTED, || {
            tell_changed();
            databases
                .iter()
                .all(|database| spent(database, outer) == tokens)
        });
    };
    agree_on(0);
    charge(machine, inner, 1);
    charge(second, outer, 10);
    charge(hub, inner, 100);
    agree_on(111);

    node.lose(open);
    let _open = node.reconnect(&rig.hub).unwrap();
    charge(hub, inner, 100);
    agree_on(211);
}

/// What applies a deletion commits before any file moves, so a process that
/// stops in between leaves the secrets of the space to the next one. Without a
/// link store the machine takes no spaces by itself.
#[test]
fn the_next_start_moves_the_secrets_of_a_deleted_space() {
    let Linked { rig, node, .. } = &managed(TestNode::local(Arc::default()));
    let hub = hub_database(rig);
    let [gone, heir] = [NAME, INNER].map(|name| hub.spaces().made(name));
    install(rig, node).unwrap();
    let machine = StateDir::from_path(node.root().to_owned());
    save_remembered_secret(&machine, &scoped(gone, SECRET), VALUE).unwrap();
    hub.spaces().delete(gone, heir, ACTOR).unwrap();
    install(rig, node).unwrap();
    assert!(list_remembered_secrets(&machine, heir).unwrap().is_empty());

    LinkStore::open(node.root()).unwrap();

    assert_eq!(
        list_remembered_secrets(&machine, heir).unwrap(),
        BTreeSet::from([SECRET.to_owned()])
    );
}

/// A session's way to a machine.
#[derive(Clone, Copy)]
enum Entrance {
    /// A page, or the command line.
    Acp,
    /// An agent that mail wakes.
    Agent,
    Incognito,
    /// A TUI on the hub's machine.
    Native,
    /// A page that takes a session from a terminal there.
    TakeOver,
}

/// What became of a session that was asked for.
#[derive(Debug, PartialEq)]
enum Opened {
    /// The machine heard of it.
    There,
    Ended(CloseCode),
    /// Whoever asked was told why not.
    Told(String),
}

/// What keeps a machine from enforcing the spaces, and what its hub says then.
struct Unfit {
    known: bool,
    managed: bool,
    refused: Option<TreeRefusal>,
    said: &'static str,
}

/// A machine linked to a hub over memory, which takes every channel, and a
/// TUI on the hub's machine.
struct Machine {
    hub: Arc<LinkHub>,
    own: Arc<Echo>,
    state: TempDir,
    process: Process,
    session: SessionId,
    tui: Process,
}

impl Machine {
    /// Links a machine that [`machine_says`] describes.
    async fn linked(known: bool, managed: bool) -> Self {
        let (hub, own, state) = hub_hosting(SessionId::generate());
        let process = Process::link_saying(&hub, machine_says(known, managed)).await;
        let session = SessionId::generate();
        process.announce(&hub, session).await;
        let tui = Process::sharing(&hub, &state).await;
        Self {
            hub,
            own,
            state,
            process,
            session,
            tui,
        }
    }

    /// Adds space `name` to the hub, which notices.
    fn add_space(&self, name: &str) {
        let database = SessionDatabase::open_state(&self.hub.store).unwrap();
        database.spaces().made(name);
        assert!(self.hub.spaces().look());
    }

    /// Has the machine tell what became of the spaces.
    fn report(&self, applied: Option<u64>, refused: Option<TreeRefusal>) {
        let report = SpacesReport {
            applied,
            refused,
            ..SpacesReport::default()
        };
        self.hub.note_spaces(&self.process.key, &report);
    }

    /// Where the machine stands with the spaces, as the hub lists it and
    /// tells every page.
    async fn listed(&self) -> Option<SpacesView> {
        let nodes = self.hub.views().await.unwrap();
        let listed = nodes.into_iter().find(|node| node.id == self.process.key);
        let spaces = listed.unwrap().spaces;
        assert_eq!(self.hub.presences()[&self.process.key].spaces, spaces);
        spaces
    }

    async fn node(&self) -> Arc<dyn Node> {
        let any = Selection::default();
        let NodeLookup::Found(node, _) = self.hub.lookup(&self.process.key, &any).await else {
            panic!("{NEVER_FOUND}");
        };
        node
    }

    /// Opens a chat on the machine that says `input`, and answers what tells
    /// why it ended.
    async fn chat(
        &self,
        input: impl AsyncBufRead + Unpin + Send + 'static,
    ) -> oneshot::Receiver<CloseCode> {
        let client = AcpClient {
            input: Box::new(input),
            output: Box::new(sink()),
            max_line: SOCKET_LIMITS.max_frame_bytes,
            controller: ACTOR.to_owned(),
            on_behalf_of: None,
            session: None,
        };
        self.node().await.connect_acp(client).unwrap()
    }

    /// Asks for `path`, which the machine refuses once it hears of it.
    async fn request(&self, path: &str) -> Opened {
        let request = Request::post(path).body(Body::empty()).unwrap();
        let answer = self.node().await.http(request).await;
        let body = to_bytes(answer.into_body(), usize::MAX).await.unwrap();
        match str::from_utf8(&body).unwrap() {
            NODE_REFUSED => Opened::There,
            said => Opened::Told(said.trim_end().to_owned()),
        }
    }

    /// Asks for a session at `entrance`.
    async fn ask(&mut self, entrance: Entrance) -> Opened {
        match entrance {
            Entrance::Acp => {
                let ended = self.chat(empty()).await;
                tokio::select! {
                    _ = self.process.held() => Opened::There,
                    code = ended => Opened::Ended(code.unwrap()),
                }
            }
            Entrance::Agent => {
                let own: Arc<dyn Node> = Arc::clone(&self.own) as _;
                let host = self.hub.agent_host(&self.process.key, CWD, true, &own);
                match host.await {
                    Ok(_) => Opened::There,
                    Err(WakeRequest::Deferred { reason }) => Opened::Told(reason),
                    Err(refused) => panic!("{refused:?}"),
                }
            }
            Entrance::Incognito => self.request(INCOGNITO_TICKET_PATH).await,
            Entrance::Native => match self.tui.open(&self.process.key, self.session).await {
                Ok(_) => Opened::There,
                Err(error) => Opened::Ended(error.close_code()),
            },
            Entrance::TakeOver => {
                let session = SessionRef::from(self.session).to_string();
                self.request(&TAKE_OVER_PATH.replace(ID_PARAMETER, &session))
                    .await
            }
        }
    }
}

#[test_matrix(
    [Entrance::Acp, Entrance::Agent, Entrance::Incognito, Entrance::Native, Entrance::TakeOver],
    [TOO_OLD, NOT_MANAGED, OWN_SPACES, FAILED]
)]
#[tokio::test(flavor = "multi_thread")]
async fn a_machine_that_cannot_enforce_gets_no_session(entrance: Entrance, unfit: Unfit) {
    let mut machine = Machine::linked(unfit.known, unfit.managed).await;
    machine.add_space(NAME);
    machine.report(None, unfit.refused);
    let said = unfit.said.to_owned();

    let blocked = SpacesView {
        confirmed: None,
        blocked: Some(said.clone()),
    };
    assert_eq!(machine.listed().await, Some(blocked));
    let expected = match entrance {
        Entrance::Acp | Entrance::Native => Opened::Ended(CloseCode::PolicyDenied),
        Entrance::Agent | Entrance::Incognito | Entrance::TakeOver => Opened::Told(said),
    };
    assert_eq!(machine.ask(entrance).await, expected);
    assert!(machine.process.held_none());
}

#[test_matrix(
    [Entrance::Acp, Entrance::Agent, Entrance::Incognito, Entrance::Native, Entrance::TakeOver],
    [TOO_OLD, NOT_MANAGED]
)]
#[tokio::test(flavor = "multi_thread")]
async fn nothing_changes_while_spaces_are_unused(entrance: Entrance, unfit: Unfit) {
    let mut machine = Machine::linked(unfit.known, unfit.managed).await;

    assert_eq!(machine.ask(entrance).await, Opened::There);
    assert_eq!(machine.listed().await, None);
    let stops = json!([{ NODE_FIELD: machine.process.key, BLOCKED_FIELD: unfit.said }]);
    assert_eq!(serde_json::to_value(machine.hub.unfit()).unwrap(), stops);
}

/// The machines that the preview of `change` names, made from the spaces as
/// they are now.
fn stopped_by(rig: &Rig, (method, path, change): (Method, &str, Value)) -> Value {
    let revision = hub_database(rig).spaces().revision().unwrap();
    let path = format!("{path}?preview=true");
    let previewed = rig.hub.send(method, &path, |request| {
        let request = request.bearer_auth(&rig.token).json(&change);
        request.header(IF_MATCH, format!("\"{revision}\""))
    });
    assert_eq!(previewed.status, StatusCode::OK, "{}", previewed.body);
    let mut previewed: Value = serde_json::from_str(&previewed.body).unwrap();
    previewed["machines"].take()
}

#[test]
fn first_use_names_machines_that_open_no_more_sessions() {
    let config = private_dir();
    let hub = TestServer::start_with_access(Access {
        config_path: Some(config.path().join(CONFIG_FILE)),
        ..Access::default()
    });
    let node = TestNode::local(Arc::default()).with_store();
    let Linked {
        rig, node, open, ..
    } = &Linked::around(Rig::around(hub), node);
    manage(rig, node, open);
    let other = TestNode::local(Arc::default())
        .saying(|hello| hello.label = Some(MACHINE.parse().unwrap()));
    let _other_open = other.pair(&rig.invite()).unwrap();
    rig.until_online(&other.id(), true);
    let add = |name| {
        let space = json!({ "name": name, "parent": ALL_SPACES });
        (Method::POST, SPACES_PATH, space)
    };
    let nobody = json!([]);

    let stops = json!([{ NODE_FIELD: other.id(), BLOCKED_FIELD: NOT_MANAGED.said }]);
    eventually(NEVER_APPLIED, || stopped_by(rig, add(NAME)) == stops);
    let general = format!("{SPACES_PATH}/{GENERAL}");
    let asks = json!({ "default_mode": "ask" });
    assert_eq!(stopped_by(rig, (Method::PATCH, &general, asks)), nobody);

    hub_database(rig).spaces().made(NAME);
    assert_eq!(stopped_by(rig, add(INNER)), nobody);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_open_chat_ends_when_spaces_come_into_use() {
    let mut machine = Machine::linked(false, false).await;
    let chat = machine.chat(empty()).await;
    let _chat = machine.process.held().await;
    let attached = machine.tui.open(&machine.process.key, machine.session);
    let mut attached = attached.await.unwrap();
    let _attached = machine.process.held().await;

    machine.add_space(NAME);

    let why = time::timeout(WAIT, chat).await.expect(NEVER_ENDED);
    assert_eq!(why, Ok(CloseCode::PolicyDenied));
    assert_eq!(ended(&mut attached).await, Some(CloseCode::PolicyDenied));
}

/// What it applied counts only while this hub manages it.
#[tokio::test(flavor = "multi_thread")]
async fn a_machine_its_hub_no_longer_manages_loses_its_chats() {
    let mut machine = Machine::linked(true, true).await;
    machine.add_space(NAME);
    machine.report(Some(REVISION), None);
    let chat = machine.chat(empty()).await;
    let _chat = machine.process.held().await;

    let stopped = Message::Management {
        management: Management::OptedOut,
        tenure: None,
    };
    machine.process.link.control().send(stopped).unwrap();

    let why = time::timeout(WAIT, chat).await.expect(NEVER_ENDED);
    assert_eq!(why, Ok(CloseCode::PolicyDenied));
    let unmanaged = SpacesView {
        confirmed: Some(REVISION),
        blocked: Some(NOT_MANAGED.said.to_owned()),
    };
    assert_eq!(machine.listed().await, Some(unmanaged));
}

/// Waits until `hub` counts `links` of the machine `id`.
async fn until_linked(hub: &LinkHub, id: &str, links: usize) {
    let counted = || {
        let linked = hub.linked();
        linked.get(id).map_or(0, |machine| machine.instances.len())
    };
    let linked = async {
        while counted() < links {
            time::sleep(POLL).await;
        }
    };
    time::timeout(WAIT, linked).await.expect(NEVER_FOUND);
}

/// Neither the first space nor an edit that the machine has not applied yet
/// nor a second process that links for mail alone, which reports nothing.
#[tokio::test(flavor = "multi_thread")]
async fn an_edit_elsewhere_interrupts_nothing() {
    let mut machine = Machine::linked(true, true).await;
    machine.report(Some(REVISION), None);
    let (input, mut says) = piper::pipe(PIPE_BYTES);
    let _ended = machine.chat(BufReader::new(input)).await;
    let (_, mut chat) = machine.process.held().await;

    machine.add_space(NAME);
    machine.add_space(INNER);
    let _mail = machine.process.relinked_for_mail(&machine.hub).await;
    until_linked(&machine.hub, &machine.process.key, 2).await;

    let applied = SpacesView {
        confirmed: Some(REVISION),
        blocked: None,
    };
    assert_eq!(machine.listed().await, Some(applied));
    says.write_all(SAID).await.unwrap();
    let mut heard = [0; SAID.len()];
    let hearing = time::timeout(WAIT, chat.read_exact(&mut heard));
    hearing.await.expect(NEVER_HEARD).unwrap();
    assert_eq!(heard, SAID);
}

/// The hello of such a process says that no hub manages the machine.
#[tokio::test(flavor = "multi_thread")]
async fn a_process_linked_for_mail_alone_leaves_its_machine_managed() {
    let mut machine = Machine::linked(true, true).await;
    machine.add_space(NAME);
    machine.report(Some(REVISION), None);
    let mut chat = machine.chat(empty()).await;
    let _chat = machine.process.held().await;
    let records = || machine.hub.pairing.registry.list().unwrap();
    let managed = records();

    let _mail = machine.process.relinked_for_mail(&machine.hub).await;
    until_linked(&machine.hub, &machine.process.key, 2).await;

    assert_eq!(records(), managed);
    assert_eq!(machine.ask(Entrance::Acp).await, Opened::There);
    assert_eq!(chat.try_recv(), Err(TryRecvError::Empty));
}

/// It reports nothing over such a link, and its mail says why it waits.
#[tokio::test(flavor = "multi_thread")]
async fn a_machine_linked_for_mail_alone_is_not_called_outdated() {
    let machine = Machine::linked(true, true).await;
    machine.add_space(NAME);
    let restarted = Arc::new(link_hub(&machine.state.path().canonicalize().unwrap()));

    let mail = machine.process.relinked_for_mail(&restarted).await;
    until_linked(&restarted, &mail.key, 1).await;

    assert_eq!(restarted.blocked(&mail.key).as_deref(), Some(WAITING));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newer_process_linked_for_mail_alone_hides_no_outdated_one() {
    let machine = Machine::linked(false, true).await;
    machine.add_space(NAME);

    let _mail = machine.process.relinked_for_mail(&machine.hub).await;
    until_linked(&machine.hub, &machine.process.key, 2).await;

    let blocked = machine.hub.blocked(&machine.process.key);
    assert_eq!(blocked.as_deref(), Some(TOO_OLD.said));
}

/// The hub started just now and has not looked at its spaces yet.
#[tokio::test(flavor = "multi_thread")]
async fn a_machine_is_held_to_the_spaces_from_its_first_link_on() {
    let (hub, _own, _state) = hub_hosting(SessionId::generate());
    let database = SessionDatabase::open_state(&hub.store).unwrap();
    database.spaces().made(NAME);

    let machine = Process::link_saying(&hub, machine_says(true, true)).await;
    until_linked(&hub, &machine.key, 1).await;

    assert_eq!(hub.blocked(&machine.key).as_deref(), Some(WAITING));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_link_waits_for_its_tree() {
    let mut machine = Machine::linked(true, true).await;
    machine.add_space(NAME);
    machine.report(Some(REVISION), None);
    let stands = |blocked: Option<&str>| {
        Some(SpacesView {
            confirmed: Some(REVISION),
            blocked: blocked.map(str::to_owned),
        })
    };
    assert_eq!(machine.listed().await, stands(None));

    let relinked = machine
        .process
        .relinked_saying(&machine.hub, machine_says(true, true));
    machine.process = relinked.await;
    let session = SessionId::generate();
    machine.process.announce(&machine.hub, session).await;
    assert_eq!(machine.listed().await, stands(Some(WAITING)));

    let (hub, node) = (Arc::clone(&machine.hub), machine.process.key.clone());
    let applied = SpacesReport {
        applied: Some(REVISION),
        ..SpacesReport::default()
    };
    let (opened, ()) = tokio::join!(machine.ask(Entrance::Acp), async {
        hub.note_spaces(&node, &applied)
    });
    assert_eq!(opened, Opened::There);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_renamed_machine_is_blocked_under_its_new_name() {
    let machine = Machine::linked(false, false).await;
    machine.add_space(NAME);

    let label = Some(RENAMED.to_owned());
    let renamed = machine.hub.change(&machine.process.key, label, None);
    let renamed = renamed.await.unwrap().unwrap();

    let blocked = SpacesView {
        confirmed: None,
        blocked: Some(TOO_OLD.said.replace(MACHINE, RENAMED)),
    };
    assert_eq!(renamed.spaces, Some(blocked.clone()));
    assert_eq!(machine.listed().await, Some(blocked));
}

/// The page says that it is offline, and what blocks it can change until it
/// links again.
#[tokio::test(flavor = "multi_thread")]
async fn a_machine_that_is_not_linked_is_not_called_blocked() {
    let machine = Machine::linked(false, false).await;
    machine.add_space(NAME);
    let never_linked = Paired::with(&machine.hub).await;
    let lost = async {
        while !machine.hub.linked()[&machine.process.key]
            .instances
            .is_empty()
        {
            time::sleep(POLL).await;
        }
    };

    machine.process.lose();
    time::timeout(WAIT, lost).await.expect(NEVER_LOST);

    let nodes = machine.hub.views().await.unwrap();
    let never_linked = never_linked.identity.public().node_id().to_string();
    for id in [never_linked, machine.process.key.clone()] {
        let listed = nodes.iter().find(|node| node.id == id).unwrap();
        assert_eq!(listed.spaces, Some(SpacesView::default()));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_blocked_machine_still_serves_its_files() {
    let machine = Machine::linked(false, false).await;
    machine.add_space(NAME);

    assert_eq!(machine.request(PROBED_PATH).await, Opened::There);
}

/// It reads the spaces of the hub itself.
#[tokio::test(flavor = "multi_thread")]
async fn a_process_on_the_hubs_machine_is_never_held_back() {
    let machine = Machine::linked(true, true).await;
    machine.add_space(NAME);
    let session = SessionId::generate();
    machine.tui.announce(&machine.hub, session).await;
    let other = Process::sharing(&machine.hub, &machine.state).await;

    let opened = other.open(&machine.tui.key, session).await;

    assert!(opened.is_ok(), "{:?}", opened.err());
    assert_eq!(machine.hub.presences()[&machine.tui.key].spaces, None);
}

/// Over real links, from the change on the hub to the prompt on the machine.
#[test]
fn a_machine_gets_sessions_once_it_applied_the_spaces() {
    let Linked {
        rig,
        node,
        open,
        id,
    } = following();
    let mut stream = StatusStream::open(&rig);
    stream.presence(&rig, NODES_EVENT, &id);
    let hub = hub_database(&rig);
    hub.spaces().made(NAME);
    assert!(rig.hub.server.links().unwrap().spaces().look());
    let revision = hub.spaces().tree().unwrap().revision();
    let applied = json!({ CONFIRMED_FIELD: revision, BLOCKED_FIELD: null });

    stream.until(&rig, |_, told| {
        told[NODE_FIELD] == id && told[SPACES_FIELD] == applied
    });
    node.lose(open);
    rig.until_online(&id, false);
    assert_eq!(rig.node(&id).unwrap()[SPACES_FIELD], applied);

    let _open = node.reconnect(&rig.hub).unwrap();
    eventually(NEVER_READY, || {
        let listed = rig.node(&id).unwrap();
        listed[ONLINE_FIELD] == true && listed[SPACES_FIELD] == applied
    });
    let mut chat = rig.open_acp(&id);
    let initialize = json!({
        "jsonrpc": "2.0",
        ID_FIELD: 1,
        "method": INITIALIZE,
        "params": { "protocolVersion": PROTOCOL_VERSION },
    });
    let answers = rig.exchange(&mut chat, initialize);
    assert_eq!(
        answers[0]["result"]["protocolVersion"],
        json!(PROTOCOL_VERSION)
    );
}

#[test]
fn the_log_says_once_each_time_that_the_spaces_cannot_be_read() {
    let directory = private_dir();
    let state = StateDir::from_path(directory.path().to_owned());
    database(directory.path());
    let log = directory.path().join(LOG);
    let written = Arc::new(File::create(&log).unwrap());
    let logger = tracing_subscriber::fmt().with_writer(written).finish();
    let spaces = HubSpaces::new(state.clone());

    subscriber::with_default(logger, || {
        for _ in 0..2 {
            hide_spaces(&state, true);
            assert!(spaces.look() && spaces.look());
            hide_spaces(&state, false);
            assert!(!spaces.look());
        }
    });

    let logged = fs::read_to_string(log).unwrap();
    assert_eq!(logged.matches(UNREAD).count(), 2);
}

#[test]
fn a_moved_session_is_told_again() {
    let showing = Arc::new(Showing::default());
    let linked = managed(TestNode::showing(Arc::clone(&showing) as _).with_store());
    let space = hub_database(&linked.rig).spaces().made(NAME);
    eventually(NEVER_APPLIED, || tree(&linked.node).get(space).is_some());
    let mut session = Session::<StoredMessage, Value, Value>::new(MODEL, CWD);
    session.set_space(Some(GENERAL));
    let mut node = database(linked.node.root());
    node.save(&session, None).unwrap();
    showing.add(session.id);
    let mut stream = StatusStream::open(&linked.rig);
    let mut told = |field: &str| {
        stream.until(&linked.rig, |_, status| {
            status[SESSION_FIELD] == session.id.to_string() && status.get(field).is_some()
        })
    };
    let in_general = told(SAVED_FIELD);

    node.spaces()
        .move_sessions(&[session.id], space, ACTOR)
        .unwrap();
    let moved = told(SPACE_FIELD);

    assert_eq!(in_general.get(SPACE_FIELD), None);
    assert_eq!(moved[SPACE_FIELD], space.to_string());
}

#[test]
fn a_machines_lists_are_fetched_again_as_its_spaces_change() {
    let probe = Arc::new(Probe::default());
    let node = TestNode::probing(Arc::clone(&probe));
    let database = database(node.root());
    let _linked = Linked::start_with(node);
    let fetched = |times| {
        eventually(NEVER_FETCHED, || probe.asked(PROJECTS_PATH) >= times);
        assert_eq!(probe.asked(PROJECTS_PATH), times);
    };
    fetched(1);

    let space = database.spaces().made(NAME);
    fetched(2);
    database.spaces().delete(space, GENERAL, ACTOR).unwrap();
    fetched(3);
}

#[test]
fn a_machines_projects_name_only_spaces_the_hub_has() {
    let rig = Rig::start();
    let hub = database(rig.hub.state_dir.persistent_path());
    let made = || hub.spaces().made(NAME);
    let deleted = made();
    hub.spaces().delete(deleted, GENERAL, ACTOR).unwrap();
    let (known, unknown) = (made(), SpaceId::generate());
    let [named, unnamed] = [(); 2].map(|()| ProjectId::generate());
    let projects = json!([
        { SPACES_FIELD: [known, deleted, GENERAL, unknown], PROJECT_ID_FIELD: named },
        { SPACES_FIELD: [unknown], PROJECT_ID_FIELD: unnamed },
    ]);
    let linked = Linked::around(rig, TestNode::probing(Probe::listing(projects)));

    let mut stream = StatusStream::open(&linked.rig);
    let told = stream.lists(&linked.rig, &linked.id, &[PROJECTS_EVENT]);
    let tree = &told[PROJECTS_EVENT][TREE_FIELD];

    assert_eq!(tree[0][SPACES_FIELD], json!([known, GENERAL]));
    assert_eq!(tree[0][PROJECT_ID_FIELD], json!(named));
    for field in [SPACES_FIELD, PROJECT_ID_FIELD] {
        assert_eq!(tree[1].get(field), None, "{field}");
    }
}
