//! The side conversations a session keeps for every controller: a thread per
//! conversation it reads, the main one or a task's, and one run at a time.
//! Each run's start, steps and end go out on the session's event stream, with
//! the approvals it asks for and the spend it bills.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use caudra_providers::{Message, Role, project_messages};
use flume::Sender;
use futures_lite::future;
use tracing::warn;

use super::{
    AsideChange, AsideDelta, AsideEnd, AsideEvent, AsideOutcome, AsideQuestion, AsideReply,
    AsideSource, AsideThread, ConversationMark,
};
use crate::cancel::{CancelToken, CancelTrigger};
use crate::context::{ContextKey, ContextStore, RequestPrefix};
use crate::session::control::{AsideAdmission, AsidePrompt, AsideRequest, Controller};
use crate::types::{AgentEvent, Envelope};
use crate::{DoneReason, EventSender, HistorySnapshot, SubagentHistoryStore};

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
    /// By the task whose conversation each reads, `None` for the main one.
    threads: HashMap<Option<String>, ThreadSlot>,
    run: Option<Running>,
    runs: u64,
    threads_started: u64,
}

struct ThreadSlot {
    /// What clients know the thread by. A new thread over the same
    /// conversation gets a new one.
    id: u64,
    thread: AsideThread,
}

/// Dropping it stops the run, so a session that ends stops its side question.
struct Running {
    origin: Origin,
    completion: Sender<AsideReply>,
    _stop: CancelTrigger,
}

/// Which run a change belongs to, as every event of it says.
#[derive(Clone)]
struct Origin {
    run_id: u64,
    thread_id: u64,
    task_id: Option<String>,
    controller: Option<Controller>,
}

impl Origin {
    fn event(&self, change: AsideChange) -> AgentEvent {
        AgentEvent::Aside(Box::new(AsideEvent {
            aside_id: self.run_id,
            thread_id: self.thread_id,
            task_id: self.task_id.clone(),
            controller: self.controller.clone(),
            clarifying: false,
            change,
        }))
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
            .get_mut(&origin.task_id)
            .filter(|slot| slot.id == origin.thread_id)
            .map(|slot| &mut slot.thread)
    }

    /// Ends the live run as stopped, now rather than when it unwinds.
    fn stop(&mut self, source: &AsideSource) -> bool {
        let Some(run) = self.run.take() else {
            return false;
        };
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

fn locked(state: &Mutex<State>) -> MutexGuard<'_, State> {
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

    #[cfg(test)]
    pub(crate) fn source(&self) -> &AsideSource {
        &self.source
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
        }
    }

    /// A controller's question waits for the run answering; the session's
    /// own front end stops that run instead, as the TUI's `/btw` does.
    fn start(
        &self,
        task_id: Option<String>,
        prompt: AsidePrompt,
        controller: Option<Controller>,
    ) -> AsideAdmission {
        let mut state = locked(&self.state);
        if state.run.is_some() {
            if controller.is_some() {
                return AsideAdmission::Busy;
            }
            state.stop(&self.source);
        }
        let new_thread = matches!(prompt, AsidePrompt::NewThread(_));
        let catching_up = matches!(prompt, AsidePrompt::CatchUp(_));
        let (header, question) = match prompt {
            AsidePrompt::Question(question) | AsidePrompt::NewThread(question) => {
                (question.clone(), question)
            }
            AsidePrompt::CatchUp(focus) => catch_up_question(&focus),
        };
        let Some(prefix) = self.prefix(task_id.as_deref()) else {
            return AsideAdmission::Unready;
        };
        let Some(read) = self.read(task_id.as_deref()) else {
            return AsideAdmission::Refused;
        };
        let mark = read.mark();
        let kept = state
            .threads
            .get(&task_id)
            .filter(|_| !new_thread)
            .map(|slot| slot.thread.mark() == mark);
        if kept != Some(true) {
            let Some(messages) = messages_of(&read) else {
                return AsideAdmission::Refused;
            };
            if catching_up && !reads_a_prompt(&messages) {
                return AsideAdmission::Refused;
            }
            match state.threads.get_mut(&task_id).filter(|_| kept.is_some()) {
                Some(slot) => slot.thread.rebase(prefix, messages, mark),
                None => {
                    state.threads_started += 1;
                    let slot = ThreadSlot {
                        id: state.threads_started,
                        thread: AsideThread::new(prefix, messages, mark),
                    };
                    state.threads.insert(task_id.clone(), slot);
                }
            }
        }
        let Some(slot) = state.threads.get_mut(&task_id) else {
            return AsideAdmission::Refused;
        };
        if catching_up && !reads_a_prompt(slot.thread.messages()) {
            return AsideAdmission::Refused;
        }
        slot.thread.ask(AsideQuestion::text(question));
        let asked = slot.thread.asked();
        let prefix = Arc::clone(slot.thread.prefix());
        let messages = slot.thread.messages().to_vec();
        let thread_id = slot.id;
        state.runs += 1;
        let origin = Origin {
            run_id: state.runs,
            thread_id,
            task_id,
            controller,
        };
        self.source
            .publish(origin.event(AsideChange::Started { question: header }));
        let (stop, cancel) = CancelToken::new();
        let (completion, completed) = flume::bounded(1);
        state.run = Some(Running {
            origin: origin.clone(),
            completion,
            _stop: stop,
        });
        let run = Run {
            relay: Relay {
                source: self.source.clone(),
                state: Arc::downgrade(&self.state),
                origin,
                asked: HashSet::new(),
            },
            prefix,
            messages,
            cancel,
            question: asked,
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

fn messages_of(read: &Read) -> Option<Vec<Message>> {
    read.messages()
        .inspect_err(|error| warn!(%error, "a side question could not read its conversation"))
        .ok()
}

/// One run, off the session's loop.
struct Run {
    relay: Relay,
    prefix: Arc<RequestPrefix>,
    messages: Vec<Message>,
    cancel: CancelToken,
    question: AsideQuestion,
}

impl Run {
    /// Answers, then files the answer in its thread and tells the session's
    /// clients how the run ended, unless it was stopped meanwhile, which
    /// told them already.
    async fn answer(self) {
        let Self {
            mut relay,
            prefix,
            messages,
            cancel,
            question,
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
                relay.take(envelope);
            }
            future::pending().await
        })
        .await;
        while let Ok(envelope) = events.try_recv() {
            relay.take(envelope);
        }
        relay.withdraw();
        relay.settle(reply);
    }
}

/// Where a run reports: the session's stream, under the run's origin.
struct Relay {
    source: AsideSource,
    state: Weak<Mutex<State>>,
    origin: Origin,
    /// Approvals asked and not yet settled.
    asked: HashSet<String>,
}

impl Relay {
    fn current(&self) -> bool {
        self.state
            .upgrade()
            .is_some_and(|state| locked(&state).current(self.origin.run_id))
    }

    /// The answer's steps go out while the run is the live one. Spend is
    /// billed and approvals are asked whether or not it still is.
    fn take(&mut self, envelope: Envelope) {
        if let Some(delta) = AsideDelta::of(&envelope.event) {
            if self.current() {
                self.source
                    .publish(self.origin.event(AsideChange::Update { delta }));
            }
            return;
        }
        match envelope.event {
            AgentEvent::TurnComplete(turn) => {
                if let Some(ledgering) = self.source.bill(&turn) {
                    ledgering.detach();
                }
            }
            AgentEvent::PermissionRequest(request) => {
                self.asked.insert(request.id.clone());
                self.source.publish(AgentEvent::PermissionRequest(request));
            }
            event @ AgentEvent::PermissionRequestUpdated(_) => self.source.publish(event),
            AgentEvent::PermissionRequestResolved {
                request_id,
                source_request_id,
                by,
            } => {
                self.asked.remove(&request_id);
                self.source.publish(AgentEvent::PermissionRequestResolved {
                    request_id,
                    source_request_id,
                    by,
                });
            }
            _ => {}
        }
    }

    /// Takes the approvals a stopped run left off every client.
    fn withdraw(&mut self) {
        for request_id in self.asked.drain() {
            self.source.publish(AgentEvent::PermissionRequestResolved {
                source_request_id: request_id.clone(),
                request_id,
                by: None,
            });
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
