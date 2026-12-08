//! A `caudra node` shows each paired hub the sessions of the TUIs of its
//! state as its own: the hub sees one process for the machine, which holds
//! each TUI's sessions, and never the TUIs themselves while the node runs.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use caudra_config::LinkService;
use caudra_link::control::{
    Control, Counter, Holder, Inventory, InventorySession, Message, ProcessKind,
};
use caudra_link::identity::{Locator, random_id};
use caudra_storage::StateDir;
use caudra_storage::id::SessionId;
use caudra_storage::sessions::{OpenSession, SessionName};
use serde_json::Value;
use tempfile::TempDir;
use test_case::test_case;
use tokio::sync::watch;
use tokio::time;
use tokio_util::sync::CancellationToken;

use super::headless::{parts, run, state_dir};
use super::native::NativeLink;
use super::{
    Agent, HUB_LABEL, INSTANCE_FIELD, INSTANCES_FIELD, KIND_FIELD, NODE_FIELD, NoSessions, Rig,
    Showing, StatusStream, WAIT, dialer_holding, eventually, told_status,
};
use crate::link::WORKING;
use crate::link::channels::{Relayed, Told, TuiSession, TuiSessions};
use crate::link::controls::LinkPhase;
use crate::link::dial::{Hub, LinkStore};
use crate::link::headless::{LinkedProcess, NodeParts, pair_hub};
use crate::link::moves::Runner;
use crate::test_server::private_dir;

const NODE_ROOT: &str = "node-root";
const TUI_ROOT: &str = "tui-root";
const SESSION_FIELD: &str = "session";
const HELD_BY_FIELD: &str = "held_by";
const HOLDER_FIELD: &str = "holder";
const OFFLINE_FIELD: &str = "offline";
const PROCESS_KIND_FIELD: &str = "process_kind";
const TUI_KIND: &str = "tui";
const HEADLESS_KIND: &str = "headless";
const NEVER_ANNOUNCED: &str = "the node never announced what the test waited for";
const NEVER_ONE_INSTANCE: &str = "the hub never listed the machine as the node alone";
const NEVER_TUI_INSTANCE: &str = "the TUI never linked to the hub itself";
const NEVER_LEFT_TO_THE_NODE: &str = "the TUI kept its own link to the hub beside the node's";

/// What the TUIs behind a node run, as the test sets it.
struct Behind {
    sessions: Mutex<Vec<TuiSession>>,
    changes: watch::Sender<()>,
    lists: watch::Sender<()>,
}

impl Behind {
    fn new(sessions: Vec<TuiSession>) -> Arc<Self> {
        Arc::new(Self {
            sessions: Mutex::new(sessions),
            changes: watch::Sender::new(()),
            lists: watch::Sender::new(()),
        })
    }

    fn set(&self, sessions: Vec<TuiSession>) {
        *self.sessions.lock().unwrap_or_else(PoisonError::into_inner) = sessions;
        self.changes.send_replace(());
    }
}

impl TuiSessions for Behind {
    fn sessions(&self) -> Vec<TuiSession> {
        self.sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn changes(&self) -> watch::Receiver<()> {
        self.changes.subscribe()
    }

    fn lists(&self) -> watch::Receiver<()> {
        self.lists.subscribe()
    }
}

/// `session` as TUI `instance` runs it, telling `told`.
fn run_by(session: SessionId, instance: &Locator, told: Option<Told>) -> TuiSession {
    TuiSession {
        id: session,
        name: SessionName::Untitled,
        project: String::new(),
        runner: Runner {
            instance: instance.clone(),
            tenure: Counter(1),
        },
        told,
    }
}

fn working() -> Told {
    Told {
        state: WORKING.to_owned(),
        needs_attention: false,
        activity: None,
    }
}

/// The next whole inventory `control` hears that `wanted` accepts.
async fn inventory_where(
    control: &mut Control,
    wanted: impl Fn(&[InventorySession]) -> bool,
) -> Vec<InventorySession> {
    let mut inventory = Inventory::default();
    time::timeout(WAIT, async {
        loop {
            let message = control.recv().await.unwrap();
            if let Message::Inventory { .. } = message
                && let Some((_, sessions)) = inventory.push(&message).unwrap()
                && wanted(&sessions)
            {
                return sessions;
            }
        }
    })
    .await
    .expect(NEVER_ANNOUNCED)
}

/// The state the next status `control` hears of `session` tells.
async fn status_of(control: &mut Control, session: SessionId) -> String {
    time::timeout(WAIT, async {
        loop {
            if let Message::Status {
                session: told,
                state,
                ..
            } = control.recv().await.unwrap()
                && told == session.to_string()
            {
                return state;
            }
        }
    })
    .await
    .expect(NEVER_ANNOUNCED)
}

fn entry(sessions: &[InventorySession], session: SessionId) -> Option<&InventorySession> {
    sessions
        .iter()
        .find(|entry| entry.session == session.to_string())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_shows_its_tuis_sessions_as_its_own_with_a_new_tenure_as_each_changes_hands() {
    let (own, relayed) = (SessionId::generate(), SessionId::generate());
    let (first, second) = (random_id().unwrap(), random_id().unwrap());
    let showing = Arc::new(Showing::default());
    showing.add(own);
    let behind = Behind::new(vec![run_by(relayed, &first, Some(working()))]);
    let link = NativeLink::relaying(
        Arc::clone(&showing) as _,
        Relayed {
            tuis: Arc::clone(&behind) as _,
            tenures: Arc::default(),
        },
    )
    .await;
    let mut control = link.hub.control();
    let epoch = |sessions: &[InventorySession]| entry(sessions, relayed).map(|entry| entry.epoch);

    let shown = inventory_where(&mut control, |sessions| sessions.len() == 2).await;
    let state = status_of(&mut control, relayed).await;
    behind.set(vec![run_by(relayed, &second, None)]);
    let moved = inventory_where(&mut control, |sessions| epoch(sessions) != epoch(&shown)).await;
    behind.set(Vec::new());
    showing.add(relayed);
    let taken = inventory_where(&mut control, |sessions| {
        entry(sessions, relayed).is_some_and(|entry| entry.holder.kind == ProcessKind::Headless)
    })
    .await;

    let holder = |kind| Holder {
        instance: link.instance.clone(),
        kind,
    };
    assert_eq!(
        entry(&shown, own).unwrap().holder,
        holder(ProcessKind::Headless)
    );
    assert_eq!(
        entry(&shown, relayed).unwrap().holder,
        holder(ProcessKind::Tui)
    );
    assert_eq!(state, WORKING);
    assert_eq!(
        entry(&moved, relayed).unwrap().holder,
        holder(ProcessKind::Tui)
    );
    assert!(epoch(&moved) > epoch(&shown), "{moved:?} {shown:?}");
    assert!(epoch(&taken) > epoch(&moved), "{taken:?} {moved:?}");
}

#[test_case(Hub::Paired { id: HUB_LABEL.to_owned(), label: HUB_LABEL.to_owned() }, true ; "a_paired_hub")]
#[test_case(Hub::Local(PathBuf::new()), false ; "the_server_of_its_state")]
#[test_case(Hub::Node(StateDir::from_path(PathBuf::new())), false ; "the_node_of_its_state")]
fn a_node_shows_its_tuis_sessions_to_paired_hubs_alone(hub: Hub, shown: bool) {
    let state = private_dir();
    let dialer = dialer_holding(
        LinkStore::open(state.path()).unwrap(),
        state.path(),
        CancellationToken::new(),
        Arc::new(NoSessions),
        None,
        Some(Relayed {
            tuis: Behind::new(Vec::new()),
            tenures: Arc::default(),
        }),
    );

    assert_eq!(dialer.served_to(&hub).relayed.is_some(), shown);
}

/// `name` made under `state`, resolved.
fn folder(state: &TempDir, name: &str) -> PathBuf {
    let folder = state.path().join(name);
    fs::create_dir_all(&folder).unwrap();
    folder.canonicalize().unwrap()
}

/// A state directory whose key `rig`'s hub paired, and the node id it
/// lists it under.
fn paired(rig: &Rig) -> (TempDir, StateDir, String) {
    let state = private_dir();
    let storage = state_dir(&state);
    let store = LinkStore::open(storage.persistent_path()).unwrap();
    pair_hub(&store, &rig.invite(), Some(HUB_LABEL), true).unwrap();
    let id = store.identity().public().node_id().to_string();
    (state, storage, id)
}

/// A TUI of `storage` serving `root`, whose host holds `session` and names
/// it as it answers `initialize`.
fn tui(storage: &StateDir, root: &Path, session: SessionId) -> LinkedProcess {
    let host = Arc::new(Agent {
        open: vec![OpenSession {
            id: session,
            cwd: Some(root.to_path_buf()),
        }],
        marker: Some(session),
        ..Agent::default()
    });
    LinkedProcess::tui(
        LinkStore::open(storage.persistent_path()).unwrap(),
        NodeParts {
            acp: host,
            ..parts(storage, root, LinkService::ALL.into(), false)
        },
    )
    .unwrap()
}

/// The instances the hub of `rig` lists for node `id`.
fn instances(rig: &Rig, id: &str) -> Vec<Value> {
    rig.node(id)
        .and_then(|node| node[INSTANCES_FIELD].as_array().cloned())
        .unwrap_or_default()
}

/// The instance the hub lists for node `id`, once it lists its node and
/// nothing else.
fn only_node(rig: &Rig, id: &str) -> String {
    eventually(NEVER_ONE_INSTANCE, || {
        let listed = instances(rig, id);
        listed.len() == 1 && listed[0][PROCESS_KIND_FIELD] == HEADLESS_KIND
    });
    instances(rig, id)[0][INSTANCE_FIELD]
        .as_str()
        .unwrap()
        .to_owned()
}

fn of(session: SessionId) -> impl Fn(&Value) -> bool {
    move |status| status[SESSION_FIELD] == session.to_string()
}

#[test]
fn a_paired_hub_sees_a_node_and_its_tui_as_one_process_until_the_tui_leaves() {
    let rig = Rig::start();
    let (state, storage, id) = paired(&rig);
    let [node_root, tui_root] = [NODE_ROOT, TUI_ROOT].map(|name| folder(&state, name));
    let session = SessionId::generate();
    let (_stop, _, _ended) = run(
        LinkStore::open(storage.persistent_path()).unwrap(),
        parts(&storage, &node_root, LinkService::ALL.into(), false),
    );
    rig.until_online(&id, true);
    let node_instance = only_node(&rig, &id);

    let mut stream = StatusStream::open(&rig);
    let tui = tui(&storage, &tui_root, session);
    let held = stream.until(&rig, |_, status| {
        of(session)(status)
            && status[HELD_BY_FIELD][KIND_FIELD] == TUI_KIND
            && status[HELD_BY_FIELD][INSTANCE_FIELD] == node_instance
    });
    let listed = only_node(&rig, &id);
    eventually(NEVER_LEFT_TO_THE_NODE, || {
        tui.control()
            .status()
            .hubs
            .iter()
            .all(|hub| hub.phase != LinkPhase::Connected)
    });
    tui.disconnect().unwrap();
    let left = stream.until(&rig, |_, status| {
        of(session)(status) && status[HOLDER_FIELD].is_null()
    });

    assert_eq!(listed, node_instance);
    assert_eq!(held[HELD_BY_FIELD][NODE_FIELD], id);
    assert!(left.get(HELD_BY_FIELD).is_none(), "{left}");
}

#[test]
fn a_tui_links_its_paired_hub_itself_only_while_no_node_runs() {
    let rig = Rig::start();
    let (state, storage, id) = paired(&rig);
    let [node_root, tui_root] = [NODE_ROOT, TUI_ROOT].map(|name| folder(&state, name));
    let session = SessionId::generate();
    let held_by = |kind: &'static str| {
        move |status: &Value| {
            of(session)(status)
                && status[HELD_BY_FIELD][KIND_FIELD] == kind
                && status.get(OFFLINE_FIELD).is_none()
        }
    };
    let tui = tui(&storage, &tui_root, session);
    let mut stream = StatusStream::open(&rig);
    let alone = stream.until(&rig, |_, status| held_by(TUI_KIND)(status));

    let (stop, _, ended) = run(
        LinkStore::open(storage.persistent_path()).unwrap(),
        parts(&storage, &node_root, LinkService::ALL.into(), false),
    );
    let node_instance = only_node(&rig, &id);
    let behind = stream.until(&rig, |_, status| {
        held_by(TUI_KIND)(status) && status[HELD_BY_FIELD][INSTANCE_FIELD] == node_instance
    });
    drop(stop);
    ended.recv_timeout(WAIT).unwrap().unwrap();
    let offline = stream.until(&rig, |_, status| {
        of(session)(status) && status[OFFLINE_FIELD] == Value::Bool(true)
    });
    eventually(NEVER_TUI_INSTANCE, || {
        instances(&rig, &id)
            .iter()
            .any(|instance| instance[PROCESS_KIND_FIELD] == TUI_KIND)
    });
    let again = told_status(&rig, held_by(TUI_KIND));
    tui.disconnect().unwrap();

    assert_ne!(alone[HELD_BY_FIELD][INSTANCE_FIELD], node_instance);
    assert_eq!(behind[HELD_BY_FIELD][INSTANCE_FIELD], node_instance);
    assert_eq!(offline[HELD_BY_FIELD][INSTANCE_FIELD], node_instance);
    assert_eq!(
        again[HELD_BY_FIELD][INSTANCE_FIELD],
        alone[HELD_BY_FIELD][INSTANCE_FIELD]
    );
}
