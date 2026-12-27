use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::process::{self, Command};
use std::slice;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::Request;
use axum::response::{IntoResponse, Response};
use caudra_config::LinkService;
use caudra_config::config_file::CONFIG_FILE;
use caudra_link::control::{
    ADDRESSES_FEATURE, Control, Counter, DIRECT_FEATURE, Hello, Holder, Message as ControlMessage,
    Policy, ProcessKind,
};
use caudra_link::identity::{Locator, random_id};
use caudra_link::invitation::INVITATION_TTL;
use caudra_link::todos::{TodoState, TodoSummary};
use caudra_link::transport::{Frames, WebSocketTransport, memory_pair};
use caudra_link::{
    Acting, AddressKind, CloseCode, HubAddress, HubPins, HubTrust, Invitation, Link, LinkError,
    LinkOptions, Management, NodeIdentity, Session, WIRE_VERSION,
};
use caudra_storage::StateDir;
use caudra_storage::id::SessionId;
use caudra_storage::private_file::PrivateFileError;
use caudra_storage::sessions::{
    OpenSession, PermissionMode, Session as StoredSession, SessionDatabase, SessionName,
};
use caudra_terminal_host::status::{BlockKind, PaneShell, PaneState, PaneSubagent};
use futures_lite::future;
use futures_lite::io::{AsyncBufReadExt, AsyncWriteExt};
use futures_util::future::BoxFuture;
use futures_util::{FutureExt, SinkExt, StreamExt};
use http::header::{AUTHORIZATION, COOKIE, ORIGIN, SEC_WEBSOCKET_PROTOCOL};
use http::{HeaderMap, Method, StatusCode};
use jiff::Timestamp;
use reqwest::Response as HttpReply;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use test_case::test_case;
#[cfg(unix)]
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::{Builder, Runtime};
use tokio::sync::{Semaphore, oneshot};
use tokio::task::JoinHandle;
use tokio::time;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::{WebSocketStream, accept_async_with_config, client_async};
use tokio_util::sync::CancellationToken;
use url::{Url, form_urlencoded};

use super::api::{INVITATIONS_PATH, NODES_PATH, node_remove_path};
use super::channels::{
    HostedSessions, NodeSession, Relayed, Served, SessionSource, serve_link, state_name,
};
use super::dial::{self, Dialer, Hub, HubEnd, LinkStore};
use super::headless::NodePolicy;
use super::linked::{SAME_ORIGIN, SAME_ORIGIN_HEADER};
use super::lists::Watched;
use super::moves::{Moves, Releases};
use super::registry::Grant;
use super::{
    Announced, LINK_PATH, LinkHub, Linked as LinkedNode, LiveNodePolicy, NodeKind, hello, now_ms,
    parse_state, punchable, round_targets,
};
use crate::access::Scope;
use crate::acp_socket::{
    ACP_PATH, ACP_PROTOCOL, BEARER_SCHEME, NODE_FIELD, SOCKET_LIMITS, Sockets, TICKET_PATH,
    TICKET_PROTOCOL_PREFIX,
};
use crate::auth::{Auth, Principal, Secret};
use crate::browser::status_path;
use crate::connect::DirectCandidate;
use crate::devices::{DEVICES_PATH, Devices};
use crate::events::{
    Activity, BROWSER_EVENT, EVENTS_PATH, NODE_EVENT, NODES_EVENT, PROJECTS_EVENT, SESSIONS_EVENT,
    SessionStatus, TERMINALS_EVENT,
};
use crate::instance::{HTTP_SCHEME, SERVE_DIRECTORY};
use crate::interfaces::pair_interfaces;
use crate::manage::library::test_library_roots;
use crate::manage::mcp::McpSignIns;
use crate::manage::provider_accounts::{self, ProviderAccountPools};
use crate::node::{
    AcpClient, Caller, FRAMES_PREFIX, LocalNode, NODES_PREFIX, Node, NodeState, SELF_NODE,
    TUI_SERVES_SESSIONS,
};
use crate::projects::{PROJECTS_PATH, Projects};
use crate::push::{Live, Timing};
use crate::qr;
use crate::roots::Roots;
use crate::route::DirectVia;
use crate::route::tests::loopback;
use crate::routes::{NODE_OFFLINE, UNKNOWN_NODE};
use crate::sessions::tests::Message as StoredMessage;
use crate::take_over::TakeOvers;
use crate::terminal::TERMINALS_PATH;
#[cfg(unix)]
use crate::terminal::{OUTPUT_TAG, TERMINAL_CONNECT_PATH, TERMINAL_PROTOCOL, TERMINAL_TICKET_PATH};
#[cfg(unix)]
use crate::test_server::{RAW_MODE, terminal_hello};
use crate::test_server::{Reply, TestServer, no_status, private_dir, projects_of, self_path};
use crate::workbench::OVERVIEW_PATH;
use crate::{AcpConnector, AcpInput, AcpOutput, AcpStopError, HostClaim, HostSessions, IdleClose};

const INTEL_SOURCE: &str = "intel.rs";
const INTEL_TEXT: &str = "fn linked_symbol() {}\n";
const CONNECT_ADDRESS: &str = "wss://hub.example/link";
const DIRECT_ADDRESS: &str = "ws://192.168.1.2/link";
const TAILNET_ADDRESS: &str = "ws://100.64.0.1/link";
const TAILNET_V6_ADDRESS: &str = "ws://[fd7a:115c:a1e0::1]/link";
const NO_ADDRESS_UPDATE: &str = "the hub did not send its changed addresses";
const NO_DIRECT_OFFER: &str = "the hub did not tell its changed direct candidates";
/// The host of [`CONNECT_ADDRESS`], which a direct dial names.
const CONNECT_HOST: &str = "hub.example";
const PUBLIC_CANDIDATE: &str = "203.0.113.7:51234";
const PUBLIC_VIA: &str = "public";
const LOOPBACK_ADDRESS: &str = "ws://127.0.0.1/link";

/// Long enough for a link to open or close and its node to be told, so a
/// hub that never tells fails the test instead of hanging it.
const WAIT: Duration = Duration::from_secs(20);
const POLL: Duration = Duration::from_millis(10);
const NODE_THREADS: usize = 2;
const FILE: &str = "hello.txt";
const PROJECT_DIRECTORY: &str = "project";
const ID_PLACEHOLDER: &str = "{id}";
const WEBSOCKET_SCHEME: &str = "ws://";
const FIRST_EPOCH: u64 = 1;
const PAIRED_AT: u64 = 1_000;
const SEEN_AT: u64 = 2_000;
const ORIGINAL: &str = "hello from the node\n";
const CHANGED: &str = "edited through the hub\n";
const TYPED: &str = "typed through the hub";
const ECHOES_INPUT: &str = "exec cat";
const ENTER: &str = "\n";
const REPLY: &str = "an answer from the node's model";
const AGENT_SESSION: &str = "agent-session";
const PROBED_PATH: &str = "/projects/probed";
const SPOOFED: &str = "spoofed";
const SPOOFED_HEADER: &str = "caudra-spoofed";
const SOME_COOKIE: &str = "session=browser";
const UNPAIRED_NODE: &str = "unpaired";
const SHARING_NODE: &str = "sharing";
const REMOTE_NODE: &str = "remote";
const RENAMED_TITLE: &str = "renamed on its node";
const TOLD_TITLE: &str = "told in its projects list";
const HOLDER_PID: u32 = 7;
/// The tenure [`announce_title`] announces its session under.
const ANNOUNCED_TENURE: Counter = Counter(3);
const SELF_FRAME: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#;
const LINK_LOST: u16 = 4001;
const REVOKED: u16 = 4003;
const ID_FIELD: &str = "id";
const PID_FIELD: &str = "pid";
const URLS_FIELD: &str = "urls";
const QR_CODES_FIELD: &str = "qr_codes";
const INTERFACES_FIELD: &str = "interfaces";
const ONLINE_FIELD: &str = "online";
const INCOMPATIBLE_FIELD: &str = "incompatible";
const REVOKED_FIELD: &str = "revoked";
const REMOVED_FIELD: &str = "removed";
const MANAGEMENT_FIELD: &str = "management";
const OPERATIONAL: &str = "operational";
const POLICY_FIELD: &str = "policy";
const INSTANCES_FIELD: &str = "instances";
const ROUTE_FIELD: &str = "route";
const PATH_FIELD: &str = "path";
const INSTANCE_FIELD: &str = "instance";
const SECOND_NEVER_ALONE: &str = "the process that linked last never served the node alone";
#[cfg(unix)]
const LINKED_AT_FIELD: &str = "linked_at";
const REVISION_FIELD: &str = "revision";
const PAUSED_FIELD: &str = "paused";
const SAVED_FIELD: &str = "saved";
const SUBAGENTS_FIELD: &str = "subagents";
const SHELL_CALL: &str = "call-shell";
const SHELL_TASK: &str = "task-shell";
const MODEL: &str = "test/model";
const CWD: &str = "/work/project";
const INITIAL_REVISION: u64 = 0;
const SHARED_REVISION: u64 = 1;
const PAUSED_REVISION: u64 = 2;
const KIND_FIELD: &str = "kind";
const REVOKED_AT_FIELD: &str = "revoked_at";
const WORKTREES_FIELD: &str = "worktrees";
const TICKET_FIELD: &str = "ticket";
const LABEL_FIELD: &str = "label";
const SCOPES_FIELD: &str = "scopes";
const INVITATION_ID_FIELD: &str = "invitation_id";
const EXPIRES_AT_FIELD: &str = "expires_at";
const TTL_FIELD: &str = "ttl_secs";
const MANAGE_FIELD: &str = "manage";
const GRANTED_LABEL: &str = "vm-0042";
const UNKNOWN_SCOPE: &str = "everything";
const CURRENT_FIELD: &str = "current";
#[cfg(unix)]
const LOCAL_KIND: &str = "local";
const HEADLESS_KIND: &str = "headless";
const NEVER_ONLINE: &str = "the node never showed as linked";
const NEVER_OFFLINE: &str = "the node never showed as unlinked";
const NEVER_TOLD: &str = "the event stream never told what the test waited for";
const NEVER_FETCHED: &str = "the hub never fetched a linked node's list";
const TREE_FIELD: &str = "tree";
const TERMINALS_FIELD: &str = "terminals";
const CLOCK_FIELD: &str = "clock";
const PROJECT_FIELD: &str = "project";
const RUNNING_FIELD: &str = "running";
const TABS_FIELD: &str = "tabs";
const NEVER_ENDED: &str = "the node's link did not end";
const NEVER_ECHOED: &str = "the terminal never echoed what was typed";
const PAGE_ID: &str = "page-1";
const FIRST_INPUT: u64 = 1;
const NEVER_CLOSED: &str = "the socket did not close in time";
const TICKET_OUTLIVED_SIGN_OUT: &str = "a node's ticket still opened once its device signed out";
const URL_FIELD: &str = "url";
const DOWNLOAD_TICKET: &str = "download-ticket";
const REUSED_INVITATION: &str = "a spent invitation paired a second node";
const RECONNECTED_REVOKED: &str = "a revoked node linked again";
const STRANGER_LISTED: &str = "a key the hub never paired was listed as a node";
const NEVER_DIALED_AGAIN: &str = "the node stopped dialing a hub that dropped its handshakes";
const PIN_LOST: &str = "dropped handshakes un-paired the node";
const HUB_LABEL: &str = "home";
const ANY_PORT: u16 = 0;
const HANDSHAKES_DROPPED: usize = 10;
const EVENT_FIELD: &str = "event: ";
const DATA_FIELD: &str = "data: ";
const EVENT_END: &str = "\n\n";
const INITIALIZE: &str = "initialize";
const NEW_SESSION: &str = "session/new";
const PROMPT: &str = "session/prompt";
const UPDATE: &str = "session/update";
const NO_METHOD: i64 = -32601;
const PROTOCOL_VERSION: u64 = 1;
const END_TURN: &str = "end_turn";
#[cfg(unix)]
const HEAD_END: &[u8] = b"\r\n\r\n";
#[cfg(unix)]
const SWITCHED: &[u8] = b"HTTP/1.1 101";

/// A hub, and a browser signed in to it.
struct Rig {
    hub: TestServer,
    token: String,
}

impl Rig {
    fn start() -> Self {
        Self::around(TestServer::start())
    }

    fn around(hub: TestServer) -> Self {
        let token = hub.device_token();
        Self { hub, token }
    }

    fn send(&self, method: Method, path: &str, body: Option<Value>) -> Reply {
        self.hub.send(method, path, |request| {
            let request = request.bearer_auth(&self.token);
            match body {
                Some(body) => request.json(&body),
                None => request,
            }
        })
    }

    /// The pairing URL of a fresh invitation, as `caudra serve pair --node`
    /// prints it.
    fn invite(&self) -> String {
        let reply = self.send(Method::POST, INVITATIONS_PATH, None);
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let invitation: Value = serde_json::from_str(&reply.body).unwrap();
        invitation[URLS_FIELD][0].as_str().unwrap().to_owned()
    }

    fn nodes(&self) -> Vec<Value> {
        let reply = self.send(Method::GET, NODES_PATH, None);
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        serde_json::from_str(&reply.body).unwrap()
    }

    fn node(&self, id: &str) -> Option<Value> {
        self.nodes().into_iter().find(|node| node[ID_FIELD] == id)
    }

    fn until_online(&self, id: &str, online: bool) {
        let what = if online { NEVER_ONLINE } else { NEVER_OFFLINE };
        eventually(what, || {
            self.node(id)
                .is_some_and(|node| node[ONLINE_FIELD] == Value::Bool(online))
        });
    }

    fn revoke(&self, id: &str) -> StatusCode {
        self.send(Method::DELETE, &format!("{NODES_PATH}/{id}"), None)
            .status
    }

    fn remove(&self, id: &str) -> StatusCode {
        self.send(Method::POST, &node_remove_path(id), None).status
    }

    /// The ACP socket of node `id`, opened as a page this hub served.
    fn open_acp(&self, id: &str) -> Socket {
        self.open_acp_selected(id, &[])
    }

    fn open_acp_selected(&self, id: &str, selection: &[(&str, &str)]) -> Socket {
        let reply = self.send(Method::POST, TICKET_PATH, None);
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let ticket: Value = serde_json::from_str(&reply.body).unwrap();
        let ticket = ticket[TICKET_FIELD].as_str().unwrap();
        let mut query = form_urlencoded::Serializer::new(String::new());
        query
            .append_pair(NODE_FIELD, id)
            .extend_pairs(selection.iter().copied());
        self.open_socket(
            &format!("{ACP_PATH}?{}", query.finish()),
            &format!("{ACP_PROTOCOL}, {TICKET_PROTOCOL_PREFIX}{ticket}"),
        )
    }

    /// The id of the device the rig's token signs in.
    fn device(&self) -> String {
        let devices = self.send(Method::GET, DEVICES_PATH, None);
        let devices: Vec<Value> = serde_json::from_str(&devices.body).unwrap();
        devices
            .iter()
            .find(|device| device[CURRENT_FIELD] == Value::Bool(true))
            .and_then(|device| device[ID_FIELD].as_str())
            .unwrap()
            .to_owned()
    }

    fn open_socket(&self, path: &str, protocols: &str) -> Socket {
        self.open_socket_as(path, protocols, None)
    }

    /// Opens a socket at `path`, signed in with `bearer` when there is one.
    fn open_socket_as(&self, path: &str, protocols: &str, bearer: Option<&str>) -> Socket {
        let addr = self.hub.server.url().addr();
        let mut request = format!("ws://{addr}{path}").into_client_request().unwrap();
        let headers = request.headers_mut();
        headers.insert(SEC_WEBSOCKET_PROTOCOL, protocols.parse().unwrap());
        headers.insert(ORIGIN, format!("{HTTP_SCHEME}{addr}").parse().unwrap());
        if let Some(token) = bearer {
            headers.insert(
                AUTHORIZATION,
                format!("{BEARER_SCHEME} {token}").parse().unwrap(),
            );
        }
        self.hub.block_on(async {
            let stream = TcpStream::connect(addr).await.unwrap();
            client_async(request, stream).await.unwrap().0
        })
    }

    fn acp_refusal(&self, id: &str, selection: &[(&str, &str)]) -> Reply {
        let ticket = self.send(Method::POST, TICKET_PATH, None);
        assert_eq!(ticket.status, StatusCode::OK, "{}", ticket.body);
        let ticket: Value = serde_json::from_str(&ticket.body).unwrap();
        let mut query = form_urlencoded::Serializer::new(String::new());
        query
            .append_pair(NODE_FIELD, id)
            .extend_pairs(selection.iter().copied());
        self.hub.send(
            Method::GET,
            &format!("{ACP_PATH}?{}", query.finish()),
            |request| {
                request.header(
                    SEC_WEBSOCKET_PROTOCOL,
                    format!(
                        "{ACP_PROTOCOL}, {TICKET_PROTOCOL_PREFIX}{}",
                        ticket[TICKET_FIELD].as_str().unwrap()
                    ),
                )
            },
        )
    }

    /// The text frames `socket` hears until one answers request `id`.
    fn exchange(&self, socket: &mut Socket, request: Value) -> Vec<Value> {
        let id = request[ID_FIELD].clone();
        self.hub.block_on(async {
            socket
                .send(Message::text(request.to_string()))
                .await
                .unwrap();
            let mut heard = Vec::new();
            time::timeout(WAIT, async {
                while let Some(Ok(message)) = socket.next().await {
                    if let Message::Text(text) = message {
                        let frame: Value = serde_json::from_str(&text).unwrap();
                        let answered = frame[ID_FIELD] == id;
                        heard.push(frame);
                        if answered {
                            return;
                        }
                    }
                }
            })
            .await
            .expect(NEVER_TOLD);
            heard
        })
    }

    /// The code `socket` closes with, reading past whatever comes first.
    fn close_code(&self, socket: &mut Socket) -> Option<u16> {
        self.hub.block_on(async {
            time::timeout(WAIT, async {
                while let Some(Ok(message)) = socket.next().await {
                    if let Message::Close(frame) = message {
                        return frame.map(|frame| u16::from(frame.code));
                    }
                }
                None
            })
            .await
            .expect(NEVER_CLOSED)
        })
    }
}

type Socket = WebSocketStream<TcpStream>;

/// Another Caudra process with its keys, the hubs it trusts, and what it
/// serves in a state directory of its own, on a runtime of its own.
struct TestNode {
    identity: NodeIdentity,
    trust: HubTrust,
    instance: Locator,
    node: Arc<dyn Node>,
    sessions: Arc<dyn SessionSource>,
    /// What tells how often the node's lists changed.
    projects: Arc<Projects>,
    runtime: Runtime,
    state: TempDir,
    /// The node's link store, which keeps what its hubs lend, when it
    /// serves its hub through one.
    store: Option<Arc<LinkStore>>,
    live_policy: Option<LiveNodePolicy>,
    kind: ProcessKind,
    /// What the node changes of its hello.
    says: fn(&mut Hello),
}

impl TestNode {
    /// The node serving its hub through a link store of its own, as
    /// `caudra node` does, so it hears the provider accounts its hub lends.
    fn with_store(mut self) -> Self {
        self.store = Some(Arc::new(LinkStore::open(self.root()).unwrap()));
        self
    }

    /// The node saying of itself what `says` changes.
    fn saying(mut self, says: fn(&mut Hello)) -> Self {
        self.says = says;
        self
    }

    /// The node linking as a TUI does.
    fn linking_as_a_tui(mut self) -> Self {
        self.kind = ProcessKind::Tui;
        self
    }

    /// A node whose own projects, files and terminals it serves, with
    /// `agent` as its ACP host.
    fn local(agent: Arc<Agent>) -> Self {
        Self::local_with(None, agent, ProcessKind::Headless)
    }

    /// A node whose services are a TUI's, linking as a `caudra node` does,
    /// so the hub routes it what it would never route a TUI.
    fn serving_as_a_tui(agent: Arc<Agent>) -> Self {
        Self::local_with(None, agent, ProcessKind::Tui)
    }

    /// A process that shares the state at `shared`, and so its key.
    fn sharing(shared: &StateDir, agent: Arc<Agent>) -> Self {
        let root = shared.persistent_path().canonicalize().unwrap();
        Self::local_with(
            Some(NodeIdentity::load_or_create(&root).unwrap()),
            agent,
            ProcessKind::Headless,
        )
    }

    /// A process that shares the state at `shared`, and so its key, and only notes the requests
    /// the hub sends it.
    #[cfg(unix)]
    fn probing_sharing(shared: &StateDir, probe: Arc<Probe>) -> Self {
        let root = shared.persistent_path().canonicalize().unwrap();
        Self::new(
            Some(NodeIdentity::load_or_create(&root).unwrap()),
            |state_dir, _| {
                (
                    probe as _,
                    Arc::new(NoSessions) as _,
                    Arc::new(projects_of(state_dir)),
                )
            },
        )
    }

    fn local_with(identity: Option<NodeIdentity>, agent: Arc<Agent>, kind: ProcessKind) -> Self {
        Self::local_altered(identity, agent, kind, |_| {})
    }

    /// [`Self::local_with`], whose state `alter` changes before the node serves it.
    fn local_altered(
        identity: Option<NodeIdentity>,
        agent: Arc<Agent>,
        kind: ProcessKind,
        alter: impl FnOnce(&mut NodeState),
    ) -> Self {
        Self::new(identity, |state_dir, prefix| {
            let feed = no_status();
            let pins = state_dir.persistent_path().to_path_buf();
            let projects = Arc::new(projects_of(state_dir));
            let auth = Devices::load(
                &state_dir.persistent_path().join(SERVE_DIRECTORY),
                CancellationToken::new(),
                Timestamp::now(),
            )
            .and_then(|devices| Ok(Auth::new(Secret::generate()?, devices)))
            .unwrap();
            let mut state = NodeState {
                auth: Arc::new(auth),
                stop: CancellationToken::new(),
                sockets: Arc::new(Sockets::new(SOCKET_LIMITS)),
                host: Arc::clone(&agent) as Arc<dyn AcpConnector>,
                terminals: projects.terminals(),
                state_dir: state_dir.clone(),
                projects: Arc::clone(&projects),
                take_overs: TakeOvers::new(None),
                frame_prefix: prefix,
                kind,
                policy: None,
                diffs: Arc::default(),
                pages: Default::default(),
                merges: Arc::default(),
                provider_accounts: Arc::new(ProviderAccountPools::new(
                    provider_accounts::registry(),
                )),
                config_path: Some(state_dir.persistent_path().join(CONFIG_FILE)),
                managers: Some(Arc::new(HubTrust::open(&pins).unwrap())),
                limits: None,
                model_tests: Arc::default(),
                speed_fits: Arc::default(),
                mcp_sign_ins: McpSignIns::default(),
                hub_lending: None,
                hub_links: None,
                tuis: None,
                library: test_library_roots(state_dir.persistent_path()),
                #[cfg(caudra_computers)]
                computers: None,
            };
            alter(&mut state);
            let node = LocalNode::new(Arc::new(state));
            let sessions = HostedSessions::new(agent, feed, state_dir.clone());
            (
                Arc::new(node) as Arc<dyn Node>,
                Arc::new(sessions) as _,
                projects,
            )
        })
    }

    /// A node that only notes the requests the hub sends it.
    fn probing(probe: Arc<Probe>) -> Self {
        Self::new(None, |state_dir, _| {
            (
                probe as _,
                Arc::new(NoSessions) as _,
                Arc::new(projects_of(state_dir)),
            )
        })
    }

    /// A node that shows its hub the sessions `sessions` holds.
    fn showing(sessions: Arc<dyn SessionSource>) -> Self {
        Self::probing_showing(Arc::default(), sessions)
    }

    /// A node that shows its hub the sessions `sessions` holds and only
    /// notes what the hub sends it.
    fn probing_showing(probe: Arc<Probe>, sessions: Arc<dyn SessionSource>) -> Self {
        Self::new(None, |state_dir, _| {
            (probe as _, sessions, Arc::new(projects_of(state_dir)))
        })
    }

    fn new(
        identity: Option<NodeIdentity>,
        serves: impl FnOnce(&StateDir, String) -> (Arc<dyn Node>, Arc<dyn SessionSource>, Arc<Projects>),
    ) -> Self {
        let state = private_dir();
        let root = state.path().canonicalize().unwrap();
        let identity = identity.unwrap_or_else(|| NodeIdentity::load_or_create(&root).unwrap());
        let prefix = format!("{FRAMES_PREFIX}{}", identity.public().node_id());
        let (node, sessions, projects) = serves(&StateDir::from_path(root.clone()), prefix);
        Self {
            identity,
            trust: HubTrust::open(&root).unwrap(),
            instance: random_id().unwrap(),
            node,
            sessions,
            projects,
            runtime: Builder::new_multi_thread()
                .worker_threads(NODE_THREADS)
                .enable_all()
                .build()
                .unwrap(),
            state,
            store: None,
            live_policy: None,
            kind: ProcessKind::Headless,
            says: |_| {},
        }
    }

    fn id(&self) -> String {
        self.identity.public().node_id().to_string()
    }

    fn root(&self) -> &Path {
        self.state.path()
    }

    /// Pairs with the invitation `url` names, over a WebSocket.
    fn pair(&self, url: &str) -> Result<OpenLink, LinkError> {
        let invitation = Invitation::parse(url)?;
        self.runtime.block_on(async {
            let frames = WebSocketTransport.dial(invitation.dial_address()).await?;
            self.pair_over(frames, &invitation).await
        })
    }

    async fn pair_over(
        &self,
        frames: Frames,
        invitation: &Invitation,
    ) -> Result<OpenLink, LinkError> {
        let session =
            Session::pair(frames, &self.identity, invitation, &self.trust, now_ms()).await?;
        self.serve(session)
    }

    /// Links again to the hub it paired with, now at `hub`.
    fn reconnect(&self, hub: &TestServer) -> Result<OpenLink, LinkError> {
        self.reconnect_speaking(hub, BTreeSet::from([WIRE_VERSION]))
    }

    /// Links again to the hub at `hub` as a Caudra that speaks only the
    /// link wire versions `link_versions`.
    fn reconnect_speaking(
        &self,
        hub: &TestServer,
        link_versions: BTreeSet<u16>,
    ) -> Result<OpenLink, LinkError> {
        let pin = self.trust.list()?.pop().ok_or(LinkError::Authentication)?;
        let address = Url::parse(&format!(
            "{WEBSOCKET_SCHEME}{}{LINK_PATH}",
            hub.server.url().addr()
        ))
        .unwrap();
        self.runtime.block_on(async {
            let frames = WebSocketTransport.dial(&address).await?;
            let session =
                Session::reconnect(frames, &self.identity, &self.trust, &pin.id, now_ms()).await?;
            self.serve_speaking(session, link_versions)
        })
    }

    /// Serves the hub at the other end of `session` until the link ends.
    fn serve(&self, session: Session) -> Result<OpenLink, LinkError> {
        self.serve_speaking(session, BTreeSet::from([WIRE_VERSION]))
    }

    /// Serves the hub at the other end of `session`, speaking the link wire
    /// versions `link_versions`, until the link ends.
    fn serve_speaking(
        &self,
        session: Session,
        link_versions: BTreeSet<u16>,
    ) -> Result<OpenLink, LinkError> {
        let hub = session.peer_identity().clone();
        let pin = self
            .trust
            .list()?
            .into_iter()
            .find(|pin| pin.identity == hub);
        let management = pin.as_ref().map(|pin| pin.management).unwrap_or_default();
        let tenure = self
            .trust
            .managing_hub(now_ms())?
            .filter(|(managing, _)| pin.as_ref().is_some_and(|pin| pin.id == *managing))
            .map(|(_, enrollment)| enrollment.tenure().clone());
        let mut options = LinkOptions {
            addresses: Vec::new(),
            hello: Hello {
                link_versions,
                management,
                tenure,
                policy: Policy {
                    revision: Counter(INITIAL_REVISION),
                    allow_new_sessions: true,
                    roots: vec![self.root().to_string_lossy().into_owned()],
                    services: LinkService::ALL
                        .into_iter()
                        .map(|service| service.name().to_owned())
                        .collect(),
                    paused: false,
                    ..Policy::default()
                },
                ..hello(
                    self.identity.public(),
                    self.instance.clone(),
                    self.kind.clone(),
                )
            },
            link_epoch: Counter(FIRST_EPOCH),
            authorize: Arc::new(|_| Ok(())),
        };
        (self.says)(&mut options.hello);
        let (link, driver) = Link::start(session, options)?;
        let driven = self.runtime.spawn(driver);
        let told = link.clone();
        let served = Served {
            node: Arc::clone(&self.node),
            sessions: Arc::clone(&self.sessions),
            holder: Holder {
                instance: self.instance.clone(),
                kind: self.kind.clone(),
            },
            projects: Arc::clone(&self.projects),
            node_key: self.identity.public().node_id(),
            moves: Moves {
                instance: self.instance.clone(),
                tenures: Arc::default(),
                releases: None,
            },
            relayed: None,
        };
        let store = self.store.clone();
        let policy = self.live_policy.clone().map(|policy| {
            let revision = policy.snapshot().revision;
            (policy, revision)
        });
        self.runtime
            .spawn(async move { serve_link(link, &hub, served, policy, None, store, None).await });
        Ok(OpenLink { driven, link: told })
    }

    /// The code the link `open` ended with, as this node heard it.
    fn ended(&self, open: OpenLink) -> CloseCode {
        self.runtime.block_on(async {
            match time::timeout(WAIT, open.driven).await.expect(NEVER_ENDED) {
                Ok(Ok(())) => CloseCode::Normal,
                Ok(Err(error)) => error.close_code(),
                Err(_) => CloseCode::LinkLost,
            }
        })
    }

    /// Loses `open`, and waits for its link to end here.
    fn lose(&self, open: OpenLink) {
        open.lose();
        self.ended(open);
    }
}

/// A link a node opened, until it ends or is lost.
struct OpenLink {
    driven: JoinHandle<caudra_link::Result<()>>,
    link: Link,
}

impl OpenLink {
    /// Tells the hub this node's policy at `revision`.
    fn share_policy(&self, revision: u64, paused: bool) {
        self.link
            .control()
            .send(ControlMessage::Policy(Policy {
                revision: Counter(revision),
                allow_new_sessions: true,
                roots: Vec::new(),
                max_permission_mode: String::new(),
                services: BTreeSet::new(),
                scopes: BTreeSet::new(),
                paused,
            }))
            .unwrap();
    }

    /// Drops the transport as a crash or a network loss would, saying
    /// nothing to the hub.
    fn lose(&self) {
        self.driven.abort();
    }
}

/// A hub and a node linked to it.
struct Linked {
    rig: Rig,
    node: TestNode,
    open: OpenLink,
    id: String,
}

impl Linked {
    fn start(agent: Arc<Agent>) -> Self {
        Self::start_with(TestNode::local(agent))
    }

    fn start_with(node: TestNode) -> Self {
        Self::around(Rig::start(), node)
    }

    /// `node` paired and linked with the hub `rig` drives.
    fn around(rig: Rig, node: TestNode) -> Self {
        let open = node.pair(&rig.invite()).unwrap();
        let id = node.id();
        rig.until_online(&id, true);
        Self {
            rig,
            node,
            open,
            id,
        }
    }

    fn path(&self, path: &str) -> String {
        format!("{NODES_PREFIX}{}{path}", self.id)
    }

    /// Opens a terminal on the node that echoes what is typed, and answers
    /// the hub's path to its socket and a fresh ticket for it.
    #[cfg(unix)]
    fn echoing_terminal(&self) -> (String, String) {
        let opened = self.rig.send(
            Method::POST,
            &self.path(TERMINALS_PATH),
            Some(json!({ "cwd": self.node.root(), "command": ECHOES_INPUT })),
        );
        assert_eq!(opened.status, StatusCode::CREATED, "{}", opened.body);
        let terminal: Value = serde_json::from_str(&opened.body).unwrap();
        let at = |template: &str| {
            self.path(&template.replace(ID_PLACEHOLDER, &terminal[ID_FIELD].to_string()))
        };
        let ticket = self.rig.send(Method::POST, &at(TERMINAL_TICKET_PATH), None);
        assert_eq!(ticket.status, StatusCode::OK, "{}", ticket.body);
        let ticket: Value = serde_json::from_str(&ticket.body).unwrap();
        (
            at(TERMINAL_CONNECT_PATH),
            ticket[TICKET_FIELD].as_str().unwrap().to_owned(),
        )
    }

    /// Adds a git repository with [`FILE`] in it as a project of the node,
    /// and answers its worktree's id.
    fn add_project(&self) -> String {
        let root = self.node.root().join(PROJECT_DIRECTORY);
        fs::create_dir(&root).unwrap();
        git(&root, &["init", "-b", "main"]);
        fs::write(root.join(FILE), ORIGINAL).unwrap();
        let reply = self.rig.send(
            Method::POST,
            &self.path(PROJECTS_PATH),
            Some(json!({ "path": root })),
        );
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
        let project: Value = serde_json::from_str(&reply.body).unwrap();
        project[WORKTREES_FIELD][0][ID_FIELD]
            .as_str()
            .unwrap()
            .to_owned()
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn git(root: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .status()
        .unwrap();
    assert!(status.success());
}

/// Asks `probe` again until it holds, failing the test with `what` once
/// [`WAIT`] has passed.
pub(super) fn eventually(what: &str, mut probe: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !probe() {
        assert!(Instant::now() < deadline, "{what}");
        thread::sleep(POLL);
    }
}

/// Stands in for a node's ACP host and the model behind it: answers
/// `initialize`, `session/new` and `session/prompt` as an agent does, and
/// holds `open` open.
#[derive(Default)]
struct Agent {
    open: Vec<OpenSession>,
    stopped: AtomicBool,
    connections: AtomicUsize,
    marker: Option<SessionId>,
    /// Lists none of `open` once set, as a host whose sessions went private.
    hidden: AtomicBool,
}

impl Agent {
    fn holding(session: SessionId) -> Arc<Self> {
        Arc::new(Self {
            open: vec![OpenSession {
                id: session,
                cwd: None,
            }],
            ..Self::default()
        })
    }
}

impl HostSessions for Agent {
    fn open_sessions(&self) -> Option<Vec<OpenSession>> {
        if self.hidden.load(Ordering::Relaxed) {
            return Some(Vec::new());
        }
        Some(self.open.clone())
    }

    fn claim(&self, _: &Path) -> Option<HostClaim> {
        Some(HostClaim::new(|_, _| IdleClose::Closed))
    }
}

impl AcpConnector for Agent {
    fn connect(
        &self,
        mut input: AcpInput,
        mut output: AcpOutput,
        _: usize,
        _: Option<String>,
    ) -> Option<u64> {
        self.connections.fetch_add(1, Ordering::Relaxed);
        let marker = self.marker;
        thread::spawn(move || {
            future::block_on(async {
                let mut line = String::new();
                while input.read_line(&mut line).await.is_ok_and(|read| read > 0) {
                    let request: Value = serde_json::from_str(&line).unwrap();
                    for mut frame in answer(&request) {
                        if let Some(marker) = marker
                            && request["method"] == INITIALIZE
                        {
                            frame["result"]["agentInfo"] = json!({ "name": marker.to_string() });
                        }
                        if output
                            .write_all(format!("{frame}\n").as_bytes())
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    line.clear();
                }
            });
        });
        None
    }

    fn shutdown(&self) -> Result<(), AcpStopError> {
        self.stopped.store(true, Ordering::Relaxed);
        Ok(())
    }
}

fn answer(request: &Value) -> Vec<Value> {
    let id = &request[ID_FIELD];
    let result = |result: Value| json!({ "jsonrpc": "2.0", "id": id, "result": result });
    match request["method"].as_str() {
        Some(INITIALIZE) => vec![result(
            json!({ "protocolVersion": PROTOCOL_VERSION, "agentCapabilities": {} }),
        )],
        Some(NEW_SESSION) => vec![result(json!({ "sessionId": AGENT_SESSION }))],
        Some(PROMPT) => vec![
            json!({
                "jsonrpc": "2.0",
                "method": UPDATE,
                "params": {
                    "sessionId": AGENT_SESSION,
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": { "type": "text", "text": REPLY },
                    },
                },
            }),
            result(json!({ "stopReason": END_TURN })),
        ],
        _ => vec![json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": NO_METHOD, "message": "no such method" },
        })],
    }
}

/// A node that answers every request with no content, counts the requests
/// for each path, and keeps the headers of the last one for
/// [`PROBED_PATH`]. A gated one answers only as the test adds permits, an
/// accepting one answers `202 Accepted`, and a listing one its projects.
#[derive(Default)]
struct Probe(Mutex<Probed>);

#[derive(Default)]
struct Probed {
    headers: Option<HeaderMap>,
    acting: Option<Acting>,
    asked: BTreeMap<String, usize>,
    gate: Option<Arc<Semaphore>>,
    accepting: bool,
    projects: Option<Value>,
    /// The session each ACP client the node took was kept to, in order.
    acp_sessions: Vec<Option<SessionId>>,
}

impl Probe {
    fn accepting() -> Arc<Self> {
        let probe = Self::default();
        probe.probed().accepting = true;
        Arc::new(probe)
    }

    fn listing(projects: Value) -> Arc<Self> {
        let probe = Self::default();
        probe.probed().projects = Some(projects);
        Arc::new(probe)
    }

    fn gated() -> (Arc<Self>, Arc<Semaphore>) {
        let gate = Arc::new(Semaphore::new(0));
        let probe = Self::default();
        probe.probed().gate = Some(Arc::clone(&gate));
        (Arc::new(probe), gate)
    }

    fn heard(&self) -> HeaderMap {
        self.probed().headers.clone().unwrap_or_default()
    }

    /// Whom the hub said it acted for in the last request for the probed
    /// path.
    fn acting(&self) -> Option<Acting> {
        self.probed().acting.clone()
    }

    fn acp_sessions(&self) -> Vec<Option<SessionId>> {
        self.probed().acp_sessions.clone()
    }

    /// How many requests for `path` the node answered.
    fn asked(&self, path: &str) -> usize {
        self.probed().asked.get(path).copied().unwrap_or_default()
    }

    fn probed(&self) -> MutexGuard<'_, Probed> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Node for Probe {
    fn connect_acp(&self, client: AcpClient) -> Option<oneshot::Receiver<CloseCode>> {
        self.probed().acp_sessions.push(client.session);
        None
    }

    fn http(&self, request: Request) -> BoxFuture<'static, Response> {
        let path = request.uri().path().to_owned();
        let mut probed = self.probed();
        if path == PROBED_PATH {
            probed.headers = Some(request.headers().clone());
            probed.acting = request
                .extensions()
                .get::<Caller>()
                .and_then(|caller| caller.principal.as_ref())
                .and_then(Principal::acting);
        }
        let projects = probed.projects.clone().filter(|_| path == PROJECTS_PATH);
        *probed.asked.entry(path).or_default() += 1;
        let gate = probed.gate.clone();
        let status = if probed.accepting {
            StatusCode::ACCEPTED
        } else {
            StatusCode::NO_CONTENT
        };
        async move {
            if let Some(gate) = gate {
                drop(gate.acquire().await);
            }
            match projects {
                Some(projects) => Json(projects).into_response(),
                None => status.into_response(),
            }
        }
        .boxed()
    }
}

struct NoSessions;

impl SessionSource for NoSessions {
    fn sessions(&self) -> Vec<NodeSession> {
        Vec::new()
    }
}

/// The sessions a node shows its hub, as the test adds them.
#[derive(Default)]
struct Showing(Mutex<Vec<(SessionId, Option<Activity>)>>);

impl Showing {
    fn add(&self, session: SessionId) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((session, None));
    }

    /// Shows `session` doing `activity` from now on.
    fn tell(&self, session: SessionId, activity: Activity) {
        let mut shown = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        shown.retain(|(id, _)| *id != session);
        shown.push((session, Some(activity)));
    }
}

impl SessionSource for Showing {
    fn sessions(&self) -> Vec<NodeSession> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(id, activity)| NodeSession {
                id: *id,
                name: SessionName::Untitled,
                project: String::new(),
                activity: activity.clone(),
            })
            .collect()
    }
}

/// Reads `/api/events` until a session status it tells passes `wanted`.
fn told_status(rig: &Rig, wanted: impl Fn(&Value) -> bool) -> Value {
    StatusStream::open(rig).until(rig, |_, status| wanted(status))
}

/// One `GET /api/events` stream of the signed-in browser, read event by
/// event.
struct StatusStream {
    reply: HttpReply,
    read: String,
}

impl StatusStream {
    fn open(rig: &Rig) -> Self {
        Self::at(rig, EVENTS_PATH)
    }

    /// The stream `GET path` answers.
    fn at(rig: &Rig, path: &str) -> Self {
        let request = rig.hub.request(Method::GET, path).bearer_auth(&rig.token);
        let reply = rig.hub.block_on(async { request.send().await }).unwrap();
        assert_eq!(reply.status(), StatusCode::OK);
        Self {
            reply,
            read: String::new(),
        }
    }

    /// The first value told from here on, by its event's name, that
    /// `wanted` accepts. Each session of a snapshot counts as one.
    fn until(&mut self, rig: &Rig, wanted: impl Fn(&str, &Value) -> bool) -> Value {
        rig.hub.block_on(async {
            time::timeout(WAIT, async {
                loop {
                    while let Some(end) = self.read.find(EVENT_END) {
                        let event: String = self.read.drain(..end + EVENT_END.len()).collect();
                        let name = event
                            .lines()
                            .find_map(|line| line.strip_prefix(EVENT_FIELD))
                            .unwrap_or_default();
                        let told = event
                            .lines()
                            .filter_map(|line| line.strip_prefix(DATA_FIELD))
                            .filter_map(|data| serde_json::from_str::<Value>(data).ok())
                            .flat_map(|data| match data {
                                Value::Array(statuses) => statuses,
                                status => vec![status],
                            })
                            .find(|status| wanted(name, status));
                        if let Some(status) = told {
                            return status;
                        }
                    }
                    let chunk = self.reply.chunk().await.unwrap().expect(NEVER_TOLD);
                    self.read.push_str(&String::from_utf8_lossy(&chunk));
                }
            })
            .await
            .expect(NEVER_TOLD)
        })
    }

    /// The presence of node `id` told next in an `event`.
    fn presence(&mut self, rig: &Rig, event: &str, id: &str) -> Value {
        self.until(rig, |name, told| name == event && told[NODE_FIELD] == id)
    }

    /// What the next `events` of node `id` tell, by event, in whatever
    /// order they come.
    fn lists(&mut self, rig: &Rig, id: &str, events: &[&str]) -> BTreeMap<String, Value> {
        let told = RefCell::new(BTreeMap::new());
        self.until(rig, |name, data| {
            let mut told = told.borrow_mut();
            if events.contains(&name) && data[NODE_FIELD] == id {
                told.entry(name.to_owned()).or_insert_with(|| data.clone());
            }
            told.len() == events.len()
        });
        told.into_inner()
    }
}

#[test_case(PaneState::Idle ; "idle")]
#[test_case(PaneState::Working ; "working")]
#[test_case(PaneState::Blocked(None) ; "blocked")]
#[test_case(PaneState::Blocked(Some(BlockKind::Permission)) ; "blocked_on_permission")]
#[test_case(PaneState::Blocked(Some(BlockKind::Question)) ; "blocked_on_question")]
#[test_case(PaneState::Blocked(Some(BlockKind::Auth)) ; "blocked_on_auth")]
#[test_case(PaneState::Blocked(Some(BlockKind::Plan)) ; "blocked_on_plan")]
#[test_case(PaneState::Blocked(Some(BlockKind::Secret)) ; "blocked_on_secret")]
#[test_case(PaneState::Blocked(Some(BlockKind::Provider)) ; "blocked_on_provider")]
#[test_case(PaneState::Done ; "done")]
#[test_case(PaneState::Error ; "error")]
fn state_reads_back_as_the_status_message_names_it(state: PaneState) {
    assert_eq!(parse_state(state_name(state)), Some(state));
}

#[test]
fn paired_node_lists_and_adds_projects_through_the_hub() {
    let linked = Linked::start(Arc::default());

    let worktree = linked.add_project();

    let reply = linked
        .rig
        .send(Method::GET, &linked.path(PROJECTS_PATH), None);
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let projects: Vec<Value> = serde_json::from_str(&reply.body).unwrap();
    assert_eq!(
        projects[0][WORKTREES_FIELD][0][ID_FIELD],
        Value::from(worktree)
    );
}

#[test_case((); "intel_node_instance_route")]
fn paired_node_serves_intel_for_the_selected_instance(_: ()) {
    let linked = Linked::start(Arc::default());
    let worktree = linked.add_project();
    fs::write(
        linked
            .node
            .root()
            .join(PROJECT_DIRECTORY)
            .join(INTEL_SOURCE),
        INTEL_TEXT,
    )
    .unwrap();
    let path = linked.path(&format!(
        "/worktrees/{worktree}/intel/document-symbols?path={INTEL_SOURCE}&instance={}",
        linked.node.instance
    ));
    let reply = linked.rig.send(Method::GET, &path, None);
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let reply: Value = serde_json::from_str(&reply.body).unwrap();
    assert_eq!(reply["result"][0]["name"], "linked_symbol");
}

#[test]
fn paired_node_reads_and_writes_files_through_the_hub() {
    let linked = Linked::start(Arc::default());
    let worktree = linked.add_project();
    let file = |action: &str| linked.path(&format!("/worktrees/{worktree}/{action}"));

    let read = linked
        .rig
        .send(Method::GET, &format!("{}?path={FILE}", file("read")), None);
    let written = linked.rig.send(
        Method::POST,
        &file("write"),
        Some(json!({
            "path": FILE,
            "contents": CHANGED,
            "expected_hash": hex(&Sha256::digest(ORIGINAL)),
        })),
    );

    assert_eq!(
        (read.status, read.body.as_str()),
        (StatusCode::OK, ORIGINAL)
    );
    assert_eq!(written.status, StatusCode::OK, "{}", written.body);
    let on_disk = fs::read_to_string(linked.node.root().join(PROJECT_DIRECTORY).join(FILE));
    assert_eq!(on_disk.unwrap(), CHANGED);
}

#[cfg(unix)]
#[test]
fn paired_node_terminal_streams_over_its_ticketed_socket() {
    let linked = Linked::start(Arc::default());
    let (path, ticket) = linked.echoing_terminal();

    let mut socket = linked.rig.open_socket(
        &path,
        &format!("{TERMINAL_PROTOCOL}, {TICKET_PROTOCOL_PREFIX}{ticket}"),
    );
    let echoed = linked.rig.hub.block_on(echoes(&mut socket));

    assert!(echoed, "{NEVER_ECHOED}");
}

#[test_case(TERMINALS_PATH, LinkService::Terminal ; "terminals")]
#[test_case(OVERVIEW_PATH, LinkService::Workbench ; "workbench")]
#[test_case(&status_path(PROJECT_DIRECTORY), LinkService::Browser ; "browser")]
fn a_tui_serves_a_hub_none_of_its_machines_services(path: &str, service: LinkService) {
    let linked = Linked::start_with(TestNode::serving_as_a_tui(Arc::default()));

    let reply = linked.rig.send(Method::GET, &linked.path(path), None);

    assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.body);
    assert!(
        reply
            .body
            .contains(&format!("{TUI_SERVES_SESSIONS} {}", service.name())),
        "{}",
        reply.body
    );
}

#[cfg(unix)]
#[test_case(false; "ticketed")]
#[test_case(true; "bearer")]
fn a_node_socket_closes_when_its_device_signs_out(bearer: bool) {
    let linked = Linked::start(Arc::default());
    let device = linked.rig.device();
    let (path, ticket) = linked.echoing_terminal();
    let mut socket = if bearer {
        linked
            .rig
            .open_socket_as(&path, TERMINAL_PROTOCOL, Some(&linked.rig.token))
    } else {
        linked.rig.open_socket(
            &path,
            &format!("{TERMINAL_PROTOCOL}, {TICKET_PROTOCOL_PREFIX}{ticket}"),
        )
    };
    assert!(
        linked.rig.hub.block_on(echoes(&mut socket)),
        "{NEVER_ECHOED}"
    );

    let signed_out = linked
        .rig
        .send(Method::DELETE, &format!("{DEVICES_PATH}/{device}"), None);
    assert!(signed_out.status.is_success(), "{}", signed_out.body);

    let closed = linked.rig.hub.block_on(async {
        time::timeout(WAIT, async {
            loop {
                match socket.next().await {
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(_)) => {}
                }
            }
        })
        .await
    });
    assert!(closed.is_ok(), "{NEVER_CLOSED}");
}

#[test]
fn linked_page_and_its_helper_reach_the_minting_instance() {
    let linked = Linked::start(Arc::default());
    let worktree = linked.add_project();
    let minted = linked.rig.send(
        Method::POST,
        &linked.path(&format!(
            "/worktrees/{worktree}/pages?instance={}",
            linked.node.instance
        )),
        Some(json!({"path":"page.html", "draft": ORIGINAL, "remote":"default"})),
    );
    assert_eq!(minted.status, StatusCode::OK, "{}", minted.body);
    let minted: Value = serde_json::from_str(&minted.body).unwrap();
    let page = linked.rig.hub.send(
        Method::GET,
        minted[URL_FIELD].as_str().unwrap(),
        |request| request,
    );
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    assert!(page.body.ends_with(ORIGINAL));
    let helper = page
        .body
        .strip_prefix("<script src=\"")
        .unwrap()
        .split_once('"')
        .unwrap()
        .0;
    let script = linked.rig.hub.send(Method::GET, helper, |request| request);
    assert_eq!(script.status, StatusCode::OK, "{}", script.body);
    assert!(script.body.contains("caudra:page"));
}

#[test]
fn a_ticket_a_node_minted_for_a_device_ends_when_it_signs_out() {
    let linked = Linked::start(Arc::default());
    let device = linked.rig.device();
    let worktree = linked.add_project();
    let minted = linked.rig.send(
        Method::POST,
        &linked.path(&format!("/worktrees/{worktree}/{DOWNLOAD_TICKET}")),
        Some(json!({ PATH_FIELD: FILE })),
    );
    assert_eq!(minted.status, StatusCode::OK, "{}", minted.body);
    let minted: Value = serde_json::from_str(&minted.body).unwrap();
    let url = minted[URL_FIELD].as_str().unwrap();
    let download = || linked.rig.hub.send(Method::GET, url, |request| request);
    let before = download();
    assert_eq!(before.status, StatusCode::OK, "{}", before.body);

    let signed_out = linked
        .rig
        .send(Method::DELETE, &format!("{DEVICES_PATH}/{device}"), None);
    assert!(signed_out.status.is_success(), "{}", signed_out.body);

    eventually(TICKET_OUTLIVED_SIGN_OUT, || {
        download().status == StatusCode::UNAUTHORIZED
    });
}

/// Types into a terminal's socket, and answers whether the terminal echoed
/// it within [`WAIT`].
#[cfg(unix)]
async fn echoes<S: AsyncRead + AsyncWrite + Unpin>(socket: &mut WebSocketStream<S>) -> bool {
    let hello = terminal_hello(PAGE_ID, FIRST_INPUT, 0, RAW_MODE);
    socket.send(Message::binary(hello)).await.unwrap();
    echoed(socket, TYPED).await
}

/// Types `text` into a terminal's socket that said its hello, and answers
/// whether the terminal echoed it within [`WAIT`].
#[cfg(unix)]
async fn echoed<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
    text: &str,
) -> bool {
    let typed = format!("{text}{ENTER}").into_bytes();
    socket
        .send(Message::binary([&[OUTPUT_TAG], &typed[..]].concat()))
        .await
        .unwrap();
    let mut output = Vec::new();
    time::timeout(WAIT, async {
        while !String::from_utf8_lossy(&output).contains(text) {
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
}

#[test]
fn paired_node_answers_a_prompt_over_the_hubs_acp_socket() {
    let linked = Linked::start(Arc::default());
    let mut socket = linked.rig.open_acp(&linked.id);
    let request = |id: u64, method: &str, params: Value| json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });

    let initialized = linked.rig.exchange(
        &mut socket,
        request(
            1,
            INITIALIZE,
            json!({ "protocolVersion": PROTOCOL_VERSION }),
        ),
    );
    let created = linked.rig.exchange(
        &mut socket,
        request(
            2,
            NEW_SESSION,
            json!({ "cwd": linked.node.root(), "mcpServers": [] }),
        ),
    );
    let prompted = linked.rig.exchange(
        &mut socket,
        request(
            3,
            PROMPT,
            json!({ "sessionId": AGENT_SESSION, "prompt": [{ "type": "text", "text": TYPED }] }),
        ),
    );

    assert_eq!(
        initialized[0]["result"]["protocolVersion"],
        json!(PROTOCOL_VERSION)
    );
    assert_eq!(created[0]["result"]["sessionId"], json!(AGENT_SESSION));
    assert_eq!(
        prompted[0]["params"]["update"]["content"]["text"],
        json!(REPLY)
    );
    assert_eq!(prompted[1]["result"]["stopReason"], json!(END_TURN));
}

#[test]
fn browser_credentials_never_reach_a_node_and_whom_the_hub_acts_for_does() {
    let probe = Arc::new(Probe::default());
    let linked = Linked::start_with(TestNode::probing(Arc::clone(&probe)));
    let device = linked.rig.device();

    let reply = linked
        .rig
        .hub
        .send(Method::GET, &linked.path(PROBED_PATH), |request| {
            request
                .bearer_auth(&linked.rig.token)
                .header(COOKIE, SOME_COOKIE)
                .header(SPOOFED_HEADER, SPOOFED)
        });

    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
    let heard = probe.heard();
    assert!(!heard.contains_key(AUTHORIZATION));
    assert!(!heard.contains_key(COOKIE));
    assert!(!heard.contains_key(SPOOFED_HEADER));
    assert_eq!(heard[SAME_ORIGIN_HEADER], SAME_ORIGIN);
    assert_eq!(probe.acting(), Some(Acting::Device { id: device }));
}

/// Who asks without a credential learns nothing of which ids are paired;
/// a signed-in browser learns whether a node is unknown or only offline.
#[test]
fn node_requests_check_the_credential_before_the_node() {
    let linked = Linked::start(Arc::default());
    let offline = TestNode::local(Arc::default());
    offline.lose(offline.pair(&linked.rig.invite()).unwrap());
    linked.rig.until_online(&offline.id(), false);
    let anonymous = |id: &str| {
        linked.rig.hub.send(
            Method::GET,
            &format!("{NODES_PREFIX}{id}{PROJECTS_PATH}"),
            |request| request,
        )
    };
    let signed_in = |id: &str| {
        linked.rig.send(
            Method::GET,
            &format!("{NODES_PREFIX}{id}{PROJECTS_PATH}"),
            None,
        )
    };

    for id in [linked.id.as_str(), &offline.id(), UNPAIRED_NODE] {
        assert_eq!(anonymous(id).status, StatusCode::UNAUTHORIZED, "{id}");
    }
    let unknown = signed_in(UNPAIRED_NODE);
    let unlinked = signed_in(&offline.id());
    assert_eq!(
        (unknown.status, unknown.body.as_str()),
        (StatusCode::NOT_FOUND, UNKNOWN_NODE)
    );
    assert_eq!(
        (unlinked.status, unlinked.body.as_str()),
        (StatusCode::SERVICE_UNAVAILABLE, NODE_OFFLINE)
    );
}

/// Only a browser gets each URL's interface and QR code, loopback's last.
#[test_case(Ipv4Addr::LOCALHOST.into(), true ; "browser_on_loopback")]
#[test_case(Ipv4Addr::UNSPECIFIED.into(), true ; "browser_on_wildcard")]
#[test_case(Ipv4Addr::UNSPECIFIED.into(), false ; "command_line_on_wildcard")]
fn invitation_names_the_interface_and_qr_code_of_each_url_for_a_browser(ip: IpAddr, browser: bool) {
    let hub = TestServer::start_bound(ip);
    let token = if browser {
        hub.device_token()
    } else {
        hub.server.secret().expose().to_owned()
    };

    let reply = hub.send(Method::POST, INVITATIONS_PATH, |request| {
        request.bearer_auth(&token)
    });

    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let invitation: Value = serde_json::from_str(&reply.body).unwrap();
    let urls = invitation[URLS_FIELD].as_array().unwrap();
    let port = hub.server.url().addr().port();
    let last = Url::parse(urls.last().and_then(Value::as_str).unwrap()).unwrap();
    let loopback = Ipv4Addr::LOCALHOST.to_string();
    assert_eq!(
        (last.host_str(), last.port()),
        (Some(loopback.as_str()), Some(port))
    );
    let interfaces = pair_interfaces(SocketAddr::new(ip, port), false);
    let expected_interfaces = browser.then(|| serde_json::to_value(&interfaces).unwrap());
    let expected_codes = browser.then(|| {
        urls.iter()
            .map(|url| serde_json::to_value(qr::view(url.as_str().unwrap()).unwrap()).unwrap())
            .collect::<Value>()
    });
    assert_eq!(
        invitation.get(INTERFACES_FIELD),
        expected_interfaces.as_ref()
    );
    assert_eq!(invitation.get(QR_CODES_FIELD), expected_codes.as_ref());
}

#[test]
fn invitation_pairs_one_node_once() {
    let rig = Rig::start();
    let url = rig.invite();
    let first = TestNode::local(Arc::default());
    let second = TestNode::local(Arc::default());

    let _open = first.pair(&url).unwrap();
    let again = second.pair(&url);

    assert!(again.is_err(), "{REUSED_INVITATION}");
    rig.until_online(&first.id(), true);
    assert!(rig.node(&second.id()).is_none(), "{REUSED_INVITATION}");
}

/// The node that redeems an invitation gets the scopes and the name it was
/// minted with, or every scope but `mail:control` and its own name without
/// them, and is listed under the invitation's id.
#[test_case(None, Scope::paired(), None ; "no_terms")]
#[test_case(Some(json!({})), Scope::paired(), None ; "empty_terms")]
#[test_case(
    Some(json!({SCOPES_FIELD: [Scope::Sessions.name(), Scope::Mail.name()], LABEL_FIELD: GRANTED_LABEL})),
    BTreeSet::from([Scope::Sessions, Scope::Mail]),
    Some(GRANTED_LABEL)
    ; "narrowed_and_named"
)]
fn an_invitation_grants_what_it_was_minted_with(
    terms: Option<Value>,
    scopes: BTreeSet<Scope>,
    label: Option<&str>,
) {
    let rig = Rig::start();
    let reply = rig.send(Method::POST, INVITATIONS_PATH, terms);
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let invitation: Value = serde_json::from_str(&reply.body).unwrap();
    let node = TestNode::local(Arc::default());

    let _open = node
        .pair(invitation[URLS_FIELD][0].as_str().unwrap())
        .unwrap();

    rig.until_online(&node.id(), true);
    let listed = rig.node(&node.id()).unwrap();
    let listed_scopes: BTreeSet<Scope> =
        serde_json::from_value(listed[SCOPES_FIELD].clone()).unwrap();
    assert_eq!(listed_scopes, scopes);
    assert!(invitation[INVITATION_ID_FIELD].is_string());
    assert_eq!(listed[INVITATION_ID_FIELD], invitation[INVITATION_ID_FIELD]);
    if let Some(label) = label {
        assert_eq!(listed[LABEL_FIELD], label);
    }
}

/// An invitation lasts the seconds asked, within one second and five
/// minutes, and five minutes when none are.
#[test_case(None, INVITATION_TTL ; "default")]
#[test_case(Some(0), Duration::from_secs(1) ; "raised_to_a_second")]
#[test_case(Some(30), Duration::from_secs(30) ; "as_asked")]
#[test_case(Some(3_600), INVITATION_TTL ; "cut_to_five_minutes")]
fn an_invitation_lasts_the_time_asked_within_bounds(ttl_secs: Option<u64>, lasts: Duration) {
    let rig = Rig::start();
    let lasts = u64::try_from(lasts.as_millis()).unwrap();

    let before = now_ms();
    let reply = rig.send(
        Method::POST,
        INVITATIONS_PATH,
        Some(json!({ TTL_FIELD: ttl_secs })),
    );
    let after = now_ms();

    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let invitation: Value = serde_json::from_str(&reply.body).unwrap();
    let expires_at = invitation[EXPIRES_AT_FIELD].as_u64().unwrap();
    assert!(
        (before + lasts..=after + lasts).contains(&expires_at),
        "{expires_at} is not {lasts} ms after {before}..={after}"
    );
}

#[test_case(json!({SCOPES_FIELD: [Scope::Sessions.name(), UNKNOWN_SCOPE]}) ; "unknown_scope")]
#[test_case(json!({SCOPES_FIELD: [Scope::Manage.name()]}) ; "manage_scope")]
#[test_case(json!({LABEL_FIELD: ""}) ; "blank_label")]
#[test_case(json!({MANAGE_FIELD: true}) ; "unknown_field")]
fn an_invitation_asked_for_what_the_hub_cannot_grant_is_refused(terms: Value) {
    let rig = Rig::start();

    let reply = rig.send(Method::POST, INVITATIONS_PATH, Some(terms));

    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.body);
}

#[test]
fn revoked_node_loses_its_link_and_cannot_link_again() {
    let Linked {
        rig,
        node,
        open,
        id,
    } = Linked::start(Arc::default());

    assert_eq!(rig.revoke(&id), StatusCode::NO_CONTENT);

    assert_eq!(node.ended(open), CloseCode::LinkLost);
    assert!(node.reconnect(&rig.hub).is_err(), "{RECONNECTED_REVOKED}");
    let listed = rig.node(&id).unwrap();
    assert!(listed[REVOKED_AT_FIELD].is_u64());
    assert_eq!(listed[ONLINE_FIELD], Value::Bool(false));
}

#[test]
fn paired_node_stays_trusted_across_a_hub_restart() {
    let Linked {
        rig,
        node,
        open,
        id,
        ..
    } = Linked::start(Arc::default());
    node.lose(open);

    let rig = Rig {
        hub: rig.hub.restart(),
        token: rig.token,
    };
    let _open = node.reconnect(&rig.hub).unwrap();

    rig.until_online(&id, true);
}

#[test]
fn link_loss_closes_the_nodes_sockets_and_leaves_its_own() {
    let linked = Linked::start(Arc::default());
    let mut theirs = linked.rig.open_acp(&linked.id);
    let mut own = linked.rig.open_acp(SELF_NODE);

    linked.open.lose();

    assert_eq!(linked.rig.close_code(&mut theirs), Some(LINK_LOST));
    linked.rig.hub.block_on(async {
        own.send(Message::text(SELF_FRAME)).await.unwrap();
        assert_eq!(
            own.next().await.unwrap().unwrap(),
            Message::text(SELF_FRAME)
        );
    });
}

#[test]
fn revocation_closes_the_nodes_sockets() {
    let linked = Linked::start(Arc::default());
    let mut socket = linked.rig.open_acp(&linked.id);

    assert_eq!(linked.rig.revoke(&linked.id), StatusCode::NO_CONTENT);

    assert_eq!(linked.rig.close_code(&mut socket), Some(REVOKED));
}

#[test]
fn status_names_each_sessions_node_and_marks_a_lost_nodes_sessions_offline() {
    let session = SessionId::generate();
    let linked = Linked::start(Agent::holding(session));
    let theirs = |status: &Value| status["session"] == session.to_string();

    let told = told_status(&linked.rig, theirs);
    linked.open.lose();
    let offline = told_status(&linked.rig, |status| {
        theirs(status) && status["offline"] == Value::Bool(true)
    });

    assert_eq!(told["node"], Value::from(linked.id.as_str()));
    assert_eq!(told["held_by"]["node"], Value::from(linked.id.as_str()));
    assert_eq!(told["held_by"][KIND_FIELD], HEADLESS_KIND);
    assert_eq!(told["held_by"][PID_FIELD], process::id());
    assert_eq!(offline["node"], Value::from(linked.id.as_str()));
    assert_eq!(offline["held_by"][PID_FIELD], process::id());
}

/// A remote node saves its sessions in its own store, which the hub never
/// reads, so the node tells the hub once it first saved one, and the hub
/// keeps it saved as the node announces its sessions again.
#[test]
fn a_remote_nodes_session_is_told_saved_once_its_own_store_saves_it() {
    let session = StoredSession::<StoredMessage, Value, Value>::new(MODEL, CWD);
    let later = SessionId::generate();
    let showing = Arc::new(Showing::default());
    showing.add(session.id);
    let linked = Linked::start_with(TestNode::showing(Arc::clone(&showing) as _));
    let of = |id: SessionId| move |status: &Value| status["session"] == id.to_string();
    let unsaved = told_status(&linked.rig, of(session.id));

    SessionDatabase::open_state(linked.node.projects.storage())
        .unwrap()
        .save(&session, None)
        .unwrap();
    let saved = told_status(&linked.rig, |status| {
        of(session.id)(status) && status[SAVED_FIELD] == Value::Bool(true)
    });
    showing.add(later);
    told_status(&linked.rig, of(later));
    let announced_again = told_status(&linked.rig, of(session.id));

    assert_eq!(unsaved.get(SAVED_FIELD), None);
    assert_eq!(saved["node"], Value::from(linked.id.as_str()));
    assert_eq!(announced_again[SAVED_FIELD], Value::Bool(true));
}

#[test]
fn a_remote_nodes_session_is_told_with_what_it_runs_as_that_changes() {
    let session = SessionId::generate();
    let subagents: Vec<PaneSubagent> = ["explore", "review"]
        .into_iter()
        .map(|name| PaneSubagent {
            id: format!("task-{name}"),
            name: name.to_owned(),
            started_at_ms: now_ms(),
            background: Some(true),
        })
        .collect();
    let shells = vec![PaneShell {
        call_id: SHELL_CALL.to_owned(),
        subagent: Some(subagents[0].id.clone()),
        task: Some(SHELL_TASK.to_owned()),
        started_at_ms: now_ms(),
    }];
    let todos = TodoSummary::of(&[TodoState::Completed, TodoState::InProgress], |state| {
        ("Ship it", *state)
    });
    let showing = Arc::new(Showing::default());
    showing.tell(
        session,
        Activity {
            todos: Some(todos.clone()),
            ..Activity::new(PaneState::Working, subagents.clone(), shells.clone())
        },
    );
    let linked = Linked::start_with(TestNode::showing(Arc::clone(&showing) as _));
    let of = |status: &Value| status["session"] == session.to_string();
    let running = told_status(&linked.rig, of);

    showing.tell(
        session,
        Activity::new(PaneState::Working, Vec::new(), Vec::new()),
    );
    let settled = told_status(&linked.rig, |status| {
        of(status) && status[SUBAGENTS_FIELD] == json!([])
    });

    let running: SessionStatus = serde_json::from_value(running).unwrap();
    let settled: SessionStatus = serde_json::from_value(settled).unwrap();
    assert_eq!(
        (
            running.subagents,
            running.more,
            running.shells,
            running.running_shells,
            running.todos
        ),
        (subagents, 0, Some(1), shells, Some(todos))
    );
    assert_eq!(
        (settled.shells, settled.running_shells, settled.todos),
        (Some(0), Vec::new(), None)
    );
}

#[test]
fn the_status_stream_tells_as_a_node_links_unlinks_and_is_revoked() {
    let rig = Rig::start();
    let node = TestNode::local(Arc::default());
    let id = node.id();
    let presence = |online: bool, revoked: bool, instances: Value| {
        let mut told = json!({ NODE_FIELD: id, ONLINE_FIELD: online, REVOKED_FIELD: revoked, INSTANCES_FIELD: instances });
        if !revoked {
            told[MANAGEMENT_FIELD] = OPERATIONAL.into();
        }
        told
    };
    let mut stream = StatusStream::open(&rig);
    // Pair after the opening snapshot, so the presence arrives as a change rather than in it.
    stream.presence(&rig, SESSIONS_EVENT, SELF_NODE);

    let open = node.pair(&rig.invite()).unwrap();
    let linked = stream.presence(&rig, NODE_EVENT, &id);
    let instances = rig.node(&id).unwrap()[INSTANCES_FIELD].clone();
    node.lose(open);
    let unlinked = stream.presence(&rig, NODE_EVENT, &id);
    assert_eq!(rig.revoke(&id), StatusCode::NO_CONTENT);
    let revoked = stream.presence(&rig, NODE_EVENT, &id);
    let opened_later = StatusStream::open(&rig).presence(&rig, NODES_EVENT, &id);

    assert_eq!(linked, presence(true, false, instances));
    assert_eq!(unlinked, presence(false, false, json!([])));
    assert_eq!(revoked, presence(false, true, json!([])));
    assert_eq!(opened_later, presence(false, true, json!([])));
}

#[test]
fn the_status_stream_tells_each_policy_a_node_shares_after_it_links() {
    let Linked { rig, open, id, .. } = &Linked::start(Arc::default());
    let mut stream = StatusStream::open(rig);

    let linked = stream.presence(rig, NODES_EVENT, id);
    open.share_policy(SHARED_REVISION, false);
    let shared = stream.presence(rig, NODE_EVENT, id);
    open.share_policy(PAUSED_REVISION, true);
    let paused = stream.presence(rig, NODE_EVENT, id);

    assert_eq!(
        linked[INSTANCES_FIELD][0][POLICY_FIELD][REVISION_FIELD],
        INITIAL_REVISION
    );
    assert_eq!(
        shared[INSTANCES_FIELD][0][POLICY_FIELD][REVISION_FIELD],
        SHARED_REVISION
    );
    assert_eq!(
        paused[INSTANCES_FIELD][0][POLICY_FIELD][REVISION_FIELD],
        PAUSED_REVISION
    );
    assert_eq!(
        rig.node(id).unwrap()[INSTANCES_FIELD][0][POLICY_FIELD][PAUSED_FIELD],
        true
    );
}

#[test]
fn the_hub_fetches_a_linked_nodes_lists_once_per_change_and_again_on_relink() {
    let probe = Arc::new(Probe::default());
    let Linked {
        rig, node, open, ..
    } = Linked::start_with(TestNode::probing(Arc::clone(&probe)));
    let fetched = |path: &str, times: usize| {
        eventually(NEVER_FETCHED, || probe.asked(path) >= times);
        assert_eq!(probe.asked(path), times, "{path}");
    };
    fetched(TERMINALS_PATH, 1);
    assert_eq!(probe.asked(PROJECTS_PATH), 1);

    node.projects.changes().terminals();
    fetched(TERMINALS_PATH, 2);
    assert_eq!(probe.asked(PROJECTS_PATH), 1);
    node.projects.changes().projects();
    node.projects.changes().terminals();
    fetched(TERMINALS_PATH, 3);
    assert_eq!(probe.asked(PROJECTS_PATH), 2);
    node.lose(open);
    let _open = node.reconnect(&rig.hub).unwrap();

    fetched(TERMINALS_PATH, 4);
    assert_eq!(probe.asked(PROJECTS_PATH), 3);
}

#[test]
fn a_stream_hears_a_linked_nodes_lists_until_the_node_is_revoked() {
    let linked = Linked::start(Arc::default());
    let (rig, id) = (&linked.rig, linked.id.as_str());
    let mut stream = StatusStream::open(rig);
    let lists = stream.lists(rig, id, &[PROJECTS_EVENT, TERMINALS_EVENT, SESSIONS_EVENT]);

    linked.add_project();
    let added = stream.until(rig, |name, told| {
        name == PROJECTS_EVENT && told[NODE_FIELD] == id && told[TREE_FIELD] != json!([])
    });
    let project = added[TREE_FIELD][0][ID_FIELD].as_str().unwrap();
    let listed_by = rig.node(id).unwrap()[INSTANCES_FIELD][0][INSTANCE_FIELD].clone();
    let status = rig.send(Method::GET, &linked.path(&status_path(project)), None);
    assert_eq!(status.status, StatusCode::OK, "{}", status.body);
    let browser = stream.lists(rig, id, &[BROWSER_EVENT])[BROWSER_EVENT].clone();
    assert_eq!(rig.revoke(id), StatusCode::NO_CONTENT);
    let told_of_node = Cell::new(false);
    let directory = TempDir::new().unwrap();
    let mut later = StatusStream::open(rig);
    later.presence(rig, NODES_EVENT, id);
    let reply = rig.send(
        Method::POST,
        &self_path(PROJECTS_PATH),
        Some(json!({ "path": directory.path().canonicalize().unwrap() })),
    );
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
    later.until(rig, |name, told| {
        told_of_node.set(told_of_node.get() || (told[NODE_FIELD] == id && name != NODES_EVENT));
        name == PROJECTS_EVENT && told[NODE_FIELD] == SELF_NODE && told[TREE_FIELD] != json!([])
    });

    assert_eq!(lists[PROJECTS_EVENT][TREE_FIELD], json!([]));
    assert_eq!(added[TREE_FIELD][0][INSTANCE_FIELD], listed_by);
    assert_eq!(lists[TERMINALS_EVENT][TERMINALS_FIELD], json!([]));
    assert!(lists[SESSIONS_EVENT][CLOCK_FIELD].is_u64());
    assert_eq!(browser[PROJECT_FIELD], project);
    assert_eq!(browser[RUNNING_FIELD], false);
    assert_eq!(browser[TABS_FIELD], json!([]));
    assert!(!told_of_node.get());
}

#[test]
fn a_node_linked_again_immediately_uses_its_new_hello_policy() {
    let Linked {
        rig,
        node,
        open,
        id,
    } = Linked::start(Arc::default());
    let mut stream = StatusStream::open(&rig);
    stream.presence(&rig, NODES_EVENT, &id);

    open.share_policy(SHARED_REVISION, false);
    stream.presence(&rig, NODE_EVENT, &id);
    node.lose(open);
    let unlinked = stream.presence(&rig, NODE_EVENT, &id);
    let again = node.reconnect(&rig.hub).unwrap();
    let relinked = stream.presence(&rig, NODE_EVENT, &id);
    again.share_policy(SHARED_REVISION, false);
    let shared = stream.presence(&rig, NODE_EVENT, &id);

    assert_eq!(unlinked[INSTANCES_FIELD], json!([]));
    assert_eq!(
        relinked[INSTANCES_FIELD][0][POLICY_FIELD][REVISION_FIELD],
        INITIAL_REVISION
    );
    assert_eq!(
        shared[INSTANCES_FIELD][0][POLICY_FIELD][REVISION_FIELD],
        SHARED_REVISION
    );
}

/// A node whose Caudra speaks another link wire version still proves its
/// keys, so the hub lists it as needing an update rather than as offline,
/// until a process of it links again.
#[test]
fn a_node_speaking_another_wire_version_is_listed_as_incompatible() {
    let Linked {
        rig,
        node,
        open,
        id,
    } = Linked::start(Arc::default());
    node.lose(open);
    rig.until_online(&id, false);
    let mut stream = StatusStream::open(&rig);
    stream.presence(&rig, NODES_EVENT, &id);

    let _refused = node
        .reconnect_speaking(&rig.hub, BTreeSet::from([WIRE_VERSION + 1]))
        .unwrap();
    let told = stream.until(&rig, |event, told| {
        event == NODE_EVENT && told[NODE_FIELD] == id && told[INCOMPATIBLE_FIELD] == true
    });
    let listed = rig.node(&id).unwrap();
    let _relinked = node.reconnect(&rig.hub).unwrap();
    let relinked = stream.presence(&rig, NODE_EVENT, &id);

    assert_eq!(told[ONLINE_FIELD], false, "{told}");
    assert_eq!(
        (&listed[ONLINE_FIELD], &listed[INCOMPATIBLE_FIELD]),
        (&json!(false), &json!(true)),
        "{listed}"
    );
    assert_eq!(relinked.get(INCOMPATIBLE_FIELD), None, "{relinked}");
    assert_eq!(rig.node(&id).unwrap()[INCOMPATIBLE_FIELD], false);
}

#[test]
fn a_node_the_hub_revoked_is_told_so_once_it_proves_its_keys() {
    let Linked {
        rig,
        node,
        open,
        id,
    } = Linked::start(Arc::default());
    assert_eq!(rig.revoke(&id), StatusCode::NO_CONTENT);
    node.ended(open);

    let told = node.reconnect(&rig.hub).err();

    assert!(
        matches!(told, Some(LinkError::Closed(CloseCode::Revoked))),
        "{told:?}"
    );
}

#[test]
fn a_removed_node_is_told_so_and_a_new_invitation_pairs_it_again() {
    let Linked {
        rig,
        node,
        open,
        id,
    } = Linked::start(Arc::default());
    let mut stream = StatusStream::open(&rig);
    stream.presence(&rig, SESSIONS_EVENT, SELF_NODE);

    assert_eq!(rig.remove(&id), StatusCode::NO_CONTENT);
    node.ended(open);
    let told = stream.until(&rig, |name, told| {
        name == NODE_EVENT && told[NODE_FIELD] == id && told[REMOVED_FIELD] == true
    });
    let refused = node.reconnect(&rig.hub).err();
    let forgotten = rig.node(&id);
    let _open = node.pair(&rig.invite()).unwrap();

    assert_eq!(told[ONLINE_FIELD], false, "{told}");
    assert!(
        matches!(refused, Some(LinkError::Closed(CloseCode::Removed))),
        "{refused:?}"
    );
    assert_eq!(forgotten, None);
    rig.until_online(&id, true);
    assert_eq!(rig.node(&id).unwrap()[REVOKED_AT_FIELD], Value::Null);
}

#[test_case(false, StatusCode::NOT_FOUND ; "an_unknown_node")]
#[test_case(true, StatusCode::CONFLICT ; "the_revoked_node")]
fn a_removal_the_hub_refuses_leaves_a_revoked_node_revoked(
    names_the_node: bool,
    expected: StatusCode,
) {
    let Linked {
        rig,
        node,
        open,
        id,
    } = Linked::start(Arc::default());
    assert_eq!(rig.revoke(&id), StatusCode::NO_CONTENT);
    node.ended(open);

    let status = rig.remove(if names_the_node { &id } else { UNPAIRED_NODE });

    assert_eq!(status, expected);
    assert!(rig.node(&id).unwrap()[REVOKED_AT_FIELD].is_u64());
    assert!(node.reconnect(&rig.hub).is_err(), "{RECONNECTED_REVOKED}");
}

#[test]
fn an_instance_is_first_listed_online_with_its_hello_policy() {
    let rig = Rig::start();
    let node = TestNode::local(Arc::default());
    let mut stream = StatusStream::open(&rig);
    // Pair after the opening snapshot, so the presence arrives as a change rather than in it.
    stream.presence(&rig, SESSIONS_EVENT, SELF_NODE);
    let open = node.pair(&rig.invite()).unwrap();
    let id = node.id();
    let first = stream.presence(&rig, NODE_EVENT, &id);
    let listed = rig.node(&id).unwrap();
    let snapshot = StatusStream::open(&rig).presence(&rig, NODES_EVENT, &id);

    for view in [first, listed, snapshot] {
        assert_eq!(view[ONLINE_FIELD], true);
        let instances = view[INSTANCES_FIELD].as_array().unwrap();
        assert_eq!(instances.len(), 1);
        let policy = &instances[0][POLICY_FIELD];
        assert_eq!(policy[REVISION_FIELD], INITIAL_REVISION);
        assert_eq!(policy[PAUSED_FIELD], false);
        assert_eq!(policy["roots"], json!([node.root()]));
        assert_eq!(policy["allow_new_sessions"], true);
        assert_eq!(instances[0][ROUTE_FIELD][PATH_FIELD], "local");
    }
    node.lose(open);
}

#[test]
fn a_hub_refuses_a_tui_from_another_machine() {
    let rig = Rig::start();
    let tui = TestNode::local(Arc::default()).linking_as_a_tui();

    let open = tui.pair(&rig.invite()).unwrap();

    tui.ended(open);
    assert_eq!(rig.node(&tui.id()).unwrap()[INSTANCES_FIELD], json!([]));
}

#[test]
fn a_paired_node_serves_through_the_process_that_linked_last_alone() {
    let rig = Rig::start();
    let first = TestNode::local(Arc::default());
    let first_open = first.pair(&rig.invite()).unwrap();
    rig.until_online(&first.id(), true);
    let second = TestNode::sharing(
        &StateDir::from_path(first.root().to_owned()),
        Arc::default(),
    );
    second
        .trust
        .pair(&first.trust.list().unwrap().pop().unwrap())
        .unwrap();

    let _second_open = second.reconnect(&rig.hub).unwrap();

    first.ended(first_open);
    eventually(SECOND_NEVER_ALONE, || {
        rig.node(&first.id()).unwrap()[INSTANCES_FIELD]
            .as_array()
            .is_some_and(|instances| {
                instances.len() == 1 && instances[0][INSTANCE_FIELD] == second.instance.to_string()
            })
    });
}

#[test]
fn a_key_the_hub_never_paired_is_dropped_without_a_word() {
    let Linked { rig, node, .. } = Linked::start(Arc::default());
    let stranger = TestNode::local(Arc::default());
    let pin = node.trust.list().unwrap().pop().unwrap();
    stranger.trust.pair(&pin).unwrap();

    let dropped = stranger
        .reconnect(&rig.hub)
        .err()
        .map(|error| error.close_code());

    assert_eq!(dropped, Some(CloseCode::LinkLost));
    assert!(rig.node(&stranger.id()).is_none(), "{STRANGER_LISTED}");
}

/// A hub's link side alone, with its key and paired nodes in `state`, on
/// the runtime of the test that opens it.
pub(super) fn link_hub(state: &Path) -> LinkHub {
    link_hub_until(state, CancellationToken::new())
}

#[test_case(LOOPBACK_ADDRESS, NodeKind::Remote, false ; "remote_ipv4")]
#[test_case("ws://[::1]/link", NodeKind::Remote, false ; "remote_ipv6")]
#[test_case("ws://[::ffff:127.0.0.1]/link", NodeKind::Remote, false ; "remote_mapped_ipv4")]
#[test_case("ws://localhost/link", NodeKind::Remote, false ; "remote_localhost")]
#[test_case(LOOPBACK_ADDRESS, NodeKind::Local, true ; "local_node")]
#[test_case(DIRECT_ADDRESS, NodeKind::Remote, true ; "remote_lan")]
fn link_addresses_omit_loopback_for_remote_nodes(url: &str, kind: NodeKind, advertised: bool) {
    let address = HubAddress::new(Url::parse(url).unwrap(), AddressKind::Direct).unwrap();
    let addresses = super::advertised_addresses(&[address], kind);
    assert_eq!(!addresses.is_empty(), advertised);
}

/// The next control message the hub sends a node besides the devices
/// signed in to it and the hub provider accounts it may use, which it tells as a
/// link opens.
async fn told(control: &mut Control) -> caudra_link::Result<ControlMessage> {
    loop {
        match control.recv().await {
            Ok(ControlMessage::SignedIn { .. } | ControlMessage::HubLending { .. }) => {}
            heard => return heard,
        }
    }
}

#[test_case(true; "feature_advertised")]
#[test_case(false; "old_node")]
#[tokio::test]
async fn hub_pushes_addresses_only_to_nodes_with_the_feature(supports: bool) {
    let state = private_dir();
    let hub = Arc::new(link_hub(state.path()));
    let node_state = private_dir();
    let identity = NodeIdentity::generate().unwrap();
    let pins = HubTrust::open(node_state.path()).unwrap();
    let direct = Url::parse(DIRECT_ADDRESS).unwrap();
    let invited = hub
        .invite(&[direct], INVITATION_TTL, Grant::default())
        .await
        .unwrap();
    let invitation = Invitation::parse(&invited.urls[0]).unwrap();
    let (node_frames, hub_frames) = memory_pair();
    let (node_session, hub_session) = futures_util::try_join!(
        Session::pair(node_frames, &identity, &invitation, &pins, now_ms()),
        hub.accept(hub_frames),
    )
    .unwrap();
    hub.set_addresses(&[
        Url::parse(DIRECT_ADDRESS).unwrap(),
        Url::parse(LOOPBACK_ADDRESS).unwrap(),
    ])
    .unwrap();
    let mut greeting = hello(
        identity.public(),
        random_id().unwrap(),
        ProcessKind::Headless,
    );
    if !supports {
        greeting.features.remove(ADDRESSES_FEATURE);
    }
    let (link, driver) = Link::start(
        node_session,
        LinkOptions {
            hello: greeting,
            addresses: Vec::new(),
            link_epoch: Counter(FIRST_EPOCH),
            authorize: Arc::new(|_| Ok(())),
        },
    )
    .unwrap();
    let driven = tokio::spawn(driver);
    let serving = tokio::spawn(Arc::clone(&hub).serve(hub_session, loopback(), None));
    let initial = link.ready().await.unwrap();
    hub.changed().await;
    time::pause();
    assert_eq!(
        initial.selected.addresses,
        vec![HubAddress {
            url: DIRECT_ADDRESS.into(),
            kind: AddressKind::Direct
        }]
    );
    hub.set_connect_address(Some(Url::parse(CONNECT_ADDRESS).unwrap()))
        .unwrap();
    let mut control = link.control();
    let changed = time::timeout(WAIT, told(&mut control)).await;
    if supports {
        let message = changed.expect(NO_ADDRESS_UPDATE).unwrap();
        assert_eq!(
            message,
            ControlMessage::Addresses {
                addresses: super::advertised_addresses(&hub.addresses.borrow(), NodeKind::Remote)
            }
        );
        hub.set_connect_address(None).unwrap();
        assert_eq!(
            time::timeout(WAIT, told(&mut control))
                .await
                .expect(NO_ADDRESS_UPDATE)
                .unwrap(),
            ControlMessage::Addresses {
                addresses: initial.selected.addresses
            }
        );
    } else {
        assert!(changed.is_err());
    }
    link.close(CloseCode::Normal);
    driven.abort();
    serving.abort();
}

#[test_case(true; "feature_advertised")]
#[test_case(false; "old_node")]
#[tokio::test]
async fn hub_offers_its_direct_endpoint_only_to_nodes_with_the_feature(supports: bool) {
    let state = private_dir();
    let hub = Arc::new(link_hub(state.path()));
    let node_state = private_dir();
    let identity = NodeIdentity::generate().unwrap();
    let pins = HubTrust::open(node_state.path()).unwrap();
    let invited = hub
        .invite(
            &[Url::parse(DIRECT_ADDRESS).unwrap()],
            INVITATION_TTL,
            Grant::default(),
        )
        .await
        .unwrap();
    let invitation = Invitation::parse(&invited.urls[0]).unwrap();
    hub.set_connect_address(Some(Url::parse(CONNECT_ADDRESS).unwrap()))
        .unwrap();
    let (node_frames, hub_frames) = memory_pair();
    let (node_session, hub_session) = futures_util::try_join!(
        Session::pair(node_frames, &identity, &invitation, &pins, now_ms()),
        hub.accept(hub_frames),
    )
    .unwrap();
    let mut greeting = hello(
        identity.public(),
        random_id().unwrap(),
        ProcessKind::Headless,
    );
    if !supports {
        greeting.features.remove(DIRECT_FEATURE);
    }
    let (link, driver) = Link::start(
        node_session,
        LinkOptions {
            hello: greeting,
            addresses: Vec::new(),
            link_epoch: Counter(FIRST_EPOCH),
            authorize: Arc::new(|_| Ok(())),
        },
    )
    .unwrap();
    let driven = tokio::spawn(driver);
    let serving = tokio::spawn(Arc::clone(&hub).serve(hub_session, loopback(), None));
    link.ready().await.unwrap();
    hub.changed().await;
    time::pause();
    let published: DirectCandidate =
        serde_json::from_value(json!({ "address": PUBLIC_CANDIDATE, "via": PUBLIC_VIA })).unwrap();
    let mut control = link.control();

    hub.direct_candidates()
        .send_replace(vec![published.clone()]);

    let offered = time::timeout(WAIT, told(&mut control)).await;
    if supports {
        assert_eq!(
            offered.expect(NO_DIRECT_OFFER).unwrap(),
            ControlMessage::DirectCandidates {
                server_name: CONNECT_HOST.to_owned(),
                candidates: published.offered().into_iter().collect(),
            }
        );
        hub.direct_candidates().send_replace(Vec::new());
        assert_eq!(
            time::timeout(WAIT, told(&mut control))
                .await
                .expect(NO_DIRECT_OFFER)
                .unwrap(),
            ControlMessage::DirectCandidates {
                server_name: CONNECT_HOST.to_owned(),
                candidates: Vec::new(),
            }
        );
    } else {
        assert!(offered.is_err());
    }
    link.close(CloseCode::Normal);
    driven.abort();
    serving.abort();
}

#[test_case(() ; "advertised_addresses")]
#[tokio::test]
async fn invitation_includes_connect_and_classifies_tailnet(_: ()) {
    let state = private_dir();
    let hub = link_hub(state.path());
    hub.set_connect_address(Some(Url::parse(CONNECT_ADDRESS).unwrap()))
        .unwrap();
    let direct: Vec<_> = [DIRECT_ADDRESS, TAILNET_ADDRESS, TAILNET_V6_ADDRESS]
        .into_iter()
        .map(|url| Url::parse(url).unwrap())
        .collect();
    let invitation = hub
        .invite(&direct, INVITATION_TTL, Grant::default())
        .await
        .unwrap();
    let connect = Invitation::parse(invitation.urls.last().unwrap()).unwrap();
    assert_eq!(connect.kind(), &AddressKind::Connect);
    assert_eq!(connect.dial_address().as_str(), CONNECT_ADDRESS);
    assert_eq!(
        hub.addresses
            .borrow()
            .iter()
            .map(|address| address.kind.clone())
            .collect::<Vec<_>>(),
        vec![
            AddressKind::Direct,
            AddressKind::Tailnet,
            AddressKind::Tailnet,
            AddressKind::Connect
        ]
    );
}

/// [`link_hub`], stopped by `stop`.
fn link_hub_until(state: &Path, stop: CancellationToken) -> LinkHub {
    let devices = Devices::load(
        &state.join(SERVE_DIRECTORY),
        CancellationToken::new(),
        Timestamp::now(),
    )
    .unwrap();
    let auth = Arc::new(Auth::new(Secret::generate().unwrap(), devices));
    LinkHub::open(state, auth, stop, test_library_roots(state)).unwrap()
}

/// A link the server's stop ends is saved as seen only once the stopped
/// runtime is gone, so a slow disk never holds the runtime's stop.
#[test_case(false; "while_serving")]
#[test_case(true; "at_stop")]
fn when_a_node_was_last_linked_is_saved(stopping: bool) {
    let state = private_dir();
    let stop = CancellationToken::new();
    let hub = link_hub_until(&state.path().canonicalize().unwrap(), stop.clone());
    let node = NodeIdentity::generate().unwrap().public().clone();
    let id = hub
        .pairing
        .registry
        .trust(&node, PAIRED_AT, &Grant::default())
        .unwrap()
        .id;
    let last_seen = || hub.pairing.registry.list().unwrap()[0].last_seen;
    if stopping {
        stop.cancel();
    }

    hub.note_seen(&id, SEEN_AT);
    let before_the_runtime_stopped = last_seen();
    hub.note_seen_at_stop();

    let expected = if stopping { PAIRED_AT } else { SEEN_AT };
    assert_eq!(before_the_runtime_stopped, expected);
    assert_eq!(last_seen(), SEEN_AT);
}

/// Only a process that shares the server's state saves its sessions in the
/// server's own store, so a remote node's are never read from it.
#[tokio::test]
async fn only_sessions_of_processes_sharing_the_state_are_read_from_its_store() {
    let state = private_dir();
    let hub = link_hub(&state.path().canonicalize().unwrap());
    let shared = SessionId::generate();
    let remote = SessionId::generate();
    for (node, kind, session) in [
        (SHARING_NODE, NodeKind::Local, shared),
        (REMOTE_NODE, NodeKind::Remote, remote),
    ] {
        announce_title(&hub, node, kind, session);
    }
    assert_eq!(hub.sharing_state(), [shared]);
}

/// A page hears which tenure of its holder a session is in, so it can tell
/// a move between two TUIs behind one node instance.
#[tokio::test]
async fn a_status_names_the_tenure_its_holder_announced() {
    let state = private_dir();
    let hub = link_hub(&state.path().canonicalize().unwrap());
    let session = SessionId::generate();
    announce_title(&hub, REMOTE_NODE, NodeKind::Remote, session);

    let told = hub
        .statuses()
        .into_iter()
        .find(|status| status.session == session)
        .and_then(|status| status.held_by)
        .map(|held_by| held_by.tenure);

    assert_eq!(told, Some(ANNOUNCED_TENURE.0));
}

fn announce_title(hub: &LinkHub, node: &str, kind: NodeKind, session: SessionId) {
    let announced = Announced {
        name: SessionName::Title(node.to_owned()),
        holder: Holder {
            instance: random_id().unwrap(),
            kind: ProcessKind::Tui,
        },
        pid: HOLDER_PID,
        state: None,
        activity: None,
        offline: false,
        saved: false,
        epoch: ANNOUNCED_TENURE,
        space: None,
    };
    hub.linked().insert(
        node.to_owned(),
        LinkedNode {
            kind,
            label: node.to_owned(),
            scopes: Scope::all(),
            instances: Vec::new(),
            sessions: BTreeMap::from([(session, announced)]),
            watched: Watched::default(),
            management: Management::Operational,
            spaces: Default::default(),
        },
    );
}

#[test_case([SHARING_NODE, REMOTE_NODE] ; "shared_node_first")]
#[test_case([REMOTE_NODE, SHARING_NODE] ; "remote_node_first")]
#[tokio::test]
async fn push_titles_for_the_same_session_id_stay_with_their_node(order: [&str; 2]) {
    let state = private_dir();
    let hub = link_hub(&state.path().canonicalize().unwrap());
    let session = SessionId::generate();
    announce_title(&hub, REMOTE_NODE, NodeKind::Remote, session);
    announce_title(&hub, SHARING_NODE, NodeKind::Local, session);
    let live = Live::new(
        no_status(),
        Some(Arc::new(hub)),
        StateDir::from_path(state.path().to_owned()),
        Timing::STANDARD,
        Timestamp::now,
    );
    for node in order {
        assert_eq!(
            live.title(node, session).await,
            SessionName::Title(node.into())
        );
    }
}

/// A linked node's name for a session is held in memory as it announced it,
/// so a push reads it every time and names a session as it was renamed.
#[tokio::test]
async fn a_push_names_a_linked_session_as_last_announced() {
    let state = private_dir();
    let hub = Arc::new(link_hub(&state.path().canonicalize().unwrap()));
    let session = SessionId::generate();
    announce_title(&hub, REMOTE_NODE, NodeKind::Remote, session);
    let live = Live::new(
        no_status(),
        Some(Arc::clone(&hub)),
        StateDir::from_path(state.path().to_owned()),
        Timing::STANDARD,
        Timestamp::now,
    );
    let first = live.title(REMOTE_NODE, session).await;

    hub.linked()
        .get_mut(REMOTE_NODE)
        .and_then(|node| node.sessions.get_mut(&session))
        .unwrap()
        .name = SessionName::Title(RENAMED_TITLE.into());
    let next = live.title(REMOTE_NODE, session).await;

    assert_eq!(first, SessionName::Title(REMOTE_NODE.into()));
    assert_eq!(next, SessionName::Title(RENAMED_TITLE.into()));
}

/// A title only a node's projects list told may be derived from the first
/// prompt, so a push names the session by it only as a prompt does.
#[tokio::test]
async fn a_push_names_a_session_by_a_told_title_only_as_a_prompt() {
    let state = private_dir();
    let hub = Arc::new(link_hub(&state.path().canonicalize().unwrap()));
    let session = SessionId::generate();
    announce_title(&hub, REMOTE_NODE, NodeKind::Remote, session);
    let projects = json!({ "tree": [{ "sessions": [{ "id": session, "title": TOLD_TITLE }] }] });
    {
        let mut linked = hub.linked();
        let node = linked.get_mut(REMOTE_NODE).unwrap();
        node.watched = Watched::told(&projects.to_string());
        node.sessions.get_mut(&session).unwrap().name = SessionName::Untitled;
    }
    let live = Live::new(
        no_status(),
        Some(hub),
        StateDir::from_path(state.path().to_owned()),
        Timing::STANDARD,
        Timestamp::now,
    );

    let named = live.title(REMOTE_NODE, session).await;

    assert_eq!(named, SessionName::Prompt(TOLD_TITLE.into()));
}

/// The link records of the next WebSocket dialed to `listener`.
async fn accepted(listener: &TcpListener) -> Frames {
    let (stream, _) = listener.accept().await.unwrap();
    let socket = accept_async_with_config(stream, Some(WebSocketTransport::config()))
        .await
        .unwrap();
    WebSocketTransport.from_socket(socket).unwrap()
}

/// A headless node of the state in `state` that dials with `store` until
/// `stop`, serving nothing.
fn dialer(store: LinkStore, state: &Path, stop: CancellationToken) -> Arc<Dialer> {
    dialer_holding(store, state, stop, Arc::new(NoSessions), None, None)
}

/// [`dialer`] holding `sessions`, which hands each Move a hub of its state
/// asks to `releases`, and showing the sessions of its TUIs `relayed`.
fn dialer_holding(
    store: LinkStore,
    state: &Path,
    stop: CancellationToken,
    sessions: Arc<dyn SessionSource>,
    releases: Option<Arc<dyn Releases>>,
    relayed: Option<Relayed>,
) -> Arc<Dialer> {
    let instance = random_id().unwrap();
    let projects = Arc::new(projects_of(&StateDir::from_path(state.to_owned())));
    let node_key = store.identity().public().node_id();
    let moves = Moves {
        instance: instance.clone(),
        tenures: Arc::default(),
        releases,
    };
    Arc::new(Dialer {
        activity: Default::default(),
        hello: hello(
            store.identity().public(),
            instance.clone(),
            ProcessKind::Headless,
        ),
        store: Arc::new(store),
        policy: NodePolicy {
            roots: Arc::new(Roots::new(&[]).unwrap()),
            allow_new_sessions: false,
            max_permission_mode: PermissionMode::Ask,
            services: BTreeSet::new(),
        }
        .into(),
        served: Box::new(move || Served {
            node: Arc::new(Probe::default()),
            sessions: Arc::clone(&sessions),
            holder: Holder {
                instance: instance.clone(),
                kind: ProcessKind::Headless,
            },
            projects: Arc::clone(&projects),
            node_key,
            moves: moves.clone(),
            relayed: relayed.clone(),
        }),
        mail: None,
        memory: None,
        stop,
    })
}

/// A hub that restarts mid-handshake time after time, closing the socket or
/// dropping it, never un-pairs its node: the node keeps its pin and links
/// once the hub answers again.
#[tokio::test(start_paused = true)]
async fn a_hub_dropped_mid_handshake_again_and_again_keeps_the_nodes_pin() {
    let (hub_state, node_state) = (private_dir(), private_dir());
    let hub = link_hub(&hub_state.path().canonicalize().unwrap());
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, ANY_PORT))
        .await
        .unwrap();
    let address = Url::parse(&format!(
        "{WEBSOCKET_SCHEME}{}{LINK_PATH}",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let invitation = Invitation::parse(
        &hub.invite(&[address], INVITATION_TTL, Grant::default())
            .await
            .unwrap()
            .urls[0],
    )
    .unwrap();
    let store = LinkStore::open(node_state.path()).unwrap();
    let (pin, paired) = futures_util::join!(dial::pair(&store, &invitation, HUB_LABEL), async {
        hub.accept(accepted(&listener).await).await
    });
    let pin = pin.unwrap();
    paired.unwrap();
    let stop = CancellationToken::new();
    let dialer = dialer(store, node_state.path(), stop.clone());
    let mut linking = tokio::spawn(Arc::clone(&dialer).link(Hub::Paired {
        id: pin.id.clone(),
        label: pin.label.clone(),
    }));

    let answering = async {
        for dropped in 0..HANDSHAKES_DROPPED {
            let mut frames = accepted(&listener).await;
            frames.next().await;
            if dropped % 2 == 0 {
                let _ = frames.close().await;
            }
        }
        hub.accept(accepted(&listener).await).await
    };
    let linked = tokio::select! {
        linked = answering => linked,
        ended = &mut linking => panic!("{NEVER_DIALED_AGAIN}: {ended:?}"),
    };
    stop.cancel();

    assert!(linked.is_ok(), "{:?}", linked.err());
    assert_eq!(linking.await.unwrap().unwrap(), HubEnd::Stopped);
    let kept = dialer.store.pin(&pin.id).unwrap().unwrap();
    assert!(kept.authorize(now_ms()).is_ok(), "{PIN_LOST}");
}

mod acp_session;
#[cfg(unix)]
mod agents;
#[cfg(caudra_computers)]
pub(super) mod computers;
mod connect;
mod directory;
mod headless;
mod hub_assignments;
mod hub_endpoints;
mod hub_env;
#[cfg(caudra_computers)]
mod hub_firewall;
mod hub_library;
mod hub_mcp;
mod hub_provider_accounts;
mod library;
mod limits;
#[cfg(unix)]
mod mail;
#[cfg(unix)]
mod mail_link;
mod manage;
mod memory;
mod memory_api;
#[cfg(unix)]
mod moves;
mod native;
#[cfg(unix)]
mod node_relay;
#[cfg(unix)]
mod node_tuis;
mod projects;
mod quic;
mod relay;
mod spaces;
mod stalled_disk;
#[cfg(unix)]
mod tui_links;

#[test_case(4, false ; "post_handshake_load_retries_io")]
#[test_case(5, false ; "post_handshake_save_retries_io")]
#[test_case(4, true ; "post_handshake_load_stops_on_corruption")]
#[test_case(5, true ; "post_handshake_save_stops_on_corruption")]
#[tokio::test(start_paused = true)]
async fn post_handshake_pin_errors_retry_unless_storage_refuses(fail_at: usize, corrupt: bool) {
    let (hub_state, node_state) = (private_dir(), private_dir());
    let hub = link_hub(hub_state.path());
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, ANY_PORT))
        .await
        .unwrap();
    let address = Url::parse(&format!(
        "{WEBSOCKET_SCHEME}{}{LINK_PATH}",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let invitation = Invitation::parse(
        &hub.invite(slice::from_ref(&address), INVITATION_TTL, Grant::default())
            .await
            .unwrap()
            .urls[0],
    )
    .unwrap();
    let store = LinkStore::open(node_state.path()).unwrap();
    let (pin, paired) = futures_util::join!(dial::pair(&store, &invitation, HUB_LABEL), async {
        hub.accept(accepted(&listener).await).await
    });
    paired.unwrap();
    let mut pin = pin.unwrap();
    pin.addresses = vec![HubAddress::new(address, AddressKind::Direct).unwrap()];
    pin.url = DIRECT_ADDRESS.into();
    store.save_pin(&pin).await.unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    assert!(
        store
            .stall()
            .set(Box::new(move || {
                let count = counted.fetch_add(1, Ordering::SeqCst) + 1;
                if count == fail_at {
                    return Err(if corrupt {
                        LinkError::CorruptStore("link/hubs.json")
                    } else {
                        LinkError::Storage(PrivateFileError::Io(ErrorKind::Interrupted))
                    });
                }
                Ok(())
            }))
            .is_ok()
    );
    let stop = CancellationToken::new();
    let dialer = dialer(store, node_state.path(), stop.clone());
    let mut linking = tokio::spawn(Arc::clone(&dialer).link(Hub::Paired {
        id: pin.id,
        label: pin.label,
    }));
    if corrupt {
        let (ended, accepted) = futures_util::join!(&mut linking, async {
            hub.accept(accepted(&listener).await).await
        });
        accepted.unwrap();
        assert!(matches!(ended.unwrap(), Err(LinkError::CorruptStore(_))));
        return;
    }
    let answer = async {
        for _ in 0..2 {
            hub.accept(accepted(&listener).await).await.unwrap();
        }
    };
    tokio::select! {
        () = answer => {},
        ended = &mut linking => panic!("{NEVER_DIALED_AGAIN}: {ended:?}"),
    }
    assert!(calls.load(Ordering::SeqCst) > fail_at);
    stop.cancel();
    assert_eq!(linking.await.unwrap().unwrap(), HubEnd::Stopped);
}

#[cfg(unix)]
mod over_the_socket {
    use std::cell::Cell;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use caudra_agent::code::output::{CodeCall, CodeCallStatus, CodeProgressEvent, HostedResult};
    use caudra_agent::peers::hub::WakeRequest;
    use caudra_agent::session::live_media::LiveMedia;
    use caudra_agent::types::RenderDisplay;
    use caudra_agent::{AgentEvent, Envelope, StoredSession, ToolOutput};
    use caudra_link::identity::random_id;
    use caudra_link::transport::{Transport, UnixTransport};
    use caudra_link::{Invitation, LinkError, Session};
    use caudra_storage::StateDir;
    use caudra_storage::id::SessionId;
    use caudra_storage::media::{MediaStore, StoredMedia};
    use caudra_storage::serve_record::{read_serve_record, serve_record_path};
    use caudra_storage::sessions::SessionDatabase;
    use http::{Method, StatusCode};
    use rustix::process::getuid;
    use serde_json::{Value, json};
    use test_case::test_case;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::UnixStream;

    use super::{
        Agent, FRAMES_PREFIX, GRANTED_LABEL, HEAD_END, ID_FIELD, INSTANCE_FIELD, INSTANCES_FIELD,
        INVITATIONS_PATH, KIND_FIELD, LABEL_FIELD, LINK_PATH, LINKED_AT_FIELD, LOCAL_KIND, MODEL,
        NODES_PATH, NODES_PREFIX, OpenLink, PROBED_PATH, PROJECTS_PATH, Probe, Rig, SELF_NODE,
        SWITCHED, StatusStream, TERMINALS_PATH, TestNode, UNPAIRED_NODE, URL_FIELD, WAIT,
        eventually, now_ms,
    };
    use crate::access::{Refusal, Scope};
    use crate::browser;
    use crate::link::api::LINK_PROTOCOL;
    use crate::link::{
        LINKING_OFF, NO_NODES_LINE, NODE_PAIR_LINE, RESTART_TO_LINK, RoutingRefusal,
        SHELL_HISTORY_LINE, node_path,
    };
    use crate::node::{FRAME_ROUTES, Node, SELF_PREFIX};
    use crate::routes::UNKNOWN_NODE;
    use crate::test_server::TestServer;
    use crate::{
        Claim, Instance, Running, ServeError, ServeRecord, grant_node, invite_node, node_lines,
        remove_node, revoke_node,
    };

    const RETIRED_TUI_FIELD: &str = "tui";
    const SCOPES_FIELD: &str = "scopes";
    const SESSIONS_SCOPE: &str = "sessions";
    const NOT_GRANTED_KIND: &str = "not_granted";
    const LINK_COMMAND_PREFIX: &str = "caudra link '";
    const NEW_LABEL: &str = "laptop";
    const QUOTE: char = '\'';
    const LISTED_LINKED: &str = "linked, 0 sessions; grants: sessions, workbench, terminal, browser, mail, mail:wake, memory";
    const LISTED_REVOKED: &str = "  revoked ";
    const GRANTED_NAMES: [&str; 2] = ["mail", "sessions"];
    const LISTED_GRANTED: &str = "linked, 0 sessions; grants: sessions, mail";
    const LISTED_NO_GRANTS: &str = "; grants: none";
    const UNKNOWN_SCOPE: &str = "tui";
    const WAKE_CWD: &str = "/work";
    const NOT_RUNNING: &str = "the hub did not answer as running";
    const HTML: &str = "<!doctype html><h1>Preview</h1>";
    const RENDER_CALL: &str = "render-call";
    const MEDIA_PREFIX: &str = "/media/";
    const FRAME_TICKET_ROUTE: &str = "/frame-ticket";
    const BOTH_INSTANCES_UNLISTED: &str = "the hub did not list both processes";
    const EXITED_INSTANCE_LISTED: &str = "the exited process stayed listed";
    const BROWSER_PORTS: &str = "/browser/ports";
    const DEVTOOLS_FILE: &str = "/browser/project/devtools-ui/devtools_app.html";
    const ERROR_FIELD: &str = "error";
    const INSTANCE_QUERY: &str = "?instance=";
    const SESSION_FIELD: &str = "session";
    const HELD_BY_FIELD: &str = "held_by";
    const HOLDER_FIELD: &str = "holder";
    const NODE_FIELD: &str = "node";
    const OFFLINE_FIELD: &str = "offline";
    const TOLD_OFFLINE: &str = "the hub told the exited process's session offline";

    /// The server's socket, switched to link records as a process of this
    /// machine asks.
    async fn dial(socket: &Path) -> UnixStream {
        let mut stream = UnixStream::connect(socket).await.unwrap();
        let request = format!(
            "GET {LINK_PATH} HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: {LINK_PROTOCOL}\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut head = Vec::new();
        while !head.ends_with(HEAD_END) {
            head.push(stream.read_u8().await.unwrap());
        }
        assert!(
            head.starts_with(SWITCHED),
            "{}",
            String::from_utf8_lossy(&head)
        );
        stream
    }

    fn own_uid(uid: u32) -> Result<(), LinkError> {
        if uid == getuid().as_raw() {
            Ok(())
        } else {
            Err(LinkError::Authentication)
        }
    }

    fn running(hub: &TestServer) -> Running {
        match Instance::claim(&hub.state_dir, WAIT).unwrap() {
            Claim::Running(running) => running,
            Claim::Won(_) => panic!("{NOT_RUNNING}"),
        }
    }

    fn socket_of(hub: &TestServer) -> PathBuf {
        read_serve_record::<ServeRecord>(&serve_record_path(&hub.state_dir))
            .unwrap()
            .unwrap()
            .socket
    }

    #[test]
    fn node_pairs_and_reconnects_over_the_servers_socket() {
        let rig = Rig::around(TestServer::start_claimed());
        let node = TestNode::local(Arc::default());
        let invitation = Invitation::parse(&rig.invite()).unwrap();
        let socket = socket_of(&rig.hub);

        let open = node
            .runtime
            .block_on(async {
                let transport = UnixTransport {
                    verify_uid: own_uid,
                };
                let frames = transport.accept(dial(&socket).await).await?;
                node.pair_over(frames, &invitation).await
            })
            .unwrap();
        rig.until_online(&node.id(), true);
        node.lose(open);
        rig.until_online(&node.id(), false);
        let pin = node.trust.list().unwrap().pop().unwrap();
        let _again = node
            .runtime
            .block_on(async {
                let transport = UnixTransport {
                    verify_uid: own_uid,
                };
                let frames = transport.accept(dial(&socket).await).await?;
                let session =
                    Session::reconnect(frames, &node.identity, &node.trust, &pin.id, now_ms())
                        .await?;
                node.serve(session)
            })
            .unwrap();

        rig.until_online(&node.id(), true);
    }

    /// Links `process`, which shares the hub's state, over the hub's socket, as a TUI on this
    /// machine does.
    fn link_locally(rig: &Rig, process: &TestNode) -> OpenLink {
        let socket = socket_of(&rig.hub);
        process
            .runtime
            .block_on(async {
                let transport = UnixTransport {
                    verify_uid: own_uid,
                };
                let frames = transport.local(dial(&socket).await).await?;
                let session = Session::local(frames, &process.identity, true).await?;
                process.serve(session)
            })
            .unwrap()
    }

    #[test]
    fn process_sharing_the_servers_state_links_as_this_machine() {
        let rig = Rig::around(TestServer::start_claimed());
        let process = TestNode::sharing(&rig.hub.state_dir, Arc::default());

        let _open = link_locally(&rig, &process);

        rig.until_online(&process.id(), true);
        let listed = rig.node(&process.id()).unwrap();
        assert_eq!(listed[KIND_FIELD], Value::from(LOCAL_KIND));
    }

    /// The hub answers a process of this machine's browser routes from its own node, which runs
    /// the browsers of the state directory they share, and forwards every other route.
    #[test_case(NODES_PREFIX, BROWSER_PORTS, BROWSER_PORTS => (StatusCode::OK, None, 0); "a_browser_interface")]
    #[test_case(FRAMES_PREFIX, DEVTOOLS_FILE, &format!("{FRAME_ROUTES}{DEVTOOLS_FILE}") => (StatusCode::NOT_FOUND, Some(browser::NOT_RUNNING.to_owned()), 0); "a_browser_frame")]
    #[test_case(NODES_PREFIX, PROBED_PATH, PROBED_PATH => (StatusCode::NO_CONTENT, None, 1); "another_route")]
    fn a_process_of_this_machine_leaves_its_browser_routes_to_the_hub(
        prefix: &str,
        path: &str,
        reaches: &str,
    ) -> (StatusCode, Option<String>, usize) {
        let rig = Rig::around(TestServer::start_claimed());
        let probe = Arc::new(Probe::default());
        let process = TestNode::probing_sharing(&rig.hub.state_dir, Arc::clone(&probe));
        let _open = link_locally(&rig, &process);
        rig.until_online(&process.id(), true);

        let reply = rig.send(
            Method::GET,
            &format!("{prefix}{}{path}", process.id()),
            None,
        );

        let error = serde_json::from_str::<Value>(&reply.body)
            .ok()
            .and_then(|body| body[ERROR_FIELD].as_str().map(str::to_owned));
        (reply.status, error, probe.asked(reaches))
    }

    enum LocalLink {
        Linked,
        Instance,
        BogusInstance,
        Unlinked,
    }

    /// The hub answers a browser route of this machine from its own node only while a process of
    /// it is linked, and only for an instance that process serves.
    #[test_case(LocalLink::Linked => StatusCode::OK; "a_linked_process")]
    #[test_case(LocalLink::Instance => StatusCode::OK; "its_instance")]
    #[test_case(LocalLink::BogusInstance => StatusCode::NOT_FOUND; "an_instance_it_does_not_serve")]
    #[test_case(LocalLink::Unlinked => StatusCode::NOT_FOUND; "a_process_no_longer_linked")]
    fn a_browser_route_of_this_machine_needs_a_linked_process(link: LocalLink) -> StatusCode {
        let rig = Rig::around(TestServer::start_claimed());
        let process = TestNode::probing_sharing(&rig.hub.state_dir, Arc::default());
        let open = link_locally(&rig, &process);
        let id = process.id();
        rig.until_online(&id, true);
        let instance = match link {
            LocalLink::Linked | LocalLink::Unlinked => String::new(),
            LocalLink::Instance => format!("{INSTANCE_QUERY}{}", process.instance),
            LocalLink::BogusInstance => format!("{INSTANCE_QUERY}{}", random_id().unwrap()),
        };
        if let LocalLink::Unlinked = link {
            process.lose(open);
            eventually(EXITED_INSTANCE_LISTED, || instances(&rig, &id) == 0);
        }

        let reply = rig.send(
            Method::GET,
            &format!("{NODES_PREFIX}{id}{BROWSER_PORTS}{instance}"),
            None,
        );

        match link {
            LocalLink::BogusInstance => assert_eq!(
                serde_json::from_str::<Value>(&reply.body).unwrap()[ERROR_FIELD],
                RoutingRefusal::UnknownInstance.to_string()
            ),
            LocalLink::Unlinked => assert_eq!(reply.body, UNKNOWN_NODE),
            LocalLink::Linked | LocalLink::Instance => {}
        }
        reply.status
    }

    /// A process of this machine that exits takes its sessions with it, though another process of
    /// the machine stays linked, as a session host does: the server sees on its own who holds
    /// them now, so a page loads them there rather than waiting for the process to return.
    #[test]
    fn a_session_of_an_exited_process_of_this_machine_closes_rather_than_going_offline() {
        let rig = Rig::around(TestServer::start_claimed());
        let session = SessionId::generate();
        let holder = TestNode::sharing(&rig.hub.state_dir, Agent::holding(session));
        let other = TestNode::sharing(&rig.hub.state_dir, Arc::default());
        let mut stream = StatusStream::open(&rig);
        let holder_link = link_locally(&rig, &holder);
        let _other_link = link_locally(&rig, &other);
        let id = holder.id();
        let of = |status: &Value| status[SESSION_FIELD] == session.to_string();
        let held = stream.until(&rig, |_, status| {
            of(status) && status[HELD_BY_FIELD][INSTANCE_FIELD] == holder.instance.to_string()
        });
        eventually(BOTH_INSTANCES_UNLISTED, || instances(&rig, &id) == 2);

        holder.lose(holder_link);
        let offline = Cell::new(false);
        let closed = stream.until(&rig, |_, status| {
            let told_offline = status[OFFLINE_FIELD] == Value::Bool(true);
            offline.set(offline.get() || (of(status) && told_offline));
            of(status) && status[HOLDER_FIELD].is_null()
        });
        eventually(EXITED_INSTANCE_LISTED, || instances(&rig, &id) == 1);

        assert_eq!(held[HELD_BY_FIELD][NODE_FIELD], Value::from(id.as_str()));
        assert!(!offline.get(), "{TOLD_OFFLINE}");
        assert!(closed.get(HELD_BY_FIELD).is_none(), "{closed}");
    }

    enum Asked {
        Holder,
        AnotherInstance,
        ServersOwnNode,
        HolderAfterRewind,
        HolderAfterExit,
    }

    /// A page a session's running call rendered reaches the hub only from the process that runs
    /// the session, so the hub asks that process for it, and the process answers from its own
    /// grant: a fresh ticket and a download open at once, before any save names the page.
    /// Another instance of the machine, and the hub's own node, hold no grant for a session they
    /// do not run. A rewind takes the grant back, and a holder that exits takes its grants and
    /// its route with it. Every process here stores the same session and the same bytes, so
    /// only the grant tells them apart.
    #[test_case(Asked::Holder => [StatusCode::OK; 2]; "the_holder")]
    #[test_case(Asked::AnotherInstance => [StatusCode::NOT_FOUND; 2]; "another_instance_of_the_machine")]
    #[test_case(Asked::ServersOwnNode => [StatusCode::NOT_FOUND; 2]; "the_servers_own_node")]
    #[test_case(Asked::HolderAfterRewind => [StatusCode::NOT_FOUND; 2]; "the_holder_after_a_rewind")]
    #[test_case(Asked::HolderAfterExit => [StatusCode::NOT_FOUND; 2]; "the_holder_after_it_exits")]
    fn a_running_calls_page_opens_from_the_process_that_runs_its_session(
        asked: Asked,
    ) -> [StatusCode; 2] {
        let rig = Rig::around(TestServer::start_claimed());
        let holder = TestNode::sharing(&rig.hub.state_dir, Arc::default());
        let other = TestNode::sharing(&rig.hub.state_dir, Arc::default());
        let holder_link = link_locally(&rig, &holder);
        let _other_link = link_locally(&rig, &other);
        let id = holder.id();
        eventually(BOTH_INSTANCES_UNLISTED, || instances(&rig, &id) == 2);
        let cwd = rig.hub.state_dir.path().to_str().unwrap();
        let session = StoredSession::new(MODEL, cwd).id;
        let dirs = [&holder, &other]
            .map(|process| StateDir::from_path(process.root().canonicalize().unwrap()));
        let mut media = None;
        for dir in dirs.iter().chain([&rig.hub.state_dir]) {
            media = Some(MediaStore::new(dir).put(HTML.as_bytes()).unwrap());
            let mut stored = StoredSession::new(MODEL, cwd);
            stored.id = session;
            SessionDatabase::open_state(dir)
                .unwrap()
                .save(&stored, None)
                .unwrap();
        }
        let media = media.unwrap();
        let hash = media.sha256.clone();
        let live = LiveMedia::new(dirs[0].clone(), session);
        live.observe(&rendering(media));
        let instance = match asked {
            Asked::Holder | Asked::HolderAfterRewind | Asked::HolderAfterExit => {
                Some(holder.instance.to_string())
            }
            Asked::AnotherInstance => Some(other.instance.to_string()),
            Asked::ServersOwnNode => None,
        };
        match asked {
            Asked::HolderAfterRewind => live.clear(),
            Asked::HolderAfterExit => {
                holder.lose(holder_link);
                drop(live);
                eventually(EXITED_INSTANCE_LISTED, || instances(&rig, &id) == 1);
            }
            _ => {}
        }

        let at = |route: &str| match &instance {
            Some(instance) => {
                format!("{NODES_PREFIX}{id}{MEDIA_PREFIX}{hash}{route}?instance={instance}")
            }
            None => format!("{SELF_PREFIX}{MEDIA_PREFIX}{hash}{route}"),
        };
        let minted = rig.send(Method::POST, &at(FRAME_TICKET_ROUTE), None);
        let downloaded = rig.send(Method::GET, &at(""), None);
        if minted.status == StatusCode::OK {
            let url = serde_json::from_str::<Value>(&minted.body).unwrap()[URL_FIELD]
                .as_str()
                .unwrap()
                .to_owned();
            let frame = rig.hub.send(Method::GET, &url, |request| request);
            assert_eq!((frame.status, frame.body.as_str()), (StatusCode::OK, HTML));
        }
        [minted.status, downloaded.status]
    }

    fn instances(rig: &Rig, id: &str) -> usize {
        rig.node(id)
            .and_then(|node| node[INSTANCES_FIELD].as_array().map(Vec::len))
            .unwrap_or_default()
    }

    /// A running `code` call showing its clients the page it rendered as `media`.
    fn rendering(media: StoredMedia) -> Envelope {
        Envelope {
            event: AgentEvent::CodeProgress(Box::new(CodeProgressEvent {
                id: RENDER_CALL.into(),
                index: 0,
                call: CodeCall {
                    status: CodeCallStatus::Success,
                    hosted: Some(Box::new(HostedResult {
                        output: Some(ToolOutput::HtmlRender {
                            bytes: media.bytes,
                            media,
                            title: None,
                            display: RenderDisplay::Artifact,
                        }),
                        ..HostedResult::default()
                    })),
                    ..CodeCall::default()
                },
            })),
            subagent: None,
            run_id: 0,
            task: None,
        }
    }

    #[test]
    fn command_line_pairs_lists_grants_and_revokes_a_node() {
        let rig = Rig::around(TestServer::start_claimed());
        let running = running(&rig.hub);
        let node = TestNode::local(Arc::default());
        let unpaired = node_lines(&running).unwrap();

        let printed = invite_node(&running).unwrap();
        let lines: Vec<&str> = printed.lines().collect();
        let url = lines[1]
            .strip_prefix(LINK_COMMAND_PREFIX)
            .and_then(|quoted| quoted.strip_suffix(QUOTE))
            .unwrap();
        let _open = node.pair(url).unwrap();
        rig.until_online(&node.id(), true);
        let linked = node_lines(&running).unwrap();
        let granted = grant_node(&running, &node.id(), &GRANTED_NAMES.map(str::to_owned)).unwrap();
        let emptied = grant_node(&running, &node.id(), &[]).unwrap();
        let misnamed = grant_node(&running, &node.id(), &[UNKNOWN_SCOPE.to_owned()]);
        let ungranted = grant_node(&running, UNPAIRED_NODE, &GRANTED_NAMES.map(str::to_owned));
        revoke_node(&running, &node.id()).unwrap();
        let unknown = revoke_node(&running, UNPAIRED_NODE);

        assert_eq!(unpaired, NO_NODES_LINE);
        assert_eq!(lines.first(), Some(&NODE_PAIR_LINE));
        assert_eq!(lines.last(), Some(&SHELL_HISTORY_LINE));
        assert!(linked.starts_with(&node.id()), "{linked}");
        assert!(linked.ends_with(LISTED_LINKED), "{linked}");
        assert!(granted.ends_with(LISTED_GRANTED), "{granted}");
        assert!(emptied.ends_with(LISTED_NO_GRANTS), "{emptied}");
        assert!(
            matches!(misnamed, Err(ServeError::UnknownScope { ref name, .. }) if name == UNKNOWN_SCOPE),
            "{misnamed:?}"
        );
        assert!(
            matches!(ungranted, Err(ServeError::NoSuchNode { ref id }) if id == UNPAIRED_NODE),
            "{ungranted:?}"
        );
        let revoked = node_lines(&running).unwrap();
        assert!(revoked.contains(LISTED_REVOKED), "{revoked}");
        assert!(
            matches!(unknown, Err(ServeError::NoSuchNode { ref id }) if id == UNPAIRED_NODE),
            "{unknown:?}"
        );
    }

    #[test]
    fn command_line_removes_a_node_but_never_a_revoked_one() {
        let rig = Rig::around(TestServer::start_claimed());
        let running = running(&rig.hub);
        let removed = TestNode::local(Arc::default());
        let revoked = TestNode::local(Arc::default());
        let _removed_open = removed.pair(&rig.invite()).unwrap();
        let _revoked_open = revoked.pair(&rig.invite()).unwrap();
        rig.until_online(&removed.id(), true);
        rig.until_online(&revoked.id(), true);
        revoke_node(&running, &revoked.id()).unwrap();

        remove_node(&running, &removed.id()).unwrap();
        let refused = remove_node(&running, &revoked.id());
        let unknown = remove_node(&running, UNPAIRED_NODE);

        let listed = node_lines(&running).unwrap();
        assert!(!listed.contains(&removed.id()), "{listed}");
        assert!(listed.contains(LISTED_REVOKED), "{listed}");
        assert!(
            matches!(refused, Err(ServeError::RevokedNode { ref id }) if *id == revoked.id()),
            "{refused:?}"
        );
        assert!(
            matches!(unknown, Err(ServeError::NoSuchNode { ref id }) if id == UNPAIRED_NODE),
            "{unknown:?}"
        );
    }

    #[test]
    fn a_node_change_without_a_label_or_scopes_or_naming_the_retired_tui_grant_is_refused() {
        let rig = Rig::around(TestServer::start_claimed());
        let node = TestNode::local(Arc::default());
        let _open = node.pair(&rig.invite()).unwrap();
        rig.until_online(&node.id(), true);

        let refused = [
            json!({}),
            json!({ RETIRED_TUI_FIELD: true }),
            json!({ LABEL_FIELD: NEW_LABEL, RETIRED_TUI_FIELD: true }),
            json!({ SCOPES_FIELD: [RETIRED_TUI_FIELD] }),
        ]
        .map(|change| {
            rig.send(Method::PATCH, &node_path(&node.id()), Some(change))
                .status
        });

        assert_eq!(refused, [StatusCode::UNPROCESSABLE_ENTITY; 4]);
    }

    #[test]
    fn a_node_is_reached_and_changed_by_its_legacy_id() {
        let rig = Rig::around(TestServer::start_claimed());
        let node = TestNode::local(Arc::default());
        let _open = node.pair(&rig.invite()).unwrap();
        let id = node.id();
        let legacy = node.identity.public().fingerprint().to_string();
        rig.until_online(&id, true);
        let relabel = json!({ LABEL_FIELD: GRANTED_LABEL });

        let reached = rig.send(
            Method::GET,
            &format!("{NODES_PREFIX}{legacy}{PROJECTS_PATH}"),
            None,
        );
        let changed = rig.send(Method::PATCH, &node_path(&legacy), Some(relabel));

        assert_eq!(reached.status, StatusCode::OK, "{}", reached.body);
        assert_eq!(changed.status, StatusCode::OK, "{}", changed.body);
        let changed: Value = serde_json::from_str(&changed.body).unwrap();
        assert_eq!(changed[ID_FIELD], id.as_str());
        assert_eq!(changed[LABEL_FIELD], GRANTED_LABEL);
    }

    #[test]
    fn a_node_serves_devices_only_the_scopes_its_hub_grants() {
        let rig = Rig::around(TestServer::start_claimed());
        let node = TestNode::local(Arc::default());
        let _open = node.pair(&rig.invite()).unwrap();
        let id = node.id();
        rig.until_online(&id, true);
        let terminals = format!("{NODES_PREFIX}{id}{TERMINALS_PATH}");
        let projects = format!("{NODES_PREFIX}{id}{PROJECTS_PATH}");
        let granted = json!({ SCOPES_FIELD: [SESSIONS_SCOPE] });

        let before = rig.send(Method::GET, &terminals, None).status;
        let changed = rig.send(Method::PATCH, &node_path(&id), Some(granted));
        rig.until_online(&id, false);
        let _relinked = node.reconnect(&rig.hub).unwrap();
        rig.until_online(&id, true);
        let listed = rig.send(Method::GET, NODES_PATH, None);
        let refused = rig.send(Method::GET, &terminals, None);
        let kept = rig.send(Method::GET, &projects, None).status;

        assert_eq!(before, StatusCode::OK);
        assert_eq!(changed.status, StatusCode::OK, "{}", changed.body);
        let changed: Value = serde_json::from_str(&changed.body).unwrap();
        assert_eq!(changed[SCOPES_FIELD], json!([SESSIONS_SCOPE]));
        let listed: Vec<Value> = serde_json::from_str(&listed.body).unwrap();
        let node = listed
            .iter()
            .find(|node| node[ID_FIELD] == id.as_str())
            .unwrap();
        assert_eq!(node[SCOPES_FIELD], json!([SESSIONS_SCOPE]));
        assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
        let refused: Value = serde_json::from_str(&refused.body).unwrap();
        assert_eq!(refused[KIND_FIELD], NOT_GRANTED_KIND);
        assert_eq!(kept, StatusCode::OK);
    }

    #[test]
    fn a_node_never_granted_wakes_refuses_them_rather_than_deferring() {
        let rig = Rig::around(TestServer::start_claimed());
        let node = TestNode::local(Arc::default());
        let _open = node.pair(&rig.invite()).unwrap();
        let id = node.id();
        rig.until_online(&id, true);
        let granted = json!({ SCOPES_FIELD: GRANTED_NAMES });
        let changed = rig.send(Method::PATCH, &node_path(&id), Some(granted));
        rig.until_online(&id, false);
        let _relinked = node.reconnect(&rig.hub).unwrap();
        rig.until_online(&id, true);
        let links = Arc::clone(rig.hub.server.links().unwrap());
        let own: Arc<dyn Node> = Arc::new(Probe::default());

        let woke = rig.hub.block_on(async move {
            links
                .agent_host(&id, WAKE_CWD, true, &own)
                .await
                .map(|_| ())
        });

        assert_eq!(changed.status, StatusCode::OK, "{}", changed.body);
        assert_eq!(
            woke,
            Err(WakeRequest::Refused {
                reason: Refusal::NotGranted {
                    scope: Scope::MailWake
                }
                .to_string()
            })
        );
    }

    /// A grant that takes no scope away keeps the node's links, and what
    /// was opened through them.
    #[test]
    fn a_grant_that_keeps_every_scope_keeps_the_link() {
        let rig = Rig::around(TestServer::start_claimed());
        let node = TestNode::local(Arc::default());
        let _open = node.pair(&rig.invite()).unwrap();
        let id = node.id();
        rig.until_online(&id, true);
        let linked_at = linked_at(&rig, &id);
        let every: Vec<&str> = Scope::paired().into_iter().map(Scope::name).collect();

        let changed = rig.send(
            Method::PATCH,
            &node_path(&id),
            Some(json!({ SCOPES_FIELD: every })),
        );

        assert_eq!(changed.status, StatusCode::OK, "{}", changed.body);
        assert_eq!(linked_at_now(&rig, &id), Some(linked_at));
    }

    /// A node learns whether the hub grants `mail:control` as its mail
    /// channel opens, so granting it closes the node's links, and the node
    /// links again under it.
    #[test]
    fn granting_mail_control_links_the_node_again() {
        let rig = Rig::around(TestServer::start_claimed());
        let node = TestNode::local(Arc::default());
        let _open = node.pair(&rig.invite()).unwrap();
        let id = node.id();
        rig.until_online(&id, true);
        let every = Scope::ALL.map(Scope::name);

        let changed = rig.send(
            Method::PATCH,
            &node_path(&id),
            Some(json!({ SCOPES_FIELD: every })),
        );
        rig.until_online(&id, false);

        assert_eq!(changed.status, StatusCode::OK, "{}", changed.body);
        let changed: Value = serde_json::from_str(&changed.body).unwrap();
        assert_eq!(changed[SCOPES_FIELD], json!(every));
    }

    /// When the one process of node `id` linked.
    fn linked_at(rig: &Rig, id: &str) -> u64 {
        linked_at_now(rig, id).unwrap()
    }

    fn linked_at_now(rig: &Rig, id: &str) -> Option<u64> {
        rig.node(id)?[INSTANCES_FIELD][0][LINKED_AT_FIELD].as_u64()
    }

    #[test]
    fn server_whose_state_its_group_may_write_starts_and_says_why_it_cannot_link() {
        let rig = Rig::around(TestServer::start_claimed_in_group_writable());
        let running = running(&rig.hub);
        let shared = rig.hub.state_dir.persistent_path().parent().unwrap();
        let unpaired = node_path(UNPAIRED_NODE);

        let projects = rig.send(
            Method::GET,
            &format!("{NODES_PREFIX}{SELF_NODE}{PROJECTS_PATH}"),
            None,
        );
        let dialed = rig
            .hub
            .send_without_origin(Method::GET, LINK_PATH, |request| request);
        let answered = [
            dialed,
            rig.send(Method::GET, NODES_PATH, None),
            rig.send(Method::POST, INVITATIONS_PATH, None),
            rig.send(
                Method::PATCH,
                &unpaired,
                Some(json!({ LABEL_FIELD: NEW_LABEL })),
            ),
            rig.send(Method::DELETE, &unpaired, None),
        ];
        let told = [
            invite_node(&running),
            node_lines(&running),
            revoke_node(&running, UNPAIRED_NODE),
            grant_node(&running, UNPAIRED_NODE, &GRANTED_NAMES.map(str::to_owned)),
        ];

        assert_eq!(projects.status, StatusCode::OK, "{}", projects.body);
        let reason = answered[0].body.trim_end();
        assert!(reason.starts_with(LINKING_OFF), "{reason}");
        assert!(reason.ends_with(RESTART_TO_LINK), "{reason}");
        assert!(reason.contains(&shared.display().to_string()), "{reason}");
        for reply in &answered {
            assert_eq!(
                (reply.status, reply.body.trim_end()),
                (StatusCode::SERVICE_UNAVAILABLE, reason)
            );
        }
        for result in told {
            assert!(
                matches!(&result, Err(ServeError::LinkingUnavailable { reason: said }) if said == reason),
                "{result:?}"
            );
        }
    }
}

#[test_case("203.0.113.7:41641", true ; "public_ipv4")]
#[test_case("192.168.1.20:41641", true ; "lan_ipv4")]
#[test_case("[2001:db8::7]:41641", true ; "global_ipv6")]
#[test_case("203.0.113.7:0", false ; "port_zero")]
#[test_case("0.0.0.0:41641", false ; "unspecified")]
#[test_case("127.0.0.1:41641", false ; "loopback")]
#[test_case("[::1]:41641", false ; "ipv6_loopback")]
#[test_case("255.255.255.255:41641", false ; "broadcast")]
#[test_case("224.0.0.251:5353", false ; "multicast")]
#[test_case("[ff02::1]:41641", false ; "ipv6_multicast")]
fn a_hub_punches_only_toward_addresses_a_node_can_answer_from(address: &str, expected: bool) {
    let address: SocketAddr = address.parse().expect("a socket address");
    assert_eq!(punchable(address), expected);
}

/// A hub reached over IPv4 alone punches toward where the relay saw the
/// node's IPv4 gather arrive from, never toward the IPv6 address its link
/// came from, then toward the addresses the node named on its networks.
#[test_case(&["203.0.113.7:41641"], &["198.51.100.4:51000", "192.168.1.20:41641"] ; "ipv4_hub")]
#[test_case(&["203.0.113.7:41641", "[2001:db8:1::22]:41641"], &["[2001:db8::9]:51000", "198.51.100.4:51000", "192.168.1.20:41641"] ; "dual_stack_hub")]
fn a_hub_punches_toward_a_node_only_in_the_families_it_reaches(public: &[&str], expected: &[&str]) {
    let address = |text: &str| -> SocketAddr { text.parse().expect("a socket address") };
    let direct: Vec<DirectCandidate> = public
        .iter()
        .map(|text| DirectCandidate {
            address: address(text),
            via: if address(text).is_ipv6() {
                DirectVia::Ipv6
            } else {
                DirectVia::Public
            },
        })
        .collect();

    let targets = round_targets(
        &direct,
        address("[2001:db8::9]:51000"),
        &[address("[::ffff:198.51.100.4]:51000")],
        vec![address("192.168.1.20:41641"), address("127.0.0.1:41641")],
    );

    let expected: Vec<SocketAddr> = expected.iter().map(|text| address(text)).collect();
    assert_eq!(targets, expected);
}
