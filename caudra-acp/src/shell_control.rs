//! Stops a session's foreground shell command, or moves it to the background,
//! by the call that started it.

use std::future::Future;

use agent_client_protocol_schema::v1::{Error as AcpError, SessionId};
use caudra_agent::TaskCard;
use caudra_agent::background::{ForegroundRefusal, ShellExecutions, ShellSnapshot, job_subagent};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::dispatch::ext_response;
use crate::errors::{conflict, invalid_target, parse_params};
use crate::outbound::Caller;
use crate::server::Server;

pub(crate) const SHELL_STOP: &str = "_caudra/shell/stop";
pub(crate) const SHELL_BACKGROUND: &str = "_caudra/shell/background";
pub(crate) const SHELL_CONTROL_FEATURE: &str = "shell/control";
const UNKNOWN_CALL: &str = "no shell command of the session came from that call";
const SETTLED_KIND: &str = "settled";
const IN_BACKGROUND_KIND: &str = "inBackground";
const UNMOVABLE_KIND: &str = "unmovable";
const STAYED_KIND: &str = "stayed";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ShellRequest {
    session_id: SessionId,
    tool_call_id: String,
    subagent_id: Option<String>,
}

/// The execution the call `tool_call_id` started in the conversation of
/// `subagent_id`, the session's own when absent. A running one comes before
/// one that settled.
fn execution(
    shells: &ShellSnapshot,
    cards: &[TaskCard],
    tool_call_id: &str,
    subagent_id: Option<&str>,
) -> Option<String> {
    shells
        .executions
        .iter()
        .map(|view| &view.record)
        .find(|record| {
            record.call_id == tool_call_id
                && job_subagent(&record.owner.job, cards).as_deref() == subagent_id
        })
        .map(|record| record.execution_id.clone())
}

fn unknown_call(tool_call_id: &str) -> AcpError {
    invalid_target(&format!("{UNKNOWN_CALL}: {tool_call_id}"))
}

fn refused(refusal: ForegroundRefusal, tool_call_id: &str) -> AcpError {
    let kind = match refusal {
        ForegroundRefusal::Unknown => return unknown_call(tool_call_id),
        ForegroundRefusal::Settled => SETTLED_KIND,
        ForegroundRefusal::InBackground => IN_BACKGROUND_KIND,
        ForegroundRefusal::Unmovable => UNMOVABLE_KIND,
        ForegroundRefusal::Stayed(_) => STAYED_KIND,
    };
    conflict(&refusal.to_string(), kind)
}

impl Server {
    /// Stops a running foreground shell command and nothing else: its call
    /// ends cancelled and the turn goes on.
    pub(crate) fn shell_stop(&self, caller: Caller, raw: &Value) {
        self.shell_control(caller, raw, |shells, execution_id| async move {
            shells.stop_foreground(&execution_id).map(|()| json!({}))
        });
    }

    /// Moves a running foreground shell command to the background, and
    /// answers the task it runs on.
    pub(crate) fn shell_background(&self, caller: Caller, raw: &Value) {
        self.shell_control(caller, raw, |shells, execution_id| async move {
            shells
                .move_to_background(&execution_id)
                .await
                .map(|task_id| json!({ "taskId": task_id }))
        });
    }

    /// Answers the request for the shell command `raw` names with what
    /// `operation` makes of it, in a session the caller is attached to.
    fn shell_control<F>(
        &self,
        caller: Caller,
        raw: &Value,
        operation: impl FnOnce(ShellExecutions, String) -> F,
    ) where
        F: Future<Output = Result<Value, ForegroundRefusal>> + Send + 'static,
    {
        let request = match parse_params::<ShellRequest>(raw) {
            Ok(request) => request,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let state = match self.attached(&request.session_id, caller.connection) {
            Ok(state) => state,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let background = state.owner.background();
        let Some((shells, execution_id)) = background.and_then(|background| {
            let shells = background.shells().clone();
            let execution_id = execution(
                &shells.snapshot(),
                background.snapshot().cards(),
                &request.tool_call_id,
                request.subagent_id.as_deref(),
            )?;
            Some((shells, execution_id))
        }) else {
            return self.respond(caller, Err(unknown_call(&request.tool_call_id)));
        };
        let outbound = state.outbound.clone();
        let operating = operation(shells, execution_id);
        smol::spawn(async move {
            let result = operating
                .await
                .map_err(|refusal| refused(refusal, &request.tool_call_id));
            outbound.reply(caller, result.and_then(|answer| ext_response(&answer)));
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use agent_client_protocol_schema::v1::ErrorCode;
    use caudra_agent::background::{ShellOutputView, ShellView};
    use caudra_storage::background::{JobKind, JobOwner};
    use caudra_storage::shell_history::{
        ShellExecutionOwner, ShellExecutionRecord, ShellExecutionState,
    };
    use test_case::test_case;

    use super::*;
    use crate::child_work::tests::{CALL, RUNNING, shell_card};
    use crate::errors::{DATA_KIND, unknown_session};
    use crate::test_support::{FIXTURE_SESSION_ID, PROMPT_ID, TestServer, web_fixture};

    const JSONRPC_VERSION: &str = "2.0";
    const RUNNING_ID: &str = "execution-running";
    const SETTLED_ID: &str = "execution-settled";
    const SUBAGENT_ID: &str = "execution-subagent";
    const SUBAGENT: &str = "tsk_explore-1";
    const SUBAGENT_INVOCATION: &str = "invocation-agent";
    const OTHER_CALL: &str = "toolu_other";
    const TASK_ID: &str = "tsk_shell-cargo-test";
    const REASON: &str = "background work is stopped";

    fn view(execution_id: &str, job: JobOwner, state: ShellExecutionState) -> Arc<ShellView> {
        Arc::new(ShellView {
            record: ShellExecutionRecord {
                execution_id: execution_id.into(),
                owner: ShellExecutionOwner {
                    job,
                    task_id: None,
                    workflow: None,
                },
                call_id: CALL.into(),
                command: String::new(),
                command_truncated: false,
                workdir: String::new(),
                remote: None,
                timeout_ms: None,
                created_at_ms: 0,
                finished_at_ms: None,
                state,
                started: true,
                reason: None,
                eta: None,
            },
            output: ShellOutputView::Missing,
            history_error: None,
        })
    }

    fn shells() -> ShellSnapshot {
        let subagent = JobOwner::Child {
            invocation_id: SUBAGENT_INVOCATION.into(),
        };
        ShellSnapshot {
            executions: vec![
                view(RUNNING_ID, JobOwner::Main, ShellExecutionState::Running),
                view(SUBAGENT_ID, subagent, ShellExecutionState::Running),
                view(SETTLED_ID, JobOwner::Main, ShellExecutionState::Succeeded),
            ],
            ..ShellSnapshot::default()
        }
    }

    fn cards() -> Vec<TaskCard> {
        vec![TaskCard {
            kind: JobKind::Agent,
            task_id: SUBAGENT.into(),
            invocation_id: SUBAGENT_INVOCATION.into(),
            ..shell_card(RUNNING, None)
        }]
    }

    #[test_case(CALL, None, Some(RUNNING_ID) ; "the_running_one_of_the_session")]
    #[test_case(CALL, Some(SUBAGENT), Some(SUBAGENT_ID) ; "the_one_in_the_subagent")]
    #[test_case(OTHER_CALL, None, None ; "none_for_a_call_that_ran_none")]
    #[test_case(CALL, Some(OTHER_CALL), None ; "none_in_another_conversation")]
    fn a_call_names_the_execution_it_started(
        tool_call_id: &str,
        subagent_id: Option<&str>,
        expected: Option<&str>,
    ) {
        let found = execution(&shells(), &cards(), tool_call_id, subagent_id);

        assert_eq!(found.as_deref(), expected);
    }

    #[test_case(ForegroundRefusal::Settled, SETTLED_KIND ; "settled")]
    #[test_case(ForegroundRefusal::InBackground, IN_BACKGROUND_KIND ; "in_background")]
    #[test_case(ForegroundRefusal::Unmovable, UNMOVABLE_KIND ; "unmovable")]
    #[test_case(ForegroundRefusal::Stayed(REASON.into()), STAYED_KIND ; "stayed")]
    fn a_refusal_is_a_conflict_of_its_kind(refusal: ForegroundRefusal, kind: &str) {
        let text = refusal.to_string();

        let error = refused(refusal, CALL);

        assert_eq!(error.code, ErrorCode::InvalidRequest);
        assert_eq!(error.message, text);
        assert_eq!(error.data.unwrap()[DATA_KIND], kind);
    }

    #[test]
    fn an_execution_gone_since_is_an_unknown_call() {
        let error = refused(ForegroundRefusal::Unknown, CALL);

        assert_eq!(error.code, ErrorCode::InvalidParams);
        assert!(error.message.starts_with(UNKNOWN_CALL), "{}", error.message);
    }

    fn request(method: &str, params: Value) -> Value {
        json!({"jsonrpc": JSONRPC_VERSION, "id": PROMPT_ID, "method": method, "params": params})
    }

    #[test_case(SHELL_STOP ; "stop")]
    #[test_case(SHELL_BACKGROUND ; "background")]
    fn a_connection_not_attached_controls_no_shell(method: &str) {
        let mut test = TestServer::with_session();
        let (stranger, frames) = test.connect();

        Server::handle_message(
            &mut test.server,
            stranger,
            request(method, json!({"sessionId": test.sid, "toolCallId": CALL})),
        );

        let errors: Vec<Value> = frames
            .drain()
            .map(|frame| frame.message()["error"].clone())
            .collect();
        let unknown = serde_json::to_value(unknown_session(&test.sid)).unwrap();
        assert_eq!(errors, [unknown]);
    }

    #[test_case(SHELL_STOP ; "stop")]
    #[test_case(SHELL_BACKGROUND ; "background")]
    fn a_session_without_shells_has_no_call_to_control(method: &str) {
        let mut test = TestServer::with_session();

        test.server.handle_message(request(
            method,
            json!({"sessionId": test.sid, "toolCallId": CALL}),
        ));

        let error = test.next_message()["error"].clone();
        assert_eq!(error["code"], i32::from(ErrorCode::InvalidParams));
        assert!(
            error["message"].as_str().unwrap().starts_with(UNKNOWN_CALL),
            "{error}"
        );
    }

    #[test]
    fn shell_control_speaks_what_the_web_client_reads() {
        let params =
            json!({"sessionId": FIXTURE_SESSION_ID, "toolCallId": CALL, "subagentId": SUBAGENT});
        parse_params::<ShellRequest>(&request(SHELL_STOP, params.clone())).unwrap();
        let conflict =
            serde_json::to_value(refused(ForegroundRefusal::InBackground, CALL)).unwrap();

        web_fixture("shell-control", &params);
        web_fixture("shell-background-result", &json!({ "taskId": TASK_ID }));
        web_fixture("shell-control-conflict", &conflict);
    }
}
