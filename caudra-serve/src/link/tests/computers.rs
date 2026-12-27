//! A linked machine's computers through its hub: the hub's pages make, open, stop and remove
//! them, and the agents of the hub's sessions and command line drive them, while the node takes
//! an agent's call only from its hub acting for the command line.

mod mirrors;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Instant;

use axum::body::{Body, to_bytes};
use axum::extract::Request;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use caudra_agent::StoredSession;
use caudra_agent::tools::native::computer::wire::{
    AGENT_PATH, AgentCall, AgentReply, AgentRequest, ExecReply, PointerButton, ScreenshotReply,
    TransferMode,
};
use caudra_browser::codrive::RunEvent;
use caudra_computer::backend::{Command, ImageInfo};
use caudra_computer::catalog::{USER_LABEL, VNC_LABEL};
use caudra_computer::desktop::shots::ShotError;
use caudra_computer::fake::CannedExec;
use caudra_computer::registry::{FIREWALL_PROTOCOL, TEMPLATE_PROTOCOL};
use caudra_config::LinkService;
use caudra_config::computers::ComputersConfig;
use caudra_link::NodeIdentity;
use caudra_link::control::ProcessKind;
use caudra_storage::StateDir;
use caudra_storage::computers::{ComputerNode, ComputerRecord, ComputerStore};
use caudra_storage::id::{ComputerId, NodeId, SessionId, SpaceId};
use caudra_storage::sessions::{PermissionMode, SessionDatabase};
use caudra_storage::spaces::{Access, GENERAL, ItemKind};
use futures_util::StreamExt;
use http::{Method, StatusCode};
use serde_json::{Value, json};
use test_case::test_case;
use tokio::sync::Notify;
use tokio::time;
use tokio_tungstenite::tungstenite::Message;

use super::hub_provider_accounts::managed;
use super::spaces::{NEVER_APPLIED, database, knows_no_spaces};
use super::{
    ID_FIELD, LinkStore, Linked, MODEL, NEVER_ECHOED, POLL, StatusStream, TICKET_FIELD, TestNode,
    WAIT, echoes, eventually, link_hub,
};
use crate::acp_socket::{NODE_FIELD, TICKET_PROTOCOL_PREFIX};
use crate::auth::UNKNOWN_SPACE;
use crate::computer_reach::{LINKED_UNREACHABLE, forwarded};
use crate::computers::space_tests::from_space;
use crate::computers::transfers::settle::ATTENTION;
use crate::computers::transfers::{HUB_ONLY, PATH as TRANSFERS, PLAN, REFUSED_SETTLE, SETTLEMENT};
use crate::computers::{
    COMPUTER_PATH, COMPUTERS_PATH, ComputerService, DESKTOP_ANOTHER_RUN, DESKTOP_CONNECT_PATH,
    DESKTOP_PROTOCOL, DESKTOP_TICKET_PATH, IMAGES_PATH, INITIAL_HOME_PATH, NAME_PLACEHOLDER,
    SIZE_PATH, SIZE_PLAN_PATH, START_PATH, STOP_PATH, TEMPLATES_PATH,
    TERMINALS_PATH as COMPUTER_TERMINALS_PATH,
};
use crate::events::COMPUTERS_EVENT;
use crate::link::dial::when_unlocked;
use crate::link::now_ms;
use crate::link::registry::computers::ComputerBinding;
use crate::link::{LinkHub, LiveNodePolicy, NodePolicy, SESSION_HEADER};
use crate::node::{Caller, SELF_NODE};
use crate::roots::Roots;
use crate::routes::NODE_OFFLINE;
use crate::spaces::UNKNOWN_SPACE_KIND;
use crate::terminal::{
    TERMINAL_CONNECT_PATH, TERMINAL_PROTOCOL, TERMINAL_TICKET_PATH, TERMINALS_PATH, Terminals,
};
use crate::test_server::{Reply, TestServer, private_dir, self_path};

const NAME: &str = "dev";
const TEMPLATE_BASE: &str = "desktop-ubuntu";
const TEMPLATE_CPUS: u32 = 2;
const TEMPLATE_MEMORY_MIB: u32 = 4096;
const TEMPLATE_DISK_GIB: u32 = 16;
const HOME_GIB: u32 = 8;
const LAUNCH_PROTOCOL: u32 = 1;
const IMAGE: &str = "docker.io/library/ubuntu:24.04";
const IMAGE_USER: &str = "ubuntu";
const GUEST_HOME: &str = "/home/ubuntu";
const VNC_PORT: &str = "5901";
const SESSION: &str = "ses_01h455vb4pex5vsknk084sn02q";
const SPACE: &str = "Release";
const OWNER: &str = "test";
const RUN: &str = "crn_save-notes";
const OTHER_RUN: &str = "crn_other";
const GOAL: &str = "save the notes";
const TERMINAL_FIELD: &str = "terminal";
const OPENER_FIELD: &str = "opener";
const COMMAND: &str = "uname -n";
const PRINTED: &str = "a linked machine's computer\n";
const NAME_FIELD: &str = "name";
const STATE_FIELD: &str = "state";
const TYPE_FIELD: &str = "type";
const PROTOCOL_FIELD: &str = "protocol";
const HELLO: &str = "hello";
const STOPPED: &str = "stopped";
const RUNNING: &str = "running";
const CREATING: &str = "creating";
const DESKTOP_STREAM_PROTOCOL: u64 = 6;
const TERMINAL_ID_PLACEHOLDER: &str = "{id}";
const NEVER_HELLO: &str = "the desktop never said hello";
const NEVER_ACKED: &str = "the hub did not acknowledge the removed computer";
const NEVER_PLACED: &str = "the hub never heard which space the computer is in";
const NEVER_SETTLED: &str = "the source never settled";
pub(in crate::link) const ARCHIVE: [u8; 32] = [7; 32];
pub(in crate::link) const REPLACEMENT: [u8; 32] = [9; 32];
const MORE_CPUS: u32 = 16;
const REASON_FIELD: &str = "reason";
const REASON_CHANGED: &str = "changed";
/// A route under a computer that no Caudra serves, as the size routes are to an older one.
const UNKNOWN_ROUTE: &str = "/computers/{name}/unknown";
const JOB_PLACEHOLDER: &str = "{job}";
const INDEX_PLACEHOLDER: &str = "{index}";

/// How an agent's call reaches the hub.
#[derive(Clone, Copy)]
enum Via {
    /// A session the hub hosts, through the server's reach.
    Session,
    /// A process of the hub's machine, through the server's socket with its secret.
    CommandLine,
}

/// A node whose computers run on the in-memory backend, linked to a hub, and those computers.
fn computing() -> (Linked, Arc<ComputerService>) {
    let (node, service) = computing_node();
    (Linked::start_with(node), service)
}

/// A node whose computers run on the in-memory backend, and those computers.
pub(super) fn computing_node() -> (TestNode, Arc<ComputerService>) {
    let mut made = None;
    let node = TestNode::local_altered(None, Arc::default(), ProcessKind::Headless, |state| {
        let policy = LiveNodePolicy::from(NodePolicy {
            roots: Arc::new(Roots::new(&[state.state_dir.persistent_path().to_owned()]).unwrap()),
            services: LinkService::ALL.into(),
            max_permission_mode: PermissionMode::Ask,
            allow_new_sessions: false,
        });
        state.terminals = Arc::new(Terminals::within(
            Arc::new(Roots::live(policy.clone())),
            state.projects.changes().clone(),
        ));
        state.policy = Some(policy);
        let service = Arc::new(ComputerService::new(
            state.state_dir.clone(),
            ComputersConfig::default(),
            state.projects.changes().clone(),
            state.stop.clone(),
        ));
        state.computers = Some(Arc::clone(&service));
        made = Some(service);
    });
    let service = made.unwrap();
    let labels = BTreeMap::from([
        (USER_LABEL.to_owned(), IMAGE_USER.to_owned()),
        (VNC_LABEL.to_owned(), VNC_PORT.to_owned()),
    ]);
    service.fake_backend().unwrap().add_image(
        IMAGE,
        ImageInfo {
            labels,
            ..ImageInfo::default()
        },
    );
    (node, service)
}

fn of(path: &str) -> String {
    path.replace(NAME_PLACEHOLDER, NAME)
}

fn removed_computer(
    links: &LinkHub,
    state: &StateDir,
    host: NodeId,
) -> (ComputerBinding, NodeIdentity, ComputerStore) {
    let registry = &links.pairing.registry;
    let hub = links.own_id();
    let mut store = ComputerStore::open(state).unwrap();
    let computer = ComputerId::generate();
    let now = now_ms();
    store
        .insert(
            &ComputerRecord {
                id: computer,
                name: NAME.into(),
                backend: "fake".into(),
                image_ref: IMAGE.into(),
                image_digest: None,
                project: None,
                created_by: "user".into(),
                created_ms: now,
                used_ms: now,
                desktop_port: None,
                settings: "{}".into(),
            },
            GENERAL,
        )
        .unwrap();
    let lifecycle = store.lifecycle(computer).unwrap().unwrap();
    let binding = ComputerBinding {
        hub,
        host,
        computer,
        revision: lifecycle.revision + 1,
        boot: lifecycle.boot,
        expires_at: None,
    };
    registry.enable_computer(&binding, now).unwrap();
    let enrolled = store
        .enroll_node(&lifecycle, hub, host, ARCHIVE, now)
        .unwrap();
    let guest = NodeIdentity::generate().unwrap();
    registry
        .pair_computer(&binding, guest.public(), now)
        .unwrap();
    assert!(store.remove_if(NAME, computer).unwrap());
    assert_eq!(
        store.pending_node_revocations(hub, host, now).unwrap(),
        [enrolled]
    );
    registry
        .authorize_computer(&binding, guest.public(), now)
        .unwrap();
    (binding, guest, store)
}

#[test]
fn local_hub_reconciles_removals_at_startup_without_opening_a_vm() {
    let temp = private_dir();
    let links = link_hub(&temp.path().canonicalize().unwrap());
    let here = links.own_id();
    let (binding, guest, mut store) = removed_computer(&links, &links.store, here);
    drop(links);
    let restarted = TestServer::start_claimed_in(temp, Default::default());
    eventually(NEVER_ACKED, || {
        store
            .pending_node_revocations(here, here, now_ms())
            .unwrap()
            .is_empty()
    });
    let registry = &restarted.server.links().unwrap().pairing.registry;
    assert!(
        registry
            .authorize_computer(&binding, guest.public(), now_ms())
            .is_err()
    );
    assert!(registry.enable_computer(&binding, now_ms()).is_err());
}

#[test_case(false; "removed_offline")]
#[test_case(true; "ack_lost")]
fn host_replays_removals_to_its_hub_on_reconnect(lost_ack: bool) {
    let Linked {
        rig,
        node,
        open,
        id,
    } = Linked::start_with(TestNode::local(Arc::default()).with_store());
    let links = rig.hub.server.links().unwrap();
    let registry = &links.pairing.registry;
    let hub = links.own_id();
    let host = node.identity.public().node_id();
    node.lose(open);
    rig.until_online(&id, false);
    let state = StateDir::from_path(node.root().to_owned());
    let (binding, guest, mut store) = removed_computer(links, &state, host);
    if lost_ack {
        registry
            .revoke_computer_bindings(
                hub,
                host,
                &[(binding.computer, binding.revision)].into(),
                now_ms(),
            )
            .unwrap();
    }
    let reconnected = node.reconnect(&rig.hub).unwrap();
    eventually(NEVER_ACKED, || {
        store
            .pending_node_revocations(hub, host, now_ms())
            .unwrap()
            .is_empty()
    });
    assert!(
        registry
            .authorize_computer(&binding, guest.public(), now_ms())
            .is_err()
    );
    node.lose(reconnected);
}

pub(super) fn json_of(reply: &Reply) -> Value {
    serde_json::from_str(&reply.body).unwrap()
}

/// Creates computer [`NAME`] on the node from the hub's page, and answers it once the create
/// settled, within [`WAIT`].
pub(super) fn created(linked: &Linked) -> Value {
    created_as(linked, NAME)
}

fn created_as(linked: &Linked, name: &str) -> Value {
    let reply = linked.rig.send(
        Method::POST,
        &linked.path(COMPUTERS_PATH),
        Some(json!({ NAME_FIELD: name, "image": IMAGE })),
    );
    assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.body);
    assert_eq!(json_of(&reply)[STATE_FIELD], CREATING);
    let path = linked.path(&COMPUTER_PATH.replace(NAME_PLACEHOLDER, name));
    let deadline = Instant::now() + WAIT;
    loop {
        let got = linked.rig.send(Method::GET, &path, None);
        assert_eq!(got.status, StatusCode::OK, "{}", got.body);
        let computer = json_of(&got);
        if computer[STATE_FIELD] != CREATING || Instant::now() > deadline {
            return computer;
        }
        thread::sleep(POLL);
    }
}

fn call(request: AgentRequest) -> AgentCall {
    AgentCall {
        session: Some(SESSION.to_owned()),
        ..from_space(GENERAL, request)
    }
}

/// What the node answers `request` sent its way `via` the hub.
fn agent(linked: &Linked, via: Via, request: AgentRequest) -> Result<Value, String> {
    let call = call(request);
    let reply = match via {
        Via::Session => {
            let app = linked.rig.hub.server.state();
            linked
                .rig
                .hub
                .block_on(forwarded(&app.nodes, &linked.id, call))
        }
        Via::CommandLine => replied(&posted_as(
            linked,
            linked.rig.hub.server.secret().expose(),
            &call,
        )),
    };
    reply.into()
}

/// What the node answers `request` of the user at the hub's command line.
fn user(linked: &Linked, request: AgentRequest) -> Result<Value, String> {
    let secret = linked.rig.hub.server.secret().expose();
    let call = AgentCall {
        user: true,
        session: None,
        ..call(request)
    };
    replied(&posted_as(linked, secret, &call)).into()
}

fn node_state(linked: &Linked) -> StateDir {
    StateDir::from_path(linked.node.root().to_owned())
}

/// A new space on the linked machine, next to General.
fn space(linked: &Linked) -> SpaceId {
    space_in(&node_state(linked))
}

/// A new space on the hub, next to General.
fn hub_space(linked: &Linked) -> SpaceId {
    space_in(&linked.rig.hub.state_dir)
}

fn space_in(state: &StateDir) -> SpaceId {
    let database = SessionDatabase::open_state(state).unwrap();
    database.spaces().made(SPACE)
}

/// A machine with computers that has the spaces of its hub, and one of them.
fn following() -> (Linked, SpaceId) {
    let (node, _) = computing_node();
    let linked = managed(node.with_store());
    let space = hub_space(&linked);
    let machine = database(linked.node.root());
    eventually(NEVER_APPLIED, || {
        machine.spaces().tree().unwrap().get(space).is_some()
    });
    (linked, space)
}

/// The ID of a session of the hub stored under `space`.
fn stored(linked: &Linked, space: SpaceId) -> String {
    let mut session = StoredSession::new(MODEL, env!("CARGO_MANIFEST_DIR"));
    session.set_space(Some(space));
    session.save(&linked.rig.hub.state_dir).unwrap();
    session.id.to_string()
}

/// What the hub says of `computer`: its space, and what the spaces it is shared with may do.
fn held(hub: &SessionDatabase, computer: &str) -> (SpaceId, Vec<(SpaceId, Access)>) {
    let tree = hub.spaces().tree().unwrap();
    (
        tree.home(ItemKind::Computer, computer),
        tree.shares(ItemKind::Computer, computer).collect(),
    )
}

/// Creates computer [`NAME`] on the machine and gives it to `space` on the hub, which shares it
/// with General.
fn lent(linked: &Linked, hub: &SessionDatabase, space: SpaceId) -> Value {
    let made = created(linked);
    let id = made[ID_FIELD].as_str().unwrap();
    let spaces = hub.spaces();
    spaces
        .set_home(ItemKind::Computer, id, space, OWNER)
        .unwrap();
    spaces
        .share(ItemKind::Computer, id, GENERAL, Some(Access::Use), OWNER)
        .unwrap();
    made
}

/// The machine counts the call in the space of the hub's agent, once it has that space as well. A
/// session of its own with the same ID, as a copied state directory brings along, says nothing
/// about that agent.
#[test]
fn linked_call_keeps_space() {
    let (linked, _service) = computing();
    let state = node_state(&linked);
    let space = space(&linked);
    let mut same_id = StoredSession::new(MODEL, env!("CARGO_MANIFEST_DIR"));
    same_id.id = SESSION.parse().unwrap();
    same_id.set_space(Some(GENERAL));
    same_id.save(&state).unwrap();

    assert_eq!(
        create_in(&linked, SpaceId::generate()),
        Err(UNKNOWN_SPACE.to_owned())
    );
    let made = create_in(&linked, space).unwrap();
    let store = ComputerStore::open(&state).unwrap();
    assert_eq!(store.space(id_of(&made)).unwrap(), space);
}

/// The hub gives a space every computer the user names, also one of a machine that does not apply
/// the spaces of the hub. No agent of the hub reaches that machine's computers then, only the user.
#[test_case(false; "that_nobody_manages")]
#[test_case(true; "with_spaces_of_its_own")]
fn an_agent_of_general_finds_no_computer_of_a_space_on_a_machine(own_spaces: bool) {
    let (node, _) = computing_node();
    let linked = if own_spaces {
        space_in(&StateDir::from_path(node.root().to_owned()));
        managed(node.with_store())
    } else {
        Linked::start_with(node)
    };
    let made = created(&linked);
    let id = made[ID_FIELD].as_str().unwrap();
    database(linked.rig.hub.state_dir.persistent_path())
        .spaces()
        .set_home(ItemKind::Computer, id, hub_space(&linked), OWNER)
        .unwrap();
    let get = || AgentRequest::Get {
        name: NAME.to_owned(),
    };

    let found = [Via::Session, Via::CommandLine].map(|via| agent(&linked, via, get()));
    let by_user = user(&linked, get()).unwrap();

    let node = linked.rig.node(&linked.id).unwrap();
    let blocked = node["spaces"]["blocked"].as_str().unwrap();
    assert_eq!(found, [Err(blocked.to_owned()), Err(blocked.to_owned())]);
    assert_eq!(by_user[ID_FIELD], id);
}

/// Creates computer [`NAME`] on the machine for an agent of the hub that works in `space`.
fn create_in(linked: &Linked, space: SpaceId) -> Result<Value, String> {
    let call = AgentCall {
        session: Some(SESSION.to_owned()),
        ..from_space(space, create())
    };
    let hub = &linked.rig.hub;
    hub.block_on(forwarded(&hub.server.state().nodes, &linked.id, call))
        .into()
}

fn id_of(computer: &Value) -> ComputerId {
    serde_json::from_value(computer[ID_FIELD].clone()).unwrap()
}

/// What the node answers `request` posted through the hub with its secret by a process that
/// claims [`SESSION`] without holding its lease.
fn claimed(linked: &Linked, request: AgentRequest) -> Result<Value, String> {
    let secret = linked.rig.hub.server.secret().expose();
    replied(&posted(linked, secret, Some(SESSION), &call(request))).into()
}

fn replied(reply: &Reply) -> AgentReply {
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    serde_json::from_str(&reply.body).unwrap()
}

/// `call` posted to the node's agent route through the hub, signed in with `bearer`.
fn posted_as(linked: &Linked, bearer: &str, call: &AgentCall) -> Reply {
    posted(linked, bearer, None, call)
}

/// [`posted_as`], claiming session `claim` in the header the hub sets for a node.
fn posted(linked: &Linked, bearer: &str, claim: Option<&str>, call: &AgentCall) -> Reply {
    linked
        .rig
        .hub
        .send_without_origin(Method::POST, &linked.path(AGENT_PATH), |request| {
            let request = request.bearer_auth(bearer).json(call);
            match claim {
                Some(session) => request.header(SESSION_HEADER, session),
                None => request,
            }
        })
}

fn create() -> AgentRequest {
    AgentRequest::Create {
        name: NAME.to_owned(),
        image: IMAGE.to_owned(),
        cpus: None,
        memory_mib: None,
        disk_gib: None,
        network: None,
        restrict_admin: false,
    }
}

fn start(run: &str) -> AgentRequest {
    AgentRequest::Drive {
        name: NAME.to_owned(),
        event: RunEvent::Start {
            run: run.to_owned(),
            goal: GOAL.to_owned(),
        },
    }
}

fn listed(linked: &Linked) -> Value {
    let reply = linked
        .rig
        .send(Method::GET, &linked.path(COMPUTERS_PATH), None);
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    json_of(&reply)
}

fn transfer_body(linked: &Linked, made: &Value, mode: &str) -> Value {
    let mut body =
        json!({"items":[{"node":linked.id, "id":made[ID_FIELD]}], "to":SELF_NODE, "mode":mode});
    let reply = linked.rig.send(Method::POST, PLAN, Some(body.clone()));
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let plan = json_of(&reply);
    assert_eq!(plan["skipped"], json!([]), "{plan}");
    assert!(
        plan["items"][0]["firewall"]["destination"]["inline"].is_object(),
        "{plan}"
    );
    body["plan"] = plan;
    body
}

pub(super) fn start_transfer(linked: &Linked, body: Value) -> String {
    let reply = linked.rig.send(Method::POST, TRANSFERS, Some(body));
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    format!("{TRANSFERS}/{}", json_of(&reply)["job"].as_str().unwrap())
}

pub(super) fn transfer_result(linked: &Linked, path: &str) -> Value {
    transfer_ended(linked, path)["items"][0]["result"].clone()
}

fn transfer_ended(linked: &Linked, path: &str) -> Value {
    let reply = linked.rig.send(
        Method::GET,
        &format!("{path}?wait={}", WAIT.as_secs()),
        None,
    );
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let job = json_of(&reply);
    assert_eq!(job["done"], true, "{job}");
    job
}

fn targets(linked: &Linked) -> Value {
    let reply = linked
        .rig
        .send(Method::GET, &self_path(COMPUTERS_PATH), None);
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    json_of(&reply)
}

fn hub_call(
    linked: &Linked,
    session: Option<&str>,
    request: AgentRequest,
) -> Result<Value, String> {
    let hub = &linked.rig.hub;
    let asked = AgentCall {
        user: session.is_none(),
        session: session.map(str::to_owned),
        ..call(request)
    };
    if session.is_some() {
        hub.block_on(hub.server.sessions_reach().call(asked)).into()
    } else {
        replied(
            &hub.send_without_origin(Method::POST, &self_path(AGENT_PATH), |req| {
                req.bearer_auth(hub.server.secret().expose()).json(&asked)
            }),
        )
        .into()
    }
}

#[test_case(Via::Session ; "session")]
#[test_case(Via::CommandLine ; "command line")]
fn transfer_cannot_make_a_linked_machine_act_as_the_hub(via: Via) {
    let (linked, _service) = computing();
    let request = AgentRequest::TransferPlan {
        names: vec![NAME.into()],
        to: SELF_NODE.into(),
        mode: TransferMode::Copy,
        template_mode: None,
    };
    assert_eq!(agent(&linked, via, request), Err(HUB_ONLY.into()));
}

#[test_case(Some(SESSION); "session")]
#[test_case(None; "command line")]
fn transfer_requires_the_reviewed_plan_and_belongs_to_the_starting_session(session: Option<&str>) {
    const DESTINATION: &str = "second";
    let (linked, _service) = computing();
    let made = created(&linked);
    let id: ComputerId = serde_json::from_value(made[ID_FIELD].clone()).unwrap();
    let names = vec![format!("{}:{NAME}", linked.id)];
    let plan = hub_call(
        &linked,
        session,
        AgentRequest::TransferPlan {
            names: names.clone(),
            to: SELF_NODE.into(),
            mode: TransferMode::Copy,
            template_mode: None,
        },
    )
    .unwrap();
    assert_eq!(plan["items"][0][ID_FIELD], made[ID_FIELD]);
    let start = |plan| {
        hub_call(
            &linked,
            session,
            AgentRequest::Transfer {
                names: names.clone(),
                to: SELF_NODE.into(),
                mode: TransferMode::Copy,
                template_mode: None,
                plan,
                names_map: BTreeMap::from([(id, DESTINATION.into())]),
                wait_sec: Some(0),
            },
        )
    };
    let mut stale = plan.clone();
    stale["items"][0]["running"] = json!(false);
    assert!(start(stale).is_err());
    let started = start(plan).unwrap();
    let job = serde_json::from_value(started["job"].clone()).unwrap();
    let status = |owner| {
        hub_call(
            &linked,
            owner,
            AgentRequest::TransferStatus {
                job,
                wait_sec: Some(WAIT.as_secs()),
            },
        )
    };
    let other = SessionId::generate().to_string();
    assert!(status(Some(&other)).is_err());
    assert!(hub_call(&linked, Some(SESSION), AgentRequest::TransferCancel { job }).is_err());
    let ended = status(session).unwrap();
    assert_eq!(ended["done"], true, "{ended}");
    assert_eq!(ended["items"][0]["result"]["status"], "copied", "{ended}");
    assert_eq!(targets(&linked)[0][NAME_FIELD], DESTINATION);
}

#[test_case("move", "moved")]
#[test_case("copy", "copied")]
#[test_case("move", "failed")]
fn transfer_running_computer(mode: &str, status: &str) {
    let (linked, _service) = computing();
    let made = created(&linked);
    let body = transfer_body(&linked, &made, mode);
    let firewall = body["plan"]["items"][0]["firewall"].clone();
    if status == "failed" {
        linked
            .rig
            .hub
            .server
            .computers()
            .fake_backend()
            .unwrap()
            .fail_next_create();
    }
    let result = transfer_result(&linked, &start_transfer(&linked, body));
    assert_eq!(result["status"], status, "{result}");
    let source = listed(&linked);
    if status == "moved" {
        assert_eq!(source, json!([]));
    } else {
        assert_eq!(source[0][STATE_FIELD], RUNNING, "{source}");
        assert_eq!(source[0][ID_FIELD], made[ID_FIELD]);
    }
    let target = targets(&linked);
    if status == "failed" {
        assert_eq!(target, json!([]));
    } else {
        assert_eq!(target[0][STATE_FIELD], RUNNING, "{target}");
        assert_eq!(target[0][ID_FIELD], result[ID_FIELD]);
        assert_ne!(target[0][ID_FIELD], made[ID_FIELD]);
        for field in ["admin", "cpus", "disk_gib", "memory_mib", "image"] {
            assert_eq!(target[0][field], made[field], "{target}");
        }
        let mut back = json!({
            "items":[{"node":SELF_NODE,"id":result[ID_FIELD]}], "mode":"move", "to":linked.id,
        });
        let review = linked.rig.send(Method::POST, PLAN, Some(back.clone()));
        assert_eq!(review.status, StatusCode::OK, "{}", review.body);
        back["plan"] = json_of(&review);
        assert_eq!(back["plan"]["items"][0]["firewall"], firewall, "{back}");
        if status == "moved" {
            let returned = transfer_result(&linked, &start_transfer(&linked, back));
            assert_eq!(returned["status"], "moved", "{returned}");
            assert_eq!(targets(&linked), json!([]));
            assert_eq!(listed(&linked)[0][STATE_FIELD], RUNNING);
        }
    }
}

/// What the user changes before the source is gone stands, although the transfer repeats its end.
#[test]
fn a_moved_computer_keeps_home_and_shares() {
    let (linked, space) = following();
    let hub = database(linked.rig.hub.state_dir.persistent_path());
    let made = lent(&linked, &hub, space);
    let transfers = &linked.rig.hub.server.state().transfers;
    transfers.refuse_settle.store(true, Ordering::Relaxed);
    let path = start_transfer(&linked, transfer_body(&linked, &made, "move"));
    assert_eq!(transfer_result(&linked, &path)["status"], "failed");
    let target = targets(&linked);
    let copy = target[0][ID_FIELD].as_str().unwrap();
    assert_eq!(held(&hub, copy), (space, vec![(GENERAL, Access::Use)]));

    hub.spaces()
        .share(ItemKind::Computer, copy, GENERAL, None, OWNER)
        .unwrap();
    transfers.refuse_settle.store(false, Ordering::Relaxed);
    transfers.retry_settlements();

    eventually(NEVER_SETTLED, || listed(&linked) == json!([]));
    assert_eq!(held(&hub, copy), (space, Vec::new()));
}

#[test]
fn a_copy_gets_the_home_alone() {
    let (linked, space) = following();
    let hub = database(linked.rig.hub.state_dir.persistent_path());
    let made = lent(&linked, &hub, space);

    let body = transfer_body(&linked, &made, "copy");
    let copy = transfer_result(&linked, &start_transfer(&linked, body));

    assert_eq!(copy["status"], "copied", "{copy}");
    let copy = copy[ID_FIELD].as_str().unwrap();
    assert_eq!(held(&hub, copy), (space, Vec::new()));
}

fn transfer_plan(names: Vec<String>, to: &str) -> AgentRequest {
    AgentRequest::TransferPlan {
        names,
        to: to.to_owned(),
        mode: TransferMode::Move,
        template_mode: None,
    }
}

#[test]
fn a_new_remote_computer_is_never_in_general() {
    let (linked, space) = following();
    let hub = database(linked.rig.hub.state_dir.persistent_path());
    let [outsider, insider] = [GENERAL, space].map(|space| stored(&linked, space));
    let plan = |session: &str| {
        let names = vec![format!("{}:{NAME}", linked.id)];
        hub_call(&linked, Some(session), transfer_plan(names, SELF_NODE))
    };
    let made = create_in(&linked, space).unwrap();
    let made = made[ID_FIELD].as_str().unwrap();

    eventually(NEVER_PLACED, || {
        assert!(plan(&outsider).is_err());
        held(&hub, made).0 == space
    });

    assert!(plan(&outsider).is_err());
    plan(&insider).unwrap();
}

/// What the machine answers the hub's page that creates computer [`NAME`] in `space`.
fn page_creates_in(linked: &Linked, space: SpaceId) -> Reply {
    linked.rig.send(
        Method::POST,
        &linked.path(COMPUTERS_PATH),
        Some(json!({ NAME_FIELD: NAME, "image": IMAGE, "space": space })),
    )
}

#[test]
fn the_page_creates_a_remote_computer_in_a_space_the_machine_has() {
    let (linked, space) = following();
    let hub = database(linked.rig.hub.state_dir.persistent_path());

    let accepted = page_creates_in(&linked, space);

    assert_eq!(accepted.status, StatusCode::ACCEPTED, "{}", accepted.body);
    let made = json_of(&accepted);
    let machine = ComputerStore::open(&node_state(&linked)).unwrap();
    assert_eq!(machine.space(id_of(&made)).unwrap(), space);
    let made = made[ID_FIELD].as_str().unwrap();
    eventually(NEVER_PLACED, || held(&hub, made).0 == space);
}

#[test]
fn a_machine_makes_no_computer_in_a_space_only_the_hub_has() {
    let (linked, _service) = computing();

    let refused = page_creates_in(&linked, hub_space(&linked));

    assert_eq!(refused.status, StatusCode::NOT_FOUND, "{}", refused.body);
    assert_eq!(json_of(&refused)[REASON_FIELD], UNKNOWN_SPACE_KIND);
    assert_eq!(listed(&linked), json!([]));
}

/// Once its source is gone, only the copy tells which space the computer is in.
#[test]
fn an_agent_of_a_space_hears_how_the_move_of_its_computer_ended() {
    let (linked, space) = following();
    let session = stored(&linked, space);
    let asked = |request| hub_call(&linked, Some(&session), request).unwrap();
    asked(create());
    let names = vec![NAME.to_owned()];
    let plan = asked(transfer_plan(names.clone(), &linked.id));

    let ended = asked(AgentRequest::Transfer {
        names,
        to: linked.id.clone(),
        mode: TransferMode::Move,
        template_mode: None,
        plan,
        names_map: BTreeMap::new(),
        wait_sec: None,
    });

    let result = &ended["items"][0]["result"];
    assert_eq!(result["status"], "moved", "{ended}");
    let machine = ComputerStore::open(&node_state(&linked)).unwrap();
    assert_eq!(machine.space(id_of(result)).unwrap(), space);
}

#[derive(Clone, Copy, PartialEq)]
enum Unfit {
    Source,
    Target,
    /// The hub has no spaces, and the machine keeps the computer in one of its own.
    OwnSpace,
}

#[test_case(Unfit::Source; "as_the_source")]
#[test_case(Unfit::Target; "as_the_target")]
#[test_case(Unfit::OwnSpace; "with_a_space_only_it_knows")]
fn a_machine_that_cannot_enforce_is_skipped(unfit: Unfit) {
    let (node, _) = computing_node();
    let linked = Linked::start_with(node.saying(knows_no_spaces));
    let label = linked.rig.node(&linked.id).unwrap()["label"].clone();
    let label = label.as_str().unwrap();
    let there = unfit != Unfit::Target;
    let made = match there {
        true => created(&linked),
        false => hub_call(&linked, None, create()).unwrap(),
    };
    let reason = match unfit {
        Unfit::Source | Unfit::Target => {
            hub_space(&linked);
            format!(
                "Update Caudra on {label} so that agents can work there. Its version does not know spaces and limits."
            )
        }
        Unfit::OwnSpace => {
            let id = made[ID_FIELD].as_str().unwrap();
            database(linked.node.root())
                .spaces()
                .set_home(ItemKind::Computer, id, space(&linked), OWNER)
                .unwrap();
            format!(
                "This computer belongs to a space that only {label} knows. Move it to General on {label} first."
            )
        }
    };
    let (from, to) = match there {
        true => (linked.id.as_str(), SELF_NODE),
        false => (SELF_NODE, linked.id.as_str()),
    };
    let mut body = json!({"items":[{"node":from, "id":made[ID_FIELD]}], "to":to, "mode":"move"});

    let reply = linked.rig.send(Method::POST, PLAN, Some(body.clone()));
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    body["plan"] = json_of(&reply);
    assert_eq!(body["plan"]["skipped"][0][REASON_FIELD], reason);

    let result = transfer_result(&linked, &start_transfer(&linked, body));
    assert_eq!(result, json!({"status":"skipped", "reason":reason}));
}

#[test]
fn transfer_same_machine_is_skipped_without_a_stop() {
    let (linked, _service) = computing();
    let made = created(&linked);
    let mut body = json!({
        "items":[{"node":linked.id, "id":made[ID_FIELD]}], "to":linked.id, "mode":"move",
    });
    let reply = linked.rig.send(Method::POST, PLAN, Some(body.clone()));
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    body["plan"] = json_of(&reply);
    let label = linked.rig.node(&linked.id).unwrap()["label"].clone();
    assert_eq!(body["plan"]["labels"][&linked.id], label);
    let reason = format!("already on {}", label.as_str().unwrap());
    assert_eq!(body["plan"]["skipped"][0][REASON_FIELD], reason);
    let result = transfer_result(&linked, &start_transfer(&linked, body));
    assert_eq!(result, json!({"status":"skipped", "reason":reason}));
    assert_eq!(listed(&linked)[0]["lifecycle"], made["lifecycle"]);
}

#[test]
fn transfer_reviews_power_state_and_offers_an_editable_name_on_collision() {
    let (linked, _service) = computing();
    let made = created(&linked);
    let plan = || transfer_body(&linked, &made, "copy");
    let stale = plan();
    let stopped = linked
        .rig
        .send(Method::POST, &linked.path(&of(STOP_PATH)), None);
    assert_eq!(stopped.status, StatusCode::OK, "{}", stopped.body);
    assert_eq!(
        linked.rig.send(Method::POST, TRANSFERS, Some(stale)).status,
        StatusCode::CONFLICT
    );
    let first = transfer_result(&linked, &start_transfer(&linked, plan()));
    assert_eq!(first["status"], "copied", "{first}");
    let mut second = plan();
    assert_eq!(second["plan"]["items"][0]["proposed_name"], "dev-2");
    second["names"] = json!({(made[ID_FIELD].as_str().unwrap()):"other"});
    let result = transfer_result(&linked, &start_transfer(&linked, second));
    assert_eq!(result["status"], "copied", "{result}");
    let target = targets(&linked);
    let computers = target.as_array().unwrap();
    assert_eq!(computers.len(), 2);
    assert!(
        computers
            .iter()
            .any(|computer| computer[NAME_FIELD] == "other")
    );
    assert!(
        computers
            .iter()
            .all(|computer| computer[STATE_FIELD] == STOPPED)
    );
    assert_eq!(listed(&linked)[0][STATE_FIELD], STOPPED);
}

fn wait_for_transfer(linked: &Linked, path: &str, reached: &Notify) {
    if linked
        .rig
        .hub
        .block_on(async { time::timeout(WAIT, reached.notified()).await })
        .is_err()
    {
        panic!("{}", linked.rig.send(Method::GET, path, None).body);
    }
    let source = listed(linked);
    assert_eq!(source[0][STATE_FIELD], STOPPED, "{source}");
    assert_eq!(
        source[0]["lifecycle"]["transferring_to"], SELF_NODE,
        "{source}"
    );
    for (method, path) in [(Method::POST, START_PATH), (Method::DELETE, COMPUTER_PATH)] {
        let reply = linked.rig.send(method, &linked.path(&of(path)), None);
        assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.body);
    }
}

#[test_case(false; "the_job")]
#[test_case(true; "its_item")]
fn transfer_cancel_during_stream_releases_the_fence_and_restarts_the_source(item: bool) {
    let (linked, _service) = computing();
    let state = linked.rig.hub.server.state();
    let sending = state.transfers.pause_send.get_or_init(Arc::default);
    let body = transfer_body(&linked, &created(&linked), "move");
    let path = start_transfer(&linked, body.clone());
    wait_for_transfer(&linked, &path, sending);
    let second = linked.rig.send(Method::POST, TRANSFERS, Some(body));
    assert_eq!(second.status, StatusCode::CONFLICT);
    let target = if item {
        format!("{path}/items/0")
    } else {
        path.clone()
    };
    let cancel = linked.rig.send(Method::DELETE, &target, None);
    assert_eq!(cancel.status, StatusCode::OK);
    let item = &json_of(&cancel)["items"][0];
    assert_eq!(item["phase"], "sending");
    assert!(item["bytes"].as_u64().unwrap() > 0);
    assert_eq!(transfer_result(&linked, &path)["status"], "cancelled");
    assert_eq!(listed(&linked)[0][STATE_FIELD], RUNNING);
    assert_eq!(targets(&linked), json!([]));
}

/// The node's capture never ends on its own, so only the cancel can end it.
#[test]
fn transfer_cancel_during_capture_stops_it_and_restarts_the_source() {
    let (linked, service) = computing();
    let backend = service.fake_backend().unwrap();
    let capturing = backend.hold_next_capture();
    let body = transfer_body(&linked, &created(&linked), "move");
    let path = start_transfer(&linked, body);
    wait_for_transfer(&linked, &path, &capturing);
    let cancel = linked.rig.send(Method::DELETE, &path, None);
    assert_eq!(cancel.status, StatusCode::OK, "{}", cancel.body);
    assert_eq!(json_of(&cancel)["items"][0]["phase"], "capturing");
    assert_eq!(transfer_result(&linked, &path)["status"], "cancelled");
    assert_eq!(listed(&linked)[0][STATE_FIELD], RUNNING);
    assert_eq!(targets(&linked), json!([]));
    assert_eq!(backend.captures(), Vec::<String>::new());
}

/// The node holds the upload open after the hub stops sending, so only the abort can end it.
#[test]
fn transfer_cancel_to_a_linked_machine_ends_its_upload_and_restarts_the_source() {
    let (linked, _service) = computing();
    let copy = transfer_body(&linked, &created(&linked), "copy");
    let copied = transfer_result(&linked, &start_transfer(&linked, copy));
    assert_eq!(copied["status"], "copied", "{copied}");
    let state = linked.rig.hub.server.state();
    let sending = state.transfers.pause_send.get_or_init(Arc::default);
    let mut body = json!({
        "items":[{"node":SELF_NODE,"id":copied[ID_FIELD]}], "mode":"move", "to":linked.id,
    });
    let review = linked.rig.send(Method::POST, PLAN, Some(body.clone()));
    assert_eq!(review.status, StatusCode::OK, "{}", review.body);
    body["plan"] = json_of(&review);
    let path = start_transfer(&linked, body);
    if linked
        .rig
        .hub
        .block_on(async { time::timeout(WAIT, sending.notified()).await })
        .is_err()
    {
        panic!("{}", linked.rig.send(Method::GET, &path, None).body);
    }
    let cancel = linked.rig.send(Method::DELETE, &path, None);
    assert_eq!(cancel.status, StatusCode::OK, "{}", cancel.body);
    let ended = transfer_ended(&linked, &path);
    assert_eq!(
        ended["items"][0]["result"]["status"], "cancelled",
        "{ended}"
    );
    let overview = json_of(&linked.rig.send(Method::GET, TRANSFERS, None));
    assert_eq!(overview["settlements"], json!([]), "{overview}");
    let source = targets(&linked);
    assert_eq!(source[0][STATE_FIELD], RUNNING, "{source}");
    assert_eq!(listed(&linked).as_array().unwrap().len(), 1);
}

#[test_case(false; "rolls back before handoff")]
#[test_case(true; "finishes after handoff")]
fn transfer_recovers_after_target_activation(committed: bool) {
    let (linked, _service) = computing();
    let hub = &linked.rig.hub.server;
    let state = hub.state();
    let (_, stopped) = state
        .transfers
        .interrupt
        .get_or_init(|| (committed, Notify::new()));
    let path = start_transfer(&linked, transfer_body(&linked, &created(&linked), "move"));
    wait_for_transfer(&linked, &path, stopped);
    state.transfers.recover(&state, &hub.runtime);
    let result = transfer_result(&linked, &path);
    if committed {
        assert_eq!(result["status"], "moved", "{result}");
        assert_eq!(listed(&linked), json!([]));
        assert_eq!(targets(&linked)[0][STATE_FIELD], RUNNING);
    } else {
        assert_eq!(result["status"], "failed", "{result}");
        assert_eq!(listed(&linked)[0][STATE_FIELD], RUNNING);
        assert_eq!(targets(&linked), json!([]));
    }
}

#[test]
fn transfer_an_unsettled_handoff_waits_aside_until_settled_or_abandoned() {
    const SECOND: &str = "second";
    let (linked, _service) = computing();
    let state = linked.rig.hub.server.state();
    state.transfers.refuse_settle.store(true, Ordering::Relaxed);
    let needs_attention = |result: &Value| {
        let error = result["error"].as_str().unwrap_or_default();
        assert_eq!(result["status"], "failed", "{result}");
        assert!(
            error.starts_with(ATTENTION) && error.ends_with(REFUSED_SETTLE),
            "{result}"
        );
    };
    let first = start_transfer(&linked, transfer_body(&linked, &created(&linked), "move"));
    needs_attention(&transfer_result(&linked, &first));
    let made = created_as(&linked, SECOND);
    let second = start_transfer(&linked, transfer_body(&linked, &made, "copy"));
    let ended = transfer_ended(&linked, &second);
    needs_attention(&ended["items"][0]["result"]);
    let overview = || json_of(&linked.rig.send(Method::GET, TRANSFERS, None));
    let listed_now = overview();
    assert_eq!(listed_now["job"]["job"], ended["job"], "{listed_now}");
    assert_eq!(listed_now["settlements"].as_array().unwrap().len(), 2);
    let first_job = first.rsplit('/').next().unwrap();
    let abandon = SETTLEMENT
        .replace(JOB_PLACEHOLDER, first_job)
        .replace(INDEX_PLACEHOLDER, "0");
    let abandoned = linked.rig.send(Method::DELETE, &abandon, None);
    assert_eq!(abandoned.status, StatusCode::OK, "{}", abandoned.body);
    let remaining = &json_of(&abandoned)["settlements"];
    assert_eq!(remaining[0]["job"], ended["job"], "{remaining}");
    assert_eq!(
        linked.rig.send(Method::DELETE, &abandon, None).status,
        StatusCode::NOT_FOUND
    );
    state
        .transfers
        .refuse_settle
        .store(false, Ordering::Relaxed);
    state.transfers.retry_settlements();
    let since = format!("{second}?since={}&wait={}", ended["seq"], WAIT.as_secs());
    let settled = json_of(&linked.rig.send(Method::GET, &since, None));
    assert_eq!(
        settled["items"][0]["result"]["status"], "copied",
        "{settled}"
    );
    assert_eq!(overview()["settlements"], json!([]));
    let source = listed(&linked);
    let fenced = source
        .as_array()
        .unwrap()
        .iter()
        .find(|computer| computer[NAME_FIELD] == NAME)
        .unwrap();
    assert_eq!(
        fenced["lifecycle"]["transferring_to"], SELF_NODE,
        "{source}"
    );
}

#[test]
fn remote_enrollment_requires_consent_and_revokes_while_offline() {
    const PATH: &str = "/computers/_node";
    let (linked, service) = computing();
    let made = created(&linked);
    let computer: ComputerId = serde_json::from_value(made[ID_FIELD].clone()).unwrap();
    let hub = linked.rig.hub.server.links().unwrap().own_id();
    let host = linked.node.identity.public().node_id();
    let stop = linked.path(&of(STOP_PATH));
    let start = linked.path(&of(START_PATH));
    let Linked {
        rig,
        mut node,
        open,
        id,
    } = linked;
    let state = StateDir::from_path(node.root().to_owned());
    let store = ComputerStore::open(&state).unwrap();
    let remote = |request: Value| json!({"protocol":1, "action":"remote", "request":request});
    let call = |request| rig.send(Method::POST, &self_path(PATH), Some(remote(request)));
    let inspect = json!({"action":"review", "host":host, "id":computer, "name":NAME, "archive_sha256":ARCHIVE});
    let status = || {
        json_of(&call(
            json!({"action":"status", "host":host, "id":computer}),
        ))
    };
    let policy = LiveNodePolicy::from(NodePolicy {
        roots: Arc::new(Roots::new(&[node.root().to_owned()]).unwrap()),
        services: LinkService::ALL.into(),
        max_permission_mode: PermissionMode::Ask,
        allow_new_sessions: false,
    });
    node.live_policy = Some(policy.clone());
    let reconnect = |node: &mut TestNode, open, grants| {
        node.lose(open);
        rig.until_online(&id, false);
        node.store = Some(Arc::new(
            LinkStore::open(node.root())
                .unwrap()
                .with_computer_forwarding(grants),
        ));
        let open = when_unlocked(|| node.reconnect(&rig.hub)).unwrap();
        rig.until_online(&id, true);
        open
    };
    let open = reconnect(
        &mut node,
        open,
        vec![
            (NodeId::generate(), computer),
            (hub, ComputerId::generate()),
        ],
    );
    assert!(!call(inspect.clone()).status.is_success());
    let open = reconnect(&mut node, open, vec![(hub, computer)]);
    let builds = json!({"protocol":1, "action":"builds", "host":host, "download":false});
    service
        .fake_backend()
        .unwrap()
        .set_node_builds(vec![ARCHIVE]);
    let builds = rig.send(Method::POST, &self_path(PATH), Some(builds));
    assert_eq!(builds.status, StatusCode::OK, "{}", builds.body);
    assert_eq!(json_of(&builds)["view"]["archives"], json!([ARCHIVE]));
    let mut missing = inspect.clone();
    missing["archive_sha256"] = json!(vec![0; 32]);
    assert!(!call(missing).status.is_success());
    let reply = call(inspect.clone());
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let review = json_of(&reply)["review"].clone();
    let enable = |review: &Value| call(json!({"action":"enable", "review":review}));
    let mut stale = review.clone();
    stale["target"]["binding"]["boot"] = json!(u64::MAX);
    assert!(!enable(&stale).status.is_success());
    assert_eq!(status()[STATE_FIELD], "disabled");
    assert!(store.node_enrollment(computer).unwrap().is_none());
    let open = reconnect(&mut node, open, vec![(hub, computer)]);
    assert!(!enable(&review).status.is_success());
    let review = json_of(&call(inspect.clone()))["review"].clone();
    let reply = enable(&review);
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let binding = store.node_enrollment(computer).unwrap().unwrap();
    assert_eq!(binding.hub, hub);
    assert_eq!(binding.host, host);
    assert_eq!(binding.archive_sha256, ARCHIVE);
    assert_eq!(json_of(&reply), json_of(&enable(&review)));
    let registered = |digest: [u8; 32]| {
        let mut registered = json_of(&reply);
        registered["archive_sha256"] = json!(digest);
        registered
    };
    assert_eq!(status(), registered(ARCHIVE));
    let stage = |revision, digest| {
        call(
            json!({"action":"stage", "host":host, "id":computer, "name":NAME,
            "archive_sha256":digest, "expected":{"enrollment":binding.revision,
            "boot":made["lifecycle"]["boot"], "revision":revision}}),
        )
    };
    let revision = || store.lifecycle(computer).unwrap().unwrap().revision;
    assert!(!stage(revision(), REPLACEMENT).status.is_success());
    assert_eq!(rig.send(Method::POST, &stop, None).status, StatusCode::OK);
    let before = revision();
    assert!(!stage(before + 1, REPLACEMENT).status.is_success());
    assert!(!stage(before, [0; 32]).status.is_success());
    assert_eq!(store.node_enrollment(computer).unwrap().unwrap(), binding);
    let staged = stage(before, REPLACEMENT);
    assert_eq!(staged.status, StatusCode::OK, "{}", staged.body);
    assert_eq!(json_of(&staged)[STATE_FIELD], "staged");
    assert_eq!(json_of(&stage(before, REPLACEMENT)), json_of(&staged));
    assert!(!stage(before, ARCHIVE).status.is_success());
    assert_eq!(revision(), before + 1);
    let binding = ComputerNode {
        archive_sha256: REPLACEMENT,
        ..binding
    };
    assert_eq!(store.node_enrollment(computer).unwrap().unwrap(), binding);
    assert_eq!(status(), registered(REPLACEMENT));
    let mut inspect = inspect;
    inspect["archive_sha256"] = json!(REPLACEMENT);
    assert!(call(inspect.clone()).status.is_success());
    let restart = |boot, revision, digest| {
        call(
            json!({"action":"restart", "host":host, "id":computer, "name":NAME,
        "archive_sha256":digest, "expected":{"enrollment":binding.revision, "boot":boot, "revision":revision}}),
        )
    };
    let stopped = store.lifecycle(computer).unwrap().unwrap();
    assert!(
        !restart(stopped.boot, revision(), ARCHIVE)
            .status
            .is_success()
    );
    let started = rig.send(Method::POST, &start, None);
    assert_eq!(started.status, StatusCode::OK, "{}", started.body);
    let current = store.lifecycle(computer).unwrap().unwrap();
    assert!(current.boot > stopped.boot);
    assert!(
        !restart(stopped.boot, current.revision, ARCHIVE)
            .status
            .is_success()
    );
    assert!(
        !restart(current.boot, current.revision, [0; 32])
            .status
            .is_success()
    );
    let verified = restart(current.boot, current.revision, ARCHIVE);
    assert_eq!(verified.status, StatusCode::OK, "{}", verified.body);
    assert_eq!(json_of(&verified)[STATE_FIELD], "installation_verified");
    assert_eq!(
        json_of(&verified),
        json_of(&restart(current.boot, current.revision, ARCHIVE))
    );
    assert!(
        !restart(current.boot, current.revision, REPLACEMENT)
            .status
            .is_success()
    );
    assert_eq!(revision(), current.revision + 1);
    let binding = store
        .node_for_boot(computer, current.boot, now_ms())
        .unwrap()
        .unwrap();
    assert!(binding.restart_verified);
    assert_eq!(binding.archive_sha256, ARCHIVE);
    policy.set_paused(true).unwrap();
    assert!(
        !restart(current.boot, revision(), REPLACEMENT)
            .status
            .is_success()
    );
    assert!(!call(inspect).status.is_success());
    assert!(!stage(revision(), ARCHIVE).status.is_success());
    node.lose(open);
    rig.until_online(&id, false);
    assert_eq!(status()[STATE_FIELD], "disconnected");
    let disable = |revision| {
        call(json!({"action":"disable", "host":host, "id":computer, "enrollment":revision}))
    };
    assert!(!disable(binding.revision + 1).status.is_success());
    assert_eq!(disable(binding.revision).status, StatusCode::OK);
    assert_eq!(status()[STATE_FIELD], "disabled");
    assert_eq!(store.node_enrollment(computer).unwrap(), Some(binding));
    node.store = Some(Arc::new(LinkStore::open(node.root()).unwrap()));
    let reconnected = when_unlocked(|| node.reconnect(&rig.hub)).unwrap();
    eventually(NEVER_ACKED, || {
        store.node_enrollment(computer).unwrap().is_none()
    });
    node.lose(reconnected);
}

#[test]
fn the_hubs_page_makes_stops_and_removes_a_linked_machines_computer() {
    let (linked, _service) = computing();
    let mut stream = StatusStream::open(&linked.rig);

    let made = created(&linked);
    stream.until(&linked.rig, |name, told| {
        name == COMPUTERS_EVENT && told[NODE_FIELD] == linked.id.as_str()
    });
    let listed_made = listed(&linked);
    let stopped = linked
        .rig
        .send(Method::POST, &linked.path(&of(STOP_PATH)), None);
    let removed = linked
        .rig
        .send(Method::DELETE, &linked.path(&of(COMPUTER_PATH)), None);

    assert_eq!(made[STATE_FIELD], RUNNING);
    assert_eq!(listed_made, json!([made]));
    assert_eq!(stopped.status, StatusCode::OK, "{}", stopped.body);
    assert_eq!(json_of(&stopped)[STATE_FIELD], STOPPED);
    assert_eq!(removed.status, StatusCode::NO_CONTENT, "{}", removed.body);
    assert_eq!(listed(&linked), json!([]));
}

#[test]
fn a_linked_node_keeps_drafts_private_and_refuses_a_stale_seal() {
    let (linked, _service) = computing();
    let get = |path| json_of(&linked.rig.send(Method::GET, &linked.path(path), None));
    let post = |body| {
        linked
            .rig
            .send(Method::POST, &linked.path(TEMPLATES_PATH), Some(body))
    };
    let images = get(IMAGES_PATH);
    let image = images
        .as_array()
        .unwrap()
        .iter()
        .find(|image| image[ID_FIELD] == TEMPLATE_BASE)
        .unwrap();
    let create = post(json!({
        "protocol": TEMPLATE_PROTOCOL, "action":"draft", "name":NAME, "image":TEMPLATE_BASE,
        "digest":image["local_digest"], "home_gib":HOME_GIB,
        "size":{"cpus":TEMPLATE_CPUS,"memory_mib":TEMPLATE_MEMORY_MIB,"disk_gib":TEMPLATE_DISK_GIB}
    }));
    assert_eq!(create.status, StatusCode::OK, "{}", create.body);
    let draft = &json_of(&create)["computer"];
    assert_eq!(draft["lifecycle"]["kind"], "draft");
    let catalog = get(TEMPLATES_PATH);
    let home = |body| {
        linked
            .rig
            .send(Method::POST, &linked.path(INITIAL_HOME_PATH), Some(body))
    };
    let mut list = json!({"protocol":catalog["initial_home"],"template":draft[ID_FIELD],
        "revision":catalog["templates"][0]["revision"],"boot":draft["lifecycle"]["boot"],"action":"list","area":"draft"});
    let files = home(list.clone());
    assert_eq!(files.status, StatusCode::OK, "{}", files.body);
    assert!(
        json_of(&files)["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["kind"] == "excluded")
    );
    list.as_object_mut().unwrap().remove("area");
    list["action"] = json!("write");
    list["path"] = json!(NAME);
    list["content"] = json!(STANDARD.encode(vec![0; 64 * 1024]));
    list["expected"] = Value::Null;
    list["executable"] = json!(false);
    list["boot"] = json!(draft["lifecycle"]["boot"].as_u64().unwrap() + 1);
    assert_eq!(home(list).status, StatusCode::CONFLICT);
    assert_eq!(
        agent(&linked, Via::Session, AgentRequest::List).unwrap(),
        json!([])
    );
    assert!(
        agent(
            &linked,
            Via::Session,
            AgentRequest::Get {
                name: NAME.to_owned()
            }
        )
        .is_err()
    );
    let stop = format!(
        "{}?id={}&boot={}",
        of(STOP_PATH),
        draft[ID_FIELD].as_str().unwrap(),
        draft["lifecycle"]["boot"]
    );
    let reply = linked.rig.send(Method::POST, &linked.path(&stop), None);
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let listing = get(TEMPLATES_PATH);
    assert_eq!(listing[PROTOCOL_FIELD], TEMPLATE_PROTOCOL);
    let template = &listing["templates"][0];
    assert_eq!(template[ID_FIELD], draft[ID_FIELD]);
    let seal = json!({"protocol": TEMPLATE_PROTOCOL,"action":"seal","template":template[ID_FIELD],"revision":template["revision"]});
    let sealed = post(seal.clone());
    assert_eq!(sealed.status, StatusCode::OK, "{}", sealed.body);
    let stale = post(seal);
    assert_eq!(stale.status, StatusCode::CONFLICT, "{}", stale.body);
    assert_eq!(json_of(&stale)[REASON_FIELD], REASON_CHANGED);
    assert_eq!(
        get(TEMPLATES_PATH)["templates"][0]["systems"][0][ID_FIELD],
        json_of(&sealed)["system"]
    );
    let images = || agent(&linked, Via::Session, AgentRequest::Published {}).unwrap();
    assert_eq!(images(), json!([]));
    let version = |action| {
        let revision = &get(TEMPLATES_PATH)["templates"][0]["revision"];
        let mut body = json!({
            "protocol": TEMPLATE_PROTOCOL, "action": action, "template": template[ID_FIELD],
            "revision": revision, "system": json_of(&sealed)["system"],
        });
        if action == "publish" {
            body["notes"] = json!(NEVER_ECHOED);
        }
        let reply = post(body);
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        json_of(&reply)
    };
    version("preview");
    assert_eq!(images(), json!([]));
    let published = version("publish");
    let expected = json!({"id": template[ID_FIELD], "name": NAME, "current": true,
        "system": json_of(&sealed)["system"], "version": published["version"]});
    assert_eq!(images(), json!([expected]));
    let launch = serde_json::from_value(json!({
        "kind": "linked", "name": "linked-dev", "image": expected[ID_FIELD],
        "version": expected["version"], "network": "offline", "home_gib": HOME_GIB,
        "cpus": TEMPLATE_CPUS, "memory_mib": TEMPLATE_MEMORY_MIB, "disk_gib": TEMPLATE_DISK_GIB,
    }))
    .unwrap();
    let made = agent(&linked, Via::Session, AgentRequest::Private { launch }).unwrap();
    assert_eq!(made["created_by"], SESSION);
    assert_eq!(made["lifecycle"]["pinned"], expected["version"]);
    assert_eq!(made["review"]["template"], expected[ID_FIELD]);
    assert_eq!(made["review"]["version"], expected["version"]);
    assert_eq!(made["review"]["network"], "offline (live)");
}

#[test]
fn a_linked_user_can_keep_a_disposable_but_a_session_cannot_change_its_firewall() {
    let (linked, _service) = computing();
    let user = |request| user(&linked, request);
    let images = user(AgentRequest::Images).unwrap();
    let base = images
        .as_array()
        .unwrap()
        .iter()
        .find(|image| image[ID_FIELD] == TEMPLATE_BASE)
        .unwrap();
    let start = json!({
        "protocol": LAUNCH_PROTOCOL, "action":"start", "minutes":60, "home_gib":HOME_GIB,
        "source":{"kind":"image","image":TEMPLATE_BASE,"digest":base["local_digest"]},
        "size":{"cpus":TEMPLATE_CPUS,"memory_mib":TEMPLATE_MEMORY_MIB,"disk_gib":TEMPLATE_DISK_GIB},
        "firewall":{"version":1,"mode":"restricted","rules":[]}
    });
    let launch = || AgentRequest::Launches {
        request: start.clone(),
    };
    assert!(agent(&linked, Via::Session, launch()).is_err());
    let made = &user(launch()).unwrap()["computer"];
    let list = || {
        user(AgentRequest::Firewall {
            request: json!({"protocol":FIREWALL_PROTOCOL,"action":"list"}),
        })
        .unwrap()
    };
    let view = &list()["computers"][0];
    assert_eq!(view[ID_FIELD], made[ID_FIELD]);
    assert_eq!(view["policy"]["mode"], "restricted");
    let block = || AgentRequest::Firewall {
        request: json!({"protocol":FIREWALL_PROTOCOL,"action":"block","target":{
            "id":view[ID_FIELD],"boot":view["boot"],"revision":view["revision"]
        }}),
    };
    assert!(agent(&linked, Via::Session, block()).is_err());
    assert_eq!(user(block()).unwrap()["computers"][0]["status"], "live");
    assert!(user(block()).is_err());
    let keep = || AgentRequest::Launches {
        request: json!({
            "protocol": LAUNCH_PROTOCOL,"action":"clone","source":made[ID_FIELD],"name":NAME,
            "boot":made["lifecycle"]["boot"],"revision":made["lifecycle"]["revision"],"stop":true
        }),
    };
    assert!(agent(&linked, Via::Session, keep()).is_err());
    let copy = &user(keep()).unwrap()["computer"];
    assert_ne!(copy[ID_FIELD], made[ID_FIELD]);
    assert_eq!(copy["lifecycle"]["kind"], "independent");
    let listed = list();
    let remaining = listed["computers"].as_array().unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0][ID_FIELD], copy[ID_FIELD]);
    assert_eq!(remaining[0]["policy"]["mode"], "offline");
}

#[test]
fn the_hubs_page_changes_the_size_of_a_linked_machines_computer() {
    let (linked, _service) = computing();
    let made = created(&linked);
    let change = json!({ "id": made[ID_FIELD], "cpus": MORE_CPUS });
    let mut saved = change.clone();
    saved["revision"] = made["revision"].clone();
    saved["policy"] = json!("next_start");
    let send = |path: &str, body: &Value| {
        linked
            .rig
            .send(Method::POST, &linked.path(&of(path)), Some(body.clone()))
    };

    let planned = send(SIZE_PLAN_PATH, &change);
    let resized = send(SIZE_PATH, &saved);
    let stale = send(SIZE_PATH, &saved);
    let older = send(UNKNOWN_ROUTE, &saved);

    assert_eq!(planned.status, StatusCode::OK, "{}", planned.body);
    assert_eq!(json_of(&planned)["effects"][0]["effect"], "after_restart");
    assert_eq!(resized.status, StatusCode::OK, "{}", resized.body);
    assert_eq!(json_of(&resized)["next_start"]["cpus"], MORE_CPUS);
    assert_eq!(stale.status, StatusCode::CONFLICT, "{}", stale.body);
    assert_eq!(json_of(&stale)[REASON_FIELD], REASON_CHANGED);
    assert_eq!(older.status, StatusCode::NOT_FOUND, "{}", older.body);
    assert!(
        serde_json::from_str::<Value>(&older.body)
            .map_or(true, |body| body[REASON_FIELD].is_null()),
        "{}",
        older.body
    );
}

#[test_case(Via::Session ; "from_a_session")]
#[test_case(Via::CommandLine ; "from_the_command_line")]
fn an_agent_on_the_hub_drives_a_linked_machines_computer(via: Via) {
    let (linked, service) = computing();
    service.fake_backend().unwrap().on_exec(
        Command::Shell(COMMAND.to_owned()),
        CannedExec {
            stdout: PRINTED.as_bytes().to_vec(),
            ..CannedExec::default()
        },
    );

    let made = agent(&linked, via, create()).unwrap();
    let ran = agent(
        &linked,
        via,
        AgentRequest::Exec {
            name: NAME.to_owned(),
            command: COMMAND.to_owned(),
            cwd: None,
            env: BTreeMap::new(),
            timeout_sec: None,
        },
    )
    .unwrap();
    let shot = agent(
        &linked,
        via,
        AgentRequest::Screenshot {
            name: NAME.to_owned(),
            max_dimension: None,
            fresh: true,
            reask: false,
        },
    )
    .unwrap();
    let removed = agent(
        &linked,
        via,
        AgentRequest::Remove {
            name: NAME.to_owned(),
            stop: true,
        },
    );

    assert_eq!(made[NAME_FIELD], NAME);
    let ran: ExecReply = serde_json::from_value(ran).unwrap();
    assert_eq!(ran.stdout.text, PRINTED);
    let shot: ScreenshotReply = serde_json::from_value(shot).unwrap();
    assert!(shot.png.is_some_and(|png| !png.is_empty()));
    assert!(removed.is_ok(), "{removed:?}");
    assert_eq!(listed(&linked), json!([]));
}

#[test]
fn a_linked_machines_computer_streams_its_terminal_and_desktop_through_the_hub() {
    let (linked, _service) = computing();
    created(&linked);

    let terminals = linked.path(TERMINALS_PATH);
    let host = linked
        .rig
        .send(Method::POST, &terminals, Some(json!({"cwd": GUEST_HOME})));
    assert_eq!(host.status, StatusCode::FORBIDDEN, "{}", host.body);
    let opened = linked.rig.send(
        Method::POST,
        &linked.path(&of(COMPUTER_TERMINALS_PATH)),
        None,
    );
    assert_eq!(opened.status, StatusCode::CREATED, "{}", opened.body);
    let info = json_of(&opened);
    assert_eq!(info["cwd"], GUEST_HOME);
    let terminal = info[ID_FIELD].to_string();
    let listed = linked.rig.send(Method::GET, &terminals, None);
    assert_eq!(json_of(&listed), json!([info]));
    let at = |path: &str| linked.path(&path.replace(TERMINAL_ID_PLACEHOLDER, &terminal));
    let ticket = linked
        .rig
        .send(Method::POST, &at(TERMINAL_TICKET_PATH), None);
    assert_eq!(ticket.status, StatusCode::OK, "{}", ticket.body);
    let mut socket = linked.rig.open_socket(
        &at(TERMINAL_CONNECT_PATH),
        &format!(
            "{TERMINAL_PROTOCOL}, {TICKET_PROTOCOL_PREFIX}{}",
            json_of(&ticket)[TICKET_FIELD].as_str().unwrap()
        ),
    );
    let echoed = linked.rig.hub.block_on(echoes(&mut socket));

    let ticket = linked
        .rig
        .send(Method::POST, &linked.path(&of(DESKTOP_TICKET_PATH)), None);
    assert_eq!(ticket.status, StatusCode::OK, "{}", ticket.body);
    let mut desktop = linked.rig.open_socket(
        &linked.path(&of(DESKTOP_CONNECT_PATH)),
        &format!(
            "{DESKTOP_PROTOCOL}, {TICKET_PROTOCOL_PREFIX}{}",
            json_of(&ticket)[TICKET_FIELD].as_str().unwrap()
        ),
    );
    let hello = linked.rig.hub.block_on(async {
        time::timeout(WAIT, async {
            loop {
                match desktop.next().await {
                    Some(Ok(Message::Text(text))) => {
                        return serde_json::from_str::<Value>(&text).unwrap();
                    }
                    Some(Ok(_)) => {}
                    None | Some(Err(_)) => panic!("{NEVER_HELLO}"),
                }
            }
        })
        .await
        .expect(NEVER_HELLO)
    });

    assert!(echoed, "{NEVER_ECHOED}");
    assert_eq!(hello[TYPE_FIELD], HELLO);
    assert_eq!(hello[PROTOCOL_FIELD], DESKTOP_STREAM_PROTOCOL);
}

/// A device signed in to the hub drives computers from the page, never as an agent, so the node
/// refuses its agent's calls, as it refuses a call that came from no hub.
#[test]
fn a_node_takes_an_agents_call_only_from_its_hub_for_the_command_line() {
    let (linked, _service) = computing();
    let list = call(AgentRequest::List);

    let from_a_device = posted_as(&linked, &linked.rig.token, &list);
    let mut unsigned = Request::new(Body::from(serde_json::to_vec(&list).unwrap()));
    *unsigned.method_mut() = Method::POST;
    *unsigned.uri_mut() = AGENT_PATH.parse().unwrap();
    unsigned.extensions_mut().insert(Caller {
        principal: None,
        same_origin: true,
        session: None,
    });
    let from_no_hub = linked.node.runtime.block_on(async {
        let response = linked.node.node.http(unsigned).await;
        let status = response.status();
        (
            status,
            to_bytes(response.into_body(), usize::MAX).await.unwrap(),
        )
    });

    assert_eq!(
        from_a_device.status,
        StatusCode::FORBIDDEN,
        "{}",
        from_a_device.body
    );
    assert_eq!(
        from_no_hub.0,
        StatusCode::UNAUTHORIZED,
        "{}",
        String::from_utf8_lossy(&from_no_hub.1)
    );
}

#[test_case(Via::Session ; "from_a_session")]
#[test_case(Via::CommandLine ; "from_the_command_line")]
fn an_agent_is_told_a_linked_machine_is_offline(via: Via) {
    let (linked, _service) = computing();
    linked.open.lose();
    linked.rig.until_online(&linked.id, false);

    let page = linked
        .rig
        .send(Method::GET, &linked.path(COMPUTERS_PATH), None);
    let refusal = match via {
        Via::Session => agent(&linked, via, AgentRequest::List).unwrap_err(),
        Via::CommandLine => {
            let secret = linked.rig.hub.server.secret().expose();
            posted_as(&linked, secret, &call(AgentRequest::List)).body
        }
    };

    assert_eq!(
        (page.status, page.body.as_str()),
        (StatusCode::SERVICE_UNAVAILABLE, NODE_OFFLINE)
    );
    match via {
        Via::Session => assert!(refusal.starts_with(LINKED_UNREACHABLE), "{refusal}"),
        Via::CommandLine => assert_eq!(refusal, NODE_OFFLINE),
    }
}

/// The hub proves the session a call claims before it tells a node, and a node takes that claim
/// only from its hub: a caller with the secret claiming the session reaches none of its terminal's
/// attribution, screenshots or run.
#[test]
fn a_linked_machine_keys_an_agents_call_on_the_session_its_hub_proved() {
    let (linked, _service) = computing();
    agent(&linked, Via::Session, create()).unwrap();
    let open = || AgentRequest::Terminal {
        name: NAME.to_owned(),
        terminal: None,
    };
    let opener = |opened: Result<Value, String>| {
        let terminal = opened.unwrap()[TERMINAL_FIELD].as_u64().unwrap();
        agent(&linked, Via::Session, AgentRequest::Describe { terminal }).unwrap()[OPENER_FIELD]
            .clone()
    };
    let screenshot = AgentRequest::Screenshot {
        name: NAME.to_owned(),
        max_dimension: None,
        fresh: true,
        reask: false,
    };
    let shot: ScreenshotReply =
        serde_json::from_value(agent(&linked, Via::Session, screenshot).unwrap()).unwrap();
    let click = AgentRequest::Click {
        name: NAME.to_owned(),
        screenshot_id: shot.screenshot_id.clone(),
        x: 0,
        y: 0,
        button: PointerButton::Left,
        screenshot: false,
    };
    agent(&linked, Via::Session, start(RUN)).unwrap();

    let opened_by_session = opener(agent(&linked, Via::Session, open()));
    let opened_by_claimant = opener(claimed(&linked, open()));
    let clicked = claimed(&linked, click);
    let started_by_claimant = claimed(&linked, start(OTHER_RUN));
    let started_by_session = agent(&linked, Via::Session, start(OTHER_RUN));

    assert_eq!(opened_by_session, json!(SESSION));
    assert_eq!(opened_by_claimant, Value::Null);
    assert_eq!(
        clicked,
        Err(ShotError::Unknown(shot.screenshot_id).to_string())
    );
    assert_eq!(started_by_claimant, Err(DESKTOP_ANOTHER_RUN.to_owned()));
    assert!(started_by_session.is_ok(), "{started_by_session:?}");
}
