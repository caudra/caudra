//! A linked machine's computers through its hub: the hub's pages make, open, stop and remove
//! them, and the agents of the hub's sessions and command line drive them, while the node takes
//! an agent's call only from its hub acting for the command line.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::thread;
use std::time::Instant;

use axum::body::{Body, to_bytes};
use axum::extract::Request;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use caudra_agent::tools::native::computer::wire::{
    AGENT_PATH, AgentCall, AgentReply, AgentRequest, ExecReply, PROTOCOL_VERSION, PointerButton,
    ScreenshotReply,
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
use caudra_storage::id::{ComputerId, NodeId};
use caudra_storage::sessions::PermissionMode;
use futures_util::StreamExt;
use http::{Method, StatusCode};
use serde_json::{Value, json};
use test_case::test_case;
use tokio::time;
use tokio_tungstenite::tungstenite::Message;

use super::{
    ID_FIELD, LinkStore, Linked, NEVER_ECHOED, POLL, StatusStream, TICKET_FIELD, TestNode, WAIT,
    echoes, eventually, link_hub,
};
use crate::acp_socket::{NODE_FIELD, TICKET_PROTOCOL_PREFIX};
use crate::computer_reach::{LINKED_UNREACHABLE, forwarded};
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
use crate::node::Caller;
use crate::roots::Roots;
use crate::routes::NODE_OFFLINE;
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
pub(in crate::link) const ARCHIVE: [u8; 32] = [7; 32];
pub(in crate::link) const REPLACEMENT: [u8; 32] = [9; 32];
const MORE_CPUS: u32 = 16;
const REASON_FIELD: &str = "reason";
const REASON_CHANGED: &str = "changed";
/// A route under a computer that no Caudra serves, as the size routes are to an older one.
const UNKNOWN_ROUTE: &str = "/computers/{name}/unknown";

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
    (Linked::start_with(node), service)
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
        .insert(&ComputerRecord {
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
        })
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

fn json_of(reply: &Reply) -> Value {
    serde_json::from_str(&reply.body).unwrap()
}

/// Creates computer [`NAME`] on the node from the hub's page, and answers it once the create
/// settled, within [`WAIT`].
fn created(linked: &Linked) -> Value {
    let reply = linked.rig.send(
        Method::POST,
        &linked.path(COMPUTERS_PATH),
        Some(json!({ NAME_FIELD: NAME, "image": IMAGE })),
    );
    assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.body);
    assert_eq!(json_of(&reply)[STATE_FIELD], CREATING);
    let deadline = Instant::now() + WAIT;
    loop {
        let got = linked
            .rig
            .send(Method::GET, &linked.path(&of(COMPUTER_PATH)), None);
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
        version: PROTOCOL_VERSION,
        session: Some(SESSION.to_owned()),
        user: false,
        computer: None,
        boot: None,
        review: None,
        control: None,
        lease: None,
        node: None,
        apps: None,
        request,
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

#[test]
fn remote_enrollment_requires_consent_and_revokes_while_offline() {
    const PATH: &str = "/computers/_node";
    let (linked, _service) = computing();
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
    assert_eq!(status(), json_of(&reply));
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
    assert_eq!(status(), json_of(&reply));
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
    let user = |request| -> Result<Value, String> {
        let call = AgentCall {
            user: true,
            session: None,
            ..call(request)
        };
        replied(&posted_as(
            &linked,
            linked.rig.hub.server.secret().expose(),
            &call,
        ))
        .into()
    };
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
