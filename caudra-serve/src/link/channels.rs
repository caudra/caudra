//! The node's side of a link: each channel the hub opens served by the
//! node, an `acp` one as one more ACP client and an `http` one as one HTTP
//! connection, and the node's sessions, and how often its lists changed,
//! told to the hub on control as they change.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::mem;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::body::Body;
use caudra_link::control::{Control, Counter, Holder, InventorySession, Message};
use caudra_link::{
    Channel, ChannelKind, CloseCode, Link, LinkError, OpenHeader, PIPE_CAPACITY, PublicIdentity,
    Responder,
};
use caudra_storage::id::CaudraId;
use caudra_terminal_host::status::{BlockKind, PaneState};
use futures_lite::future;
use futures_lite::io::{AsyncWriteExt, BufReader, copy, split};
use futures_util::FutureExt;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::task;
use tokio::time::{self, MissedTickBehavior};
use tokio_util::compat::FuturesAsyncReadCompatExt;

use super::controls::LinkActivity;
use super::dial::Hub;
use super::linked::{CONTROLLER_HEADER, SAME_ORIGIN, SAME_ORIGIN_HEADER};
use super::policy::LiveNodePolicy;
use super::registry::node_id;
use super::{
    BLOCKED, BLOCKED_ON_AUTH, BLOCKED_ON_PERMISSION, BLOCKED_ON_QUESTION, DONE, ERROR, IDLE,
    WORKING,
};
use crate::SERVE_LIMITS;
use crate::acp_socket::{AcpConnector, SOCKET_LIMITS};
use crate::auth::Principal;
use crate::events::StatusFeed;
use crate::lifetime::Lifetime;
use crate::node::{AcpClient, Caller, Node, SessionsClock};
use crate::projects::Projects;
use tokio::task::JoinSet;

/// How often a node asks its sources what its sessions do, as the hub's
/// own event stream asks its terminals.
const ANNOUNCE_EVERY: Duration = Duration::from_secs(1);
/// How often a linked node reads whether its session list changed, as the
/// hub's own event stream reads its own.
const SESSIONS_READ_EVERY: Duration = Duration::from_secs(1);

/// One session a node holds, as it tells its hub.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NodeSession {
    pub id: CaudraId,
    pub title: String,
    pub project: String,
    pub state: Option<PaneState>,
}

/// Where a node learns which sessions it holds and what each does.
pub(crate) trait SessionSource: Send + Sync {
    /// Every session the node holds, private ones left out. Blocks.
    fn sessions(&self) -> Vec<NodeSession>;
}

/// The sessions an ACP host runs, each doing what its status feed told.
pub(crate) struct HostedSessions {
    pub host: Arc<dyn AcpConnector>,
    pub feed: StatusFeed,
}

impl SessionSource for HostedSessions {
    fn sessions(&self) -> Vec<NodeSession> {
        self.host
            .open_sessions()
            .unwrap_or_default()
            .into_iter()
            .map(|open| NodeSession {
                id: open.id,
                title: String::new(),
                project: open
                    .cwd
                    .map(|cwd| cwd.display().to_string())
                    .unwrap_or_default(),
                state: self.feed.activity(open.id).map(|activity| activity.state),
            })
            .collect()
    }
}

/// What a node serves its hub over a link.
pub(crate) struct Served {
    pub node: Arc<dyn Node>,
    pub sessions: Arc<dyn SessionSource>,
    /// The process that serves, as its inventory names it.
    pub holder: Holder,
    /// What tells how often the node's lists changed.
    pub projects: Arc<Projects>,
}

/// Serves the hub at the other end of `link`, whose key is `hub`, until the
/// link ends: every channel the hub opens, and the node's sessions as they
/// change.
pub(crate) async fn serve_link(
    link: Link,
    hub: &PublicIdentity,
    served: Served,
    policy: Option<(LiveNodePolicy, Counter)>,
    activity: Option<(LinkActivity, Hub)>,
) -> CloseCode {
    let served = Arc::new(served);
    let hub = node_id(hub);
    let mut channels = JoinSet::new();
    let accepting = async {
        loop {
            let opened = tokio::select! {
                opened = link.accept() => opened,
                _ = channels.join_next(), if !channels.is_empty() => continue,
            };
            let (header, responder) = match opened {
                Ok(opened) => opened,
                Err(error) => return error,
            };
            channels.spawn(serve_channel(
                header,
                responder,
                Arc::clone(&served),
                hub.clone(),
                link.control(),
                policy.clone(),
                activity.clone(),
            ));
        }
    };
    let policies = async {
        let Some((policy, _)) = &policy else {
            return future::pending().await;
        };
        let mut changes = policy.subscribe();
        loop {
            let current = changes.borrow_and_update().wire();
            if let Err(error) = link.control().send(Message::Policy(current)) {
                return error;
            }
            if changes.changed().await.is_err() {
                return LinkError::Closed(CloseCode::Normal);
            }
        }
    };
    let disabled = async {
        let Some((policy, admitted)) = &policy else {
            return future::pending().await;
        };
        policy.disabled_since(*admitted).await;
        LinkError::Closed(CloseCode::LinkDisabled)
    };
    let ended = future::or(
        future::or(accepting, disabled),
        future::or(
            future::or(policies, tell_changes(&link, &served.projects)),
            future::or(announce(&link, &served), hear(&link)),
        ),
    )
    .await;
    let code = ended.close_code();
    if code != CloseCode::LinkDisabled {
        channels.abort_all();
    }
    while channels.join_next().await.is_some() {}
    tracing::debug!(error = %ended, "stopped serving a hub");
    if code != CloseCode::LinkDisabled {
        link.close(code.clone());
    }
    code
}

async fn serve_channel(
    header: OpenHeader,
    responder: Responder,
    served: Arc<Served>,
    hub: String,
    control: Control,
    policy: Option<(LiveNodePolicy, Counter)>,
    activity: Option<(LinkActivity, Hub)>,
) {
    let kind = header.kind.as_str();
    let acp = kind == ChannelKind::Acp.as_str();
    let opened = if acp || kind == ChannelKind::Http.as_str() {
        responder.accept().await
    } else {
        responder
            .refuse(CloseCode::PolicyDenied)
            .and(Err(LinkError::Closed(CloseCode::PolicyDenied)))
    };
    let channel = match opened {
        Ok(channel) => channel,
        Err(error) => {
            tracing::debug!(%error, kind, "a channel from the hub did not open");
            return;
        }
    };
    let id = channel.id();
    let _client = activity
        .filter(|_| acp)
        .map(|(activity, hub)| activity.client(&hub));
    let serving = async {
        if acp {
            serve_acp(channel, served.node.as_ref(), header.controller).await;
        } else {
            serve_http(channel, Arc::clone(&served.node), hub).await;
        }
    };
    let disabled = async {
        let Some((policy, admitted)) = policy else {
            return future::pending().await;
        };
        policy.disabled_since(admitted).await;
    };
    tokio::select! {
        () = serving => {},
        () = disabled => {
            let _ = control.send(Message::ChannelClosed {
                channel: id.to_string(),
                code: CloseCode::LinkDisabled,
            });
        }
    }
}

/// Bridges an ACP channel to the node's host through two pipes, as a
/// browser socket is, until the host's side ends.
async fn serve_acp(channel: Channel, node: &dyn Node, controller: String) {
    let (input, mut to_host) = piper::pipe(PIPE_CAPACITY);
    let (mut from_host, output) = piper::pipe(PIPE_CAPACITY);
    node.connect_acp(AcpClient {
        input: Box::new(BufReader::new(input)),
        output: Box::new(output),
        max_line: SOCKET_LIMITS.max_frame_bytes,
        controller,
    });
    let (from_hub, mut to_hub) = split(channel);
    let upstream = async {
        let _ = copy(from_hub, &mut to_host).await;
        drop(to_host);
        future::pending().await
    };
    let downstream = async {
        if copy(&mut from_host, &mut to_hub).await.is_ok() {
            let _ = to_hub.close().await;
        }
    };
    future::or(downstream, upstream).await;
}

/// Serves an HTTP channel as one connection to the node's services, each
/// request from the hub, and from a credentialed caller only where the hub
/// says so.
async fn serve_http(channel: Channel, node: Arc<dyn Node>, hub: String) {
    let lifetime = Lifetime::starting_now(SERVE_LIMITS.lifetime);
    let service = service_fn(move |request: http::Request<Incoming>| {
        let headers = request.headers();
        let caller = Caller {
            principal: headers
                .contains_key(CONTROLLER_HEADER)
                .then(|| Principal::Node(hub.clone())),
            same_origin: headers
                .get(SAME_ORIGIN_HEADER)
                .is_some_and(|value| value == SAME_ORIGIN),
        };
        let mut request = request.map(Body::new);
        request.extensions_mut().insert(caller);
        request.extensions_mut().insert(lifetime.clone());
        node.http(request).map(Ok::<_, Infallible>)
    });
    if let Err(error) = http1::Builder::new()
        .serve_connection(TokioIo::new(channel.compat()), service)
        .with_upgrades()
        .await
    {
        tracing::debug!(%error, "a request from the hub ended with an error");
    }
}

/// Tells the hub the node's sessions, then what changes, until the link
/// ends.
async fn announce(link: &Link, served: &Served) -> LinkError {
    let control = link.control();
    let mut told: BTreeMap<CaudraId, NodeSession> = BTreeMap::new();
    let mut revision = 0;
    let mut ticks = time::interval(ANNOUNCE_EVERY);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        let source = Arc::clone(&served.sessions);
        let current: BTreeMap<CaudraId, NodeSession> =
            match task::spawn_blocking(move || source.sessions()).await {
                Ok(sessions) => sessions
                    .into_iter()
                    .map(|session| (session.id, session))
                    .collect(),
                Err(error) => {
                    tracing::error!(%error, "could not ask which sessions a node holds");
                    continue;
                }
            };
        let listed = |sessions: &BTreeMap<CaudraId, NodeSession>| {
            sessions
                .values()
                .map(|session| (session.id, session.title.clone(), session.project.clone()))
                .collect::<Vec<_>>()
        };
        let mut told_now = Ok(());
        if revision == 0 || listed(&told) != listed(&current) {
            revision += 1;
            told_now = inventory(&current, &served.holder, Counter(revision))
                .into_iter()
                .try_for_each(|part| control.send(part));
        }
        for session in current.values() {
            let Some(state) = session.state else {
                continue;
            };
            if told_now.is_ok()
                && told
                    .get(&session.id)
                    .is_none_or(|told| told.state != session.state)
            {
                revision += 1;
                told_now = control.send(Message::Status {
                    session: session.id.to_string(),
                    revision: Counter(revision),
                    run_id: Counter(0),
                    epoch: Counter(0),
                    state: state_name(state).to_owned(),
                    needs_attention: matches!(state, PaneState::Blocked(_)),
                    queue_revision: Counter(0),
                });
            }
        }
        if let Err(error) = told_now {
            return error;
        }
        told = current;
    }
}

/// Tells the hub how often each list the node serves changed: once the link
/// is up, then each time one moves, until the link ends. The session list
/// is read off the runtime's workers, at most every [`SESSIONS_READ_EVERY`].
async fn tell_changes(link: &Link, projects: &Projects) -> LinkError {
    let control = link.control();
    let mut counts = projects.changes().subscribe();
    let clock = Arc::new(Mutex::new(SessionsClock::default()));
    let mut sessions = 0;
    let mut told = None;
    let mut revision = 0;
    let mut reads = time::interval(SESSIONS_READ_EVERY);
    reads.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = reads.tick() => {
                let (clock, state_dir) = (Arc::clone(&clock), projects.storage().clone());
                match task::spawn_blocking(move || {
                    clock.lock().unwrap_or_else(PoisonError::into_inner).tick(&state_dir)
                })
                .await
                {
                    Ok(read) => sessions = read,
                    Err(error) => tracing::error!(%error, "could not read whether a node's session list changed"),
                }
            }
            changed = counts.changed() => {
                if changed.is_err() {
                    return LinkError::Closed(CloseCode::Normal);
                }
            }
        }
        let now = (
            counts.borrow_and_update().clone(),
            sessions,
            projects.browsers().known(),
        );
        if told.as_ref() == Some(&now) {
            continue;
        }
        revision += 1;
        let (current, sessions, browser_projects) = &now;
        if let Err(error) = control.send(Message::changed(
            Counter(revision),
            Counter(current.projects),
            Counter(*sessions),
            Counter(current.terminals),
            Counter(current.browsers),
            browser_projects.clone(),
        )) {
            return error;
        }
        told = Some(now);
    }
}

/// `sessions` as the parts of one inventory, each within a control
/// message's limit. A session too large for a part of its own is left out.
fn inventory(
    sessions: &BTreeMap<CaudraId, NodeSession>,
    holder: &Holder,
    revision: Counter,
) -> Vec<Message> {
    let part = |index: usize, last: bool, sessions: Vec<InventorySession>| Message::Inventory {
        revision,
        part: Counter(index as u64),
        last,
        sessions,
    };
    let mut parts = Vec::new();
    let mut current: Vec<InventorySession> = Vec::new();
    for session in sessions.values() {
        let entry = InventorySession {
            session: session.id.to_string(),
            title: session.title.clone(),
            project: session.project.clone(),
            holder: holder.clone(),
            private: false,
        };
        current.push(entry.clone());
        if part(parts.len(), false, current.clone()).encode().is_ok() {
            continue;
        }
        current.pop();
        if !current.is_empty() {
            parts.push(part(parts.len(), false, mem::take(&mut current)));
        }
        if part(parts.len(), false, vec![entry.clone()])
            .encode()
            .is_ok()
        {
            current.push(entry);
        } else {
            tracing::warn!(session = %session.id, "left a session too large to announce out of the inventory");
        }
    }
    parts.push(part(parts.len(), true, current));
    parts
}

/// Notes each control message the hub sends until the link ends.
async fn hear(link: &Link) -> LinkError {
    let mut control = link.control();
    loop {
        match control.recv().await {
            Ok(message) => tracing::debug!(?message, "heard a control message from the hub"),
            Err(error) => return error,
        }
    }
}

/// How a status message names `state`.
pub(crate) fn state_name(state: PaneState) -> &'static str {
    match state {
        PaneState::Idle => IDLE,
        PaneState::Working => WORKING,
        PaneState::Blocked(None) => BLOCKED,
        PaneState::Blocked(Some(BlockKind::Permission)) => BLOCKED_ON_PERMISSION,
        PaneState::Blocked(Some(BlockKind::Question)) => BLOCKED_ON_QUESTION,
        PaneState::Blocked(Some(BlockKind::Auth)) => BLOCKED_ON_AUTH,
        PaneState::Done => DONE,
        PaneState::Error => ERROR,
    }
}
