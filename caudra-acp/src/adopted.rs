use std::collections::HashMap;
use std::mem;
use std::sync::{Arc, Mutex};

use agent_client_protocol_schema::v1::{
    AgentResponse, Error as AcpError, Meta, PromptRequest, StopReason,
};
use caudra_agent::session::control::{
    CancelOutcome, CancelTarget, ControlError, ControlReply, Controller, QueueOutcome, QueuePrompt,
    QueueReceipt, QueueRefusal, QueueRequest, SessionCommand, SessionControl,
};
use caudra_agent::{AgentInput, PromptAdmission, QueueItemId};
use caudra_storage::id::CaudraId;
use flume::Receiver;
use serde_json::json;
use tracing::warn;

use crate::dispatch::ext_response;
use crate::errors::{PROMPT_ACTIVE, control_error, invalid_request, invalid_target};
use crate::locked;
use crate::outbound::{Caller, ConnectionId, Outbound};
use crate::session::{SessionState, Submission};
use crate::translate::{META_NAMESPACE, TurnSpend};
use crate::turn::{Delivery, Echo, OwedPrompt, PromptDirective, PromptIdentity, TurnEnd};

const DUPLICATE_MESSAGE: &str = "a prompt with this message id is already pending";
const ADMISSION_REFUSED: &str = "the session did not accept the prompt";

pub(crate) type SharedTurns = Arc<Mutex<Turns>>;

#[derive(Default)]
pub(crate) struct Turns {
    controllers: HashMap<ConnectionId, Controller>,
    prompts: Vec<Prompt>,
}

struct Prompt {
    group: CaudraId,
    caller: Caller,
    identity: PromptIdentity,
    controller: Controller,
    echo: Echo,
    run: Option<u64>,
    item: Option<QueueItemId>,
}

impl Turns {
    fn controller(&mut self, connection: ConnectionId) -> Controller {
        self.controllers
            .entry(connection)
            .or_insert_with(|| Controller {
                id: CaudraId::generate(),
                label: format!("ACP {connection}"),
            })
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
    ) -> Option<(Caller, String, Echo, Meta)> {
        let prompt = self
            .prompts
            .iter_mut()
            .find(|prompt| prompt.group == group)?;
        prompt.run = Some(run);
        Some((
            prompt.caller.clone(),
            prompt.identity.id.clone(),
            mem::take(&mut prompt.echo),
            prompt.meta(),
        ))
    }

    pub(crate) fn finish(&mut self, outbound: &Outbound, end: TurnEnd) {
        let (result, mut spend) = match end {
            TurnEnd::Stopped { stop, spend } => (Ok(stop), Some(spend)),
            TurnEnd::Failed(error) => (Err(error), None),
        };
        for prompt in self.prompts.extract_if(.., |prompt| prompt.run.is_some()) {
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

    pub(crate) fn close(&mut self, outbound: &Outbound, error: AcpError) {
        for prompt in self.prompts.drain(..) {
            outbound.reply(prompt.caller, Err(error.clone()));
        }
    }

    fn withdrawn(&mut self, removed: &[QueueItemId], outbound: &Outbound) {
        for prompt in self.prompts.extract_if(.., |prompt| {
            prompt.item.is_some_and(|id| removed.contains(&id))
        }) {
            let response =
                TurnSpend::default().into_response(StopReason::Cancelled, &prompt.identity);
            outbound.reply(prompt.caller, Ok(AgentResponse::PromptResponse(response)));
        }
    }

    fn receipt(
        &mut self,
        group: CaudraId,
        outcome: Result<QueueOutcome, AcpError>,
        outbound: &Outbound,
    ) {
        let result = match outcome {
            Ok(
                QueueOutcome::Queued(QueueReceipt { id, .. })
                | QueueOutcome::Steered(QueueReceipt { id, .. })
                | QueueOutcome::Started { id, .. }
                | QueueOutcome::Replaced { id, .. },
            ) => {
                if let Some(prompt) = self.prompts.iter_mut().find(|prompt| prompt.group == group) {
                    prompt.item = Some(id);
                }
                return;
            }
            Ok(QueueOutcome::Refused(reason)) => Err(refused(reason)),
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
                locked(&turns).withdrawn(&withdrawn.removed, &outbound);
            }
            cancellation.await
        }
        .await;
        reply_cancel(&outbound, caller, result.map_err(control_error));
    });
}

pub(crate) fn detach(state: &SessionState, turns: &SharedTurns, connection: ConnectionId) {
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
            Ok(withdrawn) => locked(&turns).withdrawn(&withdrawn.removed, &outbound),
            Err(error) => {
                warn!(%connection, %error, "detached controller prompts could not be withdrawn")
            }
        }
    });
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
                Ok(withdrawn) => locked(&turns).withdrawn(&withdrawn.removed, &outbound),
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
    let Submission::Turn(input) = submission else {
        let compacting = state
            .owner
            .command(|reply| SessionCommand::Compact { reply });
        let outbound = state.outbound.clone();
        state.owner.dispatch(async move {
            let result = compacting.await.map_err(control_error).map(|()| {
                AgentResponse::PromptResponse(
                    TurnSpend::default().into_response(StopReason::EndTurn, &directive.identity),
                )
            });
            outbound.reply(caller, result);
        });
        return Ok(());
    };
    let controller = {
        let mut pending = locked(turns);
        if pending.prompts.iter().any(|prompt| prompt.group == group) {
            return Err(invalid_target(DUPLICATE_MESSAGE));
        }
        let controller = pending.controller(caller.connection);
        let echo = state.echo(&caller, &input, directive.delivery);
        pending.prompts.push(Prompt {
            group,
            caller,
            identity: directive.identity,
            controller: controller.clone(),
            echo,
            run: None,
            item: None,
        });
        controller
    };
    let admission = match directive.delivery {
        Delivery::Start | Delivery::Queue => PromptAdmission::Queue,
        Delivery::Steer => PromptAdmission::Steer,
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
        let controller = pending.controller(owed.request.connection);
        pending.prompts.push(Prompt {
            group,
            caller: owed.request,
            identity: owed.identity,
            controller: controller.clone(),
            echo: owed.echo,
            run: None,
            item: None,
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
    use agent_client_protocol_schema::v1::RequestId;
    use caudra_agent::session::control::{QueueReceipt, QueueWithdrawal, SessionRequest};
    use serde_json::Value;
    use test_case::test_case;

    use super::{
        CancelOutcome, CancelTarget, ControlError, Controller, QueueItemId, QueueOutcome,
        QueueRequest, SessionCommand, locked,
    };
    use crate::dispatch::{SESSION_CANCEL, SESSION_CANCEL_FENCED};
    use crate::outbound::ConnectionId;
    use crate::owner::Owner;
    use crate::rename::SESSION_RENAME;
    use crate::rewind::SESSION_REWIND;
    use crate::server::{Hosting, Incoming};
    use crate::tasks::TASK_GUIDE;
    use crate::test_support::{
        FRAME_TIMEOUT, PROMPT_ID, SECOND_PROMPT_ID, TestServer, control_request,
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
    ) -> (Controller, QueueItemId) {
        test.server.server.handle_message(connection, json!({"id": request, "method": "session/prompt", "params": {"sessionId": test.sid, "prompt": [{"type": "text", "text": PROMPT}], "_meta": {"caudra": {"delivery": "queue"}}}}));
        let SessionRequest::Command(SessionCommand::Queue(QueueRequest::Submit {
            controller: Some(controller),
            reply,
            ..
        })) = requests.recv_timeout(FRAME_TIMEOUT).unwrap()
        else {
            panic!("expected a queued prompt");
        };
        let id = QueueItemId::new();
        reply.send(Ok(if immediate {
            QueueOutcome::Started { id, run_id: RUN }
        } else {
            QueueOutcome::Queued(QueueReceipt { id, position: 0 })
        }));
        settled(test);
        (controller, id)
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
        let (_, item) = accepted_prompt(&mut test, &requests, ConnectionId::TEST, PROMPT_ID, false);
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
        assert_eq!(turns.prompts[0].item, Some(item));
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
        let (mine, mine_id) = accepted_prompt(
            &mut test,
            &requests,
            ConnectionId::TEST,
            PROMPT_ID,
            immediate,
        );
        let (_, other_id) = accepted_prompt(&mut test, &requests, other, SECOND_PROMPT_ID, false);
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
            removed: vec![mine_id],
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
        assert_eq!(pending.prompts[0].item, Some(other_id));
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
