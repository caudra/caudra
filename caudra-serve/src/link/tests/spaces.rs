//! The spaces of a hub on the machines it manages, and what becomes of them
//! on a machine that it no longer manages.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use caudra_agent::projects::sync::{
    NodeProjects, PROJECTS_SYNC_VERSION, ProjectsFrame, read_frame, tell_changed, write_frame,
};
use caudra_config::limits::{ModelUse, Refusal};
use caudra_config::spaces::{Price, SpaceContext};
use caudra_link::control::{Hello, SPACES_FEATURE};
use caudra_link::identity::random_id;
use caudra_link::{Channel, ChannelKind, Management, OpenHeader};
use caudra_storage::StateDir;
use caudra_storage::hub_managed::hub_managed_dir;
use caudra_storage::id::SpaceId;
use caudra_storage::project_identity::ProjectId;
use caudra_storage::project_registry::{LOCAL_NODE, ProjectKind};
use caudra_storage::secrets::{list_remembered_secrets, save_remembered_secret};
use caudra_storage::sessions::SessionDatabase;
use caudra_storage::spaces::limits::{Budget, BudgetPeriod, Limits};
use caudra_storage::spaces::{
    ALL_SPACES, GENERAL, ItemKind, NewSpace, SpaceError, SpaceSpend, SpaceTree, scoped,
};
use test_case::test_case;
use tokio::time;

use super::hub_provider_accounts::{manage, managed, tell_management};
use super::memory::bare_link;
use super::relay::Process;
use super::{Linked, MODEL, Rig, TestNode, WAIT, eventually, link_hub, now_ms};
use crate::link::dial::LinkStore;
use crate::link::projects::keep_projects;
use crate::manage::library::mirror::MirrorLock;
use crate::test_server::private_dir;

const ACTOR: &str = "test";
const NAME: &str = "Caudra";
const INNER: &str = "Mobile app";
const COMPUTER: &str = "pc_test";
const PROJECT: &str = "repo";
const SECRET: &str = "TOKEN";
const VALUE: &str = "not-a-real-token";
const EFFORT: &str = "low";
const NEVER_RELEASED: &str = "the machine never ended what its former hub decided";
const NEVER_APPLIED: &str = "the machine never applied what its hub decided";
const NEVER_SYNCED: &str = "the machine's project never reached its hub";
const NEVER_COUNTED: &str = "a hub and its machines never agreed on what was spent";
const NEVER_TOLD: &str = "the other side of the projects channel fell silent";

fn database(state: &Path) -> SessionDatabase {
    SessionDatabase::open_state(&StateDir::from_path(state.to_owned())).unwrap()
}

fn hub_database(rig: &Rig) -> SessionDatabase {
    database(rig.hub.state_dir.persistent_path())
}

fn tree(node: &TestNode) -> SpaceTree {
    database(node.root()).spaces().tree().unwrap()
}

fn space(database: &SessionDatabase, name: &str, parent: SpaceId, limits: Limits) -> SpaceId {
    let space = NewSpace {
        name: name.into(),
        parent,
        limits,
        default_mode: None,
    };
    database.spaces().create(space, ACTOR).unwrap().id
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

fn knows_spaces(hello: &mut Hello) {
    hello.features.insert(SPACES_FEATURE.to_owned());
}

/// A hub and a machine it manages, where `hub_says` and `machine_says` change
/// what each says of itself.
fn managed_saying(hub_says: fn(&mut Hello), machine_says: fn(&mut Hello)) -> Linked {
    let rig = Rig::start();
    rig.hub.server.links().unwrap().say(hub_says);
    let node = TestNode::local(Arc::default())
        .with_store()
        .saying(machine_says);
    let linked = Linked::around(rig, node);
    manage(&linked.rig, &linked.node, &linked.open);
    linked
}

/// Gives `node` the spaces of the hub `rig` drives, which manages it. The lock
/// waits for a settle that still saw no hub manage the node.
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
    let linked = managed(TestNode::local(Arc::default()).with_store());
    let hub = hub_database(&linked.rig);
    let space = space(&hub, NAME, ALL_SPACES, Limits::default());
    hub.spaces()
        .update(GENERAL, None, ACTOR, |general| {
            general.limits.effort = Some(EFFORT.into());
        })
        .unwrap();
    install(&linked.rig, &linked.node).unwrap();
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
    install(rig, node).unwrap();
    assert!(!tree(node).get(space).unwrap().paused);

    let other = Rig::start();
    let other_open = node.pair(&other.invite()).unwrap();
    other.until_online(&linked.id, true);
    manage(&other, node, &other_open);
    until_released(node);
    assert!(matches!(install(&other, node), Err(SpaceError::OwnSpaces)));
    assert!(tree(node).get(space).unwrap().paused);
}

fn project(database: &SessionDatabase) -> ProjectId {
    database
        .project_registry()
        .create(PROJECT, ProjectKind::Git, LOCAL_NODE, false)
        .unwrap()
        .id
}

/// What the next `count` frames on `channel` are.
async fn told(channel: &mut Channel, count: usize) -> Vec<String> {
    let mut kinds = Vec::new();
    for _ in 0..count {
        let frame = time::timeout(WAIT, read_frame(channel))
            .await
            .expect(NEVER_TOLD);
        let frame = serde_json::to_value(frame.unwrap()).unwrap();
        kinds.push(frame["type"].as_str().unwrap().to_owned());
    }
    kinds
}

/// Otherwise the machine would hold a project in another space than the hub
/// does until the spaces reach it.
#[tokio::test(flavor = "multi_thread")]
async fn a_hub_tells_its_spaces_ahead_of_every_project_and_once() {
    let directory = private_dir();
    let hub = Arc::new(link_hub(&directory.path().canonicalize().unwrap()));
    hub.say(knows_spaces);
    let machine = Process::link_saying(&hub, |hello| {
        knows_spaces(hello);
        hello.management = Management::Managing;
        hello.tenure = Some(random_id().unwrap());
    })
    .await;
    let state = StateDir::from_path(machine.state.as_ref().unwrap().path().to_owned());
    project(&database(state.persistent_path()));
    let node = NodeProjects::open(&state, machine.key.clone(), None).unwrap();
    let projects = node.offer(&BTreeSet::new()).unwrap();
    let database = SessionDatabase::open_state(&hub.store).unwrap();
    let change = |name| {
        let space = space(&database, name, ALL_SPACES, Limits::default());
        charge(&database, space, 1);
    };
    let decide = || assert!(hub.unbind_node_folder(&machine.key, PROJECT));
    let header = OpenHeader::new(
        ChannelKind::Projects,
        random_id().unwrap().to_string(),
        machine.key.clone(),
    );
    let mut channel = machine.link.open(header).await.unwrap();
    let report = ProjectsFrame::Report {
        held: Vec::new(),
        folders: Vec::new(),
    };

    let hello = ProjectsFrame::Hello {
        v: PROJECTS_SYNC_VERSION,
    };
    write_frame(&mut channel, &hello).await.unwrap();
    assert_eq!(told(&mut channel, 1).await, ["welcome"]);

    change(NAME);
    write_frame(&mut channel, &report).await.unwrap();
    assert_eq!(told(&mut channel, 3).await, ["spaces", "spent", "registry"]);

    change(INNER);
    decide();
    assert_eq!(told(&mut channel, 3).await, ["spaces", "spent", "unbind"]);

    change(PROJECT);
    let offer = ProjectsFrame::Offer { projects };
    write_frame(&mut channel, &offer).await.unwrap();
    assert_eq!(told(&mut channel, 3).await, ["spaces", "spent", "adopted"]);

    write_frame(&mut channel, &report).await.unwrap();
    decide();
    assert_eq!(told(&mut channel, 1).await, ["unbind"]);
}

/// Otherwise the hub would hold what a machine made in a space in General
/// until the report reaches it.
#[tokio::test(flavor = "multi_thread")]
async fn a_machine_tells_which_space_its_projects_are_in_before_it_offers_them() {
    let (hub, machine, state) = bare_link(knows_spaces).await;
    let root = state.path().canonicalize().unwrap();
    project(&database(&root));
    let store = Arc::new(LinkStore::open(&root).unwrap());
    let pin = store.pins().unwrap().pop().unwrap();
    assert!(store.set_management(&pin.id, Management::Managing).unwrap());
    tokio::spawn(async move { keep_projects(&machine, &store, &pin.id).await });

    let opened = time::timeout(WAIT, hub.accept()).await.expect(NEVER_TOLD);
    let mut channel = opened.unwrap().1.accept().await.unwrap();
    let welcome = ProjectsFrame::Welcome {
        v: PROJECTS_SYNC_VERSION,
    };
    write_frame(&mut channel, &welcome).await.unwrap();

    assert_eq!(
        told(&mut channel, 3).await,
        ["hello", "spaces_report", "offer"]
    );
}

/// The machine's project reaches its hub whatever either knows of spaces, and
/// only after every frame before it.
#[test_case(knows_spaces, knows_spaces, true, true; "both know spaces")]
#[test_case(knows_spaces, |_| {}, true, false; "an older machine")]
#[test_case(|_| {}, knows_spaces, false, true; "an older hub")]
fn a_peer_without_the_feature_gets_no_new_frame(
    hub_says: fn(&mut Hello),
    machine_says: fn(&mut Hello),
    hub_hears: bool,
    machine_hears: bool,
) {
    let Linked {
        rig, node, open, ..
    } = managed_saying(hub_says, machine_says);
    let hub = hub_database(&rig);
    let first = space(&hub, NAME, ALL_SPACES, Limits::default());
    install(&rig, &node).unwrap();
    let second = space(&hub, INNER, first, Limits::default());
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

    let home = hub
        .spaces()
        .tree()
        .unwrap()
        .home(ItemKind::Computer, COMPUTER);
    assert_eq!(home == first, hub_hears);
    assert_eq!(tree(&node).get(second).is_some(), machine_hears);
}

#[test]
fn a_change_on_the_hub_applies_on_the_machine() {
    let linked = managed_saying(knows_spaces, knows_spaces);
    let hub = hub_database(&linked.rig);
    let space = space(&hub, NAME, ALL_SPACES, Limits::default());
    tell_changed();
    eventually(NEVER_APPLIED, || tree(&linked.node).get(space).is_some());

    hub.spaces()
        .update(space, None, ACTOR, |space| {
            space.limits.effort = Some(EFFORT.into());
        })
        .unwrap();
    tell_changed();
    eventually(NEVER_APPLIED, || {
        let tree = tree(&linked.node);
        tree.get(space).unwrap().limits.effort.as_deref() == Some(EFFORT)
    });
}

#[test]
fn an_offline_machine_enforces_and_catches_up() {
    let Linked {
        rig, node, open, ..
    } = managed_saying(knows_spaces, knows_spaces);
    let hub = hub_database(&rig);
    let space = space(&hub, NAME, ALL_SPACES, at_most(100));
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
        .update(space, None, ACTOR, |space| space.limits = at_most(200))
        .unwrap();
    let _open = node.reconnect(&rig.hub).unwrap();
    eventually(NEVER_COUNTED, || spent(&hub, space) == 100);
    eventually(NEVER_APPLIED, || ask().is_ok());
}

#[test]
fn two_machines_spend_once() {
    let Linked {
        rig, node, open, ..
    } = managed_saying(knows_spaces, knows_spaces);
    let other = TestNode::local(Arc::default())
        .with_store()
        .saying(knows_spaces);
    let other_open = other.pair(&rig.invite()).unwrap();
    rig.until_online(&other.id(), true);
    manage(&rig, &other, &other_open);
    let databases = [
        hub_database(&rig),
        database(node.root()),
        database(other.root()),
    ];
    let [hub, machine, second] = &databases;
    let outer = space(hub, NAME, ALL_SPACES, at_most(1_000));
    let inner = space(hub, INNER, outer, Limits::default());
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
/// stops in between leaves the secrets of the space to the next one.
#[test]
fn the_next_start_moves_the_secrets_of_a_deleted_space() {
    let (linked, gone) = with_spaces();
    let hub = hub_database(&linked.rig);
    let heir = space(&hub, INNER, ALL_SPACES, Limits::default());
    let machine = StateDir::from_path(linked.node.root().to_owned());
    save_remembered_secret(&machine, &scoped(gone, SECRET), VALUE).unwrap();
    hub.spaces().delete(gone, heir, ACTOR).unwrap();
    install(&linked.rig, &linked.node).unwrap();
    assert!(list_remembered_secrets(&machine, heir).unwrap().is_empty());

    LinkStore::open(linked.node.root()).unwrap();

    assert_eq!(
        list_remembered_secrets(&machine, heir).unwrap(),
        BTreeSet::from([SECRET.to_owned()])
    );
}
