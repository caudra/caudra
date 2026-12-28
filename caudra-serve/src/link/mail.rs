//! Mail between the messaging sessions of linked processes. The hub routes
//! each `mail` channel a node opens through its [`MailRouter`], with the
//! server's own sessions as one more endpoint, and a node opens one channel
//! to the hub that holds its mail, through which its [`PeerHost`] sends.
//! A TUI linked to the node of its state opens its channel to that node,
//! which relays it to the hub that holds the node's mail.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use caudra_agent::peers::PeerHost;
use caudra_agent::peers::hub::{
    self, ControlGate, HubHistory, InboxChanged, MailRouter, RouterOptions, SqliteMailStore,
};
use caudra_agent::peers::mail::{
    MAIL_BACKLOG, MailClient, MailError, MailFrame, SenderNode, read_frame, write_frame,
};
use caudra_config::{LinkService, MessagingConfig};
use caudra_link::control::{Control, Message, Policy};
use caudra_link::identity::{Locator, random_id};
use caudra_link::{Channel, ChannelKind, CloseCode, Link, LinkError, OpenHeader, Responder};
use caudra_storage::StateDir;
use futures_lite::future;
use futures_lite::io::{AsyncRead, AsyncWrite, split};
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use tokio::runtime::Handle;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::task::JoinHandle;
use tokio::time;

use super::dial::Hub;
use super::headless::{Unnamed, host_label, named_among};
#[cfg(unix)]
use super::relay::relay;
use super::{LOCAL_LABEL, LinkHub, NodeKind, blocking};
use crate::access::{Action, Requester, Resource, Scope, Target, authorize};
use crate::inbox::SpentBudgets;

/// Frames of one channel whose work runs at once, past which the hub reads
/// no more of its frames until some of that work ends.
const MAX_MAIL_TASKS: usize = 256;
/// How long a TUI waits before it opens its mail channel through the node
/// of its state again, after the node held no hub's mail or the channel
/// ended.
const NODE_MAIL_RETRY: Duration = Duration::from_secs(2);
#[cfg(unix)]
const NO_MAIL_HOLDER: &str = "refused a TUI's mail channel: no hub holds this machine's mail now";
#[cfg(unix)]
const OTHER_MAIL_HOLDER: &str =
    "refused a TUI's mail channel: another hub than the one it names holds this machine's mail";
/// Mail channels one link holds open at once. A node opens one for itself
/// and one for each TUI it carries the mail of, which no machine runs this
/// many of, while a link that opens channels without end holds no more.
pub(super) const MAX_MAIL_CHANNELS_PER_LINK: usize = 16;
const MAIL_OFF: &str = "this server routes no mail";
const MAIL_STORE_CLOSED: &str = "the server's mail store did not open";
const MAIL_UNLINKED: &str = "the process is not linked";
pub(super) const MAIL_CHANNELS_FULL: &str = "the link holds as many mail channels as it may";
pub(super) const NO_WELCOME: &str = "The messaging hub did not welcome this machine";
pub(crate) const MAIL_HUB_AMBIGUOUS: &str = "This machine links to several hubs, so messaging needs `mail_hub` under [link] to name the one that holds its mail";
pub(crate) const MAIL_HUB_LABEL_SHARED: &str = "`mail_hub` under [link] names a label several hubs share, so messaging needs the hub's id there, as caudra link list shows it";
pub(crate) const MAIL_HUB_UNKNOWN: &str =
    "`mail_hub` under [link] names no hub this machine links to, so messaging has no hub";

/// Where the hub keeps the aliases it pinned and the mail it holds for them.
type HubMailStore = SqliteMailStore;

pub(crate) type HubRouter = MailRouter<HubMailStore>;

fn open_store(state: &StateDir) -> Result<HubMailStore, String> {
    HubMailStore::open(state)
}

impl LinkHub {
    /// Routes mail between the messaging sessions of linked processes, as
    /// the server does once its links open. A store that
    /// does not open leaves every mail channel refused, and the rest of the
    /// server unaffected.
    pub(crate) fn route_mail(&self, config: &MessagingConfig) {
        let inbox = self.inbox.clone();
        let changed: InboxChanged = Arc::new(move || inbox.send_modify(|version| *version += 1));
        let routed = open_store(&self.store)
            .map(|store| store.telling(changed))
            .and_then(|store| {
                let history = HubHistory::open(&self.store, config)?;
                Ok(MailRouter::with_history(
                    store,
                    self.own_mail_node(),
                    RouterOptions::default(),
                    history,
                ))
            })
            .inspect_err(|error| tracing::warn!(%error, "the server routes no mail"));
        if self.mail.set(routed).is_err() {
            tracing::warn!("the server's link hub was asked to route mail twice");
        }
    }

    /// Takes `host`, the server's own sessions, into the mail it routes, as
    /// this machine.
    pub(crate) fn host_mail(&self, host: &PeerHost) {
        let Some(Ok(router)) = self.mail.get() else {
            return;
        };
        if let Err(error) = hub::attach_local(router, host) {
            tracing::warn!(%error, "the server's own sessions take no mail");
        }
    }

    /// Serves a `mail` channel process `instance` of node `id` opened, unless
    /// the server routes no mail, the process does not list the service, or
    /// its link holds [`MAX_MAIL_CHANNELS_PER_LINK`] already, one permit of
    /// `slots` each.
    pub(super) async fn open_mail(
        self: Arc<Self>,
        id: String,
        kind: NodeKind,
        instance: Locator,
        responder: Responder,
        control: Control,
        slots: Arc<Semaphore>,
    ) {
        let (router, _slot) = match self.admit_mail(&id, kind, &instance, slots) {
            Ok(admitted) => admitted,
            Err(reason) => {
                tracing::debug!(node = %id, %reason, "refused a mail channel");
                let _ = responder.refuse(CloseCode::PolicyDenied);
                return;
            }
        };
        let node = self.mail_node(&id, kind).await;
        let gate = self.control_gate(&id);
        match responder.accept().await {
            Ok(channel) => serve_mail(router, node, gate, channel, control).await,
            Err(error) => tracing::debug!(node = %id, %error, "a mail channel did not open"),
        }
    }

    /// The router for a mail channel `instance` of node `id` opens, and the
    /// slot it holds until it closes, while the hub routes mail, grants the
    /// node `mail`, and the link has a slot left in `slots`.
    fn admit_mail(
        &self,
        id: &str,
        kind: NodeKind,
        instance: &Locator,
        slots: Arc<Semaphore>,
    ) -> Result<(HubRouter, OwnedSemaphorePermit), String> {
        let router = match self.mail.get() {
            Some(Ok(router)) => router.clone(),
            Some(Err(_)) => return Err(MAIL_STORE_CLOSED.to_owned()),
            None => return Err(MAIL_OFF.to_owned()),
        };
        {
            let linked = self.linked();
            let Some(node) = linked.get(id).filter(|node| {
                node.instances
                    .iter()
                    .any(|attached| attached.instance == *instance)
            }) else {
                return Err(MAIL_UNLINKED.to_owned());
            };
            let requester = match kind {
                NodeKind::Local => Requester::Local,
                NodeKind::Remote => Requester::Node(id),
            };
            let target = Target {
                id,
                scopes: &node.scopes,
            };
            authorize(requester, target, Resource::Mail, Action::Change)
                .map_err(|refusal| refusal.to_string())?;
        }
        let slot = slots
            .try_acquire_owned()
            .map_err(|_| MAIL_CHANNELS_FULL.to_owned())?;
        Ok((router, slot))
    }

    /// Node `id` as its mail names it: a process sharing the server's state
    /// is this machine, and a paired node goes by the name the hub has for
    /// it.
    pub(super) async fn mail_node(&self, id: &str, kind: NodeKind) -> SenderNode {
        if kind == NodeKind::Local {
            return self.own_mail_node();
        }
        let (pairing, wanted) = (Arc::clone(&self.pairing), id.to_owned());
        let label = blocking(move || {
            pairing.registry.list().ok().and_then(|records| {
                records
                    .into_iter()
                    .find(|record| record.id == wanted)
                    .map(|record| record.label().to_owned())
            })
        })
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| id.to_owned());
        SenderNode {
            id: id.to_owned(),
            label,
        }
    }

    /// Whether the hub grants node `id` `mail:control` now, read each time
    /// its owner would change the memberships of the node's sessions. A
    /// process sharing the server's state holds every scope.
    fn control_gate(self: &Arc<Self>, id: &str) -> ControlGate {
        let (hub, id) = (Arc::downgrade(self), id.to_owned());
        Arc::new(move || {
            hub.upgrade().is_some_and(|hub| {
                hub.linked()
                    .get(&id)
                    .is_some_and(|node| node.scopes.contains(&Scope::MailControl))
            })
        })
    }

    pub(crate) fn own_mail_node(&self) -> SenderNode {
        SenderNode {
            id: self.acceptor.identity().node_id().to_string(),
            label: host_label()
                .map_or_else(|| LOCAL_LABEL.to_owned(), |label| label.as_str().to_owned()),
        }
    }

    /// Whose version moves each time the hub's inbox may have changed.
    pub(crate) fn inbox_changes(&self) -> watch::Receiver<u64> {
        self.inbox.subscribe()
    }

    /// The spent budgets that wait in the hub's inbox.
    pub(crate) fn budgets(&self) -> &Arc<SpentBudgets> {
        &self.budgets
    }

    pub(crate) fn mail_router(&self) -> Option<HubRouter> {
        self.mail
            .get()
            .and_then(|router| router.as_ref().ok())
            .cloned()
    }
}

/// Routes the frames of `channel`, the mail channel of `node`, until it ends,
/// letting the owner change its sessions' memberships while `gate` says so.
/// A frame that breaks the protocol closes it, told on `control`.
async fn serve_mail(
    router: HubRouter,
    node: SenderNode,
    gate: ControlGate,
    channel: Channel,
    control: Control,
) {
    let id = channel.id();
    let (connection, frames) = router.connect_controlled(node, gate);
    let (mut reader, mut writer) = split(channel);
    let working = Arc::new(Semaphore::new(MAX_MAIL_TASKS));
    let reading = async {
        while let Some(frame) = read_frame(&mut reader).await? {
            let Some(task) = connection.receive(frame)? else {
                continue;
            };
            let Ok(permit) = Arc::clone(&working).acquire_owned().await else {
                break;
            };
            tokio::spawn(async move {
                task.await;
                drop(permit);
            });
        }
        Ok::<_, MailError>(())
    };
    let writing = async {
        while let Ok(frame) = frames.recv_async().await {
            write_frame(&mut writer, &frame).await?;
        }
        Ok(())
    };
    match future::or(reading, writing).await {
        Ok(()) => {}
        Err(MailError::Io(error)) => tracing::debug!(%error, "a mail channel ended"),
        Err(error) => {
            tracing::warn!(%error, "closed a mail channel that broke its protocol");
            let _ = control.send(Message::ChannelClosed {
                channel: id.to_string(),
                code: CloseCode::ProtocolError,
            });
        }
    }
}

/// A process's way to the hub that holds its machine's mail: the hub
/// `[link] mail_hub` names, else the server of this machine while it links
/// there, else the only paired hub it links to. A TUI reaches a paired hub
/// only through the node of its state. The mail channel moves as links to
/// those hubs open and end. A node without messaging of its own keeps the
/// way too, for the TUIs whose mail it relays.
pub(crate) struct NodeMail {
    host: Option<PeerHost>,
    named: Option<String>,
    runtime: Handle,
    routes: Mutex<MailRoutes>,
    /// The route the mail goes over now, which each mail channel the node
    /// relays for a TUI follows.
    holder: watch::Sender<Option<MailRoute>>,
}

#[derive(Default)]
struct MailRoutes {
    selected: Vec<Hub>,
    linked: Vec<MailRoute>,
    carrying: Option<JoinHandle<()>>,
}

#[derive(Clone)]
struct MailRoute {
    hub: Hub,
    link: Link,
    controller: String,
}

/// A link that may carry the mail, from [`NodeMail::open`] until it drops.
pub(crate) struct MailTurn<'a> {
    mail: &'a NodeMail,
    hub: Hub,
}

impl Drop for MailTurn<'_> {
    fn drop(&mut self) {
        let mut routes = self.mail.routes();
        routes.linked.retain(|route| route.hub != self.hub);
        self.mail.reroute(&mut routes);
    }
}

impl NodeMail {
    /// The way `host`, when the process has messaging, sends its mail.
    pub(crate) fn new(host: Option<PeerHost>, named: Option<String>, runtime: Handle) -> Self {
        Self {
            host,
            named,
            runtime,
            routes: Mutex::default(),
            holder: watch::Sender::new(None),
        }
    }

    /// Takes `hubs`, every hub the process links to now, as those that may
    /// hold its mail.
    pub(crate) fn choose(&self, hubs: &[Hub]) {
        let mut routes = self.routes();
        routes.selected = hubs.to_vec();
        self.reroute(&mut routes);
    }

    /// Takes `link`, a link to `hub` just made, as one the mail channel may
    /// go over until the answered turn drops.
    pub(crate) fn open(&self, hub: &Hub, link: &Link, controller: String) -> MailTurn<'_> {
        let mut routes = self.routes();
        routes.linked.push(MailRoute {
            hub: hub.clone(),
            link: link.clone(),
            controller,
        });
        self.reroute(&mut routes);
        MailTurn {
            mail: self,
            hub: hub.clone(),
        }
    }

    /// Whether `name`, a TUI's `mail_hub` under [link], names `hub` among
    /// the hubs this process links to, as [`mail_hub`] resolves it.
    #[cfg(unix)]
    fn names(&self, name: &str, hub: &Hub) -> bool {
        mail_hub(&self.routes().selected, Some(name), false) == Ok(Some(hub))
    }

    fn routes(&self) -> MutexGuard<'_, MailRoutes> {
        self.routes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Opens the mail channel over the route to the hub that holds the mail
    /// now, closing the one to any other, and logs which key to set when no
    /// hub fits.
    fn reroute(&self, routes: &mut MailRoutes) {
        let route = match held_over(routes, self.named.as_deref()) {
            Ok(route) => route.cloned(),
            Err(reason) => {
                if self.host.is_some() {
                    tracing::warn!(named = ?self.named, reason, "messaging has no hub");
                }
                None
            }
        };
        if self.holder.borrow().as_ref().map(|held| &held.hub)
            == route.as_ref().map(|route| &route.hub)
        {
            return;
        }
        if let Some(task) = routes.carrying.take() {
            task.abort();
        }
        routes.carrying = route.clone().zip(self.host.clone()).map(
            |(
                MailRoute {
                    hub,
                    link,
                    controller,
                },
                host,
            )| {
                tracing::info!(%hub, "messaging sends through this hub");
                if hub.is_node() {
                    let named = self.named.clone();
                    self.runtime
                        .spawn(mail_through_node(link, host, controller, named))
                } else {
                    self.runtime.spawn(link_mail(link, host, controller))
                }
            },
        );
        self.holder.send_replace(route);
    }

    /// Relays a mail channel a TUI of this state opened over the link
    /// `control` belongs to, frames unchanged, to the hub that holds the
    /// mail now, until either side ends it or the mail moves to another
    /// hub. Refused while no hub holds it, or while another hub than the
    /// one the header's `session` names does, as the TUI's `mail_hub`
    /// under [link] names it.
    #[cfg(unix)]
    pub(crate) async fn bridge(
        &self,
        mut header: OpenHeader,
        responder: Responder,
        control: Control,
    ) {
        let wanted = header.session.take();
        let mut holder = self.holder.subscribe();
        let Some(route) = holder.borrow_and_update().clone() else {
            tracing::debug!("{NO_MAIL_HOLDER}");
            let _ = responder.refuse(CloseCode::PolicyDenied);
            return;
        };
        if let Some(wanted) = wanted
            && !self.names(&wanted, &route.hub)
        {
            tracing::debug!(%wanted, holder = %route.hub, "{OTHER_MAIL_HOLDER}");
            let _ = responder.refuse(CloseCode::PolicyDenied);
            return;
        }
        let moved = async move {
            let _ = holder.changed().await;
            CloseCode::Superseded
        };
        relay(header, responder, control, route.link, moved).await;
    }
}

/// The route of `routes` the mail goes over: the link to the hub that holds
/// it. A TUI, which links to the node of its state and to no paired hub,
/// sends it to the server of this machine while `named` names no hub and
/// that server is linked, else through the node, which carries it to the
/// hub that holds it. `None` while that route is down, or why no hub fits.
fn held_over<'a>(
    routes: &'a MailRoutes,
    named: Option<&str>,
) -> Result<Option<&'a MailRoute>, &'static str> {
    let local_linked = routes
        .linked
        .iter()
        .any(|route| !matches!(route.hub, Hub::Paired { .. }) && !route.hub.is_node());
    if routes.selected.iter().any(Hub::is_node) && (named.is_some() || !local_linked) {
        return Ok(routes.linked.iter().find(|route| route.hub.is_node()));
    }
    let Some(holder) = mail_hub(&routes.selected, named, local_linked)? else {
        return Ok(None);
    };
    Ok(routes.linked.iter().find(|route| route.hub == *holder))
}

/// The hub of `hubs` that holds the mail, `None` for none at all, or why
/// none fits: the one `named` names, else the server of this machine while
/// `local_runs` or no paired hub is left, else the only paired hub. The node
/// of the state never holds it, though it may carry it there.
pub(super) fn mail_hub<'a>(
    hubs: &'a [Hub],
    named: Option<&str>,
    local_runs: bool,
) -> Result<Option<&'a Hub>, &'static str> {
    if let Some(name) = named {
        return named_among(hubs, name, |hub| match hub {
            Hub::Paired { id, label } => Some((id, label)),
            #[cfg(unix)]
            Hub::Local(_) | Hub::Node(_) => None,
        })
        .map(Some)
        .map_err(|unnamed| match unnamed {
            Unnamed::Unknown => MAIL_HUB_UNKNOWN,
            Unnamed::Ambiguous => MAIL_HUB_LABEL_SHARED,
        });
    }
    let (paired, local): (Vec<&Hub>, Vec<&Hub>) = hubs
        .iter()
        .filter(|hub| !hub.is_node())
        .partition(|hub| matches!(hub, Hub::Paired { .. }));
    if let Some(local) = local.first()
        && (local_runs || paired.is_empty())
    {
        return Ok(Some(local));
    }
    match paired[..] {
        [] => Ok(None),
        [only] => Ok(Some(only)),
        _ => Err(MAIL_HUB_AMBIGUOUS),
    }
}

/// Whether a process's hello `policy` asks for a link that carries only its
/// mail channel: it lists the mail service alone, shares no root, and takes
/// no new session.
pub(super) fn mail_only(policy: &Policy) -> bool {
    policy.services.len() == 1
        && policy.services.contains(LinkService::Mail.name())
        && policy.scopes.is_empty()
        && policy.roots.is_empty()
        && !policy.allow_new_sessions
}

/// The hello policy of a process that links only to message.
pub(super) fn mail_only_policy() -> Policy {
    Policy {
        services: BTreeSet::from([LinkService::Mail.name().to_owned()]),
        ..Policy::default()
    }
}

/// Opens a `mail` channel over `link` as controller `controller`, says
/// `host`'s hello, and once welcomed sends `host`'s mail through it until
/// it ends, which detaches the host again.
async fn link_mail(link: Link, host: PeerHost, controller: String) {
    match attach_mail(&link, &host, controller, None).await {
        Ok(carrying) => carrying.await,
        Err(error) => tracing::warn!(%error, "messaging did not attach to its hub"),
    }
}

/// [`link_mail`] over `link`, the link to the node of this state, for the
/// hub `named` names when it names one, again every [`NODE_MAIL_RETRY`]
/// after the node took no channel or the channel ended, as while the node
/// links to no hub that holds its mail, or to another, until aborted.
async fn mail_through_node(link: Link, host: PeerHost, controller: String, named: Option<String>) {
    loop {
        match attach_mail(&link, &host, controller.clone(), named.clone()).await {
            Ok(carrying) => carrying.await,
            Err(error) => tracing::debug!(%error, "the node of this state carries no mail for now"),
        }
        time::sleep(NODE_MAIL_RETRY).await;
    }
}

/// Why a mail channel carries none of a host's mail.
#[derive(Debug, thiserror::Error)]
pub(super) enum Unattached {
    #[error("the hub took no mail channel from this machine: {0}")]
    Refused(#[from] LinkError),
    #[error("the mail channel closed before the hub welcomed it: {0}")]
    Unwelcomed(#[from] MailError),
}

/// Opens a `mail` channel over `link` as controller `controller`, says
/// `host`'s hello, and once welcomed attaches `host` to it. Answers what
/// carries its frames until it ends, which detaches the host again. Over a
/// link to the node of this state, `mail_hub` names the hub the node is to
/// carry it to, which goes in the header's `session`.
pub(super) async fn attach_mail(
    link: &Link,
    host: &PeerHost,
    controller: String,
    mail_hub: Option<String>,
) -> Result<BoxFuture<'static, ()>, Unattached> {
    let request = random_id()?;
    let header = OpenHeader {
        session: mail_hub,
        ..OpenHeader::new(ChannelKind::Mail, request.to_string(), controller)
    };
    let channel = link.open(header).await?;
    let (mut reader, mut writer) = split(channel);
    let (node, control) = welcomed(&mut reader, &mut writer, host).await?;
    let (outbound, to_hub) = flume::bounded(MAIL_BACKLOG);
    let (from_hub, inbound) = flume::bounded(MAIL_BACKLOG);
    MailClient::attach(host, node, control, outbound, inbound, None);
    Ok(async move {
        let reading = async {
            while let Some(frame) = read_frame(&mut reader).await? {
                if from_hub.send_async(frame).await.is_err() {
                    break;
                }
            }
            Ok::<_, MailError>(())
        };
        let writing = async {
            while let Ok(frame) = to_hub.recv_async().await {
                write_frame(&mut writer, &frame).await?;
            }
            Ok::<_, MailError>(())
        };
        if let Err(error) = future::or(reading, writing).await {
            tracing::debug!(%error, "the mail channel to the hub ended");
        }
    }
    .boxed())
}

/// Says `host`'s hello and answers the machine the hub's welcome names, and
/// whether it lets its owner change the memberships of `host`'s sessions.
async fn welcomed(
    reader: &mut (impl AsyncRead + Unpin),
    writer: &mut (impl AsyncWrite + Unpin),
    host: &PeerHost,
) -> Result<(SenderNode, bool), MailError> {
    write_frame(writer, &host.mail_hello()).await?;
    match read_frame(reader).await? {
        Some(MailFrame::Welcome {
            node,
            label,
            control,
        }) => Ok((SenderNode { id: node, label }, control)),
        _ => Err(MailError::Protocol(NO_WELCOME)),
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use caudra_storage::StateDir;
    use test_case::test_case;

    use super::{MAIL_HUB_AMBIGUOUS, MAIL_HUB_LABEL_SHARED, MAIL_HUB_UNKNOWN, mail_hub};
    use crate::link::dial::Hub;

    #[cfg(unix)]
    const STATE: &str = "state";
    const FIRST: &str = "first";
    const SECOND: &str = "second";
    const UNKNOWN: &str = "unknown";
    #[cfg(unix)]
    const LOCAL_SOCKET: &str = "socket";
    const HUB_ID: &str = "node_38phrs88j1p40fz73ewyzqpehv";
    const LEGACY_HUB_ID: &str = "aLRxlCJBsQD_nG7nv3s6O5meCw9QWEyLt6OaKRAMFo0";

    fn id_of(name: &str) -> String {
        format!("{name}-id")
    }

    fn paired(name: &str) -> Hub {
        Hub::Paired {
            id: id_of(name),
            label: name.to_owned(),
        }
    }

    #[test_case(&[], None, Ok(None); "no_hub")]
    #[test_case(&[FIRST], None, Ok(Some(FIRST)); "the_only_hub")]
    #[test_case(&[FIRST, SECOND], None, Err(MAIL_HUB_AMBIGUOUS); "several_hubs")]
    #[test_case(&[FIRST, SECOND], Some(SECOND), Ok(Some(SECOND)); "the_named_hub")]
    #[test_case(&[FIRST], Some(UNKNOWN), Err(MAIL_HUB_UNKNOWN); "an_unknown_name")]
    fn mail_goes_to_the_named_or_only_hub(
        hubs: &[&str],
        named: Option<&str>,
        expected: Result<Option<&str>, &str>,
    ) {
        let hubs: Vec<Hub> = hubs.iter().map(|name| paired(name)).collect();
        let expected = expected.map(|hub| hub.map(paired));
        assert_eq!(
            mail_hub(&hubs, named, false).map(|hub| hub.cloned()),
            expected
        );
    }

    #[test]
    fn a_hub_is_named_by_its_id_too() {
        let hubs = [paired(FIRST), paired(SECOND)];
        assert_eq!(
            mail_hub(&hubs, Some(&id_of(SECOND)), false),
            Ok(Some(&hubs[1]))
        );
    }

    #[test]
    fn an_id_names_its_hub_over_a_hub_labelled_with_it() {
        let hubs = [
            Hub::Paired {
                id: id_of(FIRST),
                label: id_of(SECOND),
            },
            paired(SECOND),
        ];
        assert_eq!(
            mail_hub(&hubs, Some(&id_of(SECOND)), false),
            Ok(Some(&hubs[1]))
        );
    }

    #[test]
    fn a_label_several_hubs_share_names_none() {
        let hubs = [
            paired(FIRST),
            Hub::Paired {
                id: id_of(SECOND),
                label: FIRST.to_owned(),
            },
        ];
        assert_eq!(
            mail_hub(&hubs, Some(FIRST), false),
            Err(MAIL_HUB_LABEL_SHARED)
        );
    }

    #[test_case(HUB_ID ; "node_id")]
    #[test_case(LEGACY_HUB_ID ; "legacy_id")]
    fn a_hub_is_named_by_its_node_id_in_either_form(named: &str) {
        let hubs = [
            paired(FIRST),
            Hub::Paired {
                id: HUB_ID.to_owned(),
                label: SECOND.to_owned(),
            },
        ];
        assert_eq!(mail_hub(&hubs, Some(named), false), Ok(Some(&hubs[1])));
    }

    #[cfg(unix)]
    #[test]
    fn the_running_server_of_this_machine_holds_the_mail_unless_named() {
        let local = Hub::Local(LOCAL_SOCKET.into());
        let hubs = [paired(FIRST), local.clone()];
        assert_eq!(mail_hub(&hubs, None, true), Ok(Some(&local)));
        assert_eq!(mail_hub(&hubs, Some(FIRST), true), Ok(Some(&hubs[0])));
    }

    #[cfg(unix)]
    #[test_case(&[FIRST], false, Ok(Some(FIRST)); "the_only_paired_hub_while_no_server_runs")]
    #[test_case(&[FIRST, SECOND], false, Err(MAIL_HUB_AMBIGUOUS); "several_paired_hubs_while_no_server_runs")]
    #[test_case(&[], false, Ok(Some(LOCAL_SOCKET)); "the_server_to_come_without_paired_hubs")]
    #[test_case(&[FIRST, SECOND], true, Ok(Some(LOCAL_SOCKET)); "the_running_server_over_several_paired_hubs")]
    fn the_server_of_this_machine_holds_the_mail_only_while_it_runs(
        paired_hubs: &[&str],
        local_runs: bool,
        expected: Result<Option<&str>, &str>,
    ) {
        let local = Hub::Local(LOCAL_SOCKET.into());
        let mut hubs: Vec<Hub> = paired_hubs.iter().map(|name| paired(name)).collect();
        hubs.push(local.clone());
        let expected = expected.map(|hub| {
            hub.map(|name| match name {
                LOCAL_SOCKET => local.clone(),
                name => paired(name),
            })
        });
        assert_eq!(
            mail_hub(&hubs, None, local_runs).map(|hub| hub.cloned()),
            expected
        );
    }

    #[cfg(unix)]
    #[test_case(&[], Ok(None); "nothing_else")]
    #[test_case(&[FIRST], Ok(Some(FIRST)); "beside_one_paired_hub")]
    fn the_node_of_this_state_never_holds_the_mail(
        paired_hubs: &[&str],
        expected: Result<Option<&str>, &str>,
    ) {
        let mut hubs: Vec<Hub> = paired_hubs.iter().map(|name| paired(name)).collect();
        hubs.push(Hub::Node(StateDir::from_path(STATE.into())));
        assert_eq!(
            mail_hub(&hubs, None, true).map(|hub| hub.cloned()),
            expected.map(|hub| hub.map(paired))
        );
    }
}
