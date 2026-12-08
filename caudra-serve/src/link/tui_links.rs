//! The links the TUIs of a `caudra node`'s state open to it over its socket,
//! with the state's own key. The node keeps which TUIs link, lends hubs the
//! folders each TUI's policy names while it links, and notes which sessions
//! each holds and what each does, which it shows its paired hubs as its own.
//! Over each link it relays the channels a paired hub opens to a session
//! that TUI holds, and the TUI's mail channels to the hub that holds this
//! machine's mail, and takes no other channel a TUI opens. It passes on what
//! the hub that manages the machine lends, and the TUI's lease requests.
//!
//! Two TUIs may announce one session. The first to announce it holds it
//! until it stops announcing it or its link ends. Then the next to have
//! announced it holds it, in the order they did.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::Router;
use axum::extract::{Request, State};
use axum::response::Response;
use axum::routing::get;
use caudra_link::control::{
    Counter, Hello, Inventory, InventorySession, Message, Policy, ProcessKind,
};
use caudra_link::identity::Locator;
use caudra_link::{
    Acceptor, ChannelKind, CloseCode, HubAuthenticator, Link, LinkError, LinkOptions, NodeIdentity,
    OpenHeader, PublicIdentity, Session,
};
use caudra_storage::id::SessionId;
use futures_lite::future;
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use hyper::upgrade::Upgraded;
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use super::LINK_PATH;
use super::api::local::{TRANSPORT, switch, switched};
use super::channels::{Told, TuiRoute, TuiSession, TuiSessions};
use super::directory::announced_name;
use super::lending_relay::LendingRelay;
use super::mail::{MAIL_CHANNELS_FULL, NodeMail};
use super::moves::Runner;
use super::policy::LiveNodePolicy;

const NOT_A_TUI: &str = "refused a link from a process other than a TUI";
const NOT_MAIL: &str = "refused a channel a TUI opened: the node takes only its mail";
const SHARED_SESSION: &str = "two TUIs announce one session; the first to announce it holds it";
/// Mail channels one TUI's link relays at once: one for its messaging, and
/// one more to open in its place while the hub still sees the first close.
/// The hub holds no more than
/// [`MAX_MAIL_CHANNELS_PER_LINK`](super::mail::MAX_MAIL_CHANNELS_PER_LINK)
/// for the node and all its TUIs.
pub(super) const MAX_MAIL_CHANNELS_PER_TUI: usize = 2;

/// The TUIs linked to the node, and the sessions they hold.
pub(crate) struct TuiLinks {
    acceptor: Acceptor<StateKeyOnly>,
    hello: Hello,
    policy: LiveNodePolicy,
    /// Where each TUI's mail channel goes on to.
    mail: Arc<NodeMail>,
    /// What passes the hub's lending on to each TUI and its requests back.
    lending: Arc<LendingRelay>,
    stop: CancellationToken,
    generations: AtomicU64,
    tuis: Mutex<Tuis>,
    /// Marked each time what a TUI holds or tells of its sessions changes.
    changes: watch::Sender<()>,
    /// Marked each time a TUI tells that a list it serves may have changed.
    lists: watch::Sender<()>,
}

/// Admits no pairing and no paired node: only the state's own key links.
pub(super) struct StateKeyOnly;

impl HubAuthenticator for StateKeyOnly {
    fn invitation<'a>(&'a self, _: &'a Locator) -> BoxFuture<'a, caudra_link::Result<[u8; 32]>> {
        async { Err(LinkError::Closed(CloseCode::PolicyDenied)) }.boxed()
    }

    fn commit_pair<'a>(
        &'a self,
        _: &'a Locator,
        _: &'a PublicIdentity,
    ) -> BoxFuture<'a, caudra_link::Result<()>> {
        async { Err(LinkError::Closed(CloseCode::PolicyDenied)) }.boxed()
    }

    fn authorize<'a>(&'a self, _: &'a PublicIdentity) -> BoxFuture<'a, caudra_link::Result<()>> {
        async { Err(LinkError::Closed(CloseCode::PolicyDenied)) }.boxed()
    }
}

#[derive(Default)]
struct Tuis {
    linked: HashMap<Locator, LinkedTui>,
    /// Each session a TUI announced, with every TUI that announces it, in
    /// the order they did. The first holds it.
    claims: BTreeMap<SessionId, Vec<SessionHolder>>,
    /// The number the latest claim took.
    last_claim: u64,
}

struct LinkedTui {
    generation: u64,
    pid: u32,
    link: Link,
    /// Each session it announced last, as it did.
    shown: BTreeMap<SessionId, InventorySession>,
    /// What it told last of each session it announced.
    told: HashMap<SessionId, Told>,
}

/// The TUI that holds a session: its instance, the link it holds it over,
/// its tenure of the session, and the number of its claim, new each time
/// it comes to announce the session or its tenure of it changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SessionHolder {
    pub instance: Locator,
    pub generation: u64,
    pub tenure: Counter,
    pub claim: u64,
}

impl Tuis {
    /// The first claim on `session` and the TUI that made it, while it is
    /// linked over the link it claimed it on.
    fn holding(&self, session: &SessionId) -> Option<(&SessionHolder, &LinkedTui)> {
        let claim = self.claims.get(session)?.first()?;
        let tui = self
            .linked
            .get(&claim.instance)
            .filter(|tui| tui.generation == claim.generation)?;
        Some((claim, tui))
    }
}

/// A TUI linked to the node, as it last told it.
#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LinkedTuiView {
    pub instance: Locator,
    pub pid: u32,
    pub generation: u64,
    /// What it announced, whether or not it holds each.
    pub sessions: Vec<SessionId>,
}

impl TuiLinks {
    /// Takes links of `identity`, the state's own key, saying `hello`,
    /// lends the folders of each TUI to `policy`, relays each TUI's mail
    /// channel as `mail` routes it, and passes on what a hub lends through
    /// `lending`, until `stop`.
    pub(crate) fn new(
        identity: NodeIdentity,
        hello: Hello,
        policy: LiveNodePolicy,
        mail: Arc<NodeMail>,
        lending: Arc<LendingRelay>,
        stop: CancellationToken,
    ) -> Self {
        Self {
            acceptor: Acceptor::new(identity, StateKeyOnly),
            hello,
            policy,
            mail,
            lending,
            stop,
            generations: AtomicU64::default(),
            tuis: Mutex::default(),
            changes: watch::Sender::new(()),
            lists: watch::Sender::new(()),
        }
    }

    /// `GET /link`, where TUIs link, outside the secret the node's other
    /// routes ask for: the uid check and the handshake guard it.
    pub(crate) fn routes(self: Arc<Self>) -> Router {
        Router::new()
            .route(LINK_PATH, get(upgrade))
            .with_state(self)
    }

    /// Every TUI linked now.
    #[cfg(test)]
    pub(crate) fn tuis(&self) -> Vec<LinkedTuiView> {
        let tuis = self.lock();
        tuis.linked
            .iter()
            .map(|(instance, tui)| LinkedTuiView {
                instance: instance.clone(),
                pid: tui.pid,
                generation: tui.generation,
                sessions: tuis
                    .claims
                    .iter()
                    .filter(|(_, claims)| claims.iter().any(|claim| claim.instance == *instance))
                    .map(|(session, _)| *session)
                    .collect(),
            })
            .collect()
    }

    /// The TUI that holds `session`, if a linked one does.
    #[cfg(test)]
    pub(crate) fn holder(&self, session: SessionId) -> Option<SessionHolder> {
        self.lock().claims.get(&session)?.first().cloned()
    }

    fn lock(&self) -> MutexGuard<'_, Tuis> {
        self.tuis.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The session `upgraded` proves the state's own key on. A link of any
    /// other mode is refused before its handshake.
    async fn accept(&self, upgraded: Upgraded) -> Result<Session, LinkError> {
        let (stream, local) = switched(upgraded).await?;
        if !local {
            return Err(LinkError::Closed(CloseCode::PolicyDenied));
        }
        self.acceptor
            .accept_local(TRANSPORT.local(stream).await?, true)
            .await
    }

    /// Serves the link `session` opened until it ends or the node stops,
    /// then forgets what its TUI lent and announced unless a later link of
    /// the same TUI superseded it.
    async fn serve(self: Arc<Self>, session: Session) {
        let generation = self.generations.fetch_add(1, Ordering::Relaxed) + 1;
        let options = LinkOptions {
            addresses: Vec::new(),
            hello: self.hello.clone(),
            link_epoch: Counter(generation),
            authorize: Arc::new(admit_mail),
        };
        let (link, driver) = match Link::start(session, options) {
            Ok(started) => started,
            Err(error) => {
                tracing::warn!(%error, "a TUI's link did not start");
                return;
            }
        };
        let driven = tokio::spawn(driver);
        let instance = match link.ready().await {
            Ok(negotiated)
                if negotiated.peer.process_kind != ProcessKind::Tui
                    || negotiated.selected.is_local_control() =>
            {
                tracing::warn!(process = ?negotiated.peer.process_kind, pid = negotiated.peer.pid, "{NOT_A_TUI}");
                link.close(CloseCode::PolicyDenied);
                None
            }
            Ok(negotiated) => {
                let instance = negotiated.peer.instance.clone();
                self.attach(&negotiated.peer, generation, &link);
                self.lending.attach(generation, link.clone());
                future::or(
                    self.listen(&instance, generation, &link),
                    relay_mail(&self.mail, &link),
                )
                .await;
                self.lending.detach(generation);
                Some(instance)
            }
            Err(error) => {
                tracing::debug!(%error, "a TUI's link ended before its hello");
                None
            }
        };
        let code = match driven.await {
            Ok(Ok(())) => CloseCode::Normal,
            Ok(Err(error)) => error.close_code(),
            Err(_) => CloseCode::LinkLost,
        };
        link.close(code.clone());
        if let Some(instance) = instance {
            self.detach(&instance, generation, &code);
        }
    }

    /// Notes the TUI `hello` names as linked over `link`, in place of any
    /// earlier link of the same TUI, and lends its folders.
    fn attach(&self, hello: &Hello, generation: u64, link: &Link) {
        let roots = canonical_roots(&hello.policy);
        let mut tuis = self.lock();
        let superseded = tuis.linked.insert(
            hello.instance.clone(),
            LinkedTui {
                generation,
                pid: hello.pid,
                link: link.clone(),
                shown: BTreeMap::new(),
                told: HashMap::new(),
            },
        );
        if let Some(old) = superseded {
            old.link.close(CloseCode::Superseded);
            self.withdraw(old.generation);
            forget_claims(&mut tuis.claims, &hello.instance);
        }
        self.lend(generation, roots);
        drop(tuis);
        self.changes.send_replace(());
        tracing::info!(pid = hello.pid, "a TUI linked");
    }

    /// Forgets the TUI `instance` linked over the link of `generation`,
    /// which ended with `code`, unless a later link of it superseded that
    /// one.
    pub(super) fn detach(&self, instance: &Locator, generation: u64, code: &CloseCode) {
        let mut tuis = self.lock();
        let Entry::Occupied(linked) = tuis.linked.entry(instance.clone()) else {
            return;
        };
        if linked.get().generation != generation {
            return;
        }
        let gone = linked.remove();
        forget_claims(&mut tuis.claims, instance);
        self.withdraw(generation);
        drop(tuis);
        self.changes.send_replace(());
        tracing::info!(pid = gone.pid, ?code, "a TUI's link ended");
    }

    /// Hears what TUI `instance` tells over `link` until it ends, it turns
    /// linking off, or the node stops.
    async fn listen(&self, instance: &Locator, generation: u64, link: &Link) {
        let mut control = link.control();
        let mut inventory = Inventory::default();
        loop {
            let message = tokio::select! {
                message = control.recv() => message,
                () = self.stop.cancelled() => {
                    link.close(CloseCode::Normal);
                    return;
                }
            };
            let heard = match message {
                Ok(message @ Message::Inventory { .. }) => {
                    inventory.push(&message).map(|complete| {
                        if let Some((_, sessions)) = complete {
                            self.note_sessions(instance, generation, sessions);
                        }
                    })
                }
                Ok(Message::Policy(policy)) => {
                    let revision = policy.revision;
                    self.note_policy(instance, generation, policy);
                    control.send(Message::PolicyAck { revision })
                }
                Ok(Message::Unlink { .. }) => {
                    link.close(CloseCode::LinkDisabled);
                    return;
                }
                Ok(Message::Status {
                    session,
                    state,
                    needs_attention,
                    activity,
                    ..
                }) => {
                    let told = Told {
                        state,
                        needs_attention,
                        activity,
                    };
                    self.note_status(instance, generation, &session, told);
                    Ok(())
                }
                Ok(Message::Saved { .. }) => {
                    self.changes.send_replace(());
                    self.lists.send_replace(());
                    Ok(())
                }
                Ok(Message::Changed { .. }) => {
                    self.lists.send_replace(());
                    Ok(())
                }
                Ok(
                    message @ (Message::LeaseRequest { .. }
                    | Message::QuotaReading { .. }
                    | Message::HubProvidersRefused { .. }),
                ) => {
                    self.lending.told_by(generation, message);
                    Ok(())
                }
                Ok(message) => {
                    tracing::debug!(?message, "ignored a TUI's control message");
                    Ok(())
                }
                Err(error) => {
                    tracing::debug!(%error, "a TUI's control channel ended");
                    return;
                }
            };
            if let Err(error) = heard {
                tracing::warn!(%error, "closed a TUI's link that broke its protocol");
                link.close(error.close_code());
                return;
            }
        }
    }

    /// Takes `policy` as what TUI `instance` allows now, lending its
    /// folders in place of those it lent before, unless a later link of it
    /// superseded the one of `generation`.
    pub(super) fn note_policy(&self, instance: &Locator, generation: u64, policy: Policy) {
        let roots = canonical_roots(&policy);
        let tuis = self.lock();
        if tuis
            .linked
            .get(instance)
            .is_some_and(|tui| tui.generation == generation)
        {
            self.lend(generation, roots);
        }
    }

    /// Takes `sessions` as all TUI `instance` holds now, unless a later
    /// link of it superseded the one of `generation`.
    fn note_sessions(&self, instance: &Locator, generation: u64, sessions: Vec<InventorySession>) {
        let shown: BTreeMap<SessionId, InventorySession> = sessions
            .into_iter()
            .filter(|announced| !announced.private)
            .filter_map(|announced| match announced.session.parse() {
                Ok(session) => Some((session, announced)),
                Err(error) => {
                    tracing::debug!(%error, "ignored a session a TUI announced");
                    None
                }
            })
            .collect();
        let held: BTreeMap<SessionId, Counter> = shown
            .iter()
            .map(|(session, announced)| (*session, announced.epoch))
            .collect();
        let mut guard = self.lock();
        let tuis = &mut *guard;
        let Some(tui) = tuis
            .linked
            .get_mut(instance)
            .filter(|tui| tui.generation == generation)
        else {
            return;
        };
        tui.told.retain(|session, _| shown.contains_key(session));
        tui.shown = shown;
        for (session, claims) in &mut tuis.claims {
            claims.retain(|claim| claim.instance != *instance || held.contains_key(session));
        }
        tuis.claims.retain(|_, claims| !claims.is_empty());
        for (session, tenure) in held {
            let claims = tuis.claims.entry(session).or_default();
            let mut claimed = || {
                tuis.last_claim += 1;
                tuis.last_claim
            };
            if let Some(claim) = claims.iter_mut().find(|claim| claim.instance == *instance) {
                if claim.tenure != tenure {
                    claim.tenure = tenure;
                    claim.claim = claimed();
                }
                continue;
            }
            if let Some(first) = claims.first() {
                tracing::warn!(%session, holder = %first.instance, claimant = %instance, "{SHARED_SESSION}");
            }
            claims.push(SessionHolder {
                instance: instance.clone(),
                generation,
                tenure,
                claim: claimed(),
            });
        }
        drop(guard);
        self.changes.send_replace(());
    }

    /// Takes `told` as what TUI `instance` tells `session` does now, unless
    /// it did not announce it or a later link of it superseded the one of
    /// `generation`.
    fn note_status(&self, instance: &Locator, generation: u64, session: &str, told: Told) {
        let Ok(session) = session.parse::<SessionId>() else {
            return;
        };
        let mut tuis = self.lock();
        let Some(tui) = tuis
            .linked
            .get_mut(instance)
            .filter(|tui| tui.generation == generation && tui.shown.contains_key(&session))
        else {
            return;
        };
        tui.told.insert(session, told);
        drop(tuis);
        self.changes.send_replace(());
    }

    fn lend(&self, lender: u64, roots: Vec<PathBuf>) {
        if let Err(error) = self.policy.lend_roots(lender, roots) {
            tracing::warn!(%error, "could not reach the folders of a TUI");
        }
    }

    fn withdraw(&self, lender: u64) {
        if let Err(error) = self.policy.withdraw_roots(lender) {
            tracing::warn!(%error, "could not take back the folders of a TUI that went");
        }
    }
}

impl TuiSessions for TuiLinks {
    fn sessions(&self) -> Vec<TuiSession> {
        let tuis = self.lock();
        tuis.claims
            .keys()
            .filter_map(|id| {
                let (claim, tui) = tuis.holding(id)?;
                let shown = tui.shown.get(id)?;
                Some(TuiSession {
                    id: *id,
                    name: announced_name(shown.title.clone(), shown.prompt.clone()),
                    project: shown.project.clone(),
                    runner: Runner {
                        instance: claim.instance.clone(),
                        tenure: claim.tenure,
                    },
                    told: tui.told.get(id).cloned(),
                })
            })
            .collect()
    }

    fn route(&self, session: SessionId) -> Option<TuiRoute> {
        let tuis = self.lock();
        let (claim, tui) = tuis
            .holding(&session)
            .filter(|(_, tui)| tui.shown.contains_key(&session))?;
        Some(TuiRoute {
            link: tui.link.clone(),
            claim: claim.claim,
        })
    }

    fn changes(&self) -> watch::Receiver<()> {
        self.changes.subscribe()
    }

    fn lists(&self) -> watch::Receiver<()> {
        self.lists.subscribe()
    }
}

async fn upgrade(State(links): State<Arc<TuiLinks>>, request: Request) -> Response {
    switch(request, move |upgraded| async move {
        let session = match upgraded {
            Ok(upgraded) => links.accept(upgraded).await,
            Err(error) => Err(error),
        };
        match session {
            Ok(session) => links.serve(session).await,
            Err(error) => {
                tracing::info!(%error, code = ?error.close_code(), "refused a TUI's link");
            }
        }
    })
}

/// Relays each mail channel the TUI opens over `link` to the hub that
/// holds this machine's mail, as `mail` routes it, until the link ends. It
/// refuses those past [`MAX_MAIL_CHANNELS_PER_TUI`] open at once, before
/// they take one of the hub's slots for the node's link.
pub(super) async fn relay_mail(mail: &Arc<NodeMail>, link: &Link) {
    let slots = Arc::new(Semaphore::new(MAX_MAIL_CHANNELS_PER_TUI));
    let mut channels = JoinSet::new();
    loop {
        let opened = tokio::select! {
            opened = link.accept() => opened,
            _ = channels.join_next(), if !channels.is_empty() => continue,
        };
        let Ok((header, responder)) = opened else {
            return;
        };
        let Ok(slot) = Arc::clone(&slots).try_acquire_owned() else {
            tracing::debug!("refused a TUI's mail channel: {MAIL_CHANNELS_FULL}");
            let _ = responder.refuse(CloseCode::PolicyDenied);
            continue;
        };
        let (mail, control) = (Arc::clone(mail), link.control());
        channels.spawn(async move {
            mail.bridge(header, responder, control).await;
            drop(slot);
        });
    }
}

/// Admits only the mail channels a TUI opens, before the node hears of one.
fn admit_mail(header: &OpenHeader) -> Result<(), LinkError> {
    if header.kind == ChannelKind::Mail.as_str() {
        return Ok(());
    }
    tracing::debug!(kind = header.kind, "{NOT_MAIL}");
    Err(LinkError::Closed(CloseCode::PolicyDenied))
}

fn forget_claims(claims: &mut BTreeMap<SessionId, Vec<SessionHolder>>, instance: &Locator) {
    for held in claims.values_mut() {
        held.retain(|claim| claim.instance != *instance);
    }
    claims.retain(|_, held| !held.is_empty());
}

/// The folders `policy` names that exist, resolved.
fn canonical_roots(policy: &Policy) -> Vec<PathBuf> {
    policy
        .roots
        .iter()
        .filter_map(|root| PathBuf::from(root).canonicalize().ok())
        .collect()
}
