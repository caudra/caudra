//! The node's side of a link: each channel the hub opens served by the
//! node, an `acp` one as one more ACP client, an `http` one as one HTTP
//! connection and a `native` one as one native client of a session, and the
//! node's sessions, and how often its lists changed, told to the hub on
//! control as they change.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::convert::Infallible;
use std::mem;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::body::Body;
use caudra_agent::native::{NATIVE_PROTOCOL_VERSION, check_version};
use caudra_link::control::{
    ADDRESSES_FEATURE, Control, Counter, Holder, InventorySession, LeaseResource, Message,
    ProcessKind, StatusActivity, StatusShell, StatusSubagent,
};
use caudra_link::identity::random_id;
use caudra_link::{
    Acting, Channel, ChannelKind, CloseCode, HubAddress, HubPins, Link, LinkError, OpenHeader,
    PIPE_CAPACITY, PublicIdentity, Responder,
};
use caudra_storage::StateDir;
use caudra_storage::id::{NodeId, SessionId, SessionRef, SpaceId};
use caudra_storage::sessions::SessionName;
use caudra_storage::spaces::told_space;
use caudra_terminal_host::status::{BlockKind, PaneState};
use futures_lite::future;
use futures_lite::io::{AsyncWriteExt, BufReader, copy, split};
use futures_util::FutureExt;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::sync::watch;
use tokio::task;
use tokio::time::{self, MissedTickBehavior};
use tokio_util::compat::FuturesAsyncReadCompatExt;

use super::acp_scope;
use super::controls::LinkActivity;
use super::dial::{Hub, LinkStore};
#[cfg(caudra_computers)]
use super::firewall_sync::keep_firewalls;
use super::hub_leases::{HubLeases, LinkedHub, TERMS_CHECKED_EVERY};
use super::lending_relay::LendingRelay;
use super::library_sync::keep_library;
use super::linked::{SAME_ORIGIN, SAME_ORIGIN_HEADER};
use super::moves::{Asked, Moves, Runner, Tenures};
use super::policy::{LiveNodePolicy, PolicySnapshot};
use super::probe::{DirectOffer, DirectOffers, PunchOffer};
use super::projects::keep_projects;
use super::relay::relay;
use super::revocations;
use super::{
    BLOCKED, BLOCKED_ON_AUTH, BLOCKED_ON_PERMISSION, BLOCKED_ON_PLAN, BLOCKED_ON_PROVIDER,
    BLOCKED_ON_QUESTION, BLOCKED_ON_SECRET, DONE, ERROR, IDLE, WORKING, blocking,
};
use crate::SERVE_LIMITS;
use crate::acp_socket::{AcpConnector, SOCKET_LIMITS};
use crate::auth::{HubCaller, Principal, claimed_session};
use crate::events::{Activity, StatusFeed, saved_open};
use crate::lifetime::Lifetime;
use crate::node::{AcpClient, Caller, Node, SessionNames, SessionsClock};
use crate::projects::Projects;
use crate::roots::Roots;
use crate::websocket;
use tokio::task::JoinSet;

/// How often a node asks its sources what its sessions do, as the hub's
/// own event stream asks its terminals.
const ANNOUNCE_EVERY: Duration = Duration::from_secs(1);
/// How often a linked node reads whether its session list changed, as the
/// hub's own event stream reads its own.
const SESSIONS_READ_EVERY: Duration = Duration::from_secs(1);
/// Between the node's key and the session's id in a native channel's
/// session address.
const NATIVE_ADDRESS_SEPARATOR: char = '/';
/// What a hub opens toward a node: its lists and interfaces over `http`, a
/// device's or its own agent host's ACP, and a local process's native client.
const FROM_HUB: [ChannelKind; 4] = [
    ChannelKind::Http,
    ChannelKind::Acp,
    ChannelKind::Agent,
    ChannelKind::Native,
];
/// What the node of a TUI's state opens toward it: a paired hub's channel
/// to one session the TUI holds, relayed.
const FROM_NODE: [ChannelKind; 2] = [ChannelKind::Acp, ChannelKind::Native];

/// One session a node holds, as it tells its hub.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NodeSession {
    pub id: SessionId,
    pub name: SessionName,
    pub project: String,
    /// `None` where its holder does not say what it does.
    pub activity: Option<Activity>,
}

/// Where a node learns which sessions it holds and what each does.
pub(crate) trait SessionSource: Send + Sync {
    /// Every session the node holds, private ones left out. Blocks.
    fn sessions(&self) -> Vec<NodeSession>;
}

/// One session a TUI linked to the node runs, which the node shows its
/// paired hubs as one of its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TuiSession {
    pub id: SessionId,
    pub name: SessionName,
    pub project: String,
    pub runner: Runner,
    /// What the TUI last told the session does, `None` until it told.
    pub told: Option<Told>,
}

/// What a status message tells a session does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Told {
    pub state: String,
    pub needs_attention: bool,
    pub activity: Option<StatusActivity>,
}

/// The link to the TUI that holds a session, and the claim it holds it
/// under, which ends once the TUI lets the session go, its tenure of it
/// changes, or its link ends.
#[derive(Clone)]
pub(crate) struct TuiRoute {
    pub link: Link,
    pub claim: u64,
}

/// The sessions the TUIs linked to a node run.
pub(crate) trait TuiSessions: Send + Sync {
    /// Each session a linked TUI holds and shows.
    fn sessions(&self) -> Vec<TuiSession>;
    /// The link to the TUI that holds and shows `session`, while one does.
    fn route(&self, session: SessionId) -> Option<TuiRoute>;
    /// Marked each time what [`Self::sessions`] answers may have changed.
    fn changes(&self) -> watch::Receiver<()>;
    /// Marked each time a linked TUI tells that a list it serves may have
    /// changed.
    fn lists(&self) -> watch::Receiver<()>;
}

/// The sessions of a node's TUIs, which the node shows a paired hub as its
/// own, numbered under tenures of their own.
#[derive(Clone)]
pub(crate) struct Relayed {
    pub tuis: Arc<dyn TuiSessions>,
    pub tenures: Arc<Tenures>,
    /// What passes the hub's lending on to the TUIs and their requests back.
    pub lending: Arc<LendingRelay>,
}

/// What a hub lends this process over a link.
#[derive(Clone, Copy)]
enum Lending<'a> {
    /// The hub at the other end lends to this process, and to the TUIs
    /// `relay` passes it on to.
    Direct {
        leases: &'a HubLeases,
        relay: Option<&'a LendingRelay>,
    },
    /// The node of this state at the other end relays what the hub that
    /// manages the machine lends.
    ThroughNode(&'a HubLeases),
}

/// The sessions an ACP host runs, each named as the node's store names it
/// and doing what its status feed told.
pub(crate) struct HostedSessions {
    host: Arc<dyn AcpConnector>,
    feed: StatusFeed,
    state_dir: StateDir,
    names: Mutex<SessionNames>,
}

impl HostedSessions {
    pub(crate) fn new(host: Arc<dyn AcpConnector>, feed: StatusFeed, state_dir: StateDir) -> Self {
        Self {
            host,
            feed,
            state_dir,
            names: Mutex::default(),
        }
    }
}

impl SessionSource for HostedSessions {
    fn sessions(&self) -> Vec<NodeSession> {
        let open = self.host.open_sessions().unwrap_or_default();
        let ids: Vec<SessionId> = open.iter().map(|open| open.id).collect();
        let mut names = self
            .names
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .of(&self.state_dir, &ids);
        open.into_iter()
            .map(|open| NodeSession {
                id: open.id,
                name: names.remove(&open.id).unwrap_or_default(),
                project: open
                    .cwd
                    .map(|cwd| cwd.display().to_string())
                    .unwrap_or_default(),
                activity: self.feed.activity(open.id),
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
    /// The node's own id, which a native channel's session address names.
    pub node_key: NodeId,
    /// What it answers a Move from the server of its state with.
    pub moves: Moves,
    /// The sessions of its TUIs it shows as its own, to a paired hub only.
    pub relayed: Option<Relayed>,
}

impl Served {
    fn native_host(&self) -> NativeHost {
        NativeHost {
            node: Arc::clone(&self.node),
            sessions: Arc::clone(&self.sessions),
            node_key: self.node_key,
        }
    }
}

/// A host whose sessions native channels join, under the key their
/// addresses name.
#[derive(Clone)]
pub(crate) struct NativeHost {
    pub node: Arc<dyn Node>,
    pub sessions: Arc<dyn SessionSource>,
    pub node_key: NodeId,
}

/// Serves the hub at the other end of `link`, whose key is `hub`, until the
/// link ends: every channel the hub opens, and the node's sessions as they
/// change. `through_node` holds what a TUI leases when the other end is the
/// node of its state.
pub(crate) async fn serve_link(
    link: Link,
    hub: &PublicIdentity,
    served: Served,
    policy: Option<(LiveNodePolicy, Counter)>,
    activity: Option<(LinkActivity, Hub)>,
    pins: Option<Arc<LinkStore>>,
    through_node: Option<Arc<HubLeases>>,
) -> CloseCode {
    let served = Arc::new(served);
    #[cfg(caudra_computers)]
    let forwarding = super::computer::Forwarding::for_link(
        &link,
        hub,
        &served,
        pins.as_deref(),
        policy.as_ref(),
    )
    .await;
    let revocations =
        revocations::forward(&link, pins.as_deref(), &served.holder.kind, hub.node_id());
    let hub = hub.node_id().to_string();
    let lending = match (&pins, &through_node) {
        (Some(store), _) => Some(Lending::Direct {
            leases: store.hub_leases(),
            relay: served.relayed.as_ref().map(|relayed| &*relayed.lending),
        }),
        (None, Some(leases)) => Some(Lending::ThroughNode(leases)),
        (None, None) => None,
    };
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
            #[cfg(caudra_computers)]
            if let Some(kind) = super::computer::Forwarding::kind(&header) {
                if let Some(forwarding) = &forwarding
                    && header.controller == hub
                {
                    channels.spawn(Arc::clone(forwarding).serve(responder, kind));
                } else {
                    let _ = responder.refuse(CloseCode::PolicyDenied);
                }
                continue;
            }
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
    let library = async {
        match &pins {
            Some(store) => keep_library(&link, store, &hub).await,
            None => future::pending().await,
        }
    };
    let projects = async {
        match &pins {
            Some(store) => keep_projects(&link, store, &hub).await,
            None => future::pending().await,
        }
    };
    #[cfg(caudra_computers)]
    let projects = future::or(projects, async {
        match (&pins, served.node.computers()) {
            (Some(store), Some(computers)) => keep_firewalls(&link, store, &hub, &computers).await,
            _ => future::pending().await,
        }
    });
    let ended = future::or(
        future::or(
            future::or(accepting, disabled),
            future::or(library, future::or(projects, revocations)),
        ),
        future::or(
            future::or(
                policies,
                tell_changes(
                    &link,
                    &served.projects,
                    served.relayed.as_ref().map(|relayed| relayed.tuis.lists()),
                ),
            ),
            future::or(
                announce(&link, &served),
                hear(
                    &link,
                    pins.as_deref().map(|store| store as &dyn HubPins),
                    pins.as_deref().map(LinkStore::direct_offers),
                    lending,
                    &hub,
                    &served.moves,
                    Some(&*served.node),
                ),
            ),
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

/// Admits only the kinds of channel a hub opens toward a node, before the
/// node hears of one.
pub(super) fn admit_from_hub(header: &OpenHeader) -> Result<(), LinkError> {
    #[cfg(caudra_computers)]
    if super::computer::Forwarding::kind(header).is_some() {
        return Ok(());
    }
    if FROM_HUB.iter().any(|kind| header.kind == kind.as_str()) && acts_as_it_may(header) {
        Ok(())
    } else {
        Err(LinkError::Closed(CloseCode::PolicyDenied))
    }
}

/// Admits only the channels the node of a TUI's state relays to it, each
/// to one session, before the TUI hears of one. The TUI then admits that
/// session as it would for a hub.
pub(super) fn admit_from_node(header: &OpenHeader) -> Result<(), LinkError> {
    if FROM_NODE.iter().any(|kind| header.kind == kind.as_str())
        && header.session.is_some()
        && acts_as_it_may(header)
    {
        Ok(())
    } else {
        Err(LinkError::Closed(CloseCode::PolicyDenied))
    }
}

/// Whether the hub may open `header`'s channel for whom it names: a native
/// one only for a process on its machine, ACP only for someone, and its
/// own work only its agent host and its HTTP requests, which each route
/// narrows again.
fn acts_as_it_may(header: &OpenHeader) -> bool {
    let kind = header.kind.as_str();
    if kind == ChannelKind::Native.as_str() {
        matches!(header.on_behalf_of, Some(Acting::Local { .. }))
    } else {
        kind != ChannelKind::Acp.as_str() || header.on_behalf_of.is_some()
    }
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
    if kind != ChannelKind::Http.as_str() {
        tracing::info!(
            hub = %hub,
            kind,
            on_behalf_of = ?header.on_behalf_of,
            controller = header.controller,
            session = header.session,
            "the hub opened a channel"
        );
    }
    if served.relayed.is_some()
        && let Some(session) = addressed(&header, served.node_key)
        && let Some(route) = claimed(&served, session).await
    {
        let routed = (session, route);
        return relay_to_tui(header, responder, control, served, routed, policy, activity).await;
    }
    if kind == ChannelKind::Native.as_str() {
        let host = served.native_host();
        return serve_native(header, responder, host, control, policy, activity).await;
    }
    let agent = kind == ChannelKind::Agent.as_str();
    let acp = agent || kind == ChannelKind::Acp.as_str();
    let session = if kind == ChannelKind::Acp.as_str() && header.session.is_some() {
        let live = policy.as_ref().map(|(policy, _)| policy);
        match acp_admitted(&header, &served, live).await {
            Ok(session) => Some(session),
            Err(code) => {
                tracing::debug!(
                    ?code,
                    session = header.session,
                    "refused an ACP channel for a session this process does not serve"
                );
                let _ = responder.refuse(code);
                return;
            }
        }
    } else {
        None
    };
    let paused = agent
        && policy.as_ref().is_some_and(|(policy, _)| {
            let snapshot = policy.subscribe().borrow().clone();
            snapshot.paused || !snapshot.enabled
        });
    let opened = if !paused && (acp || kind == ChannelKind::Http.as_str()) {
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
            serve_acp(channel, served.node.as_ref(), header, session, agent).await;
        } else {
            let caller = HubCaller {
                hub,
                on_behalf_of: header.on_behalf_of,
            };
            serve_http(channel, Arc::clone(&served.node), caller).await;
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

/// The session `header` opens an `acp` or `native` channel to.
fn addressed(header: &OpenHeader, node_key: NodeId) -> Option<SessionId> {
    let address = header.session.as_deref()?;
    let kind = header.kind.as_str();
    if kind == ChannelKind::Acp.as_str() {
        Some(address.parse::<SessionRef>().ok()?.id())
    } else if kind == ChannelKind::Native.as_str() {
        native_session(address, node_key)
    } else {
        None
    }
}

/// Whether a TUI's claim on `session` stands beside `own`, the sessions the
/// node's own host holds. The node's own copy of a session wins, in what it
/// announces and for every channel to it.
fn claimable(own: &[NodeSession], session: SessionId) -> bool {
    own.iter().all(|held| held.id != session)
}

/// The link to the TUI of the node that holds `session`, while one does and
/// [`claimable`] lets it. Reads the node's own sessions off the runtime's
/// workers.
async fn claimed(served: &Served, session: SessionId) -> Option<TuiRoute> {
    let route = served.relayed.as_ref()?.tuis.route(session)?;
    let own = Arc::clone(&served.sessions);
    blocking(move || claimable(&own.sessions(), session))
        .await
        .unwrap_or(false)
        .then_some(route)
}

/// Relays a channel the hub opened to a session a TUI of the node holds,
/// header and bytes unchanged, to that TUI, which admits it again under its
/// own policy. The relay ends once either side ends it, the claim the TUI
/// held the session under as it opened ends, as when the session goes
/// private or the TUI leaves, or the node turns linking off. A native
/// channel also ends, or is refused, while the node's own policy refuses
/// any.
async fn relay_to_tui(
    header: OpenHeader,
    responder: Responder,
    control: Control,
    served: Arc<Served>,
    (session, route): (SessionId, TuiRoute),
    policy: Option<(LiveNodePolicy, Counter)>,
    activity: Option<(LinkActivity, Hub)>,
) {
    let native = header.kind == ChannelKind::Native.as_str();
    if native && check_version(header.native_version).is_err() {
        tracing::debug!(%session, "refused a native channel of another version to a TUI's session");
        let _ = responder.refuse(CloseCode::VersionMismatch);
        return;
    }
    let _client = activity.map(|(activity, hub)| activity.client(&hub));
    let disabled = async {
        let Some((policy, admitted)) = &policy else {
            return future::pending().await;
        };
        let disabled = async {
            policy.disabled_since(*admitted).await;
            CloseCode::LinkDisabled
        };
        if native {
            future::or(disabled, native_refused(policy)).await
        } else {
            disabled.await
        }
    };
    let revoked = future::or(unclaimed(&served, session, route.claim), disabled);
    relay(header, responder, control, route.link, revoked).await;
}

/// Resolves once the TUI no longer holds `session` under `claim`, or
/// [`claimable`] no longer lets it: the TUI let it go or made it private,
/// its link ended, another TUI or the node's own host came to hold it.
/// Answers [`CloseCode::Superseded`], as a channel opened anew reaches
/// whoever holds the session next, if anyone does. A TUI tells nothing of
/// a session it made private, so that ends the same way, and the hub
/// refuses the channel opened anew. Asks each time the TUIs tell a change,
/// and as often as the node announces its sessions.
async fn unclaimed(served: &Served, session: SessionId, claim: u64) -> CloseCode {
    let mut changes = served
        .relayed
        .as_ref()
        .map(|relayed| relayed.tuis.changes());
    let mut ticks = time::interval(ANNOUNCE_EVERY);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = ticks.tick() => {}
            () = marked(&mut changes) => {}
        }
        if claimed(served, session)
            .await
            .is_none_or(|route| route.claim != claim)
        {
            return CloseCode::Superseded;
        }
    }
}

/// Resolves once `policy` refuses every native channel, answering why.
async fn native_refused(policy: &LiveNodePolicy) -> CloseCode {
    let mut snapshots = policy.subscribe();
    loop {
        if let Err(code) = native_allowed(&snapshots.borrow_and_update()) {
            return code;
        }
        if snapshots.changed().await.is_err() {
            return future::pending().await;
        }
    }
}

/// Bridges an ACP channel to the node's host through two pipes, as a
/// browser socket is, until the host's side ends, kept to `session` when
/// the hub opened it for one. An `agent` channel is the hub's agent host,
/// which a host that opens no agent never serves.
async fn serve_acp(
    channel: Channel,
    node: &dyn Node,
    header: OpenHeader,
    session: Option<SessionId>,
    agent: bool,
) {
    let (input, mut to_host) = piper::pipe(PIPE_CAPACITY);
    let (mut from_host, output) = piper::pipe(PIPE_CAPACITY);
    let client = AcpClient {
        input: Box::new(BufReader::new(input)),
        output: Box::new(output),
        max_line: SOCKET_LIMITS.max_frame_bytes,
        controller: header.controller,
        on_behalf_of: header.on_behalf_of,
        session,
    };
    if agent {
        if !node.connect_agent(client) {
            tracing::debug!("refused the hub's agent host: this host opens no agent");
            return;
        }
    } else {
        node.connect_acp(client);
    }
    let (from_hub, mut to_hub) = split(channel);
    if let Some(session) = session {
        let max_line = SOCKET_LIMITS.max_frame_bytes;
        let relayed =
            acp_scope::relay(session, max_line, from_hub, to_host, from_host, &mut to_hub).await;
        if relayed.is_ok() {
            let _ = to_hub.close().await;
        }
        return;
    }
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

/// Serves a native channel: admits it, joins its session on the node's host,
/// then serves the host's frames until the channel ends, or until the hub may
/// no longer reach the session, which closes it.
pub(super) async fn serve_native(
    header: OpenHeader,
    responder: Responder,
    host: NativeHost,
    control: Control,
    policy: Option<(LiveNodePolicy, Counter)>,
    activity: Option<(LinkActivity, Hub)>,
) {
    let live = policy.as_ref().map(|(policy, _)| policy);
    let joined = match admitted_now(&header, &host, live).await {
        Ok(session) => {
            match host
                .node
                .join_native(session, header.controller.clone(), header.read_only)
            {
                Some(joining) => joining.await.map_err(|error| {
                    tracing::debug!(%error, %session, "the host refused a native channel");
                    CloseCode::PolicyDenied
                }),
                None => Err(CloseCode::PolicyDenied),
            }
        }
        Err(code) => Err(code),
    };
    let serving = match joined {
        Ok(serving) => serving,
        Err(code) => {
            tracing::debug!(?code, "refused a native channel from the hub");
            let _ = responder.refuse(code);
            return;
        }
    };
    let channel = match responder.accept().await {
        Ok(channel) => channel,
        Err(error) => {
            tracing::debug!(%error, "a native channel from the hub did not open");
            return;
        }
    };
    let id = channel.id();
    let _client = activity.map(|(activity, hub)| activity.client(&hub));
    let (reader, writer) = split(channel);
    let serving = serving(Box::new(BufReader::new(reader)), Box::new(writer));
    let disabled = async {
        let Some((policy, admitted)) = &policy else {
            return future::pending().await;
        };
        policy.disabled_since(*admitted).await;
        CloseCode::LinkDisabled
    };
    let revoked = future::or(disabled, still_admitted(&header, &host, live));
    tokio::select! {
        () = serving => {},
        code = revoked => {
            let _ = control.send(Message::ChannelClosed {
                channel: id.to_string(),
                code,
            });
        }
    }
}

/// The address of `session` on the node whose key is `node_key`:
/// `<node_key>/<caudra_id>` (S10).
pub(super) fn native_address(node_key: &str, session: SessionId) -> String {
    format!("{node_key}{NATIVE_ADDRESS_SEPARATOR}{session}")
}

/// Opens a `native` channel over `link` to `session` on the node whose key
/// is `node_key`, as controller `controller`, which only observes the session
/// when `read_only`.
pub(super) async fn open_native(
    link: &Link,
    node_key: &str,
    session: SessionId,
    controller: &str,
    read_only: bool,
) -> Result<Channel, LinkError> {
    let header = OpenHeader {
        session: Some(native_address(node_key, session)),
        native_version: Some(NATIVE_PROTOCOL_VERSION),
        read_only,
        ..OpenHeader::new(
            ChannelKind::Native,
            random_id()?.to_string(),
            controller.to_owned(),
        )
    };
    link.open(header).await
}

/// The node's id and the session's id `address` names.
pub(super) fn native_target(address: &str) -> Option<(NodeId, SessionId)> {
    let (node, session) = address.split_once(NATIVE_ADDRESS_SEPARATOR)?;
    Some((node.parse().ok()?, session.parse().ok()?))
}

/// The session `address` names on the node whose id is `node_key`.
fn native_session(address: &str, node_key: NodeId) -> Option<SessionId> {
    native_target(address)
        .filter(|(node, _)| *node == node_key)
        .map(|(_, session)| session)
}

/// Admits a native channel of this release's protocol to the session its
/// header addresses on this node, one of `sessions` the node shows the hub,
/// while the node's `policy` lets the hub reach it. A private session is
/// never among `sessions`, so a guessed id is refused as an unknown one is.
/// Blocks on the file system.
fn admit_native(
    header: &OpenHeader,
    node_key: NodeId,
    policy: Option<&PolicySnapshot>,
    sessions: &[NodeSession],
) -> Result<SessionId, CloseCode> {
    check_version(header.native_version).map_err(|_| CloseCode::VersionMismatch)?;
    let session = header
        .session
        .as_deref()
        .and_then(|address| native_session(address, node_key))
        .ok_or(CloseCode::PolicyDenied)?;
    let held = sessions
        .iter()
        .find(|held| held.id == session)
        .ok_or(CloseCode::PolicyDenied)?;
    let Some(policy) = policy else {
        return Ok(session);
    };
    native_allowed(policy)?;
    if policy.reaches(Path::new(&held.project)) {
        Ok(session)
    } else {
        Err(CloseCode::PolicyDenied)
    }
}

/// Refuses every native channel while the node's `policy` turns linking off
/// or pauses remote control.
fn native_allowed(policy: &PolicySnapshot) -> Result<(), CloseCode> {
    if !policy.enabled {
        Err(CloseCode::LinkDisabled)
    } else if policy.paused {
        Err(CloseCode::PolicyDenied)
    } else {
        Ok(())
    }
}

async fn acp_admitted(
    header: &OpenHeader,
    served: &Served,
    policy: Option<&LiveNodePolicy>,
) -> Result<SessionId, CloseCode> {
    let session = header
        .session
        .as_deref()
        .and_then(|session| session.parse::<SessionRef>().ok())
        .map(|session| session.id())
        .ok_or(CloseCode::PolicyDenied)?;
    let sessions = Arc::clone(&served.sessions);
    if blocking(move || sessions.sessions().iter().any(|held| held.id == session))
        .await
        .map_err(|error| error.close_code())?
    {
        return Ok(session);
    }
    let Some(policy) = policy.filter(|_| served.holder.kind == ProcessKind::Headless) else {
        return Err(CloseCode::PolicyDenied);
    };
    let cwd = served
        .projects
        .directories()
        .read(session)
        .await
        .map_err(|_| CloseCode::LinkLost)?
        .ok_or(CloseCode::PolicyDenied)?;
    let policy = policy.snapshot();
    blocking(move || Roots::resolved(policy.session_roots()).holds(Path::new(&cwd)))
        .await
        .map_err(|error| error.close_code())?
        .then_some(session)
        .ok_or(CloseCode::PolicyDenied)
}

/// [`admit_native`] off the runtime's workers, against the node's sessions
/// and policy as they stand now.
async fn admitted_now(
    header: &OpenHeader,
    host: &NativeHost,
    policy: Option<&LiveNodePolicy>,
) -> Result<SessionId, CloseCode> {
    let (header, host) = (header.clone(), host.clone());
    let policy = policy.map(LiveNodePolicy::in_effect);
    task::spawn_blocking(move || {
        admit_native(
            &header,
            host.node_key,
            policy.as_deref(),
            &host.sessions.sessions(),
        )
    })
    .await
    .unwrap_or_else(|error| {
        tracing::error!(%error, "could not admit a native channel");
        Err(CloseCode::PolicyDenied)
    })
}

/// Ends once [`admit_native`] refuses the channel, answering why: the
/// session went private or closed, or the node's policy no longer lets the
/// hub reach it. Asks as often as the node announces its sessions.
async fn still_admitted(
    header: &OpenHeader,
    host: &NativeHost,
    policy: Option<&LiveNodePolicy>,
) -> CloseCode {
    let mut ticks = time::interval(ANNOUNCE_EVERY);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        if let Err(code) = admitted_now(header, host, policy).await {
            return code;
        }
    }
}

/// Serves an HTTP channel as one connection to the node's services, each
/// request from `caller`, the hub acting for whom its channel named.
async fn serve_http(channel: Channel, node: Arc<dyn Node>, caller: HubCaller) {
    let lifetime = Lifetime::starting_now(SERVE_LIMITS.lifetime);
    let service = service_fn(move |request: http::Request<Incoming>| {
        let caller = Caller {
            principal: Some(Principal::Hub(caller.clone())),
            same_origin: request
                .headers()
                .get(SAME_ORIGIN_HEADER)
                .is_some_and(|value| value == SAME_ORIGIN),
            session: claimed_session(request.headers()),
        };
        let mut request = request.map(Body::new);
        let accept = websocket::as_connect(&mut request);
        request.extensions_mut().insert(caller);
        request.extensions_mut().insert(lifetime.clone());
        node.http(request).map(|mut response| {
            if let Some(accept) = accept {
                websocket::as_switched(&mut response, accept);
            }
            Ok::<_, Infallible>(response)
        })
    });
    if let Err(error) = http1::Builder::new()
        .serve_connection(TokioIo::new(channel.compat()), service)
        .with_upgrades()
        .await
    {
        tracing::debug!(%error, "a request from the hub ended with an error");
    }
}

/// Serves the server of this process's state over `link`, a local-control
/// link, until it ends: what the process holds, and each Move it asks.
#[cfg(unix)]
pub(super) async fn serve_control(link: &Link, served: &Served) -> LinkError {
    future::or(
        announce(link, served),
        hear(link, None, None, None, "", &served.moves, None),
    )
    .await
}

/// A session as a node announces it: run by the node itself, or by the TUI
/// `runner` names.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Shown {
    name: SessionName,
    project: String,
    space: Option<Option<SpaceId>>,
    runner: Option<Runner>,
    told: Option<Told>,
}

impl Shown {
    fn own(session: NodeSession) -> (SessionId, Self) {
        let shown = Self {
            told: session.activity.as_ref().map(told),
            name: session.name,
            project: session.project,
            space: None,
            runner: None,
        };
        (session.id, shown)
    }

    fn run_by_tui(session: TuiSession) -> (SessionId, Self) {
        let shown = Self {
            name: session.name,
            project: session.project,
            space: None,
            runner: Some(session.runner),
            told: session.told,
        };
        (session.id, shown)
    }
}

/// Tells the hub the node's sessions, then what changes, until the link
/// ends: its own, and those of its TUIs it shows the hub as its own. Over a
/// link that negotiated `native`, each session the node's store saved is
/// told once, after the inventory that lists it.
async fn announce(link: &Link, served: &Served) -> LinkError {
    let control = link.control();
    let tells_saved = match link.ready().await {
        Ok(negotiated) => negotiated
            .selected
            .features
            .contains(ChannelKind::Native.as_str()),
        Err(error) => return error,
    };
    let tenures = served
        .relayed
        .as_ref()
        .map_or(&served.moves.tenures, |relayed| &relayed.tenures);
    let mut changes = served
        .relayed
        .as_ref()
        .map(|relayed| relayed.tuis.changes());
    let mut told: BTreeMap<SessionId, Shown> = BTreeMap::new();
    let mut told_tenures = HashMap::new();
    let mut told_saved: HashSet<SessionId> = HashSet::new();
    let clock = Arc::new(Mutex::new(SessionsClock::default()));
    let mut revision = 0;
    let mut ticks = time::interval(ANNOUNCE_EVERY);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = ticks.tick() => {}
            () = marked(&mut changes) => {}
        }
        let source = Arc::clone(&served.sessions);
        let tuis = served
            .relayed
            .as_ref()
            .map(|relayed| Arc::clone(&relayed.tuis));
        let state_dir = served.projects.storage().clone();
        let known = told_saved.clone();
        let clock = Arc::clone(&clock);
        let read = task::spawn_blocking(move || {
            let own = source.sessions();
            let run_by_tuis: Vec<_> = tuis
                .map(|tuis| tuis.sessions())
                .unwrap_or_default()
                .into_iter()
                .filter(|session| claimable(&own, session.id))
                .map(Shown::run_by_tui)
                .collect();
            let mut sessions: BTreeMap<SessionId, Shown> =
                own.into_iter().map(Shown::own).chain(run_by_tuis).collect();
            let saved_in = clock
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .spaces_of(&state_dir, sessions.keys().copied());
            for (id, session) in &mut sessions {
                session.space = saved_in.get(id).and_then(|space| told_space(*space));
            }
            let saved = if tells_saved {
                saved_open(&state_dir, sessions.keys().copied(), &known)
            } else {
                HashSet::new()
            };
            (sessions, saved)
        });
        let (current, saved) = match read.await {
            Ok(read) => read,
            Err(error) => {
                tracing::error!(%error, "could not ask which sessions a node holds");
                continue;
            }
        };
        let listed = |sessions: &BTreeMap<SessionId, Shown>| {
            sessions
                .iter()
                .map(|(id, session)| {
                    let (name, project) = (session.name.clone(), session.project.clone());
                    (*id, name, project, session.space)
                })
                .collect::<Vec<_>>()
        };
        let tenures = tenures.hold(
            current
                .iter()
                .map(|(id, session)| (*id, session.runner.clone())),
        );
        let mut told_now = Ok(());
        if revision == 0 || listed(&told) != listed(&current) || told_tenures != tenures {
            revision += 1;
            told_now = inventory(&current, &tenures, &served.holder, Counter(revision))
                .into_iter()
                .try_for_each(|part| control.send(part));
        }
        for (id, session) in &current {
            let Some(status) = &session.told else {
                continue;
            };
            let renewed = told_tenures.get(id) != tenures.get(id);
            if told_now.is_ok()
                && (renewed || told.get(id).is_none_or(|told| told.told != session.told))
            {
                revision += 1;
                told_now = control.send(status.message(*id, Counter(revision)));
            }
        }
        for session in saved.difference(&told_saved) {
            told_now = told_now.and_then(|()| {
                control.send(Message::Saved {
                    session: session.to_string(),
                })
            });
        }
        if let Err(error) = told_now {
            return error;
        }
        told = current;
        told_tenures = tenures;
        told_saved = saved;
    }
}

/// Resolves once `changes` is marked again, never without it.
async fn marked(changes: &mut Option<watch::Receiver<()>>) {
    let Some(changes) = changes else {
        return future::pending().await;
    };
    if changes.changed().await.is_err() {
        future::pending::<()>().await;
    }
}

/// Tells the hub how often each list the node serves changed: once the link
/// is up, then each time one moves, until the link ends. The session list
/// is read off the runtime's workers, every [`SESSIONS_READ_EVERY`] and
/// each time `lists` is marked. It names the spaces, so it moves as they do
/// while they are used.
async fn tell_changes(
    link: &Link,
    projects: &Projects,
    mut lists: Option<watch::Receiver<()>>,
) -> LinkError {
    let control = link.control();
    let _watching = projects.changes().watch_linked();
    let mut counts = projects.changes().subscribe();
    let clock = Arc::new(Mutex::new(SessionsClock::default()));
    let (mut sessions, mut spaces, mut used_spaces) = (0, 0, None);
    let mut told = None;
    let mut revision = 0;
    let mut reads = time::interval(SESSIONS_READ_EVERY);
    reads.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        let read = tokio::select! {
            _ = reads.tick() => true,
            () = marked(&mut lists) => true,
            changed = counts.changed() => {
                if changed.is_err() {
                    return LinkError::Closed(CloseCode::Normal);
                }
                false
            }
        };
        if read {
            let (clock, state_dir) = (Arc::clone(&clock), projects.storage().clone());
            match task::spawn_blocking(move || {
                let mut clock = clock.lock().unwrap_or_else(PoisonError::into_inner);
                let sessions = clock.tick(&state_dir);
                let spaces = &clock.spaces(&state_dir).tree;
                (sessions, spaces.is_used().then(|| spaces.revision()))
            })
            .await
            {
                Ok((clock, used)) => {
                    sessions = clock;
                    spaces += u64::from(used != used_spaces);
                    used_spaces = used;
                }
                Err(error) => {
                    tracing::error!(%error, "could not read whether a node's session list changed")
                }
            }
        }
        let now = (
            counts.borrow_and_update().clone(),
            sessions + spaces,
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
            Counter(current.computers),
        )) {
            return error;
        }
        told = Some(now);
    }
}

/// `sessions` as the parts of one inventory, each within a control
/// message's limit. A session too large for a part of its own is left out.
fn inventory(
    sessions: &BTreeMap<SessionId, Shown>,
    tenures: &HashMap<SessionId, Counter>,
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
    for (id, session) in sessions {
        let (title, prompt) = match &session.name {
            SessionName::Title(title) => (title.clone(), None),
            SessionName::Prompt(prompt) => (String::new(), Some(prompt.clone())),
            SessionName::Untitled => (String::new(), None),
        };
        let holder = match session.runner {
            Some(_) => Holder {
                instance: holder.instance.clone(),
                kind: ProcessKind::Tui,
            },
            None => holder.clone(),
        };
        let entry = InventorySession {
            session: id.to_string(),
            title,
            prompt,
            project: session.project.clone(),
            holder,
            private: false,
            epoch: tenures.get(id).copied().unwrap_or(Counter(0)),
            space: session
                .space
                .map(|space| space.map(|space| space.to_string())),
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
            tracing::warn!(session = %id, "left a session too large to announce out of the inventory");
        }
    }
    parts.push(part(parts.len(), true, current));
    parts
}

/// Notes each control message the hub sends until the link ends, the
/// addresses it lists in `pins`, what its direct endpoint offers in
/// `offers`, what it lends as `lending` takes it and the devices signed in to
/// it in `node`, and answers each Move it asks with `moves`.
async fn hear(
    link: &Link,
    pins: Option<&dyn HubPins>,
    offers: Option<&DirectOffers>,
    lending: Option<Lending<'_>>,
    hub: &str,
    moves: &Moves,
    node: Option<&dyn Node>,
) -> LinkError {
    let negotiated = match link.ready().await {
        Ok(negotiated) => negotiated,
        Err(error) => return error,
    };
    if let Some(pins) = pins
        && (negotiated.selected.features.contains(ADDRESSES_FEATURE)
            || !negotiated.selected.addresses.is_empty())
        && let Err(error) = save_addresses(pins, hub, negotiated.selected.addresses).await
    {
        return error;
    }
    let (leases, relay) = match lending {
        Some(Lending::Direct { leases, relay }) => (Some(leases), relay),
        Some(Lending::ThroughNode(_)) | None => (None, None),
    };
    let _relayed = relay.map(|relay| relay.linked(hub));
    let linked = leases.map(|leases| leases.linked(hub, link.control()));
    let mut through_node: Option<(String, LinkedHub<'_>)> = None;
    let mut terms = time::interval(TERMS_CHECKED_EVERY);
    terms.reset();
    let mut control = link.control();
    let mut asked_moves = JoinSet::new();
    loop {
        let heard = tokio::select! {
            heard = control.recv() => heard,
            Some(_) = asked_moves.join_next() => continue,
            _ = terms.tick(), if linked.is_some() || through_node.is_some() => {
                if let Some(linked) = linked.as_ref().or(through_node.as_ref().map(|(_, linked)| linked)) {
                    linked.renew();
                }
                continue;
            }
        };
        if let (Some(relay), Ok(message)) = (relay, &heard) {
            relay.heard(hub, message);
        }
        match heard {
            Ok(Message::Addresses { addresses }) => {
                if let Some(pins) = pins
                    && let Err(error) = save_addresses(pins, hub, addresses).await
                {
                    return error;
                }
            }
            Ok(Message::DirectCandidates {
                server_name,
                candidates,
            }) => {
                if let Some(offers) = offers {
                    offers.keep(
                        hub,
                        DirectOffer {
                            server_name,
                            candidates,
                        },
                    );
                }
            }
            Ok(Message::PunchOffer {
                round,
                key,
                seen,
                candidates,
                in_ms,
            }) => {
                if let Some(offers) = offers {
                    offers.offered_punch(
                        round.0,
                        PunchOffer {
                            key,
                            seen,
                            candidates,
                            in_ms,
                        },
                    );
                }
            }
            Ok(Message::Move {
                op_id,
                session,
                from_instance,
                expected_epoch,
                deadline_ms,
                when,
                ..
            }) => {
                let asked = Asked {
                    session,
                    from_instance,
                    expected_epoch,
                    deadline_ms,
                    when,
                };
                let (answering, control) = (moves.clone(), link.control());
                asked_moves.spawn(async move {
                    let answered = Message::move_result(op_id, asked.answer(&answering).await)
                        .and_then(|answer| control.send(answer));
                    if let Err(error) = answered {
                        tracing::debug!(%error, "could not answer a Move");
                    }
                });
            }
            Ok(Message::SignedIn { devices }) => {
                if let Some(node) = node {
                    node.hub_signed_in(hub, devices);
                }
            }
            Ok(Message::HubLending {
                tenure,
                provider_accounts,
                providers,
                endpoints,
                mcp,
                variables,
            }) => {
                let lender = match lending {
                    Some(Lending::Direct { leases, .. }) => Some((leases, hub.to_owned())),
                    Some(Lending::ThroughNode(leases)) => leases.managing_hub().map(|managing| {
                        if through_node
                            .as_ref()
                            .is_none_or(|(relayed, _)| *relayed != managing)
                        {
                            let linked = leases.linked_through_node(&managing, link.control());
                            through_node = Some((managing.clone(), linked));
                        }
                        (leases, managing)
                    }),
                    None => None,
                };
                if let Some((leases, lender)) = lender {
                    leases.told(
                        &lender,
                        tenure,
                        provider_accounts,
                        providers,
                        endpoints,
                        mcp,
                        variables,
                    );
                }
            }
            Ok(Message::Lease { request, outcome }) => {
                let own = match relay {
                    Some(relay) => relay.answered(hub, &request, outcome),
                    None => Some(outcome),
                };
                if let Some(outcome) = own
                    && let Some(linked) = linked
                        .as_ref()
                        .or(through_node.as_ref().map(|(_, linked)| linked))
                {
                    linked.answered(&request.to_string(), outcome);
                }
            }
            Ok(Message::LeaseRevoked {
                resource: LeaseResource::ProviderAccount,
                provider,
                name: provider_account,
            }) => {
                let lender = match lending {
                    Some(Lending::Direct { leases, .. }) => Some((leases, hub)),
                    Some(Lending::ThroughNode(leases)) => through_node
                        .as_ref()
                        .map(|(managing, _)| (leases, managing.as_str())),
                    None => None,
                };
                if let Some((leases, lender)) = lender {
                    leases.revoked(lender, &provider, &provider_account);
                }
            }
            Ok(message) => tracing::debug!(?message, "heard a control message from the hub"),
            Err(error) => return error,
        }
    }
}

async fn save_addresses(
    pins: &dyn HubPins,
    hub: &str,
    addresses: Vec<HubAddress>,
) -> Result<(), LinkError> {
    if let Some(mut pin) = pins.load_pin(hub).await? {
        pin.addresses = addresses;
        pins.save_pin(&pin).await?;
    }
    Ok(())
}

impl Told {
    /// The status message that tells `session` does this.
    fn message(&self, session: SessionId, revision: Counter) -> Message {
        Message::Status {
            session: session.to_string(),
            revision,
            run_id: Counter(0),
            epoch: Counter(0),
            state: self.state.clone(),
            needs_attention: self.needs_attention,
            queue_revision: Counter(0),
            activity: self.activity.clone(),
        }
    }
}

/// What a status message tells of `activity`.
fn told(activity: &Activity) -> Told {
    Told {
        state: state_name(activity.state).to_owned(),
        needs_attention: matches!(activity.state, PaneState::Blocked(_)),
        activity: Some(StatusActivity {
            subagents: activity
                .subagents
                .iter()
                .map(|subagent| StatusSubagent {
                    id: subagent.id.clone(),
                    name: subagent.name.clone(),
                    started_at_ms: Counter(subagent.started_at_ms),
                    background: subagent.background,
                })
                .collect(),
            more: activity.more,
            shells: activity.shells,
            running_shells: activity
                .running_shells
                .iter()
                .map(|shell| StatusShell {
                    call_id: shell.call_id.clone(),
                    subagent: shell.subagent.clone(),
                    task: shell.task.clone(),
                    started_at_ms: (shell.started_at_ms > 0)
                        .then_some(Counter(shell.started_at_ms)),
                })
                .collect(),
            todos: activity.todos.clone(),
            mode: Some(activity.mode),
            request: activity.request.clone(),
            stall: activity.stall.clone(),
        }),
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
        PaneState::Blocked(Some(BlockKind::Plan)) => BLOCKED_ON_PLAN,
        PaneState::Blocked(Some(BlockKind::Secret)) => BLOCKED_ON_SECRET,
        PaneState::Blocked(Some(BlockKind::Provider)) => BLOCKED_ON_PROVIDER,
        PaneState::Done => DONE,
        PaneState::Error => ERROR,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet, HashMap};
    use std::io;
    use std::sync::Arc;

    use caudra_agent::native::NATIVE_PROTOCOL_VERSION;
    use caudra_agent::peers::{MAX_LABEL_BYTES, MAX_LISTED_SHELLS};
    use caudra_link::control::{Counter, Holder, MAX_CONTROL_MESSAGE, Message, ProcessKind};
    use caudra_link::identity::{Locator, random_id};
    use caudra_link::invitation::INVITATION_TTL;
    use caudra_link::todos::{MAX_LIVE_TODOS, MAX_TODO_TEXT_BYTES, TodoState, TodoSummary};
    use caudra_link::transport::{WebSocketTransport, memory_pair};
    use caudra_link::{
        Acting, AddressKind, ChannelKind, CloseCode, HubAddress, HubPin, HubPins, HubTrust,
        Invitation, Link, LinkError, LinkOptions, NodeIdentity, OpenHeader, Session,
    };
    use caudra_proxy::tls::crypto_provider;
    use caudra_storage::id::SessionId;
    use caudra_storage::sessions::{PermissionMode, SessionName};
    use caudra_terminal_host::status::{BlockKind, PaneShell, PaneState, PaneSubagent};
    use futures_util::{FutureExt, future::BoxFuture};
    use rcgen::generate_simple_self_signed;
    use rustls::{ServerConfig, pki_types::PrivatePkcs8KeyDer};
    use tempfile::TempDir;
    use test_case::test_case;
    use tokio::net::TcpListener;
    use tokio::sync::watch;
    use tokio::task::JoinHandle;
    use tokio::time::{Duration, timeout};
    use tokio_rustls::TlsAcceptor;
    use tokio_tungstenite::accept_async_with_config;
    use url::Url;

    use super::{
        Moves, NodeSession, Shown, admit_from_hub, admit_from_node, admit_native, hear, inventory,
        told,
    };
    use crate::events::{Activity, MAX_LISTED_SUBAGENTS};
    use crate::link::headless::NodePolicy;
    use crate::link::policy::LiveNodePolicy;
    use crate::link::registry::Grant;
    use crate::link::tests::link_hub;
    use crate::link::{LinkHub, hello, now_ms};
    use crate::roots::Roots;
    use crate::route::tests::loopback;
    use crate::test_server::private_dir;

    const NODE_KEY: &str = "node_38phrs88j1p40fz73ewyzqpehv";
    const LEGACY_NODE_KEY: &str = "aLRxlCJBsQD_nG7nv3s6O5meCw9QWEyLt6OaKRAMFo0";
    const OTHER_NODE_KEY: &str = "node_01h455vb4pex5vsknk084sn02q";
    const REQUEST: &str = "request";
    const CONTROLLER: &str = "controller";
    const DEVICE: &str = "AAAAAAAAAAAAAAAAAAAAAA";
    const INSTANCE: &str = "BBBBBBBBBBBBBBBBBBBBBA";
    const NOT_AN_ID: &str = "not-an-id";
    const DIRECT_ADDRESS: &str = "ws://192.168.1.2/link";
    const CONNECT_ADDRESS: &str = "wss://hub.example/link";
    const SAVE_DEADLINE: Duration = Duration::from_secs(10);
    const LOOPBACK: &str = "127.0.0.1:0";
    const CERTIFICATE_NAME: &str = "untrusted.example";
    /// Four bytes in UTF-8, which JSON writes as they are.
    const WIDEST_CHARACTER: &str = "😀";
    const TITLE: &str = "Fix the flaky test";
    const PROMPT: &str = "why does the test fail";

    #[test_case(SessionName::Title(TITLE.into()), TITLE, None ; "a_title")]
    #[test_case(SessionName::Prompt(PROMPT.into()), "", Some(PROMPT) ; "a_prompt")]
    #[test_case(SessionName::Untitled, "", None ; "untitled")]
    fn an_inventory_never_tells_a_prompt_as_a_title(
        name: SessionName,
        title: &str,
        prompt: Option<&str>,
    ) {
        let session = NodeSession {
            id: SessionId::generate(),
            name,
            project: String::new(),
            activity: None,
        };
        let holder = Holder {
            instance: random_id().unwrap(),
            kind: ProcessKind::Tui,
        };

        let parts = inventory(
            &BTreeMap::from([Shown::own(session)]),
            &HashMap::new(),
            &holder,
            Counter(1),
        );

        let [Message::Inventory { sessions, .. }] = parts.as_slice() else {
            panic!("{parts:?}");
        };
        let told: Vec<_> = sessions
            .iter()
            .map(|told| (told.title.as_str(), told.prompt.as_deref()))
            .collect();
        assert_eq!(told, [(title, prompt)]);
    }

    /// The largest status this server sends fits a control message: as many
    /// subagents, shells and todo items as it lists, under names and ids as
    /// long as it keeps and todo texts that share out the whole todo budget,
    /// each character as wide as UTF-8 writes one.
    #[test]
    fn the_largest_status_fits_a_control_message() {
        let widest = |length: usize| WIDEST_CHARACTER.repeat(length);
        let subagents = (0..=MAX_LISTED_SUBAGENTS)
            .map(|_| PaneSubagent {
                id: random_id().unwrap().to_string(),
                name: widest(MAX_LABEL_BYTES),
                started_at_ms: u64::MAX,
                background: Some(true),
            })
            .collect();
        let shells = (0..=MAX_LISTED_SHELLS)
            .map(|_| PaneShell {
                call_id: widest(MAX_LABEL_BYTES),
                subagent: Some(widest(MAX_LABEL_BYTES)),
                task: Some(widest(MAX_LABEL_BYTES)),
                started_at_ms: u64::MAX,
            })
            .collect();
        let filling = widest(MAX_TODO_TEXT_BYTES / MAX_LIVE_TODOS / WIDEST_CHARACTER.len());
        let texts = vec![filling; MAX_LIVE_TODOS * 2];
        let todos = TodoSummary::of(&texts, |text| (text.as_str(), TodoState::InProgress));
        assert_eq!(todos.items.len(), MAX_LIVE_TODOS);
        let activity = Activity {
            shells: usize::MAX,
            todos: Some(todos),
            ..Activity::new(
                PaneState::Blocked(Some(BlockKind::Permission)),
                subagents,
                shells,
            )
        };

        let encoded = told(&activity)
            .message(SessionId::generate(), Counter(u64::MAX))
            .encode()
            .unwrap();

        assert!(encoded.len() <= MAX_CONTROL_MESSAGE, "{}", encoded.len());
    }

    struct NotedPins {
        trust: HubTrust,
        saved: watch::Sender<Option<HubPin>>,
    }

    impl HubPins for NotedPins {
        fn load_pin<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Option<HubPin>, LinkError>> {
            self.trust.load_pin(id)
        }

        fn save_pin<'a>(&'a self, pin: &'a HubPin) -> BoxFuture<'a, Result<(), LinkError>> {
            async move {
                self.trust.save_pin(pin).await?;
                self.saved.send_replace(Some(pin.clone()));
                Ok(())
            }
            .boxed()
        }

        fn pair_pin<'a>(&'a self, pin: &'a HubPin) -> BoxFuture<'a, Result<(), LinkError>> {
            async move {
                self.trust.pair_pin(pin).await?;
                self.saved.send_replace(Some(pin.clone()));
                Ok(())
            }
            .boxed()
        }
    }

    async fn connect_endpoint(hub: Arc<LinkHub>) -> (Url, JoinHandle<Session>) {
        let certificate = generate_simple_self_signed(vec![CERTIFICATE_NAME.into()]).unwrap();
        let config = ServerConfig::builder_with_provider(crypto_provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![certificate.cert.der().clone()],
                PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der()).into(),
            )
            .unwrap();
        let listener = TcpListener::bind(LOOPBACK).await.unwrap();
        let address =
            Url::parse(&format!("wss://{}/link", listener.local_addr().unwrap())).unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let stream = TlsAcceptor::from(Arc::new(config))
                .accept(stream)
                .await
                .unwrap();
            let socket = accept_async_with_config(stream, Some(WebSocketTransport::config()))
                .await
                .unwrap();
            hub.accept(WebSocketTransport.from_socket(socket).unwrap())
                .await
                .unwrap()
        });
        (address, server)
    }

    #[test_case(false; "hello_and_push")]
    #[test_case(true; "withdrawn_only_connect_reconnects_with_connect_verifier")]
    #[tokio::test]
    async fn hello_and_address_messages_replace_the_stored_pin(connect_only: bool) {
        let hub_state = private_dir();
        let hub = Arc::new(link_hub(hub_state.path()));
        let endpoint = if connect_only {
            Some(connect_endpoint(Arc::clone(&hub)).await)
        } else {
            None
        };
        let connect_address = endpoint.as_ref().map_or_else(
            || Url::parse(CONNECT_ADDRESS).unwrap(),
            |(url, _)| url.clone(),
        );
        let advertised = if connect_only {
            hub.set_connect_address(Some(connect_address.clone()))
                .unwrap();
            Vec::new()
        } else {
            vec![Url::parse(DIRECT_ADDRESS).unwrap()]
        };
        let node_state = private_dir();
        let (saved, mut changes) = watch::channel(None);
        let pins = Arc::new(NotedPins {
            trust: HubTrust::open(node_state.path()).unwrap(),
            saved,
        });
        let identity = NodeIdentity::generate().unwrap();
        let invited = hub
            .invite(&advertised, INVITATION_TTL, Grant::default())
            .await
            .unwrap();
        let invitation = Invitation::parse(&invited.urls[0]).unwrap();
        let (node_frames, hub_frames) = memory_pair();
        let (node_session, hub_session) = futures_util::try_join!(
            Session::pair(node_frames, &identity, &invitation, pins.as_ref(), now_ms()),
            hub.accept(hub_frames),
        )
        .unwrap();
        let hub_id = node_session.peer_identity().node_id().to_string();
        changes.borrow_and_update();
        let (link, driver) = Link::start(
            node_session,
            LinkOptions {
                hello: hello(
                    identity.public(),
                    random_id().unwrap(),
                    ProcessKind::Headless,
                ),
                addresses: Vec::new(),
                link_epoch: Counter(1),
                authorize: Arc::new(|_| Ok(())),
            },
        )
        .unwrap();
        let driven = tokio::spawn(driver);
        let serving = tokio::spawn(Arc::clone(&hub).serve(hub_session, loopback(), None));
        let hearing = tokio::spawn({
            let link = link.clone();
            let pins = Arc::clone(&pins);
            let hub_id = hub_id.clone();
            let moves = Moves {
                instance: random_id().unwrap(),
                tenures: Arc::default(),
                releases: None,
            };
            async move {
                hear(
                    &link,
                    Some(pins.as_ref()),
                    None,
                    None,
                    &hub_id,
                    &moves,
                    None,
                )
                .await
            }
        });
        timeout(SAVE_DEADLINE, changes.changed())
            .await
            .unwrap()
            .unwrap();
        let first =
            HubAddress::new(invitation.dial_address().clone(), invitation.kind().clone()).unwrap();
        assert_eq!(pins.trust.list().unwrap()[0].addresses, vec![first.clone()]);
        if !connect_only {
            hub.set_connect_address(Some(connect_address)).unwrap();
            timeout(SAVE_DEADLINE, changes.changed())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                pins.trust.list().unwrap()[0].addresses,
                vec![
                    first.clone(),
                    HubAddress {
                        url: CONNECT_ADDRESS.into(),
                        kind: AddressKind::Connect
                    }
                ]
            );
        }
        hub.set_connect_address(None).unwrap();
        timeout(SAVE_DEADLINE, changes.changed())
            .await
            .unwrap()
            .unwrap();
        let pin = pins.trust.list().unwrap().pop().unwrap();
        assert_eq!(pin.addresses, vec![first.clone()]);
        assert_eq!(pin.url, first.url);
        assert_eq!(pin.url_kind, first.kind);
        assert_eq!(pin.id, hub_id);
        link.close(CloseCode::Normal);
        driven.abort();
        serving.abort();
        hearing.abort();
        if let Some((url, server)) = endpoint {
            assert!(changes.borrow().as_ref().unwrap().addresses.is_empty());
            hub.set_connect_address(Some(url)).unwrap();
            let reconnected = async {
                let address = &pin.addresses[0];
                let frames = WebSocketTransport
                    .dial_address(&Url::parse(&address.url).unwrap(), &address.kind)
                    .await
                    .unwrap();
                Session::reconnect(frames, &identity, &pins.trust, &pin.id, now_ms())
                    .await
                    .unwrap()
            };
            let (node_session, hub_session) =
                timeout(SAVE_DEADLINE, async { tokio::join!(reconnected, server) })
                    .await
                    .unwrap();
            assert_eq!(node_session.peer_identity(), hub.acceptor.identity());
            assert_eq!(hub_session.unwrap().peer_identity(), identity.public());
        }
    }

    /// A node holding one shown session in its only root, and the policy that root is in.
    struct Held {
        root: TempDir,
        shown: SessionId,
        policy: LiveNodePolicy,
    }

    impl Held {
        fn new() -> Self {
            let root = TempDir::new().unwrap();
            let policy = LiveNodePolicy::new(NodePolicy {
                roots: Arc::new(Roots::new(&[root.path().canonicalize().unwrap()]).unwrap()),
                allow_new_sessions: false,
                max_permission_mode: PermissionMode::Ask,
                services: BTreeSet::new(),
            });
            Self {
                root,
                shown: SessionId::generate(),
                policy,
            }
        }

        fn sessions(&self) -> Vec<NodeSession> {
            vec![NodeSession {
                id: self.shown,
                name: SessionName::Untitled,
                project: self.root.path().display().to_string(),
                activity: None,
            }]
        }

        fn admit(&self, header: &OpenHeader) -> Result<SessionId, CloseCode> {
            admit_native(
                header,
                NODE_KEY.parse().unwrap(),
                Some(&self.policy.in_effect()),
                &self.sessions(),
            )
        }
    }

    fn header(session: Option<String>, native_version: Option<u32>) -> OpenHeader {
        OpenHeader {
            session,
            native_version,
            ..OpenHeader::new(ChannelKind::Native, REQUEST.into(), CONTROLLER.into())
        }
    }

    fn address(node_key: &str, session: impl ToString) -> Option<String> {
        Some(format!("{node_key}/{}", session.to_string()))
    }

    #[test_case(ChannelKind::Http, Some(device()), true ; "http_for_a_device")]
    #[test_case(ChannelKind::Http, None, true ; "http_for_no_one")]
    #[test_case(ChannelKind::Acp, Some(device()), true ; "acp_for_a_device")]
    #[test_case(ChannelKind::Acp, Some(Acting::Cli), true ; "acp_for_the_command_line")]
    #[test_case(ChannelKind::Acp, None, false ; "acp_for_no_one")]
    #[test_case(ChannelKind::Agent, None, true ; "agent_host")]
    #[test_case(ChannelKind::Native, Some(local()), true ; "native_for_a_local_process")]
    #[test_case(ChannelKind::Native, Some(device()), false ; "native_for_a_device")]
    #[test_case(ChannelKind::Native, None, false ; "native_for_no_one")]
    #[test_case(ChannelKind::Mail, Some(local()), false ; "mail")]
    #[test_case(ChannelKind::Control, None, false ; "control")]
    fn a_node_admits_only_the_channels_a_hub_opens_for_whom_it_may(
        kind: ChannelKind,
        acting: Option<Acting>,
        admitted: bool,
    ) {
        let header = OpenHeader::new(kind, REQUEST.into(), CONTROLLER.into()).on_behalf_of(acting);

        assert_eq!(admit_from_hub(&header).is_ok(), admitted);
    }

    #[test_case(ChannelKind::Acp, Some(device()), true, true ; "acp_to_a_session")]
    #[test_case(ChannelKind::Acp, Some(device()), false, false ; "acp_to_no_session")]
    #[test_case(ChannelKind::Acp, None, true, false ; "acp_for_no_one")]
    #[test_case(ChannelKind::Native, Some(local()), true, true ; "native_to_a_session")]
    #[test_case(ChannelKind::Native, Some(device()), true, false ; "native_for_a_device")]
    #[test_case(ChannelKind::Http, Some(device()), true, false ; "http")]
    #[test_case(ChannelKind::Agent, None, true, false ; "agent_host")]
    #[test_case(ChannelKind::Mail, Some(local()), true, false ; "mail")]
    fn a_tui_admits_only_the_channels_its_node_relays_to_one_session(
        kind: ChannelKind,
        acting: Option<Acting>,
        to_a_session: bool,
        admitted: bool,
    ) {
        let header = OpenHeader {
            session: to_a_session.then(|| SessionId::generate().to_string()),
            ..OpenHeader::new(kind, REQUEST.into(), CONTROLLER.into()).on_behalf_of(acting)
        };

        assert_eq!(admit_from_node(&header).is_ok(), admitted);
    }

    fn device() -> Acting {
        Acting::Device {
            id: DEVICE.to_owned(),
        }
    }

    fn local() -> Acting {
        Acting::Local {
            instance: Locator::parse(INSTANCE).unwrap(),
        }
    }

    #[test_case(NODE_KEY ; "node_id")]
    #[test_case(LEGACY_NODE_KEY ; "legacy_node_id")]
    fn a_shown_session_of_this_node_is_admitted(node: &str) {
        let held = Held::new();

        let admitted = held.admit(&header(
            address(node, held.shown),
            Some(NATIVE_PROTOCOL_VERSION),
        ));

        assert_eq!(admitted, Ok(held.shown));
    }

    #[test_case(None ; "none")]
    #[test_case(Some(NATIVE_PROTOCOL_VERSION + 1) ; "a_later_one")]
    fn a_mismatched_native_version_is_refused(native_version: Option<u32>) {
        let held = Held::new();

        let refused = held.admit(&header(address(NODE_KEY, held.shown), native_version));

        assert_eq!(refused, Err(CloseCode::VersionMismatch));
    }

    #[test]
    fn a_guessed_private_id_is_refused() {
        let held = Held::new();
        let private = SessionId::generate();

        let refused = held.admit(&header(
            address(NODE_KEY, private),
            Some(NATIVE_PROTOCOL_VERSION),
        ));

        assert_eq!(refused, Err(CloseCode::PolicyDenied));
    }

    #[test_case(|_| None ; "no_address")]
    #[test_case(|shown| address(OTHER_NODE_KEY, shown) ; "another_nodes_key")]
    #[test_case(|_| address(NODE_KEY, NOT_AN_ID) ; "not_an_id")]
    #[test_case(|shown| Some(shown.to_string()) ; "no_node_key")]
    fn an_address_naming_no_session_of_this_node_is_refused(
        address: fn(SessionId) -> Option<String>,
    ) {
        let held = Held::new();

        let refused = held.admit(&header(address(held.shown), Some(NATIVE_PROTOCOL_VERSION)));

        assert_eq!(refused, Err(CloseCode::PolicyDenied));
    }

    #[test]
    fn a_session_outside_every_root_is_refused() {
        let held = Held::new();
        let elsewhere = TempDir::new().unwrap();
        let mut sessions = held.sessions();
        sessions[0].project = elsewhere.path().display().to_string();

        let refused = admit_native(
            &header(address(NODE_KEY, held.shown), Some(NATIVE_PROTOCOL_VERSION)),
            NODE_KEY.parse().unwrap(),
            Some(&held.policy.in_effect()),
            &sessions,
        );

        assert_eq!(refused, Err(CloseCode::PolicyDenied));
    }

    #[test_case(|policy| policy.set_paused(true), CloseCode::PolicyDenied ; "paused")]
    #[test_case(|policy| policy.set_enabled(false), CloseCode::LinkDisabled ; "disabled")]
    fn no_native_channel_opens_while_remote_control_is(
        change: fn(&LiveNodePolicy) -> io::Result<()>,
        code: CloseCode,
    ) {
        let held = Held::new();
        change(&held.policy).unwrap();

        let refused = held.admit(&header(
            address(NODE_KEY, held.shown),
            Some(NATIVE_PROTOCOL_VERSION),
        ));

        assert_eq!(refused, Err(code));
    }
}
