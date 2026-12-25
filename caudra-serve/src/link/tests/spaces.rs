//! What becomes of the spaces a hub gave a machine once that hub no longer
//! manages it.

use std::path::Path;
use std::sync::Arc;

use caudra_link::Management;
use caudra_storage::StateDir;
use caudra_storage::hub_managed::hub_managed_dir;
use caudra_storage::id::SpaceId;
use caudra_storage::sessions::SessionDatabase;
use caudra_storage::spaces::limits::Limits;
use caudra_storage::spaces::{ALL_SPACES, GENERAL, NewSpace, SpaceError, SpaceTree};

use super::hub_provider_accounts::{manage, managed, tell_management};
use super::{Linked, Rig, TestNode, eventually, now_ms};
use crate::link::dial::LinkStore;
use crate::manage::library::mirror::MirrorLock;

const ACTOR: &str = "test";
const NAME: &str = "Caudra";
const EFFORT: &str = "low";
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

/// A machine with the spaces of the hub that manages it: General, which has
/// limits, and another one.
fn with_spaces() -> (Linked, SpaceId) {
    let linked = managed(TestNode::local(Arc::default()).with_store());
    let hub = database(linked.rig.hub.state_dir.persistent_path());
    let space = NewSpace {
        name: NAME.into(),
        parent: ALL_SPACES,
        limits: Limits::default(),
        default_mode: None,
    };
    let space = hub.spaces().create(space, ACTOR).unwrap().id;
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
