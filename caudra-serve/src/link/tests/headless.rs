//! `caudra node` against a real hub: it pairs with an invitation, dials the
//! hub, serves it inside its roots, dials it again once the hub restarts,
//! and stops for good once the hub revokes it or `caudra link remove`
//! forgets the hub.

use std::collections::BTreeSet;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::thread;

use caudra_config::LinkService;
use caudra_link::HubTrust;
use caudra_storage::StateDir;
use caudra_storage::sessions::PermissionMode;
use futures_util::{SinkExt, StreamExt};
use http::{Method, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::test_case;
use tokio::time;
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;

use super::{
    Agent, ECHOES_INPUT, ENTER, FILE, HUB_LABEL, ID_FIELD, ID_PLACEHOLDER, INITIALIZE, LABEL_FIELD,
    NEVER_ECHOED, NEW_SESSION, NODES_PATH, ORIGINAL, PROJECT_DIRECTORY, PROMPT, PROTOCOL_VERSION,
    REPLY, Rig, TICKET_FIELD, TYPED, WAIT, WEBSOCKET_SCHEME, WORKTREES_FIELD, eventually, git,
};
use crate::acp_socket::TICKET_PROTOCOL_PREFIX;
use crate::link::dial::LinkStore;
use crate::link::headless::{
    HeadlessNode, NO_PAIRED_HUB_LINE, NODE_READY_LINE, NodeError, NodeParts, NodePolicy,
    host_label, hub_lines, hub_status, pair_hub, remove_hub,
};
use crate::link::registry::node_id;
use crate::link::{LINK_PATH, NodeLabel};
use crate::node::{NODES_PREFIX, NOT_SERVED};
use crate::projects::PROJECTS_PATH;
use crate::roots::Roots;
use crate::terminal::{
    OUTPUT_TAG, TERMINAL_CONNECT_PATH, TERMINAL_PROTOCOL, TERMINAL_TICKET_PATH, TERMINALS_PATH,
};
#[cfg(unix)]
use crate::test_server::TestServer;
use crate::test_server::{no_status, private_dir, projects_of};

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
const ERROR_FIELD: &str = "error";
const POLICY_FIELD: &str = "policy";
const ROOTS_FIELD: &str = "roots";
const NO_POLICY: &str = "the hub never listed the node's policy";
const NEVER_STOPPED: &str = "the node did not stop in time";
const STILL_LINKS: &str = "a node with no hub left to link to started";

/// Stops a node when the test that started it ends.
struct StopOnDrop(CancellationToken);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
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
        pair_hub(&store, &rig.invite(), Some(HUB_LABEL)).unwrap();
        let id = node_id(store.identity().public());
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

fn state_dir(state: &TempDir) -> StateDir {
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

fn parts(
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
        },
        hubs: Vec::new(),
        auto_local,
        label: None,
    }
}

/// Starts a node from `parts` as `caudra node` does, and answers what stops
/// it, what it printed, and what its stop came to.
fn run(
    store: LinkStore,
    parts: NodeParts,
) -> (StopOnDrop, String, Receiver<Result<(), NodeError>>) {
    let node = HeadlessNode::start(store, parts).unwrap();
    let (stop, ready) = (StopOnDrop(node.stopper()), node.ready_lines());
    let (ended, heard) = mpsc::channel();
    thread::spawn(move || ended.send(node.wait()));
    (stop, ready, heard)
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
        &format!("{}?cursor=0", of(TERMINAL_CONNECT_PATH)),
        &format!(
            "{TERMINAL_PROTOCOL}, {TICKET_PROTOCOL_PREFIX}{}",
            ticket[TICKET_FIELD].as_str().unwrap()
        ),
    );
    rig.hub.block_on(async {
        socket
            .send(Message::binary(format!("{TYPED}{ENTER}").into_bytes()))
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
        policy = node.rig.node(&node.id).unwrap()[POLICY_FIELD].clone();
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
    let again = HeadlessNode::start(
        node.store(),
        parts(
            &state_dir(&node.state),
            &node.at(ROOT_DIRECTORY),
            LinkService::ALL.into(),
            false,
        ),
    );
    assert!(matches!(again, Err(NodeError::NoHubs)), "{STILL_LINKS}");
}

#[cfg(unix)]
#[test]
fn a_node_of_the_servers_state_links_to_it_over_its_socket() {
    let rig = Rig::around(TestServer::start_claimed());
    let root = private_dir();
    let store = LinkStore::open(rig.hub.state_dir.persistent_path()).unwrap();
    let id = node_id(store.identity().public());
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
}
