use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
#[cfg(unix)]
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use caudra_agent::worktree::Backend;
use caudra_storage::StateDir;
use caudra_storage::id::CaudraId;
use caudra_storage::sessions::{OpenSession, SessionLease};
use futures_lite::future;
use futures_lite::io::{AsyncBufReadExt, AsyncWriteExt};
use http::{HeaderMap, Method, StatusCode};
use reqwest::{Client, RequestBuilder};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::runtime::{Builder, Runtime};

use crate::acp_socket::{SOCKET_LIMITS, SocketLimits};
use crate::auth::{LOGIN_FRAGMENT, Secret};
use crate::instance::ServerUrl;
use crate::routes::{LOGIN_CODE_FIELD, LOGIN_PATH};
use crate::{
    AcpConnector, AcpInput, AcpOutput, AcpStopError, Holders, HostClaim, HostSessions, IdleClose,
    Limits, ListedSession, Projects, SERVE_LIMITS, ServeRecord, Server, StatusFeed,
    TerminalSessions, VERSION,
};

/// Long enough for any request a test makes, so a server that never answers
/// fails the test instead of hanging it.
const CLIENT_TIMEOUT: Duration = Duration::from_secs(30);
#[cfg(unix)]
const FAKE_SOCKET: &str = "fake.sock";
const TOKEN_FIELD: &str = "token";
/// The page every build serves, with or without the web UI.
pub(crate) const PAGE_PATH: &str = "/";
const WORKTREES_DIRECTORY: &str = "worktrees";
/// A login whose body never arrives, so the server is still reading it when
/// the connection reaches its lifetime, and drops it once the drain budget
/// after that has passed.
pub(crate) const UNFINISHED_BODY: &str = "POST /auth/login HTTP/1.1\r\nhost: 127.0.0.1\r\ncontent-type: application/json\r\ncontent-length: 64\r\n\r\n{\"code\":";
const VOLATILE_ROOT: &str = "volatile";

pub(crate) struct Reply {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: String,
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

    pub(crate) fn start_with(limits: Limits) -> Self {
        Self::start_serving(limits, SOCKET_LIMITS, echo())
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

    /// A server whose sessions go to a volatile root, as `--ephemeral` makes.
    pub(crate) fn start_ephemeral() -> Self {
        let state = TempDir::new().unwrap();
        let root = state.path().canonicalize().unwrap();
        let state_dir = StateDir::split(root.join(VOLATILE_ROOT), root);
        Self::start_over(
            state,
            state_dir,
            SERVE_LIMITS,
            SOCKET_LIMITS,
            echo(),
            projects_of,
            no_status(),
        )
    }

    fn start_full(
        limits: Limits,
        socket_limits: SocketLimits,
        acp: Arc<dyn AcpConnector>,
        projects: impl FnOnce(&StateDir) -> Projects,
        status: StatusFeed,
    ) -> Self {
        let state = TempDir::new().unwrap();
        let state_dir = StateDir::from_path(state.path().canonicalize().unwrap());
        Self::start_over(
            state,
            state_dir,
            limits,
            socket_limits,
            acp,
            projects,
            status,
        )
    }

    fn start_over(
        state: TempDir,
        state_dir: StateDir,
        limits: Limits,
        socket_limits: SocketLimits,
        acp: Arc<dyn AcpConnector>,
        projects: impl FnOnce(&StateDir) -> Projects,
        status: StatusFeed,
    ) -> Self {
        let any_port = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
        let projects = projects(&state_dir);
        Self {
            server: Server::start(
                any_port,
                state_dir.clone(),
                None,
                limits,
                socket_limits,
                acp,
                projects,
                status,
            )
            .unwrap(),
            state_dir,
            client: Client::builder()
                .no_proxy()
                .timeout(CLIENT_TIMEOUT)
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

    pub(crate) fn send(
        &self,
        method: Method,
        path: &str,
        build: impl FnOnce(RequestBuilder) -> RequestBuilder,
    ) -> Reply {
        let request = build(self.request(method, path));
        self.runtime.block_on(async {
            let response = request.send().await.unwrap();
            Reply {
                status: response.status(),
                headers: response.headers().clone(),
                body: response.text().await.unwrap(),
            }
        })
    }

    pub(crate) fn login_code(&self) -> String {
        let url = self.server.login_url().unwrap();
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
}

/// Stands in for the ACP host: writes each line it reads back twice in one
/// write, as the host batches frames, reports each client whose input
/// ended, and says it has `open` open, of which `stopping` still stop.
pub(crate) struct Echo {
    detached: Sender<()>,
    open: Vec<OpenSession>,
    stopping: Vec<CaudraId>,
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
        stopping: Vec<CaudraId>,
    ) -> (Arc<Self>, Receiver<()>) {
        let (detached, detaches) = mpsc::channel();
        let echo = Self {
            detached,
            open,
            stopping,
        };
        (Arc::new(echo), detaches)
    }
}

impl HostSessions for Echo {
    fn open_sessions(&self) -> Option<Vec<OpenSession>> {
        Some(self.open.clone())
    }

    fn claim(&self, _: &Path) -> Option<HostClaim> {
        Some(HostClaim::new(|_| IdleClose::Closed))
    }

    fn stopping(&self, sessions: &[CaudraId]) -> Vec<CaudraId> {
        sessions
            .iter()
            .copied()
            .filter(|session| self.stopping.contains(session))
            .collect()
    }
}

impl AcpConnector for Echo {
    fn connect(&self, mut input: AcpInput, mut output: AcpOutput) {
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
        Some(HostClaim::new(|_| IdleClose::Closed))
    }

    fn stopping(&self, _: &[CaudraId]) -> Vec<CaudraId> {
        Vec::new()
    }
}

impl AcpConnector for Stops {
    fn connect(&self, _: AcpInput, _: AcpOutput) {}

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
    closed: Mutex<Vec<CaudraId>>,
    stops_when_asked: AtomicBool,
    answers: Mutex<Option<IdleClose>>,
    stopping: AtomicBool,
    taken_once_claimed: AtomicBool,
    taken: AtomicBool,
    claimed: Mutex<Vec<PathBuf>>,
    claims_made: AtomicUsize,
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
    pub(crate) fn closed(&self) -> Vec<CaudraId> {
        self.state.closed.lock().unwrap().clone()
    }
}

impl FakeClaim {
    fn close_idle(&self, sessions: &[CaudraId]) -> IdleClose {
        let state = &self.state;
        if state.stops_when_asked.load(Ordering::SeqCst) {
            state.stopping.store(true, Ordering::SeqCst);
        }
        if state.stopping.load(Ordering::SeqCst) {
            return IdleClose::Stopping;
        }
        let mut hosted = state.hosted.lock().unwrap();
        let asked = |session: &Hosted| sessions.contains(&session.open.id);
        let held = |holding: fn(&Hosted) -> bool| -> Vec<CaudraId> {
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

    fn stopping(&self, sessions: &[CaudraId]) -> Vec<CaudraId> {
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
        Some(HostClaim::new(move |sessions| held.close_idle(sessions)))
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

pub(crate) fn projects_hosted_by(state_dir: &StateDir, host: Arc<FakeHost>) -> Projects {
    let worktrees = state_dir.persistent_path().join(WORKTREES_DIRECTORY);
    Projects::new(state_dir.clone(), Backend::git(Some(worktrees)), host)
}

/// Lists no session in a terminal.
struct NoTerminals;

impl TerminalSessions for NoTerminals {
    fn listed(&self) -> Vec<ListedSession> {
        Vec::new()
    }
}

pub(crate) fn no_status() -> StatusFeed {
    StatusFeed::new(Arc::new(NoTerminals))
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
