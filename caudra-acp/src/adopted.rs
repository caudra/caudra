use std::collections::HashMap;
use std::mem;
use std::sync::{Arc, Mutex};

use agent_client_protocol_schema::v1::{
    AgentResponse, Error as AcpError, Meta, PromptRequest, StopReason,
};
use caudra_agent::session::control::{
    CancelOutcome, CancelTarget, ControlError, ControlReply, Controller, QueueAdmission,
    QueueOutcome, QueuePrompt, QueueRefusal, QueueRequest, SessionCommand, SessionControl,
};
use caudra_agent::types::CompactOutcome;
use caudra_agent::{AgentInput, PromptAdmission};
use caudra_storage::id::CaudraId;
use flume::Receiver;
use serde_json::json;
use tracing::warn;

use crate::dispatch::ext_response;
use crate::errors::{PROMPT_ACTIVE, control_error, invalid_request, invalid_target, session_ended};
use crate::locked;
use crate::outbound::{Caller, ConnectionId, Outbound};
use crate::session::{SessionState, Submission};
use crate::translate::{META_NAMESPACE, TurnSpend};
use crate::turn::{Delivery, OwedPrompt, PromptDirective, PromptIdentity, TurnEnd};

const DUPLICATE_MESSAGE: &str = "a prompt with this message id is already pending";
const ADMISSION_REFUSED: &str = "the session did not accept the prompt";

pub(crate) type SharedTurns = Arc<Mutex<Turns>>;

#[derive(Default)]
pub(crate) struct Turns {
    controllers: HashMap<ConnectionId, Controller>,
    prompts: Vec<Prompt>,
    boundary: Option<u64>,
}

struct Prompt {
    group: CaudraId,
    caller: Caller,
    identity: PromptIdentity,
    controller: Controller,
    skips: Option<ConnectionId>,
    run: Option<u64>,
    compact: bool,
    admission_sequence: Option<u64>,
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

    pub(crate) fn active(&self) -> bool {
        self.prompts.iter().any(|prompt| prompt.run.is_some())
    }

    pub(crate) fn owes(&self, caller: &Caller) -> bool {
        self.prompts.iter().any(|prompt| &prompt.caller == caller)
    }

    pub(crate) fn meta(&self) -> Option<Meta> {
        self.prompts
            .iter()
            .find(|prompt| prompt.run.is_some())
            .map(Prompt::meta)
    }

    pub(crate) fn admitted(
        &mut self,
        group: CaudraId,
        run: u64,
    ) -> Option<(Caller, String, Option<ConnectionId>, Meta)> {
        let prompt = self
            .prompts
            .iter_mut()
            .find(|prompt| prompt.group == group)?;
        prompt.run = Some(run);
        Some((
            prompt.caller.clone(),
            prompt.identity.id.clone(),
            prompt.skips,
            prompt.meta(),
        ))
    }

    pub(crate) fn finish(&mut self, outbound: &Outbound, end: TurnEnd) {
        let (result, mut spend) = match end {
            TurnEnd::Stopped { stop, spend } => (Ok(stop), Some(spend)),
            TurnEnd::Failed(error) => (Err(error), None),
        };
        for prompt in self
            .prompts
            .extract_if(.., |prompt| prompt.run.is_some() && !prompt.compact)
        {
            let response = result.clone().map(|stop| {
                AgentResponse::PromptResponse(
                    spend
                        .take()
                        .unwrap_or_default()
                        .into_response(stop, &prompt.identity),
                )
            });
            outbound.reply(prompt.caller, response);
        }
        outbound.turn_ended(&result);
    }

    pub(crate) fn compact_finished(
        &mut self,
        message_id: CaudraId,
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
        let prompt = self.prompts.remove(index);
        let result = match outcome {
            CompactOutcome::Done => Ok(StopReason::EndTurn),
            CompactOutcome::Cancelled => Ok(StopReason::Cancelled),
            CompactOutcome::Failed { reason } => Err(control_error(ControlError::Failed(reason))),
        };
        outbound.reply(
            prompt.caller,
            result.map(|stop| {
                AgentResponse::PromptResponse(
                    TurnSpend::default().into_response(stop, &prompt.identity),
                )
            }),
        );
    }

    pub(crate) fn close(&mut self, outbound: &Outbound, error: AcpError) {
        for prompt in self.prompts.drain(..) {
            outbound.reply(prompt.caller, Err(error.clone()));
        }
    }

    pub(crate) fn boundary(&mut self, sequence: u64, outbound: &Outbound) {
        self.boundary = Some(sequence);
        for prompt in self.prompts.extract_if(.., |prompt| {
            prompt
                .admission_sequence
                .is_some_and(|admitted| admitted < sequence)
        }) {
            outbound.reply(prompt.caller, Err(session_ended()));
        }
    }

    pub(crate) fn withdrawn(
        &mut self,
        removed: impl IntoIterator<Item = CaudraId>,
        outbound: &Outbound,
    ) {
        for message_id in removed {
            let Some(index) = self
                .prompts
                .iter()
                .position(|prompt| prompt.run.is_none() && prompt.group == message_id)
            else {
                continue;
            };
            let prompt = self.prompts.remove(index);
            let response =
                TurnSpend::default().into_response(StopReason::Cancelled, &prompt.identity);
            outbound.reply(prompt.caller, Ok(AgentResponse::PromptResponse(response)));
        }
    }

    fn receipt(
        &mut self,
        group: CaudraId,
        outcome: Result<QueueAdmission, AcpError>,
        outbound: &Outbound,
    ) {
        let result = match outcome {
            Ok(QueueAdmission {
                outcome:
                    QueueOutcome::Queued(_)
                    | QueueOutcome::Steered(_)
                    | QueueOutcome::Started { .. }
                    | QueueOutcome::Replaced { .. },
                sequence,
            }) => {
                if let Some(prompt) = self.prompts.iter_mut().find(|prompt| prompt.group == group) {
                    prompt.admission_sequence = Some(sequence);
                }
                if self.boundary.is_none_or(|boundary| sequence >= boundary) {
                    return;
                }
                Err(session_ended())
            }
            Ok(QueueAdmission {
                outcome: QueueOutcome::Refused(reason),
                ..
            }) => Err(refused(reason)),
            Err(error) => Err(error),
        };
        if let Some(index) = self.prompts.iter().position(|prompt| prompt.group == group) {
            let prompt = self.prompts.remove(index);
            outbound.reply(prompt.caller, result);
        }
    }
}

impl Prompt {
    fn meta(&self) -> Meta {
        let mut meta = self.identity.update_meta();
        if let Some(caudra) = meta
            .get_mut(META_NAMESPACE)
            .and_then(|value| value.as_object_mut())
        {
            caudra.insert(
                "controller".into(),
                json!({"id": self.controller.id, "label": self.controller.label}),
            );
            caudra.insert("runId".into(), json!(self.run));
        }
        meta
    }
}

fn refused(reason: QueueRefusal) -> AcpError {
    let detail = match reason {
        QueueRefusal::PlanChoice => "a plan choice is pending",
        QueueRefusal::Closed => "the queue is closed",
        QueueRefusal::Held => "the prompt is held",
        QueueRefusal::Busy => return invalid_request(PROMPT_ACTIVE),
        QueueRefusal::AdmissionBlocked(detail) => return invalid_request(&detail),
    };
    invalid_request(&format!("{ADMISSION_REFUSED}: {detail}"))
}

pub(crate) fn cancel(
    state: &SessionState,
    turns: &SharedTurns,
    connection: ConnectionId,
    run_id: Option<u64>,
    caller: Option<Caller>,
) {
    if run_id.is_none() {
        withdraw_retry(state, connection);
    }
    let controller = run_id
        .is_none()
        .then(|| {
            locked(turns)
                .controllers
                .get(&connection)
                .map(|controller| controller.id)
        })
        .flatten();
    let withdrawal = controller.map(|controller| {
        state.owner.command(move |reply| {
            SessionCommand::Queue(QueueRequest::WithdrawController { controller, reply })
        })
    });
    let target = run_id.map_or(CancelTarget::Current, CancelTarget::Run);
    let cancellation = state
        .owner
        .command(move |reply| SessionCommand::CancelRun { target, reply });
    let turns = Arc::clone(turns);
    let outbound = state.outbound.clone();
    state.owner.dispatch(async move {
        let result = async {
            if let Some(withdrawal) = withdrawal {
                let withdrawn = withdrawal.await?;
                locked(&turns).withdrawn(
                    withdrawn.removed.iter().filter_map(|item| item.message_id),
                    &outbound,
                );
            }
            cancellation.await
        }
        .await;
        reply_cancel(&outbound, caller, result.map_err(control_error));
    });
}

pub(crate) fn detach(state: &SessionState, turns: &SharedTurns, connection: ConnectionId) {
    withdraw_retry(state, connection);
    let Some(controller) = locked(turns).controllers.remove(&connection) else {
        return;
    };
    let withdrawal = state.owner.command(move |reply| {
        SessionCommand::Queue(QueueRequest::WithdrawController {
            controller: controller.id,
            reply,
        })
    });
    let turns = Arc::clone(turns);
    let outbound = state.outbound.clone();
    state.owner.dispatch(async move {
        match withdrawal.await {
            Ok(withdrawn) => locked(&turns).withdrawn(
                withdrawn.removed.iter().filter_map(|item| item.message_id),
                &outbound,
            ),
            Err(error) => {
                warn!(%connection, %error, "detached controller prompts could not be withdrawn")
            }
        }
    });
}

fn withdraw_retry(state: &SessionState, connection: ConnectionId) {
    let mut pending = locked(&state.pending);
    if pending
        .prompt
        .as_ref()
        .is_some_and(|owed| owed.request.connection == connection)
        && let Some(owed) = pending.prompt.take()
    {
        owed.detach(&state.outbound, TurnEnd::cancelled());
    }
}

pub(crate) fn withdraw_all(state: &SessionState, turns: &SharedTurns) -> Receiver<()> {
    let controllers = mem::take(&mut locked(turns).controllers);
    let withdrawals: Vec<_> = controllers
        .into_values()
        .map(|controller| {
            state.owner.command(move |reply| {
                SessionCommand::Queue(QueueRequest::WithdrawController {
                    controller: controller.id,
                    reply,
                })
            })
        })
        .collect();
    let turns = Arc::clone(turns);
    let outbound = state.outbound.clone();
    let (done, completed) = flume::bounded(1);
    state.owner.dispatch(async move {
        for withdrawal in withdrawals {
            match withdrawal.await {
                Ok(withdrawn) => locked(&turns).withdrawn(
                    withdrawn.removed.iter().filter_map(|item| item.message_id),
                    &outbound,
                ),
                Err(error) => {
                    warn!(%error, "withdrawn ACP session left controller prompts pending")
                }
            }
        }
        let _ = done.send(());
    });
    completed
}

pub(crate) fn reply_cancel(
    outbound: &Outbound,
    caller: Option<Caller>,
    result: Result<CancelOutcome, AcpError>,
) {
    let Some(caller) = caller else {
        if let Err(error) = result {
            warn!(message = %error.message, "session cancellation was refused");
        }
        return;
    };
    outbound.reply(
        caller,
        result.and_then(|outcome| {
            let detail = match outcome {
                CancelOutcome::Cancelled { run_id } => {
                    json!({"status": "cancelled", "runId": run_id})
                }
                CancelOutcome::Stale { current } => {
                    json!({"status": "stale", "currentRunId": current})
                }
                CancelOutcome::NotIssued => json!({"status": "notIssued"}),
                CancelOutcome::Idle => json!({"status": "idle"}),
            };
            ext_response(&json!({"_meta": {META_NAMESPACE: {"cancel": detail}}}))
        }),
    );
}

pub(crate) fn prompt(
    state: &SessionState,
    turns: &SharedTurns,
    caller: Caller,
    request: &PromptRequest,
) -> Result<(), AcpError> {
    if locked(&state.pending).prompt.is_some() {
        return Err(invalid_request(PROMPT_ACTIVE));
    }
    let directive = PromptDirective::of(request.meta.as_ref())?;
    let group = directive.message.unwrap_or_else(CaudraId::generate);
    let submission = state.submission(&request.prompt, Some(group))?;
    let controller = {
        let mut pending = locked(turns);
        if pending.prompts.iter().any(|prompt| prompt.group == group) {
            return Err(invalid_target(DUPLICATE_MESSAGE));
        }
        let controller = pending.controller(caller.connection, &state.outbound);
        let skips = directive.delivery.echo_skips(caller.connection);
        pending.prompts.push(Prompt {
            group,
            caller,
            identity: directive.identity,
            controller: controller.clone(),
            skips,
            run: None,
            compact: matches!(submission, Submission::Compact),
            admission_sequence: None,
        });
        controller
    };
    let Submission::Turn(input) = submission else {
        let compacting = state.owner.command(move |reply| {
            SessionCommand::Queue(QueueRequest::Compact {
                message_id: group,
                controller,
                reply,
            })
        });
        let outbound = state.outbound.clone();
        let turns = Arc::clone(turns);
        state.owner.dispatch(async move {
            let outcome = compacting.await.map_err(control_error);
            locked(&turns).receipt(group, outcome, &outbound);
        });
        return Ok(());
    };
    let admission = match directive.delivery {
        Delivery::Start | Delivery::Queue => PromptAdmission::Queue,
        Delivery::Steer => PromptAdmission::Steer,
        Delivery::Interrupt => PromptAdmission::Interrupt,
    };
    let submitting = state.owner.command(move |reply| {
        SessionCommand::Queue(QueueRequest::Submit {
            prompt: QueuePrompt::Prepared(input),
            admission,
            controller: Some(controller),
            reply,
        })
    });
    let turns = Arc::clone(turns);
    let outbound = state.outbound.clone();
    state.owner.dispatch(async move {
        let outcome = submitting.await.map_err(control_error);
        locked(&turns).receipt(group, outcome, &outbound);
    });
    Ok(())
}

pub(crate) fn submit_retry(
    turns: &SharedTurns,
    control: Arc<dyn SessionControl>,
    outbound: Outbound,
    mut input: AgentInput,
    owed: OwedPrompt,
) {
    let group = input.message_id.unwrap_or_else(CaudraId::generate);
    input.message_id = Some(group);
    let controller = {
        let mut pending = locked(turns);
        let controller = pending.controller(owed.request.connection, &outbound);
        pending.prompts.push(Prompt {
            group,
            caller: owed.request,
            identity: owed.identity,
            controller: controller.clone(),
            skips: owed.echo.skips,
            run: None,
            compact: false,
            admission_sequence: None,
        });
        controller
    };
    let (reply, response) = ControlReply::channel();
    let sent = control.request(
        SessionCommand::Queue(QueueRequest::Submit {
            prompt: QueuePrompt::Prepared(Box::new(input)),
            admission: PromptAdmission::Queue,
            controller: Some(controller),
            reply,
        })
        .into(),
    );
    let turns = Arc::clone(turns);
    smol::spawn(async move {
        let result = match sent {
            Ok(()) => response
                .recv_async()
                .await
                .unwrap_or(Err(ControlError::Closed)),
            Err(error) => Err(error),
        };
        locked(&turns).receipt(group, result.map_err(control_error), &outbound);
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use agent_client_protocol_schema::v1::RequestId;
    use caudra_agent::session::control::{
        QueueAdmission, QueueListing, QueuePrompt, QueueReceipt, QueueRemoval, QueueWithdrawal,
        SessionRequest,
    };
    use caudra_agent::types::CompactOutcome;
    use caudra_agent::{AgentEvent, Envelope, History, Message, QueueItemId};
    use serde_json::Value;
    use test_case::test_case;

    use super::{
        CancelOutcome, CancelTarget, ControlError, Controller, QueueOutcome, QueueRequest,
        SessionCommand, locked,
    };
    use crate::commands::COMPACT_COMMAND;
    use crate::dispatch::{SESSION_CANCEL, SESSION_CANCEL_FENCED};
    use crate::errors::SESSION_ENDED;
    use crate::outbound::{BOUNDARY_METHOD, ConnectionId};
    use crate::owner::Owner;
    use crate::prompt_queue::QUEUE_REMOVE;
    use crate::rename::SESSION_RENAME;
    use crate::rewind::SESSION_REWIND;
    use crate::server::{Hosting, Incoming};
    use crate::tasks::TASK_GUIDE;
    use crate::test_support::{
        FRAME_TIMEOUT, PROMPT_ID, SECOND_PROMPT_ID, TestServer, control_request, no_server,
    };
    use caudra_storage::id::CaudraId;
    use flume::Receiver;
    use serde_json::json;

    const PROMPT: &str = "keep this prompt";
    const CANCEL_ID: i64 = 81;
    const RUN: u64 = 7;
    const NEXT_RUN: u64 = 8;
    const TITLE_ID: i64 = 82;
    const REWIND_ID: i64 = 83;
    const GUIDE_ID: i64 = 84;
    const TASK: &str = "task-7";
    const EDITED: &str = "the owner edited this prompt";
    const QUEUE_REVISION: u64 = 17;
    const COMPACT_ID: i64 = 85;
    const COMPACT_FAILED: &str = "compaction provider failed";
    const END_TURN: &str = "end_turn";
    const CANCELLED: &str = "cancelled";

    #[test]
    fn a_delayed_pre_boundary_admission_receipt_cannot_revive_the_owed_prompt() {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        let pump = test.session_mut().event_pump(no_server(), None);
        test.server.handle_message(
            json!({"id": PROMPT_ID, "method": "session/prompt", "params": {
                "sessionId": test.sid, "prompt": [{"type": "text", "text": PROMPT}]
            }}),
        );
        let SessionRequest::Command(SessionCommand::Queue(QueueRequest::Submit { reply, .. })) =
            control_request(&requests)
        else {
            panic!("expected owner prompt admission");
        };
        let events = test.session().owner.events().clone();
        let admission = events.with_sequence(|sequence| QueueAdmission {
            sequence,
            outcome: QueueOutcome::Queued(QueueReceipt {
                id: QueueItemId::new(),
                position: 1,
            }),
        });
        events.reset(events.snapshot().session_id, RUN, QUEUE_REVISION);
        pump.spawn();
        assert_eq!(test.awaited_message()["method"], BOUNDARY_METHOD);
        reply.send(Ok(admission));
        let result = response(&mut test, PROMPT_ID);
        assert_eq!(result["error"]["message"], SESSION_ENDED);
        let Owner::Adopted { turns, .. } = &test.session().owner else {
            unreachable!()
        };
        assert!(locked(turns).prompts.is_empty());
    }

    fn accepted_compact(
        test: &mut TestServer,
        requests: &Receiver<SessionRequest>,
    ) -> (Controller, QueueItemId, CaudraId) {
        let message_id = CaudraId::generate();
        test.server.handle_message(json!({"id": COMPACT_ID, "method": "session/prompt", "params": {
            "sessionId": test.sid, "prompt": [{"type": "text", "text": format!("/{COMPACT_COMMAND}")}],
            "_meta": {"caudra": {"messageId": message_id}}
        }}));
        let SessionRequest::Command(SessionCommand::Queue(QueueRequest::Compact {
            message_id: actual,
            controller,
            reply,
        })) = control_request(requests)
        else {
            panic!("expected identified compact admission");
        };
        assert_eq!(actual, message_id);
        let id = QueueItemId::new();
        test.session().owner.events().with_sequence(|sequence| {
            reply.send(Ok(QueueAdmission {
                outcome: QueueOutcome::Queued(QueueReceipt { id, position: 0 }),
                sequence,
            }))
        });
        settled(test);
        assert!(test.frames.drain().next().is_none());
        (controller, id, message_id)
    }

    fn publish(test: &TestServer, event: AgentEvent) {
        test.session()
            .owner
            .events()
            .publish(Envelope {
                event,
                run_id: RUN,
                subagent: None,
                workflow: None,
                task: None,
            })
            .unwrap();
    }

    fn response(test: &mut TestServer, id: i64) -> Value {
        loop {
            let frame = test.awaited_message();
            if frame["id"] == id {
                return frame;
            }
        }
    }

    #[test_case(false; "compact_finishes_first")]
    #[test_case(true; "prompt_finishes_first")]
    fn compact_and_prompt_sharing_a_run_settle_only_on_their_own_completion(prompt_first: bool) {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        let (_, compact_id, compact_message) = accepted_compact(&mut test, &requests);
        let (_, prompt_id, prompt_message) =
            accepted_prompt(&mut test, &requests, ConnectionId::TEST, PROMPT_ID, false);
        test.session_mut().start_pump(no_server(), None);
        publish(
            &test,
            AgentEvent::QueueItemConsumed {
                id: prompt_id,
                message_id: Some(prompt_message),
                text: PROMPT.into(),
                images: Vec::new(),
            },
        );
        publish(
            &test,
            AgentEvent::QueueCompactStarted {
                id: compact_id,
                message_id: compact_message,
            },
        );
        let done = AgentEvent::Done {
            usage: Default::default(),
            num_turns: 1,
            reason: caudra_agent::DoneReason::EndTurn,
        };
        let completed = AgentEvent::QueueCompactFinished {
            id: compact_id,
            message_id: compact_message,
            outcome: CompactOutcome::Done,
        };
        let (first, first_id, second, second_id, remaining) = if prompt_first {
            (done, PROMPT_ID, completed, COMPACT_ID, compact_message)
        } else {
            (completed, COMPACT_ID, done, PROMPT_ID, prompt_message)
        };
        publish(&test, first);
        assert_eq!(
            response(&mut test, first_id)["result"]["stopReason"],
            END_TURN
        );
        let Owner::Adopted { turns, .. } = &test.session().owner else {
            unreachable!()
        };
        assert_eq!(
            locked(turns)
                .prompts
                .iter()
                .map(|prompt| prompt.group)
                .collect::<Vec<_>>(),
            vec![remaining]
        );
        publish(&test, second);
        assert_eq!(
            response(&mut test, second_id)["result"]["stopReason"],
            END_TURN
        );
        let Owner::Adopted { turns, .. } = &test.session().owner else {
            unreachable!()
        };
        assert!(locked(turns).prompts.is_empty());
    }

    #[test_case(CompactOutcome::Failed { reason: COMPACT_FAILED.into() }; "failed")]
    #[test_case(CompactOutcome::Cancelled; "cancelled")]
    fn compact_completion_preserves_failure_and_cancellation(outcome: CompactOutcome) {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        let (_, id, message_id) = accepted_compact(&mut test, &requests);
        test.session_mut().start_pump(no_server(), None);
        publish(&test, AgentEvent::QueueCompactStarted { id, message_id });
        publish(
            &test,
            AgentEvent::QueueCompactFinished {
                id,
                message_id,
                outcome: outcome.clone(),
            },
        );
        let result = response(&mut test, COMPACT_ID);
        match outcome {
            CompactOutcome::Failed { reason } => assert!(
                result["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains(&reason)
            ),
            CompactOutcome::Cancelled => assert_eq!(result["result"]["stopReason"], CANCELLED),
            CompactOutcome::Done => unreachable!(),
        }
    }

    #[test_case(false; "cancel")]
    #[test_case(true; "detach")]
    fn compact_can_be_withdrawn_before_claim_without_blocking_owner_operations(detach: bool) {
        let mut test = TestServer::with_session();
        test.server.hosting = Hosting::Shared { budget: usize::MAX };
        let requests = test.adopt_session_control();
        let (controller, id, message_id) = accepted_compact(&mut test, &requests);
        if detach {
            assert!(
                test.server
                    .handle_incoming(Incoming::Disconnected(ConnectionId::TEST))
                    .is_continue()
            );
        } else {
            cancel(&mut test, None);
        }
        let SessionRequest::Command(SessionCommand::Queue(QueueRequest::WithdrawController {
            controller: actual,
            reply,
        })) = control_request(&requests)
        else {
            panic!("expected compact controller withdrawal");
        };
        assert_eq!(actual, controller.id);
        reply.send(Ok(QueueWithdrawal {
            revision: QUEUE_REVISION,
            removed: vec![QueueRemoval {
                id,
                message_id: Some(message_id),
            }],
        }));
        if !detach {
            let SessionRequest::Command(SessionCommand::CancelRun { reply, .. }) =
                control_request(&requests)
            else {
                panic!("expected cancellation after compact withdrawal");
            };
            reply.send(Ok(CancelOutcome::Idle));
            assert_eq!(
                response(&mut test, COMPACT_ID)["result"]["stopReason"],
                "cancelled"
            );
            assert!(response(&mut test, CANCEL_ID).get("error").is_none());
        }
        settled(&test);
        let Owner::Adopted { turns, .. } = &test.session().owner else {
            unreachable!()
        };
        assert!(locked(turns).prompts.is_empty());
    }

    #[test]
    fn removing_an_adopted_queue_item_resolves_its_owed_prompt() {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        let (_, item, message_id) =
            accepted_prompt(&mut test, &requests, ConnectionId::TEST, PROMPT_ID, false);
        test.server.handle_message(json!({"id": CANCEL_ID, "method": QUEUE_REMOVE, "params": {"sessionId": test.sid, "id": item, "expectedRevision": QUEUE_REVISION}}));
        let SessionRequest::Command(SessionCommand::Queue(QueueRequest::Remove {
            id,
            expected_revision,
            reply,
        })) = control_request(&requests)
        else {
            panic!("expected queue removal");
        };
        assert_eq!(id, item);
        assert_eq!(expected_revision, Some(QUEUE_REVISION));
        reply.send(Ok(Some(QueueRemoval {
            id: item,
            message_id: Some(message_id),
        })));
        let SessionRequest::Command(SessionCommand::Queue(QueueRequest::List { reply })) =
            control_request(&requests)
        else {
            panic!("expected the current queue view");
        };
        let cancelled = test.awaited_message();
        assert_eq!(cancelled["id"], PROMPT_ID);
        assert_eq!(cancelled["result"]["stopReason"], "cancelled");
        let Owner::Adopted { turns, .. } = &test.session().owner else {
            unreachable!()
        };
        assert!(locked(turns).prompts.is_empty());
        reply.send(Ok(QueueListing {
            revision: QUEUE_REVISION + 1,
            delivery: Default::default(),
            entries: Vec::new(),
        }));
        assert_eq!(test.awaited_message()["params"]["items"], json!([]));
        let result = test.awaited_message();
        assert_eq!(result["id"], CANCEL_ID);
        assert_eq!(result["result"]["outcome"]["status"], "applied");
        assert!(requests.is_empty());
    }

    #[test]
    fn queued_prompt_echo_uses_admitted_history_after_an_owner_edit() {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        let (controller, _, _) =
            accepted_prompt(&mut test, &requests, ConnectionId::TEST, PROMPT_ID, false);
        let Owner::Adopted {
            resources,
            turns,
            events,
            ..
        } = &test.session().owner
        else {
            unreachable!()
        };
        let mut history =
            History::default().with_mirror(Arc::clone(&resources.live.load().history));
        let group = locked(turns).prompts[0].group;
        let events = events.clone();
        history.push_in(Message::user(EDITED.into()), group);
        test.session_mut().start_pump(no_server(), None);
        events
            .publish(Envelope {
                event: AgentEvent::UserExchangeAdmitted { group_id: group },
                run_id: RUN,
                subagent: None,
                workflow: None,
                task: None,
            })
            .unwrap();
        let echo = test.awaited_message();
        assert_eq!(echo["params"]["update"]["content"]["text"], EDITED);
        assert_eq!(echo["params"]["update"]["messageId"], group.to_string());
        assert_eq!(
            echo["params"]["_meta"]["caudra"]["controller"]["id"],
            controller.id.to_string()
        );
    }

    fn settled(test: &TestServer) {
        let (sent, arrived) = flume::bounded(1);
        test.session().owner.dispatch(async move {
            sent.send(()).unwrap();
        });
        arrived.recv_timeout(FRAME_TIMEOUT).unwrap();
    }

    fn accepted_prompt(
        test: &mut TestServer,
        requests: &Receiver<SessionRequest>,
        connection: ConnectionId,
        request: i64,
        immediate: bool,
    ) -> (Controller, QueueItemId, CaudraId) {
        test.server.server.handle_message(connection, json!({"id": request, "method": "session/prompt", "params": {"sessionId": test.sid, "prompt": [{"type": "text", "text": PROMPT}], "_meta": {"caudra": {"delivery": "queue"}}}}));
        let SessionRequest::Command(SessionCommand::Queue(QueueRequest::Submit {
            controller: Some(controller),
            prompt: QueuePrompt::Prepared(input),
            reply,
            ..
        })) = requests.recv_timeout(FRAME_TIMEOUT).unwrap()
        else {
            panic!("expected a queued prompt");
        };
        let id = QueueItemId::new();
        test.session().owner.events().with_sequence(|sequence| {
            reply.send(Ok(QueueAdmission {
                outcome: if immediate {
                    QueueOutcome::Started { id, run_id: RUN }
                } else {
                    QueueOutcome::Queued(QueueReceipt { id, position: 0 })
                },
                sequence,
            }))
        });
        settled(test);
        (controller, id, input.message_id.unwrap())
    }

    fn cancel(test: &mut TestServer, run_id: Option<u64>) {
        test.server.handle_message(json!({"id": CANCEL_ID, "method": SESSION_CANCEL_FENCED, "params": {"sessionId": test.sid, "_meta": {"caudra": {"runId": run_id}}}}));
    }

    #[test]
    fn adopted_commands_and_replies_follow_the_session_operation_order() {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        for (id, method, params) in [
            (
                TITLE_ID,
                SESSION_RENAME,
                json!({"sessionId": test.sid, "title": PROMPT}),
            ),
            (
                REWIND_ID,
                SESSION_REWIND,
                json!({"sessionId": test.sid, "messageId": CaudraId::generate()}),
            ),
            (
                GUIDE_ID,
                TASK_GUIDE,
                json!({"sessionId": test.sid, "taskId": TASK, "message": PROMPT}),
            ),
        ] {
            test.server
                .handle_message(json!({"id": id, "method": method, "params": params}));
        }
        cancel(&mut test, Some(RUN));
        for id in [TITLE_ID, REWIND_ID, GUIDE_ID] {
            let request = control_request(&requests);
            assert!(matches!(
                (&request, id),
                (
                    SessionRequest::Command(SessionCommand::SetTitle { .. }),
                    TITLE_ID
                ) | (
                    SessionRequest::Command(SessionCommand::Rewind { .. }),
                    REWIND_ID
                ) | (
                    SessionRequest::Command(SessionCommand::GuideTask { .. }),
                    GUIDE_ID
                )
            ));
            assert!(requests.is_empty());
            assert!(test.frames.drain().next().is_none());
            request.reject(ControlError::Closed);
            assert_eq!(test.awaited_message()["id"], id);
        }
        let SessionRequest::Command(SessionCommand::CancelRun { target, reply }) =
            control_request(&requests)
        else {
            panic!("expected cancellation after the preceding owner commands");
        };
        assert_eq!(target, CancelTarget::Run(RUN));
        reply.send(Ok(CancelOutcome::Stale { current: None }));
        assert_eq!(test.awaited_message()["id"], CANCEL_ID);
    }

    #[test_case(Some(RUN), CancelOutcome::Stale { current: Some(NEXT_RUN) }, json!({"status": "stale", "currentRunId": NEXT_RUN}); "stale")]
    #[test_case(Some(RUN), CancelOutcome::Stale { current: None }, json!({"status": "stale", "currentRunId": null}); "stale_while_idle")]
    #[test_case(None, CancelOutcome::Idle, json!({"status": "idle"}); "idle")]
    #[test_case(Some(NEXT_RUN), CancelOutcome::NotIssued, json!({"status": "notIssued"}); "not_issued")]
    #[test_case(Some(RUN), CancelOutcome::Cancelled { run_id: RUN }, json!({"status": "cancelled", "runId": RUN}); "cancelled")]
    fn cancellation_reports_the_owner_receipt_as_success(
        run: Option<u64>,
        outcome: CancelOutcome,
        expected: Value,
    ) {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        cancel(&mut test, run);
        let SessionRequest::Command(SessionCommand::CancelRun { target, reply }) =
            requests.recv_timeout(FRAME_TIMEOUT).unwrap()
        else {
            panic!("expected run-fenced cancellation");
        };
        assert_eq!(target, run.map_or(CancelTarget::Current, CancelTarget::Run));
        reply.send(Ok(outcome));
        let response = test.awaited_message();
        assert_eq!(response["id"], CANCEL_ID);
        assert_eq!(response["result"]["_meta"]["caudra"]["cancel"], expected);
        assert!(response.get("error").is_none());
        assert!(requests.is_empty());
    }

    #[test_case(true; "stale")]
    #[test_case(false; "current")]
    fn fenced_cancel_notification_keeps_unclaimed_controller_prompts(stale: bool) {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        let (_, _, message_id) =
            accepted_prompt(&mut test, &requests, ConnectionId::TEST, PROMPT_ID, false);
        test.server
            .handle_message(json!({"method": SESSION_CANCEL, "params": {
                "sessionId": test.sid, "_meta": {"caudra": {"runId": RUN}}
            }}));
        let SessionRequest::Command(SessionCommand::CancelRun { target, reply }) =
            requests.recv_timeout(FRAME_TIMEOUT).unwrap()
        else {
            panic!("expected run-fenced cancellation without queue withdrawal");
        };
        assert_eq!(target, CancelTarget::Run(RUN));
        reply.send(Ok(if stale {
            CancelOutcome::Stale {
                current: Some(NEXT_RUN),
            }
        } else {
            CancelOutcome::Cancelled { run_id: RUN }
        }));
        settled(&test);
        let Owner::Adopted { turns, .. } = &test.session().owner else {
            unreachable!()
        };
        let turns = locked(turns);
        assert_eq!(turns.prompts.len(), 1);
        assert_eq!(turns.prompts[0].group, message_id);
        assert!(requests.is_empty());
        assert!(test.frames.drain().next().is_none());
    }

    #[test_case(json!("7"); "string")]
    #[test_case(json!(-1); "negative")]
    fn malformed_cancel_fences_do_not_cancel_the_current_run(run: Value) {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        test.server
            .handle_message(json!({"id": CANCEL_ID, "method": SESSION_CANCEL_FENCED,
                "params": {"sessionId": test.sid, "_meta": {"caudra": {"runId": run}}}
            }));
        assert!(test.next_message().get("error").is_some());
        assert!(requests.is_empty());
    }

    #[test_case(false, false; "cancel_queued")]
    #[test_case(true, false; "disconnect_queued")]
    #[test_case(false, true; "cancel_unclaimed_immediate")]
    #[test_case(true, true; "disconnect_unclaimed_immediate")]
    fn cancel_or_detach_withdraws_only_the_sending_controller(detach: bool, immediate: bool) {
        let mut test = TestServer::with_session();
        test.server.hosting = Hosting::Shared { budget: usize::MAX };
        let requests = test.adopt_session_control();
        let (other, _) = test.connect();
        let outbound = test.server.reach(other).unwrap().clone();
        test.session().outbound.join(&outbound);
        let (mine, mine_id, mine_message) = accepted_prompt(
            &mut test,
            &requests,
            ConnectionId::TEST,
            PROMPT_ID,
            immediate,
        );
        let (_, _, other_message) =
            accepted_prompt(&mut test, &requests, other, SECOND_PROMPT_ID, false);
        if detach {
            assert!(
                test.server
                    .handle_incoming(Incoming::Disconnected(ConnectionId::TEST))
                    .is_continue()
            );
        } else {
            cancel(&mut test, None);
        }
        let SessionRequest::Command(SessionCommand::Queue(QueueRequest::WithdrawController {
            controller,
            reply,
        })) = requests.recv_timeout(FRAME_TIMEOUT).unwrap()
        else {
            panic!("expected controller withdrawal");
        };
        assert_eq!(controller, mine.id);
        assert!(requests.is_empty());
        reply.send(Ok(QueueWithdrawal {
            revision: 1,
            removed: vec![QueueRemoval {
                id: mine_id,
                message_id: Some(mine_message),
            }],
        }));
        if !detach {
            let SessionRequest::Command(SessionCommand::CancelRun { target, reply }) =
                requests.recv_timeout(FRAME_TIMEOUT).unwrap()
            else {
                panic!("expected current-run cancellation after withdrawal");
            };
            assert_eq!(target, CancelTarget::Current);
            reply.send(Ok(CancelOutcome::Cancelled { run_id: RUN }));
        }
        settled(&test);
        let Owner::Adopted { turns, .. } = &test.session().owner else {
            unreachable!()
        };
        let pending = locked(turns);
        assert_eq!(pending.prompts.len(), 1);
        assert_eq!(pending.prompts[0].group, other_message);
        assert_eq!(
            pending.prompts[0].caller.request,
            RequestId::Number(SECOND_PROMPT_ID)
        );
        assert!(requests.is_empty());
        if !detach {
            let messages: Vec<_> = test.frames.drain().map(|frame| frame.message()).collect();
            assert_eq!(messages.len(), 2);
            assert_eq!(messages[0]["id"], PROMPT_ID);
            assert_eq!(messages[0]["result"]["stopReason"], "cancelled");
            assert_eq!(messages[1]["id"], CANCEL_ID);
        }
    }
}
