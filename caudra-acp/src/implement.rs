//! `_caudra/session/implementPlan`: a client implements the plan a session finished in Plan, as
//! the TUI's Plan complete form does, in the session itself or in a fresh one.

use std::future::Future;
use std::pin::Pin;

use agent_client_protocol_schema::v1::{Error as AcpError, SessionId};
use caudra_agent::session::control::{
    HostImplemented, ModeModel, PlanImplementation, QueueAdmission, QueueOutcome, QueuePrompt,
    QueueRequest, SessionCommand,
};
use caudra_agent::tools::native::plan::{self, PlanTarget, PlanWriteResult};
use caudra_agent::{AgentInput, AgentMode, PromptAdmission};
use caudra_storage::sessions::StoredMode;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::dispatch::{SelectedSetting, apply_setting, ext_response};
use crate::errors::{control_error, internal, invalid_params, no_plan, parse_params};
use crate::locked;
use crate::native::HostIntents;
use crate::outbound::Caller;
use crate::owner::tell;
use crate::server::Server;
use crate::session::SessionState;
use crate::turn::refused;

pub(crate) const SESSION_IMPLEMENT_PLAN: &str = "_caudra/session/implementPlan";
/// Offered beside the task queue, to the structured clients that build controls on a session, so
/// what plain clients are told stays as it was.
pub(crate) const IMPLEMENT_PLAN_FEATURE: &str = "session/implementPlan";

type Pending<T> = Pin<Box<dyn Future<Output = Result<T, AcpError>> + Send>>;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImplementPlan {
    session_id: SessionId,
    /// Starts a fresh session on the plan rather than implementing it in this one.
    #[serde(default)]
    clear_context: bool,
}

/// For a fresh session, the session and why the plan did not come over whole, when it did not.
#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct Implemented {
    #[serde(skip_serializing_if = "Option::is_none")]
    session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    warning: Option<String>,
}

impl Server {
    /// Answered once the run that implements the plan was admitted, in this session or a fresh
    /// one. The session runs its next prompts in Build either way, as the TUI's form leaves it.
    pub(crate) fn implement_plan(&self, caller: Caller, raw: &Value) {
        let prepared = parse_params::<ImplementPlan>(raw).and_then(|request| {
            let state = self.attached(&request.session_id, caller.connection)?;
            let written = state.outbound.claim_plan().ok_or_else(no_plan)?;
            let implementing = if request.clear_context {
                self.implement_fresh(state, &caller, written)
            } else {
                Ok(self.implement_here(state, &caller, written))
            };
            if implementing.is_err() {
                state.outbound.release_plan();
            }
            Ok((state, implementing?))
        });
        let (state, implementing) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let outbound = state.outbound.clone();
        state.owner.dispatch(async move {
            let answer = implementing.await;
            match &answer {
                Ok(_) => outbound.plan_settled(),
                Err(_) => outbound.release_plan(),
            }
            outbound.reply(
                caller,
                answer.and_then(|implemented| ext_response(&implemented)),
            );
        });
    }

    /// Switches the session to Build, then queues the plan as its next prompt.
    fn implement_here(
        &self,
        state: &SessionState,
        caller: &Caller,
        written: PlanWriteResult,
    ) -> Pending<Implemented> {
        let to_build = self.to_build(state);
        let controller = locked(&state.pending)
            .turns
            .controller(caller.connection, &state.outbound);
        let mut input = state.input(String::new(), Vec::new(), None);
        let control = state.owner.detached_control();
        Box::pin(async move {
            let written = plan::held_plan(written).await;
            to_build.await?;
            implementing(&mut input, written.target(), written.content());
            let QueueAdmission { outcome, .. } = tell(control.as_ref(), move |reply| {
                SessionCommand::Queue(QueueRequest::Submit {
                    prompt: QueuePrompt::Prepared(Box::new(input)),
                    admission: PromptAdmission::Queue,
                    controller: Some(controller),
                    plan_choice: None,
                    reply,
                })
            })
            .await
            .map_err(control_error)?;
            match outcome {
                QueueOutcome::Refused(reason) => Err(refused(reason)),
                _ => Ok(Implemented::default()),
            }
        })
    }

    /// Starts the plan in a fresh session as the host's front end does, then leaves this one in
    /// Build.
    fn implement_fresh(
        &self,
        state: &SessionState,
        caller: &Caller,
        written: PlanWriteResult,
    ) -> Result<Pending<Implemented>, AcpError> {
        let policy = self
            .connections
            .get(&caller.connection)
            .and_then(|connection| connection.policy_source.clone());
        let intents = self.node_intents(state).under(policy);
        let target = intents
            .plan(written.target().clone())
            .map_err(|refusal| invalid_params(&refusal))?;
        let to_build = self.to_build(state);
        let mut input = state.input(String::new(), Vec::new(), None);
        Ok(Box::pin(async move {
            let written = plan::held_plan(written).await;
            let content = written.content().to_owned();
            implementing(&mut input, &target, &content);
            let plan = PlanImplementation {
                header: plan::implement_header(&target),
                target,
                content,
            };
            let HostImplemented { session, warning } = intents
                .implement(input, plan)
                .await
                .map_err(|refusal| internal(&refusal))?;
            to_build.await?;
            Ok(Implemented {
                session_id: Some(session.to_string()),
                warning,
            })
        }))
    }

    /// Once awaited, switches the session to Build as a client's mode pick does, and resolves
    /// when every attached client heard it.
    fn to_build(&self, state: &SessionState) -> Pending<()> {
        let session = state.id();
        let control = state.owner.detached_control();
        let events = self.events.clone();
        let outbound = state.outbound.clone();
        Box::pin(async move {
            let selected = tell(control.as_ref(), |reply| SessionCommand::SetMode {
                mode: StoredMode::Build,
                plan: None,
                model: ModeModel::Remembered,
                reply,
            })
            .await
            .map(|selected| SelectedSetting::Mode(Box::new(selected)))
            .map_err(control_error);
            apply_setting(events, session, outbound, None, true, selected).await
        })
    }
}

/// `input` as the run that implements `content`, the plan at `target`, opens: in Build, with the
/// plan card's Implement line over the plan.
fn implementing(input: &mut AgentInput, target: &PlanTarget, content: &str) {
    input.message = format!("{}\n\n{content}", plan::implement_header(target));
    input.mode = AgentMode::Build;
    input.plan = Some(target.clone());
}
