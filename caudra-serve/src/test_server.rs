use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
#[cfg(unix)]
use std::os::unix::net::UnixListener;
#[cfg(unix)]
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

use caudra_storage::StateDir;
use caudra_storage::sessions::OpenSession;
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
    AcpConnector, AcpInput, AcpOutput, AcpStopError, HostSessions, Limits, SERVE_LIMITS,
    ServeRecord, Server, VERSION,
};

/// Long enough for any request a test makes, so a server that never answers
/// fails the test instead of hanging it.
const CLIENT_TIMEOUT: Duration = Duration::from_secs(30);
#[cfg(unix)]
const FAKE_SOCKET: &str = "fake.sock";
const TOKEN_FIELD: &str = "token";
/// The page every build serves, with or without the web UI.
pub(crate) const PAGE_PATH: &str = "/";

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
        let any_port = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
        let state = TempDir::new().unwrap();
        let state_dir = StateDir::from_path(state.path().to_path_buf());
        Self {
            server: Server::start(
                any_port,
                state_dir.clone(),
                None,
                limits,
                socket_limits,
                acp,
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

    pub(crate) fn send(
        &self,
        method: Method,
        path: &str,
        build: impl FnOnce(RequestBuilder) -> RequestBuilder,
    ) -> Reply {
        let request = build(
            self.client
                .request(method, format!("{}{path}", self.server.url())),
        );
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
/// ended, and says it has `open` open.
pub(crate) struct Echo {
    detached: Sender<()>,
    open: Vec<OpenSession>,
}

impl Echo {
    pub(crate) fn new() -> (Arc<Self>, Receiver<()>) {
        Self::hosting(Vec::new())
    }

    pub(crate) fn hosting(open: Vec<OpenSession>) -> (Arc<Self>, Receiver<()>) {
        let (detached, detaches) = mpsc::channel();
        (Arc::new(Self { detached, open }), detaches)
    }
}

impl HostSessions for Echo {
    fn open_sessions(&self) -> Vec<OpenSession> {
        self.open.clone()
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

pub(crate) fn echo() -> Arc<dyn AcpConnector> {
    Echo::new().0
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
