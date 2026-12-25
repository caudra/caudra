//! What becomes of the spaces a hub gave a machine once that hub no longer
//! manages it, and what the machine tells its hub of the spaces of its
//! sessions and projects.

use std::path::Path;
use std::sync::Arc;

use caudra_link::Management;
use caudra_storage::StateDir;
use caudra_storage::hub_managed::hub_managed_dir;
use caudra_storage::id::SpaceId;
use caudra_storage::sessions::{Session, SessionDatabase};
use caudra_storage::spaces::limits::Limits;
use caudra_storage::spaces::{ALL_SPACES, GENERAL, NewSpace, SpaceError, SpaceTree};
use serde_json::{Value, json};

use super::hub_provider_accounts::{manage, managed, tell_management};
use super::{
    CWD, Linked, MODEL, NEVER_FETCHED, Probe, Rig, SAVED_FIELD, Showing, StatusStream,
    StoredMessage, TREE_FIELD, TestNode, eventually, now_ms,
};
use crate::events::PROJECTS_EVENT;
use crate::link::dial::LinkStore;
use crate::manage::library::mirror::MirrorLock;
use crate::projects::PROJECTS_PATH;

const ACTOR: &str = "test";
const NAME: &str = "Caudra";
const EFFORT: &str = "low";
const SESSION_FIELD: &str = "session";
const SPACE_FIELD: &str = "space";
const SPACES_FIELD: &str = "spaces";
const NEVER_RELEASED: &str = "the machine never ended what its former hub decided";

fn database(state: &Path) -> SessionDatabase {
    SessionDatabase::open_state(&StateDir::from_path(state.to_owned())).unwrap()
}

fn tree(node: &TestNode) -> SpaceTree {
    database(node.root()).spaces().tree().unwrap()
}

/// Gives `node` the spaces of the hub `rig` drives, which manages it. The lock
/// waits for a settle that still saw no hub manage the node.
fn install(rig: &Rig, node: &TestNode) -> Result<(), SpaceError> {
    let _held = MirrorLock::take(&hub_managed_dir(node.root())).unwrap();
    let (hub, _) = node.trust.managing_hub(now_ms()).unwrap().unwrap();
    let sent = database(rig.hub.state_dir.persistent_path())
        .spaces()
        .tree_for(&node.id())
        .unwrap();
    database(node.root()).spaces().install(&hub, &sent)?;
    Ok(())
}

fn space(database: &SessionDatabase) -> SpaceId {
    let space = NewSpace {
        name: NAME.into(),
        parent: ALL_SPACES,
        limits: Limits::default(),
        default_mode: None,
    };
    database.spaces().create(space, ACTOR).unwrap().id
}

/// A machine with the spaces of the hub that manages it: General, which has
/// limits, and another one.
fn with_spaces() -> (Linked, SpaceId) {
    let linked = managed(TestNode::local(Arc::default()).with_store());
    let hub = database(linked.rig.hub.state_dir.persistent_path());
    let space = space(&hub);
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

#[test]
fn a_moved_session_is_told_again() {
    let showing = Arc::new(Showing::default());
    let linked = managed(TestNode::showing(Arc::clone(&showing) as _).with_store());
    let space = space(&database(linked.rig.hub.state_dir.persistent_path()));
    install(&linked.rig, &linked.node).unwrap();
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

    let space = space(&database);
    fetched(2);
    database.spaces().delete(space, GENERAL, ACTOR).unwrap();
    fetched(3);
}

#[test]
fn a_machines_projects_name_only_spaces_the_hub_has() {
    let rig = Rig::start();
    let hub = database(rig.hub.state_dir.persistent_path());
    let deleted = space(&hub);
    hub.spaces().delete(deleted, GENERAL, ACTOR).unwrap();
    let (known, unknown) = (space(&hub), SpaceId::generate());
    let projects = json!([
        { SPACES_FIELD: [known, deleted, GENERAL, unknown] },
        { SPACES_FIELD: [unknown] },
    ]);
    let linked = Linked::around(rig, TestNode::probing(Probe::listing(projects)));

    let mut stream = StatusStream::open(&linked.rig);
    let told = stream.lists(&linked.rig, &linked.id, &[PROJECTS_EVENT]);
    let tree = &told[PROJECTS_EVENT][TREE_FIELD];

    assert_eq!(tree[0][SPACES_FIELD], json!([known, GENERAL]));
    assert_eq!(tree[1].get(SPACES_FIELD), None);
}
