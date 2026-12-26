use caudra_agent::tools::native::question::asked_questions;
use caudra_agent::types::{Answerer, QuestionEvent, QuestionSource};
use caudra_agent::{AnswerBroker, EventSender};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::{iter, mem};

use agent_client_protocol_schema::v1::{
    AgentNotification, AgentRequest, CompleteElicitationNotification, ContentBlock, ElicitationId,
    ExtRequest, ImageContent, InitializeRequest, RequestPermissionOutcome,
    RequestPermissionRequest, RequestPermissionResponse, SessionId, SessionUpdate, TextContent,
    ToolCallContent, ToolCallId, ToolCallUpdate, ToolCallUpdateFields,
};
use caudra_agent::ElicitAction;
use caudra_agent::mcp::call::{ElicitMode, ElicitRequest, ElicitResponse, Elicitor};
use caudra_agent::mcp::elicitation::ElicitForm;
use caudra_agent::mcp::elicitor::ElicitorFactory;
use caudra_agent::mcp::transport::BoxFuture;
use caudra_agent::permissions::{
    EngineFlag, PermissionAdvisory, PermissionAnswer, PermissionManager,
    PermissionRequest as CaudraPermissionRequest,
};
use caudra_agent::session::RunCancels;
use caudra_agent::session::control::CancelTarget;
use caudra_agent::tools::native::secret::{self, SecretRequest};
use caudra_agent::tools::{
    LocalToolFn, LocalTools, QUESTION_TOOL_NAME, REQUEST_SECRET_TOOL_NAME, ToolContext, ToolEffect,
    ToolError, ToolFailure, typed_local_tool,
};
use serde_json::{Value, json};
use tracing::warn;

use crate::child_work::ChildView;
use crate::editors::CLIENT_EDITOR_SAVES;
use crate::elicitation::ReplyFormat;
use crate::outbound::{
    AskCaps, AskKind, Outbound, PendingState, ProjectedAmendment, Rendering, Undeliverable,
    next_request_id,
};
use crate::session::SessionState;
use crate::task_queue::CLIENT_TASK_QUEUE;
use crate::translate::{META_NAMESPACE, OpenCalls};
use crate::{elicitation, locked, permissions};

/// The client `_meta` flag that asks for questions through
/// `session/request_permission` instead of form elicitation.
pub(crate) const CLIENT_QUESTIONS_VIA_PERMISSION: &str = "caudra/questionsViaPermission";
/// The client `_meta` flag that has a prompt needing a Plan choice refused until it carries one.
pub(crate) const CLIENT_PLAN_CHOICE: &str = "caudra/planChoice";
/// The structured client flag that has a session it starts keep the agent's own `question` and
/// `request_secret` tools, whose questions it answers as `_caudra/question`.
pub(crate) const CLIENT_NATIVE_QUESTIONS: &str = "caudra/nativeQuestions";
/// The client `_meta` flag of a page that opens an app's UI when the agent's `apps.open` asks.
pub(crate) const CLIENT_APPS_OPEN: &str = "caudra/appsOpen";
/// The client `_meta` flag that has a `session/new` naming no mode open in `ui.default_mode`
/// rather than in Build.
pub(crate) const CLIENT_DEFAULT_MODE: &str = "caudra/defaultMode";
/// The client `_meta` flag of a page that shows a computer's terminal when the agent's
/// `computer.open` asks.
pub(crate) const CLIENT_COMPUTERS_OPEN: &str = "caudra/computersOpen";
/// The client `_meta` flag of a page that shows a computer's desktop when the agent's
/// `computer.open` asks for it.
pub(crate) const CLIENT_COMPUTER_DESKTOPS_OPEN: &str = "caudra/computerDesktopsOpen";
/// A client that relied on that convention before the flag existed, so it is
/// still matched by name.
pub(crate) const PERMISSION_QUESTION_CLIENT: &str = "openmausbot";
pub(crate) const NATIVE_QUESTION: &str = "_caudra/question";
pub(crate) const REQUEST_PERMISSION_METHOD: &str = "session/request_permission";
pub(crate) const NATIVE_QUESTION_RESOLVED: &str = "_caudra/question/resolved";
pub(crate) const NATIVE_PERMISSION_RESOLVED: &str = "_caudra/permission/resolved";
const DECISION_ADVISORY_GUIDANCE: &str = "Decision engine estimates do not authorize this action.";
/// Joins a call's id to a child's index: a `batch` or `code` child runs as
/// `<parent>:<n>`, and its own children append another `:<n>`.
const CHILD_CALL_SEPARATOR: char = ':';
const NO_SESSION: &str = "no session";
const NO_ANSWER_CHANNEL: &str = "no answer channel";
const RESULT_FIELD: &str = "result";
const ACTION_FIELD: &str = "action";
const ACCEPT_ACTION: &str = "accept";
const CANCEL_ACTION: &str = "cancel";
const TOOL_CALL_FIELD: &str = "toolCall";
const MOBILE_TARGETS: &str = "permissionTargets";
const MOBILE_TOOL: &str = "permissionTool";
/// Where a call runs when it is not this machine, as the prompt's line under the action says.
const PERMISSION_PLACE: &str = "permissionPlace";
const SPACE_BLOCK: &str = "spaceBlock";
/// Opens the text block of a desktop call's prompt that spells out the keys it presses.
const KEYS_HEADING: &str = "Keys:";
const PNG_MIME: &str = "image/png";
const FENCE_TICK: char = '`';
const MIN_FENCE: usize = 3;

/// How the client said, on `initialize`, it can be asked things.
#[derive(Clone, Default)]
pub(crate) struct ClientProfile {
    pub(crate) structured: bool,
    pub(crate) elicits_form: bool,
    pub(crate) elicits_url: bool,
    pub(crate) asks_via_permission: bool,
    /// Whether the client renders `type: "boolean"` config options, which
    /// ACP lets an agent offer only to a client that said so.
    pub(crate) boolean_options: bool,
    pub(crate) updates: ClientUpdates,
    pub(crate) child_view: ChildView,
    /// Whether the client runs `type: "terminal"` auth methods.
    pub(crate) terminal_auth: bool,
    /// Whether the client makes the Plan choice the TUI asks a person, so a prompt that needs
    /// one is refused until it carries it.
    pub(crate) plan_choice: bool,
    /// Whether the structured client announced `caudra/taskQueue`: it reads and changes the
    /// guidance waiting for a session's tasks, and takes back what a task ends without reading.
    pub(crate) task_queue: bool,
    /// Whether the structured client announced `caudra/nativeQuestions`: a session it starts
    /// asks the agent's own questions as `_caudra/question`, as a tab's does.
    pub(crate) native_questions: bool,
    /// Whether the client announced `caudra/editorSaves`: it shows files in editors, which save
    /// when asked before an agent call works on their file.
    pub(crate) editor_saves: bool,
    /// Whether the client announced `caudra/appsOpen`: it opens an app's UI when asked.
    pub(crate) apps_open: bool,
    /// Whether the client announced `caudra/computersOpen`: it shows a computer's terminal when
    /// asked.
    pub(crate) computers_open: bool,
    /// Whether the client announced `caudra/computerDesktopsOpen`: it shows a computer's desktop
    /// when asked.
    pub(crate) computer_desktops_open: bool,
    /// Whether the client announced `caudra/defaultMode`: a session it starts without naming a
    /// mode opens in `ui.default_mode`, as the TUI's do.
    pub(crate) default_mode: bool,
}

/// The session updates ACP lets an agent send only to a client that said it
/// renders them.
#[derive(Clone, Default)]
pub(crate) struct ClientUpdates {
    pub(crate) compaction: bool,
    pub(crate) notices: bool,
}

impl ClientProfile {
    pub(crate) fn ask_caps(&self) -> AskCaps {
        AskCaps {
            form: self.elicits_form,
            url: self.elicits_url,
            questions_as_permission: self.asks_via_permission,
            plan_choice: self.plan_choice,
            task_queue: self.task_queue,
            editor_saves: self.editor_saves,
            apps_open: self.apps_open,
            computers_open: self.computers_open,
            computer_desktops_open: self.computer_desktops_open,
        }
    }

    pub(crate) fn from_initialize(request: &InitializeRequest) -> Self {
        let capabilities = &request.client_capabilities;
        let session = capabilities.session.as_ref();
        let flag = |name: &str| {
            capabilities
                .meta
                .as_ref()
                .and_then(|meta| meta.get(name))
                .and_then(Value::as_bool)
                == Some(true)
        };
        let flagged = flag(CLIENT_QUESTIONS_VIA_PERMISSION);
        let legacy = request
            .client_info
            .as_ref()
            .is_some_and(|info| info.name == PERMISSION_QUESTION_CLIENT);
        let structured = capabilities
            .meta
            .as_ref()
            .and_then(|meta| meta.get(crate::structured::CAPABILITY))
            .and_then(Value::as_u64)
            == Some(1);
        Self {
            structured,
            updates: ClientUpdates {
                compaction: session.is_some_and(|session| session.compaction.is_some()),
                notices: session.is_some_and(|session| session.notices.is_some()),
            },
            elicits_form: elicitation::supports_form(capabilities),
            elicits_url: elicitation::supports_url(capabilities),
            asks_via_permission: flagged || legacy,
            boolean_options: session
                .and_then(|session| session.config_options.as_ref())
                .is_some_and(|options| options.boolean.is_some()),
            child_view: ChildView::of(capabilities),
            terminal_auth: capabilities.auth.terminal,
            plan_choice: flag(CLIENT_PLAN_CHOICE),
            task_queue: structured && flag(CLIENT_TASK_QUEUE),
            native_questions: structured && flag(CLIENT_NATIVE_QUESTIONS),
            editor_saves: flag(CLIENT_EDITOR_SAVES),
            apps_open: flag(CLIENT_APPS_OPEN),
            computers_open: flag(CLIENT_COMPUTERS_OPEN),
            computer_desktops_open: flag(CLIENT_COMPUTER_DESKTOPS_OPEN),
            default_mode: flag(CLIENT_DEFAULT_MODE),
        }
    }

    /// With neither transport the question tool would spin forever waiting for
    /// a TUI that does not exist, so it is dropped and the model asks in plain
    /// text instead. A form renders the whole thing, so it wins when both are
    /// offered.
    ///
    /// `request_secret` needs a masked field, which only a form has, so a
    /// client without one gets the refusal a session without a front end does.
    ///
    /// A client that answers `_caudra/question` keeps both native tools, so
    /// its questions can be put off and carry a note as a tab's do.
    pub(crate) fn question_tools(
        &self,
        outbound: &Outbound,
        pending: &PendingState,
    ) -> (Vec<&'static str>, LocalTools) {
        if self.native_questions {
            return (Vec::new(), LocalTools::default());
        }
        let secret = match self.elicits_form {
            true => secret_tool(outbound.clone(), Arc::clone(pending)),
            false => typed_local_tool(ToolEffect::Isolated, |_, _| {
                Box::pin(async { Err(ToolError::new(ToolFailure::Other, secret::NO_UI)) })
            }),
        };
        let mut tools = HashMap::from([(REQUEST_SECRET_TOOL_NAME.to_owned(), secret)]);
        if !self.elicits_form && !self.asks_via_permission {
            return (vec![QUESTION_TOOL_NAME], Arc::new(tools));
        }
        let question = question_tool(outbound.clone(), Arc::clone(pending), !self.elicits_form);
        tools.insert(QUESTION_TOOL_NAME.to_owned(), question);
        (Vec::new(), Arc::new(tools))
    }

    /// `None` for a client that renders no elicitation, so every MCP server's
    /// question is declined at once.
    pub(crate) fn mcp_elicitors(
        &self,
        outbound: &Outbound,
        pending: &PendingState,
    ) -> Option<Arc<dyn ElicitorFactory>> {
        let elicitors = McpElicitors {
            outbound: outbound.clone(),
            pending: Arc::clone(pending),
            form: self.elicits_form,
            url: self.elicits_url,
        };
        (elicitors.form || elicitors.url).then(|| Arc::new(elicitors) as Arc<dyn ElicitorFactory>)
    }
}

/// Shadows the native question tool with the client's form or permission UI.
fn question_tool(outbound: Outbound, pending: PendingState, via_permission: bool) -> LocalToolFn {
    typed_local_tool(ToolEffect::Unknown, move |input, ctx| {
        let outbound = outbound.clone();
        let pending = Arc::clone(&pending);
        Box::pin(async move {
            let session_id = ctx
                .session_id
                .as_ref()
                .map(ToString::to_string)
                .ok_or(NO_SESSION)?;
            let tool_call_id = shown_tool_call(&ctx);
            let (request, rendering) = if via_permission {
                let request =
                    elicitation::question_permission_request(&session_id, tool_call_id, &input)
                        .map_err(unaskable)?;
                (
                    AgentRequest::RequestPermissionRequest(request),
                    Rendering::QuestionAsPermission,
                )
            } else {
                let request = elicitation::form_request(&session_id, tool_call_id, &input)
                    .map_err(unaskable)?;
                (
                    AgentRequest::CreateElicitationRequest(request),
                    Rendering::Form,
                )
            };
            let rx = ctx.answers.as_ref().ok_or(NO_ANSWER_CHANNEL)?;

            let guard = rx
                .ask(
                    &ctx.event_tx,
                    QuestionEvent {
                        questions: asked_questions(&input),
                        call_id: ctx.tool_use_id.clone(),
                        ..QuestionEvent::default()
                    },
                )
                .await;
            let Ok(id) = outbound.ask(
                &pending,
                AskKind::Elicitation {
                    request_id: guard.request_id().to_owned(),
                    reply: ReplyFormat::Question {
                        input: input.clone(),
                        via_permission,
                    },
                },
                rendering,
                request,
                None,
            ) else {
                return Ok(elicitation::DISMISSED.to_owned());
            };
            let response = ctx.cancel.race(guard.recv_async()).await;
            outbound.forget(&pending, id);
            drop(guard);

            let Ok(Ok(raw)) = response else {
                return Ok(elicitation::DISMISSED.to_owned());
            };
            Ok(elicitation::format_native_answer(&input, &raw))
        })
    })
}

/// Shadows the native `request_secret`: the same checks and the same vault,
/// with the card rendered as the client's form. The client's answer settles on
/// the interactive answer channel like a question's, and the value goes
/// straight into the vault.
fn secret_tool(outbound: Outbound, pending: PendingState) -> LocalToolFn {
    typed_local_tool(ToolEffect::Isolated, move |input, ctx| {
        let outbound = outbound.clone();
        let pending = Arc::clone(&pending);
        Box::pin(async move {
            let request = SecretRequest::parse(&input)
                .map_err(|error| ToolError::new(ToolFailure::InvalidInput, error.to_string()))?;
            let secrets = secret::local_vault(&ctx)
                .map_err(|refusal| ToolError::new(ToolFailure::Other, refusal))?;
            let session_id = ctx
                .session_id
                .as_ref()
                .map(ToString::to_string)
                .ok_or(NO_SESSION)?;
            let rx = ctx
                .answers
                .as_ref()
                .ok_or_else(|| ToolError::new(ToolFailure::Other, secret::NO_UI))?;
            let replaces = secrets.contains(&request.name);
            let space = secret::remembering_space(&ctx);
            let create = elicitation::secret_request(
                &session_id,
                shown_tool_call(&ctx),
                &request,
                replaces,
                space.as_deref(),
            );
            let guard = rx
                .ask(
                    &ctx.event_tx,
                    QuestionEvent {
                        questions: vec![request.question(replaces, space)],
                        call_id: ctx.tool_use_id.clone(),
                        ..QuestionEvent::default()
                    },
                )
                .await;
            let Ok(id) = outbound.ask(
                &pending,
                AskKind::Elicitation {
                    request_id: guard.request_id().to_owned(),
                    reply: ReplyFormat::Secret,
                },
                Rendering::Form,
                AgentRequest::CreateElicitationRequest(create),
                None,
            ) else {
                return Err(ToolError::new(ToolFailure::Other, secret::NO_UI));
            };
            let response = ctx.cancel.race(guard.recv_async()).await;
            outbound.forget(&pending, id);
            drop(guard);
            let Ok(Ok(raw)) = response else {
                return Err(ToolError::new(ToolFailure::Cancelled, secret::CANCELLED));
            };
            let reply = secret::SecretReply::decode(&raw);
            ctx.cancel
                .race(secret::take_reply(&ctx, secrets, &request.name, reply))
                .await
                .map_err(|_| ToolError::new(ToolFailure::Cancelled, secret::CANCELLED))?
                .map_err(|error| ToolError::new(ToolFailure::InvalidInput, error.to_string()))
        })
    })
}

/// Questions this client cannot render are the model's to rephrase.
fn unaskable(message: String) -> ToolError {
    ToolError::new(ToolFailure::InvalidInput, message)
}

/// Forwards MCP servers' elicitations to the client, in the modes it
/// declared it renders.
#[derive(Clone)]
pub(crate) struct McpElicitors {
    pub(crate) outbound: Outbound,
    pub(crate) pending: PendingState,
    pub(crate) form: bool,
    pub(crate) url: bool,
}

pub(crate) struct McpElicitor {
    client: McpElicitors,
    session_id: String,
    tool_call_id: Option<String>,
    answers: Arc<AnswerBroker>,
    events: EventSender,
    /// The id each URL elicitation was forwarded under, by its server and the
    /// server's own id, so the server's completion notice reaches the client.
    forwarded_urls: Mutex<HashMap<(String, String), String>>,
}

impl McpElicitor {
    pub(crate) fn new(
        client: McpElicitors,
        session_id: String,
        tool_call_id: Option<String>,
        answers: Arc<AnswerBroker>,
        events: EventSender,
    ) -> Self {
        Self {
            client,
            session_id,
            tool_call_id,
            answers,
            events,
            forwarded_urls: Mutex::default(),
        }
    }
}

/// Forgets an ask whose wait was dropped, so its late result is discarded.
struct ForgetAsk<'a> {
    client: &'a McpElicitors,
    id: i64,
}

impl Drop for ForgetAsk<'_> {
    fn drop(&mut self) {
        self.client.outbound.forget(&self.client.pending, self.id);
    }
}

impl ElicitorFactory for McpElicitors {
    /// A call without the answer channel is declined, as in the terminal. A
    /// subagent's call is scoped to the parent's tool call, the only one of
    /// its calls the client has seen.
    fn for_call(&self, ctx: &ToolContext) -> Option<Arc<dyn Elicitor>> {
        Some(Arc::new(McpElicitor::new(
            self.clone(),
            ctx.session_id.as_ref()?.to_string(),
            shown_tool_call(ctx),
            Arc::clone(ctx.answers.as_ref()?),
            ctx.event_tx.clone(),
        )))
    }
}

/// The client never sees a subagent's own calls, nor a `batch` or `code`
/// child's, so either is scoped to the root call the client was shown.
fn shown_tool_call(ctx: &ToolContext) -> Option<String> {
    ctx.root_tool_use_id
        .as_ref()
        .or(ctx.tool_use_id.as_ref())
        .filter(|id| !id.is_empty())
        .cloned()
}

impl Elicitor for McpElicitor {
    fn elicit<'a>(
        &'a self,
        server: &'a str,
        request: ElicitRequest,
    ) -> BoxFuture<'a, ElicitResponse> {
        Box::pin(async move {
            let (rendered, rendering, form) = match &request.mode {
                ElicitMode::Form { schema } => (
                    self.client.form,
                    Rendering::Form,
                    ElicitForm::parse(schema).ok(),
                ),
                ElicitMode::Url { .. } => (self.client.url, Rendering::Url, None),
            };
            if !rendered {
                return ElicitResponse::unanswered(ElicitAction::Decline);
            }
            let forwarded_id = next_request_id().to_string();
            let create = match elicitation::mcp_request(
                &self.session_id,
                self.tool_call_id.clone(),
                forwarded_id.clone(),
                &request,
            ) {
                Ok(create) => create,
                Err(error) => {
                    warn!(server, %error, "declined an MCP form the client cannot be sent");
                    return ElicitResponse::unanswered(ElicitAction::Decline);
                }
            };
            let answer = self
                .answers
                .ask(
                    &self.events,
                    QuestionEvent {
                        questions: form.as_ref().map(ElicitForm::questions).unwrap_or_default(),
                        source: Some(QuestionSource::Mcp {
                            server: server.to_owned(),
                            kind: request.kind,
                            message: request.message.clone(),
                            url: match &request.mode {
                                ElicitMode::Url { url, .. } => Some(url.clone()),
                                _ => None,
                            },
                        }),
                        call_id: self.tool_call_id.clone(),
                        ..QuestionEvent::default()
                    },
                )
                .await;
            let asked = self.client.outbound.ask(
                &self.client.pending,
                AskKind::Elicitation {
                    request_id: answer.request_id().to_owned(),
                    reply: ReplyFormat::Mcp,
                },
                rendering,
                AgentRequest::CreateElicitationRequest(create),
                None,
            );
            let Ok(id) = asked else {
                return ElicitResponse::unanswered(ElicitAction::Cancel);
            };
            if let ElicitMode::Url {
                elicitation_id: Some(server_id),
                ..
            } = request.mode
            {
                locked(&self.forwarded_urls).insert((server.to_owned(), server_id), forwarded_id);
            }
            let _forget = ForgetAsk {
                client: &self.client,
                id,
            };
            let result = answer.recv_async().await.unwrap_or_default();
            elicitation::mcp_answer(&result, form.as_ref())
        })
    }

    fn url_completed(&self, server: &str, elicitation_id: &str) {
        let key = (server.to_owned(), elicitation_id.to_owned());
        if let Some(forwarded_id) = locked(&self.forwarded_urls).remove(&key) {
            self.client
                .outbound
                .notify(AgentNotification::CompleteElicitationNotification(
                    CompleteElicitationNotification::new(ElicitationId::new(forwarded_id)),
                ));
        }
    }
}

/// Settles as cancelled each of `ids` that [`Outbound::join`] or
/// [`Outbound::attach`] found nobody can be sent, unless one was sent it
/// since.
pub(crate) fn cancel_unsent(session: &SessionState, ids: &[i64]) {
    if ids.is_empty() {
        return;
    }
    for (_, kind) in session.outbound.withdraw_unsent(&session.pending, ids) {
        let cancelled = match kind {
            AskKind::Permission { .. } | AskKind::ResolvedPermission => {
                json!(RequestPermissionResponse::new(
                    RequestPermissionOutcome::Cancelled
                ))
            }
            AskKind::Elicitation { .. } => {
                json!({ ACTION_FIELD: CANCEL_ACTION })
            }
        };
        settle(
            session,
            kind,
            &json!({ RESULT_FIELD: cancelled }),
            false,
            Answerer::User,
        );
    }
}

/// A connection sent a stand-in saw no question, so its acceptance cancels.
pub(crate) fn settle(
    session: &SessionState,
    kind: AskKind,
    raw: &Value,
    replaced: bool,
    by: Answerer,
) {
    let raw = &*as_shown(raw, replaced);
    match kind {
        AskKind::Permission {
            request_id,
            exact_project_deny,
            in_computer,
            ..
        } => {
            let permissions = session.owner.permissions();
            let answer = permission_answer(raw, exact_project_deny, in_computer);
            if !permissions.answer_as(&request_id, answer, by.clone())
                && permissions.pending_request(&request_id).is_some()
            {
                warn!(%request_id, "permission response failed; denying request");
                permissions.answer_as(&request_id, PermissionAnswer::Deny, by);
            }
        }
        AskKind::ResolvedPermission => {}
        // The waiting question tool parses this; an error response decodes to
        // nothing and counts as a dismissal.
        AskKind::Elicitation { request_id, reply } => {
            let result = raw.get(RESULT_FIELD).cloned().unwrap_or(Value::Null);
            session
                .owner
                .answers()
                .answer_as(&request_id, reply.decode(&result), by);
        }
    }
}

/// `raw`, but a cancel where it accepts a form, or picks a permission
/// option other than a rejection, its connection was sent as a stand-in.
fn as_shown(raw: &Value, replaced: bool) -> Cow<'_, Value> {
    let Some(result) = raw.get(RESULT_FIELD).filter(|_| replaced) else {
        return Cow::Borrowed(raw);
    };
    let accepts = result.get(ACTION_FIELD).and_then(Value::as_str) == Some(ACCEPT_ACTION);
    let approves =
        serde_json::from_value::<RequestPermissionResponse>(result.clone()).is_ok_and(|response| {
            match response.outcome {
                RequestPermissionOutcome::Selected(selected) => {
                    !permissions::rejects(&selected.option_id.0)
                }
                _ => false,
            }
        });
    if accepts {
        Cow::Owned(json!({ RESULT_FIELD: { ACTION_FIELD: CANCEL_ACTION } }))
    } else if approves {
        let cancelled = RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled);
        Cow::Owned(json!({ RESULT_FIELD: cancelled }))
    } else {
        Cow::Borrowed(raw)
    }
}

/// A response we cannot read still has to answer the agent, or the tool waits
/// on a permission that will never come.
pub(crate) fn permission_answer(
    raw: &Value,
    exact_project_deny: bool,
    in_computer: bool,
) -> PermissionAnswer {
    match raw
        .get("result")
        .map(|result| serde_json::from_value::<RequestPermissionResponse>(result.clone()))
    {
        Some(Ok(resp)) => {
            permissions::outcome_to_answer(&resp.outcome, exact_project_deny, in_computer)
        }
        _ => PermissionAnswer::Deny,
    }
}

pub(crate) fn permission_scope_summary(scopes: &[String]) -> String {
    format!(
        "Permission scopes:\n{}",
        serde_json::to_string_pretty(scopes).expect("strings always serialize")
    )
}

/// The announced call a request belongs to. A `batch` or `code` child asks
/// under `<parent>:<n>`, an id the client never saw, so it is attributed to
/// the nearest ancestor that was announced; an id with none passes through.
pub(crate) fn shown_call<'a>(announced: &OpenCalls, id: &'a str) -> &'a str {
    iter::successors(Some(id), |call| {
        call.rsplit_once(CHILD_CALL_SEPARATOR)
            .map(|(parent, _)| parent)
    })
    .find(|call| announced.contains_key(*call))
    .unwrap_or(id)
}

/// The request keeps its own title, content, and input, so the user approves
/// the inner call even when it is shown on its parent's card.
pub(crate) fn request_permission(
    asker: &PermissionAsker<'_>,
    sid: &SessionId,
    announced: &OpenCalls,
    request: CaudraPermissionRequest,
) {
    let tool_call_id = shown_call(announced, &request.id).to_owned();
    ask_permission(asker, sid, tool_call_id, request, None);
}

/// Where a connection that reads a subagent's calls on the parent's
/// transcript is asked what the subagent asks: the parent session, at the
/// first of `calls` it was sent the start of, else at the last, which every
/// such connection reads.
#[derive(Clone)]
pub(crate) struct ProjectedTarget {
    pub(crate) sid: SessionId,
    pub(crate) calls: Vec<String>,
}

/// Where a session's permission requests go: its client, and the broker
/// that settles one no connection could be sent.
pub(crate) struct PermissionAsker<'a> {
    pub(crate) outbound: &'a Outbound,
    pub(crate) pending: &'a PendingState,
    pub(crate) permissions: &'a PermissionManager,
}

/// Asks the client about `request` on the card `tool_call_id` names, for
/// `subagent` when one asks. One no connection could be sent is settled as
/// a client cancelling it would.
pub(crate) fn ask_permission(
    asker: &PermissionAsker<'_>,
    sid: &SessionId,
    tool_call_id: String,
    request: CaudraPermissionRequest,
    subagent: Option<&str>,
) {
    ask_permission_with_card(asker, sid, tool_call_id, request, subagent, None, None);
}

/// [`ask_permission`] on `card`, asking a connection that reads the
/// subagent's calls on the parent's transcript at `projected`.
pub(crate) fn ask_permission_with_card(
    asker: &PermissionAsker<'_>,
    sid: &SessionId,
    tool_call_id: String,
    request: CaudraPermissionRequest,
    subagent: Option<&str>,
    card: Option<&ToolCallUpdate>,
    projected: Option<&ProjectedTarget>,
) {
    let client_request = permission_request(sid, tool_call_id.clone(), &request, card);
    let projected_request = projected.map(|projected| {
        projected
            .calls
            .iter()
            .map(|call| {
                let asked = permission_request(&projected.sid, call.clone(), &request, None);
                (call.clone(), asked)
            })
            .collect()
    });
    let exact_project_deny = permissions::exact_project_deny_is_representable(&request);
    let in_computer = request.in_computer();
    let kind = AskKind::Permission {
        request_id: request.id.clone(),
        exact_project_deny,
        in_computer,
        tool_call_id,
    };
    let asked = asker.outbound.ask_viewed(
        asker.pending,
        kind,
        Rendering::Permission,
        client_request,
        projected_request,
        subagent,
    );
    if asked == Err(Undeliverable) {
        let cancelled = permissions::outcome_to_answer(
            &RequestPermissionOutcome::Cancelled,
            exact_project_deny,
            in_computer,
        );
        asker.permissions.answer(&request.id, cancelled);
    }
}

/// What the client is asked about `request`, on the card `tool_call_id`
/// names.
fn permission_request(
    sid: &SessionId,
    tool_call_id: String,
    request: &CaudraPermissionRequest,
    card: Option<&ToolCallUpdate>,
) -> AgentRequest {
    let fields = ToolCallUpdateFields::new()
        .title(request.presentation.action.clone())
        .content(permission_content(request))
        .raw_input(request.input.clone());
    let mut tool_call = ToolCallUpdate::new(ToolCallId::from(tool_call_id), fields);
    if let Some(card) = card {
        tool_call.fields.kind = card.fields.kind;
        tool_call.meta.clone_from(&card.meta);
    }
    let targets = request.sheet_targets();
    let shown = &request.presentation;
    for (key, value) in [
        (
            MOBILE_TOOL,
            targets.as_ref().map(|_| json!(request.tool.to_string())),
        ),
        (MOBILE_TARGETS, targets.map(Value::Array)),
        (
            PERMISSION_PLACE,
            shown.place.as_ref().map(|place| json!(place)),
        ),
        (
            SPACE_BLOCK,
            shown.space_block.as_ref().map(|block| json!(block)),
        ),
    ] {
        set_meta(&mut tool_call, key, value);
    }
    let options = match request.in_computer() {
        true => permissions::computer_options(request),
        false => permissions::permission_options(),
    };
    AgentRequest::RequestPermissionRequest(RequestPermissionRequest::new(
        sid.clone(),
        tool_call,
        options,
    ))
}

/// Sets a field that the request alone may fill. `None` takes away the one a
/// card brought along.
fn set_meta(tool_call: &mut ToolCallUpdate, key: &str, value: Option<Value>) {
    let meta = &mut tool_call.meta;
    let Some(value) = value else {
        if let Some(Value::Object(fields)) =
            meta.as_mut().and_then(|meta| meta.get_mut(META_NAMESPACE))
        {
            fields.remove(key);
        }
        return;
    };
    let fields = meta
        .get_or_insert_with(Default::default)
        .entry(META_NAMESPACE)
        .or_insert_with(|| json!({}));
    if let Value::Object(fields) = fields {
        fields.insert(key.to_owned(), value);
    }
}

fn permission_content(request: &CaudraPermissionRequest) -> Vec<ToolCallContent> {
    let mut text = request
        .mcp
        .as_ref()
        .and_then(|facts| facts.note.as_deref())
        .map(|note| format!("{note}\n\n"))
        .unwrap_or_default();
    text.push_str(&permission_scope_summary(&request.scopes));
    let mut has_advisories = false;
    for flag in EngineFlag::ALL {
        if let Some(caution) = request
            .presentation
            .advisories
            .iter()
            .filter(|advisory| advisory.flag == flag)
            .find_map(PermissionAdvisory::summary)
        {
            text.push_str(&format!("\n\nDecision engine caution: {caution}."));
            has_advisories = true;
        }
    }
    if has_advisories {
        text.push_str("\n\n");
        text.push_str(DECISION_ADVISORY_GUIDANCE);
    }
    let mut content = vec![ToolCallContent::from(ContentBlock::Text(TextContent::new(
        text,
    )))];
    let Some(preview) = &request.presentation.preview else {
        return content;
    };
    if let Some(png) = &preview.png {
        content.push(ToolCallContent::from(ContentBlock::Image(
            ImageContent::new(png.clone(), PNG_MIME),
        )));
    }
    if let Some(keys) = &preview.keys {
        content.push(ToolCallContent::from(ContentBlock::Text(TextContent::new(
            keys_block(keys),
        ))));
    }
    content
}

/// `keys` under [`KEYS_HEADING`] in a code fence longer than any run of backticks they hold.
fn keys_block(keys: &str) -> String {
    let longest = keys
        .split(|character| character != FENCE_TICK)
        .map(str::len)
        .max()
        .unwrap_or_default();
    let fence = FENCE_TICK.to_string().repeat(MIN_FENCE.max(longest + 1));
    format!("{KEYS_HEADING}\n\n{fence}\n{keys}\n{fence}")
}

/// Shows the client what changed about a request it is still asking about,
/// for `subagent` when one asks: only to the connections that know it, on
/// the card each ask of it was asked on, and asks it as it is now of
/// whoever attaches later. A browser asked it is asked it again, and one
/// shown less of the change answers as one sent a stand-in.
pub(crate) fn present_permission_update(
    outbound: &Outbound,
    pending: &PendingState,
    sid: &SessionId,
    request: &CaudraPermissionRequest,
    subagent: Option<&str>,
) {
    present_permission_update_with_card(outbound, pending, sid, request, subagent, None, None);
}

/// [`present_permission_update`] on `card`, shown to a connection that
/// reads the subagent's calls on the parent's transcript at `projected`.
pub(crate) fn present_permission_update_with_card(
    outbound: &Outbound,
    pending: &PendingState,
    sid: &SessionId,
    request: &CaudraPermissionRequest,
    subagent: Option<&str>,
    card: Option<&ToolCallUpdate>,
    projected: Option<&ProjectedTarget>,
) {
    let mut by_card: BTreeMap<String, Vec<i64>> = BTreeMap::new();
    for (&id, kind) in &locked(pending).asks {
        if let AskKind::Permission {
            request_id,
            tool_call_id,
            ..
        } = kind
            && request_id == &request.id
        {
            by_card.entry(tool_call_id.clone()).or_default().push(id);
        }
    }
    let content_update = |call: String| {
        SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
            ToolCallId::from(call),
            ToolCallUpdateFields::new().content(permission_content(request)),
        ))
    };
    let projected = projected.map(|projected| {
        let forms: Vec<ProjectedAmendment> = projected
            .calls
            .iter()
            .map(|call| ProjectedAmendment {
                call: call.clone(),
                update: content_update(call.clone()),
                request: permission_request(&projected.sid, call.clone(), request, None),
            })
            .collect();
        (&projected.sid, forms)
    });
    for (tool_call_id, asks) in by_card {
        let amended = permission_request(sid, tool_call_id.clone(), request, card);
        let update = content_update(tool_call_id);
        outbound.amend_asks(
            &asks,
            (sid, update, &amended),
            projected
                .as_ref()
                .map(|(sid, forms)| (*sid, forms.as_slice())),
            subagent,
        );
    }
}

pub(crate) fn resolve_presented_permission(
    outbound: &Outbound,
    pending: &PendingState,
    request_id: &str,
) {
    let ids = {
        let mut pending = locked(pending);
        let ids: Vec<_> = pending
            .asks
            .iter()
            .filter_map(|(&id, kind)| match kind {
                AskKind::Permission {
                    request_id: candidate,
                    ..
                } if candidate == request_id => Some(id),
                _ => None,
            })
            .collect();
        for id in &ids {
            pending.asks.insert(*id, AskKind::ResolvedPermission);
        }
        ids
    };
    for id in ids {
        outbound.cancel_request(id);
    }
}

pub(crate) fn resolve_presented_question(
    outbound: &Outbound,
    pending: &PendingState,
    request_id: &str,
) {
    let ids: Vec<_> = locked(pending)
        .asks
        .iter()
        .filter_map(|(&id, kind)| match kind {
            AskKind::Elicitation {
                request_id: candidate,
                ..
            } if candidate == request_id => Some(id),
            _ => None,
        })
        .collect();
    for id in ids {
        outbound.forget(pending, id);
    }
}

pub(crate) fn present_native_question(
    outbound: &Outbound,
    pending: &PendingState,
    sid: &SessionId,
    question: &QuestionEvent,
    subagent: Option<&str>,
) {
    present_native_question_with_card(outbound, pending, sid, question, subagent, None, None);
}

/// [`present_native_question`] on `card`, asking a connection that reads
/// the subagent's calls on the parent's transcript, where `projected` holds
/// anything, on the session it holds with no card, or else nothing.
pub(crate) fn present_native_question_with_card(
    outbound: &Outbound,
    pending: &PendingState,
    sid: &SessionId,
    question: &QuestionEvent,
    subagent: Option<&str>,
    card: Option<&ToolCallUpdate>,
    projected: Option<Option<&SessionId>>,
) {
    let request = |sid: &SessionId, card: Option<&ToolCallUpdate>| {
        let mut payload = json!({"sessionId": sid, "question": question, "subagentId": subagent});
        if let Some(card) = card {
            payload[TOOL_CALL_FIELD] = json!(card);
        }
        serde_json::value::to_raw_value(&payload)
            .ok()
            .map(|params| {
                AgentRequest::ExtMethodRequest(ExtRequest::new(NATIVE_QUESTION, params.into()))
            })
    };
    let Some(asked) = request(sid, card) else {
        return;
    };
    let request_id = &question.request_id;
    if outbound
        .ask_viewed(
            pending,
            AskKind::Elicitation {
                request_id: request_id.clone(),
                reply: ReplyFormat::Native {
                    secret: matches!(question.questions.as_slice(), [only] if only.answer.is_secret()),
                },
            },
            Rendering::NativeQuestion,
            asked,
            projected.map(|projected| {
                projected
                    .and_then(|projected| request(projected, None))
                    .map(|asked| (question.request_id.clone(), asked))
                    .into_iter()
                    .collect()
            }),
            subagent,
        )
        .is_err()
    {
        warn!(%request_id, "native question could not be sent to ACP clients");
    }
}

pub(crate) fn accepts_response(pending: &PendingState, id: i64, raw: &Value) -> bool {
    !matches!(
        locked(pending).asks.get(&id),
        Some(AskKind::Elicitation {
            reply: ReplyFormat::Native { .. },
            ..
        })
    ) || raw
        .get(RESULT_FIELD)
        .and_then(|result| result.get("reply"))
        .is_some()
}

/// Takes back every question `session` still has before its client: the
/// client is told each is withdrawn, and whatever waits on one hears a deny
/// or a cancel. The running run is cancelled before any of them lands, so the
/// call that asked never hands its deny to the model as the run goes on.
pub(crate) fn withdraw_asks(session: &SessionState, cancels: &RunCancels) {
    let asks = mem::take(&mut locked(&session.pending).asks);
    if asks
        .values()
        .any(|kind| !matches!(kind, AskKind::ResolvedPermission))
    {
        cancels.cancel(CancelTarget::Current);
    }
    for (id, kind) in asks {
        match kind {
            AskKind::ResolvedPermission => continue,
            AskKind::Permission { request_id, .. } => {
                session
                    .owner
                    .permissions()
                    .answer(&request_id, PermissionAnswer::Deny);
            }
            AskKind::Elicitation { request_id, reply } => {
                session
                    .owner
                    .answers()
                    .answer(&request_id, reply.decode(&Value::Null));
            }
        }
        session.outbound.cancel_request(id);
    }
}

#[cfg(test)]
mod tests {
    use caudra_agent::permissions::{PermissionLifetime, PermissionPreview, SpaceBlock};
    use caudra_agent::secrets::SecretVaults;
    use caudra_agent::tools::test_support::stub_ctx;
    use caudra_agent::types::AskedQuestion;
    use caudra_agent::{AgentMode, McpCallFacts, McpServerKind};
    use caudra_storage::StateDir;
    use caudra_storage::id::{SessionId as CaudraSessionId, SessionRef};
    use caudra_storage::spaces::GENERAL;
    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::outbound::{Answer, CANCEL_REQUEST_METHOD, ConnectionId};
    use crate::structured::CAPABILITY as STRUCTURED_OUTPUT;
    use crate::test_support::{
        ADVISORY_PROBABILITY, ANSWERED_ID, CAUDRA_REQUEST_ID, DELETE_CAUTION, MCP_TOOL_CALL,
        TestServer, advisory_request, allow_once, mcp_form, permission_manager,
        selected_permission, settled,
    };

    const UPLOAD_CAUTION: &str = "Decision engine caution: May upload or send data (88%).";
    const OTHER_CLIENT: &str = "zed";
    const CLIENT_VERSION: &str = "0.0.0";
    const MCP_NOTE: &str = "Home Assistant lock devices always ask";
    const COMPUTER_PLACE: &str =
        "In computer `web-test` (desktop-ubuntu · isolated VM · network: public · no host folders)";
    const MCP_SERVER: &str = "deploys";
    const PREVIEW_PNG: &str = "iVBORw0KGgo=";
    const PREVIEW_PATH: &str = "/tmp/caudra/computer-screenshots/preview-0123456789abcdef.png";
    const REQUEST_CARD: &str = "call-1";
    const SPACE_PATH: &str = "Caudra/Release";
    const BLOCKED_TOOL: &str = "mcp:deploys.start";
    const FORGED_TOOL: &str = "history:read";
    const MCP_URL: &str = "https://example.com/authorize";
    const MCP_ELICITATION_ID: &str = "server-elicitation-1";
    const OTHER_MCP_SERVER: &str = "billing";
    const ELICITATION_COMPLETE_METHOD: &str = "elicitation/complete";
    const MCP_TASK_CALL: &str = "toolu_task";
    const BATCH_CHILD_CALL: &str = "";
    const MCP_CHILD_CALL: &str = "toolu_mcp:0";
    const NESTED_CHILD_CALL: &str = "toolu_mcp:0:1";
    const UNANNOUNCED_CHILD_CALL: &str = "toolu_unseen:0";
    /// Some providers mint ids that already contain the separator.
    const COLON_CALL: &str = "functions.batch:3";
    const COLON_CALL_CHILD: &str = "functions.batch:3:0";
    const DECLINE_ACTION: &str = "decline";
    /// A line limit no elicitation's routing fits in.
    const SMALL_LINE: usize = 1024;
    const UNROUTABLE_LINE: usize = 1;

    #[test_case(SMALL_LINE, false; "stand_in_cannot_answer")]
    #[test_case(UNROUTABLE_LINE, false; "unroutable_question_keeps_native_owner")]
    #[test_case(UNROUTABLE_LINE, true; "late_unroutable_client_keeps_question_replay")]
    fn an_unreadable_native_question_waits_for_a_client_that_can_read_it(
        max_line: usize,
        late: bool,
    ) {
        let mut test = Box::new(TestServer::with_session());
        test.session_mut().outbound = Outbound::unattached();
        let (limited, frames) = test.connect_taking(max_line);
        if !late {
            assert!(
                test.session()
                    .outbound
                    .join(&test.server.connections[&limited].outbound)
                    .is_empty()
            );
        }
        let question = QuestionEvent {
            request_id: test.answers.request_id().to_owned(),
            questions: vec![AskedQuestion {
                question: MCP_NOTE.repeat(SMALL_LINE),
                ..AskedQuestion::default()
            }],
            ..QuestionEvent::default()
        };
        present_native_question(
            &test.session().outbound,
            &test.session().pending,
            &test.sid,
            &question,
            None,
        );
        if late {
            let unsent = test
                .session()
                .outbound
                .join(&test.server.connections[&limited].outbound);
            assert!(unsent.is_empty());
            cancel_unsent(test.session(), &unsent);
        }
        if max_line == SMALL_LINE {
            let shown = frames.try_recv().unwrap().message();
            assert_eq!(shown["method"], NATIVE_QUESTION);
            assert_eq!(shown["params"]["_meta"]["caudra"]["replaced"], true);
            test.server.server.handle_response(
                limited,
                &json!({"id": shown["id"], "result": {"reply": MCP_NOTE}}),
            );
        } else {
            assert!(frames.is_empty());
        }
        assert!(
            test.session()
                .owner
                .answers()
                .is_pending(test.answers.request_id())
        );
        let (readable, readable_frames) = test.connect();
        assert!(
            test.session()
                .outbound
                .join(&test.server.connections[&readable].outbound)
                .is_empty()
        );
        let whole = readable_frames.try_recv().unwrap().message();
        assert_eq!(whole["params"]["question"], json!(question));
        test.server.server.handle_response(
            readable,
            &json!({"id": whole["id"], "result": {"reply": MCP_NOTE}}),
        );
        assert_eq!(test.answers.try_recv().unwrap(), MCP_NOTE);
    }

    #[test_case(EngineFlag::Deletes, ADVISORY_PROBABILITY, Some(DELETE_CAUTION); "known_caution")]
    #[test_case(EngineFlag::Uploads, ADVISORY_PROBABILITY, Some(UPLOAD_CAUTION); "upload_caution")]
    #[test_case(EngineFlag::Deletes, f64::NAN, None; "nan")]
    #[test_case(EngineFlag::Deletes, f64::INFINITY, None; "infinity")]
    #[test_case(EngineFlag::Deletes, -0.1, None; "negative")]
    #[test_case(EngineFlag::Deletes, 1.1, None; "over_one")]
    fn advisory_content_is_bounded_caution_text(
        flag: EngineFlag,
        probability: f64,
        caution: Option<&str>,
    ) {
        let request = advisory_request(flag, probability);
        let content = serde_json::to_value(permission_content(&request)).unwrap();
        let text = content[0]["content"]["text"].as_str().unwrap();
        if let Some(caution) = caution {
            assert!(text.contains(caution));
            assert!(text.contains(DECISION_ADVISORY_GUIDANCE));
        } else {
            assert_eq!(text, permission_scope_summary(&request.scopes));
        }
    }

    #[test_case(Some(COMPUTER_PLACE) ; "in_a_computer")]
    #[test_case(None ; "on_this_machine")]
    fn the_place_a_call_runs_reaches_the_client(place: Option<&str>) {
        let mut request = advisory_request(EngineFlag::Deletes, f64::NAN);
        request.presentation.place = place.map(str::to_owned);
        let sid = SessionId::from(SessionRef::generate().to_string());

        let AgentRequest::RequestPermissionRequest(asked) =
            permission_request(&sid, CAUDRA_REQUEST_ID.into(), &request, None)
        else {
            panic!("not a permission request");
        };

        let meta = serde_json::to_value(&asked.tool_call.meta).unwrap();
        assert_eq!(
            meta[META_NAMESPACE][PERMISSION_PLACE].as_str(),
            place,
            "{meta}"
        );
        assert_eq!(asked.options, permissions::permission_options());
    }

    #[test_case(None ; "from_a_request_without_one")]
    #[test_case(Some(BLOCKED_TOOL) ; "from_a_request_with_its_own")]
    fn a_forged_space_block_is_removed(tool: Option<&str>) {
        let block = |tool: &str| SpaceBlock {
            space: GENERAL,
            path: SPACE_PATH.to_owned(),
            tool: tool.to_owned(),
        };
        let own = tool.map(block);
        let mut request = advisory_request(EngineFlag::Deletes, f64::NAN);
        request.presentation.space_block.clone_from(&own);
        let mut card = ToolCallUpdate::new(REQUEST_CARD, ToolCallUpdateFields::new());
        set_meta(&mut card, SPACE_BLOCK, Some(json!(block(FORGED_TOOL))));
        let sid = SessionId::from(SessionRef::generate().to_string());

        let AgentRequest::RequestPermissionRequest(asked) =
            permission_request(&sid, REQUEST_CARD.to_owned(), &request, Some(&card))
        else {
            panic!("not a permission request");
        };

        let meta = serde_json::to_value(&asked.tool_call.meta).unwrap();
        assert_eq!(meta[META_NAMESPACE][SPACE_BLOCK], json!(own));
    }

    #[test]
    fn mcp_note_leads_the_permission_text() {
        let mut request = advisory_request(EngineFlag::Deletes, f64::NAN);
        request.mcp = Some(McpCallFacts {
            kind: McpServerKind::HomeAssistant,
            read_only: false,
            note: Some(MCP_NOTE.into()),
        });
        let content = serde_json::to_value(permission_content(&request)).unwrap();
        let text = content[0]["content"]["text"].as_str().unwrap();
        assert_eq!(
            text,
            format!(
                "{MCP_NOTE}\n\n{}",
                permission_scope_summary(&request.scopes)
            )
        );
    }

    #[test_case(Some(PREVIEW_PNG), None, &[json!({"type": "image", "data": PREVIEW_PNG, "mimeType": PNG_MIME})] ; "a_click_shows_its_target")]
    #[test_case(None, Some("Ctrl+C"), &[json!({"type": "text", "text": format!("{KEYS_HEADING}\n\n```\nCtrl+C\n```")})] ; "a_key_call_spells_its_keys")]
    #[test_case(None, Some("\"a```b\""), &[json!({"type": "text", "text": format!("{KEYS_HEADING}\n\n````\n\"a```b\"\n````")})] ; "typed_backticks_never_close_the_fence")]
    #[test_case(None, None, &[] ; "no_preview")]
    fn a_desktop_call_prompt_shows_its_preview_after_the_scopes(
        png: Option<&str>,
        keys: Option<&str>,
        shown: &[Value],
    ) {
        let mut request = advisory_request(EngineFlag::Deletes, f64::NAN);
        request.presentation.preview = Some(PermissionPreview {
            png: png.map(str::to_owned),
            path: Some(PREVIEW_PATH.to_owned()),
            keys: keys.map(str::to_owned),
        });

        let content = serde_json::to_value(permission_content(&request)).unwrap();
        let asked = serde_json::to_string(&permission_request(
            &SessionId::from(SessionRef::generate().to_string()),
            REQUEST_CARD.to_owned(),
            &request,
            None,
        ))
        .unwrap();

        let blocks: Vec<Value> = content.as_array().unwrap()[1..]
            .iter()
            .map(|item| item["content"].clone())
            .collect();
        assert_eq!(blocks, shown);
        assert_eq!(
            content[0]["content"]["text"],
            permission_scope_summary(&request.scopes)
        );
        assert!(!asked.contains(PREVIEW_PATH), "{asked}");
    }

    #[test]
    fn advisory_updates_do_not_replace_permission_authority_or_reopen_resolved_prompts() {
        let (outbound, out_rx) = Outbound::channel();
        let pending = PendingState::default();
        let sid = SessionId::from(SessionRef::generate().to_string());
        let announced = OpenCalls::new();
        let mut request = advisory_request(EngineFlag::Deletes, ADVISORY_PROBABILITY);
        let permissions = permission_manager();
        let asker = PermissionAsker {
            outbound: &outbound,
            pending: &pending,
            permissions: &permissions,
        };
        request_permission(&asker, &sid, &announced, request.clone());
        let initial = out_rx.try_recv().unwrap().message();
        assert!(
            initial["params"]["toolCall"]["content"][0]["content"]["text"]
                .as_str()
                .unwrap()
                .contains(DELETE_CAUTION)
        );
        let pending_id = *locked(&pending).asks.keys().next().unwrap();
        request.presentation.advisories[0].flag = EngineFlag::Uploads;
        present_permission_update(&outbound, &pending, &sid, &request, None);
        let updated = out_rx.try_recv().unwrap().message();
        assert_eq!(updated["method"], "session/update");
        assert_eq!(updated["params"]["update"]["toolCallId"], CAUDRA_REQUEST_ID);
        assert!(updated["params"]["update"]["rawInput"].is_null());
        assert_eq!(locked(&pending).asks.len(), 1);
        assert!(locked(&pending).asks.contains_key(&pending_id));
        resolve_presented_permission(&outbound, &pending, CAUDRA_REQUEST_ID);
        assert_eq!(
            out_rx.try_recv().unwrap().message()["method"],
            CANCEL_REQUEST_METHOD
        );
        present_permission_update(&outbound, &pending, &sid, &request, None);
        assert!(out_rx.is_empty());
    }

    /// A connection shown an open permission whole, then only part of a
    /// change to what it shows, answers it as one sent a stand-in.
    #[test_case(MCP_NOTE.len() => false ; "a_change_shown_whole")]
    #[test_case(SMALL_LINE => true ; "a_change_shown_shortened")]
    fn a_permission_changed_past_the_line_limit_is_answered_as_a_stand_in(
        note_bytes: usize,
    ) -> bool {
        let (outbound, frames) = Outbound::connection(ConnectionId::TEST, usize::MAX, SMALL_LINE);
        outbound.renders(&AskCaps::default());
        let pending = PendingState::default();
        let sid = SessionId::from(SessionRef::generate().to_string());
        let announced = OpenCalls::new();
        let mut request = advisory_request(EngineFlag::Deletes, f64::NAN);
        let permissions = permission_manager();
        let asker = PermissionAsker {
            outbound: &outbound,
            pending: &pending,
            permissions: &permissions,
        };
        request_permission(&asker, &sid, &announced, request.clone());
        let asked = frames.queue.try_recv().unwrap().message();
        assert!(asked["params"]["_meta"].is_null(), "{asked}");
        let id = *locked(&pending).asks.keys().next().unwrap();
        request.mcp = Some(McpCallFacts {
            kind: McpServerKind::HomeAssistant,
            read_only: false,
            note: Some("n".repeat(note_bytes)),
        });

        present_permission_update(&outbound, &pending, &sid, &request, None);

        let Answer::First { replaced, .. } = outbound.answer(&pending, id, ConnectionId::TEST)
        else {
            panic!("the first answer");
        };
        replaced
    }

    /// The client approves on a card it has, but answers the broker's own
    /// request, and reads what it approves from the inner call.
    #[test_case(MCP_TOOL_CALL, MCP_TOOL_CALL ; "an_announced_call_keeps_its_id")]
    #[test_case(MCP_CHILD_CALL, MCP_TOOL_CALL ; "a_child_is_shown_on_its_parent")]
    #[test_case(NESTED_CHILD_CALL, MCP_TOOL_CALL ; "a_nested_child_is_shown_on_its_root")]
    #[test_case(COLON_CALL, COLON_CALL ; "an_announced_id_with_a_separator_keeps_its_id")]
    #[test_case(COLON_CALL_CHILD, COLON_CALL ; "a_child_of_an_id_with_a_separator")]
    #[test_case(UNANNOUNCED_CHILD_CALL, UNANNOUNCED_CHILD_CALL ; "an_unannounced_id_passes_through")]
    fn a_permission_request_is_shown_on_the_call_the_client_saw(request_id: &str, shown: &str) {
        let (outbound, out_rx) = Outbound::channel();
        let pending = PendingState::default();
        let sid = SessionId::from(SessionRef::generate().to_string());
        let announced = OpenCalls::from([
            (MCP_TOOL_CALL.to_owned(), Arc::from(MCP_TOOL_CALL)),
            (COLON_CALL.to_owned(), Arc::from(COLON_CALL)),
        ]);
        let mut request = advisory_request(EngineFlag::Deletes, ADVISORY_PROBABILITY);
        request.id = request_id.to_owned();

        let permissions = permission_manager();
        let asker = PermissionAsker {
            outbound: &outbound,
            pending: &pending,
            permissions: &permissions,
        };
        request_permission(&asker, &sid, &announced, request.clone());
        let asked = out_rx.try_recv().unwrap().message();
        assert_eq!(asked["params"]["toolCall"]["toolCallId"], shown);
        assert_eq!(
            asked["params"]["toolCall"]["title"],
            request.presentation.action
        );
        assert_eq!(asked["params"]["toolCall"]["rawInput"], request.input);
        assert!(matches!(
            locked(&pending).asks.values().next(),
            Some(AskKind::Permission { request_id: asked_for, .. }) if asked_for == request_id
        ));

        present_permission_update(&outbound, &pending, &sid, &request, None);
        let updated = out_rx.try_recv().unwrap().message();
        assert_eq!(updated["params"]["update"]["toolCallId"], shown);
    }

    /// A change to an open permission is shown, and asked again, on the card
    /// it was asked on, which is not the one its own id names.
    #[test]
    fn a_changed_permission_stays_on_the_card_it_was_asked_on() {
        let (outbound, frames) = Outbound::connection(ConnectionId::TEST, usize::MAX, SMALL_LINE);
        outbound.renders(&AskCaps::default());
        let pending = PendingState::default();
        let sid = SessionId::from(SessionRef::generate().to_string());
        let mut request = advisory_request(EngineFlag::Deletes, ADVISORY_PROBABILITY);
        request.id = MCP_CHILD_CALL.to_owned();
        let permissions = permission_manager();
        let asker = PermissionAsker {
            outbound: &outbound,
            pending: &pending,
            permissions: &permissions,
        };
        ask_permission(
            &asker,
            &sid,
            MCP_TOOL_CALL.to_owned(),
            request.clone(),
            None,
        );
        request.presentation.advisories[0].flag = EngineFlag::Uploads;

        present_permission_update(&outbound, &pending, &sid, &request, None);

        let cards: Vec<Value> = frames
            .queue
            .drain()
            .map(|frame| {
                let message = frame.message();
                let params = &message["params"];
                let card = params.get("update").unwrap_or(&params["toolCall"]);
                card["toolCallId"].clone()
            })
            .collect();
        assert_eq!(cards, [MCP_TOOL_CALL; 3]);
    }

    fn allow_exact(lifetime: PermissionLifetime) -> PermissionAnswer {
        PermissionAnswer::AllowOption {
            option_id: "allow_exact".into(),
            lifetime,
        }
    }

    #[test_case(allow_once(ANSWERED_ID), true, allow_exact(PermissionLifetime::Once) ; "selected_option")]
    #[test_case(selected_permission(ANSWERED_ID, "allow_always"), true, allow_exact(PermissionLifetime::Conversation) ; "allow_always_is_exact_conversation")]
    #[test_case(selected_permission(ANSWERED_ID, "reject_always"), true, PermissionAnswer::DenyAlwaysLocal ; "representable_reject_always")]
    #[test_case(selected_permission(ANSWERED_ID, "reject_always"), false, PermissionAnswer::Deny ; "unrepresentable_reject_always_fails_closed_once")]
    #[test_case(serde_json::json!({ "id": ANSWERED_ID, "result": { "outcome": { "outcome": "cancelled" } } }), true, PermissionAnswer::Deny ; "cancelled_outcome")]
    #[test_case(serde_json::json!({ "id": ANSWERED_ID, "result": { "nonsense": true } }), true, PermissionAnswer::Deny ; "unparsable_result")]
    #[test_case(serde_json::json!({ "id": ANSWERED_ID, "error": { "code": -32603 } }), true, PermissionAnswer::Deny ; "jsonrpc_error")]
    fn permission_answer_maps_response(
        raw: Value,
        exact_project_deny: bool,
        expected: PermissionAnswer,
    ) {
        assert_eq!(permission_answer(&raw, exact_project_deny, false), expected);
    }

    fn url_elicitor(outbound: Outbound, pending: PendingState, url: bool) -> McpElicitor {
        McpElicitor::new(
            McpElicitors {
                outbound,
                pending,
                form: true,
                url,
            },
            SessionRef::generate().to_string(),
            Some(MCP_TOOL_CALL.into()),
            Arc::default(),
            EventSender::new(flume::unbounded().0, 0),
        )
    }

    fn url_request() -> ElicitRequest {
        ElicitRequest {
            mode: ElicitMode::Url {
                url: MCP_URL.into(),
                elicitation_id: Some(MCP_ELICITATION_ID.into()),
            },
            ..mcp_form()
        }
    }

    fn answer(action: &str) -> Value {
        json!({ "id": ANSWERED_ID, RESULT_FIELD: { ACTION_FIELD: action, "content": {} } })
    }

    /// A connection sent a form as a stand-in was shown none of it, so its
    /// acceptance cancels; any other answer, and any other connection's
    /// acceptance, stands.
    #[test_case(ACCEPT_ACTION, true, CANCEL_ACTION ; "a_stand_in_accepted_cancels")]
    #[test_case(ACCEPT_ACTION, false, ACCEPT_ACTION ; "the_form_accepted_accepts")]
    #[test_case(DECLINE_ACTION, true, DECLINE_ACTION ; "a_stand_in_declined_declines")]
    fn an_answer_counts_only_what_its_connection_was_shown(
        action: &str,
        replaced: bool,
        settled: &str,
    ) {
        let raw = answer(action);

        let shown = as_shown(&raw, replaced);

        assert_eq!(shown[RESULT_FIELD][ACTION_FIELD], settled);
    }

    /// A question takes only the answer to its own ask: one left on the
    /// shared channel for an earlier ask, such as its cancel, is dropped.
    #[test]
    fn a_question_takes_only_the_answer_to_its_own_ask() {
        let broker = AnswerBroker::default();
        let events = EventSender::new(flume::unbounded().0, 0);
        let earlier = broker.register(&events, |request_id| {
            caudra_agent::AgentEvent::AuthRequired {
                request_id,
                refused: None,
            }
        });
        let current = broker.register(&events, |request_id| {
            caudra_agent::AgentEvent::AuthRequired {
                request_id,
                refused: None,
            }
        });
        let stale_id = earlier.request_id().to_owned();
        drop(earlier);
        assert!(!broker.answer(&stale_id, CANCEL_ACTION.into()));
        assert!(broker.answer(current.request_id(), ACCEPT_ACTION.into()));
        assert_eq!(current.try_recv().unwrap(), ACCEPT_ACTION);
        assert!(!broker.answer(current.request_id(), CANCEL_ACTION.into()));
    }

    /// A connection sent a permission request, or a question asked as one,
    /// as a stand-in was shown none of the call, so only a rejection it
    /// picks stands and any other pick cancels; a connection sent it whole
    /// answers as it picked.
    #[test_case("allow_once", true => json!({"outcome": "cancelled"}) ; "a_stand_in_allowed_once_cancels")]
    #[test_case("allow_always", true => json!({"outcome": "cancelled"}) ; "a_stand_in_allowed_always_cancels")]
    #[test_case("answer_0", true => json!({"outcome": "cancelled"}) ; "a_stand_in_question_answered_cancels")]
    #[test_case("reject_once", true => json!({"outcome": "selected", "optionId": "reject_once"}) ; "a_stand_in_rejected_once_rejects")]
    #[test_case("reject_always", true => json!({"outcome": "selected", "optionId": "reject_always"}) ; "a_stand_in_rejected_always_rejects")]
    #[test_case("allow_once", false => json!({"outcome": "selected", "optionId": "allow_once"}) ; "the_request_allowed_allows")]
    fn a_permission_answer_counts_only_what_its_connection_was_shown(
        option: &str,
        replaced: bool,
    ) -> Value {
        let raw = selected_permission(ANSWERED_ID, option);

        as_shown(&raw, replaced)[RESULT_FIELD]["outcome"].clone()
    }

    /// An elicitation whose routing no connection's line limit takes is
    /// settled as cancelled at once, and nothing waits on it.
    #[test]
    fn an_mcp_elicitation_no_connection_can_be_sent_is_cancelled() {
        let (outbound, frames) = Outbound::connection(ConnectionId::TEST, usize::MAX, SMALL_LINE);
        outbound.renders(&AskCaps {
            url: true,
            ..AskCaps::default()
        });
        let pending = PendingState::default();
        let elicitor = url_elicitor(outbound, Arc::clone(&pending), true);
        let request = ElicitRequest {
            mode: ElicitMode::Url {
                url: format!("{MCP_URL}?{}", "q".repeat(SMALL_LINE)),
                elicitation_id: Some(MCP_ELICITATION_ID.into()),
            },
            ..mcp_form()
        };

        let response = smol::block_on(settled(
            "the unsendable elicitation",
            elicitor.elicit(MCP_SERVER, request),
        ));

        assert_eq!(response, ElicitResponse::unanswered(ElicitAction::Cancel));
        assert!(frames.queue.is_empty());
        assert!(locked(&pending).asks.is_empty());
    }

    #[test]
    fn an_mcp_elicitation_in_a_mode_the_client_lacks_is_declined_unsent() {
        let (outbound, out_rx) = Outbound::channel();
        let elicitor = url_elicitor(outbound, PendingState::default(), false);

        let response = smol::block_on(elicitor.elicit(MCP_SERVER, url_request()));

        assert_eq!(response, ElicitResponse::unanswered(ElicitAction::Decline));
        assert!(out_rx.is_empty());
    }

    /// The client learns the browser step is over once, under the id it was
    /// shown, and only for the server that asked.
    #[test]
    fn a_completed_url_elicitation_is_reported_to_the_client_once() {
        let (outbound, out_rx) = Outbound::channel();
        let pending = PendingState::default();
        let elicitor = url_elicitor(outbound, Arc::clone(&pending), true);

        let (response, forwarded) = smol::block_on(smol::future::zip(
            elicitor.elicit(MCP_SERVER, url_request()),
            async {
                let asked = out_rx.recv_async().await.unwrap().message();
                let Some(AskKind::Elicitation { request_id, reply }) =
                    locked(&pending).asks.remove(&asked["id"].as_i64().unwrap())
                else {
                    panic!("an MCP elicitation is outstanding");
                };
                assert!(
                    elicitor
                        .answers
                        .answer(&request_id, reply.decode(&json!({"action": "accept"})))
                );
                asked["params"]["elicitationId"].clone()
            },
        ));
        assert_eq!(response.action, ElicitAction::Accept);
        let withdrawn = out_rx.try_recv().unwrap().message();
        assert_eq!(withdrawn["method"], "$/cancel_request");

        elicitor.url_completed(OTHER_MCP_SERVER, MCP_ELICITATION_ID);
        assert!(out_rx.is_empty(), "another server's notice is not ours");
        elicitor.url_completed(MCP_SERVER, MCP_ELICITATION_ID);
        let completed = out_rx.try_recv().unwrap().message();
        assert_eq!(completed["method"], ELICITATION_COMPLETE_METHOD);
        assert_eq!(completed["params"]["elicitationId"], forwarded);
        elicitor.url_completed(MCP_SERVER, MCP_ELICITATION_ID);
        assert!(out_rx.is_empty(), "a repeated notice is reported once");
    }

    #[test_case(None, Some(MCP_TOOL_CALL) => Some(MCP_TOOL_CALL.to_owned()) ; "the_main_agents_own")]
    #[test_case(Some(MCP_TASK_CALL), Some(MCP_TOOL_CALL) => Some(MCP_TASK_CALL.to_owned()) ; "a_subagents_task")]
    #[test_case(None, Some(BATCH_CHILD_CALL) => None ; "none_for_a_batch_child")]
    #[test_case(Some(MCP_TOOL_CALL), Some(MCP_CHILD_CALL) => Some(MCP_TOOL_CALL.to_owned()) ; "an_mcp_childs_root")]
    fn an_mcp_elicitation_is_scoped_to_a_call_the_client_saw(
        root: Option<&str>,
        call: Option<&str>,
    ) -> Option<String> {
        let mut ctx = stub_ctx(&AgentMode::Build);
        ctx.root_tool_use_id = root.map(str::to_owned);
        ctx.tool_use_id = call.map(str::to_owned);
        shown_tool_call(&ctx)
    }

    #[test_case(false, false => false ; "neither_mode")]
    #[test_case(true, false => true ; "form")]
    #[test_case(false, true => true ; "url")]
    fn only_a_client_that_renders_elicitation_is_asked(form: bool, url: bool) -> bool {
        let client = ClientProfile {
            elicits_form: form,
            elicits_url: url,
            ..ClientProfile::default()
        };
        client
            .mcp_elicitors(&Outbound::channel().0, &PendingState::default())
            .is_some()
    }

    #[test_case(json!({}), None => false ; "a_plain_client")]
    #[test_case(json!({"_meta": {CLIENT_QUESTIONS_VIA_PERMISSION: true}}), None => true ; "the_meta_flag")]
    #[test_case(json!({"_meta": {CLIENT_QUESTIONS_VIA_PERMISSION: "yes"}}), None => false ; "a_flag_that_is_not_boolean")]
    #[test_case(json!({}), Some(PERMISSION_QUESTION_CLIENT) => true ; "the_legacy_client_name")]
    #[test_case(json!({}), Some(OTHER_CLIENT) => false ; "another_client_name")]
    fn questions_ride_permission_requests_when_the_client_asks(
        capabilities: Value,
        client: Option<&str>,
    ) -> bool {
        let mut request = json!({"protocolVersion": 1, "clientCapabilities": capabilities});
        if let Some(name) = client {
            request["clientInfo"] = json!({"name": name, "version": CLIENT_VERSION});
        }
        let profile = ClientProfile::from_initialize(&serde_json::from_value(request).unwrap());
        let (_, tools) = profile.question_tools(&Outbound::channel().0, &PendingState::default());
        tools.contains_key(QUESTION_TOOL_NAME)
    }

    #[test_case(json!({"_meta": {STRUCTURED_OUTPUT: 1, CLIENT_TASK_QUEUE: true}}) => true ; "a_structured_client_that_announced_it")]
    #[test_case(json!({"_meta": {CLIENT_TASK_QUEUE: true}}) => false ; "a_plain_client_that_announced_it")]
    #[test_case(json!({"_meta": {STRUCTURED_OUTPUT: 1}}) => false ; "a_structured_client_that_never_did")]
    fn only_a_structured_client_keeps_task_queues(capabilities: Value) -> bool {
        let request = json!({"protocolVersion": 1, "clientCapabilities": capabilities});
        ClientProfile::from_initialize(&serde_json::from_value(request).unwrap()).task_queue
    }

    #[test_case(json!({"_meta": {STRUCTURED_OUTPUT: 1, CLIENT_NATIVE_QUESTIONS: true}}) => true ; "a_structured_client_that_announced_it")]
    #[test_case(json!({"_meta": {CLIENT_NATIVE_QUESTIONS: true}}) => false ; "a_plain_client_that_announced_it")]
    #[test_case(json!({"_meta": {STRUCTURED_OUTPUT: 1}}) => false ; "a_structured_client_that_never_did")]
    fn only_a_structured_client_answers_native_questions(capabilities: Value) -> bool {
        let request = json!({"protocolVersion": 1, "clientCapabilities": capabilities});
        ClientProfile::from_initialize(&serde_json::from_value(request).unwrap()).native_questions
    }

    #[test_case(json!({"_meta": {CLIENT_EDITOR_SAVES: true}}) => true ; "a_client_that_announced_it")]
    #[test_case(json!({"_meta": {STRUCTURED_OUTPUT: 1}}) => false ; "a_client_that_never_did")]
    fn only_a_client_that_announced_editors_is_asked_to_save(capabilities: Value) -> bool {
        let request = json!({"protocolVersion": 1, "clientCapabilities": capabilities});
        ClientProfile::from_initialize(&serde_json::from_value(request).unwrap())
            .ask_caps()
            .editor_saves
    }

    #[test_case(json!({"_meta": {CLIENT_APPS_OPEN: true}}) => true ; "a_client_that_announced_it")]
    #[test_case(json!({"_meta": {CLIENT_EDITOR_SAVES: true}}) => false ; "a_client_that_never_did")]
    fn only_a_client_that_announced_it_opens_apps(capabilities: Value) -> bool {
        let request = json!({"protocolVersion": 1, "clientCapabilities": capabilities});
        ClientProfile::from_initialize(&serde_json::from_value(request).unwrap())
            .ask_caps()
            .apps_open
    }

    #[test_case(json!({"_meta": {CLIENT_COMPUTERS_OPEN: true}}) => true ; "a_client_that_announced_it")]
    #[test_case(json!({"_meta": {CLIENT_APPS_OPEN: true}}) => false ; "a_client_that_opens_only_apps")]
    fn only_a_client_that_announced_it_shows_computer_terminals(capabilities: Value) -> bool {
        let request = json!({"protocolVersion": 1, "clientCapabilities": capabilities});
        ClientProfile::from_initialize(&serde_json::from_value(request).unwrap())
            .ask_caps()
            .computers_open
    }

    #[test_case(json!({"_meta": {CLIENT_COMPUTER_DESKTOPS_OPEN: true}}) => true ; "a_client_that_announced_it")]
    #[test_case(json!({"_meta": {CLIENT_COMPUTERS_OPEN: true}}) => false ; "a_client_that_shows_only_terminals")]
    fn only_a_client_that_announced_it_shows_computer_desktops(capabilities: Value) -> bool {
        let request = json!({"protocolVersion": 1, "clientCapabilities": capabilities});
        ClientProfile::from_initialize(&serde_json::from_value(request).unwrap())
            .ask_caps()
            .computer_desktops_open
    }

    /// A flagged client's session keeps the agent's own question tools, and its MCP servers
    /// still ask through the client's forms.
    #[test]
    fn a_flagged_client_keeps_the_agents_own_question_tools() {
        let client = ClientProfile {
            elicits_form: true,
            native_questions: true,
            ..ClientProfile::default()
        };
        let (outbound, pending) = (Outbound::channel().0, PendingState::default());

        let (excluded, tools) = client.question_tools(&outbound, &pending);

        assert!(excluded.is_empty());
        assert!(tools.is_empty());
        assert!(client.mcp_elicitors(&outbound, &pending).is_some());
    }

    const SECRET_NAME: &str = "GH_TOKEN";
    const SECRET_CANARY: &str = "secret-canary-4711";
    const SECRET_LEAKED: &str = "the secret's value must reach only the vault";
    const FORM_MODE: &str = "form";

    fn secret_input() -> Value {
        json!({
            "name": SECRET_NAME,
            "label": "GitHub token",
            "reason": "gh needs it to open the pull request",
        })
    }

    /// A session context with a vault and an answer channel, and the sender
    /// the client's answers settle on.
    fn secret_ctx(state: &StateDir) -> (ToolContext, Arc<AnswerBroker>) {
        let mut ctx = stub_ctx(&AgentMode::Build);
        ctx.session_id = Some(SessionRef::generate());
        ctx.tool_use_id = Some(MCP_TOOL_CALL.into());
        ctx.secrets = Some(SecretVaults::for_session(
            state,
            CaudraSessionId::generate(),
        ));
        let answers = Arc::new(AnswerBroker::default());
        ctx.answers = Some(Arc::clone(&answers));
        (ctx, answers)
    }

    #[test]
    fn a_secret_asked_through_a_form_lands_only_in_the_vault() {
        let temp = TempDir::new().unwrap();
        let state = StateDir::from_path(temp.path().to_path_buf());
        let (outbound, out_rx) = Outbound::channel();
        let pending = PendingState::default();
        let client = ClientProfile {
            elicits_form: true,
            ..ClientProfile::default()
        };
        let (_, tools) = client.question_tools(&outbound, &pending);
        let (ctx, answers) = secret_ctx(&state);
        let secrets = ctx.secrets.clone().unwrap();

        let (result, asked) = smol::block_on(smol::future::zip(
            tools[REQUEST_SECRET_TOOL_NAME].call(secret_input(), ctx),
            async {
                let asked = out_rx.recv_async().await.unwrap().message();
                let answer = json!({
                    RESULT_FIELD: {
                        "action": "accept",
                        "content": {elicitation::SECRET_FIELD: SECRET_CANARY},
                    },
                });
                let Some(AskKind::Elicitation { request_id, reply }) =
                    locked(&pending).asks.remove(&asked["id"].as_i64().unwrap())
                else {
                    panic!("the secret is pending");
                };
                assert!(answers.answer(&request_id, reply.decode(&answer[RESULT_FIELD])));
                asked
            },
        ));

        let text = result.unwrap();
        assert_eq!(asked["params"]["mode"], FORM_MODE, "{asked}");
        assert!(!text.contains(SECRET_CANARY), "{SECRET_LEAKED}: {text}");
        assert!(text.contains(SECRET_NAME), "{text}");
        let injected = secrets
            .overlay(GENERAL)
            .into_iter()
            .find(|(name, _)| name == SECRET_NAME)
            .map(|(_, value)| value.into_string().unwrap());
        assert_eq!(injected.as_deref(), Some(SECRET_CANARY));
    }

    #[test_case(false ; "a_plain_client")]
    #[test_case(true ; "a_permission_only_client")]
    fn a_client_without_a_form_refuses_a_secret_unasked(via_permission: bool) {
        let temp = TempDir::new().unwrap();
        let state = StateDir::from_path(temp.path().to_path_buf());
        let (outbound, out_rx) = Outbound::channel();
        let client = ClientProfile {
            asks_via_permission: via_permission,
            ..ClientProfile::default()
        };
        let (_, tools) = client.question_tools(&outbound, &PendingState::default());
        let (ctx, _answers) = secret_ctx(&state);

        let error =
            smol::block_on(tools[REQUEST_SECRET_TOOL_NAME].call(secret_input(), ctx)).unwrap_err();

        assert_eq!(error.message, secret::NO_UI);
        assert_eq!(error.failure, ToolFailure::Other);
        assert!(out_rx.is_empty());
    }
}
