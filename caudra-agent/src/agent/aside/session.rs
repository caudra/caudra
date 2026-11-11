//! The side conversations a session keeps for every controller: a thread per
//! conversation it reads, the main one or a task's, and one run at a time.
//! Each run's start, steps and end go out on the session's event stream, with
//! the approvals it asks for and the spend it bills.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use caudra_providers::{Message, Role, project_messages};
use flume::Sender;
#[cfg(debug_assertions)]
use flume::WeakSender;
use futures_lite::future;
use tracing::warn;

use super::{
    AsideChange, AsideDelta, AsideEnd, AsideEvent, AsideOutcome, AsideQuestion, AsideReply,
    AsideSource, AsideStep, AsideStepKind, AsideThread, ConversationMark,
};
#[cfg(debug_assertions)]
use crate::agent::task_runner::WorkflowHostContext;
use crate::cancel::{CancelToken, CancelTrigger};
#[cfg(debug_assertions)]
use crate::context::MainPrefix;
use crate::context::{ContextKey, ContextStore, RequestPrefix};
#[cfg(debug_assertions)]
use crate::memory::compactor::Ledger;
use crate::session::control::{
    AsideAdmission, AsidePrompt, AsideRefusal, AsideRequest, Controller,
};
use crate::types::AgentEvent;
use crate::{DoneReason, EventSender, HistorySnapshot, SubagentHistoryStore};
#[cfg(debug_assertions)]
use crate::{Envelope, SharedHistory};

/// The run id a side question's own events carry, which nothing else reads.
const ASIDE_RUN_ID: u64 = 0;
pub const CATCHUP_HEADER: &str = "Catch me up";
pub const CATCHUP_FOCUS_PREFIX: &str = "\n\nFocus on: ";
pub const CATCHUP_PROMPT: &str = "I've lost track of this session. I've been away, or busy \
with other sessions. Bring me up to speed from the conversation so far, so I can carry on without \
rereading it.

Open with one or two sentences: what we are trying to achieve, and where things stand right now.

Then use these short sections, in this order, and leave out any that would be empty:
- **Needs you**: anything waiting on me, such as an unanswered question, a decision, an approval, \
a plan to review, or a failure only I can unblock. Say exactly what I have to decide and what the \
options are.
- **Now**: what the agent was doing where the conversation ends, and what it was about to do next.
- **Done**: what is finished, stated concretely (files, commands, commits, test results). Mark \
anything that was claimed but not verified.
- **Decided**: choices already settled and the reason for each, so I don't reopen them. Quote my \
own words where I made the call.
- **Open**: failures, risks, and loose ends that are still unresolved.

Give more weight to what happened since my last message than to early turns, and drop anything \
that no longer matters. Don't retell the session turn by turn. Name things exactly (files, \
branches, commands, errors) rather than describing them. Keep it to about 200 words unless the \
session really needs more. If the conversation doesn't make something clear, say so instead of \
guessing.";

/// The label a catch-up shows for the question it asks, narrowed to
/// `focus`, and that question.
pub fn catch_up_question(focus: &str) -> (String, String) {
    match focus.is_empty() {
        true => (CATCHUP_HEADER.to_owned(), CATCHUP_PROMPT.to_owned()),
        false => (
            format!("{CATCHUP_HEADER}: {focus}"),
            format!("{CATCHUP_PROMPT}{CATCHUP_FOCUS_PREFIX}{focus}"),
        ),
    }
}

/// Whether `messages` hold a prompt a catch-up can catch up on.
pub fn reads_a_prompt(messages: &[Message]) -> bool {
    messages
        .iter()
        .any(|message| matches!(message.role, Role::User))
}

/// A conversation read as one load, so its messages and the mark that
/// describes them cannot disagree.
enum Read {
    Live(Arc<HistorySnapshot>),
    Kept(Arc<Vec<Message>>),
}

impl Read {
    fn mark(&self) -> ConversationMark {
        match self {
            Self::Live(snapshot) => ConversationMark::live(snapshot),
            Self::Kept(messages) => ConversationMark::kept(messages.len()),
        }
    }

    fn messages(&self) -> Result<Vec<Message>, String> {
        match self {
            Self::Live(snapshot) => {
                project_messages(&snapshot.messages).map_err(|error| error.to_string())
            }
            Self::Kept(messages) => Ok(Vec::clone(messages)),
        }
    }
}

/// A session's side conversations, shared by every controller.
#[derive(Clone)]
pub struct SessionAsides {
    source: AsideSource,
    /// Where an open task's conversation and prefix are read.
    tasks: ContextStore,
    /// Where a finished task's conversation is kept.
    kept: SubagentHistoryStore,
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    threads: HashMap<ThreadKey, ThreadSlot>,
    run: Option<Running>,
    runs: u64,
    threads_started: u64,
    /// Disconnects once the last run started has unwound.
    #[cfg(debug_assertions)]
    unwound: Option<flume::Receiver<()>>,
}

/// The conversation a thread reads, `None` for the main one, and whether it
/// asks about the question form waiting there, which keeps a thread apart.
#[derive(Clone, PartialEq, Eq, Hash)]
struct ThreadKey {
    task_id: Option<String>,
    clarifying: bool,
}

struct ThreadSlot {
    /// What clients know the thread by. A new thread over the same
    /// conversation gets a new one.
    id: u64,
    thread: AsideThread,
}

/// The approvals a run asked for and that are not yet settled, shared by the
/// run and the session, so a stop takes them off every client at once.
type Approvals = Arc<Mutex<HashSet<String>>>;

/// Dropping it stops the run, so a session that ends stops its side question.
struct Running {
    origin: Origin,
    completion: Sender<AsideReply>,
    asked: Approvals,
    _stop: CancelTrigger,
}

/// Which run a change belongs to, as every event of it says.
#[derive(Clone)]
struct Origin {
    run_id: u64,
    thread_id: u64,
    key: ThreadKey,
    controller: Option<Controller>,
}

impl Origin {
    fn event(&self, change: AsideChange) -> AgentEvent {
        AgentEvent::Aside(Box::new(AsideEvent {
            aside_id: self.run_id,
            thread_id: self.thread_id,
            task_id: self.key.task_id.clone(),
            controller: self.controller.clone(),
            clarifying: self.key.clarifying,
            change,
        }))
    }

    fn step(&self, step: AsideStepKind) -> AgentEvent {
        AgentEvent::AsideStep(AsideStep {
            aside_id: self.run_id,
            thread_id: self.thread_id,
            task_id: self.key.task_id.clone(),
            clarifying: self.key.clarifying,
            step,
        })
    }

    /// Takes the approvals in `asked` off every client.
    fn withdraw(&self, source: &AsideSource, asked: &Approvals) {
        let withdrawn: Vec<String> = locked(asked).drain().collect();
        for request_id in withdrawn {
            let resolved = || AgentEvent::PermissionRequestResolved {
                source_request_id: request_id.clone(),
                request_id: request_id.clone(),
                by: None,
            };
            source.publish(resolved());
            source.publish(self.step(AsideStepKind::Event(Box::new(resolved()))));
        }
    }
}

impl State {
    fn current(&self, run_id: u64) -> bool {
        self.run
            .as_ref()
            .is_some_and(|run| run.origin.run_id == run_id)
    }

    fn thread_of(&mut self, origin: &Origin) -> Option<&mut AsideThread> {
        self.threads
            .get_mut(&origin.key)
            .filter(|slot| slot.id == origin.thread_id)
            .map(|slot| &mut slot.thread)
    }

    /// Ends the live run as stopped, now rather than when it unwinds, and
    /// takes the approvals it asked for off every client.
    fn stop(&mut self, source: &AsideSource) -> bool {
        let Some(run) = self.run.take() else {
            return false;
        };
        run.origin.withdraw(source, &run.asked);
        source.publish(run.origin.event(AsideChange::Ended {
            end: AsideEnd::cancelled(),
        }));
        if let Some(thread) = self.thread_of(&run.origin) {
            thread.settle(None);
        }
        let _ = run
            .completion
            .try_send((Vec::new(), Ok(DoneReason::Cancelled)));
        true
    }
}

fn locked<T>(state: &Mutex<T>) -> MutexGuard<'_, T> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

impl SessionAsides {
    pub(crate) fn new(
        source: AsideSource,
        tasks: ContextStore,
        kept: SubagentHistoryStore,
    ) -> Self {
        Self {
            source,
            tasks,
            kept,
            state: Arc::default(),
        }
    }

    /// Side conversations over `conversation`, with no prefix bound yet,
    /// whose events go to `events`, for a front end's tests to ask on.
    #[cfg(debug_assertions)]
    pub fn for_tests(
        host: Arc<WorkflowHostContext>,
        conversation: SharedHistory,
        events: WeakSender<Envelope>,
        ledger: Ledger,
        tasks: ContextStore,
        kept: SubagentHistoryStore,
    ) -> Self {
        let source = AsideSource::new(host, conversation, MainPrefix::default(), events, ledger);
        Self::new(source, tasks, kept)
    }

    #[cfg(debug_assertions)]
    pub fn source(&self) -> &AsideSource {
        &self.source
    }

    /// The thread kept for `task_id`'s conversation, and what clients know
    /// it by.
    #[cfg(debug_assertions)]
    pub fn thread(&self, task_id: Option<&str>, clarifying: bool) -> Option<(u64, AsideThread)> {
        let key = ThreadKey {
            task_id: task_id.map(str::to_owned),
            clarifying,
        };
        locked(&self.state)
            .threads
            .get(&key)
            .map(|slot| (slot.id, slot.thread.clone()))
    }

    /// Disconnects once the last run started has unwound, its calls off the
    /// permission broker, for a front end's tests to wait on.
    #[cfg(debug_assertions)]
    pub fn unwound(&self) -> Option<flume::Receiver<()>> {
        locked(&self.state).unwound.clone()
    }

    /// Where the live run's events go, kept past its end, so a test can send
    /// what the run would, live or after it was stopped.
    #[cfg(test)]
    pub(crate) fn relay(&self) -> Option<impl Fn(AgentEvent) + use<>> {
        let state = locked(&self.state);
        let run = state.run.as_ref()?;
        let relay = Relay {
            source: self.source.clone(),
            state: Arc::downgrade(&self.state),
            origin: run.origin.clone(),
            asked: Arc::clone(&run.asked),
        };
        Some(move |event| relay.take(event))
    }

    pub fn apply(&self, request: AsideRequest) {
        match request {
            AsideRequest::Start {
                task_id,
                prompt,
                controller,
                reply,
            } => reply.send(Ok(self.start(task_id, prompt, controller))),
            AsideRequest::Stop { run_id, reply } => {
                let mut state = locked(&self.state);
                let stopped = state.current(run_id) && state.stop(&self.source);
                reply.send(Ok(stopped));
            }
            AsideRequest::Forget {
                task_id,
                clarifying,
                reply,
            } => {
                let key = ThreadKey {
                    task_id,
                    clarifying,
                };
                let mut state = locked(&self.state);
                if state.run.as_ref().is_some_and(|run| run.origin.key == key) {
                    state.stop(&self.source);
                }
                reply.send(Ok(state.threads.remove(&key).is_some()));
            }
        }
    }

    /// A controller's question waits for the run answering; the session's
    /// own front end stops that run instead, as the TUI's `/btw` does, once
    /// its own question is admitted.
    fn start(
        &self,
        task_id: Option<String>,
        prompt: AsidePrompt,
        controller: Option<Controller>,
    ) -> AsideAdmission {
        let clarifying = matches!(prompt, AsidePrompt::Clarify { .. });
        if clarifying && controller.is_some() {
            return AsideAdmission::Refused(AsideRefusal::FrontEndOnly);
        }
        let mut state = locked(&self.state);
        if state.run.is_some() && controller.is_some() {
            return AsideAdmission::Busy;
        }
        let new_thread = matches!(prompt, AsidePrompt::NewThread(_));
        let catching_up = matches!(prompt, AsidePrompt::CatchUp(_));
        let (header, question, context) = match prompt {
            AsidePrompt::Question(ask)
            | AsidePrompt::NewThread(ask)
            | AsidePrompt::CatchUp(ask) => (ask.header, ask.question, None),
            AsidePrompt::Clarify { ask, context } => (ask.header, ask.question, Some(context)),
        };
        let key = ThreadKey {
            task_id,
            clarifying,
        };
        let Some(prefix) = self.prefix(key.task_id.as_deref()) else {
            return AsideAdmission::Unready;
        };
        let Some(read) = self.read(key.task_id.as_deref()) else {
            return AsideAdmission::Refused(AsideRefusal::NoConversation);
        };
        let mark = read.mark();
        let kept = state
            .threads
            .get(&key)
            .filter(|_| !new_thread)
            .map(|slot| slot.thread.mark() == mark);
        let base = match kept {
            Some(true) => None,
            _ => match read.messages() {
                Ok(messages) => Some(messages),
                Err(error) => {
                    warn!(%error, "a side question could not read its conversation");
                    return AsideAdmission::Refused(AsideRefusal::Unreadable(error));
                }
            },
        };
        if catching_up
            && !match &base {
                Some(messages) => reads_a_prompt(messages),
                None => state
                    .threads
                    .get(&key)
                    .is_some_and(|slot| reads_a_prompt(slot.thread.messages())),
            }
        {
            return AsideAdmission::Refused(AsideRefusal::NothingToCatchUp);
        }
        state.stop(&self.source);
        let State {
            threads,
            threads_started,
            run: live,
            runs,
            #[cfg(debug_assertions)]
            unwound,
        } = &mut *state;
        let slot = match threads.entry(key.clone()) {
            Entry::Occupied(entry) if kept.is_some() => {
                let slot = entry.into_mut();
                if let Some(messages) = base {
                    slot.thread.rebase(prefix, messages, mark);
                }
                slot
            }
            entry => {
                *threads_started += 1;
                let slot = ThreadSlot {
                    id: *threads_started,
                    thread: AsideThread::new(prefix, base.unwrap_or_default(), mark),
                };
                entry.insert_entry(slot).into_mut()
            }
        };
        match context {
            Some(context) => slot.thread.ask_clarification(question, context),
            None => slot.thread.ask(question),
        }
        let asked = slot.thread.asked();
        let prefix = Arc::clone(slot.thread.prefix());
        let messages = slot.thread.messages().to_vec();
        *runs += 1;
        let origin = Origin {
            run_id: *runs,
            thread_id: slot.id,
            key,
            controller,
        };
        self.source
            .publish(origin.event(AsideChange::Started { question: header }));
        self.source.publish(origin.step(AsideStepKind::Opened {
            mark: slot.thread.mark(),
            model: prefix.model.id.clone(),
            rebased: kept == Some(false),
        }));
        let (stop, cancel) = CancelToken::new();
        let (completion, completed) = flume::bounded(1);
        let approvals = Approvals::default();
        *live = Some(Running {
            origin: origin.clone(),
            completion,
            asked: Arc::clone(&approvals),
            _stop: stop,
        });
        #[cfg(debug_assertions)]
        let (unwinding, unwound_now) = flume::bounded(0);
        #[cfg(debug_assertions)]
        unwound.replace(unwound_now);
        let run = Run {
            relay: Relay {
                source: self.source.clone(),
                state: Arc::downgrade(&self.state),
                origin,
                asked: approvals,
            },
            prefix,
            messages,
            cancel,
            question: asked,
            #[cfg(debug_assertions)]
            _unwinding: unwinding,
        };
        let run_id = run.relay.origin.run_id;
        smol::spawn(run.answer()).detach();
        AsideAdmission::Started {
            run_id,
            completion: completed,
        }
    }

    /// A task's own prefix while it has one, else the main conversation's.
    fn prefix(&self, task_id: Option<&str>) -> Option<Arc<RequestPrefix>> {
        task_id
            .and_then(|task_id| self.tasks.request_prefix(&ContextKey::task(task_id)))
            .or_else(|| self.source.prefix())
    }

    /// The conversation `task_id` names: an open task's as it commits, then
    /// a finished one's as it was kept.
    fn read(&self, task_id: Option<&str>) -> Option<Read> {
        let Some(task_id) = task_id else {
            return Some(Read::Live(self.source.conversation()));
        };
        if let Some(mirror) = self.tasks.live_history(&ContextKey::task(task_id)) {
            return Some(Read::Live(mirror.load_full()));
        }
        self.kept
            .snapshot()
            .records()
            .get(task_id)
            .map(|record| Read::Kept(Arc::clone(record.messages())))
    }
}

/// One run, off the session's loop.
struct Run {
    relay: Relay,
    prefix: Arc<RequestPrefix>,
    messages: Vec<Message>,
    cancel: CancelToken,
    question: AsideQuestion,
    /// Held until the run has unwound, its calls off the permission broker.
    #[cfg(debug_assertions)]
    _unwinding: Sender<()>,
}

impl Run {
    /// Answers, then files the answer in its thread and tells the session's
    /// clients how the run ended, unless it was stopped meanwhile, which
    /// told them already.
    async fn answer(self) {
        let Self {
            relay,
            prefix,
            messages,
            cancel,
            question,
            #[cfg(debug_assertions)]
            _unwinding,
        } = self;
        let (events_tx, events) = flume::unbounded();
        let source = relay.source.clone();
        let run = source.ask(
            &prefix,
            messages,
            EventSender::new(events_tx, ASIDE_RUN_ID),
            cancel,
            question,
        );
        let reply = future::or(run, async {
            while let Ok(envelope) = events.recv_async().await {
                relay.take(envelope.event);
            }
            future::pending().await
        })
        .await;
        while let Ok(envelope) = events.try_recv() {
            relay.take(envelope.event);
        }
        relay.origin.withdraw(&relay.source, &relay.asked);
        relay.settle(reply);
    }
}

/// Where a run reports: the session's stream, under the run's origin.
struct Relay {
    source: AsideSource,
    state: Weak<Mutex<State>>,
    origin: Origin,
    asked: Approvals,
}

impl Relay {
    fn current(&self) -> bool {
        self.state
            .upgrade()
            .is_some_and(|state| locked(&state).current(self.origin.run_id))
    }

    /// The answer's steps go out while the run is the live one. Spend is
    /// billed from each request's turn, so the run's own spend event goes
    /// nowhere, and approvals are asked whether or not the run is still live.
    fn take(&self, event: AgentEvent) {
        let current = self.current();
        let approval = match &event {
            AgentEvent::ModelUsage { .. } => return,
            AgentEvent::TurnComplete(turn) => {
                if let Some(ledgering) = self.source.bill(turn) {
                    ledgering.detach();
                }
                if current {
                    self.source.publish(self.origin.step(AsideStepKind::Spent {
                        usage: turn.usage,
                        cost: turn.cost,
                        billing: turn.billing,
                    }));
                }
                false
            }
            AgentEvent::PermissionRequest(request) => {
                locked(&self.asked).insert(request.id.clone());
                true
            }
            AgentEvent::PermissionRequestUpdated(_) => true,
            // A stop withdrew the approval at once, so the call letting go of it as it unwinds
            // has nothing left to resolve.
            AgentEvent::PermissionRequestResolved { request_id, .. } => {
                locked(&self.asked).remove(request_id)
            }
            event => {
                if let Some(delta) = AsideDelta::of(event).filter(|_| current) {
                    self.source
                        .publish(self.origin.event(AsideChange::Update { delta }));
                }
                false
            }
        };
        if approval {
            self.source.publish(event.clone());
        }
        if current || approval {
            self.source
                .publish(self.origin.step(AsideStepKind::Event(Box::new(event))));
        }
    }

    fn settle(self, reply: AsideReply) {
        let Some(state) = self.state.upgrade() else {
            return;
        };
        let mut state = locked(&state);
        let Some(run) = state
            .run
            .take_if(|run| run.origin.run_id == self.origin.run_id)
        else {
            return;
        };
        let end = AsideEnd::of(&reply);
        let answered = (end.outcome == AsideOutcome::Answered).then(|| reply.0.clone());
        self.source
            .publish(self.origin.event(AsideChange::Ended { end }));
        if let Some(thread) = state.thread_of(&self.origin) {
            thread.settle(answered);
        }
        let _ = run.completion.try_send(reply);
    }
}
