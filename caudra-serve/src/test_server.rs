use std::collections::HashSet;
use std::env;
use std::fs;
#[cfg(unix)]
use std::fs::Permissions;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::task::{Context, Poll};
use std::thread;
use std::time::Duration;

#[cfg(debug_assertions)]
use caudra_agent::code::sheet::engine;
use caudra_agent::worktree::Backend;
use caudra_docs::Library;
use caudra_integrations::transport::{Request, Response, Transport, TransportError};
use caudra_storage::StateDir;
use caudra_storage::id::{SessionId, SpaceId};
use caudra_storage::sessions::{OpenSession, SESSIONS_DB_FILE, SessionDatabase, SessionLease};
use caudra_storage::spaces::limits::{Budget, BudgetPeriod};
use flate2::read::GzDecoder;
use futures_lite::future;
use futures_lite::io::{AsyncBufReadExt, AsyncWriteExt};
use futures_util::{SinkExt, StreamExt};
use http::header::ORIGIN;
use http::{HeaderMap, HeaderValue, Method, StatusCode};
use reqwest::{Client, Request as ClientRequest, RequestBuilder};
use rusqlite::Connection;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncRead as SocketRead, AsyncWrite as SocketWrite, ReadBuf};
use tokio::runtime::{Builder, Runtime};
use tokio::sync::watch;
use tokio::time;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::{Bytes, Message};

use crate::acp_socket::{ACP_PATH, NODE_FIELD, SOCKET_LIMITS, SocketLimits};
use crate::auth::{LOGIN_FRAGMENT, Secret};
use crate::devices::DEVICES_PATH;
use crate::instance::ServerUrl;
use crate::node::{SELF_NODE, SELF_PREFIX};
use crate::routes::{LOGIN_CODE_FIELD, LOGIN_PATH};
use crate::sessions::SessionVisibility;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::take_over::Releaser;
use crate::terminal::CONTROL_TAG;
use crate::workbench::CaudraDirs;
use crate::{
    Access, AcpConnector, AcpInput, AcpOutput, AcpStopError, Holders, HostClaim, HostSessions,
    IdleClose, Limits, Projects, SERVE_LIMITS, ServeRecord, Server, StatusFeed, VERSION,
};
#[cfg(unix)]
use crate::{Claim, Instance};

/// Set in a test that runs again in a process of its own config, to the
/// directory it holds.
pub(crate) const OWN_CONFIG_ENV: &str = "CAUDRA_TEST_OWN_CONFIG";
/// What a test in its own config prints once it ran to its end.
pub(crate) const OWN_CONFIG_DONE: &str = "ran to its end with a config of its own";
const CONFIG_HOME_ENV: &str = "XDG_CONFIG_HOME";
/// Set to `1`, rewrites the web client's fixtures instead of checking them.
const BLESS: &str = "CAUDRA_SERVE_BLESS";
const HIDE_SPACES: &str = "ALTER TABLE spaces RENAME TO hidden_spaces";

/// Long enough for any request a test makes, so a server that never answers
/// fails the test instead of hanging it.
const CLIENT_TIMEOUT: Duration = Duration::from_secs(30);
const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
#[cfg(unix)]
const FAKE_SOCKET: &str = "fake.sock";
#[cfg(unix)]
const PRIVATE_MODE: u32 = 0o700;
#[cfg(unix)]
const GROUP_WRITABLE_MODE: u32 = 0o775;
#[cfg(unix)]
const STATE_NAMESPACE: &str = "caudra";
#[cfg(unix)]
const CLAIM_BUDGET: Duration = Duration::from_secs(5);
#[cfg(unix)]
const CLAIMED_ALREADY: &str = "another server holds a fresh state directory";
const TOKEN_FIELD: &str = "token";
const ID_FIELD: &str = "id";
const CURRENT_FIELD: &str = "current";
const LABEL_FIELD: &str = "label";
/// The page every build serves, with or without the web UI.
pub(crate) const PAGE_PATH: &str = "/";
pub(crate) const WORKTREES_DIRECTORY: &str = "worktrees";
pub(crate) const TEST_CONFIG_DIRECTORY: &str = "caudra-config";
pub(crate) const TEST_SCRATCH_DIRECTORY: &str = "caudra-scratch";
/// A login from a page this server served whose body never arrives, so the
/// server is still reading it when the connection reaches its lifetime, and
/// drops it once the drain budget after that has passed.
pub(crate) const UNFINISHED_BODY: &str = "POST /auth/login HTTP/1.1\r\nhost: 127.0.0.1\r\norigin: http://127.0.0.1\r\ncontent-type: application/json\r\ncontent-length: 64\r\n\r\n{\"code\":";
const VOLATILE_ROOT: &str = "volatile";
/// RFC 6455: the largest payload of a control frame, and the head of a
/// server's frame with a payload that short.
const MAX_CONTROL_PAYLOAD: usize = 125;
const SHORT_FRAME_HEAD_BYTES: usize = 2;
/// RFC 6455: the masking key every frame a client sends carries.
const MASK_BYTES: usize = 4;
const PINGS_NEVER_READ: &str = "the server never read the last of the pings";
/// What a terminal's page asks its socket to send in its hello.
pub(crate) const RAW_MODE: &str = "raw";
#[cfg(unix)]
pub(crate) const SYNC_MODE: &str = "sync";
pub(crate) const DOCS_GUIDE_SLUG: &str = "guide";
const DOCS_GUIDE_FILE: &str = "guide.md";
pub(crate) const DOCS_SUBPAGE_SLUG: &str = "guide/more";
const DOCS_SUBPAGE_FILE: &str = "guide/more.md";
const DOCS_SUBPAGE: &str =
    "---\ntitle: More\ndescription: Further along.\n---\n\nA subpage of the guide.\n";
pub(crate) const DOCS_SECTION: &str = "Shell timeout";
pub(crate) const DOCS_SECTION_ANCHOR: &str = "shell-timeout";
pub(crate) const DOCS_TERM: &str = "timeout";
const DOCS_NAVIGATION: &str = r#"{"groups":[{"label":"Start","pages":["guide","guide/more"]}]}"#;
const DOCS_OVERVIEW: &str =
    "---\ntitle: Overview\ndescription: The manual.\n---\n\nIntroduction.\n";
const OFFLINE: &str = "a test server reaches no service";
const PING_PAYLOAD: [u8; MAX_CONTROL_PAYLOAD] = [0; MAX_CONTROL_PAYLOAD];
const HUNG_ALREADY: &str = "an echo host hangs its polls once";

/// Integrations that reach no service: a test server never touches the network.
struct Offline;

impl Transport for Offline {
    fn send(&self, _request: &Request) -> Result<Response, TransportError> {
        Err(TransportError::Unreachable(OFFLINE.to_owned()))
    }
}

pub(crate) fn offline() -> Arc<dyn Transport> {
    Arc::new(Offline)
}

/// Where a page opens the ACP socket of the server's own node.
pub(crate) fn own_acp_path() -> String {
    format!("{ACP_PATH}?{NODE_FIELD}={SELF_NODE}")
}

/// `path` among the services of the server's own node.
pub(crate) fn self_path(path: &str) -> String {
    format!("{SELF_PREFIX}{path}")
}

/// Leaves the spaces saved in `state` unreadable.
pub(crate) fn hide_spaces(state: &StateDir) {
    Connection::open(state.path().join(SESSIONS_DB_FILE))
        .unwrap()
        .execute_batch(HIDE_SPACES)
        .unwrap();
}

/// Checks `value` against the web client's fixture `name` in `directory`, so
/// its parsers read what the API answers.
pub(crate) fn web_fixture(directory: &str, name: &str, value: &Value) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(directory)
        .join(format!("{name}.json"));
    let expected = format!("{}\n", serde_json::to_string_pretty(value).unwrap());
    if env::var(BLESS).as_deref() == Ok("1") {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, &expected).unwrap();
    }
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        expected,
        "{} differs; {BLESS}=1 rewrites it",
        path.display()
    );
}

pub(crate) struct Reply {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: String,
}

pub(crate) struct RawReply {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

/// What a gzipped body inflates to.
pub(crate) fn gunzip(body: &[u8]) -> Vec<u8> {
    let mut inflated = Vec::new();
    GzDecoder::new(body).read_to_end(&mut inflated).unwrap();
    inflated
}

/// A server on a free loopback port over a state directory of its own, and a
/// client that reaches it the way a browser on this machine would.
pub(crate) struct TestServer {
    pub server: Server,
    pub state_dir: StateDir,
    client: Client,
    runtime: Runtime,
    _state: TempDir,
}

impl TestServer {
    pub(crate) fn start() -> Self {
        Self::start_with(SERVE_LIMITS)
    }

    pub(crate) fn start_restricted() -> (Self, Arc<Echo>) {
        let (host, _detaches) = Echo::new();
        host.show_only([]);
        let server = Self::start_hosting(host.clone(), |state_dir| {
            Projects::new(
                state_dir.clone(),
                Backend::git(Some(state_dir.path().join(WORKTREES_DIRECTORY))),
                host.clone(),
            )
        });
        (server, host)
    }

    pub(crate) fn start_with(limits: Limits) -> Self {
        Self::start_serving(limits, SOCKET_LIMITS, echo())
    }

    /// A server whose integrations send through `transport`.
    pub(crate) fn start_with_integrations(transport: Arc<dyn Transport>) -> Self {
        let (state, state_dir) = fresh_state();
        Self::start_over(
            LOOPBACK,
            state,
            state_dir,
            SERVE_LIMITS,
            SOCKET_LIMITS,
            Access::default(),
            echo(),
            projects_of,
            no_status(),
            transport,
        )
    }

    pub(crate) fn start_with_access(access: Access) -> Self {
        let (state, state_dir) = fresh_state();
        Self::start_over(
            LOOPBACK,
            state,
            state_dir,
            SERVE_LIMITS,
            SOCKET_LIMITS,
            access,
            echo(),
            projects_of,
            no_status(),
            offline(),
        )
    }

    /// [`Self::start_with_access`], whose event stream learns session status
    /// from `status`.
    pub(crate) fn start_with_access_and_status(access: Access, status: StatusFeed) -> Self {
        let (state, state_dir) = fresh_state();
        Self::start_over(
            LOOPBACK,
            state,
            state_dir,
            SERVE_LIMITS,
            SOCKET_LIMITS,
            access,
            echo(),
            projects_of,
            status,
            offline(),
        )
    }

    /// A server over the state directory another one left, as after a restart.
    pub(crate) fn restart(self) -> Self {
        self.restart_with_access(Access::default())
    }

    /// [`Self::restart`] with `access`.
    pub(crate) fn restart_with_access(self, access: Access) -> Self {
        let Self {
            server,
            state_dir,
            _state: state,
            ..
        } = self;
        drop(server);
        Self::start_over(
            LOOPBACK,
            state,
            state_dir,
            SERVE_LIMITS,
            SOCKET_LIMITS,
            access,
            echo(),
            projects_of,
            no_status(),
            offline(),
        )
    }

    /// [`Self::start_with_access`] hosting its sessions in `acp`.
    pub(crate) fn start_hosting_with_access(acp: Arc<dyn AcpConnector>, access: Access) -> Self {
        let (state, state_dir) = fresh_state();
        Self::start_over(
            LOOPBACK,
            state,
            state_dir,
            SERVE_LIMITS,
            SOCKET_LIMITS,
            access,
            acp,
            projects_of,
            no_status(),
            offline(),
        )
    }

    /// A server bound to `ip` rather than loopback.
    pub(crate) fn start_bound(ip: IpAddr) -> Self {
        let (state, state_dir) = fresh_state();
        Self::start_over(
            ip,
            state,
            state_dir,
            SERVE_LIMITS,
            SOCKET_LIMITS,
            Access::default(),
            echo(),
            projects_of,
            no_status(),
            offline(),
        )
    }

    pub(crate) fn start_serving(
        limits: Limits,
        socket_limits: SocketLimits,
        acp: Arc<dyn AcpConnector>,
    ) -> Self {
        Self::start_full(limits, socket_limits, acp, projects_of, no_status())
    }

    /// A server whose projects `projects` makes in its state directory.
    pub(crate) fn start_with_projects(
        limits: Limits,
        projects: impl FnOnce(&StateDir) -> Projects,
    ) -> Self {
        Self::start_full(limits, SOCKET_LIMITS, echo(), projects, no_status())
    }

    /// A server whose projects `projects` makes, hosting its sessions in
    /// `acp`.
    pub(crate) fn start_hosting(
        acp: Arc<dyn AcpConnector>,
        projects: impl FnOnce(&StateDir) -> Projects,
    ) -> Self {
        Self::start_full(SERVE_LIMITS, SOCKET_LIMITS, acp, projects, no_status())
    }

    pub(crate) fn start_with_status(
        limits: Limits,
        acp: Arc<dyn AcpConnector>,
        status: StatusFeed,
    ) -> Self {
        Self::start_full(limits, SOCKET_LIMITS, acp, projects_of, status)
    }

    /// A server hosting its sessions in `acp`, whose projects `projects`
    /// makes, that asks `releaser` to let go of each session it takes over.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) fn start_releasing(
        acp: Arc<dyn AcpConnector>,
        projects: impl FnOnce(&StateDir) -> Projects,
        releaser: Arc<dyn Releaser>,
    ) -> Self {
        let (state, state_dir) = fresh_state();
        Self::start_over(
            LOOPBACK,
            state,
            state_dir,
            SERVE_LIMITS,
            SOCKET_LIMITS,
            Access {
                releaser: Some(releaser),
                ..Access::default()
            },
            acp,
            projects,
            no_status(),
            offline(),
        )
    }

    /// A server whose sessions go to a volatile root, as `--ephemeral` makes.
    pub(crate) fn start_ephemeral() -> Self {
        Self::start_ephemeral_with_access(Access::default())
    }

    pub(crate) fn start_ephemeral_with_access(access: Access) -> Self {
        let state = private_dir();
        let root = state.path().canonicalize().unwrap();
        let state_dir = StateDir::split(root.join(VOLATILE_ROOT), root);
        Self::start_over(
            LOOPBACK,
            state,
            state_dir,
            SERVE_LIMITS,
            SOCKET_LIMITS,
            access,
            echo(),
            projects_of,
            no_status(),
            offline(),
        )
    }

    fn start_full(
        limits: Limits,
        socket_limits: SocketLimits,
        acp: Arc<dyn AcpConnector>,
        projects: impl FnOnce(&StateDir) -> Projects,
        status: StatusFeed,
    ) -> Self {
        let (state, state_dir) = fresh_state();
        Self::start_over(
            LOOPBACK,
            state,
            state_dir,
            limits,
            socket_limits,
            Access::default(),
            acp,
            projects,
            status,
            offline(),
        )
    }

    #[expect(clippy::too_many_arguments)]
    fn start_over(
        ip: IpAddr,
        state: TempDir,
        state_dir: StateDir,
        limits: Limits,
        socket_limits: SocketLimits,
        access: Access,
        acp: Arc<dyn AcpConnector>,
        projects: impl FnOnce(&StateDir) -> Projects,
        status: StatusFeed,
        integrations: Arc<dyn Transport>,
    ) -> Self {
        let any_port = SocketAddr::new(ip, 0);
        let projects = projects(&state_dir);
        let server = Server::start(
            any_port,
            state_dir.clone(),
            None,
            limits,
            socket_limits,
            access,
            acp,
            projects,
            status,
            docs,
            integrations,
        )
        .unwrap();
        Self::around(server, state, state_dir)
    }

    /// A server that claimed its state directory, as `caudra serve` does, so
    /// it also listens on the state's socket.
    #[cfg(unix)]
    pub(crate) fn start_claimed() -> Self {
        Self::start_claimed_with_access(Access::default())
    }

    /// [`Self::start_claimed`] answering as `access` says.
    #[cfg(unix)]
    pub(crate) fn start_claimed_with_access(access: Access) -> Self {
        let (state, state_dir) = fresh_state();
        Self::claimed(state, state_dir, access)
    }

    /// [`Self::start_claimed_with_access`] over the state directory `state`,
    /// which processes of that state may already use.
    #[cfg(unix)]
    pub(crate) fn start_claimed_in(state: TempDir, access: Access) -> Self {
        let state_dir = StateDir::from_path(state.path().canonicalize().unwrap());
        Self::claimed(state, state_dir, access)
    }

    /// [`Self::start_claimed`] in a private state directory whose parent
    /// the user's group may write, as a umask of 002 leaves the platform's
    /// own state directory.
    #[cfg(unix)]
    pub(crate) fn start_claimed_in_group_writable() -> Self {
        let parent = TempDir::new().unwrap();
        fs::set_permissions(parent.path(), Permissions::from_mode(GROUP_WRITABLE_MODE)).unwrap();
        let root = parent.path().canonicalize().unwrap().join(STATE_NAMESPACE);
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, Permissions::from_mode(PRIVATE_MODE)).unwrap();
        Self::claimed(parent, StateDir::from_path(root), Access::default())
    }

    #[cfg(unix)]
    fn claimed(state: TempDir, state_dir: StateDir, access: Access) -> Self {
        let Claim::Won(instance) = Instance::claim(&state_dir, CLAIM_BUDGET).unwrap() else {
            panic!("{CLAIMED_ALREADY}");
        };
        let server = instance
            .serve(
                SocketAddr::new(LOOPBACK, 0),
                access,
                echo(),
                projects_of(&state_dir),
                no_status(),
                docs,
            )
            .unwrap();
        Self::around(server, state, state_dir)
    }

    /// The test binary is no `caudra` binary to start the sheet engine from, so the server runs
    /// its workbook jobs itself, in the debug builds that offer that hook.
    fn around(server: Server, state: TempDir, state_dir: StateDir) -> Self {
        #[cfg(debug_assertions)]
        engine::run_in_process();
        Self {
            server,
            state_dir,
            client: Client::builder()
                .no_proxy()
                .timeout(CLIENT_TIMEOUT)
                // The server ends a connection a fixed time after it opened,
                // and this runtime idles between requests, so the pool would
                // never see that close and would reuse a dead connection.
                .pool_max_idle_per_host(0)
                .build()
                .unwrap(),
            runtime: Builder::new_current_thread().enable_all().build().unwrap(),
            _state: state,
        }
    }

    pub(crate) fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.client
            .request(method, format!("{}{path}", self.server.url()))
    }

    pub(crate) fn block_on<F: Future>(&self, future: F) -> F::Output {
        self.runtime.block_on(future)
    }

    /// As a page this server served sends it, naming that page's origin
    /// unless `build` names another.
    pub(crate) fn send(
        &self,
        method: Method,
        path: &str,
        build: impl FnOnce(RequestBuilder) -> RequestBuilder,
    ) -> Reply {
        self.send_from(Some(self.origin()), method, path, build)
    }

    /// As the command line sends it, naming no page.
    pub(crate) fn send_without_origin(
        &self,
        method: Method,
        path: &str,
        build: impl FnOnce(RequestBuilder) -> RequestBuilder,
    ) -> Reply {
        self.send_from(None, method, path, build)
    }

    /// The origin of the pages this server serves.
    pub(crate) fn origin(&self) -> String {
        self.server.url().to_string()
    }

    fn send_from(
        &self,
        origin: Option<String>,
        method: Method,
        path: &str,
        build: impl FnOnce(RequestBuilder) -> RequestBuilder,
    ) -> Reply {
        let request = self.prepared(origin, method, path, build);
        self.runtime.block_on(async {
            let response = self.client.execute(request).await.unwrap();
            Reply {
                status: response.status(),
                headers: response.headers().clone(),
                body: response.text().await.unwrap(),
            }
        })
    }

    /// As [`Self::send`], or as [`Self::send_without_origin`] with no
    /// `origin`, the body left as the server encoded it.
    pub(crate) fn send_raw(
        &self,
        origin: Option<String>,
        method: Method,
        path: &str,
        build: impl FnOnce(RequestBuilder) -> RequestBuilder,
    ) -> RawReply {
        let request = self.prepared(origin, method, path, build);
        self.runtime.block_on(async {
            let response = self.client.execute(request).await.unwrap();
            RawReply {
                status: response.status(),
                headers: response.headers().clone(),
                body: response.bytes().await.unwrap().to_vec(),
            }
        })
    }

    fn prepared(
        &self,
        origin: Option<String>,
        method: Method,
        path: &str,
        build: impl FnOnce(RequestBuilder) -> RequestBuilder,
    ) -> ClientRequest {
        let mut request = build(self.request(method, path)).build().unwrap();
        if let Some(origin) = origin
            && !request.headers().contains_key(ORIGIN)
        {
            request
                .headers_mut()
                .insert(ORIGIN, HeaderValue::from_str(&origin).unwrap());
        }
        request
    }

    pub(crate) fn login_code(&self) -> String {
        let url = self.server.controls().login_url().unwrap();
        let (_, code) = url.split_once(LOGIN_FRAGMENT).unwrap();
        code.to_owned()
    }

    pub(crate) fn redeem(&self, code: &str) -> Reply {
        self.send(Method::POST, LOGIN_PATH, |request| {
            request.json(&json!({ LOGIN_CODE_FIELD: code }))
        })
    }

    /// A browser's credential: a fresh login code, redeemed.
    pub(crate) fn device_token(&self) -> String {
        let reply = self.redeem(&self.login_code());
        let body: Value = serde_json::from_str(&reply.body).unwrap();
        body[TOKEN_FIELD].as_str().unwrap().to_owned()
    }

    /// The id of the device that holds `token`, as its Devices panel marks it.
    pub(crate) fn device_id(&self, token: &str) -> String {
        self.current_device(token, ID_FIELD)
    }

    /// The name the Devices panel gives the device that holds `token`.
    pub(crate) fn device_label(&self, token: &str) -> String {
        self.current_device(token, LABEL_FIELD)
    }

    fn current_device(&self, token: &str, field: &str) -> String {
        let reply = self.send(Method::GET, DEVICES_PATH, |request| {
            request.bearer_auth(token)
        });
        let listed: Vec<Value> = serde_json::from_str(&reply.body).unwrap();
        let current = listed
            .iter()
            .find(|device| device[CURRENT_FIELD] == Value::Bool(true))
            .unwrap();
        current[field].as_str().unwrap().to_owned()
    }

    /// Signs out the device with `id`, as the command line would.
    pub(crate) fn sign_out(&self, id: &str) {
        let secret = self.server.secret().expose().to_owned();
        let reply = self.send(Method::DELETE, &format!("{DEVICES_PATH}/{id}"), |request| {
            request.bearer_auth(secret)
        });
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
    }

    /// Signs `device` out on a thread of its own while `meanwhile` runs,
    /// so what `meanwhile` sees does not wait for the reply, which waits
    /// for the device list's write.
    pub(crate) fn while_signing_out<T>(&self, device: &str, meanwhile: impl FnOnce() -> T) -> T {
        thread::scope(|scope| {
            scope.spawn(|| self.sign_out(device));
            meanwhile()
        })
    }
}

/// Stands in for the ACP host: writes each line it reads back twice in one
/// write, as the host batches frames, reports each client whose input
/// ended, and says it has `open` open, of which `stopping` still stop.
pub(crate) struct Echo {
    detached: Sender<()>,
    open: Vec<OpenSession>,
    stopping: Vec<SessionId>,
    visible: Mutex<Option<HashSet<SessionId>>>,
    controllers: Mutex<Vec<Option<String>>>,
    asked_stopping: AtomicUsize,
    hang: OnceLock<Hang>,
}

/// Polls of what an [`Echo`] still stops, past the first, that each say
/// when they started and wait until `released` ends, as when a host never
/// answers.
pub(crate) struct Hang {
    pub entered: Sender<()>,
    pub released: Mutex<Receiver<()>>,
}

impl Echo {
    pub(crate) fn new() -> (Arc<Self>, Receiver<()>) {
        Self::hosting(Vec::new())
    }

    pub(crate) fn hosting(open: Vec<OpenSession>) -> (Arc<Self>, Receiver<()>) {
        Self::hosting_stopping(open, Vec::new())
    }

    pub(crate) fn hosting_stopping(
        open: Vec<OpenSession>,
        stopping: Vec<SessionId>,
    ) -> (Arc<Self>, Receiver<()>) {
        let (detached, detaches) = mpsc::channel();
        let echo = Self {
            detached,
            open,
            stopping,
            visible: Mutex::new(None),
            controllers: Mutex::default(),
            asked_stopping: AtomicUsize::new(0),
            hang: OnceLock::new(),
        };
        (Arc::new(echo), detaches)
    }

    pub(crate) fn hang(&self, hang: Hang) {
        assert!(self.hang.set(hang).is_ok(), "{HUNG_ALREADY}");
    }

    /// Whom the hub named as holding each client, in the order they came.
    pub(crate) fn controllers(&self) -> Vec<Option<String>> {
        self.controllers.lock().unwrap().clone()
    }

    pub(crate) fn show_only(&self, sessions: impl IntoIterator<Item = SessionId>) {
        *self.visible.lock().unwrap() = Some(sessions.into_iter().collect());
    }
}

impl HostSessions for Echo {
    fn open_sessions(&self) -> Option<Vec<OpenSession>> {
        Some(self.open.clone())
    }

    fn session_visibility(&self) -> SessionVisibility {
        self.visible
            .lock()
            .unwrap()
            .clone()
            .map_or(SessionVisibility::All, SessionVisibility::Only)
    }

    fn claim(&self, _: &Path) -> Option<HostClaim> {
        Some(HostClaim::new(|_, _| IdleClose::Closed))
    }

    fn stopping(&self, sessions: &[SessionId]) -> Vec<SessionId> {
        if let Some(hang) = self.hang.get()
            && self.asked_stopping.fetch_add(1, Ordering::SeqCst) > 0
        {
            let _ = hang.entered.send(());
            let _ = hang.released.lock().unwrap().recv();
        }
        sessions
            .iter()
            .copied()
            .filter(|session| self.stopping.contains(session))
            .collect()
    }
}

impl AcpConnector for Echo {
    fn connect(
        &self,
        mut input: AcpInput,
        mut output: AcpOutput,
        _max_line: usize,
        controller: Option<String>,
    ) -> Option<u64> {
        self.controllers.lock().unwrap().push(controller);
        let detached = self.detached.clone();
        thread::spawn(move || {
            future::block_on(async {
                let mut line = String::new();
                while input.read_line(&mut line).await.is_ok_and(|read| read > 0) {
                    if output.write_all(line.repeat(2).as_bytes()).await.is_err() {
                        break;
                    }
                    line.clear();
                }
            });
            let _ = detached.send(());
        });
        None
    }

    fn shutdown(&self) -> Result<(), AcpStopError> {
        Ok(())
    }
}

/// Stands in for an ACP host with no session, telling its owner once it
/// has stopped.
pub(crate) struct Stops(pub(crate) Sender<()>);

impl HostSessions for Stops {
    fn open_sessions(&self) -> Option<Vec<OpenSession>> {
        Some(Vec::new())
    }

    fn claim(&self, _: &Path) -> Option<HostClaim> {
        Some(HostClaim::new(|_, _| IdleClose::Closed))
    }

    fn stopping(&self, _: &[SessionId]) -> Vec<SessionId> {
        Vec::new()
    }
}

impl AcpConnector for Stops {
    fn connect(&self, _: AcpInput, _: AcpOutput, _: usize, _: Option<String>) -> Option<u64> {
        None
    }

    fn shutdown(&self) -> Result<(), AcpStopError> {
        let _ = self.0.send(());
        Ok(())
    }
}

pub(crate) fn echo() -> Arc<dyn AcpConnector> {
    Echo::new().0
}

/// Stands in for the ACP host of a server's projects: has the sessions it
/// was given open, closes the idle ones a removal asks it to unless one is
/// busy, keeps the worktrees claimed from it, and begins stopping when told,
/// or as a removal asks it to close when told to. Its owner can also lose
/// it once a worktree is claimed, after which it lists nothing, as the
/// server's host once its stop took it, while the claim still answers.
#[derive(Default)]
pub(crate) struct FakeHost {
    state: Arc<FakeState>,
}

#[derive(Default)]
struct FakeState {
    hosted: Mutex<Vec<Hosted>>,
    closed: Mutex<Vec<SessionId>>,
    stops_when_asked: AtomicBool,
    answers: Mutex<Option<IdleClose>>,
    stopping: AtomicBool,
    taken_once_claimed: AtomicBool,
    taken: AtomicBool,
    claimed: Mutex<Vec<PathBuf>>,
    claims_made: AtomicUsize,
    destinations: Mutex<Vec<Option<PathBuf>>>,
}

/// A session a [`FakeHost`] has open, and the lease it holds for it.
pub(crate) struct Hosted {
    pub(crate) open: OpenSession,
    pub(crate) busy: bool,
    /// Closed, but not stopped yet.
    pub(crate) stopping: bool,
    pub(crate) _lease: Option<SessionLease>,
}

/// A worktree claimed from a [`FakeHost`], which lets go once dropped.
struct FakeClaim {
    state: Arc<FakeState>,
    root: PathBuf,
}

impl FakeHost {
    pub(crate) fn hosts(&self, hosted: Hosted) {
        self.state.hosted.lock().unwrap().push(hosted);
    }

    /// Lets every session go, as once each closed.
    pub(crate) fn hosts_none(&self) {
        self.state.hosted.lock().unwrap().clear();
    }

    pub(crate) fn stop(&self) {
        self.state.stopping.store(true, Ordering::SeqCst);
    }

    pub(crate) fn stops_when_asked(&self) {
        self.state.stops_when_asked.store(true, Ordering::SeqCst);
    }

    /// Answers the next removal with `answer`, closing nothing, as once its
    /// closes outlast its wait or its host answers in a way no request here
    /// leads to.
    pub(crate) fn answers(&self, answer: IdleClose) {
        *self.state.answers.lock().unwrap() = Some(answer);
    }

    pub(crate) fn taken_once_claimed(&self) {
        self.state.taken_once_claimed.store(true, Ordering::SeqCst);
    }

    pub(crate) fn claimed(&self) -> Vec<PathBuf> {
        self.state.claimed.lock().unwrap().clone()
    }

    /// How many claims it ever gave out.
    pub(crate) fn claims_made(&self) -> usize {
        self.state.claims_made.load(Ordering::SeqCst)
    }

    /// The sessions a removal had it close, in order.
    pub(crate) fn closed(&self) -> Vec<SessionId> {
        self.state.closed.lock().unwrap().clone()
    }

    /// Where each removal asked it to move the tabs other processes own, in
    /// order.
    pub(crate) fn destinations(&self) -> Vec<Option<PathBuf>> {
        self.state.destinations.lock().unwrap().clone()
    }
}

impl FakeClaim {
    fn close_idle(&self, sessions: &[SessionId], destination: Option<&Path>) -> IdleClose {
        let state = &self.state;
        state
            .destinations
            .lock()
            .unwrap()
            .push(destination.map(Path::to_path_buf));
        if state.stops_when_asked.load(Ordering::SeqCst) {
            state.stopping.store(true, Ordering::SeqCst);
        }
        if state.stopping.load(Ordering::SeqCst) {
            return IdleClose::Stopping;
        }
        let mut hosted = state.hosted.lock().unwrap();
        let asked = |session: &Hosted| sessions.contains(&session.open.id);
        let held = |holding: fn(&Hosted) -> bool| -> Vec<SessionId> {
            hosted
                .iter()
                .filter(|session| holding(session) && asked(session))
                .map(|session| session.open.id)
                .collect()
        };
        let (working, stopping) = (
            held(|session| session.busy),
            held(|session| session.stopping),
        );
        if !working.is_empty() || !stopping.is_empty() {
            return IdleClose::Busy(Holders {
                working,
                stopping,
                open: Vec::new(),
            });
        }
        if let Some(answer) = state.answers.lock().unwrap().take() {
            return answer;
        }
        let mut closed = state.closed.lock().unwrap();
        hosted.retain(|session| {
            if asked(session) {
                closed.push(session.open.id);
            }
            !asked(session)
        });
        IdleClose::Closed
    }
}

impl HostSessions for FakeHost {
    fn open_sessions(&self) -> Option<Vec<OpenSession>> {
        let state = &self.state;
        if state.stopping.load(Ordering::SeqCst) || state.taken.load(Ordering::SeqCst) {
            return None;
        }
        let hosted = state.hosted.lock().unwrap();
        Some(hosted.iter().map(|session| session.open.clone()).collect())
    }

    fn stopping(&self, sessions: &[SessionId]) -> Vec<SessionId> {
        let hosted = self.state.hosted.lock().unwrap();
        hosted
            .iter()
            .filter(|session| session.stopping && sessions.contains(&session.open.id))
            .map(|session| session.open.id)
            .collect()
    }

    fn claim(&self, root: &Path) -> Option<HostClaim> {
        if self.state.stopping.load(Ordering::SeqCst) {
            return None;
        }
        self.state.claimed.lock().unwrap().push(root.to_path_buf());
        self.state.claims_made.fetch_add(1, Ordering::SeqCst);
        if self.state.taken_once_claimed.load(Ordering::SeqCst) {
            self.state.taken.store(true, Ordering::SeqCst);
        }
        let held = FakeClaim {
            state: Arc::clone(&self.state),
            root: root.to_path_buf(),
        };
        Some(HostClaim::new(move |sessions, destination| {
            held.close_idle(sessions, destination)
        }))
    }
}

impl Drop for FakeClaim {
    fn drop(&mut self) {
        self.state
            .claimed
            .lock()
            .unwrap()
            .retain(|root| *root != self.root);
    }
}

/// Projects whose worktrees git makes inside `state_dir`, beside a host
/// with no session open.
pub(crate) fn projects_of(state_dir: &StateDir) -> Projects {
    projects_hosted_by(state_dir, Arc::new(FakeHost::default()))
}

/// Keeps Caudra's config and scratch directories inside `state_dir` too, so
/// no test reads or makes the user's own.
pub(crate) fn projects_hosted_by(state_dir: &StateDir, host: Arc<FakeHost>) -> Projects {
    let worktrees = state_dir.persistent_path().join(WORKTREES_DIRECTORY);
    Projects::new(state_dir.clone(), Backend::git(Some(worktrees)), host)
        .with_caudra_dirs(test_caudra_dirs(state_dir))
}

fn test_caudra_dirs(state_dir: &StateDir) -> CaudraDirs {
    CaudraDirs::at(
        state_dir.path().join(TEST_CONFIG_DIRECTORY),
        state_dir.path().join(TEST_SCRATCH_DIRECTORY),
    )
}

/// Lists no session in a terminal.
/// A state directory of its own, canonical so paths under it compare equal
/// to the ones the server resolves.
fn fresh_state() -> (TempDir, StateDir) {
    let state = private_dir();
    let state_dir = StateDir::from_path(state.path().canonicalize().unwrap());
    (state, state_dir)
}

/// A temporary directory as private as Caudra keeps its state, which the
/// keys a server links with need.
pub(crate) fn private_dir() -> TempDir {
    let dir = TempDir::new().unwrap();
    #[cfg(unix)]
    fs::set_permissions(dir.path(), Permissions::from_mode(PRIVATE_MODE)).unwrap();
    dir
}

/// Lets `space` spend `usd` a day.
pub(crate) fn set_budget(state: &StateDir, space: SpaceId, usd: f64) {
    let budget = Budget {
        usd: Some(usd),
        tokens: None,
        per: BudgetPeriod::Day,
    };
    let database = SessionDatabase::open_state(state).unwrap();
    let spaces = database.spaces();
    spaces.changed(space, |space| space.limits.budget = Some(budget));
}

pub(crate) fn no_status() -> StatusFeed {
    StatusFeed::default()
}

/// A manual of an overview, a guide whose one section holds [`DOCS_TERM`]
/// and links to the overview, and a subpage of the guide.
pub(crate) fn docs() -> &'static Library {
    static GUIDE: LazyLock<String> = LazyLock::new(|| {
        format!(
            "---\ntitle: Guide\ndescription: Getting going.\n---\n\nRead [the overview](/docs/index/) first.\n\n## {DOCS_SECTION}\n\nThe shell {DOCS_TERM} is thirty seconds.\n"
        )
    });
    static LIBRARY: LazyLock<Library> = LazyLock::new(|| {
        Library::parse(
            [
                ("index.md", DOCS_OVERVIEW),
                (DOCS_GUIDE_FILE, GUIDE.as_str()),
                (DOCS_SUBPAGE_FILE, DOCS_SUBPAGE),
            ],
            DOCS_NAVIGATION,
        )
        .expect("valid docs fixture")
    });
    &LIBRARY
}

/// An HTTP/1.1 response with `status_and_headers` after the version and
/// `body` after the blank line.
pub(crate) fn raw_reply(status_and_headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status_and_headers}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// Where a stand-in for a server listens, the way the command line reaches
/// one: a socket on Unix, a loopback port on Windows.
pub(crate) struct Fake {
    url: ServerUrl,
    #[cfg(unix)]
    socket: PathBuf,
    #[cfg(unix)]
    _dir: TempDir,
}

impl Fake {
    pub(crate) fn record(&self, pid: u32) -> ServeRecord {
        ServeRecord {
            pid,
            version: VERSION.to_owned(),
            url: self.url.clone(),
            #[cfg(unix)]
            socket: self.socket.clone(),
            secret: Secret::generate().unwrap(),
        }
    }
}

#[cfg(unix)]
fn listen() -> (Fake, UnixListener) {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join(FAKE_SOCKET);
    let listener = UnixListener::bind(&socket).unwrap();
    let url = ServerUrl::from(
        TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .local_addr()
            .unwrap(),
    );
    let fake = Fake {
        url,
        socket,
        _dir: dir,
    };
    (fake, listener)
}

#[cfg(windows)]
fn listen() -> (Fake, TcpListener) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let url = ServerUrl::from(listener.local_addr().unwrap());
    (Fake { url }, listener)
}

/// A stand-in that died: on Unix its socket file stays behind.
pub(crate) fn closed() -> Fake {
    listen().0
}

/// Answers the first request with `reply`, or closes the connection when it
/// is `None`, then stops listening and reports that it was asked.
pub(crate) fn answer_once(reply: Option<String>) -> (Fake, Receiver<()>) {
    let (fake, listener) = listen();
    let (asked, was_asked) = mpsc::channel();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        read_head(&stream);
        if let Some(reply) = reply {
            stream.write_all(reply.as_bytes()).unwrap();
        }
        drop(stream);
        drop(listener);
        let _ = asked.send(());
    });
    (fake, was_asked)
}

/// Answers every request with `reply` for as long as the test runs.
pub(crate) fn answer_always(reply: String) -> Fake {
    let (fake, listener) = listen();
    thread::spawn(move || {
        for mut stream in listener.incoming().map_while(Result::ok) {
            read_head(&stream);
            stream.write_all(reply.as_bytes()).unwrap();
        }
    });
    fake
}

fn read_head(stream: impl Read) {
    let mut head = BufReader::new(stream).lines();
    while !head.next().unwrap().unwrap().is_empty() {}
}

/// One end of a pipe that says, each time a read finds nothing more to read,
/// how many bytes it had read by then.
pub(crate) struct ReadsWatched<S> {
    inner: S,
    read: usize,
    waiting: watch::Sender<Option<usize>>,
}

/// `end`, and what it says each time it waits for more to read.
pub(crate) fn reads_watched<S>(end: S) -> (ReadsWatched<S>, watch::Receiver<Option<usize>>) {
    let (waiting, waits) = watch::channel(None);
    let watched = ReadsWatched {
        inner: end,
        read: 0,
        waiting,
    };
    (watched, waits)
}

impl<S: SocketRead + Unpin> SocketRead for ReadsWatched<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buffer.filled().len();
        let polled = Pin::new(&mut self.inner).poll_read(context, buffer);
        match polled {
            Poll::Pending => {
                let read = self.read;
                self.waiting.send_replace(Some(read));
            }
            Poll::Ready(_) => self.read += buffer.filled().len() - before,
        }
        polled
    }
}

impl<S: SocketWrite + Unpin> SocketWrite for ReadsWatched<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(context, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(context)
    }
}

/// The frame a terminal's page opens its socket with: its id, the number of
/// its first input, the output to replay from, `-1` for output from now
/// on, and whether it takes output or frames of the screen.
pub(crate) fn terminal_hello(client: &str, seq: u64, cursor: i64, mode: &str) -> Vec<u8> {
    let hello =
        json!({ "hello": { "client": client, "seq": seq, "cursor": cursor, "mode": mode } });
    let mut frame = vec![CONTROL_TAG];
    frame.extend(serde_json::to_vec(&hello).unwrap_or_default());
    frame
}

/// The bytes a page's frame of `payload` bytes, shorter than 126, takes on
/// the wire.
#[cfg(unix)]
pub(crate) fn short_page_frame_bytes(payload: usize) -> usize {
    SHORT_FRAME_HEAD_BYTES + MASK_BYTES + payload
}

/// Sends pings with the largest payload, reading nothing, until their pongs
/// come to twice `bound` bytes or the server closes, then closes, and returns
/// how many bytes of pongs the server held for the page until then, of which
/// it read `read_before` bytes before the flood. It closes only once the server's end, as
/// `server_waits` says, has read every ping and waits for more, so no pong
/// to a ping still on its way counts as held.
pub(crate) async fn pongs_buffered_for_a_ping_flood<S: SocketRead + SocketWrite + Unpin>(
    page: &mut WebSocketStream<S>,
    bound: usize,
    mut server_waits: watch::Receiver<Option<usize>>,
    read_before: usize,
) -> usize {
    let pong_bytes = SHORT_FRAME_HEAD_BYTES + MAX_CONTROL_PAYLOAD;
    let ping_bytes = pong_bytes + MASK_BYTES;
    let mut pinged = read_before;
    for _ in 0..2 * bound / pong_bytes {
        let ping = Message::Ping(Bytes::from_static(&PING_PAYLOAD));
        if page.send(ping).await.is_err() {
            break;
        }
        pinged += ping_bytes;
    }
    let _ = time::timeout(
        CLIENT_TIMEOUT,
        server_waits.wait_for(|read| *read == Some(pinged)),
    )
    .await
    .expect(PINGS_NEVER_READ);
    let _ = page.send(Message::Close(None)).await;
    let mut buffered = 0;
    while let Some(Ok(message)) = page.next().await {
        if message.is_pong() {
            buffered += pong_bytes;
        }
    }
    buffered
}

/// Runs `test` again in a process of its own, with a config directory no
/// other test shares and `vars` set, as it writes `providers.toml`, and
/// fails unless the test printed [`OWN_CONFIG_DONE`] there at its end.
pub(crate) fn in_own_config(test: &str, vars: &[(&str, &str)]) {
    let config = TempDir::new().unwrap();
    let output = Command::new(env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env(OWN_CONFIG_ENV, config.path())
        .env(CONFIG_HOME_ENV, config.path())
        .envs(vars.iter().copied())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{test} failed in its own process: {output:?}"
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains(OWN_CONFIG_DONE),
        "{test} never ran to its end: {output:?}"
    );
}
