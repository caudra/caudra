use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use async_lock::{Mutex as AsyncMutex, MutexGuardArc};
use caudra_storage::id::RequestId;

use crate::types::{Answerer, QuestionEvent};
use crate::{AgentEvent, EventSender};

/// All controllers and agents in a session share the pending request map.
/// Clones serialize asks on the same lane; a child agent gets a fresh lane.
#[derive(Clone, Default)]
pub struct AnswerBroker {
    pending: Arc<Mutex<Requests>>,
    lane: Arc<AsyncMutex<()>>,
}

#[derive(Default)]
struct Requests {
    pending: HashMap<String, Pending>,
    closed: bool,
}

struct Pending {
    sender: flume::Sender<String>,
    events: EventSender,
}

pub struct PendingAnswer {
    broker: AnswerBroker,
    request_id: String,
    receiver: flume::Receiver<String>,
    _lane: Option<MutexGuardArc<()>>,
}

impl AnswerBroker {
    pub fn fork(&self) -> Self {
        Self {
            pending: Arc::clone(&self.pending),
            lane: Arc::default(),
        }
    }

    pub async fn ask(&self, events: &EventSender, question: QuestionEvent) -> PendingAnswer {
        self.request(events, |request_id| {
            AgentEvent::Question(Box::new(QuestionEvent {
                request_id,
                ..question
            }))
        })
        .await
    }

    pub async fn request(
        &self,
        events: &EventSender,
        event: impl FnOnce(String) -> AgentEvent,
    ) -> PendingAnswer {
        let lane = self.lane.lock_arc().await;
        let mut answer = self.register(events, event);
        answer._lane = Some(lane);
        answer
    }

    /// Register before publishing, under the same lock an answer must take.
    pub fn register(
        &self,
        events: &EventSender,
        event: impl FnOnce(String) -> AgentEvent,
    ) -> PendingAnswer {
        let request_id = RequestId::generate().to_string();
        let (sender, receiver) = flume::bounded(1);
        let mut pending = self.lock();
        if !pending.closed {
            pending.pending.insert(
                request_id.clone(),
                Pending {
                    sender,
                    events: events.clone(),
                },
            );
            events.try_send(event(request_id.clone()));
        }
        PendingAnswer {
            broker: self.clone(),
            request_id,
            receiver,
            _lane: None,
        }
    }

    pub fn answer(&self, request_id: &str, payload: String) -> bool {
        self.answer_as(request_id, payload, Answerer::User)
    }

    /// Unknown, withdrawn, and already answered requests all return false.
    pub fn answer_as(&self, request_id: &str, payload: String, by: Answerer) -> bool {
        let mut pending = self.lock();
        let Some(answer) = pending.pending.remove(request_id) else {
            return false;
        };
        answer.events.try_send(AgentEvent::QuestionResolved {
            request_id: request_id.to_owned(),
            by,
        });
        answer.sender.try_send(payload).is_ok()
    }

    pub fn is_pending(&self, request_id: &str) -> bool {
        self.lock().pending.contains_key(request_id)
    }

    pub fn has_pending(&self) -> bool {
        !self.lock().pending.is_empty()
    }

    pub fn is_open(&self) -> bool {
        !self.lock().closed
    }

    /// Ends the session's answer transport, not an individual controller's attachment.
    pub fn close(&self) {
        let mut requests = self.lock();
        requests.closed = true;
        Self::close_pending(&mut requests);
    }

    /// Closes every question waiting for an answer, as a stop does, and keeps taking new ones.
    pub fn withdraw_pending(&self) {
        Self::close_pending(&mut self.lock());
    }

    fn close_pending(requests: &mut Requests) {
        for (request_id, pending) in requests.pending.drain() {
            pending
                .events
                .try_send(AgentEvent::QuestionClosed { request_id });
        }
    }

    fn lock(&self) -> MutexGuard<'_, Requests> {
        self.pending
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }
}

impl PendingAnswer {
    pub fn request_id(&self) -> &str {
        &self.request_id
    }

    pub async fn recv_async(&self) -> Result<String, flume::RecvError> {
        self.receiver.recv_async().await
    }

    pub fn try_recv(&self) -> Result<String, flume::TryRecvError> {
        self.receiver.try_recv()
    }

    pub fn answer_as(&self, payload: String, by: Answerer) -> bool {
        self.broker.answer_as(&self.request_id, payload, by)
    }
}

impl Drop for PendingAnswer {
    fn drop(&mut self) {
        if let Some(pending) = self.broker.lock().pending.remove(&self.request_id) {
            pending.events.try_send(AgentEvent::QuestionClosed {
                request_id: self.request_id.clone(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Barrier;
    use std::thread;

    use test_case::test_case;

    use super::{AnswerBroker, Answerer, EventSender, QuestionEvent};
    use crate::AgentEvent;

    const FIRST: &str = "first";
    const SECOND: &str = "second";
    const CONTROLLER: &str = "remote test controller";
    const RUN: u64 = 7;

    #[test]
    fn two_controllers_deliver_one_answer_and_one_resolution() {
        let broker = AnswerBroker::default();
        let (tx, events) = flume::unbounded();
        let request =
            smol::block_on(broker.ask(&EventSender::new(tx, RUN), QuestionEvent::default()));
        let barrier = Barrier::new(2);
        let winners = thread::scope(|scope| {
            let first = scope.spawn(|| {
                barrier.wait();
                broker.answer(request.request_id(), FIRST.into())
            });
            let second = scope.spawn(|| {
                barrier.wait();
                broker.answer_as(
                    request.request_id(),
                    SECOND.into(),
                    Answerer::Controller {
                        label: CONTROLLER.into(),
                    },
                )
            });
            (first.join().unwrap(), second.join().unwrap())
        });
        assert_ne!(winners.0, winners.1);
        assert_eq!(
            smol::block_on(request.recv_async()).unwrap(),
            if winners.0 { FIRST } else { SECOND }
        );
        assert!(!broker.answer(request.request_id(), FIRST.into()));
        let resolutions: Vec<_> = events
            .drain()
            .filter_map(|envelope| match envelope.event {
                AgentEvent::QuestionResolved { request_id, by } => Some((request_id, by)),
                _ => None,
            })
            .collect();
        assert_eq!(
            resolutions,
            [(
                request.request_id().to_owned(),
                if winners.0 {
                    Answerer::User
                } else {
                    Answerer::Controller {
                        label: CONTROLLER.into(),
                    }
                }
            )]
        );
        drop(request);
        assert!(events.is_empty());
    }

    #[test_case(false; "same_agent")]
    #[test_case(true; "child_agent")]
    fn a_session_controller_answers_either_lane_by_id(child: bool) {
        let broker = AnswerBroker::default();
        let lane = if child { broker.fork() } else { broker.clone() };
        let (tx, events) = flume::unbounded();
        let request =
            smol::block_on(lane.ask(&EventSender::new(tx, RUN), QuestionEvent::default()));
        let AgentEvent::Question(question) = events.recv().unwrap().event else {
            panic!("the request publishes its id before it waits");
        };
        assert_eq!(question.request_id, request.request_id());
        assert!(broker.answer(&question.request_id, FIRST.into()));
        assert_eq!(smol::block_on(request.recv_async()).unwrap(), FIRST);
    }

    #[test]
    fn closing_the_session_withdraws_all_lanes_and_refuses_new_requests() {
        let broker = AnswerBroker::default();
        let (tx, events) = flume::unbounded();
        let sender = EventSender::new(tx, RUN);
        let main = smol::block_on(broker.ask(&sender, QuestionEvent::default()));
        let child = smol::block_on(broker.fork().ask(&sender, QuestionEvent::default()));
        events.drain().for_each(drop);

        broker.close();
        broker.close();

        assert!(!broker.is_open());
        for request in [&main, &child] {
            assert!(smol::block_on(request.recv_async()).is_err());
            assert!(!broker.answer(request.request_id(), FIRST.into()));
        }
        assert_eq!(
            events
                .drain()
                .filter(|event| matches!(event.event, AgentEvent::QuestionClosed { .. }))
                .count(),
            2
        );
        drop(main);
        drop(child);
        let refused = smol::block_on(broker.ask(&sender, QuestionEvent::default()));
        assert!(smol::block_on(refused.recv_async()).is_err());
        assert!(events.is_empty());
    }

    #[test]
    fn detaching_one_controller_does_not_close_the_session() {
        let broker = AnswerBroker::default();
        let controller = broker.clone();
        let (tx, _events) = flume::unbounded();
        let request =
            smol::block_on(broker.ask(&EventSender::new(tx, RUN), QuestionEvent::default()));
        drop(controller);
        assert!(broker.answer(request.request_id(), FIRST.into()));
        assert_eq!(request.try_recv().unwrap(), FIRST);
    }

    #[test]
    fn withdrawing_a_request_rejects_late_answers_without_resolving_a_new_one() {
        let broker = AnswerBroker::default();
        let (tx, events) = flume::unbounded();
        let sender = EventSender::new(tx, RUN);
        let first = smol::block_on(broker.ask(&sender, QuestionEvent::default()));
        let id = first.request_id().to_owned();
        drop(first);
        let second = smol::block_on(broker.ask(&sender, QuestionEvent::default()));
        assert_ne!(id, second.request_id());
        assert!(!broker.answer(&id, FIRST.into()));
        assert!(broker.is_pending(second.request_id()));
        assert_eq!(events.drain().filter(|event| matches!(&event.event, AgentEvent::QuestionClosed { request_id } if request_id == &id)).count(), 1);
    }
}
