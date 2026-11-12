use std::pin::Pin;
use std::sync::Arc;

use caudra_agent::session::control::{
    ControlError, ControlReply, SessionCommand, SessionControl, SessionRequest,
};
use caudra_agent::types::Answerer;
use flume::TryRecvError;

use super::App;

/// What an answer the tab waited on does to it once it came.
pub(crate) type AnswerLanding = Box<dyn FnOnce(&mut App) + Send>;

/// An answer the tab has yet to have, resolving to what it does to the tab.
pub(crate) type AnswerFuture = Pin<Box<dyn Future<Output = AnswerLanding> + Send>>;

/// An answer the tab asked of the session's runtime `asked` and has yet to have.
pub(super) struct PendingAnswer {
    asked: Arc<dyn SessionControl>,
    answer: AnswerFuture,
}

impl App {
    /// Asks the session's runtime through `request` and lands its answer on the tab through
    /// `land`: at once when the runtime answered before this returns, else once the loop has
    /// it, without the loop waiting for it. With no runtime, `land` hears it closed.
    pub(super) fn ask_runtime_then<T: Send + 'static, R: Into<SessionRequest>>(
        &mut self,
        request: impl FnOnce(ControlReply<T>) -> R,
        land: impl FnOnce(&mut App, Result<T, ControlError>) + Send + 'static,
    ) {
        let Some(runtime) = self.session_runtime.clone() else {
            return land(self, Err(ControlError::Closed));
        };
        let (reply, answer) = ControlReply::channel();
        if let Err(error) = runtime.request(request(reply).into()) {
            return land(self, Err(error));
        }
        match answer.try_recv() {
            Ok(answered) => land(self, answered),
            Err(TryRecvError::Disconnected) => land(self, Err(ControlError::Closed)),
            Err(TryRecvError::Empty) => self.pending_answers.push(PendingAnswer {
                asked: runtime,
                answer: Box::pin(async move {
                    let answered = answer
                        .recv_async()
                        .await
                        .unwrap_or(Err(ControlError::Closed));
                    Box::new(move |app: &mut App| land(app, answered)) as AnswerLanding
                }),
            }),
        }
    }

    /// Answers the question `request_id` names with `payload`: in place when the tab shares the
    /// session's answers, else through its runtime. `answered` hears whether the question was
    /// still open.
    pub(super) fn answer_question(
        &mut self,
        request_id: &str,
        payload: String,
        answered: impl FnOnce(&mut App, bool) + Send + 'static,
    ) {
        match &self.answers {
            Some(answers) => {
                let open = answers.answer(request_id, payload);
                answered(self, open);
            }
            None => {
                let request_id = request_id.to_owned();
                self.ask_runtime_then(
                    |reply| SessionCommand::Answer {
                        request_id,
                        payload,
                        by: Answerer::User,
                        reply,
                    },
                    move |app, open| answered(app, open.unwrap_or(false)),
                );
            }
        }
    }

    /// Lands every answer the tab waits on once it came, as the event loop does.
    #[cfg(test)]
    pub(crate) async fn land_answers(&mut self) {
        for landing in self.take_pending_answers() {
            (landing.await)(self);
        }
    }

    /// The answers the tab waits on from the runtime it runs now. Those another runtime owes
    /// land nowhere.
    pub(crate) fn take_pending_answers(&mut self) -> Vec<AnswerFuture> {
        let current = self.session_runtime.as_ref();
        self.pending_answers
            .drain(..)
            .filter(|pending| current.is_some_and(|runtime| Arc::ptr_eq(runtime, &pending.asked)))
            .map(|pending| pending.answer)
            .collect()
    }
}
