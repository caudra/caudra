use std::borrow::Cow;
use std::path::Path;
use std::time::Duration;

use caudra_storage::background::{BackgroundCursor, JobOwner, MAX_HISTORY_PAGE};
use caudra_storage::id::{CommissionId, Task, canonical_slug};
use caudra_storage::messages::MAX_GUIDANCE_BYTES;
use futures_lite::future;
use serde_json::{Map, Value, json};
use smol::Timer;

use crate::{
    GuidanceOrigin, PeerOutput, TaskCard, ToolOutput,
    background::{GuidanceAttachments, MAX_REQUEST_BYTES, guidance_queued},
    code::messaging::turned_on,
    tools::{
        DescriptionContext, TASK_CONTROL_TOOL_NAME, ToolContext,
        native::peers::{self, COMMISSION_EFFECT, COMMISSION_NAME, CommissionCall},
        registry::{
            BoxFuture, ExecFuture, HeaderFuture, HeaderResult, ParseError, PermissionIntent,
            PermissionScopes, PlanModeAccess, Tool, ToolEffect, ToolError, ToolExecResult,
            ToolFailure, ToolInvocation,
        },
    },
};

pub const DESCRIPTION: &str = "Inspect or control jobs visible to this owner. Actions: list, status, cancel. List returns resident jobs and a bounded history page; pass next as before to read older history. Use status when details are needed, not as a polling loop. With agent messaging, list also returns the commissions you requested from other agents in a separate commissions section; pass its next as commissions_before to read older ones. status and cancel also take a commission's com_ id, which the messaging hub answers.";
const PROMOTION_GUIDANCE: &str =
    "The background action promotes a running foreground task without restarting it.";
const GUIDE_GUIDANCE: &str = "The guide action sends a running agent task a message, such as updated requirements or a reply to its report, which it reads at its next step; interrupt stops its current turn and its jobs first. Guidance it never reads comes back with its result. A commission's com_ id takes guidance of at most 4 KiB, which its assignee reads at its next step.";
const PROMOTION_DENIED: &str = "task promotion requires a session that supports background tasks";
const GUIDANCE_DENIED: &str = "guidance requires a session that runs agent tasks";
const UNSUPPORTED_SESSION: &str = "task controls require a supported session";
const GUIDANCE_RECEIPT: &str = "Accepted, not yet read: the task reads it at its next step. Guidance it never reads comes back with its result.";
const MESSAGE_REQUIRED: &str = "guide requires a nonempty message";
const MESSAGE_TOO_LARGE: &str = "guidance message is too large";
const GUIDE_FIELDS_REQUIRE_GUIDE: &str = "message and interrupt require guide";
const INTERRUPT_NOT_BOOLEAN: &str = "interrupt must be a boolean";
const GUIDE: &str = "guide";
const REPLACE: &str = "replace";
const GUIDANCE_QUEUED: &str = "queued";
const GUIDANCE_REPLACING: &str = "replacing";
const COMMISSION_ID_PREFIX: &str = "com_";
const COMMISSIONS_BEFORE: &str = "commissions_before";
const COMMISSIONS_FIELD: &str = "commissions";
const NEXT_FIELD: &str = "next";
const ERROR_FIELD: &str = "error";
const INVALID_COMMISSION_ID: &str = "a com_ task_id must be a whole commission id";
const INVALID_COMMISSIONS_CURSOR: &str =
    "commissions_before must be the commission id list returned as commissions.next";
const CURSOR_REQUIRES_LIST: &str = "history cursor and limit require list";
/// The reason the assignee reads when the requester cancels through `task_control`.
const COMMISSION_CANCEL_REASON: &str = "The requester cancelled the commission.";
const COMMISSION_IN_BACKGROUND: &str = "A commission always runs in the background on its assignee, so there is nothing to promote. Its outcome arrives as a message.";
const COMMISSIONS_TIMEOUT: Duration = Duration::from_secs(5);
const COMMISSIONS_TIMED_OUT: &str = "the messaging hub did not answer in time";
const COMMISSION_DISABLED: &str =
    "commissions are unavailable: the profile or `disabled_tools` turns off the `commission` tool";
/// The actions that only report on jobs, so their cards fold like any lookup's.
const READ_ACTIONS: &[&str] = &["list", "status"];

pub fn configure_execution(definition: &mut Value, promote: bool) {
    definition["description"] = if promote {
        json!(main_description())
    } else {
        json!(DESCRIPTION)
    };
    definition["input_schema"] = schema(promote);
}

fn main_description() -> String {
    format!("{DESCRIPTION} {PROMOTION_GUIDANCE} {GUIDE_GUIDANCE}")
}

fn schema(promote: bool) -> Value {
    let mut schema = json!({"type":"object","additionalProperties":false,"properties":{
        "action":{"type":"string","enum":["list", "status", "cancel"]},
        "task_id":{"type":"string","description":"Required except for list."},
        "before":{"type":"object","additionalProperties":false,"properties":{"sequence":{"type":"integer","minimum":0},"invocation_id":{"type":"string"}},"required":["sequence","invocation_id"],"description":"History cursor returned as next by list."},
        "limit":{"type":"integer","minimum":1,"maximum":MAX_HISTORY_PAGE},
        "commissions_before":{"type":"string","description":"Commission cursor returned as commissions.next by list."}
    },"required":["action"]});
    if promote {
        let properties = &mut schema["properties"];
        properties["action"]["enum"] = json!(["list", "status", "cancel", "background", GUIDE]);
        properties["message"] = json!({"type":"string","minLength":1,"maxLength":MAX_REQUEST_BYTES,"description":"Required for guide."});
        properties["interrupt"] = json!({"type":"boolean","default":false,"description":"guide only: stop the task's current turn and its jobs, then run its next turn on this message."});
    }
    schema
}

pub struct TaskControl;
struct ControlCall {
    action: String,
    task_id: Option<String>,
    before: Option<BackgroundCursor>,
    limit: usize,
    message: Option<String>,
    interrupt: bool,
    commission: Option<Commissioned>,
    commissions_before: Option<CommissionId>,
}

/// A call on a commission, which only the messaging hub answers.
enum Commissioned {
    /// Held to the `commission` tool's rules, as that tool's call.
    Call(CommissionCall),
    Background,
}

impl Tool for TaskControl {
    fn name(&self) -> &str {
        TASK_CONTROL_TOOL_NAME
    }
    fn description(&self, _: &DescriptionContext) -> Cow<'_, str> {
        Cow::Owned(main_description())
    }
    fn schema(&self) -> Value {
        schema(true)
    }
    fn parse(&self, input: &Value) -> Result<Box<dyn ToolInvocation>, ParseError> {
        let object = input
            .as_object()
            .ok_or_else(|| ParseError::custom("task control input must be an object"))?;
        if object.keys().any(|key| {
            !matches!(
                key.as_str(),
                "action"
                    | "task_id"
                    | "before"
                    | "limit"
                    | "message"
                    | "interrupt"
                    | COMMISSIONS_BEFORE
            )
        }) {
            return Err(ParseError::custom("unknown task control field"));
        }
        let action = input
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| ParseError::custom("action is required"))?;
        if !matches!(action, "list" | "status" | "cancel" | "background" | GUIDE) {
            return Err(ParseError::custom("unknown task action"));
        }
        if action != GUIDE && (input.get("message").is_some() || input.get("interrupt").is_some()) {
            return Err(ParseError::custom(GUIDE_FIELDS_REQUIRE_GUIDE));
        }
        let message = input
            .get("message")
            .and_then(Value::as_str)
            .filter(|message| !message.trim().is_empty());
        if action == GUIDE && message.is_none() {
            return Err(ParseError::custom(MESSAGE_REQUIRED));
        }
        if message.is_some_and(|message| message.len() > MAX_REQUEST_BYTES) {
            return Err(ParseError::custom(MESSAGE_TOO_LARGE));
        }
        let interrupt = match input.get("interrupt") {
            None => false,
            Some(value) => value
                .as_bool()
                .ok_or_else(|| ParseError::custom(INTERRUPT_NOT_BOOLEAN))?,
        };
        let raw_id = input.get("task_id").and_then(Value::as_str);
        let task_id = raw_id.map(canonical_slug::<Task>);
        if action != "list" && task_id.is_none() {
            return Err(ParseError::custom("task_id is required"));
        }
        let commission = match raw_id {
            Some(id) if action != "list" && id.starts_with(COMMISSION_ID_PREFIX) => {
                let id = id
                    .parse::<CommissionId>()
                    .map_err(|_| ParseError::custom(INVALID_COMMISSION_ID))?;
                Some(match (action, message) {
                    ("status", _) => Commissioned::Call(CommissionCall::Show(id)),
                    ("cancel", _) => Commissioned::Call(CommissionCall::Cancel(
                        id,
                        COMMISSION_CANCEL_REASON.into(),
                    )),
                    (GUIDE, Some(message)) if message.len() <= MAX_GUIDANCE_BYTES => {
                        Commissioned::Call(CommissionCall::Guide {
                            commission: id,
                            text: message.into(),
                            interrupt,
                        })
                    }
                    (GUIDE, _) => return Err(ParseError::custom(MESSAGE_TOO_LARGE)),
                    _ => Commissioned::Background,
                })
            }
            _ => None,
        };
        let commissions_before = input
            .get(COMMISSIONS_BEFORE)
            .map(|value| {
                value
                    .as_str()
                    .filter(|id| id.starts_with(COMMISSION_ID_PREFIX))
                    .and_then(|id| id.parse::<CommissionId>().ok())
                    .ok_or_else(|| ParseError::custom(INVALID_COMMISSIONS_CURSOR))
            })
            .transpose()?;
        let before = input
            .get("before")
            .map(|value| serde_json::from_value::<BackgroundCursor>(value.clone()))
            .transpose()
            .map_err(|error| ParseError::custom(error.to_string()))?;
        let limit = match input.get("limit") {
            None => MAX_HISTORY_PAGE,
            Some(value) => value
                .as_u64()
                .filter(|limit| (1..=MAX_HISTORY_PAGE as u64).contains(limit))
                .ok_or_else(|| ParseError::custom("invalid history page limit"))?
                as usize,
        };
        if action != "list"
            && (before.is_some() || commissions_before.is_some() || input.get("limit").is_some())
        {
            return Err(ParseError::custom(CURSOR_REQUIRES_LIST));
        }
        Ok(Box::new(ControlCall {
            action: action.into(),
            task_id,
            before,
            limit,
            message: message.map(str::to_owned),
            interrupt,
            commission,
            commissions_before,
        }))
    }
}

impl ToolInvocation for ControlCall {
    fn start_header(&self, _root: &Path) -> HeaderFuture {
        let verb = match self.interrupt {
            true => REPLACE,
            false => &self.action,
        };
        HeaderFuture::Ready(HeaderResult::plain(match &self.task_id {
            Some(id) => format!("{verb} {id}"),
            None => verb.to_owned(),
        }))
    }
    fn plan_mode_access(&self) -> PlanModeAccess {
        match &self.commission {
            Some(Commissioned::Call(call)) => call.plan_mode_access(),
            _ => PlanModeAccess::Standard,
        }
    }
    fn call_effect(&self, registered: ToolEffect) -> ToolEffect {
        match &self.commission {
            Some(Commissioned::Call(call)) => call.call_effect(COMMISSION_EFFECT),
            Some(Commissioned::Background) => ToolEffect::ReadOnly,
            None if READ_ACTIONS.contains(&self.action.as_str()) => ToolEffect::ReadOnly,
            None => registered,
        }
    }
    fn permission_scopes<'a>(
        &'a self,
        ctx: &'a ToolContext,
    ) -> BoxFuture<'a, Option<PermissionScopes>> {
        match &self.commission {
            Some(Commissioned::Call(call)) => call.permission_scopes(ctx),
            _ => Box::pin(future::ready(None)),
        }
    }
    fn preflight<'a>(
        &'a self,
        ctx: &'a ToolContext,
    ) -> BoxFuture<'a, Result<Option<PermissionIntent>, ToolError>> {
        match &self.commission {
            Some(Commissioned::Call(_)) if !turned_on(ctx, COMMISSION_NAME) => {
                Box::pin(future::ready(Err(ToolError::new(
                    ToolFailure::Denied,
                    COMMISSION_DISABLED,
                ))))
            }
            Some(Commissioned::Call(call)) => call.preflight(ctx),
            _ => Box::pin(future::ready(Ok(None))),
        }
    }
    fn execute<'a>(mut self: Box<Self>, ctx: &'a ToolContext) -> ExecFuture<'a> {
        Box::pin(async move {
            let mut model_output = None;
            let result = async {
                match self.commission.take() {
                    Some(Commissioned::Call(call)) => {
                        model_output = Some(call.run(ctx).await?.model_value().to_string());
                        return Ok(ToolOutput::Tasks(Vec::new()));
                    }
                    Some(Commissioned::Background) => {
                        model_output = Some(
                            json!({"task_id":self.task_id,"note":COMMISSION_IN_BACKGROUND})
                                .to_string(),
                        );
                        return Ok(ToolOutput::Tasks(Vec::new()));
                    }
                    None => {}
                }
                if self.action == "background"
                    && (ctx.background.is_none()
                        || ctx
                            .jobs
                            .as_ref()
                            .is_some_and(|jobs| *jobs.owner() != JobOwner::Main))
                {
                    return Err(ToolError::new(ToolFailure::Denied, PROMOTION_DENIED));
                }
                if self.action == GUIDE {
                    let tasks = match &ctx.background {
                        Some(tasks)
                            if ctx
                                .jobs
                                .as_ref()
                                .is_none_or(|jobs| *jobs.owner() == JobOwner::Main) =>
                        {
                            tasks
                        }
                        _ => return Err(ToolError::new(ToolFailure::Denied, GUIDANCE_DENIED)),
                    };
                    let id = self.task_id.as_deref().unwrap_or_default();
                    let message = self.message.as_deref().unwrap_or_default();
                    tasks.status_async(id).await.map_err(invisible)?;
                    let (card, queued) = tasks
                        .guide(
                            id,
                            message,
                            GuidanceAttachments::default(),
                            self.interrupt,
                            GuidanceOrigin::Agent,
                            None,
                        )
                        .await?;
                    ctx.event_tx.try_send(guidance_queued(
                        card.task_id.clone(),
                        queued,
                        message,
                        self.interrupt,
                        GuidanceOrigin::Agent,
                    ));
                    let guidance = match self.interrupt {
                        true => GUIDANCE_REPLACING,
                        false => GUIDANCE_QUEUED,
                    };
                    model_output = Some(
                        json!({"task_id":card.task_id,"state":card.state,"guidance":guidance,"note":GUIDANCE_RECEIPT})
                            .to_string(),
                    );
                    return Ok(ToolOutput::Tasks(vec![card]));
                }
                if self.action == "list" {
                    let mut cards = Vec::new();
                    let mut listed = Map::new();
                    let first = self.before.is_none();
                    let lists_commissions = (first || self.commissions_before.is_some())
                        && turned_on(ctx, COMMISSION_NAME);
                    if self.commissions_before.is_none() || !first {
                        let (resident, page) = if let Some(jobs) = &ctx.jobs {
                            (
                                if first { jobs.list() } else { Vec::new() },
                                jobs.history_page(self.before, self.limit).await?,
                            )
                        } else if let Some(tasks) = &ctx.background {
                            (
                                if first { tasks.list() } else { Vec::new() },
                                tasks.history_page(self.before, self.limit).await?,
                            )
                        } else {
                            let view = ctx.job_view.as_ref().ok_or(UNSUPPORTED_SESSION)?;
                            (
                                if first { view.list() } else { Vec::new() },
                                view.history_page(self.before, self.limit).await?,
                            )
                        };
                        cards = resident;
                        for card in page.tasks {
                            if !cards
                                .iter()
                                .any(|existing| existing.invocation_id == card.invocation_id)
                            {
                                cards.push(card);
                            }
                        }
                        listed.insert(
                            "tasks".into(),
                            json!(cards.iter().map(TaskCard::model_value).collect::<Vec<_>>()),
                        );
                        listed.insert(NEXT_FIELD.into(), json!(page.next));
                    }
                    if lists_commissions {
                        listed.insert(
                            COMMISSIONS_FIELD.into(),
                            requested_commissions(ctx, self.commissions_before, self.limit).await,
                        );
                    }
                    model_output = Some(Value::Object(listed).to_string());
                    return Ok(ToolOutput::Tasks(cards));
                }
                let id = self.task_id.as_deref().unwrap_or_default();
                if self.action != "background"
                    && let Some(jobs) = &ctx.jobs
                {
                    let cards = match self.action.as_str() {
                        "list" => jobs.list(),
                        "status" => vec![jobs.status_async(id).await.map_err(invisible)?],
                        _ => {
                            jobs.status_async(id).await.map_err(invisible)?;
                            vec![jobs.cancel(id).await?]
                        }
                    };
                    return Ok(ToolOutput::Tasks(cards));
                }
                if ctx.background.is_none()
                    && let Some(view) = &ctx.job_view
                {
                    if self.action != "status" {
                        return Err(UNSUPPORTED_SESSION.into());
                    }
                    let card = view.status_async(id).await.map_err(invisible)?;
                    return Ok(ToolOutput::Tasks(vec![card]));
                }
                let tasks = ctx.background.as_ref().ok_or(UNSUPPORTED_SESSION)?;
                let cards = match self.action.as_str() {
                    "list" => tasks.list(),
                    "status" => vec![tasks.status_async(id).await.map_err(invisible)?],
                    action => {
                        tasks.status_async(id).await.map_err(invisible)?;
                        vec![match action {
                            "cancel" => tasks.cancel(id).await?,
                            _ => tasks.promote(id).await?,
                        }]
                    }
                };
                Ok(ToolOutput::Tasks(cards))
            }
            .await;
            match result {
                Ok(output) => ToolExecResult::from(Ok(output)).with_model_output(model_output),
                Err(error) => ToolExecResult::failed(error.failure, error.message),
            }
        })
    }
}

/// The commissions this session's agent requested, newest first, after
/// `before`: the section of a list the messaging hub answers. A hub that is
/// unreachable or slow, or a session without messaging, reads as the reason,
/// never as no commissions.
async fn requested_commissions(
    ctx: &ToolContext,
    before: Option<CommissionId>,
    limit: usize,
) -> Value {
    let listing = async {
        let peer = peers::session(ctx).map_err(|error| error.message)?;
        let limit = u32::try_from(limit).unwrap_or(u32::MAX);
        peer.requested_commissions(before, limit).await
    };
    let timed_out = async {
        Timer::after(COMMISSIONS_TIMEOUT).await;
        Err(COMMISSIONS_TIMED_OUT.to_owned())
    };
    match future::or(listing, timed_out).await {
        Ok((commissions, next)) => {
            let mut section = PeerOutput::Commissions { commissions }.model_value();
            section[NEXT_FIELD] = json!(next);
            section
        }
        Err(error) => json!({ ERROR_FIELD: error }),
    }
}

/// Whether a call's result may carry what another agent wrote: a commission
/// it reads or changes, or the commissions section of a list.
pub(crate) fn carries_peer_text(input: &Value, ctx: &ToolContext) -> bool {
    turned_on(ctx, COMMISSION_NAME)
        && match input.get("action").and_then(Value::as_str) {
            Some("list") => {
                input.get("before").is_none() || input.get(COMMISSIONS_BEFORE).is_some()
            }
            Some("background") => false,
            _ => input
                .get("task_id")
                .and_then(Value::as_str)
                .is_some_and(|id| id.starts_with(COMMISSION_ID_PREFIX)),
        }
}

/// A job this owner cannot see reads as one that does not exist.
fn invisible(message: String) -> ToolError {
    ToolError::new(ToolFailure::NotFound, message)
}

#[cfg(test)]
mod tests {
    use super::{
        DESCRIPTION, GUIDANCE_DENIED, GUIDE, GUIDE_FIELDS_REQUIRE_GUIDE, INTERRUPT_NOT_BOOLEAN,
        MAX_REQUEST_BYTES, MESSAGE_REQUIRED, MESSAGE_TOO_LARGE, PROMOTION_DENIED, TaskControl,
        UNSUPPORTED_SESSION, configure_execution,
    };
    use crate::background::{BackgroundTasks, JobView};
    use crate::tools::ToolEffect;
    use crate::tools::native::tests::tempdir;
    use crate::tools::registry::{Tool, ToolFailure};
    use crate::tools::schema::ToolInputErrorKind;
    use crate::tools::test_support::stub_ctx;
    use crate::{AgentMode, StoredSession};
    use caudra_storage::StateDir;
    use serde_json::{Value, json};
    use test_case::test_case;

    const GUIDANCE: &str = "Also cover the error path.";
    const UNKNOWN_TASK: &str = "shell-1";

    #[test_case(false; "shell_only")]
    #[test_case(true; "tasks_supported")]
    fn promotion_only_published_with_background_tasks(promote: bool) {
        let mut definition = json!({"name":"task_control"});
        configure_execution(&mut definition, promote);
        assert_eq!(definition.to_string().contains("background"), promote);
        assert_eq!(definition.to_string().contains("foreground"), promote);
        assert!(
            definition["description"]
                .as_str()
                .unwrap()
                .contains(DESCRIPTION)
        );
        for action in ["list", "status", "cancel"] {
            assert!(
                definition["input_schema"]["properties"]["action"]["enum"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(action))
            );
        }
    }

    #[test]
    fn promotion_without_background_tasks_is_denied() {
        smol::block_on(async {
            let ctx = stub_ctx(&AgentMode::Build);
            let call = TaskControl
                .parse(&json!({"action":"background", "task_id":"unknown"}))
                .unwrap();
            let result = call.execute(&ctx).await;
            assert_eq!(result.failure, Some(ToolFailure::Denied));
            assert_eq!(result.output.err().as_deref(), Some(PROMOTION_DENIED));
        });
    }

    /// Listing and checking fold like a file read; a cancel or a promotion
    /// keeps the effect the tool was registered with.
    #[test_case(json!({"action":"list"}) => ToolEffect::ReadOnly; "list")]
    #[test_case(json!({"action":"status", "task_id":"shell-1"}) => ToolEffect::ReadOnly; "status")]
    #[test_case(json!({"action":"cancel", "task_id":"shell-1"}) => ToolEffect::Orchestrator; "cancel")]
    #[test_case(json!({"action":"background", "task_id":"shell-1"}) => ToolEffect::Orchestrator; "background")]
    #[test_case(json!({"action":"guide", "task_id":"task-1", "message":GUIDANCE}) => ToolEffect::Orchestrator; "guide")]
    fn only_reads_take_a_read_effect(input: Value) -> ToolEffect {
        TaskControl
            .parse(&input)
            .unwrap()
            .call_effect(ToolEffect::Orchestrator)
    }

    #[test_case(false; "shell_only")]
    #[test_case(true; "tasks_supported")]
    fn guide_only_published_with_background_tasks(promote: bool) {
        let mut definition = json!({"name":"task_control"});
        configure_execution(&mut definition, promote);
        let schema = &definition["input_schema"]["properties"];
        assert_eq!(
            schema["action"]["enum"]
                .as_array()
                .unwrap()
                .contains(&json!(GUIDE)),
            promote
        );
        assert_eq!(schema.get("message").is_some(), promote);
        assert_eq!(schema.get("interrupt").is_some(), promote);
    }

    #[test_case(json!({"action":"guide", "task_id":"task-1"}), MESSAGE_REQUIRED; "missing_message")]
    #[test_case(json!({"action":"guide", "task_id":"task-1", "message":" \n"}), MESSAGE_REQUIRED; "blank_message")]
    #[test_case(json!({"action":"guide", "task_id":"task-1", "message":"x".repeat(MAX_REQUEST_BYTES + 1)}), MESSAGE_TOO_LARGE; "oversized_message")]
    #[test_case(json!({"action":"guide", "task_id":"task-1", "message":GUIDANCE, "interrupt":"yes"}), INTERRUPT_NOT_BOOLEAN; "interrupt_not_boolean")]
    #[test_case(json!({"action":"cancel", "task_id":"task-1", "message":GUIDANCE}), GUIDE_FIELDS_REQUIRE_GUIDE; "message_on_cancel")]
    #[test_case(json!({"action":"status", "task_id":"task-1", "interrupt":true}), GUIDE_FIELDS_REQUIRE_GUIDE; "interrupt_on_status")]
    fn malformed_guidance_is_refused(input: Value, expected: &str) {
        let error = TaskControl.parse(&input).err().unwrap();
        assert!(matches!(&error.kind, ToolInputErrorKind::Custom { detail } if detail == expected));
    }

    /// A context that only views the session's jobs lists and inspects them,
    /// and has nothing to cancel with.
    #[test_case(json!({"action":"list"}), None; "list")]
    #[test_case(json!({"action":"status", "task_id":UNKNOWN_TASK}), Some(ToolFailure::NotFound); "status")]
    #[test_case(json!({"action":"cancel", "task_id":UNKNOWN_TASK}), Some(ToolFailure::Other); "cancel")]
    fn a_job_view_only_reads(input: Value, failure: Option<ToolFailure>) {
        smol::block_on(async {
            let root = tempdir();
            let dir = StateDir::from_path(root.path().to_owned());
            let mut session = StoredSession::new(GUIDANCE, root.path().to_str().unwrap());
            session.save(&dir).unwrap();
            let tasks = BackgroundTasks::spawn(dir, session.id).await.unwrap();
            let mut ctx = stub_ctx(&AgentMode::Build);
            ctx.job_view = Some(JobView::new(tasks.main_scope()));
            let result = TaskControl.parse(&input).unwrap().execute(&ctx).await;
            assert_eq!(result.failure, failure);
            if failure == Some(ToolFailure::Other) {
                assert_eq!(result.output.err().as_deref(), Some(UNSUPPORTED_SESSION));
            }
            tasks.shutdown().await.unwrap();
        });
    }

    #[test]
    fn guidance_without_background_tasks_is_denied() {
        smol::block_on(async {
            let ctx = stub_ctx(&AgentMode::Build);
            let call = TaskControl
                .parse(&json!({"action":"guide", "task_id":"task-1", "message":GUIDANCE}))
                .unwrap();
            let result = call.execute(&ctx).await;
            assert_eq!(result.failure, Some(ToolFailure::Denied));
            assert_eq!(result.output.err().as_deref(), Some(GUIDANCE_DENIED));
        });
    }
}

#[cfg(all(test, unix))]
mod commission_tests {
    use std::fs::Permissions;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    use caudra_config::MessagingConfig;
    use caudra_config::spaces::SpaceContext;
    use caudra_storage::StateDir;
    use caudra_storage::messages::{CommissionState, MAX_GUIDANCE_BYTES, ReportKind};
    use serde_json::{Value, json};
    use tempfile::{Builder, TempDir};
    use test_case::test_case;

    use super::{
        COMMISSION_CANCEL_REASON, COMMISSION_DISABLED, COMMISSION_IN_BACKGROUND, COMMISSIONS_FIELD,
        CURSOR_REQUIRES_LIST, ERROR_FIELD, INVALID_COMMISSION_ID, INVALID_COMMISSIONS_CURSOR,
        MESSAGE_TOO_LARGE, NEXT_FIELD, TaskControl, carries_peer_text,
    };
    use crate::background::BackgroundTasks;
    use crate::peers::hub::{HubHistory, MailRouter, RouterOptions, SqliteMailStore, attach_local};
    use crate::peers::mail::SenderNode;
    use crate::peers::{PeerHost, PeerSession};
    use crate::spaces::tests::space;
    use crate::tools::native::peers::{CommissionTool, READ_ONLY_COMMISSION, UNAVAILABLE};
    use crate::tools::registry::{PermissionIntent, Tool, ToolExecResult, ToolFailure};
    use crate::tools::schema::ToolInputErrorKind;
    use crate::tools::test_support::stub_ctx;
    use crate::tools::{
        TASK_CONTROL_TOOL_NAME, ToolContext, ToolEffect, ToolFilter, ToolRegistry, native,
    };
    use crate::{AgentMode, StoredSession, ToolOutput};

    const REQUESTER: &str = "peer_planner";
    const ASSIGNEE: &str = "peer_builder";
    const ASSIGNEE_TARGET: &str = "@peer_builder";
    const OUTSIDER: &str = "peer_outsider";
    const HUB: &str = "hub";
    const TEXT: &str = "Fix the flaky linker step";
    const NOTE: &str = "Half the linker flags are checked.";
    const GUIDANCE: &str = "Also cover the error path.";
    const KEYS: [&str; 2] = ["first", "second"];
    const DIRECTORY_MODE: u32 = 0o700;
    const MALFORMED: &str = "com_not-a-commission";
    const LOCAL_TASK: &str = "shell-1";
    const LOCAL_SLUG: &str = "tsk_shell-1";
    const COMMISSION_ID: &str = "com_01m7qdst9te079p239c89w1thb";

    struct Fixture {
        directory: TempDir,
        host: PeerHost,
        requester: PeerSession,
        assignee: PeerSession,
    }

    impl Fixture {
        async fn new(linked: bool) -> Self {
            let directory = Builder::new()
                .permissions(Permissions::from_mode(DIRECTORY_MODE))
                .tempdir()
                .unwrap();
            let cwd = directory.path().canonicalize().unwrap();
            let bytes = Arc::new(AtomicUsize::new(0));
            let host = match linked {
                true => PeerHost::start_in(cwd.clone(), bytes),
                false => PeerHost::unlinked_in(cwd.clone(), bytes),
            }
            .unwrap();
            Self {
                requester: host.named(&cwd, REQUESTER).await,
                assignee: host.named(&cwd, ASSIGNEE).await,
                host,
                directory,
            }
        }

        /// The requester's context in `mode`.
        fn ctx(&self, mode: &AgentMode) -> ToolContext {
            self.ctx_of(&self.requester, mode)
        }

        fn ctx_of(&self, session: &PeerSession, mode: &AgentMode) -> ToolContext {
            let mut ctx = messaging_ctx(mode);
            ctx.session_id = Some(session.session_id().into());
            ctx
        }

        async fn request(&self, key: &str) -> String {
            self.requester
                .request_commission(ASSIGNEE_TARGET, TEXT, key, None)
                .await
                .unwrap()
                .commission
                .id
                .to_string()
        }

        /// A commission the assignee accepted and works on.
        async fn running(&self) -> String {
            let id = self.request(KEYS[0]).await;
            self.assignee
                .accept_commission(id.parse().unwrap())
                .await
                .unwrap();
            id
        }

        /// Local jobs for the requester's context, so a list has a local part.
        async fn with_jobs(&self, ctx: &mut ToolContext) -> BackgroundTasks {
            let owner = ctx.session_id.as_ref().unwrap().id().to_string();
            let dir = StateDir::from_path(self.directory.path().join(owner));
            let mut session = StoredSession::new(TEXT, self.directory.path().to_str().unwrap());
            session.save(&dir).unwrap();
            let tasks = BackgroundTasks::spawn(dir, session.id).await.unwrap();
            ctx.background = Some(tasks.clone());
            tasks
        }
    }

    /// A context in `mode` with the peer tools registered.
    fn messaging_ctx(mode: &AgentMode) -> ToolContext {
        let mut ctx = stub_ctx(mode);
        let registry = Arc::new(ToolRegistry::new());
        native::register(&registry).unwrap();
        ctx.registry = registry;
        ctx
    }

    async fn control(ctx: &ToolContext, input: Value) -> ToolExecResult {
        TaskControl.parse(&input).unwrap().execute(ctx).await
    }

    /// The model's JSON, after checking the cards stayed task cards.
    fn model_of(result: ToolExecResult) -> Value {
        assert!(!result.is_error, "{:?}", result.output.err());
        assert!(matches!(result.output, Ok(ToolOutput::Tasks(_))));
        serde_json::from_str(&result.model_output.unwrap()).unwrap()
    }

    fn refusal(input: Value) -> String {
        match TaskControl.parse(&input).err().unwrap().kind {
            ToolInputErrorKind::Custom { detail } => detail,
            kind => panic!("{kind:?}"),
        }
    }

    #[test_case(json!({"action":"status","task_id":MALFORMED}), INVALID_COMMISSION_ID; "malformed_status")]
    #[test_case(json!({"action":"cancel","task_id":MALFORMED}), INVALID_COMMISSION_ID; "malformed_cancel")]
    #[test_case(json!({"action":"guide","task_id":MALFORMED,"message":GUIDANCE}), INVALID_COMMISSION_ID; "malformed_guide")]
    #[test_case(json!({"action":"background","task_id":MALFORMED}), INVALID_COMMISSION_ID; "malformed_background")]
    #[test_case(json!({"action":"guide","task_id":COMMISSION_ID,"message":"g".repeat(MAX_GUIDANCE_BYTES + 1)}), MESSAGE_TOO_LARGE; "guidance_over_the_commission_limit")]
    #[test_case(json!({"action":"list","commissions_before":LOCAL_SLUG}), INVALID_COMMISSIONS_CURSOR; "a_cursor_that_is_no_commission")]
    #[test_case(json!({"action":"status","task_id":COMMISSION_ID,"commissions_before":COMMISSION_ID}), CURSOR_REQUIRES_LIST; "a_cursor_outside_list")]
    fn a_malformed_commission_call_is_refused_before_any_lookup(input: Value, expected: &str) {
        assert_eq!(refusal(input), expected);
    }

    /// A `com_` id goes to the hub even where no messaging runs, and never
    /// to the local jobs; every other id stays local.
    #[test_case(COMMISSION_ID, true; "a_commission_goes_to_the_hub")]
    #[test_case(LOCAL_SLUG, false; "a_task_id_stays_local")]
    #[test_case(LOCAL_TASK, false; "a_bare_slug_stays_local")]
    fn an_id_is_routed_by_its_prefix(task_id: &str, commission: bool) {
        smol::block_on(async {
            let fixture = Fixture::new(true).await;
            let mut ctx = fixture.ctx(&AgentMode::Build);
            let tasks = fixture.with_jobs(&mut ctx).await;
            ctx.session_id = None;
            let result = control(&ctx, json!({"action":"status","task_id":task_id})).await;
            assert_eq!(result.failure, Some(ToolFailure::NotFound));
            assert_eq!(result.output.unwrap_err() == UNAVAILABLE, commission);
            tasks.shutdown().await.unwrap();
        });
    }

    #[test]
    fn task_control_hides_foreign_commissions() {
        smol::block_on(async {
            let fixture = Fixture::new(false).await;
            let cwd = fixture.directory.path();
            let state = PeerHost::test_state(cwd);
            let hub = MailRouter::with_history(
                SqliteMailStore::open(&state).unwrap(),
                SenderNode {
                    id: HUB.into(),
                    label: HUB.into(),
                },
                RouterOptions::default(),
                HubHistory::open(&state, &MessagingConfig::default()).unwrap(),
            );
            attach_local(&hub, &fixture.host).unwrap();
            let id = fixture.request(KEYS[0]).await;
            let other = SpaceContext::enter(&state, None, space(&state, HUB)).unwrap();
            let outsiders = [
                fixture.host.named(cwd, OUTSIDER).await,
                fixture.host.named_in(cwd, ASSIGNEE, other).await,
            ];
            for outsider in &outsiders {
                let ctx = fixture.ctx_of(outsider, &AgentMode::Build);
                for mut input in [
                    json!({"action":"status"}),
                    json!({"action":"cancel"}),
                    json!({"action":"guide", "message": GUIDANCE}),
                ] {
                    input["task_id"] = json!(COMMISSION_ID);
                    let absent = control(&ctx, input.clone()).await;
                    input["task_id"] = json!(id);
                    let hidden = control(&ctx, input).await;
                    assert_eq!(hidden.failure, absent.failure);
                    assert_eq!(
                        hidden.output.unwrap_err(),
                        absent.output.unwrap_err().replace(COMMISSION_ID, &id)
                    );
                }
            }
            assert_eq!(
                fixture
                    .requester
                    .commission(id.parse().unwrap())
                    .await
                    .unwrap()
                    .state,
                CommissionState::Requested
            );
        });
    }

    #[test]
    fn a_status_shows_the_commission_with_its_latest_reports() {
        smol::block_on(async {
            let fixture = Fixture::new(true).await;
            let id = fixture.running().await;
            fixture
                .assignee
                .report_commission(id.parse().unwrap(), ReportKind::Question, NOTE)
                .await
                .unwrap();
            let ctx = fixture.ctx(&AgentMode::ReadOnly);
            let model = model_of(control(&ctx, json!({"action":"status","task_id":id})).await);
            assert_eq!(model["commission"]["id"], id);
            assert_eq!(
                model["commission"]["state"],
                CommissionState::InProgress.as_str()
            );
            assert_eq!(model["notes"][0]["body"], NOTE);
            assert!(model["commission"].get("requester_route").is_none());
            let live = &model["commission"]["live"];
            assert_eq!(live["attempt"], 1);
            assert!(live["claimed_ms"].is_u64() && live.get("route").is_none());
        });
    }

    /// The section lists only what this session's agent requested, pages on
    /// its own cursor, and leaves the local list as it was.
    #[test]
    fn a_list_pages_the_commissions_the_session_requested() {
        smol::block_on(async {
            let fixture = Fixture::new(true).await;
            let mut ids = Vec::new();
            for key in KEYS {
                ids.push(fixture.request(key).await);
            }
            let mut ctx = fixture.ctx(&AgentMode::Build);
            let tasks = fixture.with_jobs(&mut ctx).await;
            let first = model_of(control(&ctx, json!({"action":"list","limit":1})).await);
            assert_eq!(first["tasks"], json!([]));
            let section = &first[COMMISSIONS_FIELD];
            assert_eq!(section[COMMISSIONS_FIELD][0]["id"], ids[1]);
            assert_eq!(section[NEXT_FIELD], ids[1]);
            let rest = model_of(
                control(
                    &ctx,
                    json!({"action":"list","limit":1,"commissions_before":section[NEXT_FIELD]}),
                )
                .await,
            );
            assert!(rest.get("tasks").is_none());
            assert_eq!(rest[COMMISSIONS_FIELD][COMMISSIONS_FIELD][0]["id"], ids[0]);
            assert!(rest[COMMISSIONS_FIELD][NEXT_FIELD].is_null());
            let mut assignee = fixture.ctx_of(&fixture.assignee, &AgentMode::Build);
            let assignee_tasks = fixture.with_jobs(&mut assignee).await;
            let assigned = model_of(control(&assignee, json!({"action":"list"})).await);
            assert_eq!(assigned[COMMISSIONS_FIELD][COMMISSIONS_FIELD], json!([]));
            tasks.shutdown().await.unwrap();
            assignee_tasks.shutdown().await.unwrap();
        });
    }

    /// A hub that is down reads as a reason in the section, and the local
    /// list still answers.
    #[test]
    fn a_list_without_the_hub_keeps_the_local_list() {
        smol::block_on(async {
            let fixture = Fixture::new(false).await;
            let mut ctx = fixture.ctx(&AgentMode::Build);
            let tasks = fixture.with_jobs(&mut ctx).await;
            let model = model_of(control(&ctx, json!({"action":"list"})).await);
            assert_eq!(model["tasks"], json!([]));
            assert!(model[COMMISSIONS_FIELD].get(COMMISSIONS_FIELD).is_none());
            let reason = model[COMMISSIONS_FIELD][ERROR_FIELD].as_str().unwrap();
            assert!(!reason.is_empty());
            tasks.shutdown().await.unwrap();
        });
    }

    /// The requester's cancel withdraws the commission and mails it no
    /// outcome of its own.
    #[test]
    fn a_cancel_withdraws_the_commission() {
        smol::block_on(async {
            let fixture = Fixture::new(true).await;
            let id = fixture.request(KEYS[0]).await;
            let ctx = fixture.ctx(&AgentMode::Build);
            let model = model_of(control(&ctx, json!({"action":"cancel","task_id":id})).await);
            assert_eq!(
                model["commission"]["state"],
                CommissionState::Cancelled.as_str()
            );
            assert_eq!(model["commission"]["reason"], COMMISSION_CANCEL_REASON);
            assert!(fixture.requester.claim().is_none());
        });
    }

    #[test_case(json!({"action":"cancel"}); "cancel")]
    #[test_case(json!({"action":"guide","message":GUIDANCE}); "guide")]
    fn a_read_only_agent_cannot_change_a_commission(mut input: Value) {
        smol::block_on(async {
            let fixture = Fixture::new(true).await;
            let id = fixture.request(KEYS[0]).await;
            input["task_id"] = json!(id);
            let result = control(&fixture.ctx(&AgentMode::ReadOnly), input).await;
            assert_eq!(result.failure, Some(ToolFailure::Denied));
            assert_eq!(result.output.err().as_deref(), Some(READ_ONLY_COMMISSION));
            let commission = fixture.requester.commission(id.parse().unwrap()).await;
            assert_eq!(commission.unwrap().state, CommissionState::Requested);
        });
    }

    /// Each commission action asks, and is gated in plan and read-only
    /// mode, exactly as the `commission` tool's own action is.
    #[test_case(json!({"action":"status"}), json!({"action":"show"}); "status_is_show")]
    #[test_case(json!({"action":"cancel"}), json!({"action":"cancel","reason":COMMISSION_CANCEL_REASON}); "cancel")]
    #[test_case(json!({"action":"guide","message":GUIDANCE}), json!({"action":"guide","text":GUIDANCE}); "guide")]
    #[test_case(json!({"action":"guide","message":GUIDANCE,"interrupt":true}), json!({"action":"guide","text":GUIDANCE,"interrupt":true}); "interrupt")]
    fn a_commission_action_is_authorized_as_the_commission_tool(
        mut control_input: Value,
        mut commission_input: Value,
    ) {
        smol::block_on(async {
            control_input["task_id"] = json!(COMMISSION_ID);
            commission_input["commission"] = json!(COMMISSION_ID);
            let controlled = TaskControl.parse(&control_input).unwrap();
            let commissioned = CommissionTool.parse(&commission_input).unwrap();
            let ctx = messaging_ctx(&AgentMode::Build);
            assert_eq!(
                controlled.call_effect(ToolEffect::Orchestrator),
                commissioned.call_effect(ToolEffect::Mutating)
            );
            assert_eq!(
                controlled.plan_mode_access(),
                commissioned.plan_mode_access()
            );
            let intent = |intent: Option<PermissionIntent>| {
                intent.map(|intent| (intent.scopes.scopes, intent.risk, intent.resources))
            };
            assert_eq!(
                intent(controlled.preflight(&ctx).await.unwrap()),
                intent(commissioned.preflight(&ctx).await.unwrap())
            );
        });
    }

    /// A profile that keeps `task_control` and turns off `commission` reaches no commission
    /// through `com_` ids or the list.
    #[test_case(json!({"action":"status","task_id":COMMISSION_ID}); "status")]
    #[test_case(json!({"action":"cancel","task_id":COMMISSION_ID}); "cancel")]
    #[test_case(json!({"action":"guide","task_id":COMMISSION_ID,"message":GUIDANCE}); "guide")]
    fn a_profile_without_commission_reaches_no_commission(input: Value) {
        smol::block_on(async {
            let fixture = Fixture::new(true).await;
            fixture.request(KEYS[0]).await;
            let mut ctx = fixture.ctx(&AgentMode::Build);
            ctx.tool_filter = ToolFilter::Only(vec![TASK_CONTROL_TOOL_NAME.into()]);
            let refused = TaskControl
                .parse(&input)
                .unwrap()
                .preflight(&ctx)
                .await
                .unwrap_err();
            assert_eq!(refused.failure, ToolFailure::Denied);
            assert_eq!(refused.message, COMMISSION_DISABLED);
            assert!(!carries_peer_text(&input, &ctx));
            let tasks = fixture.with_jobs(&mut ctx).await;
            let listed = model_of(control(&ctx, json!({"action":"list"})).await);
            assert!(listed.get(COMMISSIONS_FIELD).is_none(), "{listed}");
            tasks.shutdown().await.unwrap();
        });
    }

    /// Guidance reaches the hub as the requester's commission guidance, with
    /// the interrupt only when asked.
    #[test_case(false; "plain")]
    #[test_case(true; "interrupt")]
    fn guidance_is_commission_guidance(interrupt: bool) {
        smol::block_on(async {
            let fixture = Fixture::new(true).await;
            let id = fixture.running().await;
            let ctx = fixture.ctx(&AgentMode::Build);
            let model = model_of(
                control(
                    &ctx,
                    json!({"action":"guide","task_id":id,"message":GUIDANCE,"interrupt":interrupt}),
                )
                .await,
            );
            assert_eq!(model["commission"]["id"], id);
            assert_eq!(model["notes"][0]["body"], GUIDANCE);
            assert_eq!(
                model["notes"][0]
                    .get("interrupt")
                    .and_then(Value::as_bool)
                    .unwrap_or_default(),
                interrupt
            );
            assert!(model["receipt"]["status"].is_string());
        });
    }

    #[test]
    fn a_commission_always_runs_in_the_background() {
        smol::block_on(async {
            let ctx = stub_ctx(&AgentMode::Build);
            let call = TaskControl
                .parse(&json!({"action":"background","task_id":COMMISSION_ID}))
                .unwrap();
            assert_eq!(
                call.call_effect(ToolEffect::Orchestrator),
                ToolEffect::ReadOnly
            );
            let model = model_of(call.execute(&ctx).await);
            assert_eq!(
                model,
                json!({"task_id":COMMISSION_ID,"note":COMMISSION_IN_BACKGROUND})
            );
        });
    }
}
