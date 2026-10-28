//! `POST /control/follow`: a terminal that holds sessions upgrades this
//! request to stream their turns, so a browser follows them live. Only the
//! terminal sends here; the server answers on its connection with a welcome
//! and the sessions a browser follows, and never opens one of its own.
//!
//! On Unix a terminal follows over the control socket, whose peer it knows
//! by process, with the secret; on Windows over the server's follow pipe,
//! which only this user may open, and whose client it knows by process and
//! user. Either way the hello must name that process, and each session it
//! holds that process's lease.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use axum::Extension;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::response::{IntoResponse, Response};
#[cfg(windows)]
use caudra_agent::follow::PIPE_PREFIX;
#[cfg(windows)]
use caudra_agent::follow::pipe::{UserOnly, client_pid, same_user};
use caudra_agent::follow::{
    FOLLOW_PROTOCOL_VERSION, FOLLOW_UPGRADE, FollowHub, FrameError, HELLO_FIRST, LEASE_NOT_HELD,
    LEASE_RECHECK, MAX_HELD_SESSIONS, NOT_THE_PEER, NOT_THIS_USER, PeerMismatch, RefusedSession,
    ServerFrame, TOO_MANY_SESSIONS, TerminalFrame, TerminalLink, UNSUPPORTED_VERSION, decode_frame,
    encode_frame, frame_length, peer_mismatch,
};
use caudra_storage::StateDir;
use caudra_storage::id::CaudraId;
use caudra_storage::sessions::session_holder;
use http::header::{CONNECTION, UPGRADE};
use http::{HeaderMap, HeaderValue, StatusCode};
use hyper::upgrade::Upgraded;
#[cfg(unix)]
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
#[cfg(unix)]
use tokio::net::UnixStream;
#[cfg(windows)]
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use tokio::sync::mpsc;
use tokio::time::MissedTickBehavior;
use tokio::{task, time};
use tokio_util::sync::CancellationToken;

use crate::Peer;
use crate::routes::AppState;

pub(crate) use caudra_agent::follow::FOLLOW_PATH;

const CONNECTION_UPGRADE: &str = "upgrade";
const NOT_AN_UPGRADE: &str = "This route takes only an upgrade to caudra-follow\n";
const NOT_FOLLOWING: &str = "This server follows no terminal sessions\n";
#[cfg(unix)]
const CONTROL_ONLY: &str = "Follow over the server's control socket\n";
#[cfg(windows)]
const CONTROL_ONLY: &str = "Follow over the server's follow pipe\n";
/// How long a terminal may take to say hello once upgraded.
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
/// How long an answer may wait on a terminal that stopped reading.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const LENGTH_BYTES: usize = 4;
/// Frames read from a terminal ahead of the one being handed on.
const INCOMING_FRAMES: usize = 16;
/// The first pause before the follow pipe tries again for an instance the
/// system refused, which doubles up to the last.
#[cfg(windows)]
const FIRST_PIPE_RETRY: Duration = Duration::from_millis(100);
#[cfg(windows)]
const MAX_PIPE_RETRY: Duration = Duration::from_secs(10);

/// Upgrades a terminal's request, then takes what it streams.
pub(crate) async fn upgrade(
    State(state): State<Arc<AppState>>,
    Extension(peer): Extension<Peer>,
    mut request: Request,
) -> Response {
    if !asks_to_follow(request.headers()) {
        return (StatusCode::BAD_REQUEST, NOT_AN_UPGRADE).into_response();
    }
    if !on_the_control_channel(&peer) {
        return (StatusCode::FORBIDDEN, CONTROL_ONLY).into_response();
    }
    let Some(hub) = state.sockets.host().follow_hub() else {
        return (StatusCode::NOT_FOUND, NOT_FOLLOWING).into_response();
    };
    let upgrading = hyper::upgrade::on(&mut request);
    let state_dir = state.state_dir.clone();
    let stop = state.stop.clone();
    tokio::spawn(async move {
        match upgrading.await {
            Ok(upgraded) => {
                if let Err(error) = follow_upgraded(upgraded, hub, state_dir, stop).await {
                    tracing::debug!(%error, "a terminal's follow connection ended");
                }
            }
            Err(error) => tracing::debug!(%error, "a follow upgrade did not finish"),
        }
    });
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
    let headers = response.headers_mut();
    headers.insert(UPGRADE, HeaderValue::from_static(FOLLOW_UPGRADE));
    headers.insert(CONNECTION, HeaderValue::from_static(CONNECTION_UPGRADE));
    response
}

fn asks_to_follow(headers: &HeaderMap) -> bool {
    let names = |name, token: &str| {
        headers.get_all(name).iter().any(|value| {
            value.to_str().is_ok_and(|value| {
                value
                    .split(',')
                    .any(|part| part.trim().eq_ignore_ascii_case(token))
            })
        })
    };
    names(CONNECTION, CONNECTION_UPGRADE) && names(UPGRADE, FOLLOW_UPGRADE)
}

#[cfg(unix)]
fn on_the_control_channel(peer: &Peer) -> bool {
    matches!(peer, Peer::ControlSocket)
}

/// Windows has no control socket: terminals follow over the follow pipe.
#[cfg(windows)]
fn on_the_control_channel(_: &Peer) -> bool {
    false
}

/// The process at the other end of a follow connection, as the operating
/// system says, and whether it runs as this user.
struct PeerProcess {
    pid: Option<u32>,
    same_user: bool,
}

/// Follows the terminal at the other end of an upgraded control socket,
/// which this user alone may connect to.
#[cfg(unix)]
async fn follow_upgraded(
    upgraded: Upgraded,
    hub: Arc<FollowHub>,
    state_dir: StateDir,
    stop: CancellationToken,
) -> Result<(), FrameError> {
    let (stream, pid) = peer_pid(upgraded)?;
    let peer = PeerProcess {
        pid,
        same_user: true,
    };
    follow(stream, peer, hub, state_dir, stop).await
}

/// Windows refuses the route before any upgrade: terminals follow over the
/// follow pipe.
#[cfg(windows)]
async fn follow_upgraded(
    _: Upgraded,
    _: Arc<FollowHub>,
    _: StateDir,
    _: CancellationToken,
) -> Result<(), FrameError> {
    Err(io::Error::other(CONTROL_ONLY).into())
}

/// The process at the other end of an upgraded control socket.
#[cfg(unix)]
fn peer_pid(upgraded: Upgraded) -> Result<(UnixStream, Option<u32>), FrameError> {
    let parts = upgraded
        .downcast::<TokioIo<UnixStream>>()
        .map_err(|_| io::Error::other(HELLO_FIRST))?;
    if !parts.read_buf.is_empty() {
        return Err(io::Error::other(HELLO_FIRST).into());
    }
    let stream = parts.io.into_inner();
    let pid = stream
        .peer_cred()?
        .pid()
        .and_then(|pid| u32::try_from(pid).ok());
    Ok((stream, pid))
}

/// The server's follow pipe on Windows: its name, which the serve record
/// publishes, the instance a terminal connects to next, who may open it,
/// and the hub it streams to.
#[cfg(windows)]
pub(crate) struct FollowPipe {
    pub(crate) name: String,
    next: NamedPipeServer,
    security: UserOnly,
    hub: Arc<FollowHub>,
}

#[cfg(windows)]
impl FollowPipe {
    /// Creates the first instance of a pipe of a random name, refused when
    /// another process created one of that name first, from this machine
    /// alone, and only this user may open it. It must be called within the
    /// server's runtime.
    pub(crate) fn create(hub: Arc<FollowHub>) -> io::Result<Self> {
        let name = format!("{PIPE_PREFIX}{}", CaudraId::generate());
        let mut security = UserOnly::new()?;
        let next = instance(&name, &mut security, true)?;
        Ok(Self {
            name,
            next,
            security,
            hub,
        })
    }

    /// Takes each terminal that connects, until a stop. The next instance
    /// is created while the connected one still holds the pipe's name.
    pub(crate) async fn serve(mut self, state_dir: StateDir, stop: CancellationToken) {
        loop {
            tokio::select! {
                () = stop.cancelled() => return,
                connected = self.next.connect() => {
                    let Some(next) = self.another(&stop).await else {
                        return;
                    };
                    let client = std::mem::replace(&mut self.next, next);
                    if let Err(error) = connected {
                        tracing::debug!(%error, "a terminal left the follow pipe before it was taken");
                        continue;
                    }
                    tokio::spawn(follow_pipe(client, Arc::clone(&self.hub), state_dir.clone(), stop.clone()));
                }
            }
        }
    }

    /// Another instance of the pipe, tried again after a growing pause
    /// while the system refuses one, until a stop.
    async fn another(&mut self, stop: &CancellationToken) -> Option<NamedPipeServer> {
        let mut pause = FIRST_PIPE_RETRY;
        loop {
            match instance(&self.name, &mut self.security, false) {
                Ok(next) => return Some(next),
                Err(error) => {
                    tracing::warn!(%error, retry_in = ?pause, "the follow pipe could not take another terminal");
                }
            }
            tokio::select! {
                () = stop.cancelled() => return None,
                () = time::sleep(pause) => {}
            }
            pause = (pause * 2).min(MAX_PIPE_RETRY);
        }
    }
}

/// One more instance of the follow pipe `name`.
#[cfg(windows)]
fn instance(name: &str, security: &mut UserOnly, first: bool) -> io::Result<NamedPipeServer> {
    let mut options = ServerOptions::new();
    options
        .first_pipe_instance(first)
        .reject_remote_clients(true);
    // SAFETY: the attributes live in `security` through the call.
    unsafe { options.create_with_security_attributes_raw(name, security.attributes()) }
}

/// Follows the terminal connected to `client`, which the system names.
#[cfg(windows)]
async fn follow_pipe(
    client: NamedPipeServer,
    hub: Arc<FollowHub>,
    state_dir: StateDir,
    stop: CancellationToken,
) {
    let pid = client_pid(&client).ok();
    let peer = PeerProcess {
        pid,
        same_user: pid.is_some_and(|pid| same_user(pid).unwrap_or(false)),
    };
    if let Err(error) = follow(client, peer, hub, state_dir, stop).await {
        tracing::debug!(%error, "a terminal's follow connection ended");
    }
}

async fn follow(
    io: impl AsyncRead + AsyncWrite + Send + 'static,
    peer: PeerProcess,
    hub: Arc<FollowHub>,
    state_dir: StateDir,
    stop: CancellationToken,
) -> Result<(), FrameError> {
    let (mut reader, mut writer) = tokio::io::split(io);
    let hello = time::timeout(HELLO_TIMEOUT, read(&mut reader))
        .await
        .map_err(|_| io::Error::other(HELLO_FIRST))??;
    let TerminalFrame::Hello {
        version,
        pid,
        sessions,
    } = hello
    else {
        return refuse(&mut writer, HELLO_FIRST).await;
    };
    if let Some(reason) = refusal(version, pid, &peer, &sessions) {
        return refuse(&mut writer, reason).await;
    }
    let link = match hub.attach(pid) {
        Ok(link) => link,
        Err(refused) => return refuse(&mut writer, &refused.to_string()).await,
    };
    let refused = hold(&link, leases(&state_dir, pid), sessions).await;
    let mut told = link.followed();
    told.sort_unstable();
    write(
        &mut writer,
        &ServerFrame::Welcome {
            followed: told.clone(),
            refused,
        },
    )
    .await?;
    let mut recheck = time::interval(LEASE_RECHECK);
    recheck.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let (frames, mut incoming) = mpsc::channel(INCOMING_FRAMES);
    let _reading = Aborting(tokio::spawn(async move {
        loop {
            let frame = read(&mut reader).await;
            let ended = frame.is_err();
            if frames.send(frame).await.is_err() || ended {
                return;
            }
        }
    }));
    loop {
        tokio::select! {
            () = stop.cancelled() => return Ok(()),
            _ = recheck.tick() => revalidate(&link, leases(&state_dir, link.pid())).await,
            changed = link.changes().recv_async() => {
                if changed.is_err() {
                    return Ok(());
                }
                revalidate(&link, leases(&state_dir, link.pid())).await;
                let mut followed = link.followed();
                followed.sort_unstable();
                if followed != told {
                    write(&mut writer, &ServerFrame::Followed { sessions: followed.clone(), refused: Vec::new() }).await?;
                    told = followed;
                }
            }
            frame = incoming.recv() => match frame.ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?? {
                TerminalFrame::Event { session, incarnation, epoch, event } => link.publish(session, incarnation, epoch, event),
                TerminalFrame::Begin { session, incarnation } => {
                    let found = Found(read_leases(leases(&state_dir, link.pid()), vec![session]).await);
                    if found.of(Lease::Its).contains(&session) {
                        link.begin(session, incarnation);
                    } else {
                        link.revoke(&found.of(Lease::Another));
                        link.suspend(&found.of(Lease::Unread));
                        let mut followed = link.followed();
                        followed.sort_unstable();
                        write(&mut writer, &ServerFrame::Followed { sessions: followed.clone(), refused: Vec::new() }).await?;
                        told = followed;
                    }
                }
                TerminalFrame::Hold { sessions } => {
                    if sessions.len() > MAX_HELD_SESSIONS {
                        return refuse(&mut writer, TOO_MANY_SESSIONS).await;
                    }
                    let refused = hold(&link, leases(&state_dir, link.pid()), sessions).await;
                    let mut followed = link.followed();
                    followed.sort_unstable();
                    write(&mut writer, &ServerFrame::Followed { sessions: followed.clone(), refused }).await?;
                    told = followed;
                }
                TerminalFrame::Hello { .. } => return refuse(&mut writer, HELLO_FIRST).await,
            },
        }
    }
}

/// Stops reading a terminal once its connection is let go.
struct Aborting(task::JoinHandle<()>);

impl Drop for Aborting {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Why a hello is refused as a whole, if it is: another protocol, a process
/// other than the peer, or too many sessions.
fn refusal(
    version: u32,
    pid: u32,
    peer: &PeerProcess,
    sessions: &[CaudraId],
) -> Option<&'static str> {
    if version != FOLLOW_PROTOCOL_VERSION {
        return Some(UNSUPPORTED_VERSION);
    }
    match peer_mismatch(peer.pid, pid, peer.same_user) {
        Some(PeerMismatch::OtherProcess) => return Some(NOT_THE_PEER),
        Some(PeerMismatch::OtherUser) => return Some(NOT_THIS_USER),
        None => {}
    }
    (sessions.len() > MAX_HELD_SESSIONS).then_some(TOO_MANY_SESSIONS)
}

/// Holds those of `sessions` whose lease `read` finds the terminal's
/// process's, sets aside those whose lease it cannot read, which a recheck
/// holds once it can, and names refused those another process holds.
async fn hold(
    link: &TerminalLink,
    read: impl Fn(CaudraId) -> Lease + Send + 'static,
    sessions: Vec<CaudraId>,
) -> Vec<RefusedSession> {
    let found = Found(read_leases(read, sessions).await);
    link.hold(&found.of(Lease::Its), &found.of(Lease::Unread));
    found
        .of(Lease::Another)
        .into_iter()
        .map(|session| RefusedSession {
            session,
            reason: LEASE_NOT_HELD.to_owned(),
        })
        .collect()
}

/// What `read` finds of each of `sessions`, off the runtime; a read that
/// panicked found none of them readable.
async fn read_leases(
    read: impl Fn(CaudraId) -> Lease + Send + 'static,
    sessions: Vec<CaudraId>,
) -> Vec<(CaudraId, Lease)> {
    let unread: Vec<(CaudraId, Lease)> = sessions.iter().map(|&id| (id, Lease::Unread)).collect();
    task::spawn_blocking(move || sessions.into_iter().map(|id| (id, read(id))).collect())
        .await
        .unwrap_or(unread)
}

/// The leases a read found, by session.
struct Found(Vec<(CaudraId, Lease)>);

impl Found {
    fn of(&self, lease: Lease) -> Vec<CaudraId> {
        self.0
            .iter()
            .filter(|(_, found)| *found == lease)
            .map(|&(id, _)| id)
            .collect()
    }
}

/// What reading a session's lease found of a terminal's process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lease {
    Its,
    /// Another process holds it.
    Another,
    /// Nobody holds it, or it could not be read.
    Unread,
}

/// Reads the lease of each session the terminal claims that a browser
/// follows or that was set aside, before each answer about what is followed
/// and each recheck: a session another process holds is lost for good, one
/// whose lease does not read as its process's is set aside, its follower
/// dropping what it streamed, and one set aside whose lease reads as its
/// process's again is held again. So a process that let go of a lease but
/// kept its connection streams nothing more of it, and none starts
/// streaming a session it no longer holds.
async fn revalidate(link: &TerminalLink, read: impl Fn(CaudraId) -> Lease + Send + 'static) {
    let claimed = link.rechecked();
    if claimed.is_empty() {
        return;
    }
    let found = Found(read_leases(read, claimed).await);
    let (another, unread) = (found.of(Lease::Another), found.of(Lease::Unread));
    if !another.is_empty() || !unread.is_empty() {
        tracing::debug!(
            ?another,
            ?unread,
            pid = link.pid(),
            "a terminal's process does not hold the leases it claims"
        );
    }
    link.revoke(&another);
    link.suspend(&unread);
    link.restore(&found.of(Lease::Its));
}

fn leases(state_dir: &StateDir, pid: u32) -> impl Fn(CaudraId) -> Lease + Send + 'static {
    let state_dir = state_dir.clone();
    move |session| lease(&state_dir, session, pid)
}

fn lease(state_dir: &StateDir, session: CaudraId, pid: u32) -> Lease {
    match session_holder(state_dir, session, LEASE_RECHECK)
        .ok()
        .flatten()
        .and_then(|held| held.pid)
    {
        Some(holder) if holder == pid => Lease::Its,
        Some(_) => Lease::Another,
        None => Lease::Unread,
    }
}

async fn refuse(writer: &mut (impl AsyncWrite + Unpin), reason: &str) -> Result<(), FrameError> {
    tracing::debug!(reason, "refused a terminal's follow connection");
    write(
        writer,
        &ServerFrame::Refused {
            reason: reason.to_owned(),
        },
    )
    .await
}

async fn read(reader: &mut (impl AsyncRead + Unpin)) -> Result<TerminalFrame, FrameError> {
    let mut header = [0; LENGTH_BYTES];
    reader.read_exact(&mut header).await?;
    let mut body = vec![0; frame_length(header)?];
    reader.read_exact(&mut body).await?;
    decode_frame(&body)
}

async fn write(
    writer: &mut (impl AsyncWrite + Unpin),
    frame: &ServerFrame,
) -> Result<(), FrameError> {
    let bytes = encode_frame(frame)?;
    time::timeout(WRITE_TIMEOUT, writer.write_all(&bytes))
        .await
        .map_err(io::Error::from)??;
    Ok(())
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const PID: u32 = 4242;
    const OTHER_PID: u32 = 4243;
    const PANICKED_READ: &str = "the lease read panicked";

    #[test_case(FOLLOW_PROTOCOL_VERSION + 1, Some(PID), true, 1, Some(UNSUPPORTED_VERSION) ; "another_version")]
    #[test_case(FOLLOW_PROTOCOL_VERSION, Some(PID), true, MAX_HELD_SESSIONS + 1, Some(TOO_MANY_SESSIONS) ; "too_many_sessions")]
    #[test_case(FOLLOW_PROTOCOL_VERSION, Some(PID), true, MAX_HELD_SESSIONS, None ; "as_many_sessions_as_allowed")]
    #[test_case(FOLLOW_PROTOCOL_VERSION, Some(OTHER_PID), true, 1, Some(NOT_THE_PEER) ; "another_process")]
    #[test_case(FOLLOW_PROTOCOL_VERSION, None, true, 1, Some(NOT_THE_PEER) ; "an_unknown_peer")]
    #[test_case(FOLLOW_PROTOCOL_VERSION, Some(PID), false, 1, Some(NOT_THIS_USER) ; "another_user")]
    fn a_hello_is_refused_whole_only_for_its_version_its_peer_or_its_size(
        version: u32,
        pid: Option<u32>,
        same_user: bool,
        sessions: usize,
        refused: Option<&str>,
    ) {
        let sessions: Vec<CaudraId> = (0..sessions).map(|_| CaudraId::generate()).collect();
        let peer = PeerProcess { pid, same_user };

        assert_eq!(refusal(version, PID, &peer, &sessions), refused);
    }

    /// R5-Y4: a session whose lease failed to read once is set aside, its
    /// follower dropping what the terminal streamed, and held again once
    /// its lease reads as the terminal's process's, though the terminal
    /// never said it holds it anew; one another process holds is lost for
    /// good.
    #[tokio::test]
    async fn a_lease_that_failed_to_read_once_is_held_again_once_it_reads() {
        let hub = FollowHub::new();
        let (unread, taken) = (CaudraId::generate(), CaudraId::generate());
        let followers = [hub.follow(unread).unwrap(), hub.follow(taken).unwrap()];
        let link = hub.attach(PID).unwrap();
        link.hold(&[unread, taken], &[]);

        revalidate(&link, move |id| {
            if id == unread {
                Lease::Unread
            } else {
                Lease::Another
            }
        })
        .await;
        let lost = followers
            .each_ref()
            .map(|follower| (follower.held(), follower.take_revoked()));
        revalidate(&link, |_| Lease::Its).await;

        assert_eq!(lost, [(false, true), (false, true)]);
        assert_eq!(link.followed(), [unread]);
        assert_eq!(followers.map(|follower| follower.held()), [true, false]);
    }

    /// R6-Z4: a session whose lease failed to read as the terminal said it
    /// holds it is set aside, not refused, and held once a recheck reads
    /// the lease as its process's, though the terminal never says so anew.
    #[tokio::test]
    async fn a_lease_unread_at_hold_is_held_once_a_recheck_reads_it() {
        let hub = FollowHub::new();
        let session = CaudraId::generate();
        let follower = hub.follow(session).unwrap();
        let link = hub.attach(PID).unwrap();

        let refused = hold(&link, |_| Lease::Unread, vec![session]).await;
        let aside = (link.followed(), follower.held());
        revalidate(&link, |_| Lease::Its).await;

        assert_eq!(refused, []);
        assert_eq!(aside, (Vec::new(), false));
        assert_eq!(link.followed(), [session]);
        assert!(follower.held());
    }

    /// R6-Z4: a terminal whose hold raced the lease, read as its own just
    /// before the process that holds it took it, displaces the one holding
    /// the session only until each rechecks: the holder of the lease ends up
    /// streaming it.
    #[tokio::test]
    async fn a_stale_hold_gives_way_to_the_holder_of_the_lease() {
        let hub = FollowHub::new();
        let session = CaudraId::generate();
        let follower = hub.follow(session).unwrap();
        let holder = hub.attach(PID).unwrap();
        let stale = hub.attach(OTHER_PID).unwrap();
        hold(&holder, |_| Lease::Its, vec![session]).await;

        hold(&stale, |_| Lease::Its, vec![session]).await;
        revalidate(&stale, |_| Lease::Another).await;
        revalidate(&holder, |_| Lease::Its).await;

        assert_eq!(holder.followed(), [session]);
        assert!(stale.followed().is_empty());
        assert!(follower.held());
    }

    /// R6-Z4: a lease read that panicked read none of the claims, which are
    /// set aside rather than left held.
    #[tokio::test]
    async fn a_lease_read_that_panicked_sets_every_claim_aside() {
        let hub = FollowHub::new();
        let session = CaudraId::generate();
        let follower = hub.follow(session).unwrap();
        let link = hub.attach(PID).unwrap();
        link.hold(&[session], &[]);
        link.begin(session, 0);

        revalidate(&link, |_| panic!("{PANICKED_READ}")).await;

        assert!(link.followed().is_empty());
        assert!(follower.take_revoked());
    }

    #[cfg(unix)]
    mod served {
        use std::env;
        use std::fs::{self, Permissions};
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::{IpAddr, Ipv4Addr, SocketAddr};
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::UnixStream as Socket;
        use std::path::{Path, PathBuf};
        use std::process::{self, Child, Command, Stdio};
        use std::thread;
        use std::time::Instant;

        use caudra_agent::AgentEvent;
        use caudra_agent::follow::{Epoch, FollowClient, FollowEvent, FollowTiming, StreamEvent};
        use caudra_storage::serve_record::{read_serve_record, serve_record_path};
        use caudra_storage::sessions::{OpenSession, SessionLease};
        use tempfile::TempDir;

        use super::super::*;
        use crate::test_server::{no_status, projects_of};
        use crate::{
            Access, AcpConnector, AcpInput, AcpOutput, AcpStopError, Claim, HostClaim,
            HostSessions, Instance, ServeRecord, Server,
        };

        const ANY_PORT: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        const PRIVATE_MODE: u32 = 0o700;
        const CLAIM_BUDGET: Duration = Duration::from_secs(5);
        const WAIT: Duration = Duration::from_secs(60);
        const QUICK: FollowTiming = FollowTiming {
            discovery: Duration::from_millis(5),
            reconnect_first: Duration::from_millis(1),
            reconnect_max: Duration::from_millis(5),
            write_timeout: Duration::from_secs(60),
            handshake: Duration::from_secs(60),
        };
        const HEAD_END: &[u8] = b"\r\n\r\n";
        const SWITCHED: &[u8] = b"HTTP/1.1 101";
        const NEVER_STREAMED: &str = "the terminal never streamed";
        const HOLDER_TEST: &str = "follow::tests::served::lease_holder_process";
        const HOLDER_DIR_ENV: &str = "CAUDRA_TEST_LEASE_HOLDER_DIR";
        const HOLDER_ID_ENV: &str = "CAUDRA_TEST_LEASE_HOLDER_ID";
        const HOLDER_READY: &str = "lease held";
        const HOLDER_GONE: &str = "the lease holder ended before it held the lease";
        const STILL_HELD: &str = "the terminal still holds a session whose lease it let go of";

        /// A host that hosts nothing and follows what terminals stream.
        struct Follows(Arc<FollowHub>);

        impl HostSessions for Follows {
            fn open_sessions(&self) -> Option<Vec<OpenSession>> {
                Some(Vec::new())
            }

            fn claim(&self, _: &Path) -> Option<HostClaim> {
                None
            }
        }

        impl AcpConnector for Follows {
            fn connect(&self, _: AcpInput, _: AcpOutput, _: usize) -> Option<u64> {
                None
            }

            fn follow_hub(&self) -> Option<Arc<FollowHub>> {
                Some(Arc::clone(&self.0))
            }

            fn shutdown(&self) -> Result<(), AcpStopError> {
                Ok(())
            }
        }

        /// A server of a state directory of its own, published as
        /// `caudra serve` publishes it, whose host follows into `hub`.
        struct Serving {
            hub: Arc<FollowHub>,
            state_dir: StateDir,
            _server: Server,
            _state: TempDir,
        }

        impl Serving {
            fn start() -> Self {
                let state = TempDir::new().unwrap();
                fs::set_permissions(state.path(), Permissions::from_mode(PRIVATE_MODE)).unwrap();
                let state_dir = StateDir::from_path(state.path().to_path_buf());
                let Claim::Won(instance) = Instance::claim(&state_dir, CLAIM_BUDGET).unwrap()
                else {
                    panic!("another server holds a fresh state directory");
                };
                let hub = FollowHub::new();
                let server = instance
                    .serve(
                        ANY_PORT,
                        Access::default(),
                        Arc::new(Follows(Arc::clone(&hub))),
                        projects_of(&state_dir),
                        no_status(),
                    )
                    .unwrap();
                Self {
                    hub,
                    state_dir,
                    _server: server,
                    _state: state,
                }
            }

            /// Connects as a terminal over the control socket and says
            /// `hello`, and returns the connection and the server's answer.
            fn terminal(&self, hello: &TerminalFrame) -> (Socket, ServerFrame) {
                let record: ServeRecord = read_serve_record(&serve_record_path(&self.state_dir))
                    .unwrap()
                    .expect("the server published its record");
                let mut socket = Socket::connect(&record.socket).unwrap();
                socket.set_read_timeout(Some(WAIT)).unwrap();
                let request = format!(
                    "POST {FOLLOW_PATH} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {}\r\nConnection: Upgrade\r\nUpgrade: {FOLLOW_UPGRADE}\r\nContent-Length: 0\r\n\r\n",
                    record.secret.expose()
                );
                socket.write_all(request.as_bytes()).unwrap();
                let mut head = Vec::new();
                let mut byte = [0];
                while !head.ends_with(HEAD_END) {
                    socket.read_exact(&mut byte).unwrap();
                    head.push(byte[0]);
                }
                assert!(
                    head.starts_with(SWITCHED),
                    "{}",
                    String::from_utf8_lossy(&head)
                );
                socket.write_all(&encode_frame(hello).unwrap()).unwrap();
                let answer = answer(&mut socket);
                (socket, answer)
            }
        }

        fn answer(socket: &mut Socket) -> ServerFrame {
            let mut header = [0; LENGTH_BYTES];
            socket.read_exact(&mut header).unwrap();
            let mut body = vec![0; frame_length(header).unwrap()];
            socket.read_exact(&mut body).unwrap();
            decode_frame(&body).unwrap()
        }

        fn hello(pid: u32, sessions: Vec<CaudraId>) -> TerminalFrame {
            TerminalFrame::Hello {
                version: FOLLOW_PROTOCOL_VERSION,
                pid,
                sessions,
            }
        }

        fn lease_not_held(session: CaudraId) -> RefusedSession {
            RefusedSession {
                session,
                reason: LEASE_NOT_HELD.to_owned(),
            }
        }

        /// A terminal finds the server by its record, says hello over the
        /// control socket, and streams the session it holds to the follower.
        #[test]
        fn a_terminal_streams_the_session_it_holds_over_the_control_socket() {
            let serving = Serving::start();
            let held = CaudraId::generate();
            let _lease = SessionLease::acquire(&serving.state_dir, held).unwrap();
            let followed = serving.hub.follow(held).unwrap();

            let client = FollowClient::start_with(
                serve_record_path(&serving.state_dir),
                QUICK,
                Box::new(move || vec![held]),
            );
            assert_eq!(
                followed.events().recv_timeout(WAIT).map(|told| told.event),
                Ok(FollowEvent::Held)
            );
            let deadline = Instant::now() + WAIT;
            assert_eq!(
                followed.events().recv_timeout(WAIT).map(|told| told.event),
                Ok(FollowEvent::Held)
            );
            while !client.streaming() {
                assert!(Instant::now() < deadline, "{NEVER_STREAMED}");
                thread::yield_now();
            }
            let message = CaudraId::generate();
            client.observe(
                held,
                &AgentEvent::MessageStarted {
                    id: message,
                    model: String::new(),
                    thinking: None,
                },
                None,
                Epoch::default(),
            );

            assert_eq!(
                followed.events().recv_timeout(WAIT).map(|told| told.event),
                Ok(FollowEvent::Stream(
                    Epoch::default(),
                    StreamEvent::MessageStarted { message }
                ))
            );
        }

        /// A hello naming a process other than the one connected is refused
        /// whole, and one for a lease another process holds streams nothing
        /// of that session.
        #[test]
        fn a_spoofed_hello_streams_nothing() {
            let serving = Serving::start();
            let theirs = CaudraId::generate();
            let _other = OtherHolder::acquire(&serving.state_dir, theirs);
            let followed = serving.hub.follow(theirs).unwrap();

            let (_, another) = serving.terminal(&hello(process::id() + 1, vec![theirs]));
            let (_, unheld) = serving.terminal(&hello(process::id(), vec![theirs]));

            assert_eq!(
                another,
                ServerFrame::Refused {
                    reason: NOT_THE_PEER.to_owned()
                }
            );
            assert_eq!(
                unheld,
                ServerFrame::Welcome {
                    followed: Vec::new(),
                    refused: vec![lease_not_held(theirs)],
                }
            );
            assert!(!followed.held());
        }

        /// All the server ever sends a terminal is its answer to the hello
        /// and to each hold, and which sessions a browser follows: never a
        /// request, whatever the terminal streams or browsers do.
        #[test]
        fn a_terminal_is_only_ever_answered() {
            let serving = Serving::start();
            let held = CaudraId::generate();
            let theirs = CaudraId::generate();
            let _lease = SessionLease::acquire(&serving.state_dir, held).unwrap();
            let _other = OtherHolder::acquire(&serving.state_dir, theirs);
            let (mut socket, welcome) = serving.terminal(&hello(process::id(), vec![held]));
            assert_eq!(
                welcome,
                ServerFrame::Welcome {
                    followed: Vec::new(),
                    refused: Vec::new(),
                }
            );

            let followed = serving.hub.follow(held).unwrap();
            assert_eq!(
                answer(&mut socket),
                ServerFrame::Followed {
                    sessions: vec![held],
                    refused: Vec::new(),
                }
            );
            let message = CaudraId::generate();
            socket
                .write_all(
                    &encode_frame(&TerminalFrame::Begin {
                        session: held,
                        incarnation: 0,
                    })
                    .unwrap(),
                )
                .unwrap();
            let event = TerminalFrame::Event {
                session: held,
                incarnation: 0,
                epoch: Epoch::default(),
                event: StreamEvent::MessageStarted { message },
            };
            socket.write_all(&encode_frame(&event).unwrap()).unwrap();
            assert_eq!(
                followed.events().recv_timeout(WAIT).map(|told| told.event),
                Ok(FollowEvent::Held)
            );
            assert_eq!(
                followed.events().recv_timeout(WAIT).map(|told| told.event),
                Ok(FollowEvent::Stream(
                    Epoch::default(),
                    StreamEvent::MessageStarted { message }
                ))
            );
            drop(followed);
            let hold = TerminalFrame::Hold {
                sessions: vec![held, theirs],
            };
            socket.write_all(&encode_frame(&hold).unwrap()).unwrap();

            let mut answers = Vec::new();
            while answers.last().is_none_or(|answer| {
                !matches!(answer, ServerFrame::Followed { refused, .. } if !refused.is_empty())
            }) {
                answers.push(answer(&mut socket));
            }
            assert!(
                answers
                    .iter()
                    .all(|answer| matches!(answer, ServerFrame::Followed { .. })),
                "{answers:?}"
            );
            assert_eq!(
                answers.last(),
                Some(&ServerFrame::Followed {
                    sessions: Vec::new(),
                    refused: vec![lease_not_held(theirs)],
                })
            );
        }

        /// Holds the lease named in its environment until its input closes,
        /// as another process: only [`OtherHolder`] runs it.
        #[test]
        fn lease_holder_process() {
            let (Some(dir), Some(id)) = (env::var_os(HOLDER_DIR_ENV), env::var_os(HOLDER_ID_ENV))
            else {
                return;
            };
            let state_dir = StateDir::from_path(PathBuf::from(dir));
            let id = id.to_str().unwrap().parse().unwrap();
            let _lease = SessionLease::acquire(&state_dir, id).unwrap();
            println!("{HOLDER_READY}");
            io::stdout().flush().unwrap();
            let _ = io::stdin().read_line(&mut String::new());
        }

        /// Another process holding a session's lease while it runs.
        struct OtherHolder(Child);

        impl OtherHolder {
            fn acquire(state_dir: &StateDir, id: CaudraId) -> Self {
                let mut child = Command::new(env::current_exe().unwrap())
                    .args(["--exact", HOLDER_TEST, "--nocapture"])
                    .env(HOLDER_DIR_ENV, state_dir.path())
                    .env(HOLDER_ID_ENV, id.to_string())
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .spawn()
                    .unwrap();
                let mut stdout = BufReader::new(child.stdout.take().unwrap());
                let mut line = String::new();
                while !line.contains(HOLDER_READY) {
                    line.clear();
                    assert_ne!(stdout.read_line(&mut line).unwrap(), 0, "{HOLDER_GONE}");
                }
                Self(child)
            }
        }

        impl Drop for OtherHolder {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        /// R4-X2: a terminal whose process lets go of a session's lease
        /// while its connection stays, and another process takes it, is
        /// told it no longer streams the session, its follower drops what
        /// it streamed, and nothing it sends after reaches the follower.
        #[test]
        fn a_terminal_that_lost_a_lease_streams_nothing_more_of_it() {
            let serving = Serving::start();
            let held = CaudraId::generate();
            let lease = SessionLease::acquire(&serving.state_dir, held).unwrap();
            let followed = serving.hub.follow(held).unwrap();
            let (mut socket, welcome) = serving.terminal(&hello(process::id(), vec![held]));
            assert_eq!(
                welcome,
                ServerFrame::Welcome {
                    followed: vec![held],
                    refused: Vec::new(),
                }
            );
            let event = |message| TerminalFrame::Event {
                session: held,
                incarnation: 0,
                epoch: Epoch::default(),
                event: StreamEvent::MessageStarted { message },
            };
            let streamed = CaudraId::generate();
            socket
                .write_all(
                    &encode_frame(&TerminalFrame::Begin {
                        session: held,
                        incarnation: 0,
                    })
                    .unwrap(),
                )
                .unwrap();
            socket
                .write_all(&encode_frame(&event(streamed)).unwrap())
                .unwrap();
            assert_eq!(
                followed.events().recv_timeout(WAIT).map(|told| told.event),
                Ok(FollowEvent::Held)
            );
            assert_eq!(
                followed.events().recv_timeout(WAIT).map(|told| told.event),
                Ok(FollowEvent::Held)
            );
            assert_eq!(
                followed.events().recv_timeout(WAIT).map(|told| told.event),
                Ok(FollowEvent::Stream(
                    Epoch::default(),
                    StreamEvent::MessageStarted { message: streamed }
                ))
            );

            drop(lease);
            let _other = OtherHolder::acquire(&serving.state_dir, held);
            assert_eq!(
                answer(&mut socket),
                ServerFrame::Followed {
                    sessions: Vec::new(),
                    refused: Vec::new(),
                }
            );
            assert_eq!(
                followed.events().recv_timeout(WAIT).map(|told| told.event),
                Ok(FollowEvent::Revoked)
            );
            socket
                .write_all(&encode_frame(&event(CaudraId::generate())).unwrap())
                .unwrap();
            let hold = TerminalFrame::Hold {
                sessions: vec![held],
            };
            socket.write_all(&encode_frame(&hold).unwrap()).unwrap();

            assert_eq!(
                answer(&mut socket),
                ServerFrame::Followed {
                    sessions: Vec::new(),
                    refused: vec![lease_not_held(held)],
                }
            );
            assert!(
                followed.events().is_empty(),
                "{:?}",
                followed.events().drain().collect::<Vec<_>>()
            );
        }

        /// R5-Y1: a browser that starts following a session whose lease the
        /// terminal's process let go of is never streamed what that terminal
        /// kept of its turn, since the terminal is never told the session is
        /// followed.
        #[test]
        fn a_terminal_is_not_told_a_session_it_lost_is_followed() {
            let serving = Serving::start();
            let held = CaudraId::generate();
            let lease = SessionLease::acquire(&serving.state_dir, held).unwrap();
            let (mut socket, welcome) = serving.terminal(&hello(process::id(), vec![held]));
            assert_eq!(
                welcome,
                ServerFrame::Welcome {
                    followed: Vec::new(),
                    refused: Vec::new(),
                }
            );

            drop(lease);
            let _other = OtherHolder::acquire(&serving.state_dir, held);
            let followed = serving.hub.follow(held).unwrap();
            let deadline = Instant::now() + WAIT;
            while followed.held() {
                assert!(Instant::now() < deadline, "{STILL_HELD}");
                thread::yield_now();
            }
            let hold = TerminalFrame::Hold {
                sessions: vec![held],
            };
            socket.write_all(&encode_frame(&hold).unwrap()).unwrap();

            let mut answers = Vec::new();
            while answers.last().is_none_or(|answer| {
                !matches!(answer, ServerFrame::Followed { refused, .. } if !refused.is_empty())
            }) {
                answers.push(answer(&mut socket));
            }
            assert_eq!(
                answers,
                [ServerFrame::Followed {
                    sessions: Vec::new(),
                    refused: vec![lease_not_held(held)],
                }]
            );
        }

        /// Only the sessions whose lease the hello's process holds are held;
        /// those another process holds are named refused, one nobody holds
        /// is set aside, and the connection stays.
        #[tokio::test]
        async fn a_terminal_holds_only_the_sessions_whose_lease_its_process_holds() {
            let state = TempDir::new().unwrap();
            let state_dir = StateDir::from_path(state.path().to_path_buf());
            let leased = CaudraId::generate();
            let unleased = CaudraId::generate();
            let _lease = SessionLease::acquire(&state_dir, leased).unwrap();
            let hub = FollowHub::new();
            let subscriptions = [hub.follow(leased).unwrap(), hub.follow(unleased).unwrap()];

            let ours = hub.attach(process::id()).unwrap();
            let refused = hold(
                &ours,
                leases(&state_dir, ours.pid()),
                vec![leased, unleased],
            )
            .await;
            let theirs = hub.attach(process::id() + 1).unwrap();
            let refused_theirs =
                hold(&theirs, leases(&state_dir, theirs.pid()), vec![leased]).await;

            assert_eq!(refused, []);
            assert_eq!(refused_theirs, [lease_not_held(leased)]);
            assert_eq!(ours.followed(), [leased]);
            assert_eq!(
                subscriptions.map(|subscription| subscription.held()),
                [true, false]
            );
        }
    }
}
