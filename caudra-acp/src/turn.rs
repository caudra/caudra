use std::collections::{HashMap, VecDeque};
use std::mem;
use std::time::{Duration, Instant};

use agent_client_protocol_schema::v1::{
    AgentResponse, Error as AcpError, Meta, PromptResponse, StopReason,
};
use caudra_agent::QueueItemId;
use caudra_agent::headless::InteractiveHandle;
use caudra_agent::session::control::{
    ControlError, Controller, PlanChoice, QueueAdmission, QueueOutcome, QueueRefusal,
};
use caudra_agent::types::CompactOutcome;
use caudra_storage::id::{ControllerId, MessageId};
use flume::{Receiver, Sender};
use serde_json::{Map, Value, json};

use crate::errors::{
    PROMPT_ACTIVE, control_error, invalid_request, invalid_target, plan_choice_needed,
    session_ended, stop_failed,
};
use crate::outbound::{Caller, ConnectionId, Outbound};
use crate::translate::{META_NAMESPACE, TurnSpend};

/// How long a cancelled turn may take to report its own end before the
/// prompt is answered without it.
pub(crate) const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const META_PROMPT_ID: &str = "promptId";
pub(crate) const META_DURATION_MS: &str = "durationMs";
pub(crate) const META_USAGE: &str = "usage";
pub(crate) const META_DELIVERY: &str = "delivery";
pub(crate) const META_STEERING: &str = "steering";
pub(crate) const META_STEERED_INTO: &str = "steeredInto";
pub(crate) const DELIVERY_STEER: &str = "steer";
pub(crate) const DELIVERY_QUEUE: &str = "queue";
pub(crate) const DELIVERY_INTERRUPT: &str = "interrupt";
pub(crate) const META_MESSAGE_ID: &str = "messageId";
pub(crate) const META_PLAN_CHOICE: &str = "planChoice";
pub(crate) const PLAN_CHOICE_QUEUE: &str = "queue";
pub(crate) const PLAN_CHOICE_STOP: &str = "stop";
const PLAN_CHOICE_INVALID: &str = "_meta.caudra.planChoice takes \"queue\" or \"stop\"";
const META_CONTROLLER: &str = "controller";
pub(crate) const META_RUN_ID: &str = "runId";
const MESSAGE_ID_INVALID: &str = "_meta.caudra.messageId takes a `msg_` id";
const DUPLICATE_MESSAGE: &str = "a prompt with this message id is already pending";
pub(crate) const STORED_MESSAGE: &str =
    "_meta.caudra.messageId names a message the conversation already holds";
const ADMISSION_REFUSED: &str = "the session did not accept the prompt";
const MAX_RECENT_ANSWERS: usize = 256;
/// The longest `_meta.promptId` a client may give a prompt, which every
/// update of its turn carries.
pub(crate) const MAX_PROMPT_ID_BYTES: usize = 128;

/// Names one `session/prompt` on everything its turn sends.
pub(crate) struct PromptIdentity {
    pub(crate) id: String,
    started: Instant,
}

impl PromptIdentity {
    pub(crate) fn new(id: String) -> Self {
        Self {
            id,
            started: Instant::now(),
        }
    }

    /// `_meta` for a `session/update` the turn sends.
    pub(crate) fn update_meta(&self) -> Meta {
        Meta::from_iter([(
            META_NAMESPACE.to_owned(),
            json!({ META_PROMPT_ID: self.id }),
        )])
    }

    /// The `_meta.caudra` of the prompt's answer: its id and how long it ran.
    pub(crate) fn answer_meta(&self) -> Map<String, Value> {
        let duration_ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        Map::from_iter([
            (META_PROMPT_ID.to_owned(), Value::from(self.id.as_str())),
            (META_DURATION_MS.to_owned(), Value::from(duration_ms)),
        ])
    }
}

/// What a prompt sent while a turn runs does, as `_meta.caudra.delivery` asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Delivery {
    /// Refused while a turn runs.
    Start,
    /// Joins the running turn.
    Steer,
    /// Waits in the session's queue for a turn of its own.
    Queue,
    Interrupt,
}

/// What a `session/prompt` asks for in its `_meta`: the id the client gave it,
/// how it is delivered, and the id its message is stored under.
pub(crate) struct PromptDirective {
    pub(crate) identity: PromptIdentity,
    pub(crate) delivery: Delivery,
    /// `None` leaves the session to pick one.
    pub(crate) message: Option<MessageId>,
    /// How the prompt goes in when it would run in Plan behind work running outside Plan.
    pub(crate) plan_choice: Option<PlanChoice>,
}

impl PromptDirective {
    /// Refuses an id longer than [`MAX_PROMPT_ID_BYTES`].
    pub(crate) fn of(meta: Option<&Meta>) -> Result<Self, AcpError> {
        let given = meta
            .and_then(|meta| meta.get(META_PROMPT_ID))
            .and_then(Value::as_str);
        if let Some(given) = given
            && given.len() > MAX_PROMPT_ID_BYTES
        {
            return Err(invalid_target(&format!(
                "_meta.{META_PROMPT_ID} takes {} bytes, more than the {MAX_PROMPT_ID_BYTES} a prompt id may",
                given.len()
            )));
        }
        let id = given.map_or_else(|| MessageId::generate().to_string(), str::to_owned);
        let caudra = meta.and_then(|meta| meta.get(META_NAMESPACE));
        let delivery = match caudra
            .and_then(|caudra| caudra.get(META_DELIVERY))
            .and_then(Value::as_str)
        {
            Some(DELIVERY_STEER) => Delivery::Steer,
            Some(DELIVERY_QUEUE) => Delivery::Queue,
            Some(DELIVERY_INTERRUPT) => Delivery::Interrupt,
            _ => Delivery::Start,
        };
        let message = caudra
            .and_then(|caudra| caudra.get(META_MESSAGE_ID))
            .map(|id| {
                id.as_str()
                    .and_then(|id| id.parse::<MessageId>().ok())
                    .ok_or_else(|| invalid_target(&format!("{MESSAGE_ID_INVALID}: {id}")))
            })
            .transpose()?;
        let plan_choice = caudra
            .and_then(|caudra| caudra.get(META_PLAN_CHOICE))
            .map(|choice| match choice.as_str() {
                Some(PLAN_CHOICE_QUEUE) => Ok(PlanChoice::Queue),
                Some(PLAN_CHOICE_STOP) => Ok(PlanChoice::Stop),
                _ => Err(invalid_target(PLAN_CHOICE_INVALID)),
            })
            .transpose()?;
        Ok(Self {
            identity: PromptIdentity::new(id),
            delivery,
            message,
            plan_choice,
        })
    }
}

/// Refuses `message` when the conversation holds it, unless it is `rewound`,
/// the prompt a retry takes away before it runs again: a turn stored under
/// an id the session already used would add its spend to that turn.
pub(crate) fn fresh_message(
    handle: &InteractiveHandle,
    message: Option<MessageId>,
    rewound: Option<MessageId>,
) -> Result<(), AcpError> {
    match message {
        Some(message) if rewound != Some(message) && handle.holds_message(message) => {
            Err(invalid_target(&format!("{STORED_MESSAGE}: {message}")))
        }
        _ => Ok(()),
    }
}

impl Delivery {
    /// The connection that shows a prompt `prompter` sent this way, and the
    /// turn it starts, from its own request, so its echo and turn notices
    /// skip it: the prompter of one sent to start a turn at once.
    pub(crate) fn shown_by(self, prompter: ConnectionId) -> Option<ConnectionId> {
        (self == Self::Start).then_some(prompter)
    }
}

/// A prompt a session owes an answer. It waits in the session's queue under
/// its message id, and the turn that takes it in answers it.
pub(crate) struct Prompt {
    pub(crate) group: MessageId,
    pub(crate) caller: Caller,
    duplicates: Vec<Caller>,
    identity: PromptIdentity,
    controller: Controller,
    delivery: Delivery,
    /// The connection its echo skips once a run takes it in, whose client
    /// shows it already: the prompter of one that started its turn at once.
    /// The prompter of a steer or a queued prompt waits for it to run.
    echo_skips: Option<ConnectionId>,
    /// Where it waits in the session's queue, once the queue took it.
    item: Option<QueueItemId>,
    run: Option<u64>,
    /// `_caudra/turn/started` went out for it.
    started: bool,
    compact: bool,
}

impl Prompt {
    pub(crate) fn new(
        group: MessageId,
        caller: Caller,
        directive: PromptDirective,
        controller: Controller,
        compact: bool,
    ) -> Self {
        Self {
            group,
            echo_skips: directive.delivery.shown_by(caller.connection),
            caller,
            duplicates: Vec::new(),
            identity: directive.identity,
            controller,
            delivery: directive.delivery,
            item: None,
            run: None,
            started: false,
            compact,
        }
    }

    /// Starts a turn of its own, as a prompt sent with no turn running does.
    fn leads(&self) -> bool {
        matches!(self.delivery, Delivery::Start | Delivery::Interrupt)
    }

    /// Names the prompt, the controller that sent it, and the run that took it in, once one did.
    fn meta(&self) -> Meta {
        let mut meta = self.identity.update_meta();
        if let Some(caudra) = meta
            .get_mut(META_NAMESPACE)
            .and_then(|value| value.as_object_mut())
        {
            caudra.insert(
                META_CONTROLLER.into(),
                json!({"id": self.controller.id, "label": self.controller.label}),
            );
            if let Some(run) = self.run {
                caudra.insert(META_RUN_ID.into(), json!(run));
            }
        }
        meta
    }

    /// Answers it as `end`, with nothing spent, since no turn ran it.
    fn answer(
        self,
        answers: &mut Answers,
        outbound: &Outbound,
        end: &Result<StopReason, AcpError>,
    ) {
        let result = end
            .clone()
            .map(|stop| TurnSpend::default().into_response(stop, &self.identity));
        self.finish(answers, outbound, result);
    }

    fn finish(self, answers: &mut Answers, outbound: &Outbound, result: PromptResult) {
        answers.insert(self.group, result.clone());
        self.reply(outbound, result);
    }

    fn reply(self, outbound: &Outbound, result: PromptResult) {
        for caller in self.duplicates {
            outbound.reply(caller, result.clone().map(AgentResponse::PromptResponse));
        }
        outbound.reply(self.caller, result.map(AgentResponse::PromptResponse));
    }
}

/// What the connections are shown once a run takes a prompt in.
pub(crate) struct Admission {
    /// The connection the turn's notices skip, as [`Delivery::shown_by`]
    /// names it.
    pub(crate) shown_by: Option<ConnectionId>,
    pub(crate) prompt_id: String,
    /// It starts its turn, which no `_caudra/turn/started` announced yet.
    pub(crate) starts: bool,
    /// It was sent to wait in the queue rather than to start a turn.
    pub(crate) waited: bool,
    /// The connection its echo skips, as [`Prompt`] names it.
    pub(crate) echo_skips: Option<ConnectionId>,
    pub(crate) meta: Meta,
}

/// How a turn ended, as its prompt is answered.
pub(crate) enum TurnEnd {
    Stopped { stop: StopReason, spend: TurnSpend },
    Failed(AcpError),
}

type PromptResult = Result<PromptResponse, AcpError>;

#[derive(Default)]
struct Answers(VecDeque<(MessageId, PromptResult)>);

impl Answers {
    fn insert(&mut self, group: MessageId, result: PromptResult) {
        if let Some(index) = self.0.iter().position(|(id, _)| *id == group) {
            self.0.remove(index);
        } else if self.0.len() == MAX_RECENT_ANSWERS {
            self.0.pop_front();
        }
        self.0.push_back((group, result));
    }

    fn get(&self, group: MessageId) -> Option<&PromptResult> {
        self.0
            .iter()
            .rev()
            .find_map(|(id, result)| (*id == group).then_some(result))
    }
}

/// The prompts a session owes answers, whichever connection sent them and
/// however they were delivered: each is answered when the turn that took it
/// in ends, or when it leaves the queue untaken.
#[derive(Default)]
pub(crate) struct Turns {
    controllers: HashMap<ConnectionId, Controller>,
    answers: Answers,
    pub(crate) prompts: Vec<Prompt>,
    /// A retry waiting on its rewind, before its prompt reaches the queue.
    retry: Option<Prompt>,
    /// The run a slot's tab leads with a prompt of its own, whose turn its clients were told
    /// of, so no prompt it takes in starts another.
    tab_run: Option<u64>,
    /// The client cancelled the running turn, so it ends `cancelled` however
    /// it stops.
    cancelled: bool,
}

impl Turns {
    /// Who holds `connection`, as `outbound`, the session's, names it.
    pub(crate) fn controller(
        &mut self,
        connection: ConnectionId,
        outbound: &Outbound,
    ) -> Controller {
        self.controllers
            .entry(connection)
            .or_insert_with(|| outbound.controller(connection))
            .clone()
    }

    /// The controller id `connection` holds while a prompt it sent waits for
    /// a run.
    pub(crate) fn waiting_controller(&self, connection: ConnectionId) -> Option<ControllerId> {
        self.prompts
            .iter()
            .any(|prompt| prompt.caller.connection == connection && prompt.run.is_none())
            .then(|| self.controllers.get(&connection))
            .flatten()
            .map(|controller| controller.id)
    }

    pub(crate) fn forget_controller(&mut self, connection: ConnectionId) {
        self.controllers.remove(&connection);
        for prompt in self.prompts.iter_mut().chain(&mut self.retry) {
            prompt
                .duplicates
                .retain(|caller| caller.connection != connection);
        }
    }

    /// An in-flight prompt owns its answer even if its user message is already in history.
    pub(crate) fn duplicate(
        &mut self,
        group: MessageId,
        caller: &Caller,
        outbound: &Outbound,
    ) -> bool {
        if let Some(prompt) = self
            .prompts
            .iter_mut()
            .chain(&mut self.retry)
            .find(|p| p.group == group)
        {
            if prompt.caller != *caller && !prompt.duplicates.contains(caller) {
                prompt.duplicates.push(caller.clone());
            }
            return true;
        }
        if let Some(result) = self.answers.get(group) {
            outbound.reply(
                caller.clone(),
                result.clone().map(AgentResponse::PromptResponse),
            );
            return true;
        }
        false
    }

    /// A run took in one of its prompts.
    pub(crate) fn active(&self) -> bool {
        self.prompts.iter().any(|prompt| prompt.run.is_some())
    }

    pub(crate) fn busy(&self) -> bool {
        !self.prompts.is_empty() || self.retry.is_some()
    }

    pub(crate) fn cancelled(&self) -> bool {
        self.cancelled
    }

    pub(crate) fn owes(&self, caller: &Caller) -> bool {
        self.retry
            .iter()
            .chain(&self.prompts)
            .any(|prompt| &prompt.caller == caller)
    }

    /// Refuses a prompt sent `delivery` while a retry waits on its rewind,
    /// and as a turn running refuses it: one sent to start a turn while one
    /// is owed, unless the client cancelled it and nothing waits behind it
    /// yet, and a steer once the turn it would join was cancelled.
    pub(crate) fn admits(&self, delivery: Delivery) -> Result<(), AcpError> {
        let refused = self.retry.is_some()
            || match delivery {
                Delivery::Start => {
                    (self.active() && !self.cancelled)
                        || self
                            .prompts
                            .iter()
                            .any(|prompt| prompt.leads() && prompt.run.is_none())
                }
                Delivery::Steer => self.cancelled,
                Delivery::Queue | Delivery::Interrupt => false,
            };
        if refused {
            return Err(invalid_request(PROMPT_ACTIVE));
        }
        Ok(())
    }

    pub(crate) fn push(&mut self, prompt: Prompt) -> Result<(), AcpError> {
        if self.prompts.iter().any(|owed| owed.group == prompt.group) {
            return Err(invalid_target(DUPLICATE_MESSAGE));
        }
        self.prompts.push(prompt);
        Ok(())
    }

    /// Holds `retry`, whose `_caudra/turn/started` went out, until its
    /// rewind lets it reach the queue.
    pub(crate) fn wait_for_rewind(&mut self, mut retry: Prompt) {
        retry.started = true;
        self.retry = Some(retry);
    }

    /// Moves the retry `caller` sent, its rewind done, among the prompts
    /// waiting on the queue. Its echo reaches its sender too, since the
    /// session wrote it. Its message id and controller, or `None` once it
    /// was answered meanwhile.
    pub(crate) fn rewound(&mut self, caller: &Caller) -> Option<(MessageId, Controller)> {
        let mut retry = self.retry.take_if(|retry| retry.caller == *caller)?;
        retry.echo_skips = None;
        let queued = (retry.group, retry.controller.clone());
        self.prompts.push(retry);
        Some(queued)
    }

    /// Answers the retry waiting on its rewind as `end`, when `sent_by`
    /// says who sent it, and closes its turn.
    pub(crate) fn end_retry(
        &mut self,
        sent_by: impl Fn(&Caller) -> bool,
        outbound: &Outbound,
        end: &Result<StopReason, AcpError>,
    ) {
        if let Some(retry) = self.retry.take_if(|retry| sent_by(&retry.caller)) {
            retry.answer(&mut self.answers, outbound, end);
            outbound.turn_ended(end);
        }
    }

    /// The queue item of the prompt `caller` sent, while it waits there.
    pub(crate) fn queued_item(&self, caller: &Caller) -> Option<QueueItemId> {
        self.prompts
            .iter()
            .find(|prompt| prompt.caller == *caller && prompt.run.is_none())
            .and_then(|prompt| prompt.item)
    }

    /// The `_meta` every update of the turn carries: the prompt its run took
    /// in, or else the one waiting to start it.
    pub(crate) fn meta(&self) -> Option<Meta> {
        self.turn_prompt().map(|prompt| prompt.meta())
    }

    /// The id of the prompt [`Self::meta`] names.
    pub(crate) fn prompt_id(&self) -> Option<String> {
        self.turn_prompt().map(|prompt| prompt.identity.id.clone())
    }

    fn turn_prompt(&self) -> Option<&Prompt> {
        self.prompts
            .iter()
            .find(|prompt| prompt.run.is_some())
            .or_else(|| self.prompts.iter().find(|prompt| prompt.leads()))
            .or(self.retry.as_ref())
    }

    /// Marks the prompt stored under `group` taken in by `run`, and hands
    /// back what shows it. Its turn starts once, unless a prompt `run` took
    /// in earlier, or the slot's tab's own, leads that turn.
    pub(crate) fn admitted(&mut self, group: MessageId, run: u64) -> Option<Admission> {
        let leads = self.tab_run != Some(run)
            && !self
                .prompts
                .iter()
                .any(|prompt| prompt.run == Some(run) && prompt.group != group);
        let prompt = self
            .prompts
            .iter_mut()
            .find(|prompt| prompt.group == group)?;
        prompt.run = Some(run);
        let starts = leads && !mem::replace(&mut prompt.started, true);
        Some(Admission {
            shown_by: prompt.delivery.shown_by(prompt.caller.connection),
            prompt_id: prompt.identity.id.clone(),
            starts,
            waited: prompt.delivery != Delivery::Start,
            echo_skips: prompt.echo_skips,
            meta: prompt.meta(),
        })
    }

    /// Marks `run` led by a prompt a slot's tab sent itself, unless a prompt `run` took in
    /// earlier leads it. Whether its turn starts now.
    pub(crate) fn tab_led(&mut self, run: u64) -> bool {
        let starts =
            self.tab_run != Some(run) && !self.prompts.iter().any(|prompt| prompt.run == Some(run));
        if starts {
            self.tab_run = Some(run);
        }
        starts
    }

    /// Answers every prompt the ended turn took in, the first with what the
    /// turn spent, and each steer with the prompt id of the turn it joined.
    /// A prompt no run took in yet waits on: the next run takes it, as the
    /// TUI's does.
    pub(crate) fn finish(&mut self, outbound: &Outbound, end: TurnEnd) {
        let cancelled = mem::take(&mut self.cancelled);
        let (result, mut spend) = match end {
            TurnEnd::Stopped { stop, spend } => (
                Ok(if cancelled {
                    StopReason::Cancelled
                } else {
                    stop
                }),
                Some(spend),
            ),
            TurnEnd::Failed(error) => (Err(error), None),
        };
        let mut lead: Option<String> = None;
        for prompt in self
            .prompts
            .extract_if(.., |prompt| prompt.run.is_some() && !prompt.compact)
        {
            let response = result.clone().map(|stop| match lead.as_deref() {
                Some(turn) if prompt.delivery == Delivery::Steer => {
                    steered(stop, &prompt.identity, turn)
                }
                _ => spend
                    .take()
                    .unwrap_or_default()
                    .into_response(stop, &prompt.identity),
            });
            lead.get_or_insert_with(|| prompt.identity.id.clone());
            prompt.finish(&mut self.answers, outbound, response);
        }
        outbound.turn_ended(&result);
    }

    pub(crate) fn compact_finished(
        &mut self,
        message_id: MessageId,
        outcome: CompactOutcome,
        outbound: &Outbound,
    ) {
        let Some(index) = self
            .prompts
            .iter()
            .position(|prompt| prompt.group == message_id && prompt.compact)
        else {
            return;
        };
        let result = match outcome {
            CompactOutcome::Done => Ok(StopReason::EndTurn),
            CompactOutcome::Cancelled => Ok(StopReason::Cancelled),
            CompactOutcome::Failed { reason } => Err(control_error(ControlError::Failed(reason))),
        };
        self.prompts
            .remove(index)
            .answer(&mut self.answers, outbound, &result);
    }

    /// Answers every prompt, the retry too, as `end`, and closes the turn.
    pub(crate) fn close(&mut self, outbound: &Outbound, end: &Result<StopReason, AcpError>) {
        self.cancelled = false;
        for prompt in self.retry.take().into_iter().chain(self.prompts.drain(..)) {
            prompt.answer(&mut self.answers, outbound, end);
        }
        outbound.turn_ended(end);
    }

    /// Answers the retry `canceller` waits on its rewind for `cancelled`, and
    /// marks the running turn cancelled. Whether a turn was running.
    pub(crate) fn cancel(&mut self, outbound: &Outbound, canceller: Option<ConnectionId>) -> bool {
        self.end_retry(
            |caller| canceller == Some(caller.connection),
            outbound,
            &Ok(StopReason::Cancelled),
        );
        self.cancelled = self.active();
        self.cancelled
    }

    /// Ends the prompts whose runs the boundary ended. Those still waiting
    /// in the queue carry over it and run after it.
    pub(crate) fn boundary(&mut self, first_run_id: u64, outbound: &Outbound) {
        for prompt in self.prompts.extract_if(.., |prompt| {
            prompt.run.is_some_and(|run| run < first_run_id)
        }) {
            prompt.finish(&mut self.answers, outbound, Err(session_ended()));
        }
    }

    /// Answers the prompt that left the queue untaken under `message_id`: `cancelled`,
    /// whatever took it out (a client, a cancel, or a controller leaving), or with why its
    /// start ran nothing, as `failure` says.
    pub(crate) fn withdrawn(
        &mut self,
        message_id: MessageId,
        failure: Option<&str>,
        outbound: &Outbound,
    ) {
        if let Some(index) = self
            .prompts
            .iter()
            .position(|prompt| prompt.run.is_none() && prompt.group == message_id)
        {
            let end = failure.map_or(Ok(StopReason::Cancelled), |reason| Err(stop_failed(reason)));
            self.prompts
                .remove(index)
                .answer(&mut self.answers, outbound, &end);
        }
    }

    /// Records where the queue took the prompt stored under `group`, and the lane it went in by
    /// when the host chose another than the one sent, as a Plan choice does; or answers it with
    /// why the queue refused it. Whether the queue took it. A prompt sent to start a turn keeps
    /// its lane, since the queue also takes it in as queued when no turn runs.
    pub(crate) fn receipt(
        &mut self,
        group: MessageId,
        outcome: Result<QueueAdmission, AcpError>,
        outbound: &Outbound,
    ) -> bool {
        let (item, took) = match outcome {
            Ok(QueueAdmission {
                outcome: QueueOutcome::Queued(receipt),
                ..
            }) => (receipt.id, Some(Delivery::Queue)),
            Ok(QueueAdmission {
                outcome: QueueOutcome::Steered(receipt),
                ..
            }) => (receipt.id, None),
            Ok(QueueAdmission {
                outcome: QueueOutcome::Replaced { id, .. },
                ..
            }) => (id, Some(Delivery::Interrupt)),
            Ok(QueueAdmission {
                outcome: QueueOutcome::Started { id, .. },
                ..
            }) => (id, None),
            Ok(QueueAdmission {
                outcome: QueueOutcome::Refused(reason),
                ..
            }) => {
                self.refuse(group, refused(reason), outbound);
                return false;
            }
            Err(error) => {
                self.refuse(group, error, outbound);
                return false;
            }
        };
        if let Some(prompt) = self.prompts.iter_mut().find(|prompt| prompt.group == group) {
            prompt.item = Some(item);
            if let Some(took) = took
                && prompt.delivery != Delivery::Start
            {
                prompt.delivery = took;
            }
        }
        true
    }

    /// Records that the queue took the prompt stored under `group` as `item`.
    pub(crate) fn queued(&mut self, group: MessageId, item: QueueItemId) {
        if let Some(prompt) = self.prompts.iter_mut().find(|prompt| prompt.group == group) {
            prompt.item = Some(item);
        }
    }

    /// Answers the prompt stored under `group` with `error`.
    pub(crate) fn refuse(&mut self, group: MessageId, error: AcpError, outbound: &Outbound) {
        if let Some(index) = self.prompts.iter().position(|prompt| prompt.group == group) {
            self.prompts.remove(index).reply(outbound, Err(error));
        }
    }
}

/// The answer of a steer the turn led by prompt `turn` took in.
fn steered(stop: StopReason, identity: &PromptIdentity, turn: &str) -> PromptResponse {
    let mut caudra = identity.answer_meta();
    caudra.insert(META_STEERED_INTO.to_owned(), Value::from(turn));
    PromptResponse::new(stop).meta(Meta::from_iter([(
        META_NAMESPACE.to_owned(),
        Value::Object(caudra),
    )]))
}

pub(crate) fn refused(reason: QueueRefusal) -> AcpError {
    let detail = match reason {
        QueueRefusal::PlanChoice => return plan_choice_needed(),
        QueueRefusal::Closed => return session_ended(),
        QueueRefusal::Held => "the prompt is held",
        QueueRefusal::Busy => return invalid_request(PROMPT_ACTIVE),
        QueueRefusal::AdmissionBlocked(detail) => return invalid_request(&detail),
    };
    invalid_request(&format!("{ADMISSION_REFUSED}: {detail}"))
}

/// Wakes the event pump when the client cancels a turn, so it starts
/// waiting for the turn to drain.
#[derive(Clone)]
pub(crate) struct CancelSignal {
    raise: Sender<()>,
    raised: Receiver<()>,
}

impl Default for CancelSignal {
    fn default() -> Self {
        let (raise, raised) = flume::unbounded();
        Self { raise, raised }
    }
}

impl CancelSignal {
    pub(crate) fn raise(&self) {
        let _ = self.raise.send(());
    }

    pub(crate) async fn raised(&self) {
        let _ = self.raised.recv_async().await;
    }
}

#[cfg(test)]
mod tests {
    use std::iter;

    use agent_client_protocol_schema::v1::{ErrorCode, RequestId};
    use caudra_agent::session::control::QueueReceipt;
    use test_case::test_case;

    use super::*;
    use crate::test_support::TestServer;

    const CLIENT_PROMPT_ID: &str = "client-prompt-1";
    const LEADING_PROMPT_ID: &str = "client-prompt-2";
    const MESSAGE_ID: &str = "msg_01k8zpx2scfn79y451pb1x9sfp";
    const LEGACY_MESSAGE_ID: &str = "CUhBfhm2csHNXtpwnyEjF";
    const SESSION_PREFIXED_ID: &str = "ses_01k8zpx2scfn79y451pb1x9sfp";
    const CONTROLLER_LABEL: &str = "ACP 1";
    const UNKNOWN_PLAN_CHOICE: &str = "ask";
    const RUN: u64 = 4;
    const STEER_REQUEST: i64 = 2;

    #[test_case(false ; "reading_does_not_refresh_an_answer")]
    #[test_case(true ; "a_new_outcome_refreshes_its_message")]
    fn overflow_evicts_the_oldest_completed_answer(replaced: bool) {
        let mut answers = Answers::default();
        let groups: Vec<_> = (0..MAX_RECENT_ANSWERS)
            .map(|_| MessageId::generate())
            .collect();
        for &group in &groups {
            answers.insert(group, Ok(PromptResponse::new(StopReason::EndTurn)));
        }
        assert!(answers.get(groups[0]).is_some());
        if replaced {
            answers.insert(groups[0], Ok(PromptResponse::new(StopReason::Cancelled)));
        }
        let newest = MessageId::generate();
        answers.insert(newest, Ok(PromptResponse::new(StopReason::EndTurn)));

        let evicted = groups[usize::from(replaced)];
        for group in groups.into_iter().chain([newest]) {
            assert_eq!(answers.get(group).is_some(), group != evicted);
        }
    }

    fn prompt(id: &str, delivery: Delivery) -> Prompt {
        Prompt::new(
            MessageId::generate(),
            Caller {
                connection: ConnectionId::TEST,
                request: RequestId::Number(1),
            },
            PromptDirective {
                identity: PromptIdentity::new(id.into()),
                delivery,
                message: None,
                plan_choice: None,
            },
            Controller {
                id: ControllerId::generate(),
                label: CONTROLLER_LABEL.into(),
            },
            false,
        )
    }

    #[test]
    fn a_steer_after_a_cancel_is_refused_while_a_queued_prompt_is_not() {
        let test = TestServer::with_session();
        let mut turns = Turns::default();
        let running = prompt(CLIENT_PROMPT_ID, Delivery::Start);
        let group = running.group;
        turns.push(running).unwrap();
        turns.admitted(group, RUN);
        assert!(turns.admits(Delivery::Steer).is_ok());

        assert!(turns.cancel(&test.session().outbound, None));

        let refused = turns.admits(Delivery::Steer).unwrap_err();
        assert_eq!(refused.message, PROMPT_ACTIVE);
        assert!(turns.admits(Delivery::Queue).is_ok());
    }

    /// A steer the host took another way, as a Plan choice sends it, answers as that way's
    /// prompt does: never as having joined the turn it was sent to.
    #[test_case(QueueOutcome::Steered(QueueReceipt { id: QueueItemId::new(), position: 0 }) => Some(CLIENT_PROMPT_ID.to_owned()) ; "steered")]
    #[test_case(QueueOutcome::Queued(QueueReceipt { id: QueueItemId::new(), position: 0 }) => None ; "queued")]
    #[test_case(QueueOutcome::Replaced { id: QueueItemId::new(), run_id: RUN } => None ; "replaced")]
    fn a_steer_answers_by_the_lane_the_host_took_it_in(outcome: QueueOutcome) -> Option<String> {
        let test = TestServer::with_session();
        let outbound = &test.session().outbound;
        let mut turns = Turns::default();
        let running = prompt(CLIENT_PROMPT_ID, Delivery::Start);
        let running_group = running.group;
        turns.push(running).unwrap();
        turns.admitted(running_group, RUN);
        let mut steer = prompt(LEADING_PROMPT_ID, Delivery::Steer);
        steer.caller.request = RequestId::Number(STEER_REQUEST);
        let steer_group = steer.group;
        turns.push(steer).unwrap();

        assert!(turns.receipt(
            steer_group,
            Ok(QueueAdmission {
                outcome,
                sequence: 0
            }),
            outbound,
        ));
        turns.admitted(steer_group, RUN);
        turns.finish(
            outbound,
            TurnEnd::Stopped {
                stop: StopReason::EndTurn,
                spend: TurnSpend::default(),
            },
        );

        let answer = iter::from_fn(|| test.frames.try_recv().ok())
            .map(|frame| frame.message())
            .find(|message| message["id"] == STEER_REQUEST)
            .expect("the steer's answer");
        answer["result"]["_meta"][META_NAMESPACE][META_STEERED_INTO]
            .as_str()
            .map(str::to_owned)
    }

    /// A prompt a slot's tab sent itself leads its run's turn only when no prompt the run took
    /// in earlier leads it, and once it does, no prompt the run takes in after starts another.
    #[test]
    fn a_tab_prompt_leads_only_a_run_no_client_prompt_leads() {
        let mut turns = Turns::default();
        let running = prompt(CLIENT_PROMPT_ID, Delivery::Start);
        let running_group = running.group;
        turns.push(running).unwrap();
        turns.admitted(running_group, RUN);
        let steer = prompt(LEADING_PROMPT_ID, Delivery::Steer);
        let steer_group = steer.group;
        turns.push(steer).unwrap();

        assert!(!turns.tab_led(RUN));
        assert!(turns.tab_led(RUN + 1));
        assert!(!turns.tab_led(RUN + 1));
        assert!(!turns.admitted(steer_group, RUN + 1).unwrap().starts);
    }

    #[test_case(false; "waiting_prompt")]
    #[test_case(true; "retry")]
    fn a_turn_no_run_took_yet_is_named_by_the_prompt_that_leads_it(retry: bool) {
        let mut turns = Turns::default();
        turns
            .push(prompt(CLIENT_PROMPT_ID, Delivery::Queue))
            .unwrap();
        let leading = prompt(LEADING_PROMPT_ID, Delivery::Start);
        if retry {
            turns.wait_for_rewind(leading);
        } else {
            turns.push(leading).unwrap();
        }

        assert_eq!(turns.prompt_id().as_deref(), Some(LEADING_PROMPT_ID));
    }

    #[test_case(json!({META_PROMPT_ID: CLIENT_PROMPT_ID, META_NAMESPACE: {META_DELIVERY: DELIVERY_STEER}}), Some(CLIENT_PROMPT_ID), Delivery::Steer ; "client_id_and_steer")]
    #[test_case(json!({META_NAMESPACE: {META_DELIVERY: DELIVERY_QUEUE}}), None, Delivery::Queue ; "queue")]
    #[test_case(json!({META_NAMESPACE: {META_DELIVERY: "later"}}), None, Delivery::Start ; "other_delivery")]
    #[test_case(json!({META_PROMPT_ID: 7}), None, Delivery::Start ; "non_string_id")]
    fn a_prompt_reads_its_id_and_delivery(meta: Value, id: Option<&str>, delivery: Delivery) {
        let Value::Object(meta) = meta else {
            panic!("meta is an object");
        };
        let directive = PromptDirective::of(Some(&meta)).unwrap();
        assert_eq!(directive.delivery, delivery);
        match id {
            Some(id) => assert_eq!(directive.identity.id, id),
            None => assert!(directive.identity.id.parse::<MessageId>().is_ok()),
        }
    }

    #[test_case(json!({}), Ok(None) ; "none_given")]
    #[test_case(json!({META_NAMESPACE: {META_MESSAGE_ID: MESSAGE_ID}}), Ok(Some(MESSAGE_ID)) ; "an_id_given")]
    #[test_case(json!({META_NAMESPACE: {META_MESSAGE_ID: LEGACY_MESSAGE_ID}}), Ok(Some(LEGACY_MESSAGE_ID)) ; "a_legacy_base58_id")]
    #[test_case(json!({META_NAMESPACE: {META_MESSAGE_ID: SESSION_PREFIXED_ID}}), Err(()) ; "another_kinds_id")]
    #[test_case(json!({META_NAMESPACE: {META_MESSAGE_ID: "not base58!"}}), Err(()) ; "a_malformed_id")]
    #[test_case(json!({META_NAMESPACE: {META_MESSAGE_ID: 7}}), Err(()) ; "a_number")]
    fn a_prompt_reads_the_id_its_message_is_stored_under(
        meta: Value,
        expected: Result<Option<&str>, ()>,
    ) {
        let Value::Object(meta) = meta else {
            panic!("meta is an object");
        };

        let message = PromptDirective::of(Some(&meta)).map(|directive| directive.message);

        match (message, expected) {
            (Ok(message), Ok(expected)) => {
                assert_eq!(message, expected.map(|id| id.parse().unwrap()));
            }
            (Err(error), Err(())) => {
                assert_eq!(error.code, ErrorCode::InvalidParams);
                assert!(error.message.contains(MESSAGE_ID_INVALID));
            }
            (message, expected) => panic!("read {message:?}, expected {expected:?}"),
        }
    }

    #[test_case(json!({}), Ok(None) ; "none_given")]
    #[test_case(json!({META_NAMESPACE: {META_PLAN_CHOICE: PLAN_CHOICE_QUEUE}}), Ok(Some(PlanChoice::Queue)) ; "queue")]
    #[test_case(json!({META_NAMESPACE: {META_PLAN_CHOICE: PLAN_CHOICE_STOP}}), Ok(Some(PlanChoice::Stop)) ; "stop")]
    #[test_case(json!({META_NAMESPACE: {META_PLAN_CHOICE: UNKNOWN_PLAN_CHOICE}}), Err(()) ; "another_word")]
    fn a_prompt_reads_its_plan_choice(meta: Value, expected: Result<Option<PlanChoice>, ()>) {
        let Value::Object(meta) = meta else {
            panic!("meta is an object");
        };

        let choice = PromptDirective::of(Some(&meta)).map(|directive| directive.plan_choice);

        match (choice, expected) {
            (Ok(choice), Ok(expected)) => assert_eq!(choice, expected),
            (Err(error), Err(())) => {
                assert_eq!(error.code, ErrorCode::InvalidParams);
                assert_eq!(error.message, PLAN_CHOICE_INVALID);
            }
            (choice, expected) => panic!("read {choice:?}, expected {expected:?}"),
        }
    }

    #[test_case(MAX_PROMPT_ID_BYTES, true ; "at_the_limit")]
    #[test_case(MAX_PROMPT_ID_BYTES + 1, false ; "over_the_limit")]
    fn a_prompt_id_longer_than_the_limit_is_refused(bytes: usize, taken: bool) {
        let meta = Meta::from_iter([(META_PROMPT_ID.to_owned(), Value::from("p".repeat(bytes)))]);

        match PromptDirective::of(Some(&meta)) {
            Ok(directive) => {
                assert!(taken, "an over-long id was taken");
                assert_eq!(directive.identity.id.len(), bytes);
            }
            Err(error) => {
                assert!(!taken, "an id within the limit was refused");
                assert_eq!(error.code, ErrorCode::InvalidParams);
                assert!(error.message.contains(&MAX_PROMPT_ID_BYTES.to_string()));
            }
        }
    }
}
