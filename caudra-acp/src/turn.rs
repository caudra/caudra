use std::time::{Duration, Instant};

use agent_client_protocol_schema::v1::{
    AgentResponse, Error as AcpError, Meta, PromptResponse, SessionId, SessionUpdate, StopReason,
};
use caudra_agent::session::control::{QueueControl, QueueItem};
use caudra_agent::session::session_queue::SessionQueue;
use caudra_agent::{AgentInput, QueueItemId};
use caudra_storage::id::CaudraId;
use flume::{Receiver, Sender};
use serde_json::{Map, Value, json};

use crate::errors::{invalid_target, session_ended};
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
const MESSAGE_ID_INVALID: &str = "_meta.caudra.messageId takes 16 bytes in base58";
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
    pub(crate) message: Option<CaudraId>,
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
        let id = given.map_or_else(|| CaudraId::generate().to_string(), str::to_owned);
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
                    .and_then(|id| id.parse::<CaudraId>().ok())
                    .ok_or_else(|| invalid_target(&format!("{MESSAGE_ID_INVALID}: {id}")))
            })
            .transpose()?;
        Ok(Self {
            identity: PromptIdentity::new(id),
            delivery,
            message,
        })
    }
}

/// What shows a prompt to the session's connections once a run takes it
/// up. It skips the prompter of a prompt that started its turn at once,
/// whose client shows it already, and reaches the prompter of a steer or a
/// queued prompt, whose client waits for it to run.
#[derive(Default)]
pub(crate) struct Echo {
    pub(crate) updates: Vec<SessionUpdate>,
    pub(crate) skips: Option<ConnectionId>,
}

impl Delivery {
    /// The connection an echo of a prompt `prompter` sent this way skips.
    pub(crate) fn echo_skips(self, prompter: ConnectionId) -> Option<ConnectionId> {
        (self == Self::Start).then_some(prompter)
    }
}

/// A prompt that joined a running turn through the agent's steering queue.
pub(crate) struct Steer {
    pub(crate) request: Caller,
    pub(crate) identity: PromptIdentity,
    pub(crate) item: QueueItemId,
    /// Whether the turn took it in, as the agent reported.
    pub(crate) consumed: bool,
    /// What the connections are shown once the turn takes it in.
    pub(crate) echo: Echo,
}

impl Steer {
    fn answer(self, outbound: &Outbound, end: &Result<StopReason, AcpError>, turn: &str) {
        let result = end.clone().map(|stop| {
            let mut caudra = self.identity.answer_meta();
            caudra.insert(META_STEERED_INTO.to_owned(), Value::from(turn));
            let meta = Meta::from_iter([(META_NAMESPACE.to_owned(), Value::Object(caudra))]);
            AgentResponse::PromptResponse(PromptResponse::new(stop).meta(meta))
        });
        outbound.reply(self.request, result);
    }
}

/// A prompt no turn took: a steer withdrawn from the queue, or a prompt sent
/// after its session's turn was cancelled. Either starts the next turn.
pub(crate) struct Leftover {
    request: Caller,
    identity: PromptIdentity,
    run: LeftoverRun,
    echo: Echo,
}

enum LeftoverRun {
    Waiting(Box<AgentInput>),
    /// A steer the session took up on its own once the turn it was sent to
    /// ended without it.
    Started(QueueItemId),
}

impl Leftover {
    pub(crate) fn new(
        request: Caller,
        identity: PromptIdentity,
        input: AgentInput,
        echo: Echo,
    ) -> Self {
        Self {
            request,
            identity,
            run: LeftoverRun::Waiting(Box::new(input)),
            echo,
        }
    }

    pub(crate) fn request(&self) -> &Caller {
        &self.request
    }

    /// Answers it the way the turn ahead of it ended, since no turn ran it.
    pub(crate) fn answer(self, outbound: &Outbound, end: &Result<StopReason, AcpError>) {
        let result = end.clone().map(|stop| {
            let response = TurnSpend::default().into_response(stop, &self.identity);
            AgentResponse::PromptResponse(response)
        });
        outbound.reply(self.request, result);
    }
}

/// How a turn ended, as its prompt is answered.
pub(crate) enum TurnEnd {
    Stopped { stop: StopReason, spend: TurnSpend },
    Failed(AcpError),
}

impl TurnEnd {
    pub(crate) fn cancelled() -> Self {
        Self::Stopped {
            stop: StopReason::Cancelled,
            spend: TurnSpend::default(),
        }
    }
}

/// The prompt a session's turn owes an answer, and the steers that joined it.
pub(crate) struct OwedPrompt {
    pub(crate) request: Caller,
    pub(crate) identity: PromptIdentity,
    /// The client cancelled, so the turn ends `cancelled` however it stops.
    pub(crate) cancelled: bool,
    pub(crate) steers: Vec<Steer>,
    /// A prompt sent after the cancel, which starts the next turn once this one ends.
    pub(crate) next: Option<Leftover>,
    /// The prompt as a replay shows it, which the connections are shown once
    /// a run takes it up.
    pub(crate) echo: Echo,
}

impl OwedPrompt {
    pub(crate) fn new(request: Caller, identity: PromptIdentity, echo: Echo) -> Self {
        Self {
            request,
            identity,
            cancelled: false,
            steers: Vec::new(),
            next: None,
            echo,
        }
    }

    /// Answers the prompt and everything waiting behind it, starting nothing.
    pub(crate) fn abandon(self, outbound: &Outbound, queue: &SessionQueue, end: TurnEnd) {
        let (end, leftovers) = self.finish(outbound, queue, end);
        for leftover in leftovers {
            leftover.answer(outbound, &end);
        }
    }

    /// Answers the prompt and every steer its turn took with how the turn
    /// ended, and hands back that end and what starts the next turn: the
    /// prompt sent after a cancel, or the steers a turn that stopped
    /// uncancelled never took, the one the session already started first.
    /// Any other steer leaves the queue and is answered with this turn.
    pub(crate) fn finish(
        self,
        outbound: &Outbound,
        queue: &SessionQueue,
        end: TurnEnd,
    ) -> (Result<StopReason, AcpError>, Vec<Leftover>) {
        self.finish_with_queue(outbound, Some(queue), end)
    }

    pub(crate) fn detach(self, outbound: &Outbound, end: TurnEnd) {
        let (end, leftovers) = self.finish_with_queue(outbound, None, end);
        for leftover in leftovers {
            leftover.answer(outbound, &end);
        }
    }

    fn finish_with_queue(
        self,
        outbound: &Outbound,
        queue: Option<&SessionQueue>,
        end: TurnEnd,
    ) -> (Result<StopReason, AcpError>, Vec<Leftover>) {
        let end = match end {
            TurnEnd::Stopped { stop, spend } => {
                let stop = if self.cancelled {
                    StopReason::Cancelled
                } else {
                    stop
                };
                let response = spend.into_response(stop, &self.identity);
                outbound.reply(self.request, Ok(AgentResponse::PromptResponse(response)));
                Ok(stop)
            }
            TurnEnd::Failed(error) => {
                outbound.reply(self.request, Err(error.clone()));
                Err(error)
            }
        };
        let resumable = resumes(&end);
        let cancelled = matches!(end, Ok(StopReason::Cancelled));
        let mut started = Vec::new();
        let mut leftovers: Vec<Leftover> = self.next.into_iter().collect();
        for steer in self.steers {
            let untaken = match queue {
                Some(queue) if !steer.consumed => Some(withdraw(queue, steer.item)),
                _ => None,
            };
            match untaken {
                Some(Some(input)) if resumable => {
                    leftovers.push(Leftover::new(
                        steer.request,
                        steer.identity,
                        input,
                        steer.echo,
                    ));
                }
                // Gone from the queue untaken: the session started it on its own.
                Some(None) if !cancelled => started.push(Leftover {
                    request: steer.request,
                    identity: steer.identity,
                    run: LeftoverRun::Started(steer.item),
                    echo: steer.echo,
                }),
                _ => steer.answer(outbound, &end, &self.identity.id),
            }
        }
        started.extend(leftovers);
        outbound.turn_ended(&end);
        (end, started)
    }
}

/// Takes a steer back from the queue, `None` once something took it.
fn withdraw(queue: &SessionQueue, item: QueueItemId) -> Option<AgentInput> {
    match queue.sender().remove_id(item)? {
        QueueItem::Message { input, .. } => Some(*input),
        QueueItem::Compact { .. } => None,
    }
}

/// Whether a turn that ended so lets what waits behind it run: one the client
/// cancelled, or that failed, does not.
pub(crate) fn resumes(end: &Result<StopReason, AcpError>) -> bool {
    matches!(end, Ok(stop) if *stop != StopReason::Cancelled)
}

/// Starts the next turn with the first prompt the last one never took; the
/// rest steer that turn. `None` when there was none, or the agent is gone.
pub(crate) fn resubmit(
    leftovers: Vec<Leftover>,
    sid: &SessionId,
    outbound: &Outbound,
    queue: &SessionQueue,
) -> Option<OwedPrompt> {
    let mut leftovers = leftovers.into_iter();
    let Leftover {
        request,
        identity,
        run,
        echo,
    } = leftovers.next()?;
    let rest: Vec<_> = leftovers.collect();
    let started = match run {
        LeftoverRun::Started(_) => true,
        LeftoverRun::Waiting(input) if rest.is_empty() => queue.prompt(*input).is_ok(),
        // A steer waits ahead of any prompt, so the steers behind it join
        // the turn it starts only when it waits as one too.
        LeftoverRun::Waiting(input) => queue.steer(*input).is_ok(),
    };
    let mut steers = Vec::new();
    for leftover in rest {
        let item = match leftover.run {
            LeftoverRun::Started(item) => item,
            LeftoverRun::Waiting(input) => match queue.steer(*input) {
                Ok(item) => item,
                Err(_) => {
                    outbound.reply(leftover.request, Err(session_ended()));
                    continue;
                }
            },
        };
        steers.push(Steer {
            request: leftover.request,
            identity: leftover.identity,
            item,
            consumed: false,
            echo: leftover.echo,
        });
    }
    let owed = OwedPrompt {
        steers,
        ..OwedPrompt::new(request, identity, echo)
    };
    if started {
        outbound.turn_started(sid, &owed.request, &owed.identity.id);
        return Some(owed);
    }
    owed.abandon(outbound, queue, TurnEnd::Failed(session_ended()));
    None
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
    use agent_client_protocol_schema::v1::ErrorCode;
    use test_case::test_case;

    use super::*;

    const CLIENT_PROMPT_ID: &str = "client-prompt-1";
    const MESSAGE_ID: &str = "CUhBfhm2csHNXtpwnyEjF";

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
            None => assert!(directive.identity.id.parse::<CaudraId>().is_ok()),
        }
    }

    #[test_case(json!({}), Ok(None) ; "none_given")]
    #[test_case(json!({META_NAMESPACE: {META_MESSAGE_ID: MESSAGE_ID}}), Ok(Some(MESSAGE_ID)) ; "an_id_given")]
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
