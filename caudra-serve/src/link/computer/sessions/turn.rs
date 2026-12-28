//! One turn of a session that runs inside a computer. The guest runs the agent and its tools, and
//! asks for every model request over the turn's channel. The hub picks the account, checks the
//! computer's funding again before each request, and pays for it. It also sends the limits of the
//! computer's space, and stops the turn once other limits hold.

use std::time::Duration;

use caudra_agent::computer::limits::GuestLevel;
use caudra_agent::computer::{Access, Approval, TurnEnd, TurnEvent};
use caudra_link::control::{read_json, write_json};
use caudra_link::{LinkError, Result};
use caudra_providers::computer::{
    Event as ModelEvent, MAX_ANSWER_BYTES, MAX_REQUEST_BYTES, Request as ModelRequest, Selected,
};
use caudra_storage::computer_history::Retention;
use caudra_storage::id::SessionId;
use futures_lite::io::{AsyncRead, AsyncWrite};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::time::timeout;

/// Room for the frame around the largest payload it carries.
const ENVELOPE: usize = 64 * 1024;
const MAX_GUEST_FRAME: usize = MAX_REQUEST_BYTES + ENVELOPE;
const MAX_HUB_FRAME: usize = MAX_ANSWER_BYTES + ENVELOPE;
/// The longest prompt a turn takes, once JSON escapes each of its bytes.
pub(super) const MAX_PROMPT_FRAME: usize = caudra_agent::computer::MAX_PROMPT_BYTES * 6 + 2;
/// How many sessions of one computer answer at once.
pub(super) const MAX_ANSWERING: usize = 4;
pub(super) const DELIVER: Duration = Duration::from_secs(60);

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Open {
    New { directory: String },
    Resume,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TurnStart {
    pub session: SessionId,
    pub open: Open,
    pub retention: Retention,
    pub access: Access,
    pub model: Selected,
    /// The computer's own MCP servers the owner picked.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub servers: Vec<String>,
    /// The limits the guest holds its calls to. A guest from before there were any refuses them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub limits: Vec<GuestLevel>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum GuestFrame {
    Progress {
        event: TurnEvent,
    },
    Model {
        request: Box<ModelRequest>,
    },
    /// A call waits for [`HubFrame::Checked`], as each does in a turn with limits.
    Check,
    Finished {
        end: TurnEnd,
        dropped: u64,
    },
    Refused {
        reason: Refused,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum HubFrame {
    Model {
        event: ModelEvent,
    },
    Answer {
        approval: Approval,
    },
    /// The limits the turn began with still hold.
    Checked,
    Cancel,
}

/// Why the guest did not run a turn. It carries no path or message from inside the computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Refused {
    Busy,
    Workspace,
    Exists,
    Mismatch,
    Prompt,
    /// The computer no longer offers a server the owner picked.
    Servers,
    Cancelled,
    Unavailable,
}

async fn send(
    writer: &mut (impl AsyncWrite + Unpin),
    frame: &impl Serialize,
    maximum: usize,
) -> Result<()> {
    timeout(DELIVER, write_json(writer, frame, maximum))
        .await
        .map_err(|_| LinkError::Timeout)?
}

async fn receive<T: DeserializeOwned>(
    reader: &mut (impl AsyncRead + Unpin),
    maximum: usize,
) -> Result<T> {
    read_json(reader, maximum).await
}

#[cfg(any(target_os = "linux", test))]
pub(in crate::link::computer) mod guest {
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex, PoisonError};

    use caudra_agent::AgentError;
    use caudra_agent::cancel::CancelToken;
    use caudra_agent::computer::limits::Check;
    use caudra_agent::computer::servers::{SessionServers, TurnServers, UnknownServer};
    use caudra_agent::computer::{GuestTurn, MAX_TURNS, Start, TurnError, TurnOutcome, run_turn};
    use caudra_agent::tools::ToolRegistry;
    use caudra_link::{Channel, LinkError, Result};
    use caudra_providers::computer::{
        ComputerProvider, Event as ModelEvent, Request as ModelRequest, Transport,
    };
    use caudra_providers::provider::BoxFuture;
    use caudra_storage::StateDir;
    use caudra_storage::computer_history::Binding;
    use caudra_storage::sessions::SessionDatabase;
    use flume::{Receiver, Sender};
    use futures_lite::future::block_on;
    use futures_lite::io::split;
    use tokio::sync::Semaphore;
    use tokio::task::spawn_blocking;
    use tokio::time::timeout;

    use super::{
        GuestFrame, HubFrame, MAX_ANSWERING, MAX_GUEST_FRAME, MAX_HUB_FRAME, MAX_PROMPT_FRAME,
        Open, Refused, TurnStart, receive, send,
    };
    use crate::link::computer::sessions::guest::{WORKSPACE, workspace};
    use crate::link::computer::sessions::{EXCHANGE, denied};

    const PROGRESS_QUEUE: usize = 1024;
    const MODEL_QUEUE: usize = 64;
    const ANSWER_QUEUE: usize = 64;

    pub type BuildTools = fn(&Path) -> Option<Arc<ToolRegistry>>;

    /// The tools of the computer's sessions, built for the first turn, and the MCP servers they
    /// left running. The caller keeps them past its async runtime, because they hold a runtime of
    /// their own.
    pub struct GuestTools {
        build: BuildTools,
        built: Mutex<Option<Arc<ToolRegistry>>>,
        servers: Arc<SessionServers>,
        active: Arc<Semaphore>,
    }

    impl GuestTools {
        pub fn new(build: BuildTools) -> Arc<Self> {
            Arc::new(Self {
                build,
                built: Mutex::default(),
                servers: Arc::default(),
                active: Arc::new(Semaphore::new(MAX_ANSWERING)),
            })
        }

        #[cfg(test)]
        pub fn none() -> Arc<Self> {
            Self::new(|_| Some(Arc::new(ToolRegistry::new())))
        }

        /// Stops the MCP servers, once no turn runs.
        pub fn shutdown(&self) {
            block_on(self.servers.shutdown());
        }

        fn registry(&self, root: &Path) -> Option<Arc<ToolRegistry>> {
            let mut built = self.built.lock().unwrap_or_else(PoisonError::into_inner);
            if built.is_none() {
                *built = (self.build)(root);
            }
            built.clone()
        }
    }

    type Asked = (ModelRequest, Sender<ModelEvent>);

    struct Relay(Sender<Asked>);

    impl Transport for Relay {
        fn send(
            &self,
            request: ModelRequest,
        ) -> BoxFuture<'_, std::result::Result<Receiver<ModelEvent>, AgentError>> {
            Box::pin(async move {
                let (events, received) = flume::bounded(MODEL_QUEUE);
                self.0
                    .send_async((request, events))
                    .await
                    .map_err(|_| AgentError::Channel)?;
                Ok(received)
            })
        }
    }

    impl From<TurnError> for Refused {
        fn from(error: TurnError) -> Self {
            match error {
                TurnError::Cwd => Self::Workspace,
                TurnError::Exists => Self::Exists,
                TurnError::Mismatch | TurnError::Incognito => Self::Mismatch,
                TurnError::Prompt => Self::Prompt,
                TurnError::Cancelled => Self::Cancelled,
                error => {
                    tracing::warn!(%error, "a computer session could not run");
                    Self::Unavailable
                }
            }
        }
    }

    impl From<UnknownServer> for Refused {
        fn from(_: UnknownServer) -> Self {
            Self::Servers
        }
    }

    /// The directory a session works in: the one it was asked for, or the one it was saved with.
    fn directory(home: &Path, state: &StateDir, start: &TurnStart) -> Option<PathBuf> {
        match &start.open {
            Open::New { directory } => workspace(home, directory),
            Open::Resume => {
                let saved = SessionDatabase::open_existing_state(state)
                    .ok()??
                    .local_session_cwd(start.session)
                    .ok()??;
                let inside = Path::new(&saved).strip_prefix(home.join(WORKSPACE)).ok()?;
                let relative = inside.to_str().filter(|path| !path.is_empty());
                workspace(home, relative.unwrap_or("."))
            }
        }
    }

    struct Run {
        home: PathBuf,
        state: StateDir,
        binding: Binding,
        tools: Arc<GuestTools>,
        start: TurnStart,
        prompt: String,
        cancel: CancelToken,
        asked: Sender<Asked>,
        events: Sender<super::TurnEvent>,
        approvals: Receiver<super::Approval>,
        checks: Sender<Check>,
    }

    impl Run {
        fn finish(self) -> std::result::Result<TurnOutcome, Refused> {
            let cwd =
                directory(&self.home, &self.state, &self.start).ok_or(match self.start.open {
                    Open::New { .. } => Refused::Workspace,
                    Open::Resume => Refused::Mismatch,
                })?;
            let registry = self
                .tools
                .registry(&self.home.join(WORKSPACE))
                .ok_or(Refused::Unavailable)?;
            let selected = &self.start.model;
            let model = selected.model().ok_or(Refused::Unavailable)?;
            let provider = ComputerProvider::new(
                Relay(self.asked),
                selected.spec.as_str(),
                selected.reasoning,
            );
            let kept = &self.tools.servers;
            block_on(async {
                let servers = kept
                    .take(
                        &self.home,
                        &self.state,
                        self.start.session,
                        cwd.clone(),
                        &self.start.servers,
                    )
                    .await?;
                let outcome = run_turn(GuestTurn {
                    model,
                    provider: Arc::new(provider),
                    registry,
                    access: self.start.access,
                    mcp: servers.as_ref().map(TurnServers::picked),
                    approvals: self.approvals,
                    limits: self.start.limits,
                    checks: self.checks,
                    cwd,
                    state_dir: self.state,
                    binding: self.binding,
                    retention: self.start.retention,
                    session: self.start.session,
                    start: match self.start.open {
                        Open::New { .. } => Start::New,
                        Open::Resume => Start::Resume,
                    },
                    prompt: self.prompt,
                    max_turns: MAX_TURNS,
                    cancel: self.cancel,
                    events: self.events,
                })
                .await;
                if let Some(servers) = servers {
                    kept.keep(servers).await;
                }
                Ok(outcome?)
            })
        }
    }

    pub(in crate::link::computer::sessions) async fn serve(
        channel: &mut Channel,
        home: PathBuf,
        state: StateDir,
        binding: Binding,
        tools: Arc<GuestTools>,
        start: TurnStart,
    ) -> Result<()> {
        let prompt = timeout(EXCHANGE, receive(channel, MAX_PROMPT_FRAME))
            .await
            .map_err(|_| LinkError::Timeout)??;
        let Ok(_active) = Arc::clone(&tools.active).try_acquire_owned() else {
            let reason = Refused::Busy;
            return send(channel, &GuestFrame::Refused { reason }, MAX_GUEST_FRAME).await;
        };
        let (events, progress) = flume::bounded(PROGRESS_QUEUE);
        let (asked, requests) = flume::bounded(1);
        let (approved, approvals) = flume::bounded(ANSWER_QUEUE);
        let (checks, unasked) = flume::unbounded();
        let (asking, waiting) = flume::unbounded::<Check>();
        let (trigger, cancel) = CancelToken::new();
        let run = Run {
            home,
            state,
            binding,
            tools,
            start,
            prompt,
            cancel,
            asked,
            events,
            approvals,
            checks,
        };
        let mut turn = spawn_blocking(move || run.finish());
        let answering = Mutex::new(None::<Sender<ModelEvent>>);
        let answer = |sender| {
            *answering.lock().unwrap_or_else(PoisonError::into_inner) = sender;
        };
        let (mut reader, mut writer) = split(&mut *channel);
        let told = async {
            loop {
                let frame = tokio::select! {
                    biased;
                    Ok(event) = progress.recv_async() => GuestFrame::Progress { event },
                    Ok((request, events)) = requests.recv_async() => {
                        answer(Some(events));
                        GuestFrame::Model { request: Box::new(request) }
                    }
                    Ok(check) = unasked.recv_async() => {
                        let _ = asking.send(check);
                        GuestFrame::Check
                    }
                    ended = &mut turn => {
                        let ended = ended.map_err(|_| denied())?;
                        let last = match ended {
                            Ok(outcome) => GuestFrame::Finished {
                                end: outcome.end,
                                dropped: outcome.dropped_events,
                            },
                            Err(reason) => GuestFrame::Refused { reason },
                        };
                        return send(&mut writer, &last, MAX_GUEST_FRAME).await;
                    }
                };
                send(&mut writer, &frame, MAX_GUEST_FRAME).await?;
            }
        };
        let mut trigger = Some(trigger);
        let heard = async {
            loop {
                match receive(&mut reader, MAX_HUB_FRAME).await? {
                    HubFrame::Cancel => drop(trigger.take()),
                    HubFrame::Answer { approval } => {
                        let _ = approved.try_send(approval);
                    }
                    HubFrame::Checked => {
                        if let Ok(check) = waiting.try_recv() {
                            let _ = check.try_send(());
                        }
                    }
                    HubFrame::Model { event } => {
                        let events = answering
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .clone()
                            .ok_or_else(denied)?;
                        if event.is_terminal() {
                            answer(None);
                        }
                        let _ = events.send_async(event).await;
                    }
                }
            }
        };
        let result: Result<()> = tokio::select! {
            told = told => told,
            heard = heard => heard,
        };
        if result.is_err() {
            drop(trigger);
            drop(requests);
            answer(None);
            if !turn.is_finished() {
                let _ = turn.await;
            }
        }
        result
    }
}

#[cfg(caudra_computers)]
pub(super) mod hub {
    use std::future::pending;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    use caudra_agent::computer::limits::{for_guest, same_limits};
    use caudra_config::limits::Refusal as SpaceRefusal;
    use caudra_config::spaces::SpaceContext;
    use caudra_link::{Channel, CloseCode, LinkError, NodeId, Result};
    use caudra_providers::computer::meter::{Route, Scope, dispatch};
    use caudra_providers::computer::{
        Event as ModelEvent, Failure, Refusal, Request as ModelRequest,
    };
    use caudra_storage::id::{CallId, ComputerId, RequestId};
    use caudra_storage::now_epoch;
    use caudra_storage::spaces::{ALL_SPACES, ItemKind};
    use caudra_storage::usage_ledger::LedgerPurpose;
    use caudra_storage::usage_ledger::inference::{Limits, Machine};
    use flume::{Receiver, Sender};
    use futures_lite::io::{AsyncWriteExt, split};
    use tokio::time::{Duration, Instant, sleep_until, timeout};
    use tokio_util::sync::CancellationToken;

    use super::{
        Approval, GuestFrame, HubFrame, MAX_GUEST_FRAME, MAX_HUB_FRAME, MAX_PROMPT_FRAME, Refused,
        TurnEnd, TurnEvent, TurnStart, receive, send,
    };
    use crate::link::computer::sessions::{EXCHANGE, HOLDS_LIMITS, Request, denied, open, prepare};
    use crate::link::registry::computers::ComputerPermit;
    use crate::link::{LinkHub, blocking, now_ms};

    const DAY: u64 = 24 * 60 * 60;
    /// Parsed guest frames that wait. One may be as large as a model request.
    const GUEST_FRAMES: usize = 1;
    const HUB_FRAMES: usize = 64;
    const EVENTS: usize = 64;
    /// How long the guest has to save a turn the hub stopped.
    const STOPPING: Duration = Duration::from_secs(30);
    /// How often a turn's limits are compared with the ones that hold.
    const RECHECK: Duration = Duration::from_secs(1);
    pub(in crate::link::computer::sessions) const LIMITS_CHANGED: &str = "The limits of this computer's space changed, so the turn stopped. Send a prompt to go on under the new ones.";

    /// What pays for one turn: the funding the owner reviewed, as it stood when the turn began.
    pub(in crate::link) struct Payer {
        pub guest: NodeId,
        pub revision: u64,
        pub model: String,
        pub account: String,
        pub parent: CallId,
    }

    pub(in crate::link::computer::sessions) struct Turn {
        pub payer: Arc<Payer>,
        /// Says what the computer's space allows while the turn runs.
        pub space: SpaceContext,
        pub start: TurnStart,
        pub prompt: String,
    }

    impl Turn {
        /// `then`, while the limits the turn began with hold. The guest knows no others, so the
        /// turn stops once they changed.
        async fn while_limits_hold(&self, then: Step) -> Result<Step> {
            let space = self.space.clone();
            let limits = blocking(move || space.current().and_then(|held| for_guest(&held)));
            let changed = match limits.await? {
                Ok(limits) if same_limits(&self.start.limits, &limits) => return Ok(then),
                Ok(_) => LIMITS_CHANGED.to_owned(),
                Err(refusal) => refusal.to_string(),
            };
            Ok(Step::Stop(Some(Ended::Limited(changed))))
        }
    }

    pub(in crate::link) enum Ended {
        Finished {
            end: TurnEnd,
            dropped: u64,
            /// Why the last model request the hub answered failed.
            failure: Option<Failure>,
        },
        Refused(Refused),
        /// The owner changed what the computer may spend while the turn ran.
        FundingChanged,
        /// Why the computer's space did not let the turn go on.
        Limited(String),
        /// The guest is from before turns had limits.
        Outdated,
    }

    /// What the hub does next in a turn.
    enum Step {
        Wait,
        Send(HubFrame),
        /// Stops the turn. It ends as given, or else as the guest says.
        Stop(Option<Ended>),
    }

    struct Answering {
        events: Receiver<ModelEvent>,
        cancel: Sender<()>,
    }

    impl LinkHub {
        /// The route and limits of one model request, read again from what the owner saved.
        pub(in crate::link) fn computer_route(
            &self,
            permit: &ComputerPermit,
            payer: &Payer,
        ) -> std::result::Result<(Route, Scope), Failure> {
            const DENIED: Failure = Failure::Refused {
                reason: Refusal::Denied,
            };
            if !self.inference_recovered.load(Ordering::Acquire) {
                return Err(DENIED);
            }
            let binding = permit.check(now_ms()).map_err(|_| DENIED)?;
            let view = self
                .pairing
                .registry
                .inspect_funding(
                    binding.hub,
                    binding.host,
                    binding.computer,
                    binding.revision,
                )
                .map_err(|_| DENIED)?;
            let access = view.access.ok_or(DENIED)?;
            if view.review.binding != *binding
                || view.review.guest != payer.guest
                || view.review.revision != payer.revision
            {
                return Err(DENIED);
            }
            let selection = access
                .models
                .iter()
                .find(|choice| choice.model == payer.model && choice.account == payer.account)
                .ok_or(DENIED)?;
            let route = Route::pinned(
                &self.store,
                &selection.model,
                &selection.account,
                selection.output_cap,
            )?;
            let today = now_epoch() / DAY * DAY;
            Ok((
                route,
                Scope {
                    state: self.store.clone(),
                    limits: Limits {
                        period: today..today + DAY,
                        computer: access.daily,
                        parent: access.parent,
                    },
                    machine: Machine {
                        host: binding.host,
                        computer: binding.computer,
                    },
                    guest: payer.guest,
                    parent: payer.parent,
                    request: RequestId::generate(),
                    purpose: LedgerPurpose::Chat,
                },
            ))
        }

        /// A context for the limits of the space `computer` is in, which follows the computer when
        /// it moves to another one.
        pub(in crate::link::computer::sessions) fn computer_space(
            &self,
            computer: ComputerId,
        ) -> std::result::Result<SpaceContext, SpaceRefusal> {
            SpaceContext::enter(&self.store, None, ALL_SPACES)?
                .through(ItemKind::Computer, &computer.to_string())
        }

        /// Sends `request` to its provider, unless the computer's space refuses it.
        async fn answer(
            self: &Arc<Self>,
            permit: &Arc<ComputerPermit>,
            turn: &Turn,
            request: ModelRequest,
        ) -> Result<std::result::Result<Answering, SpaceRefusal>> {
            let (events, received) = flume::bounded(EVENTS);
            let (cancel, cancelled) = flume::bounded(1);
            let hub = Arc::clone(self);
            let permit = Arc::clone(permit);
            let payer = Arc::clone(&turn.payer);
            let space = turn.space.clone();
            let routed = blocking(move || match hub.computer_route(&permit, &payer) {
                Ok((route, scope)) => route.check(&space).map(|()| Ok((route, scope))),
                Err(failure) => Ok(Err(failure)),
            });
            match routed.await? {
                Ok(Ok((route, scope))) => {
                    tokio::spawn(dispatch(route, scope, request, events, cancelled));
                }
                Ok(Err(failure)) => {
                    let _ = events.try_send(ModelEvent::Failed { failure });
                }
                Err(refusal) => return Ok(Err(refusal)),
            }
            Ok(Ok(Answering {
                events: received,
                cancel,
            }))
        }

        /// Runs one turn on `permit`'s computer. `cancel` stops it, and so does any change to the
        /// computer's funding or to the limits of its space. A turn whose computer goes away leaves
        /// a request already sent to its provider running, so the ledger settles on what the
        /// provider reports.
        pub(in crate::link::computer::sessions) async fn computer_turn(
            self: &Arc<Self>,
            permit: &Arc<ComputerPermit>,
            turn: Turn,
            progress: impl Fn(TurnEvent),
            approvals: &Receiver<Approval>,
            cancel: &CancellationToken,
        ) -> Result<Ended> {
            let binding = permit.check(now_ms())?;
            let link = &permit.connection()?.link;
            if !turn.start.limits.is_empty() {
                let holds = timeout(EXCHANGE, prepare(link, binding, HOLDS_LIMITS.to_owned()));
                if !holds.await.map_err(|_| LinkError::Timeout)?? {
                    return Ok(Ended::Outdated);
                }
            }
            let mut channel = timeout(
                EXCHANGE,
                open(
                    link,
                    binding,
                    &Request::Turn {
                        start: turn.start.clone(),
                    },
                ),
            )
            .await
            .map_err(|_| LinkError::Timeout)??;
            let result = self
                .converse(&mut channel, permit, &turn, progress, approvals, cancel)
                .await;
            match &result {
                Ok(_) => channel.close().await?,
                Err(error) => {
                    let _ = channel.abort(error.close_code());
                }
            }
            result
        }

        async fn converse(
            self: &Arc<Self>,
            channel: &mut Channel,
            permit: &Arc<ComputerPermit>,
            turn: &Turn,
            progress: impl Fn(TurnEvent),
            approvals: &Receiver<Approval>,
            cancel: &CancellationToken,
        ) -> Result<Ended> {
            let mut funding = permit.funding();
            if *funding.borrow_and_update() != turn.payer.revision {
                return Ok(Ended::FundingChanged);
            }
            send(channel, &turn.prompt, MAX_PROMPT_FRAME).await?;
            let (mut reader, mut writer) = split(channel);
            let (heard, frames) = flume::bounded(GUEST_FRAMES);
            let (replies, outgoing) = flume::bounded::<HubFrame>(HUB_FRAMES);
            let read = async {
                loop {
                    let frame = receive::<GuestFrame>(&mut reader, MAX_GUEST_FRAME).await;
                    let ended = frame.is_err();
                    if heard.send_async(frame).await.is_err() || ended {
                        return pending().await;
                    }
                }
            };
            let write = async {
                while let Ok(frame) = outgoing.recv_async().await {
                    send(&mut writer, &frame, MAX_HUB_FRAME).await?;
                }
                Err(denied())
            };
            let steps = async {
                let mut answering = None::<Answering>;
                let mut stopping = None::<Instant>;
                let mut stopped = None::<Ended>;
                let mut failed = None::<Failure>;
                let mut recheck = Instant::now();
                loop {
                    let answer = async {
                        match &answering {
                            Some(answering) => answering.events.recv_async().await.ok(),
                            None => pending().await,
                        }
                    };
                    let stop = async {
                        match stopping {
                            Some(end) => sleep_until(end).await,
                            None => pending().await,
                        }
                    };
                    let step = tokio::select! {
                        biased;
                        () = stop => return Err(LinkError::Timeout),
                        ended = async {
                            tokio::select! {
                                () = cancel.cancelled() => None,
                                _ = funding.changed() => Some(Ended::FundingChanged),
                            }
                        }, if stopping.is_none() => Step::Stop(ended),
                        () = sleep_until(recheck) => {
                            let step = turn.while_limits_hold(Step::Wait).await?;
                            recheck = Instant::now() + RECHECK;
                            step
                        }
                        Ok(approval) = approvals.recv_async() => {
                            let answer = Step::Send(HubFrame::Answer { approval });
                            turn.while_limits_hold(answer).await?
                        }
                        event = answer => {
                            let event = event.unwrap_or(ModelEvent::Failed {
                                failure: Failure::Refused { reason: Refusal::Internal },
                            });
                            if event.is_terminal() {
                                answering = None;
                                failed = match &event {
                                    ModelEvent::Failed { failure } => Some(failure.clone()),
                                    _ => None,
                                };
                            }
                            Step::Send(HubFrame::Model { event })
                        }
                        frame = frames.recv_async() => match frame.map_err(|_| denied())?? {
                            GuestFrame::Progress { event } => {
                                progress(event);
                                Step::Wait
                            }
                            GuestFrame::Check => {
                                let checked = Step::Send(HubFrame::Checked);
                                turn.while_limits_hold(checked).await?
                            }
                            GuestFrame::Model { request } if answering.is_none() => {
                                if stopping.is_some() {
                                    let event = ModelEvent::Failed { failure: Failure::Cancelled };
                                    Step::Send(HubFrame::Model { event })
                                } else {
                                    match self.answer(permit, turn, *request).await? {
                                        Ok(answer) => {
                                            answering = Some(answer);
                                            Step::Wait
                                        }
                                        Err(refusal) => {
                                            Step::Stop(Some(Ended::Limited(refusal.to_string())))
                                        }
                                    }
                                }
                            }
                            GuestFrame::Model { .. } => {
                                return Err(LinkError::Closed(CloseCode::PolicyDenied));
                            }
                            GuestFrame::Finished { end, dropped } => {
                                let cut_short = stopped.filter(|_| end == TurnEnd::Cancelled);
                                let ended = Ended::Finished { end, dropped, failure: failed };
                                return Ok(cut_short.unwrap_or(ended));
                            }
                            GuestFrame::Refused { reason } => return Ok(Ended::Refused(reason)),
                        }
                    };
                    let frame = match step {
                        Step::Send(frame) => frame,
                        Step::Stop(ended) if stopping.is_none() => {
                            stopped = ended;
                            stopping = Some(Instant::now() + STOPPING);
                            if let Some(answering) = &answering {
                                let _ = answering.cancel.try_send(());
                            }
                            HubFrame::Cancel
                        }
                        Step::Wait | Step::Stop(_) => continue,
                    };
                    replies.send_async(frame).await.map_err(|_| denied())?;
                }
            };
            tokio::select! {
                biased;
                ended = steps => ended,
                ended = read => ended,
                ended = write => ended,
            }
        }
    }
}

#[cfg(test)]
mod recorded {
    use super::{GuestFrame, HubFrame};
    use crate::link::computer::samples::assert_recorded;

    #[test]
    fn frames_stay_as_recorded() {
        assert_recorded::<GuestFrame>("turn::GuestFrame");
        assert_recorded::<HubFrame>("turn::HubFrame");
    }
}
