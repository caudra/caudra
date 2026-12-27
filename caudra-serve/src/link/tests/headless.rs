//! `caudra node` against a real hub: it pairs with an invitation, dials the
//! hub, serves it inside its roots, dials it again once the hub restarts,
//! and stops for good once the hub revokes it or `caudra link remove`
//! forgets the hub.

use std::collections::BTreeSet;
use std::fs;
#[cfg(unix)]
use std::future;
#[cfg(unix)]
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use caudra_agent::tools::native::skill::SKILL_FILE;
use caudra_agent::worktree::Backend;
#[cfg(unix)]
use caudra_browser::agent::{
    AGENT_PATH, AGENT_PROTOCOL_VERSION, AgentCall, AgentReply, AgentRequest,
};
#[cfg(unix)]
use caudra_config::spaces::CallerSpace;
use caudra_config::{ComputersConfig, LinkService};
use caudra_link::{
    AddressKind, CloseCode, HubAddress, HubPin, HubTrust, Invitation, Management, NodeIdentity,
    TrustState,
};
use caudra_storage::StateDir;
use caudra_storage::hub_managed::{SKILLS_DIR, hub_managed_dir};
use caudra_storage::id::{LibraryEntryId, SessionId};
use caudra_storage::sessions::{
    OpenSession, PermissionMode, Session, SessionDatabase, SessionLease,
};
use futures_util::{SinkExt, StreamExt};
use http::{Method, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::test_case;
use tokio::time;
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;

use super::{
    Agent, ECHOES_INPUT, ENTER, FILE, FIRST_INPUT, HUB_LABEL, ID_FIELD, ID_PLACEHOLDER, INITIALIZE,
    INSTANCE_FIELD, INSTANCES_FIELD, LABEL_FIELD, MODEL, NEVER_ECHOED, NEW_SESSION, NODE_EVENT,
    NODE_FIELD, NODES_EVENT, NODES_PATH, ORIGINAL, PAGE_ID, PAUSED_FIELD, PROJECT_DIRECTORY,
    PROJECTS_EVENT, PROMPT, PROTOCOL_VERSION, REPLY, REVISION_FIELD, Rig, StatusStream,
    TICKET_FIELD, TYPED, WAIT, WEBSOCKET_SCHEME, WORKTREES_FIELD, eventually, git,
};
#[cfg(unix)]
use super::{PID_FIELD, told_status};
#[cfg(unix)]
use crate::ServeError;
use crate::acp_socket::TICKET_PROTOCOL_PREFIX;
#[cfg(unix)]
use crate::browser::{NODE_UNREACHABLE, NOT_A_PROJECT, NOT_SERVING, browser_reach};
#[cfg(unix)]
use crate::client::Client;
use crate::instance::SERVE_DIRECTORY;
#[cfg(unix)]
use crate::instance::{read_record, record_path};
#[cfg(unix)]
use crate::link::LinkPhase;
use crate::link::dial::LinkStore;
use crate::link::headless::{
    ALREADY_PAIRED_LINE, HeadlessNode, LinkedProcess, NO_PAIRED_HUB_LINE, NODE_READY_LINE,
    NODE_RUNNING, NodeError, NodeParts, NodePolicy, has_linked_machine, host_label, hub_lines,
    hub_status, linked_labels, manage_hub, own_node_id, pair_hub, pair_unless_paired, remove_hub,
    reset_key, reset_key_preview,
};
use crate::link::node_controls::NODE_PAGE_PATH;
use crate::link::now_ms;
use crate::link::registry::{Grant, NodeRegistry};
use crate::link::{LINK_PATH, LiveNodePolicy, NodeLabel, POLICY_CHANGED, RoutingRefusal};
#[cfg(unix)]
use crate::manage::CAPABILITIES_PATH;
use crate::manage::library::mirror::{Manifest, ManifestEntry, ManifestFile, MirrorLock, apply};
use crate::manage::library::store::{EntryFile, Kind, revision_of};
use crate::node::{NODES_PREFIX, NOT_SERVED};
#[cfg(unix)]
use crate::node::{SELF_NODE, SELF_PREFIX};
use crate::node_instance::NodeClaim;
#[cfg(unix)]
use crate::node_instance::{NODE_RECORD_FILE, read_node_record, restart_node, stop_node};
#[cfg(unix)]
use crate::projects::path_id;
use crate::projects::{PROJECTS_PATH, ProjectError, Projects};
use crate::removals::HostClaim;
#[cfg(unix)]
use crate::restart::CANNOT_RESTART;
use crate::restart::Restarts;
use crate::roots::Roots;
use crate::sessions::HostSessions;
use crate::sessions::tests::Message as StoredMessage;
use crate::terminal::{
    OUTPUT_TAG, TERMINAL_CONNECT_PATH, TERMINAL_PROTOCOL, TERMINAL_TICKET_PATH, TERMINALS_PATH,
};
#[cfg(unix)]
use crate::test_server::TestServer;
use crate::test_server::{
    RAW_MODE, TEST_CONFIG_DIRECTORY, no_status, private_dir, projects_of, terminal_hello,
};
use crate::workbench::CONFIG_NEEDS_TERMINAL;

const ROOT_DIRECTORY: &str = "root";
const SELF_NAMED: &str = "gpu-01";
const OTHER_NAME: &str = "gpu-02";
const RENAMED: &str = "Build box";
const NO_HOST_NAME: &str = "this machine's host name makes no node name";
const ELSEWHERE: &str = "elsewhere";
const TRAVERSAL: &str = "root/project/../../elsewhere";
#[cfg(unix)]
const ESCAPE: &str = "root/escape";
const REVOKED_STATUS: &str = "revoked";
const REMOVED_STATUS: &str = "removed";
const LINK_BACKUPS: &str = "backups/link";
const ERROR_FIELD: &str = "error";
const POLICY_FIELD: &str = "policy";
const ROOTS_FIELD: &str = "roots";
const ROOT_FIELD: &str = "root";
const MAIN_BRANCH: &str = "main";
const FRESH_BRANCH: &str = "fresh-start";
const NO_POLICY: &str = "the hub never listed the node's policy";
const NEVER_STOPPED: &str = "the node did not stop in time";
const STILL_LINKS: &str = "a node with no hub left to link to started";
const SILENT_HUB: &str = "ws://127.0.0.1:1/link";
const SILENT_HUB_PAGE: &str = "http://127.0.0.1:1";
const BINARY_FAILS: &str = "Not restarting: the binary failed.";
const STOPPED_ON_REFUSAL: &str = "a refused restart stopped the node";
#[cfg(unix)]
const NOT_BACK: &str = "the restart did not wait for the node that took its place";
#[cfg(unix)]
const PROCESS_KIND_FIELD: &str = "process_kind";
#[cfg(unix)]
const TUI_KIND: &str = "tui";
#[cfg(unix)]
const HELD_BY_FIELD: &str = "held_by";
const SESSION_FIELD: &str = "session";
const KIND_FIELD: &str = "kind";
#[cfg(unix)]
const NEVER_LISTED_INSTANCES: &str = "the hub did not list both TUI instances";
#[cfg(unix)]
const STILL_LISTED_INSTANCE: &str = "the disconnected TUI instance stayed listed";
#[cfg(unix)]
const NEVER_LENT: &str = "the hub never listed the TUI's folder on the node";
#[cfg(unix)]
const NEVER_WITHDRAWN: &str = "the node kept the folder of a TUI that left";
#[cfg(unix)]
const NEVER_LENT_TO_SERVER: &str = "the server never listed the folder its TUI lends";
#[cfg(unix)]
const NEVER_WITHDRAWN_FROM_SERVER: &str = "the server kept the folder of a TUI that left";
#[cfg(unix)]
const CACHE_DIRECTORY: &str = "cache";
#[cfg(unix)]
const STOPPED_TUI: &str = "disconnecting or revoking a TUI stopped its host";
const RUNNING_HEADLESS: &str = "stopping a headless node left its host running";
#[cfg(unix)]
const SECOND_ROOT: &str = "second-root";
#[cfg(unix)]
const LINK_DISABLED_REASON: &str = "linking turned off in the TUI";
#[cfg(unix)]
const CLIENT_NOT_COUNTED: &str = "the ACP client was not counted";
#[cfg(unix)]
const CLIENT_NOT_REMOVED: &str = "the closed ACP client stayed counted";
#[cfg(unix)]
const OFF_INITIALIZE_ID: u64 = 1;
#[cfg(unix)]
const ALLOW_NEW_FIELD: &str = "allow_new_sessions";
#[cfg(unix)]
const MODE_FIELD: &str = "max_permission_mode";
#[cfg(unix)]
const SERVICES_FIELD: &str = "services";
#[cfg(unix)]
const NEW_SESSION_FIELD: &str = "new_session";
#[cfg(unix)]
const CWD_FIELD: &str = "cwd";
const RESULT_FIELD: &str = "result";
#[cfg(unix)]
const AGENT_INFO_FIELD: &str = "agentInfo";
#[cfg(unix)]
const NAME_FIELD: &str = "name";
const CANDIDATES_FIELD: &str = "candidates";
const REASON_FIELD: &str = "reason";
const POLICY_CLOSE_CODE: u16 = 1008;
const CAUDRA_CONFIG: &str = "caudra.config";
const MOUNTS_FIELD: &str = "mounts";
const HUB_SKILL_NAME: &str = "review";
const HUB_SKILL_TEXT: &str = "---\ndescription: Review\n---\nRead the diff.\n";
const UNMANAGED_HUB: &str = "node_gone";
const KEPT_COPY: &str = "the managing hub's copies did not survive a start";
const LEFT_COPY: &str = "hub copies stayed once no hub manages the machine";
const SERVED_WITHOUT_TERMINALS: [&str; 4] = ["plans", "memories", "scratch", "downloads"];
#[cfg(unix)]
const NO_PROJECT: &str = "no-project";
/// What a node that died before it stopped left in its record.
#[cfg(unix)]
const STALE_RECORD: &str = r#"{"pid":1}"#;

#[test]
fn a_live_policy_reaches_http_nodes_and_status_without_reconnecting() {
    let rig = Rig::start();
    let state = private_dir();
    let root = tree(state.path());
    let storage = state_dir(&state);
    let store = LinkStore::open(storage.persistent_path()).unwrap();
    pair_hub(&store, &rig.invite(), Some(HUB_LABEL), true).unwrap();
    let id = store.identity().public().node_id().to_string();
    let projects = projects_of(&storage);
    let inside = projects.add(&root.join(PROJECT_DIRECTORY)).unwrap();
    let outside = projects.add(&state.path().join(ELSEWHERE)).unwrap();
    let process = LinkedProcess::headless(
        store,
        parts(&storage, &root, LinkService::ALL.into(), false),
    )
    .unwrap();
    rig.until_online(&id, true);
    let mut stream = StatusStream::open(&rig);
    let before = stream.presence(&rig, NODES_EVENT, &id);
    let instance = before[INSTANCES_FIELD][0][INSTANCE_FIELD].as_str().unwrap();
    let path = format!("{NODES_PREFIX}{id}{PROJECTS_PATH}?instance={instance}");
    let listed = || {
        let response = rig.send(Method::GET, &path, None);
        assert_eq!(response.status, StatusCode::OK, "{}", response.body);
        serde_json::from_str::<Value>(&response.body).unwrap()
    };
    assert_eq!(listed()[0][ID_FIELD], json!(inside.id));
    assert_eq!(listed().as_array().unwrap().len(), 1);

    let policy = NodePolicy {
        roots: Arc::new(Roots::new(&[state.path().join(ELSEWHERE)]).unwrap()),
        allow_new_sessions: false,
        max_permission_mode: PermissionMode::Ask,
        services: [LinkService::Workbench].into(),
    };
    process.update_policy(policy, true).unwrap();
    let revision = process.policy().snapshot().revision.0;
    let told = stream.until(&rig, |event, view| {
        event == NODE_EVENT
            && view[NODE_FIELD] == id
            && view[INSTANCES_FIELD][0][POLICY_FIELD][REVISION_FIELD] == revision
    });
    assert_eq!(told[INSTANCES_FIELD][0][INSTANCE_FIELD], instance);
    assert_eq!(told[INSTANCES_FIELD][0][POLICY_FIELD][PAUSED_FIELD], true);
    assert_eq!(
        rig.node(&id).unwrap()[INSTANCES_FIELD],
        told[INSTANCES_FIELD]
    );
    assert_eq!(listed()[0][ID_FIELD], json!(outside.id));
    assert_eq!(listed().as_array().unwrap().len(), 1);
    let refused = rig.send(
        Method::POST,
        &path,
        Some(json!({ "path": state.path().join(ELSEWHERE) })),
    );
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    assert_eq!(
        serde_json::from_str::<Value>(&refused.body).unwrap()[KIND_FIELD],
        PAUSED_FIELD
    );
    let mut socket = rig.open_acp_selected(&id, &[(INSTANCE_FIELD, instance)]);
    let initialized = rig.exchange(&mut socket, json!({"jsonrpc": "2.0", "id": 1, "method": INITIALIZE, "params": { "protocolVersion": PROTOCOL_VERSION }}));
    assert!(!initialized[0][RESULT_FIELD].is_null());
    process.disconnect().unwrap();
}

/// Narrows the node's policy the first time a request asks which sessions
/// are open, which a project listing does between its admission and its
/// roots check.
#[derive(Default)]
struct NarrowsMidRequest(Mutex<Option<(LiveNodePolicy, NodePolicy)>>);

impl HostSessions for NarrowsMidRequest {
    fn open_sessions(&self) -> Option<Vec<OpenSession>> {
        if let Some((live, narrowed)) = self.0.lock().unwrap().take() {
            live.update(narrowed, false).unwrap();
        }
        Some(Vec::new())
    }

    fn claim(&self, _: &Path) -> Option<HostClaim> {
        None
    }
}

#[test]
fn a_request_runs_under_the_policy_it_was_admitted_with() {
    let rig = Rig::start();
    let state = private_dir();
    let root = tree(state.path());
    let storage = state_dir(&state);
    let store = LinkStore::open(storage.persistent_path()).unwrap();
    pair_hub(&store, &rig.invite(), Some(HUB_LABEL), true).unwrap();
    let id = store.identity().public().node_id().to_string();
    let host = Arc::new(NarrowsMidRequest::default());
    let projects = Projects::new(
        storage.clone(),
        Backend::git(None),
        Arc::clone(&host) as Arc<dyn HostSessions>,
    );
    let inside = projects.add(&root.join(PROJECT_DIRECTORY)).unwrap();
    let outside = projects.add(&state.path().join(ELSEWHERE)).unwrap();
    let process = LinkedProcess::headless(
        store,
        NodeParts {
            projects,
            ..parts(&storage, &root, LinkService::ALL.into(), false)
        },
    )
    .unwrap();
    rig.until_online(&id, true);
    StatusStream::open(&rig).lists(&rig, &id, &[PROJECTS_EVENT]);
    let path = format!("{NODES_PREFIX}{id}{PROJECTS_PATH}");
    let listed = || {
        let response = rig.send(Method::GET, &path, None);
        assert_eq!(response.status, StatusCode::OK, "{}", response.body);
        serde_json::from_str::<Value>(&response.body).unwrap()
    };
    let admitted = process.policy().snapshot().revision;
    *host.0.lock().unwrap() = Some((
        process.policy(),
        NodePolicy {
            roots: Arc::new(Roots::new(&[state.path().join(ELSEWHERE)]).unwrap()),
            allow_new_sessions: true,
            max_permission_mode: PermissionMode::Auto,
            services: LinkService::ALL.into(),
        },
    ));

    let during = listed();

    assert!(process.policy().snapshot().revision.0 > admitted.0);
    assert_eq!(during.as_array().unwrap().len(), 1);
    assert_eq!(during[0][ID_FIELD], json!(inside.id));
    let after = listed();
    assert_eq!(after.as_array().unwrap().len(), 1);
    assert_eq!(after[0][ID_FIELD], json!(outside.id));
    process.disconnect().unwrap();
}

#[test_case(false; "directory_removed")]
#[test_case(true; "paused")]
fn a_live_terminal_keeps_widened_authority_and_closes_with_a_narrowing_reason(paused: bool) {
    let rig = Rig::start();
    let state = private_dir();
    let root = tree(state.path());
    let storage = state_dir(&state);
    let store = LinkStore::open(storage.persistent_path()).unwrap();
    pair_hub(&store, &rig.invite(), Some(HUB_LABEL), true).unwrap();
    let id = store.identity().public().node_id().to_string();
    let process = LinkedProcess::headless(
        store,
        parts(&storage, &root, LinkService::ALL.into(), false),
    )
    .unwrap();
    rig.until_online(&id, true);
    let at = |path: &str| format!("{NODES_PREFIX}{id}{path}");
    let opened = rig.send(
        Method::POST,
        &at(TERMINALS_PATH),
        Some(json!({ "cwd": root, "command": ECHOES_INPUT })),
    );
    assert_eq!(opened.status, StatusCode::CREATED, "{}", opened.body);
    let terminal: Value = serde_json::from_str(&opened.body).unwrap();
    let of =
        |template: &str| at(&template.replace(ID_PLACEHOLDER, &terminal[ID_FIELD].to_string()));
    let ticket = rig.send(Method::POST, &of(TERMINAL_TICKET_PATH), None);
    assert_eq!(ticket.status, StatusCode::OK, "{}", ticket.body);
    let ticket: Value = serde_json::from_str(&ticket.body).unwrap();
    let mut socket = rig.open_socket(
        &of(TERMINAL_CONNECT_PATH),
        &format!(
            "{TERMINAL_PROTOCOL}, {TICKET_PROTOCOL_PREFIX}{}",
            ticket[TICKET_FIELD].as_str().unwrap()
        ),
    );
    let wider = NodePolicy {
        roots: Arc::new(Roots::new(&[state.path().to_owned()]).unwrap()),
        services: [LinkService::Terminal].into(),
        max_permission_mode: PermissionMode::Ask,
        allow_new_sessions: false,
    };
    process.update_policy(wider.clone(), false).unwrap();
    rig.hub.block_on(async {
        socket
            .send(Message::binary(terminal_hello(
                PAGE_ID,
                FIRST_INPUT,
                0,
                RAW_MODE,
            )))
            .await
            .unwrap();
        socket
            .send(Message::binary(
                [&[OUTPUT_TAG], format!("{TYPED}{ENTER}").as_bytes()].concat(),
            ))
            .await
            .unwrap();
        time::timeout(WAIT, async {
            let mut output = Vec::new();
            while !String::from_utf8_lossy(&output).contains(TYPED) {
                match socket.next().await {
                    Some(Ok(Message::Binary(frame))) if frame[0] == OUTPUT_TAG => {
                        output.extend_from_slice(&frame[1..])
                    }
                    Some(Ok(Message::Close(_))) | None => panic!("{NEVER_ECHOED}"),
                    Some(Err(error)) => panic!("{error}"),
                    _ => {}
                }
            }
        })
        .await
        .expect(NEVER_ECHOED);
    });
    let narrowed = NodePolicy {
        roots: Arc::new(Roots::new(&[state.path().join(ELSEWHERE)]).unwrap()),
        ..wider
    };
    process.update_policy(narrowed, paused).unwrap();
    let closed = rig.hub.block_on(async {
        time::timeout(WAIT, async {
            loop {
                if let Message::Close(frame) = socket.next().await.unwrap().unwrap() {
                    break frame.unwrap();
                }
            }
        })
        .await
        .unwrap()
    });
    assert_eq!(u16::from(closed.code), POLICY_CLOSE_CODE);
    assert!(
        closed.reason.starts_with(POLICY_CHANGED),
        "{}",
        closed.reason
    );
    process.disconnect().unwrap();
}

/// Stops a node when the test that started it ends, and waits until it let
/// go of its claim, so a node started next on its state directory may take
/// it.
pub(super) struct StopOnDrop(CancellationToken, Option<JoinHandle<()>>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
        if let Some(waiting) = self.1.take() {
            let _ = waiting.join();
        }
    }
}

/// A `caudra node` paired with a hub of its own, waited for on a thread.
struct RunningNode {
    rig: Rig,
    state: TempDir,
    id: String,
    ready: String,
    ended: Receiver<Result<(), NodeError>>,
    stop: StopOnDrop,
}

impl RunningNode {
    fn start(services: BTreeSet<LinkService>) -> Self {
        Self::start_as(services, None)
    }

    /// Pairs a node with a fresh hub as `caudra link` does, then starts it
    /// as `caudra node --name label` does, serving `services` under its
    /// root.
    fn start_as(services: BTreeSet<LinkService>, label: Option<NodeLabel>) -> Self {
        let rig = Rig::start();
        let state = private_dir();
        let store = LinkStore::open(state.path()).unwrap();
        pair_hub(&store, &rig.invite(), Some(HUB_LABEL), true).unwrap();
        let id = store.identity().public().node_id().to_string();
        let root = tree(state.path());
        let (stop, ready, ended) = run(
            store,
            NodeParts {
                label,
                ..parts(&state_dir(&state), &root, services, false)
            },
        );
        rig.until_online(&id, true);
        Self {
            rig,
            state,
            id,
            ready,
            ended,
            stop,
        }
    }

    /// Stops the node, then starts it again as `caudra node --name label`
    /// does, once its hub lists it as unlinked, and waits until it lists it
    /// as linked.
    fn restart_as(&mut self, label: Option<NodeLabel>) {
        self.stop.0.cancel();
        assert!(self.ended().is_ok(), "{NEVER_STOPPED}");
        self.rig.until_online(&self.id, false);
        let unnamed = parts(
            &state_dir(&self.state),
            &self.at(ROOT_DIRECTORY),
            LinkService::ALL.into(),
            false,
        );
        (self.stop, self.ready, self.ended) = run(self.store(), NodeParts { label, ..unnamed });
        self.rig.until_online(&self.id, true);
    }

    fn at(&self, relative: &str) -> PathBuf {
        self.state.path().join(relative)
    }

    fn store(&self) -> LinkStore {
        LinkStore::open(self.state.path()).unwrap()
    }

    fn send(&self, method: Method, path: &str, body: Value) -> (StatusCode, Value) {
        let reply = self.rig.send(
            method,
            &format!("{NODES_PREFIX}{}{path}", self.id),
            Some(body),
        );
        let body = serde_json::from_str(&reply.body).unwrap_or(Value::String(reply.body));
        (reply.status, body)
    }

    /// What the node's own stop came to, once it stopped by itself.
    fn ended(&self) -> Result<(), NodeError> {
        self.ended.recv_timeout(WAIT).expect(NEVER_STOPPED)
    }
}

pub(super) fn state_dir(state: &TempDir) -> StateDir {
    StateDir::from_path(state.path().canonicalize().unwrap())
}

/// A root holding a git project with [`FILE`] in it, a project beside the
/// root, and a symlink from the root to that one. Answers the root.
fn tree(state: &Path) -> PathBuf {
    let root = state.join(ROOT_DIRECTORY);
    for project in [root.join(PROJECT_DIRECTORY), state.join(ELSEWHERE)] {
        fs::create_dir_all(&project).unwrap();
        git(&project, &["init", "-b", "main"]);
        fs::write(project.join(FILE), ORIGINAL).unwrap();
    }
    #[cfg(unix)]
    symlink(state.join(ELSEWHERE), state.join(ESCAPE)).unwrap();
    root
}

pub(super) fn parts(
    state_dir: &StateDir,
    root: &Path,
    services: BTreeSet<LinkService>,
    auto_local: bool,
) -> NodeParts {
    NodeParts {
        state_dir: state_dir.clone(),
        acp: Arc::new(Agent::default()),
        projects: projects_of(state_dir),
        status: no_status(),
        policy: NodePolicy {
            roots: Arc::new(Roots::new(&[root.to_path_buf()]).unwrap()),
            allow_new_sessions: true,
            max_permission_mode: PermissionMode::Auto,
            services,
        }
        .into(),
        hubs: Vec::new(),
        auto_local,
        label: None,
        peer_host: None,
        mail_hub: None,
        limits: None,
        computers: ComputersConfig::default(),
    }
}

/// Starts a node from `parts` as `caudra node` does, and answers what stops
/// it, what it printed, and what its stop came to.
pub(super) fn run(
    store: LinkStore,
    parts: NodeParts,
) -> (StopOnDrop, String, Receiver<Result<(), NodeError>>) {
    let claim = NodeClaim::take(&parts.state_dir).unwrap();
    run_claimed(store, parts, claim)
}

/// [`run`] with `claim`, which may be on another state directory than the
/// node's.
pub(super) fn run_claimed(
    store: LinkStore,
    parts: NodeParts,
    claim: NodeClaim,
) -> (StopOnDrop, String, Receiver<Result<(), NodeError>>) {
    let node = HeadlessNode::start(store, parts, claim, None).unwrap();
    let ready = node.ready_lines();
    let (stop, ended) = waited(node);
    (stop, ready, ended)
}

/// Waits for `node` on a thread, and answers what stops it and what its
/// stop came to.
pub(super) fn waited(node: HeadlessNode) -> (StopOnDrop, Receiver<Result<(), NodeError>>) {
    let stopper = node.stopper();
    let (ended, heard) = mpsc::channel();
    let waiting = thread::spawn(move || {
        let _ = ended.send(node.wait());
    });
    (StopOnDrop(stopper, Some(waiting)), heard)
}

/// Whether a terminal node `id` opened in `cwd` echoed what was typed.
fn echoes(rig: &Rig, id: &str, cwd: &Path) -> bool {
    let at = |path: &str| format!("{NODES_PREFIX}{id}{path}");
    let opened = rig.send(
        Method::POST,
        &at(TERMINALS_PATH),
        Some(json!({ "cwd": cwd, "command": ECHOES_INPUT })),
    );
    assert_eq!(opened.status, StatusCode::CREATED, "{}", opened.body);
    let terminal: Value = serde_json::from_str(&opened.body).unwrap();
    let of =
        |template: &str| at(&template.replace(ID_PLACEHOLDER, &terminal[ID_FIELD].to_string()));
    let ticket = rig.send(Method::POST, &of(TERMINAL_TICKET_PATH), None);
    assert_eq!(ticket.status, StatusCode::OK, "{}", ticket.body);
    let ticket: Value = serde_json::from_str(&ticket.body).unwrap();
    let mut socket = rig.open_socket(
        &of(TERMINAL_CONNECT_PATH),
        &format!(
            "{TERMINAL_PROTOCOL}, {TICKET_PROTOCOL_PREFIX}{}",
            ticket[TICKET_FIELD].as_str().unwrap()
        ),
    );
    rig.hub.block_on(async {
        socket
            .send(Message::binary(terminal_hello(
                PAGE_ID,
                FIRST_INPUT,
                0,
                RAW_MODE,
            )))
            .await
            .unwrap();
        socket
            .send(Message::binary(
                [&[OUTPUT_TAG], format!("{TYPED}{ENTER}").as_bytes()].concat(),
            ))
            .await
            .unwrap();
        let mut output = Vec::new();
        time::timeout(WAIT, async {
            while !String::from_utf8_lossy(&output).contains(TYPED) {
                match socket.next().await {
                    Some(Ok(Message::Binary(frame))) if frame[0] == OUTPUT_TAG => {
                        output.extend_from_slice(&frame[1..]);
                    }
                    Some(Ok(_)) => {}
                    None | Some(Err(_)) => return false,
                }
            }
            true
        })
        .await
        .unwrap_or(false)
    })
}

/// What node `id`'s agent answered a prompt in a session it started in `cwd`.
fn answer(rig: &Rig, id: &str, cwd: &Path) -> Value {
    let mut socket = rig.open_acp(id);
    let request = |id: u64, method: &str, params: Value| json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
    rig.exchange(
        &mut socket,
        request(
            1,
            INITIALIZE,
            json!({ "protocolVersion": PROTOCOL_VERSION }),
        ),
    );
    let created = rig.exchange(
        &mut socket,
        request(2, NEW_SESSION, json!({ "cwd": cwd, "mcpServers": [] })),
    );
    let session = created[0]["result"]["sessionId"].clone();
    let prompted = rig.exchange(
        &mut socket,
        request(
            3,
            PROMPT,
            json!({ "sessionId": session, "prompt": [{ "type": "text", "text": TYPED }] }),
        ),
    );
    prompted[0]["params"]["update"]["content"]["text"].clone()
}

#[test]
fn a_node_serves_its_hub_projects_files_terminals_and_sessions() {
    let node = RunningNode::start(LinkService::ALL.into());
    let project = node.at(ROOT_DIRECTORY).join(PROJECT_DIRECTORY);

    let (added, body) = node.send(Method::POST, PROJECTS_PATH, json!({ "path": project }));
    let worktree = body[WORKTREES_FIELD][0][ID_FIELD].as_str().unwrap();
    let read = node.rig.send(
        Method::GET,
        &format!(
            "{NODES_PREFIX}{}/worktrees/{worktree}/read?path={FILE}",
            node.id
        ),
        None,
    );

    assert!(node.ready.starts_with(NODE_READY_LINE), "{}", node.ready);
    assert!(node.ready.contains(HUB_LABEL), "{}", node.ready);
    assert_eq!(added, StatusCode::CREATED, "{body}");
    assert_eq!(
        (read.status, read.body.as_str()),
        (StatusCode::OK, ORIGINAL)
    );
    assert!(echoes(&node.rig, &node.id, &project), "{NEVER_ECHOED}");
    assert_eq!(answer(&node.rig, &node.id, &project), json!(REPLY));
}

#[test_case(ELSEWHERE ; "outside")]
#[test_case(TRAVERSAL ; "traversal")]
#[cfg_attr(unix, test_case(ESCAPE ; "symlink_out"))]
fn a_node_keeps_its_hub_inside_its_roots(path: &str) {
    let node = RunningNode::start(LinkService::ALL.into());
    let outside = node.at(path);
    projects_of(&state_dir(&node.state))
        .add(&node.at(ELSEWHERE))
        .unwrap();

    let (added, _) = node.send(Method::POST, PROJECTS_PATH, json!({ "path": outside }));
    let (opened, _) = node.send(
        Method::POST,
        TERMINALS_PATH,
        json!({ "cwd": outside, "command": ECHOES_INPUT }),
    );
    let listed = node.rig.send(
        Method::GET,
        &format!("{NODES_PREFIX}{}{PROJECTS_PATH}", node.id),
        None,
    );

    assert_eq!(added, StatusCode::FORBIDDEN);
    assert_eq!(opened, StatusCode::FORBIDDEN);
    assert_eq!(
        serde_json::from_str::<Vec<Value>>(&listed.body).unwrap(),
        Vec::<Value>::new()
    );
}

#[test_case(ROOT_DIRECTORY, true ; "private")]
#[test_case(ELSEWHERE, false ; "outside")]
#[cfg_attr(unix, test_case(ESCAPE, false ; "symlink_out"))]
fn a_saved_session_out_of_reach_refuses_a_scoped_socket(path: &str, private: bool) {
    let node = RunningNode::start(LinkService::ALL.into());
    let storage = state_dir(&node.state);
    let saved = Session::<StoredMessage, Value, Value>::new(MODEL, node.at(path).to_str().unwrap());
    let mut db = SessionDatabase::open_state(&storage).unwrap();
    db.save(&saved, None).unwrap();
    let _lease = private.then(|| SessionLease::acquire_private(&storage, saved.id, true).unwrap());
    let mut socket = node
        .rig
        .open_acp_selected(&node.id, &[(SESSION_FIELD, &saved.id.to_string())]);
    assert_eq!(
        node.rig.close_code(&mut socket),
        Some(CloseCode::PolicyDenied.websocket_code())
    );
}

#[test]
fn a_fresh_worktree_outside_a_nodes_roots_serves_its_hub() {
    let mut node = RunningNode::start(LinkService::ALL.into());
    let project = node.at(ROOT_DIRECTORY).join(PROJECT_DIRECTORY);
    git(
        &project,
        &[
            "-c",
            "user.name=Caudra",
            "-c",
            "user.email=caudra@example.com",
            "commit",
            "--quiet",
            "--allow-empty",
            "--message",
            TYPED,
        ],
    );
    let (_, added) = node.send(Method::POST, PROJECTS_PATH, json!({ "path": project }));

    let (created, worktree) = node.send(
        Method::POST,
        &format!(
            "{PROJECTS_PATH}/{}/worktrees/fresh",
            added[ID_FIELD].as_str().unwrap()
        ),
        json!({
            "source": added[WORKTREES_FIELD][0][ID_FIELD],
            "expected_branch": MAIN_BRANCH,
            "branch": FRESH_BRANCH,
        }),
    );
    let root = PathBuf::from(worktree[ROOT_FIELD].as_str().unwrap());
    let listed = node.rig.send(
        Method::GET,
        &format!("{NODES_PREFIX}{}{PROJECTS_PATH}", node.id),
        None,
    );

    assert_eq!(created, StatusCode::CREATED, "{worktree}");
    assert!(!root.starts_with(node.at(ROOT_DIRECTORY)), "{root:?}");
    assert!(echoes(&node.rig, &node.id, &root), "{NEVER_ECHOED}");
    assert_eq!(answer(&node.rig, &node.id, &root), json!(REPLY));
    let saved = Session::<StoredMessage, Value, Value>::new(MODEL, root.to_str().unwrap());
    let mut db = SessionDatabase::open_state(&state_dir(&node.state)).unwrap();
    db.save(&saved, None).unwrap();
    node.restart_as(None);
    let mut socket = node
        .rig
        .open_acp_selected(&node.id, &[(SESSION_FIELD, &saved.id.to_string())]);
    let initialized = node.rig.exchange(&mut socket, json!({"jsonrpc": "2.0", "id": 1, "method": INITIALIZE, "params": { "protocolVersion": PROTOCOL_VERSION }}));
    assert!(
        initialized
            .iter()
            .any(|frame| frame.get(RESULT_FIELD).is_some()),
        "{initialized:?}"
    );
    assert!(
        serde_json::from_str::<Vec<Value>>(&listed.body).unwrap()[0][WORKTREES_FIELD]
            .as_array()
            .unwrap()
            .iter()
            .any(|listed| listed[ROOT_FIELD] == worktree[ROOT_FIELD]),
        "{}",
        listed.body
    );
}

#[test_case(false; "implicit_instance")]
#[test_case(true; "explicit_instance")]
fn a_single_instance_keeps_the_nodes_directory_refusal(explicit: bool) {
    let node = RunningNode::start(LinkService::ALL.into());
    let outside = node.at(ELSEWHERE);
    let instance = node.rig.node(&node.id).unwrap()[INSTANCES_FIELD][0][INSTANCE_FIELD]
        .as_str()
        .unwrap()
        .to_owned();
    let path = if explicit {
        format!("{PROJECTS_PATH}?instance={instance}")
    } else {
        PROJECTS_PATH.to_owned()
    };
    let (status, body) = node.send(Method::POST, &path, json!({ "path": outside }));
    assert_eq!(status, StatusCode::FORBIDDEN);
    let reason = ProjectError::OutsideRoots(outside).to_string();
    if explicit {
        assert_eq!(body.as_str().unwrap().trim(), reason);
    } else {
        assert_eq!(body[ERROR_FIELD], reason);
        assert_eq!(
            body[KIND_FIELD],
            serde_json::to_value(RoutingRefusal::PolicyDenied {
                candidates: Vec::new()
            })
            .unwrap()[KIND_FIELD]
        );
        assert_eq!(body[CANDIDATES_FIELD][0][REASON_FIELD], reason);
        assert_eq!(body[CANDIDATES_FIELD][0][INSTANCE_FIELD], instance);
    }
}

#[test]
fn a_service_the_node_leaves_out_answers_its_hub_403_naming_it() {
    let node = RunningNode::start([LinkService::Workbench].into());

    let (status, body) = node.send(
        Method::POST,
        TERMINALS_PATH,
        json!({ "cwd": node.at(ROOT_DIRECTORY), "command": ECHOES_INPUT }),
    );

    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        body[ERROR_FIELD],
        json!(format!("{NOT_SERVED} {}", LinkService::Terminal.name()))
    );
}

#[test]
fn a_node_without_terminals_keeps_caudras_config_directory_from_its_hub() {
    let node = RunningNode::start([LinkService::Workbench].into());
    fs::create_dir(node.at(TEST_CONFIG_DIRECTORY)).unwrap();
    let project = node.at(ROOT_DIRECTORY).join(PROJECT_DIRECTORY);
    let (_, body) = node.send(Method::POST, PROJECTS_PATH, json!({ "path": project }));
    let worktree = body[WORKTREES_FIELD][0][ID_FIELD].as_str().unwrap();
    let worktrees = format!("{NODES_PREFIX}{}/worktrees", node.id);

    let config = node.rig.send(
        Method::GET,
        &format!("{worktrees}/{CAUDRA_CONFIG}/tree"),
        None,
    );
    let listed = node
        .rig
        .send(Method::GET, &format!("{worktrees}/{worktree}/caudra"), None);

    assert_eq!(config.status, StatusCode::FORBIDDEN, "{}", config.body);
    assert!(
        config.body.contains(CONFIG_NEEDS_TERMINAL),
        "{}",
        config.body
    );
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    let mounts: Value = serde_json::from_str(&listed.body).unwrap();
    let kinds: Vec<_> = mounts[MOUNTS_FIELD]
        .as_array()
        .unwrap()
        .iter()
        .map(|mount| mount[KIND_FIELD].as_str().unwrap())
        .collect();
    assert_eq!(kinds, SERVED_WITHOUT_TERMINALS);
}

#[test]
fn a_node_dials_its_hub_again_once_the_hub_restarts() {
    let mut node = RunningNode::start(LinkService::ALL.into());
    let token = node.rig.token;

    node.rig = Rig {
        hub: node.rig.hub.restart(),
        token,
    };
    let trust = HubTrust::open(&node.state.path().canonicalize().unwrap()).unwrap();
    let mut pin = trust.list().unwrap().pop().unwrap();
    pin.url = format!(
        "{WEBSOCKET_SCHEME}{}{LINK_PATH}",
        node.rig.hub.server.url().addr()
    );
    pin.addresses = vec![HubAddress {
        url: pin.url.clone(),
        kind: AddressKind::Direct,
    }];
    pin.url_kind = AddressKind::Direct;
    trust.save(&pin).unwrap();

    node.rig.until_online(&node.id, true);
    let project = node.at(ROOT_DIRECTORY).join(PROJECT_DIRECTORY);
    assert_eq!(answer(&node.rig, &node.id, &project), json!(REPLY));
}

#[test]
fn a_node_its_hub_revoked_stops_and_says_so() {
    let node = RunningNode::start(LinkService::ALL.into());

    assert_eq!(node.rig.revoke(&node.id), StatusCode::NO_CONTENT);

    assert!(node.ended().is_ok());
    let status = hub_status(&node.store(), Some(HUB_LABEL)).unwrap();
    assert!(
        status.starts_with(&format!("{HUB_LABEL}  {REVOKED_STATUS} ")),
        "{status}"
    );
}

#[test]
fn a_node_its_hub_removed_stops_and_a_new_invitation_links_it_again() {
    let mut node = RunningNode::start(LinkService::ALL.into());

    assert_eq!(node.rig.remove(&node.id), StatusCode::NO_CONTENT);

    assert!(node.ended().is_ok());
    let status = hub_status(&node.store(), Some(HUB_LABEL)).unwrap();
    assert!(
        status.starts_with(&format!("{HUB_LABEL}  {REMOVED_STATUS} ")),
        "{status}"
    );
    pair_hub(&node.store(), &node.rig.invite(), Some(HUB_LABEL), true).unwrap();
    let again = parts(
        &state_dir(&node.state),
        &node.at(ROOT_DIRECTORY),
        LinkService::ALL.into(),
        false,
    );
    (node.stop, node.ready, node.ended) = run(node.store(), again);
    node.rig.until_online(&node.id, true);
}

#[test]
fn a_new_key_waits_for_the_node_to_stop_then_forgets_every_hub() {
    let node = RunningNode::start(LinkService::ALL.into());
    let storage = state_dir(&node.state);

    let busy = reset_key_preview(&storage);
    node.stop.0.cancel();
    assert!(node.ended().is_ok(), "{NEVER_STOPPED}");
    let preview = reset_key_preview(&storage).unwrap();
    let printed = reset_key(&storage).unwrap();

    assert!(matches!(busy, Err(NodeError::KeyInUse)), "{busy:?}");
    assert!(preview.contains(HUB_LABEL), "{preview}");
    assert!(printed.contains(HUB_LABEL), "{printed}");
    let store = node.store();
    assert_ne!(store.identity().public().node_id().to_string(), node.id);
    assert_eq!(hub_lines(&store).unwrap(), NO_PAIRED_HUB_LINE);
    let backups: Vec<_> = fs::read_dir(node.at(LINK_BACKUPS)).unwrap().collect();
    assert_eq!(backups.len(), 1);
    pair_hub(&store, &node.rig.invite(), Some(HUB_LABEL), true).unwrap();
    assert!(hub_lines(&store).unwrap().contains(HUB_LABEL));
}

/// `caudra node --invitation-file` pairs once: started again with the spent
/// invitation, it links with the pin it has. After a key reset, a new
/// invitation pairs it as a new node.
#[test]
fn an_invitation_pairs_a_node_once_and_again_only_after_a_key_reset() {
    let rig = Rig::start();
    let state = private_dir();
    let storage = state_dir(&state);
    let store = LinkStore::open(storage.persistent_path()).unwrap();
    let url = rig.invite();

    let paired = pair_unless_paired(&store, &url).unwrap();
    let restarted = pair_unless_paired(&store, &url).unwrap();
    let first = own_node_id(&storage).unwrap();
    drop(store);
    reset_key(&storage).unwrap();
    let store = LinkStore::open(storage.persistent_path()).unwrap();
    let repaired = pair_unless_paired(&store, &rig.invite()).unwrap();
    let second = own_node_id(&storage).unwrap();

    assert!(paired.is_some());
    assert_eq!(restarted, None);
    assert_eq!(second, store.identity().public().node_id().to_string());
    assert!(repaired.is_some());
    assert_ne!(second, first);
    assert!(rig.node(&first).is_some());
    assert!(rig.node(&second).is_some());
}

#[test]
fn the_label_of_each_paired_machine_is_read_from_the_servers_state() {
    let root = private_dir();
    let state = state_dir(&root);
    assert!(linked_labels(&state).unwrap().is_empty());
    let serve = root.path().canonicalize().unwrap().join(SERVE_DIRECTORY);
    fs::create_dir(&serve).unwrap();
    let registry = NodeRegistry::open(&serve).unwrap();
    let labelled = NodeIdentity::generate().unwrap().public().clone();
    let unnamed = NodeIdentity::generate().unwrap().public().clone();
    let grant = Grant {
        label: Some(RENAMED.to_owned()),
        ..Grant::default()
    };
    let id = registry.trust(&labelled, now_ms(), &grant).unwrap().id;
    registry
        .trust(&unnamed, now_ms(), &Grant::default())
        .unwrap();

    let labels = linked_labels(&state).unwrap();

    assert_eq!(labels, [(id, RENAMED.to_owned())].into());
}

#[test]
fn a_machine_counts_as_linked_without_a_name_until_it_is_revoked() {
    let root = private_dir();
    let state = state_dir(&root);
    let serve = root.path().canonicalize().unwrap().join(SERVE_DIRECTORY);
    fs::create_dir(&serve).unwrap();
    let registry = NodeRegistry::open(&serve).unwrap();
    let linked = || has_linked_machine(&state).unwrap();
    assert!(!linked());

    let unnamed = NodeIdentity::generate().unwrap().public().clone();
    let node = registry.trust(&unnamed, now_ms(), &Grant::default());
    assert!(linked());

    assert!(registry.revoke(&node.unwrap().id, now_ms()).unwrap());
    assert!(!linked());
}

/// With `umask 002`, `~/.local` is a folder its group can change. A server
/// below it runs, but links no machine.
#[cfg(unix)]
#[test]
fn a_server_below_a_group_writable_folder_has_no_linked_machine() {
    let server = TestServer::start_claimed_in_group_writable();

    assert!(!has_linked_machine(&server.state_dir).unwrap());
}

/// A pin under the invitation's hub id, of a key other than the one the
/// invitation pins, is no pairing with that hub.
#[test]
fn a_pin_of_another_key_under_the_hub_id_is_not_already_paired() {
    let rig = Rig::start();
    let state = private_dir();
    let store = LinkStore::open(state.path()).unwrap();
    let url = rig.invite();
    let hub_id = Invitation::parse(&url).unwrap().hub_id().to_string();
    let impostor = HubPin {
        id: hub_id.clone(),
        url: url.clone(),
        url_kind: AddressKind::Direct,
        addresses: Vec::new(),
        label: HUB_LABEL.to_owned(),
        identity: NodeIdentity::generate().unwrap().public().clone(),
        state: TrustState::Active,
        created_at: 0,
        expires_at: None,
        revoked_at: None,
        removed_at: None,
        management: Management::Operational,
    };
    HubTrust::open(&state.path().canonicalize().unwrap())
        .unwrap()
        .pair(&impostor)
        .unwrap();

    let paired = pair_unless_paired(&store, &url);

    assert!(!matches!(paired, Ok(None)), "{paired:?}");
}

#[test]
fn a_spent_invitation_fails_a_machine_not_paired() {
    let rig = Rig::start();
    let url = rig.invite();
    let first = private_dir();
    let second = private_dir();
    let paired = LinkStore::open(first.path()).unwrap();
    let unpaired = LinkStore::open(second.path()).unwrap();
    pair_unless_paired(&paired, &url).unwrap();

    let refused = pair_unless_paired(&unpaired, &url);

    assert!(
        matches!(refused, Err(NodeError::InvitationRefused(..))),
        "{refused:?}"
    );
    assert_eq!(hub_lines(&unpaired).unwrap(), NO_PAIRED_HUB_LINE);
}

#[test]
fn a_spent_invitation_leaves_a_paired_machine_paired() {
    let rig = Rig::start();
    let url = rig.invite();
    let state = private_dir();
    let store = LinkStore::open(state.path()).unwrap();
    pair_hub(&store, &url, None, true).unwrap();

    let again = pair_hub(&store, &url, None, true).unwrap();

    assert!(again.starts_with(ALREADY_PAIRED_LINE), "{again}");
    assert_eq!(store.pins().unwrap().len(), 1);
}

/// Writes one skill into the hub-managed library of `state` as hub `hub`
/// would, and answers where it lands.
fn seed_hub_copy(state: &Path, hub: &str) -> PathBuf {
    let root = hub_managed_dir(&state.canonicalize().unwrap());
    let files = [EntryFile {
        path: SKILL_FILE.to_owned(),
        executable: false,
        bytes: HUB_SKILL_TEXT.as_bytes().to_vec(),
    }];
    let entry = ManifestEntry {
        id: LibraryEntryId::generate().to_string(),
        kind: Kind::Skill,
        name: HUB_SKILL_NAME.to_owned(),
        revision: revision_of(Kind::Skill, HUB_SKILL_NAME, &files),
        files: files.iter().map(ManifestFile::of).collect(),
    };
    let lock = MirrorLock::take(&root).unwrap();
    apply(
        &lock,
        &root,
        &Manifest::new(hub.to_owned(), vec![entry]),
        |_, _| Ok(HUB_SKILL_TEXT.as_bytes().to_vec()),
        || Ok(()),
    )
    .unwrap();
    root.join(SKILLS_DIR).join(HUB_SKILL_NAME).join(SKILL_FILE)
}

/// `caudra link manage --none` with no node running leaves no hub's copies:
/// the managing hub's go with the hand-off, and any other hub's go as the
/// command opens the link state.
#[test_case(true ; "managed")]
#[test_case(false ; "unmanaged")]
fn managing_by_no_hub_without_a_node_empties_the_hub_library(managed: bool) {
    let rig = managed.then(Rig::start);
    let state = private_dir();
    let hub = match &rig {
        Some(rig) => {
            let store = LinkStore::open(state.path()).unwrap();
            pair_hub(&store, &rig.invite(), Some(HUB_LABEL), true).unwrap();
            manage_hub(&store, Some(HUB_LABEL)).unwrap();
            store.pins().unwrap()[0].identity.node_id().to_string()
        }
        None => UNMANAGED_HUB.to_owned(),
    };
    let copy = seed_hub_copy(state.path(), &hub);

    let store = LinkStore::open(state.path()).unwrap();
    assert_eq!(copy.exists(), managed, "{KEPT_COPY}");
    manage_hub(&store, None).unwrap();

    assert!(!copy.exists(), "{LEFT_COPY}");
}

#[test]
fn a_machine_without_a_link_key_has_no_node_id() {
    let state = private_dir();

    let id = own_node_id(&state_dir(&state));

    assert!(matches!(id, Err(NodeError::NoKey)), "{id:?}");
    assert!(
        NodeIdentity::existing(&state.path().canonicalize().unwrap())
            .unwrap()
            .is_none()
    );
}

/// A reset that cannot keep a copy of the hubs fails before it writes the
/// new key, so the old key and its hubs stay. No process opens the key, nor
/// resets it, while a reset holds it.
#[test]
fn a_key_reset_that_cannot_back_up_the_hubs_changes_nothing() {
    let node = RunningNode::start(LinkService::ALL.into());
    let storage = state_dir(&node.state);
    node.stop.0.cancel();
    assert!(node.ended().is_ok(), "{NEVER_STOPPED}");
    fs::create_dir_all(node.at(LINK_BACKUPS).parent().unwrap()).unwrap();
    fs::write(node.at(LINK_BACKUPS), []).unwrap();

    let failed = reset_key(&storage);
    let held =
        NodeIdentity::hold_for_replacement(&node.state.path().canonicalize().unwrap()).unwrap();
    let opened = LinkStore::open(node.state.path()).err();
    let reset = reset_key(&storage);
    drop(held);

    assert!(failed.is_err(), "{failed:?}");
    assert!(opened.is_some());
    assert!(matches!(reset, Err(NodeError::KeyInUse)), "{reset:?}");
    let store = node.store();
    assert_eq!(store.identity().public().node_id().to_string(), node.id);
    assert!(hub_lines(&store).unwrap().contains(HUB_LABEL));
}

#[test]
fn a_node_without_a_name_goes_by_its_host_name() {
    let host = host_label().expect(NO_HOST_NAME);
    let node = RunningNode::start(LinkService::ALL.into());

    let named = node.rig.node(&node.id).unwrap()[LABEL_FIELD].clone();

    assert_eq!(named, host.as_str());
}

#[test]
fn a_node_names_itself_on_its_first_link_and_a_rename_on_the_hub_wins() {
    let name = |label: &str| label.parse::<NodeLabel>().ok();
    let mut node = RunningNode::start_as(LinkService::ALL.into(), name(SELF_NAMED));
    let named = node.rig.node(&node.id).unwrap()[LABEL_FIELD].clone();

    let renamed = node.rig.send(
        Method::PATCH,
        &format!("{NODES_PATH}/{}", node.id),
        Some(json!({ LABEL_FIELD: RENAMED })),
    );
    node.restart_as(name(OTHER_NAME));

    assert_eq!(named, SELF_NAMED);
    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.body);
    assert_eq!(node.rig.node(&node.id).unwrap()[LABEL_FIELD], RENAMED);
}

#[test]
fn a_hub_lists_the_roots_its_node_serves_under() {
    let node = RunningNode::start(LinkService::ALL.into());
    let root = node.at(ROOT_DIRECTORY).canonicalize().unwrap();
    let mut policy = Value::Null;

    eventually(NO_POLICY, || {
        policy = node.rig.node(&node.id).unwrap()[INSTANCES_FIELD][0][POLICY_FIELD].clone();
        !policy.is_null()
    });

    assert_eq!(policy[ROOTS_FIELD], json!([root]));
}

#[test]
fn a_hub_removed_with_link_remove_goes_offline_and_is_never_dialed_again() {
    let node = RunningNode::start(LinkService::ALL.into());
    let listed = hub_lines(&node.store()).unwrap();

    let removed = remove_hub(&node.store(), HUB_LABEL).unwrap();

    assert!(node.ended().is_ok());
    node.rig.until_online(&node.id, false);
    assert!(listed.contains(HUB_LABEL), "{listed}");
    assert!(removed.contains(HUB_LABEL), "{removed}");
    assert_eq!(hub_lines(&node.store()).unwrap(), NO_PAIRED_HUB_LINE);
    let state_dir = state_dir(&node.state);
    let again = HeadlessNode::start(
        node.store(),
        parts(
            &state_dir,
            &node.at(ROOT_DIRECTORY),
            LinkService::ALL.into(),
            false,
        ),
        NodeClaim::take(&state_dir).unwrap(),
        None,
    );
    assert!(matches!(again, Err(NodeError::NoHubs)), "{STILL_LINKS}");
}

#[cfg(unix)]
#[test]
fn a_node_of_the_servers_state_links_to_it_over_its_socket() {
    let rig = Rig::around(TestServer::start_claimed());
    let root = private_dir();
    let store = LinkStore::open(rig.hub.state_dir.persistent_path()).unwrap();
    let id = store.identity().public().node_id().to_string();
    let (_stop, _, _ended) = run(
        store,
        parts(
            &rig.hub.state_dir,
            root.path(),
            LinkService::ALL.into(),
            true,
        ),
    );

    rig.until_online(&id, true);
    assert_eq!(answer(&rig, &id, root.path()), json!(REPLY));
    let published = (
        read_record(&record_path(&rig.hub.state_dir))
            .unwrap()
            .map(|record| record.pid),
        read_node_record(&rig.hub.state_dir)
            .unwrap()
            .map(|record| record.pid),
    );
    assert_eq!(published, (Some(process::id()), Some(process::id())));
}

#[test]
fn a_second_node_on_a_state_directory_is_refused_naming_the_first() {
    let node = RunningNode::start(LinkService::ALL.into());

    let refused = NodeClaim::take(&state_dir(&node.state)).unwrap_err();

    assert_eq!(
        refused.to_string(),
        format!("{NODE_RUNNING} (PID {})", process::id())
    );
}

/// A node replaces the record a node that died left, answers an agent
/// browser call sent as one to `caudra serve` over the socket it names, and
/// withdraws both once it stops.
#[cfg(unix)]
#[test]
fn a_node_answers_agent_browser_calls_on_the_socket_its_record_names() {
    let rig = Rig::start();
    let state = private_dir();
    let storage = state_dir(&state);
    let store = LinkStore::open(state.path()).unwrap();
    pair_hub(&store, &rig.invite(), Some(HUB_LABEL), true).unwrap();
    fs::write(
        storage.persistent_path().join(NODE_RECORD_FILE),
        STALE_RECORD,
    )
    .unwrap();
    let (stop, _, ended) = run(
        store,
        parts(&storage, state.path(), LinkService::ALL.into(), false),
    );
    let call = AgentCall {
        version: AGENT_PROTOCOL_VERSION,
        directory: state.path().join(NO_PROJECT),
        session: None,
        space: CallerSpace::default(),
        request: AgentRequest::Status,
    };

    let record = read_node_record(&storage).unwrap().unwrap();
    let reply = Client::new()
        .unwrap()
        .agent_call::<AgentReply>(
            &record,
            SELF_NODE,
            AGENT_PATH,
            &call,
            None,
            WAIT,
            future::pending(),
        )
        .unwrap();
    stop.0.cancel();
    ended.recv_timeout(WAIT).expect(NEVER_STOPPED).unwrap();

    assert_eq!(record.pid, process::id());
    assert_eq!(reply, AgentReply::Error(NOT_A_PROJECT.to_owned()));
    assert!(read_node_record(&storage).unwrap().is_none());
    assert!(!record.socket.exists());
}

/// A TUI's sessions reach the browsers of the node of their state directory
/// while it holds its claim, and the TUI's own once it stops.
#[cfg(unix)]
#[test]
fn a_tui_reaches_the_browsers_of_the_node_beside_it_until_the_node_stops() {
    let rig = Rig::start();
    let state = private_dir();
    let storage = state_dir(&state);
    let store = LinkStore::open(state.path()).unwrap();
    pair_hub(&store, &rig.invite(), Some(HUB_LABEL), true).unwrap();
    let node_parts = || parts(&storage, state.path(), LinkService::ALL.into(), false);
    let tui = LinkedProcess::tui(LinkStore::open(state.path()).unwrap(), node_parts()).unwrap();
    let reach = tui.tui_browser_reach();
    let ask = || {
        futures_lite::future::block_on(reach.call(AgentCall {
            version: AGENT_PROTOCOL_VERSION,
            directory: state.path().join(NO_PROJECT),
            session: None,
            space: CallerSpace::default(),
            request: AgentRequest::Status,
        }))
    };

    let claim = NodeClaim::take(&storage).unwrap();
    let unpublished = ask();
    let (stop, _, ended) = run_claimed(store, node_parts(), claim);
    let by_node = ask();
    stop.0.cancel();
    ended.recv_timeout(WAIT).expect(NEVER_STOPPED).unwrap();
    let here = ask();
    tui.disconnect().unwrap();

    assert_eq!(unpublished, AgentReply::Error(NODE_UNREACHABLE.to_owned()));
    assert_eq!(by_node, AgentReply::Error(NOT_A_PROJECT.to_owned()));
    assert_eq!(here, AgentReply::Error(NOT_A_PROJECT.to_owned()));
}

/// The instance of node `id` its hub lists as a TUI, or as anything else.
#[cfg(unix)]
fn listed_instance(rig: &Rig, id: &str, tui: bool) -> Option<Value> {
    rig.node(id)?[INSTANCES_FIELD]
        .as_array()?
        .iter()
        .find(|instance| (instance[PROCESS_KIND_FIELD] == TUI_KIND) == tui)
        .cloned()
}

#[cfg(unix)]
fn lists_root(instance: &Value, root: &Path) -> bool {
    instance[POLICY_FIELD][ROOTS_FIELD]
        .as_array()
        .is_some_and(|roots| roots.contains(&json!(root.display().to_string())))
}

/// A node that starts beside a linked TUI of its state directory reaches
/// the TUI's folders as well as its own while the TUI runs, and only its
/// own once the TUI leaves.
#[cfg(unix)]
#[test]
fn a_node_beside_a_tui_reaches_its_folders_until_it_leaves() {
    let rig = Rig::start();
    let state = private_dir();
    let node_root = tree(state.path());
    let tui_root = state.path().join(ELSEWHERE).canonicalize().unwrap();
    let storage = state_dir(&state);
    let store = LinkStore::open(state.path()).unwrap();
    pair_hub(&store, &rig.invite(), Some(HUB_LABEL), true).unwrap();
    let id = store.identity().public().node_id().to_string();
    let project = projects_of(&storage).add(&tui_root).unwrap();
    let tui = LinkedProcess::tui(
        LinkStore::open(state.path()).unwrap(),
        parts(&storage, &tui_root, LinkService::ALL.into(), false),
    )
    .unwrap();
    let (stop, _, ended) = run(
        store,
        parts(&storage, &node_root, LinkService::ALL.into(), false),
    );
    let node_lists_tui_root =
        || listed_instance(&rig, &id, false).is_some_and(|node| lists_root(&node, &tui_root));
    eventually(NEVER_LENT, node_lists_tui_root);
    let node_instance = listed_instance(&rig, &id, false).unwrap()[INSTANCE_FIELD]
        .as_str()
        .unwrap()
        .to_owned();
    let node_projects = rig.send(
        Method::GET,
        &format!("{NODES_PREFIX}{id}{PROJECTS_PATH}?instance={node_instance}"),
        None,
    );

    tui.disconnect().unwrap();
    eventually(NEVER_WITHDRAWN, || {
        listed_instance(&rig, &id, true).is_none() && !node_lists_tui_root()
    });
    stop.0.cancel();
    ended.recv_timeout(WAIT).expect(NEVER_STOPPED).unwrap();

    assert_eq!(
        node_projects.status,
        StatusCode::OK,
        "{}",
        node_projects.body
    );
    let listed: Value = serde_json::from_str(&node_projects.body).unwrap();
    assert!(
        listed
            .as_array()
            .unwrap()
            .iter()
            .any(|listed| listed[ID_FIELD] == project.id),
        "{listed}"
    );
}

/// A TUI on the hub's own machine lends the server its folder while it
/// links: the server lists it among its own projects and serves its files
/// and terminals, under its own node and under the node the TUI links as,
/// until the TUI leaves.
#[cfg(unix)]
#[test]
fn the_server_serves_the_folder_a_tui_of_its_machine_lends_until_it_leaves() {
    let rig = Rig::around(TestServer::start_claimed());
    let state = private_dir();
    tree(state.path());
    let tui_root = state.path().join(ELSEWHERE).canonicalize().unwrap();
    let storage = rig.hub.state_dir.clone();
    let id = LinkStore::open(storage.persistent_path())
        .unwrap()
        .identity()
        .public()
        .node_id()
        .to_string();
    let worktree = path_id(&tui_root);
    let read = |node: &str| {
        rig.send(
            Method::GET,
            &format!("{NODES_PREFIX}{node}/worktrees/{worktree}/read?path={FILE}"),
            None,
        )
    };
    let listed_by_server = || {
        let listed = rig.send(Method::GET, &format!("{SELF_PREFIX}{PROJECTS_PATH}"), None);
        serde_json::from_str::<Vec<Value>>(&listed.body)
            .unwrap()
            .iter()
            .any(|project| project[WORKTREES_FIELD][0][ID_FIELD] == worktree)
    };
    let tui = LinkedProcess::tui(
        LinkStore::open(storage.persistent_path()).unwrap(),
        parts(&storage, &tui_root, LinkService::ALL.into(), true),
    )
    .unwrap();
    eventually(NEVER_LENT_TO_SERVER, || {
        listed_instance(&rig, &id, true).is_some() && listed_by_server()
    });

    let lent = [read(SELF_NODE), read(&id)];
    let echoed = echoes(&rig, &id, &tui_root);
    tui.disconnect().unwrap();
    eventually(NEVER_WITHDRAWN_FROM_SERVER, || {
        rig.node(&id).is_none() && !listed_by_server()
    });
    let withdrawn = [read(SELF_NODE), read(&id)];
    let opened = rig.send(
        Method::POST,
        &format!("{NODES_PREFIX}{id}{TERMINALS_PATH}"),
        Some(json!({ "cwd": tui_root, "command": ECHOES_INPUT })),
    );

    for read in lent {
        assert_eq!(
            (read.status, read.body.as_str()),
            (StatusCode::OK, ORIGINAL)
        );
    }
    assert!(echoed, "{NEVER_ECHOED}");
    for read in withdrawn {
        assert_eq!(read.status, StatusCode::NOT_FOUND, "{}", read.body);
    }
    assert_eq!(opened.status, StatusCode::NOT_FOUND, "{}", opened.body);
}

/// A settings reload asks for the reach again, and keeps the one a TUI's
/// links installed until they stop.
#[cfg(unix)]
#[test]
fn a_settings_reload_keeps_the_reach_of_a_linked_tui_until_it_stops() {
    let state = private_dir();
    let storage = state_dir(&state);
    let tui = LinkedProcess::tui(
        LinkStore::open(state.path()).unwrap(),
        parts(&storage, state.path(), LinkService::ALL.into(), false),
    )
    .unwrap();
    let ask = || {
        futures_lite::future::block_on(
            browser_reach(storage.clone(), None, state.path().join(CACHE_DIRECTORY)).call(
                AgentCall {
                    version: AGENT_PROTOCOL_VERSION,
                    directory: state.path().join(NO_PROJECT),
                    session: None,
                    space: CallerSpace::default(),
                    request: AgentRequest::Status,
                },
            ),
        )
    };

    let linked = ask();
    tui.disconnect().unwrap();
    let unlinked = ask();

    assert_eq!(linked, AgentReply::Error(NOT_A_PROJECT.to_owned()));
    assert_eq!(unlinked, AgentReply::Error(NOT_SERVING.to_owned()));
}

/// TUIs on the hub's own machine link to it as instances of its node.
#[test]
#[cfg(unix)]
fn tui_instances_share_one_node_and_disconnect_without_stopping_sessions() {
    let rig = Rig::around(TestServer::start_claimed());
    let state = private_dir();
    let storage = rig.hub.state_dir.clone();
    let store = LinkStore::open(storage.persistent_path()).unwrap();
    let id = store.identity().public().node_id().to_string();
    let first_session = SessionId::generate();
    let second_session = SessionId::generate();
    let first_host = Agent::holding(first_session);
    let second_host = Agent::holding(second_session);
    let start = |host: Arc<Agent>| {
        LinkedProcess::tui(
            LinkStore::open(storage.persistent_path()).unwrap(),
            NodeParts {
                acp: host,
                ..parts(&storage, state.path(), LinkService::ALL.into(), true)
            },
        )
        .unwrap()
    };
    let first = start(Arc::clone(&first_host));
    let second = start(Arc::clone(&second_host));
    eventually(NEVER_LISTED_INSTANCES, || {
        rig.node(&id).is_some_and(|node| {
            node[INSTANCES_FIELD]
                .as_array()
                .is_some_and(|instances| instances.len() == 2)
        })
    });
    let listed = rig.node(&id).unwrap();
    let instances = listed[INSTANCES_FIELD].as_array().unwrap();
    assert!(
        instances
            .iter()
            .all(|instance| instance[PROCESS_KIND_FIELD] == TUI_KIND)
    );
    assert_ne!(instances[0][INSTANCE_FIELD], instances[1][INSTANCE_FIELD]);
    assert!(
        instances
            .iter()
            .all(|instance| instance[PID_FIELD] == process::id())
    );
    let first_status = told_status(&rig, |status| {
        status[SESSION_FIELD] == first_session.to_string()
    });
    let second_status = told_status(&rig, |status| {
        status[SESSION_FIELD] == second_session.to_string()
    });
    for status in [&first_status, &second_status] {
        assert_eq!(status[HELD_BY_FIELD][KIND_FIELD], TUI_KIND);
        assert_eq!(status[HELD_BY_FIELD][NODE_FIELD], id);
        assert_eq!(status[HELD_BY_FIELD][PID_FIELD], process::id());
    }
    assert_ne!(
        first_status[HELD_BY_FIELD][INSTANCE_FIELD],
        second_status[HELD_BY_FIELD][INSTANCE_FIELD]
    );

    first.disconnect().unwrap();

    eventually(STILL_LISTED_INSTANCE, || {
        rig.node(&id).is_some_and(|node| {
            node[INSTANCES_FIELD].as_array().is_some_and(|instances| {
                instances.len() == 1
                    && instances[0][INSTANCE_FIELD] == second_status[HELD_BY_FIELD][INSTANCE_FIELD]
            })
        })
    });
    assert!(!first_host.stopped.load(Ordering::Relaxed), "{STOPPED_TUI}");
    second.disconnect().unwrap();
    eventually(STILL_LISTED_INSTANCE, || rig.node(&id).is_none());
    assert!(
        !second_host.stopped.load(Ordering::Relaxed),
        "{STOPPED_TUI}"
    );
}

/// Two TUIs on the hub's own machine each serve their own sessions, and
/// what selects neither reaches the one linked longest.
#[test_case(false, true; "different_directories")]
#[test_case(true, true; "shared_new_session")]
#[test_case(false, false; "creation_disabled")]
#[cfg(unix)]
fn two_tuis_route_sessions_to_their_owner_and_keep_separate_policies(
    shared_cwd: bool,
    allow_first: bool,
) {
    let rig = Rig::around(TestServer::start_claimed());
    let state = private_dir();
    let storage = rig.hub.state_dir.clone();
    let store = LinkStore::open(storage.persistent_path()).unwrap();
    let id = store.identity().public().node_id().to_string();
    let first_root = state.path().join(ROOT_DIRECTORY);
    let second_root = if shared_cwd {
        first_root.clone()
    } else {
        state.path().join(SECOND_ROOT)
    };
    fs::create_dir_all(&first_root).unwrap();
    fs::create_dir_all(&second_root).unwrap();
    let saved = Session::<StoredMessage, Value, Value>::new(MODEL, first_root.to_str().unwrap());
    let mut db = SessionDatabase::open_state(&storage).unwrap();
    db.save(&saved, None).unwrap();
    let first_session = saved.id;
    let second_session = SessionId::generate();
    let start = |root: &Path, session, allow_new_sessions, max_permission_mode, services| {
        let mut parts = parts(&storage, root, services, true);
        let host = Arc::new(Agent {
            open: vec![OpenSession {
                id: session,
                cwd: Some(root.to_path_buf()),
            }],
            marker: Some(session),
            ..Agent::default()
        });
        parts.acp = Arc::clone(&host) as _;
        let current = parts.policy.snapshot();
        parts.policy = NodePolicy {
            allow_new_sessions,
            max_permission_mode,
            ..current.policy.clone()
        }
        .into();
        (
            LinkedProcess::tui(LinkStore::open(storage.persistent_path()).unwrap(), parts).unwrap(),
            host,
        )
    };
    let listed = |count: usize| {
        rig.node(&id).is_some_and(|node| {
            node[INSTANCES_FIELD].as_array().is_some_and(|instances| {
                instances.len() == count
                    && instances
                        .iter()
                        .all(|instance| !instance[POLICY_FIELD].is_null())
            })
        })
    };
    let (first, first_host) = start(
        &first_root,
        first_session,
        allow_first,
        PermissionMode::Ask,
        [LinkService::Workbench].into(),
    );
    eventually(NO_POLICY, || listed(1));
    let (second, second_host) = start(
        &second_root,
        second_session,
        true,
        PermissionMode::Auto,
        [LinkService::Terminal].into(),
    );
    eventually(NO_POLICY, || listed(2));
    let first_status = told_status(&rig, |status| {
        status[SESSION_FIELD] == first_session.to_string()
    });
    let second_status = told_status(&rig, |status| {
        status[SESSION_FIELD] == second_session.to_string()
    });
    let first_instance = first_status[HELD_BY_FIELD][INSTANCE_FIELD]
        .as_str()
        .unwrap();
    let second_instance = second_status[HELD_BY_FIELD][INSTANCE_FIELD]
        .as_str()
        .unwrap();
    let listed = rig.node(&id).unwrap();
    let policies = |instance: &str| {
        &listed[INSTANCES_FIELD]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row[INSTANCE_FIELD] == instance)
            .unwrap()[POLICY_FIELD]
    };
    assert_eq!(policies(first_instance)[ROOTS_FIELD], json!([first_root]));
    assert_eq!(policies(second_instance)[ROOTS_FIELD], json!([second_root]));
    assert_eq!(policies(first_instance)[ALLOW_NEW_FIELD], allow_first);
    assert_eq!(policies(second_instance)[ALLOW_NEW_FIELD], true);
    assert_eq!(
        policies(first_instance)[MODE_FIELD],
        serde_json::to_value(PermissionMode::Ask).unwrap()
    );
    assert_eq!(
        policies(second_instance)[MODE_FIELD],
        serde_json::to_value(PermissionMode::Auto).unwrap()
    );
    assert_eq!(
        policies(first_instance)[SERVICES_FIELD],
        json!([LinkService::Workbench.name()])
    );
    assert_eq!(
        policies(second_instance)[SERVICES_FIELD],
        json!([LinkService::Terminal.name()])
    );

    let identifies = |selection: &[(&str, &str)], session: SessionId| {
        let mut socket = rig.open_acp_selected(&id, selection);
        let heard = rig.exchange(&mut socket, json!({ "jsonrpc": "2.0", "id": 1, "method": INITIALIZE, "params": { "protocolVersion": PROTOCOL_VERSION } }));
        assert_eq!(
            heard[0][RESULT_FIELD][AGENT_INFO_FIELD][NAME_FIELD],
            session.to_string()
        );
    };
    for (session, instance) in [
        (first_session, first_instance),
        (second_session, second_instance),
    ] {
        identifies(&[(SESSION_FIELD, &session.to_string())], session);
        identifies(&[(INSTANCE_FIELD, instance)], session);
    }
    let refused = |selection: &[(&str, &str)], status, refusal| {
        let connections = [
            first_host.connections.load(Ordering::Relaxed),
            second_host.connections.load(Ordering::Relaxed),
        ];
        let reply = rig.acp_refusal(&id, selection);
        assert_eq!(reply.status, status, "{}", reply.body);
        let body: Value = serde_json::from_str(&reply.body).unwrap();
        assert_eq!(
            body[KIND_FIELD],
            serde_json::to_value(refusal).unwrap()[KIND_FIELD]
        );
        assert_eq!(
            connections,
            [
                first_host.connections.load(Ordering::Relaxed),
                second_host.connections.load(Ordering::Relaxed),
            ]
        );
        body
    };
    let mut elsewhere = rig.open_acp_selected(
        &id,
        &[
            (SESSION_FIELD, &first_session.to_string()),
            (INSTANCE_FIELD, second_instance),
        ],
    );
    assert_eq!(
        rig.close_code(&mut elsewhere),
        Some(CloseCode::PolicyDenied.websocket_code())
    );
    identifies(&[], first_session);
    let creation = [
        (NEW_SESSION_FIELD, "true"),
        (CWD_FIELD, first_root.to_str().unwrap()),
    ];
    if shared_cwd || allow_first {
        identifies(&creation, first_session);
    } else {
        let body = refused(
            &creation,
            StatusCode::FORBIDDEN,
            RoutingRefusal::PolicyDenied {
                candidates: Vec::new(),
            },
        );
        let candidates = body[CANDIDATES_FIELD].as_array().unwrap();
        assert_eq!(candidates.len(), 2);
        for instance in [first_instance, second_instance] {
            let candidate = candidates
                .iter()
                .find(|row| row[INSTANCE_FIELD] == instance)
                .unwrap();
            assert!(
                body[ERROR_FIELD]
                    .as_str()
                    .unwrap()
                    .contains(candidate[REASON_FIELD].as_str().unwrap())
            );
        }
    }
    for (path, own) in [
        (
            format!("{TERMINALS_PATH}?instance={second_instance}"),
            TERMINALS_PATH,
        ),
        (TERMINALS_PATH.to_owned(), TERMINALS_PATH),
        (CAPABILITIES_PATH.to_owned(), CAPABILITIES_PATH),
    ] {
        let served = rig.send(Method::GET, &format!("{NODES_PREFIX}{id}{path}"), None);
        let by_server = rig.send(Method::GET, &format!("{SELF_PREFIX}{own}"), None);
        assert_eq!(served.status, StatusCode::OK, "{}", served.body);
        assert_eq!(served.body, by_server.body);
    }

    first.disconnect().unwrap();
    eventually(STILL_LISTED_INSTANCE, || {
        rig.node(&id).is_some_and(|node| {
            node[INSTANCES_FIELD]
                .as_array()
                .is_some_and(|instances| instances.len() == 1)
        })
    });
    refused(
        &[(SESSION_FIELD, &first_session.to_string())],
        StatusCode::NOT_FOUND,
        RoutingRefusal::SessionNotServed {
            candidates: Vec::new(),
        },
    );
    identifies(
        &[(SESSION_FIELD, &second_session.to_string())],
        second_session,
    );
    second.disconnect().unwrap();
}

#[test]
#[cfg(unix)]
fn turning_off_a_tui_closes_its_chat_socket_and_leaves_the_other_instance_online() {
    let rig = Rig::around(TestServer::start_claimed());
    let state = private_dir();
    let root = tree(state.path());
    let storage = rig.hub.state_dir.clone();
    let store = LinkStore::open(storage.persistent_path()).unwrap();
    let id = store.identity().public().node_id().to_string();
    let first =
        LinkedProcess::tui(store, parts(&storage, &root, LinkService::ALL.into(), true)).unwrap();
    eventually(NEVER_LISTED_INSTANCES, || rig.node(&id).is_some());
    let first_instance = rig.node(&id).unwrap()[INSTANCES_FIELD][0][INSTANCE_FIELD]
        .as_str()
        .unwrap()
        .to_owned();
    let second = LinkedProcess::tui(
        LinkStore::open(storage.persistent_path()).unwrap(),
        parts(
            &storage,
            &state.path().join(ELSEWHERE),
            LinkService::ALL.into(),
            true,
        ),
    )
    .unwrap();
    eventually(NEVER_LISTED_INSTANCES, || {
        rig.node(&id).is_some_and(|node| {
            node[INSTANCES_FIELD]
                .as_array()
                .is_some_and(|instances| instances.len() == 2)
        })
    });
    let mut acp = rig.open_acp_selected(&id, &[(INSTANCE_FIELD, &first_instance)]);
    let initialized = rig.exchange(&mut acp, json!({"jsonrpc": "2.0", "id": OFF_INITIALIZE_ID, "method": INITIALIZE, "params": {"protocolVersion": 1, "clientCapabilities": {}}}));
    assert!(initialized.last().unwrap()[RESULT_FIELD].is_object());
    let control = first.control();
    eventually(CLIENT_NOT_COUNTED, || control.status().hubs[0].clients == 1);
    control.set_enabled(false).unwrap();
    assert!(!first.policy().snapshot().enabled);
    let closed = rig.hub.block_on(async {
        time::timeout(WAIT, async {
            loop {
                if let Message::Close(frame) = acp.next().await.unwrap().unwrap() {
                    break frame.unwrap();
                }
            }
        })
        .await
        .unwrap()
    });
    assert_eq!(u16::from(closed.code), POLICY_CLOSE_CODE);
    assert_eq!(closed.reason, LINK_DISABLED_REASON);
    eventually(STILL_LISTED_INSTANCE, || {
        rig.node(&id).is_some_and(|node| {
            node[INSTANCES_FIELD].as_array().is_some_and(|instances| {
                instances.len() == 1 && instances[0][INSTANCE_FIELD] != first_instance
            })
        })
    });
    eventually(CLIENT_NOT_REMOVED, || control.status().hubs[0].clients == 0);
    assert_eq!(control.status().hubs[0].phase, LinkPhase::Disabled);
    control.set_enabled(true).unwrap();
    eventually(NEVER_LISTED_INSTANCES, || {
        rig.node(&id).is_some_and(|node| {
            node[INSTANCES_FIELD]
                .as_array()
                .is_some_and(|instances| instances.len() == 2)
        })
    });
    first.disconnect().unwrap();
    second.disconnect().unwrap();
}

#[test]
fn pairing_from_a_tui_leaves_the_hub_to_the_node() {
    let rig = Rig::start();
    let state = private_dir();
    let storage = state_dir(&state);
    let store = LinkStore::open(storage.persistent_path()).unwrap();
    let id = store.identity().public().node_id().to_string();
    let process =
        LinkedProcess::tui(store, parts(&storage, state.path(), BTreeSet::new(), false)).unwrap();
    let control = process.control();

    let label = control.pair(&rig.invite()).unwrap();

    assert!(control.list().unwrap().contains(&label));
    assert!(control.status().hubs.is_empty());
    assert_eq!(rig.node(&id).unwrap()[INSTANCES_FIELD], json!([]));
    process.disconnect().unwrap();
}

#[test_case(false; "tui_may_have_no_hubs")]
#[test_case(true; "headless_requires_a_hub")]
fn empty_hub_selection_depends_on_session_ownership(headless: bool) {
    let state = private_dir();
    let store = LinkStore::open(state.path()).unwrap();
    let state_dir = state_dir(&state);
    let parts = parts(&state_dir, state.path(), LinkService::ALL.into(), false);
    if headless {
        let claim = NodeClaim::take(&state_dir).unwrap();
        assert!(
            matches!(
                HeadlessNode::start(store, parts, claim, None),
                Err(NodeError::NoHubs)
            ),
            "{STILL_LINKS}"
        );
    } else {
        LinkedProcess::tui(store, parts)
            .unwrap()
            .disconnect()
            .unwrap();
    }
}

#[test]
fn stopping_a_headless_node_still_stops_its_host() {
    let rig = Rig::start();
    let state = private_dir();
    let store = LinkStore::open(state.path()).unwrap();
    pair_hub(&store, &rig.invite(), Some(HUB_LABEL), true).unwrap();
    let host = Agent::holding(SessionId::generate());
    let (stop, _, ended) = run(
        store,
        NodeParts {
            acp: Arc::clone(&host) as _,
            ..parts(
                &state_dir(&state),
                state.path(),
                LinkService::ALL.into(),
                false,
            )
        },
    );

    stop.0.cancel();

    ended.recv_timeout(WAIT).expect(NEVER_STOPPED).unwrap();
    assert!(host.stopped.load(Ordering::Relaxed), "{RUNNING_HEADLESS}");
}

/// A node started as `caudra node` does, paired with a hub at an address
/// nothing answers, so it dials until stopped, restarting as `restarts`
/// says.
fn dialing(state: &TempDir, restarts: Option<Restarts>) -> HeadlessNode {
    let store = LinkStore::open(state.path()).unwrap();
    let hub = NodeIdentity::generate().unwrap();
    HubTrust::open(&state.path().canonicalize().unwrap())
        .unwrap()
        .pair(&HubPin {
            id: hub.public().node_id().to_string(),
            url: SILENT_HUB.to_owned(),
            url_kind: AddressKind::Direct,
            addresses: Vec::new(),
            label: HUB_LABEL.to_owned(),
            identity: hub.public().clone(),
            state: TrustState::Active,
            created_at: 0,
            expires_at: None,
            revoked_at: None,
            removed_at: None,
            management: Management::Operational,
        })
        .unwrap();
    let state_dir = state_dir(state);
    let parts = parts(&state_dir, state.path(), LinkService::ALL.into(), false);
    HeadlessNode::start(store, parts, NodeClaim::take(&state_dir).unwrap(), restarts).unwrap()
}

/// Restarts once `check`, standing in for the binary's, passes.
fn restarting(check: Result<(), &'static str>) -> Restarts {
    Restarts {
        check: Arc::new(move |migrate| {
            assert!(!migrate);
            check.map_err(str::to_owned)
        }),
    }
}

/// `r` at a node's terminal stops it for a restart once its binary runs,
/// and otherwise says why and leaves it running.
#[test_case(Ok(()) ; "binary_runs")]
#[test_case(Err(BINARY_FAILS) ; "binary_fails")]
fn a_node_restarts_from_its_terminal_only_on_a_binary_that_runs(check: Result<(), &'static str>) {
    let state = private_dir();
    let node = dialing(&state, Some(restarting(check)));
    let controls = node.controls();
    let cause = node.stop_cause();
    let (_stop, ended) = waited(node);

    let restarted = controls.restart();

    assert_eq!(restarted, check.map_err(str::to_owned));
    assert_eq!(
        (controls.stopping(), cause.restarts()),
        (check.is_ok(), check.is_ok())
    );
    match check {
        Ok(()) => ended.recv_timeout(WAIT).expect(NEVER_STOPPED).unwrap(),
        Err(_) => assert!(ended.try_recv().is_err(), "{STOPPED_ON_REFUSAL}"),
    }
}

#[test]
fn a_node_opens_its_page_on_the_web_ui_of_the_hub_it_dials() {
    let state = private_dir();
    let node = dialing(&state, None);
    let controls = node.controls();
    let _running = waited(node);
    let id = own_node_id(&state_dir(&state)).unwrap();

    let page = controls.node_page().unwrap();

    assert_eq!(page, Some(format!("{SILENT_HUB_PAGE}{NODE_PAGE_PATH}{id}")));
}

/// `caudra node restart` stops a node for a restart once its binary runs,
/// and otherwise hears why and leaves it running.
#[cfg(unix)]
#[test_case(Some(Ok(())), None ; "binary_runs")]
#[test_case(Some(Err(BINARY_FAILS)), Some(BINARY_FAILS) ; "binary_fails")]
#[test_case(None, Some(CANNOT_RESTART) ; "node_cannot_restart")]
fn a_node_restarts_when_another_process_asks_only_if_it_can(
    check: Option<Result<(), &'static str>>,
    refusal: Option<&str>,
) {
    let state = private_dir();
    let node = dialing(&state, check.map(restarting));
    let cause = node.stop_cause();
    let record = read_node_record(&state_dir(&state)).unwrap().unwrap();
    let (_stop, ended) = waited(node);

    let asked = Client::new().unwrap().restart(&record, false, WAIT);

    let said = match asked {
        Ok(()) => None,
        Err(ServeError::Refused { status, said, .. }) => {
            assert_eq!(status, StatusCode::CONFLICT);
            Some(said)
        }
        Err(error) => panic!("{error}"),
    };
    assert_eq!(said.as_deref(), refusal);
    assert_eq!(cause.restarts(), refusal.is_none());
    match refusal {
        None => ended.recv_timeout(WAIT).expect(NEVER_STOPPED).unwrap(),
        Some(_) => assert!(ended.try_recv().is_err(), "{STOPPED_ON_REFUSAL}"),
    }
}

#[cfg(unix)]
#[test]
fn a_node_restart_waits_for_the_node_that_starts_in_its_place() {
    let state = private_dir();
    let (_stop, ended) = waited(dialing(&state, Some(restarting(Ok(())))));

    let (restarted, again) = thread::scope(|scope| {
        let state = &state;
        let again = scope.spawn(move || {
            ended.recv_timeout(WAIT).expect(NEVER_STOPPED).unwrap();
            dialing(state, None)
        });
        let restarted = restart_node(&state_dir(state), WAIT).unwrap();
        (restarted, again.join().unwrap())
    });
    let _again = waited(again);

    let published = read_node_record(&state_dir(&state)).unwrap().unwrap();
    let restarted = restarted.expect(NOT_BACK);
    assert!(restarted.secret.is(&published.secret), "{NOT_BACK}");
}

#[cfg(unix)]
#[test]
fn a_node_stops_when_another_process_asks() {
    let state = private_dir();
    let node = dialing(&state, Some(restarting(Ok(()))));
    let cause = node.stop_cause();
    let (_stop, ended) = waited(node);

    stop_node(&state_dir(&state), WAIT).unwrap();

    ended.recv_timeout(WAIT).expect(NEVER_STOPPED).unwrap();
    assert!(!cause.restarts());
    assert!(read_node_record(&state_dir(&state)).unwrap().is_none());
}

#[cfg(unix)]
#[test]
fn with_no_node_running_a_restart_finds_none_and_a_stop_returns() {
    let state = state_dir(&private_dir());

    assert!(restart_node(&state, WAIT).unwrap().is_none());
    stop_node(&state, WAIT).unwrap();
}
