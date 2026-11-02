use std::collections::HashMap;
use std::mem;
use std::sync::{Arc, Mutex};

use agent_client_protocol_schema::v1::{
    AgentResponse, Error as AcpError, Meta, PromptRequest, StopReason,
};
use caudra_agent::session::control::{
    ControlError, ControlReply, Controller, QueueOutcome, QueuePrompt, QueueRefusal, QueueRequest,
    SessionCommand, SessionControl,
};
use caudra_agent::{AgentInput, PromptAdmission, QueueItemId};
use caudra_storage::id::CaudraId;
use serde_json::json;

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

    fn receipt(
        &mut self,
        group: CaudraId,
        outcome: Result<QueueOutcome, AcpError>,
        outbound: &Outbound,
    ) {
        let result = match outcome {
            Ok(QueueOutcome::Queued(receipt) | QueueOutcome::Steered(receipt)) => {
                if let Some(prompt) = self.prompts.iter_mut().find(|prompt| prompt.group == group) {
                    prompt.item = Some(receipt.id);
                }
                return;
            }
            Ok(QueueOutcome::Started { .. } | QueueOutcome::Replaced { .. }) => return,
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
