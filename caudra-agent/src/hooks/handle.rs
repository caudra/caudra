//! The cloneable face of a session's hook runtime: requests the actor answers, signals it
//! takes without answering, the mirror and its events, outbox claims, and the session's peers
//! with the observer of their messages. The actor handles a claim in order with the signals sent
//! before it, and stores it before it resolves. It never waits on a firing, so neither does a
//! claim.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as SyncMutex, MutexGuard};

use arc_swap::ArcSwap;
use async_lock::Mutex;
use caudra_hooks::engine::FiringOutcome;
use caudra_hooks::event::CommissionFinishedDetail;
use caudra_hooks::host::{ActionReply, ActionRequest, CallSite, DeliveryMode, HostResult};
use caudra_hooks::limits::LimitRefusal;
use caudra_hooks::request::{
    DeliveryGate, HookError, HookRequest, HookResponse, OutboxClaim, SessionSignal,
};
use caudra_hooks::snapshot::{
    ActionStatus, FiringSummary, HookEvent, HookSnapshot, HookState, MAX_RECENT_FIRINGS, OutboxItem,
};
use caudra_hooks::spec::HookSpec;
use caudra_storage::hooks::HookActionEnd;
use caudra_storage::id::{RequestId, SessionId};
use flume::{RecvError, TrySendError, WeakSender};
use serde_json::Value;
use tracing::{debug, warn};

use super::authorization::{
    ArmApproval, ArmReview, arm_action, arm_identity, arm_intent, arm_tool,
};
use super::clock::Clock;
use super::manager::{NOT_REVIEWED, awaits_a_person};
use super::messaging::{Messaging, Observed, Observer, Watching};
use super::outbox::Outbox;
use super::registry;
use super::reminder::Reminder;
use super::store::{HookStore, Mirrored};
use super::work_finished::WorkChecked;
use crate::peers::{MessageObserver, PeerSession};
use crate::permissions::PermissionManager;
use crate::types::HOST_EVENT_RUN_ID;
use crate::{AnswerBroker, CancelToken, Envelope, EventSender};

/// Events a frontend has not taken yet; past this the oldest news is dropped, and the mirror
/// still holds it.
const EVENT_CAPACITY: usize = 1024;

pub(super) type Reply<T> = flume::Sender<Result<T, HookError>>;

/// What reaches the actor: requests, signals and claims from the frontends and the agent loop,
/// host calls and endings from firing threads, the messages the observer matched and the peers
/// to answer them through, and the ends of what runs off the actor.
pub(super) enum Command {
    Request {
        request: HookRequest,
        requester: Requester,
        reply: Reply<HookResponse>,
    },
    /// The registration an arming names, for the gateway to review before it is sent.
    Review {
        name: String,
        spec: Option<Box<HookSpec>>,
        args: Option<Value>,
        reply: Reply<ArmReview>,
    },
    Signal(SessionSignal),
    Claim {
        gate: DeliveryGate,
        reply: Reply<Option<OutboxClaim>>,
    },
    Admit {
        fire_id: String,
        reply: flume::Sender<Result<(), LimitRefusal>>,
    },
    Act {
        fire_id: String,
        site: CallSite,
        request: ActionRequest,
        reply: flume::Sender<HostResult<ActionReply>>,
    },
    Finished {
        fire_id: String,
        outcome: FiringOutcome,
    },
    /// A message the session offered the observer, which matched it.
    Observed(Box<Observed>),
    /// A commission the session's agent requested finished, as its outcome mail told the
    /// observer.
    CommissionFinished(Box<CommissionFinishedDetail>),
    /// The session's peers to message through from now on, or none. `booting` when it was sent
    /// before the runtime armed what its observer watches.
    Messaging {
        messaging: Option<Arc<dyn Messaging>>,
        booting: bool,
    },
    /// A check of the work the session published that ended off the actor, read through the
    /// session of attach `attachment`.
    WorkChecked {
        attachment: u64,
        checked: Result<WorkChecked, String>,
    },
    Shutdown(flume::Sender<()>),
}

/// Who sent a request, which decides what authorizes an arming in it.
pub(super) enum Requester {
    /// The session's front end or an SDK or ACP client. Nothing reviewed its arming, so the
    /// session's mode and rules must settle it.
    Client,
    /// The model's `hooks` tool, which answers it, so the reminder leaves the change out. Its
    /// arming carries what the gateway settled for the registration it reviewed.
    Tool(Option<ArmApproval>),
    /// A front end's arming whose permission prompt settled the registration it reviewed.
    Prompted(ArmApproval),
}

/// Where a front end's arming raises its permission prompt: the session's permissions, the
/// session's events every front end shows the prompt from, and the answers it waits on.
pub struct ArmPrompt {
    pub permissions: Arc<PermissionManager>,
    /// Weak, so a prompt never keeps the session's events open past its agents.
    pub events: WeakSender<Envelope>,
    pub answers: Arc<AnswerBroker>,
}

impl ArmPrompt {
    /// Asks about `review`'s arming as the `hooks` tool's gateway does, with the whole
    /// registration on the prompt, and answers what settled it.
    async fn settle(&self, review: ArmReview) -> Result<ArmApproval, HookError> {
        let refused = |reason: String| HookError::Refused {
            name: review.name.clone(),
            reason,
        };
        let events = self.events.upgrade().ok_or(HookError::Unavailable)?;
        let request_id = RequestId::generate().to_string();
        self.permissions
            .enforce_with_intent(
                &arm_tool(),
                &arm_intent(review.scope()).with_action(arm_action(&review.name)),
                &review.input,
                &EventSender::new(events, HOST_EVENT_RUN_ID),
                Some(&self.answers),
                &request_id,
                &CancelToken::none(),
                None,
                Some(arm_identity()),
                false,
            )
            .await
            .map_err(|error| refused(error.to_string()))?;
        let by = self
            .permissions
            .take_arm_settlement(&request_id)
            .ok_or_else(|| refused(NOT_REVIEWED.to_owned()))?;
        Ok(ArmApproval::settled_by(review, by))
    }
}

/// What the actor, the handles and the registry share.
pub(super) struct Shared {
    pub(super) session_id: SessionId,
    pub(super) commands: flume::Sender<Command>,
    /// Set before the actor drops the commands still waiting when it stops. Nothing answers a
    /// command sent after that, so its sender looks here once it sent.
    closed: AtomicBool,
    pub(super) store: HookStore,
    /// The outbox with the session counters; the mirror's `session` and `outbox` change only
    /// under this lock.
    pub(super) outbox: Mutex<Outbox>,
    pub(super) clock: Arc<dyn Clock>,
    state: ArcSwap<HookState>,
    pub(super) reminder: SyncMutex<Reminder>,
    events: flume::Sender<HookEvent>,
    receiver: flume::Receiver<HookEvent>,
    /// What the message observers match against; only the actor replaces it.
    pub(super) watching: Arc<ArcSwap<Watching>>,
    /// Disconnects once the actor armed what it restored and launched.
    booted: flume::Receiver<()>,
}

#[derive(Clone)]
pub struct HookHandle(Arc<Shared>);

/// The actor's end of the command channel. However the actor stops, abandoned mid-await
/// included, dropping it answers the commands still waiting `Unavailable`, and one sent later
/// finds `closed` set.
pub(super) struct Inbox {
    shared: Arc<Shared>,
    commands: flume::Receiver<Command>,
}

impl Shared {
    pub(super) fn new(
        session_id: SessionId,
        commands: flume::Sender<Command>,
        store: HookStore,
        outbox: Outbox,
        clock: Arc<dyn Clock>,
        booted: flume::Receiver<()>,
    ) -> Self {
        let (events, receiver) = flume::bounded(EVENT_CAPACITY);
        let state = HookState {
            session: outbox.view(),
            ..HookState::default()
        };
        Self {
            session_id,
            commands,
            closed: AtomicBool::new(false),
            store,
            outbox: Mutex::new(outbox),
            clock,
            state: ArcSwap::from_pointee(state),
            reminder: SyncMutex::new(Reminder::default()),
            events,
            receiver,
            watching: Arc::new(ArcSwap::from_pointee(Watching::default())),
            booted,
        }
    }

    pub(super) fn state(&self) -> Arc<HookState> {
        self.state.load_full()
    }

    pub(super) fn reminder(&self) -> MutexGuard<'_, Reminder> {
        self.reminder
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// Announces a change the mirror already holds. A full channel drops its oldest event: the
    /// mirror stays right, and a frontend that fell behind reads it.
    pub(super) fn emit(&self, event: HookEvent) {
        let Err(TrySendError::Full(event)) = self.events.try_send(event) else {
            return;
        };
        debug!(session = %self.session_id, "oldest hook event dropped");
        let _ = self.receiver.try_recv();
        let _ = self.events.try_send(event);
    }

    fn update(&self, change: impl Fn(&mut HookState)) {
        self.state.rcu(|current| {
            let mut next = HookState::clone(current);
            change(&mut next);
            next
        });
    }

    /// Publishes the session row and the outbox of `outbox`, which the caller holds locked.
    pub(super) fn publish_outbox(&self, outbox: &Outbox, now: i64) {
        let session = outbox.view();
        let items = outbox.items(now);
        let current = self.state.load();
        let session_changed = current.session != session;
        let items_changed = current.outbox != items;
        if !session_changed && !items_changed {
            return;
        }
        self.update(|state| {
            state.session = session.clone();
            state.outbox = items.clone();
        });
        if session_changed {
            self.emit(HookEvent::Session(Box::new(session)));
        }
        if items_changed {
            self.emit(HookEvent::Outbox(items));
        }
    }

    pub(super) fn publish_hook(&self, snapshot: HookSnapshot) {
        if self.state.load().find(&snapshot.name) == Some(&snapshot) {
            return;
        }
        self.update(|state| {
            let hooks = &mut state.hooks;
            match hooks.binary_search_by(|listed| listed.name.cmp(&snapshot.name)) {
                Ok(index) => hooks[index] = snapshot.clone(),
                Err(index) => hooks.insert(index, snapshot.clone()),
            }
        });
        self.emit(HookEvent::Hook(Box::new(snapshot)));
    }

    /// Forgets hooks that are gone.
    pub(super) fn retain_hooks(&self, keep: impl Fn(&str) -> bool) {
        if self
            .state
            .load()
            .hooks
            .iter()
            .all(|listed| keep(&listed.name))
        {
            return;
        }
        self.update(|state| state.hooks.retain(|listed| keep(&listed.name)));
    }

    /// Records a firing's newest summary; a row it `absorbed` leaves the list.
    pub(super) fn publish_firing(&self, firing: FiringSummary, absorbed: Option<String>) {
        self.update(|state| {
            let recent = &mut state.recent;
            if let Some(absorbed) = &absorbed {
                recent.retain(|row| row.fire_id != *absorbed);
            }
            match recent.iter_mut().find(|row| row.fire_id == firing.fire_id) {
                Some(row) => *row = firing.clone(),
                None => recent.insert(0, firing.clone()),
            }
            recent.truncate(MAX_RECENT_FIRINGS);
        });
        self.emit(HookEvent::Firing {
            firing: Box::new(firing),
            absorbed,
        });
    }

    pub(super) fn replace_recent(&self, recent: Vec<FiringSummary>) {
        self.update(|state| state.recent = recent.clone());
    }

    /// Journals how queued deliveries ended without reaching the model.
    pub(super) async fn end_deliveries(
        &self,
        items: &[OutboxItem],
        status: ActionStatus,
        error: Option<&str>,
    ) {
        for item in items {
            let end = HookActionEnd {
                status: status.to_row(),
                result: None,
                error: error.map(str::to_owned),
                target: None,
            };
            if let Err(error) = self
                .store
                .finish_action(item.fire_id.clone(), item.seq, end)
                .await
            {
                warn!(
                    session = %self.session_id,
                    hook = item.hook,
                    fire_id = item.fire_id,
                    seq = item.seq,
                    %status,
                    %error,
                    "hook delivery not journaled"
                );
            }
        }
    }

    /// Answers [`HookHandle::claim`] on the actor. A `guide` claim comes from a running
    /// turn, which cannot see what holds the session, so it leaves the observed gate alone. An
    /// item of a hook that `refusal` now stops is dropped with its reason instead.
    pub(super) async fn claim(
        &self,
        gate: DeliveryGate,
        mut refusal: impl FnMut(&str) -> Option<String>,
    ) -> Result<Option<OutboxClaim>, HookError> {
        let mut outbox = self.outbox.lock().await;
        let expired = outbox.take_expired(gate.now);
        self.end_deliveries(&expired, ActionStatus::Expired, None)
            .await;
        if gate.mode != DeliveryMode::Guide {
            outbox.observe(&gate);
        }
        let claimed = loop {
            let Some((fire_id, seq)) = outbox.claimable(&gate) else {
                break Ok(None);
            };
            if let Some(reason) = outbox.hook_of(&fire_id, seq).and_then(&mut refusal) {
                let dropped: Vec<OutboxItem> = outbox.remove(&fire_id, seq).into_iter().collect();
                self.end_deliveries(&dropped, ActionStatus::Dropped, Some(&reason))
                    .await;
                continue;
            }
            match self.store.delivery_queued(fire_id.clone(), seq).await {
                Ok(true) => break Ok(outbox.claim(&fire_id, seq, &gate)),
                Ok(false) => {
                    outbox.remove(&fire_id, seq);
                }
                Err(error) => break Err(error),
            }
        };
        self.publish_outbox(&outbox, gate.now);
        claimed
    }
}

impl Inbox {
    pub(super) fn new(shared: Arc<Shared>, commands: flume::Receiver<Command>) -> Self {
        Self { shared, commands }
    }

    pub(super) async fn recv(&self) -> Result<Command, RecvError> {
        self.commands.recv_async().await
    }
}

impl Drop for Inbox {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::SeqCst);
        drop(self.commands.drain());
    }
}

impl HookHandle {
    pub(super) fn new(shared: Arc<Shared>) -> Self {
        Self(shared)
    }

    pub(super) fn shared(&self) -> &Arc<Shared> {
        &self.0
    }

    /// The runtime of a session open in this process.
    pub fn lookup(session_id: SessionId) -> Option<Self> {
        registry::lookup(session_id).map(Self)
    }

    pub fn session_id(&self) -> SessionId {
        self.0.session_id
    }

    /// Resolves once the runtime armed what it restored and launched, which its mirror shows. A
    /// main run waits for it before it takes in its prompt.
    pub async fn booted(&self) {
        let _ = self.0.booted.recv_async().await;
    }

    /// Whether the runtime armed what it restored and launched.
    pub fn is_booted(&self) -> bool {
        self.0.booted.is_disconnected()
    }

    /// A request from the session's front end or a client. Its arming is authorized by the
    /// session's mode and rules alone, or by an earlier approval of the same registration.
    pub async fn request(&self, request: HookRequest) -> Result<HookResponse, HookError> {
        self.ask(|reply| Command::Request {
            request,
            requester: Requester::Client,
            reply,
        })
        .await
    }

    /// [`Self::request`] from a front end a person answers permission prompts at. An arming
    /// the mode and rules leave to a person raises `prompt` with the whole registration, and
    /// arms only once it is approved. One they refuse is refused without asking.
    pub async fn request_asking(
        &self,
        request: HookRequest,
        prompt: &ArmPrompt,
    ) -> Result<HookResponse, HookError> {
        let HookRequest::Arm {
            name,
            spec,
            args,
            origin,
        } = request
        else {
            return self.request(request).await;
        };
        let arming = |spec| HookRequest::Arm {
            name: name.clone(),
            spec,
            args: args.clone(),
            origin,
        };
        match self.request(arming(spec.clone())).await {
            Err(HookError::Refused { reason, .. }) if awaits_a_person(&reason) => {}
            answered => return answered,
        }
        let review = self
            .review(name.clone(), spec.clone(), args.clone())
            .await?;
        let approval = prompt.settle(review).await?;
        self.ask(|reply| Command::Request {
            request: arming(spec),
            requester: Requester::Prompted(approval),
            reply,
        })
        .await
    }

    /// [`Self::request`] for the model's `hooks` tool, with what the gateway settled for the
    /// registration its arming reviewed.
    pub(crate) async fn request_from_tool(
        &self,
        request: HookRequest,
        approval: Option<ArmApproval>,
    ) -> Result<HookResponse, HookError> {
        self.ask(|reply| Command::Request {
            request,
            requester: Requester::Tool(approval),
            reply,
        })
        .await
    }

    /// The registration an arming of `name` would arm, with the permission input the gateway
    /// reviews: `spec` or the registered one, with `args` or the stored ones.
    pub(crate) async fn review(
        &self,
        name: String,
        spec: Option<Box<HookSpec>>,
        args: Option<Value>,
    ) -> Result<ArmReview, HookError> {
        self.ask(|reply| Command::Review {
            name,
            spec,
            args,
            reply,
        })
        .await
    }

    /// Never waits; a runtime that stopped ignores it.
    pub fn signal(&self, signal: SessionSignal) {
        let _ = self.0.commands.send(Command::Signal(signal));
    }

    /// The mirror, already holding every change its events announce.
    pub fn state(&self) -> Arc<HookState> {
        self.0.state()
    }

    pub fn events(&self) -> flume::Receiver<HookEvent> {
        self.0.receiver.clone()
    }

    /// The runtime's clock, in unix milliseconds.
    pub fn now_ms(&self) -> i64 {
        self.0.clock.now_ms()
    }

    /// Messages from now on through `session`, the session's peers, or through none.
    pub fn attach_messaging(&self, session: Option<PeerSession>) {
        self.attach(session.map(|session| Arc::new(session) as Arc<dyn Messaging>));
    }

    /// [`Self::attach_messaging`] through any [`Messaging`].
    pub fn attach(&self, messaging: Option<Arc<dyn Messaging>>) {
        let _ = self.0.commands.send(Command::Messaging {
            messaging,
            booting: !self.is_booted(),
        });
    }

    /// For [`PeerSession::set_observer`]: turns the messages the session receives into
    /// `message_received` events.
    pub fn message_observer(&self) -> Arc<dyn MessageObserver> {
        Arc::new(Observer {
            watching: Arc::clone(&self.0.watching),
            commands: self.0.commands.clone(),
        })
    }

    /// Takes the next `guide` item, never a `settled` one, for a running turn's next model
    /// request. The gate cannot see a queued human prompt here, so the caller holds the claim
    /// back while one waits.
    pub async fn claim_guidance(&self) -> Result<Option<OutboxClaim>, HookError> {
        self.claim(DeliveryGate {
            mode: DeliveryMode::Guide,
            settled: false,
            prompt_queued: false,
            modal_open: false,
            peers_first: false,
            now: self.now_ms(),
        })
        .await
    }

    /// Takes the next delivery `gate` allows, after the latch, the turn rate, the unattended cap
    /// and the backoff. It stays queued until the session saves the message it becomes, which
    /// takes it out in the same transaction, so a crash before that delivers it again and one
    /// after never does. Expired items, and those of a hook whose own expiry passed, leave on
    /// the way. The runtime takes it after every signal sent before it; one that is stopping or
    /// stopped answers `Unavailable` and keeps its items.
    pub async fn claim(&self, gate: DeliveryGate) -> Result<Option<OutboxClaim>, HookError> {
        self.ask(|reply| Command::Claim { gate, reply }).await
    }

    /// Sends the command `wrap` builds around a reply and waits for the answer: `Unavailable`
    /// once the actor stopped, or when it stops before answering.
    async fn ask<T>(&self, wrap: impl FnOnce(Reply<T>) -> Command) -> Result<T, HookError> {
        let (reply, answer) = flume::bounded(1);
        self.0
            .commands
            .send(wrap(reply))
            .map_err(|_| HookError::Unavailable)?;
        if self.0.closed.load(Ordering::SeqCst) {
            return Err(HookError::Unavailable);
        }
        answer
            .recv_async()
            .await
            .map_err(|_| HookError::Unavailable)?
    }
}
