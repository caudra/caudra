use agent_client_protocol_schema::v1::{Error as AcpError, SessionId};
use caudra_agent::session::control::{
    AutopilotRequest, ControlError, GoalAdmission, GoalRequest, LiveCommand, QueueRefusal,
    RestoreMode, RestoreOutcome, RestoreRefusal, Restored, SessionCommand, SessionControl,
    SessionRequest,
};
use caudra_automation::request::AutomationRequest;
use caudra_automation::snapshot::{ArmOrigin, PauseSource};
use caudra_config::ModelPolicy;
use caudra_storage::autopilot::AutopilotStopper;
use caudra_storage::id::ItemId;
use caudra_workflow::{LaunchRequest, WorkflowRequest};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::anchor::{At, revert_anchor};
use crate::dispatch::ext_response;
use crate::errors::{control_error, internal, invalid_params, parse_params};
use crate::outbound::Caller;
use crate::owner::{OwnerFuture, ask, tell};
use crate::server::Server;

pub(crate) const WORKFLOW_CONTROL: &str = "_caudra/workflow/control";
pub(crate) const AUTOMATION_CONTROL: &str = "_caudra/automation/control";
pub(crate) const GOAL_CONTROL: &str = "_caudra/goal/control";
pub(crate) const AUTOPILOT_CONTROL: &str = "_caudra/autopilot/control";
pub(crate) const SESSION_REVERT: &str = "_caudra/session/revert";
pub(crate) const SESSION_UNREVERT: &str = "_caudra/session/unrevert";
pub(crate) const LIVE_SWITCH: &str = "_caudra/session/liveSwitch";
pub(crate) const RETRY_NOW: &str = "_caudra/session/retryNow";
const EMPTY_SWITCH: &str = "liveSwitch requires a model or thinking setting";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Target {
    session_id: SessionId,
}

#[derive(Deserialize)]
struct Request<T> {
    request: T,
}

#[derive(Deserialize)]
#[serde(
    tag = "action",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum WorkflowAction {
    List,
    Start {
        name: String,
        #[serde(default)]
        args: Value,
        agent_budget: Option<u32>,
    },
    Status {
        run_id: Option<String>,
    },
    Cancel {
        run_id: String,
    },
    Resume {
        run_id: String,
        agent_budget: Option<u32>,
    },
    Ack {
        run_id: String,
        revision: u64,
    },
}

impl From<WorkflowAction> for WorkflowRequest {
    fn from(action: WorkflowAction) -> Self {
        match action {
            WorkflowAction::List => Self::List,
            WorkflowAction::Start {
                name,
                args,
                agent_budget,
            } => Self::Start(LaunchRequest {
                name,
                args,
                agent_budget,
            }),
            WorkflowAction::Status { run_id } => Self::Status { run_id },
            WorkflowAction::Cancel { run_id } => Self::Stop { run_id },
            WorkflowAction::Resume {
                run_id,
                agent_budget,
            } => Self::Resume {
                run_id,
                agent_budget,
            },
            WorkflowAction::Ack { run_id, revision } => Self::AckCompletion { run_id, revision },
        }
    }
}

#[derive(Deserialize)]
#[serde(
    tag = "action",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum AutomationAction {
    List,
    Validate {
        name: String,
    },
    Arm {
        name: String,
        args: Option<Value>,
    },
    Disarm {
        name: String,
    },
    Inspect {
        name: String,
    },
    SetArgs {
        name: String,
        args: Value,
    },
    SetState {
        name: String,
        state: Value,
        expected_revision: u64,
    },
    ClearState {
        name: String,
        expected_revision: u64,
    },
    History {
        name: Option<String>,
        limit: Option<usize>,
    },
    Pause,
    Resume,
}

impl From<AutomationAction> for AutomationRequest {
    fn from(action: AutomationAction) -> Self {
        match action {
            AutomationAction::List => Self::List,
            AutomationAction::Validate { name } => Self::Validate { name },
            AutomationAction::Arm { name, args } => Self::Arm {
                name,
                args,
                origin: ArmOrigin::Manual,
            },
            AutomationAction::Disarm { name } => Self::Disarm { name },
            AutomationAction::Inspect { name } => Self::Inspect {
                name,
                session_id: None,
            },
            AutomationAction::SetArgs { name, args } => Self::SetArgs { name, args },
            AutomationAction::SetState {
                name,
                state,
                expected_revision,
            } => Self::SetState {
                name,
                state,
                expected_revision,
            },
            AutomationAction::ClearState {
                name,
                expected_revision,
            } => Self::ClearState {
                name,
                expected_revision,
            },
            AutomationAction::History { name, limit } => Self::History {
                name,
                fire_id: None,
                limit,
            },
            AutomationAction::Pause => Self::Pause {
                by: PauseSource::Sdk,
            },
            AutomationAction::Resume => Self::Resume,
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "camelCase", deny_unknown_fields)]
enum GoalAction {
    Set { condition: String },
    Clear,
    SetContinuationLimit { limit: u32 },
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "camelCase", deny_unknown_fields)]
enum AutopilotAction {
    Engage { goal: Option<String> },
    Stop,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Revert {
    item_id: Option<ItemId>,
    at: Option<At>,
    mode: Restore,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Restore {
    Conversation,
    Files,
    Both,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Conversation {
    task_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Switch {
    task_id: Option<String>,
    model: Option<String>,
    thinking: Option<String>,
}

impl Server {
    pub(crate) fn control_request(&self, method: &str, caller: Caller, raw: &Value) {
        let prepared = (|| {
            let target = parse_params::<Target>(raw)?;
            let state = self.attached(&target.session_id, caller.connection)?;
            let operation = operation(
                state.owner.control(),
                method,
                raw,
                &self.params.model_policy,
            )?;
            Ok((state, operation))
        })();
        let (state, operation) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let outbound = state.outbound.clone();
        state.owner.dispatch(async move {
            outbound.reply(
                caller,
                operation.await.and_then(|value| ext_response(&value)),
            );
        });
    }
}

/// What `method` asks of the session `control` reaches, a live switch only to a model `policy`
/// allows.
fn operation(
    control: &dyn SessionControl,
    method: &str,
    raw: &Value,
    policy: &ModelPolicy,
) -> Result<OwnerFuture<Value>, AcpError> {
    Ok(match method {
        WORKFLOW_CONTROL => {
            let request = parse_params::<Request<WorkflowAction>>(raw)?.request.into();
            project(
                ask(control, |reply| SessionRequest::Workflow { request, reply }),
                |response| json!(response),
            )
        }
        AUTOMATION_CONTROL => {
            let request = parse_params::<Request<AutomationAction>>(raw)?
                .request
                .into();
            project(
                ask(control, |reply| SessionRequest::Automation {
                    request,
                    reply,
                }),
                |response| json!(response),
            )
        }
        GOAL_CONTROL => match parse_params::<Request<GoalAction>>(raw)?.request {
            GoalAction::Set { condition } => project(
                tell(control, |reply| {
                    SessionCommand::Goal(GoalRequest::Set { condition, reply })
                }),
                goal_admission,
            ),
            GoalAction::Clear => project(
                tell(control, |reply| {
                    SessionCommand::Goal(GoalRequest::Clear { reply })
                }),
                |condition| json!({"cleared": condition}),
            ),
            GoalAction::SetContinuationLimit { limit } => project(
                tell(control, move |reply| {
                    SessionCommand::Goal(GoalRequest::SetContinuationLimit { limit, reply })
                }),
                |()| json!({}),
            ),
        },
        AUTOPILOT_CONTROL => {
            let request = match parse_params::<Request<AutopilotAction>>(raw)?.request {
                AutopilotAction::Engage { goal } => AutopilotRequest::Engage { goal },
                AutopilotAction::Stop => AutopilotRequest::Stop {
                    by: AutopilotStopper::Command,
                },
            };
            project(
                tell(control, |reply| SessionCommand::Autopilot {
                    request,
                    reply,
                }),
                |receipt| json!({"engaged": receipt.engaged, "goal": receipt.goal.map(goal_admission)}),
            )
        }
        SESSION_REVERT => {
            let revert = parse_params::<Revert>(raw)?;
            let at = revert_anchor(revert.item_id, revert.at).map_err(invalid_params)?;
            let mode = match revert.mode {
                Restore::Conversation => RestoreMode::Conversation,
                Restore::Files => RestoreMode::Files,
                Restore::Both => RestoreMode::Both,
            };
            project(
                tell(control, move |reply| SessionCommand::Revert {
                    at,
                    mode,
                    reply,
                }),
                restore_outcome,
            )
        }
        SESSION_UNREVERT => project(
            tell(control, |reply| SessionCommand::Unrevert { reply }),
            restore_outcome,
        ),
        RETRY_NOW => {
            let target = parse_params::<Conversation>(raw)?;
            project(
                tell(control, |reply| SessionCommand::Conversation {
                    task_id: target.task_id,
                    command: LiveCommand::RetryNow,
                    reply,
                }),
                |()| json!({}),
            )
        }
        LIVE_SWITCH => {
            let switch = parse_params::<Switch>(raw)?;
            if switch.model.is_none() && switch.thinking.is_none() {
                return Err(invalid_params(EMPTY_SWITCH));
            }
            if switch
                .model
                .as_ref()
                .is_some_and(|model| !policy.allows(model))
            {
                return Err(invalid_params(crate::dispatch::MODEL_NOT_ALLOWED));
            }
            project(
                tell(control, |reply| SessionCommand::SwitchConversation {
                    task_id: switch.task_id,
                    model: switch.model,
                    thinking: switch.thinking,
                    reply,
                }),
                |()| json!({}),
            )
        }
        _ => return Err(AcpError::method_not_found()),
    })
}

fn project<T: Send + 'static>(
    operation: impl Future<Output = Result<T, ControlError>> + Send + 'static,
    value: impl FnOnce(T) -> Value + Send + 'static,
) -> OwnerFuture<Value> {
    Box::pin(async move {
        operation.await.map(value).map_err(|error| match error {
            ControlError::Workflow(error) => internal(&error).data(json!({"error": error})),
            ControlError::Automation(error) => internal(&error).data(json!({"error": error})),
            error => control_error(error),
        })
    })
}

fn goal_admission(admission: GoalAdmission) -> Value {
    match admission {
        GoalAdmission::Started { run_id } => json!({"status": "started", "runId": run_id}),
        GoalAdmission::Pending => json!({"status": "pending"}),
        GoalAdmission::Refused(reason) => {
            let (reason, detail) = match reason {
                QueueRefusal::PlanChoice => ("planChoice", None),
                QueueRefusal::Closed => ("closed", None),
                QueueRefusal::Held => ("held", None),
                QueueRefusal::Busy => ("busy", None),
                QueueRefusal::AdmissionBlocked(detail) => ("admissionBlocked", Some(detail)),
            };
            json!({"status": "refused", "reason": reason, "detail": detail})
        }
    }
}

fn restore_outcome(Restored { outcome, .. }: Restored) -> Value {
    let status = match outcome {
        RestoreOutcome::Applied => "applied",
        RestoreOutcome::Rewound(_) => "rewound",
        RestoreOutcome::Preview => "preview",
        RestoreOutcome::Unchanged => "unchanged",
        RestoreOutcome::Refused(refusal) => {
            let reason = match refusal {
                RestoreRefusal::Busy => "busy",
                RestoreRefusal::Target(_) => "target",
                RestoreRefusal::Files(_) => "files",
                RestoreRefusal::Unsettled(_) => "unsettled",
                RestoreRefusal::History(_) => "history",
            };
            return json!({"status": "refused", "reason": reason, "detail": refusal.detail()});
        }
    };
    json!({"status": status})
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use agent_client_protocol_schema::v1::Error as AcpError;
    use caudra_agent::session::anchor::HistoryAnchor;
    use caudra_agent::session::control::{
        AutopilotReceipt, ControlCapabilities, SessionController,
    };
    use caudra_automation::request::AutomationResponse;
    use caudra_config::ModelPolicy;
    use caudra_storage::id::ItemId;
    use caudra_workflow::{WorkflowError, WorkflowResponse};
    use flume::Receiver;
    use test_case::test_case;

    use super::{
        AUTOMATION_CONTROL, AUTOPILOT_CONTROL, EMPTY_SWITCH, GOAL_CONTROL, LIVE_SWITCH, RETRY_NOW,
        SESSION_REVERT, SESSION_UNREVERT, WORKFLOW_CONTROL, operation,
    };
    use super::{
        ArmOrigin, AutomationRequest, AutopilotRequest, ControlError, GoalAdmission, GoalRequest,
        LaunchRequest, LiveCommand, QueueRefusal, RestoreMode, RestoreOutcome, RestoreRefusal,
        Restored, SessionCommand, SessionRequest, Value, WorkflowRequest, json,
    };
    use crate::dispatch::MODEL_NOT_ALLOWED;
    use crate::errors::INITIALIZE_FIRST;
    use crate::outbound::ConnectionId;
    use crate::owner::OwnerFuture;
    use crate::test_support::{PROMPT_ID, SELECTED_SPEC, TestServer, control_request};

    const NAME: &str = "review";
    const RUN: &str = "workflow-run";
    const TASK: &str = "selected-task";
    const CONDITION: &str = "the checks pass";
    const BLOCKED: &str = "finish choosing a plan first";
    const EDITED: &str = "a reverted file changed since";
    const BUDGET: u32 = 4;
    const REVISION: u64 = 7;
    const ITEM_ID: &str = "itm_01k8zpx2scfn79y451pb1x9sfp";
    const MESSAGE_ID: &str = "msg_01k8zpx2scfn79y451pb1x9sfp";
    const CALL_ID: &str = "toolu_01";

    fn send(test: &mut TestServer, method: &str, mut params: Value) {
        params["sessionId"] = json!(test.sid);
        test.server
            .handle_message(json!({"id": PROMPT_ID, "method": method, "params": params}));
    }

    /// What `method` sent `params` asks of a session, under `policy`, and every request the
    /// session was sent.
    fn operate_under(
        method: &str,
        params: Value,
        policy: &ModelPolicy,
    ) -> (
        Result<OwnerFuture<Value>, AcpError>,
        Receiver<SessionRequest>,
    ) {
        let (control, requests) = SessionController::channel(ControlCapabilities::all());
        let raw = json!({"id": PROMPT_ID, "method": method, "params": params});
        (operation(&control, method, &raw, policy), requests)
    }

    fn operate(
        method: &str,
        params: Value,
    ) -> (
        Result<OwnerFuture<Value>, AcpError>,
        Receiver<SessionRequest>,
    ) {
        operate_under(method, params, &ModelPolicy::default())
    }

    /// What the client is answered once the session replied to `operation`.
    fn answered(operation: Result<OwnerFuture<Value>, AcpError>) -> Result<Value, AcpError> {
        smol::block_on(operation.unwrap())
    }

    fn refusal(error: AcpError) -> Value {
        json!(error)["data"].clone()
    }

    #[test_case(json!({"action": "list"}), WorkflowRequest::List; "list")]
    #[test_case(json!({"action": "start", "name": NAME, "args": {"target": TASK}, "agentBudget": BUDGET}), WorkflowRequest::Start(LaunchRequest {name: NAME.into(), args: json!({"target": TASK}), agent_budget: Some(BUDGET)}); "start")]
    #[test_case(json!({"action": "status", "runId": RUN}), WorkflowRequest::Status {run_id: Some(RUN.into())}; "status")]
    #[test_case(json!({"action": "cancel", "runId": RUN}), WorkflowRequest::Stop {run_id: RUN.into()}; "cancel")]
    #[test_case(json!({"action": "resume", "runId": RUN, "agentBudget": BUDGET}), WorkflowRequest::Resume {run_id: RUN.into(), agent_budget: Some(BUDGET)}; "resume")]
    #[test_case(json!({"action": "ack", "runId": RUN, "revision": REVISION}), WorkflowRequest::AckCompletion {run_id: RUN.into(), revision: REVISION}; "ack")]
    fn workflow_requests_reach_the_owner(action: Value, expected: WorkflowRequest) {
        let (operation, requests) = operate(WORKFLOW_CONTROL, json!({"request": action}));
        let SessionRequest::Workflow { request, reply } = control_request(&requests) else {
            panic!("expected workflow request")
        };
        assert_eq!(request, expected);
        reply.send(Ok(WorkflowResponse::Ack));
        assert_eq!(answered(operation).unwrap(), json!({"kind": "ack"}));
    }

    #[test_case(json!({"action": "arm", "name": NAME, "args": {"target": TASK}}), AutomationRequest::Arm {name: NAME.into(), args: Some(json!({"target": TASK})), origin: ArmOrigin::Manual}; "arm_as_manual")]
    #[test_case(json!({"action": "setState", "name": NAME, "state": {}, "expectedRevision": REVISION}), AutomationRequest::SetState {name: NAME.into(), state: json!({}), expected_revision: REVISION}; "revision_fenced_state")]
    #[test_case(json!({"action": "inspect", "name": NAME}), AutomationRequest::Inspect {name: NAME.into(), session_id: None}; "current_session_only")]
    fn automation_requests_preserve_owner_authority(action: Value, expected: AutomationRequest) {
        let (operation, requests) = operate(AUTOMATION_CONTROL, json!({"request": action}));
        let SessionRequest::Automation { request, reply } = control_request(&requests) else {
            panic!("expected automation request")
        };
        assert_eq!(request, expected);
        reply.send(Ok(AutomationResponse::Ack));
        assert_eq!(answered(operation).unwrap(), json!({"kind": "ack"}));
    }

    #[test_case(WORKFLOW_CONTROL, json!({"action": "shutdown"}); "no_workflow_shutdown")]
    #[test_case(WORKFLOW_CONTROL, json!({"action": "trust", "name": NAME, "digest": RUN}); "no_workflow_trust")]
    #[test_case(AUTOMATION_CONTROL, json!({"action": "trust", "name": NAME, "digest": RUN}); "no_automation_trust")]
    #[test_case(AUTOMATION_CONTROL, json!({"action": "arm", "name": NAME, "origin": "always"}); "no_spoofed_origin")]
    #[test_case(AUTOMATION_CONTROL, json!({"action": "inspect", "name": NAME, "sessionId": RUN}); "no_cross_session_inspection")]
    fn internal_controls_are_not_wire_requests(method: &str, action: Value) {
        let (operation, requests) = operate(method, json!({"request": action}));
        assert!(operation.is_err());
        assert!(requests.is_empty());
    }

    #[test_case("conversation", RestoreMode::Conversation; "conversation")]
    #[test_case("files", RestoreMode::Files; "files")]
    #[test_case("both", RestoreMode::Both; "both")]
    fn revert_preserves_the_requested_restore_mode(mode: &str, expected: RestoreMode) {
        let (operation, requests) =
            operate(SESSION_REVERT, json!({"itemId": ITEM_ID, "mode": mode}));
        let SessionRequest::Command(SessionCommand::Revert { at, mode, reply }) =
            control_request(&requests)
        else {
            panic!("expected revert request")
        };
        assert_eq!(at, HistoryAnchor::from(ITEM_ID.parse::<ItemId>().unwrap()));
        assert_eq!(mode, expected);
        reply.send(Ok(Restored::unreported(RestoreOutcome::Preview)));
        assert_eq!(answered(operation).unwrap(), json!({"status": "preview"}));
    }

    #[test_case(json!({"messageId": MESSAGE_ID, "role": "user"}), HistoryAnchor::Prompt { message: MESSAGE_ID.parse().unwrap() } ; "prompt")]
    #[test_case(json!({"messageId": MESSAGE_ID, "role": "agent"}), HistoryAnchor::Reply { message: MESSAGE_ID.parse().unwrap() } ; "agent")]
    #[test_case(json!({"messageId": MESSAGE_ID, "role": "thought", "part": 1}), HistoryAnchor::Thought { message: MESSAGE_ID.parse().unwrap(), part: 1 } ; "thought")]
    #[test_case(json!({"toolCallId": CALL_ID}), HistoryAnchor::ToolCall { call_id: CALL_ID.into() } ; "tool_call")]
    fn revert_carries_the_anchor_it_names(at: Value, expected: HistoryAnchor) {
        let (_operation, requests) = operate(SESSION_REVERT, json!({"at": at, "mode": "both"}));
        let SessionRequest::Command(SessionCommand::Revert { at, .. }) = control_request(&requests)
        else {
            panic!("expected revert request")
        };
        assert_eq!(at, expected);
    }

    #[test_case(json!({"itemId": ITEM_ID, "at": {"toolCallId": CALL_ID}, "mode": "both"}) ; "both")]
    #[test_case(json!({"mode": "both"}) ; "neither")]
    #[test_case(json!({"itemId": MESSAGE_ID, "mode": "both"}) ; "a_message_id_as_an_item")]
    #[test_case(json!({"at": {"messageId": MESSAGE_ID}, "mode": "both"}) ; "an_at_without_a_role")]
    fn a_revert_naming_no_one_point_is_refused_before_the_session_hears_it(params: Value) {
        let (operation, requests) = operate(SESSION_REVERT, params);
        assert!(operation.is_err());
        assert!(requests.is_empty());
    }

    #[test_case(false; "live_switch")]
    #[test_case(true; "retry_now")]
    fn conversation_controls_keep_the_target_task(retry: bool) {
        let (operation, requests) = operate(
            if retry { RETRY_NOW } else { LIVE_SWITCH },
            json!({"taskId": TASK, "thinking": "off"}),
        );
        let reply = match control_request(&requests) {
            SessionRequest::Command(SessionCommand::Conversation {
                task_id,
                command: LiveCommand::RetryNow,
                reply,
            }) if retry => {
                assert_eq!(task_id.as_deref(), Some(TASK));
                reply
            }
            SessionRequest::Command(SessionCommand::SwitchConversation {
                task_id,
                model,
                thinking,
                reply,
            }) if !retry => {
                assert_eq!(task_id.as_deref(), Some(TASK));
                assert!(model.is_none());
                assert_eq!(thinking.as_deref(), Some("off"));
                reply
            }
            _ => panic!("expected conversation control"),
        };
        reply.send(Ok(()));
        assert_eq!(answered(operation).unwrap(), json!({}));
    }

    #[test]
    fn goal_and_autopilot_return_the_owners_admission() {
        let (operation, requests) = operate(
            GOAL_CONTROL,
            json!({"request": {"action": "set", "condition": CONDITION}}),
        );
        let SessionRequest::Command(SessionCommand::Goal(GoalRequest::Set { condition, reply })) =
            control_request(&requests)
        else {
            panic!("expected goal admission")
        };
        assert_eq!(condition, CONDITION);
        reply.send(Ok(GoalAdmission::Pending));
        assert_eq!(answered(operation).unwrap(), json!({"status": "pending"}));
        let (operation, requests) = operate(
            AUTOPILOT_CONTROL,
            json!({"request": {"action": "engage", "goal": CONDITION}}),
        );
        let SessionRequest::Command(SessionCommand::Autopilot {
            request: AutopilotRequest::Engage { goal },
            reply,
        }) = control_request(&requests)
        else {
            panic!("expected autopilot admission")
        };
        assert_eq!(goal.as_deref(), Some(CONDITION));
        reply.send(Ok(AutopilotReceipt {
            engaged: true,
            goal: Some(GoalAdmission::Pending),
        }));
        assert_eq!(
            answered(operation).unwrap(),
            json!({"engaged": true, "goal": {"status": "pending"}})
        );
    }

    #[test]
    fn workflow_errors_keep_their_typed_detail() {
        let (operation, requests) = operate(
            WORKFLOW_CONTROL,
            json!({"request": {"action": "cancel", "runId": RUN}}),
        );
        let SessionRequest::Workflow { reply, .. } = control_request(&requests) else {
            panic!("expected workflow request")
        };
        let error = WorkflowError::UnknownRun { run_id: RUN.into() };
        let expected = json!(error);
        reply.send(Err(ControlError::Workflow(error)));
        assert_eq!(refusal(answered(operation).unwrap_err())["error"], expected);
    }

    #[test_case(QueueRefusal::Held, "held", None; "held")]
    #[test_case(QueueRefusal::AdmissionBlocked(BLOCKED.into()), "admissionBlocked", Some(BLOCKED); "admission_detail")]
    fn refused_goals_keep_the_owners_reason(
        refusal: QueueRefusal,
        reason: &str,
        detail: Option<&str>,
    ) {
        let (operation, requests) = operate(
            GOAL_CONTROL,
            json!({"request": {"action": "set", "condition": CONDITION}}),
        );
        let SessionRequest::Command(SessionCommand::Goal(GoalRequest::Set { reply, .. })) =
            control_request(&requests)
        else {
            panic!("expected goal admission")
        };
        reply.send(Ok(GoalAdmission::Refused(refusal)));
        assert_eq!(
            answered(operation).unwrap(),
            json!({"status": "refused", "reason": reason, "detail": detail})
        );
    }

    #[test_case(RestoreRefusal::Busy, "busy", None; "busy")]
    #[test_case(RestoreRefusal::Files(EDITED.into()), "files", Some(EDITED); "files_detail")]
    fn refused_reverts_keep_the_owners_reason(
        refusal: RestoreRefusal,
        reason: &str,
        detail: Option<&str>,
    ) {
        let (operation, requests) = operate(SESSION_UNREVERT, json!({}));
        let SessionRequest::Command(SessionCommand::Unrevert { reply }) =
            control_request(&requests)
        else {
            panic!("expected unrevert request")
        };
        reply.send(Ok(Restored::unreported(RestoreOutcome::Refused(refusal))));
        assert_eq!(
            answered(operation).unwrap(),
            json!({"status": "refused", "reason": reason, "detail": detail})
        );
    }

    #[test]
    fn live_switch_cannot_bypass_the_hosts_model_policy() {
        let policy = ModelPolicy::new(&[], &[SELECTED_SPEC.into()]).unwrap();
        let switch = json!({"model": SELECTED_SPEC, "taskId": TASK});
        let (operation, requests) = operate_under(LIVE_SWITCH, switch.clone(), &policy);
        let mut test = TestServer::with_session();
        Arc::get_mut(&mut test.server.params).unwrap().model_policy = Arc::new(policy);
        send(&mut test, LIVE_SWITCH, switch);

        assert_eq!(refusal(operation.err().unwrap()), MODEL_NOT_ALLOWED);
        assert!(requests.is_empty());
        assert_eq!(test.next_message()["error"]["data"], MODEL_NOT_ALLOWED);
    }

    #[test]
    fn an_empty_live_switch_does_not_reach_the_owner() {
        let (operation, requests) = operate(LIVE_SWITCH, json!({}));
        assert_eq!(refusal(operation.err().unwrap()), EMPTY_SWITCH);
        assert!(requests.is_empty());
    }

    #[test]
    fn every_new_control_requires_initialization() {
        let mut test = TestServer::with_session();
        test.server
            .connections
            .get_mut(&ConnectionId::TEST)
            .unwrap()
            .client = None;
        for method in [
            WORKFLOW_CONTROL,
            AUTOMATION_CONTROL,
            GOAL_CONTROL,
            AUTOPILOT_CONTROL,
            SESSION_REVERT,
            SESSION_UNREVERT,
            LIVE_SWITCH,
            RETRY_NOW,
        ] {
            send(&mut test, method, json!({}));
            assert_eq!(test.next_message()["error"]["message"], INITIALIZE_FIRST);
        }
    }
}
