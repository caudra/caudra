//! The session's hooks: listing and history read, arming asks like any write, and disarming
//! one's own hook needs no prompt.

use std::borrow::Cow;
use std::fmt::Write;
use std::path::Path;
use std::sync::OnceLock;

use caudra_hooks::args::ArgDecl;
use caudra_hooks::request::{HookError, HookRequest, HookResponse};
use caudra_hooks::snapshot::{
    ActionRow, ArmOrigin, Availability, ErrorView, FiringDetail, FiringSummary, HookSnapshot,
    HookStatus, WaitReason,
};
use caudra_hooks::spec::{HookAction, HookSpec};
use jiff::Timestamp;
use serde_json::{Value, json};

use crate::code::hosted::HostedCall;
use crate::hooks::authorization::{ArmApproval, ArmReview};
use crate::hooks::handle::HookHandle;
use crate::hooks::manager::spelled;
use crate::permissions::{
    DECISION_SOURCE_USER_ALWAYS, DECISION_SOURCE_USER_ONCE, DECISION_SOURCE_USER_SESSION,
};
use crate::tools::registry::{
    BoxFuture, ExecFuture, HeaderFuture, HeaderResult, ParseError, PermissionScopes, Tool,
    ToolEffect, ToolError, ToolExecResult, ToolFailure, ToolInvocation,
};
use crate::tools::schema::{ParamKind, ParamSchema, Property, to_json_schema, validate};
use crate::tools::{
    DescriptionContext, HOOK_TOOL_NAME, PermissionIntent, ToolAudience, ToolContext,
};
use crate::types::{TextOutput, ToolOutput, counted};

pub const DESCRIPTION: &str = "Inspect and manage this session's hooks: a fixed prompt or a short TypeScript handler that reacts to events in this session, such as the session going idle, a goal finishing, or a schedule coming due. A hook belongs to this session and acts only while it is open; an app runs with no session open.

Actions:
- `list`: every hook this session registered, with its kind, status, triggers and args.
- `history`: this session's newest firings, only one hook's when you pass `name`, at most `limit` (20 by default, at most 50). Pass `fire_id` to see one firing's event and its actions.
- `arm`: register and arm `name`. Pass `source`, a handler whose `export const meta` header declares its name, description and triggers, or `prompt` with `meta`, that header as an object. Without either, arms the registered hook again. `args` replaces the stored args.
- `disarm`: stop `name` and drop its queued firings and deliveries.

Arming asks for permission unless YOLO, Auto, an allow rule or autopilot settles it, and Plan mode refuses it. Changing the spec or args needs a new approval. A deny rule or Plan mode added later stops the hook from acting, and a hook armed without a person stops once nothing settles it without one. Disarming needs no prompt. Tell the user what you armed.

Input: { action: \"list\" | \"history\" | \"arm\" | \"disarm\", name?: string, source?: string, prompt?: string, meta?: object, args?: object, fire_id?: string, limit?: integer }";

pub const UNAVAILABLE: &str = "this session has no hook runtime: hooks need an \
     interactive session with experimental.hooks on";
/// The scope of every arming of `name` is `hook:<name>`, which permission rules match.
pub const ARM_SCOPE_PREFIX: &str = "hook:";
pub const DISARM_SCOPE_PREFIX: &str = "disarm:";
pub const READ_SCOPE: &str = "read";

const ACTION_FIELD: &str = "action";
const NAME_FIELD: &str = "name";
const SOURCE_FIELD: &str = "source";
const PROMPT_FIELD: &str = "prompt";
const META_FIELD: &str = "meta";
const ARGS_FIELD: &str = "args";
const FIRE_ID_FIELD: &str = "fire_id";
const LIMIT_FIELD: &str = "limit";
const HOOKS_FIELD: &str = "hooks";
const ACTION_LIST: &str = "list";
const ACTION_HISTORY: &str = "history";
const ACTION_ARM: &str = "arm";
const ACTION_DISARM: &str = "disarm";
const ACTIONS: &[&str] = &[ACTION_LIST, ACTION_HISTORY, ACTION_ARM, ACTION_DISARM];
const NAME_REQUIRED: &str = "name is required for arm and disarm";
const ONLY_ARM: &str = "source, prompt, meta and args are only accepted for arm";
const ONE_ACTION: &str = "pass either source or prompt, not both";
const META_ONLY_PROMPT: &str = "meta goes with prompt; a source declares its own meta";
const BLANK: &str = "must not be blank";
const UNKNOWN_ACTION: &str = "unknown action";
const UNEXPECTED_RESPONSE: &str =
    "the hook runtime answered with something this tool does not read";
/// The decision sources of a person's answer to the arming's prompt. Any other source settled it
/// without one.
const PERSON_SOURCES: [&str; 3] = [
    DECISION_SOURCE_USER_ONCE,
    DECISION_SOURCE_USER_SESSION,
    DECISION_SOURCE_USER_ALWAYS,
];

const HOOK_NOUN: &str = "hook";
const FIRING_NOUN: &str = "firing";
const INVALID: &str = "invalid";
const ARMED: &str = "armed";
const AVAILABLE: &str = "available";
const DISARMED: &str = "disarmed";
const REQUIRED: &str = "required";
const DEFAULT_LABEL: &str = "default ";
const NO_HOOKS: &str = "No hooks are registered in this session.";
const TRIGGERS_LABEL: &str = "triggers: ";
const ARG_LABEL: &str = "arg ";
const DIGEST_LABEL: &str = "digest ";

const NO_FIRINGS: &str = "No firings in this session yet.";
const DETAIL_HINT: &str = "Pass fire_id for one firing's event, actions and state patch.";
const REPEATS_MARK: &str = "\u{d7}";
const CONSUMED: &str = "consumed";
const RESULT_ARROW: &str = "\u{2192} ";
const REASON_LABEL: &str = "reason: ";
const ERROR_LABEL: &str = "error: ";
const SOURCE_LABEL: &str = "source: ";
const QUEUED_LABEL: &str = "queued ";
const DEFERRED_LABEL: &str = "deferred until ";
const STARTED_LABEL: &str = "started ";
const FINISHED_LABEL: &str = "finished ";
const POLLS_LABEL: &str = "polls: ";
const STATE_LABEL: &str = "state: ";
const EVENT_LABEL: &str = "event: ";
const ACTIONS_LABEL: &str = "actions:";
const NO_ACTIONS: &str = "actions: none";
const PATCH_LABEL: &str = "state patch: ";
const WAITS_LABEL: &str = "waits: ";
const TURN_LABEL: &str = "turn: ";
const STORED_PREVIEW: &str = " (stored as a preview)";
const LINE_PREFIX: &str = "L";
const INDENT: &str = "  ";
const FIELD_SEPARATOR: &str = " \u{b7} ";
const LIST_SEPARATOR: &str = ", ";
const TIME_FORMAT: &str = "%Y-%m-%dT%H:%M:%SZ";

/// The whole answer, so a firing with a large event or many actions cannot flood the context.
const MAX_ANSWER_BYTES: usize = 32 * 1024;
/// Bytes of a firing's event JSON kept in its trace.
const MAX_EVENT_BYTES: usize = 8 * 1024;
/// Bytes of a firing's state patch JSON kept in its trace.
const MAX_PATCH_BYTES: usize = 8 * 1024;
const TRUNCATED_JSON: &str = "\u{2026}[truncated]";
const TRUNCATED_ANSWER: &str = "\n\u{2026}[truncated: the answer reached its 32 KiB bound]";

static ACTION_PARAM: ParamSchema = ParamSchema::Enum {
    variants: ACTIONS,
    description: "What to do.",
};
static NAME_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "Required for arm and disarm. Narrows history to one hook.",
};
static SOURCE_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "For arm: a TypeScript handler starting with its `export const meta` header.",
};
static PROMPT_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "For arm: fixed text the session receives when the hook fires.",
};
static META_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::Object,
    description: "For arm with prompt: the header, with name, description and triggers.",
};
static ARGS_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::Object,
    description: "Args for arm. Omit to reuse stored args or defaults.",
};
static FIRE_ID_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "A firing of this session, for history: its event, actions and state patch.",
};
static LIMIT_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::Integer,
    description: "Most firings a history answer lists: 20 by default, at most 50.",
};
static PROPERTIES: &[Property] = &[
    (ACTION_FIELD, &ACTION_PARAM, true, &[]),
    (NAME_FIELD, &NAME_PARAM, false, &[]),
    (SOURCE_FIELD, &SOURCE_PARAM, false, &[]),
    (PROMPT_FIELD, &PROMPT_PARAM, false, &[]),
    (META_FIELD, &META_PARAM, false, &[]),
    (ARGS_FIELD, &ARGS_PARAM, false, &[]),
    (FIRE_ID_FIELD, &FIRE_ID_PARAM, false, &[]),
    (LIMIT_FIELD, &LIMIT_PARAM, false, &[]),
];
static SCHEMA: ParamSchema = ParamSchema::Object {
    properties: PROPERTIES,
    description: "",
    reject_unknown: true,
};

pub struct HookTool;

impl Tool for HookTool {
    fn name(&self) -> &str {
        HOOK_TOOL_NAME
    }

    fn description(&self, _ctx: &DescriptionContext) -> Cow<'_, str> {
        Cow::Borrowed(DESCRIPTION)
    }

    fn schema(&self) -> Value {
        to_json_schema(&SCHEMA)
    }

    fn audience(&self) -> ToolAudience {
        ToolAudience::MAIN
    }

    fn has_read_only_calls(&self) -> bool {
        true
    }

    fn parse(&self, input: &Value) -> Result<Box<dyn ToolInvocation>, ParseError> {
        Ok(Box::new(HookCall {
            request: parse_request(input)?,
            review: OnceLock::new(),
        }))
    }
}

struct HookCall {
    request: HookRequest,
    /// The exact registration an arming arms, resolved before the gateway weighs it, so the
    /// prompt and every rule see the effective spec and args.
    review: OnceLock<ArmReview>,
}

impl ToolInvocation for HookCall {
    /// Disarming one of the session's own hooks only stops it, so every mode may.
    fn call_effect(&self, _registered: ToolEffect) -> ToolEffect {
        match self.request {
            HookRequest::Arm { .. } => ToolEffect::Mutating,
            _ => ToolEffect::ReadOnly,
        }
    }

    fn preflight<'a>(
        &'a self,
        ctx: &'a ToolContext,
    ) -> BoxFuture<'a, Result<Option<PermissionIntent>, ToolError>> {
        Box::pin(async move {
            let HookRequest::Arm {
                name, spec, args, ..
            } = &self.request
            else {
                return Ok(None);
            };
            let Ok(handle) = hook_handle(ctx) else {
                return Ok(None);
            };
            let review = handle
                .review(name.clone(), spec.clone(), args.clone())
                .await
                .map_err(|error| ToolError::new(failure_of(&error), error.to_string()))?;
            let _ = self.review.set(review);
            Ok(None)
        })
    }

    fn permission_scopes<'a>(
        &'a self,
        _ctx: &'a ToolContext,
    ) -> BoxFuture<'a, Option<PermissionScopes>> {
        let scope = match self.review.get() {
            Some(review) => review.scope(),
            None => scope(&self.request),
        };
        Box::pin(async { Some(PermissionScopes::single(scope)) })
    }

    fn permission_input(&self) -> Option<&Value> {
        self.review.get().map(|review| &review.input)
    }

    fn abandon<'a>(&'a self, ctx: &'a ToolContext) -> BoxFuture<'a, ()> {
        settlement(ctx);
        Box::pin(std::future::ready(()))
    }

    fn start_header(&self, _root: &Path) -> HeaderFuture {
        HeaderFuture::Ready(HeaderResult::plain(header(&self.request)))
    }

    fn execute<'a>(self: Box<Self>, ctx: &'a ToolContext) -> ExecFuture<'a> {
        Box::pin(async move {
            let handle = match hook_handle(ctx) {
                Ok(handle) => handle,
                Err(failure) => return error(failure.failure, failure.message),
            };
            let approval = self
                .review
                .into_inner()
                .zip(settlement(ctx))
                .map(|(review, by)| ArmApproval {
                    registration: review.registration,
                    silent: (!PERSON_SOURCES.contains(&by)).then(|| by.to_owned()),
                });
            let answer = handle.request_from_tool(self.request, approval).await;
            render(answer, ctx.hosted.as_ref())
        })
    }
}

/// What the gateway settled the arming of this call with, taken once. `None` when no
/// enforcement let an arming through, which the runtime refuses.
fn settlement(ctx: &ToolContext) -> Option<&'static str> {
    ctx.tool_use_id
        .as_deref()
        .and_then(|id| ctx.permissions.take_arm_settlement(id))
}

/// The permission scope of `request` before its arming is reviewed: `hook:<name>` for an
/// arming, `disarm:<name>`, or `read`.
pub fn scope(request: &HookRequest) -> String {
    match request {
        HookRequest::Arm { name, .. } => format!("{ARM_SCOPE_PREFIX}{name}"),
        HookRequest::Disarm { name } => format!("{DISARM_SCOPE_PREFIX}{name}"),
        _ => READ_SCOPE.to_owned(),
    }
}

fn hook_handle(ctx: &ToolContext) -> Result<HookHandle, ToolError> {
    ctx.session_id
        .as_ref()
        .and_then(|session| HookHandle::lookup(session.id()))
        .ok_or_else(|| ToolError::new(ToolFailure::Other, UNAVAILABLE))
}

/// A blank `name` or `fire_id` is refused rather than sent: the runtime would answer it with an
/// empty history or an unknown firing, which says less than the refusal.
fn parse_request(input: &Value) -> Result<HookRequest, ParseError> {
    let input = validate(&SCHEMA, input.clone())?;
    let text = |field: &str| match input.get(field).and_then(Value::as_str) {
        Some(value) if value.trim().is_empty() => {
            Err(ParseError::custom(format!("{field} {BLANK}")))
        }
        value => Ok(value.map(str::to_owned)),
    };
    let name = || text(NAME_FIELD)?.ok_or_else(|| ParseError::custom(NAME_REQUIRED));
    let action = input
        .get(ACTION_FIELD)
        .and_then(Value::as_str)
        .unwrap_or_default();
    if action != ACTION_ARM
        && [SOURCE_FIELD, PROMPT_FIELD, META_FIELD, ARGS_FIELD]
            .iter()
            .any(|field| input.get(*field).is_some())
    {
        return Err(ParseError::custom(ONLY_ARM));
    }
    Ok(match action {
        ACTION_LIST => HookRequest::List,
        ACTION_ARM => HookRequest::Arm {
            name: name()?,
            spec: spec(&input, text(SOURCE_FIELD)?, text(PROMPT_FIELD)?)?.map(Box::new),
            args: input.get(ARGS_FIELD).cloned(),
            origin: ArmOrigin::Manual,
        },
        ACTION_DISARM => HookRequest::Disarm { name: name()? },
        ACTION_HISTORY => HookRequest::History {
            name: text(NAME_FIELD)?,
            fire_id: text(FIRE_ID_FIELD)?,
            limit: input
                .get(LIMIT_FIELD)
                .and_then(Value::as_u64)
                .map(|limit| usize::try_from(limit).unwrap_or(usize::MAX)),
        },
        other => return Err(ParseError::custom(format!("{UNKNOWN_ACTION}: {other}"))),
    })
}

/// The spec an arming registers, or `None` to arm the registered one again.
fn spec(
    input: &Value,
    source: Option<String>,
    prompt: Option<String>,
) -> Result<Option<HookSpec>, ParseError> {
    let meta = input.get(META_FIELD).cloned();
    match (source, prompt) {
        (Some(_), Some(_)) => Err(ParseError::custom(ONE_ACTION)),
        (Some(_), None) if meta.is_some() => Err(ParseError::custom(META_ONLY_PROMPT)),
        (Some(source), None) => Ok(Some(HookSpec::source(source))),
        (None, Some(prompt)) => Ok(Some(HookSpec {
            action: HookAction::Prompt(prompt),
            meta,
        })),
        (None, None) if meta.is_some() => Err(ParseError::custom(META_ONLY_PROMPT)),
        (None, None) => Ok(None),
    }
}

fn header(request: &HookRequest) -> String {
    match request {
        HookRequest::Arm { name, .. } => format!("{ACTION_ARM} {name}"),
        HookRequest::Disarm { name } => format!("{ACTION_DISARM} {name}"),
        HookRequest::History {
            fire_id: Some(subject),
            ..
        }
        | HookRequest::History {
            name: Some(subject),
            ..
        } => format!("{ACTION_HISTORY} {subject}"),
        HookRequest::History { .. } => ACTION_HISTORY.to_owned(),
        _ => ACTION_LIST.to_owned(),
    }
}

fn render(answer: Result<HookResponse, HookError>, hosted: Option<&HostedCall>) -> ToolExecResult {
    if let (Some(hosted), Ok(answer)) = (hosted, &answer) {
        hosted.offer_detail(answer);
    }
    match answer {
        Ok(HookResponse::Hooks(hooks)) => {
            if let Some(hosted) = hosted {
                hosted.offer(json!({ HOOKS_FIELD: hooks }));
            }
            summarized(render_list(&hooks), counted(hooks.len(), HOOK_NOUN))
        }
        Ok(HookResponse::Firings(firings)) => summarized(
            render_firings(&firings),
            counted(firings.len(), FIRING_NOUN),
        ),
        Ok(HookResponse::Firing(detail)) => {
            summarized(render_firing(&detail), detail.firing.status.to_string())
        }
        Ok(HookResponse::Hook(hook)) => {
            let mut lines = Vec::new();
            hook_lines(&hook, &mut lines);
            let summary = match hook.availability {
                Availability::Armed => ARMED.to_owned(),
                _ => DISARMED.to_owned(),
            };
            summarized(lines.join("\n"), summary)
        }
        Ok(_) => error(ToolFailure::Other, UNEXPECTED_RESPONSE.to_owned()),
        Err(failure) => error(failure_of(&failure), failure.to_string()),
    }
}

fn failure_of(error: &HookError) -> ToolFailure {
    match error {
        HookError::UnknownHook { .. } | HookError::UnknownFiring { .. } => ToolFailure::NotFound,
        HookError::Invalid { .. } | HookError::Args { .. } => ToolFailure::InvalidInput,
        HookError::Refused { .. } => ToolFailure::Denied,
        HookError::Unavailable
        | HookError::NotWaiting { .. }
        | HookError::SessionNotSaved { .. }
        | HookError::Storage(_)
        | HookError::Internal(_) => ToolFailure::Other,
    }
}

fn render_list(hooks: &[HookSnapshot]) -> String {
    if hooks.is_empty() {
        return NO_HOOKS.to_owned();
    }
    let mut lines = Vec::new();
    for hook in hooks {
        hook_lines(hook, &mut lines);
    }
    lines.join("\n")
}

fn hook_lines(hook: &HookSnapshot, lines: &mut Vec<String>) {
    let mut head = format!(
        "- {} [{}] {}",
        hook.name,
        hook.kind.as_str(),
        availability(hook)
    );
    if matches!(hook.availability, Availability::Invalid { .. }) {
        lines.push(head);
        return;
    }
    let _ = write!(
        head,
        "{FIELD_SEPARATOR}{}: {}{FIELD_SEPARATOR}{DIGEST_LABEL}{}",
        status(hook.status),
        hook.description,
        hook.digest
    );
    lines.push(head);
    if !hook.triggers.is_empty() {
        let kinds: Vec<String> = hook
            .triggers
            .iter()
            .map(|trigger| spelled(trigger.kind))
            .collect();
        lines.push(format!(
            "{INDENT}{TRIGGERS_LABEL}{}",
            kinds.join(LIST_SEPARATOR)
        ));
    }
    lines.extend(
        hook.declared_args
            .iter()
            .map(|arg| format!("{INDENT}{ARG_LABEL}{}", arg_text(arg))),
    );
}

fn availability(hook: &HookSnapshot) -> String {
    match &hook.availability {
        Availability::Armed => match hook.armed {
            Some(origin) => format!("{ARMED} ({origin})"),
            None => ARMED.to_owned(),
        },
        Availability::Available => AVAILABLE.to_owned(),
        Availability::Invalid { reason } => format!("{INVALID}: {reason}"),
    }
}

fn status(status: HookStatus) -> String {
    match status {
        HookStatus::Idle => "idle".to_owned(),
        HookStatus::Running => "running".to_owned(),
        HookStatus::Queued { waiting } => format!("queued ({waiting} waiting)"),
        HookStatus::Deferred { until } => format!("deferred until {}", time(until)),
        HookStatus::BackingOff { until } => format!("backing off until {}", time(until)),
        HookStatus::Paused => "paused".to_owned(),
        HookStatus::Failed => "failed".to_owned(),
    }
}

fn arg_text(arg: &ArgDecl) -> String {
    let requirement = match &arg.spec.default {
        Some(default) => format!("{DEFAULT_LABEL}{default}"),
        None => REQUIRED.to_owned(),
    };
    let mut text = format!("{} ({}, {requirement})", arg.name, spelled(arg.spec.kind));
    if let Some(description) = &arg.spec.description {
        let _ = write!(text, ": {description}");
    }
    text
}

/// A row per firing, newest first, ending in what a reader looks at first: the error, the
/// reason, or the first thing it did.
fn render_firings(firings: &[FiringSummary]) -> String {
    if firings.is_empty() {
        return NO_FIRINGS.to_owned();
    }
    let mut lines: Vec<String> = firings.iter().map(firing_line).collect();
    lines.push(DETAIL_HINT.to_owned());
    lines.join("\n")
}

fn firing_line(firing: &FiringSummary) -> String {
    let mut line = format!("{} {}", time(firing.queued_at), firing_head(firing));
    if let Some(error) = &firing.error {
        let _ = write!(line, "{FIELD_SEPARATOR}{}", error_text(error));
    } else if let Some(reason) = &firing.reason {
        let _ = write!(line, "{FIELD_SEPARATOR}{reason}");
    } else if let Some(action) = firing.first_action {
        let _ = write!(line, "{FIELD_SEPARATOR}{RESULT_ARROW}{}", action.as_str());
    }
    line
}

/// `fire_id` leads because a trace takes one.
fn firing_head(firing: &FiringSummary) -> String {
    let mut head = format!(
        "{} {} {}[{}] {}",
        firing.fire_id,
        firing.hook,
        spelled(firing.trigger),
        firing.trigger_index,
        firing.status
    );
    if firing.repeats > 1 {
        let _ = write!(head, " {REPEATS_MARK}{}", firing.repeats);
    }
    if firing.consumed {
        let _ = write!(head, " {CONSUMED}");
    }
    head
}

/// The firing, what happened to it and when, its event, a row per action, and its state patch.
/// The event and the patch are capped first, since either alone could fill the answer.
fn render_firing(detail: &FiringDetail) -> String {
    let firing = &detail.firing;
    let mut lines = vec![firing_head(firing)];
    if let Some(reason) = &firing.reason {
        lines.push(format!("{REASON_LABEL}{reason}"));
    }
    if let Some(error) = &firing.error {
        lines.push(format!("{ERROR_LABEL}{}", error_text(error)));
    }
    if let Some(source) = &detail.error_source {
        lines.push(format!("{INDENT}{SOURCE_LABEL}{}", source.trim()));
    }
    let timings: Vec<String> = [
        Some((QUEUED_LABEL, firing.queued_at)),
        firing.deferred_until.map(|at| (DEFERRED_LABEL, at)),
        firing.started_at.map(|at| (STARTED_LABEL, at)),
        firing.finished_at.map(|at| (FINISHED_LABEL, at)),
    ]
    .into_iter()
    .flatten()
    .map(|(label, at)| format!("{label}{}", time(at)))
    .collect();
    lines.push(timings.join(FIELD_SEPARATOR));
    let mut effort = format!("{POLLS_LABEL}{}", firing.polls);
    if let Some(outcome) = firing.state_outcome {
        let _ = write!(effort, "{FIELD_SEPARATOR}{STATE_LABEL}{outcome}");
    }
    lines.push(effort);
    lines.push(format!(
        "{EVENT_LABEL}{}",
        capped_json(&detail.event, detail.event_cut, MAX_EVENT_BYTES)
    ));
    if detail.actions.is_empty() {
        lines.push(NO_ACTIONS.to_owned());
    } else {
        lines.push(ACTIONS_LABEL.to_owned());
        lines.extend(detail.actions.iter().map(action_line));
    }
    if let Some(patch) = &detail.state_patch {
        lines.push(format!(
            "{PATCH_LABEL}{}",
            capped_json(patch, detail.patch_cut, MAX_PATCH_BYTES)
        ));
    }
    lines.join("\n")
}

fn action_line(action: &ActionRow) -> String {
    let mut line = format!("{INDENT}#{}", action.seq);
    if let Some(at) = action.line {
        let _ = write!(line, " {LINE_PREFIX}{at}");
    }
    let _ = write!(line, " {} {}", action.kind.as_str(), action.status);
    if !action.summary.is_empty() {
        let _ = write!(line, ": {}", action.summary);
    }
    if let Some(error) = &action.error {
        let _ = write!(line, "{FIELD_SEPARATOR}{ERROR_LABEL}{error}");
    }
    if let Some(wait) = action.wait {
        let _ = write!(line, "{FIELD_SEPARATOR}{WAITS_LABEL}{}", wait_text(wait));
    } else if let Some(outcome) = action.turn_outcome {
        let _ = write!(line, "{FIELD_SEPARATOR}{TURN_LABEL}{}", spelled(outcome));
        if let Some(cost) = action.turn_cost {
            let _ = write!(line, ", ${cost:.4}");
        }
    }
    line
}

fn wait_text(reason: WaitReason) -> String {
    match reason {
        WaitReason::FiringUnfinished => "waiting for the firing to finish".to_owned(),
        WaitReason::Paused => "hooks are paused".to_owned(),
        WaitReason::HumanPromptQueued => "a human prompt goes first".to_owned(),
        WaitReason::ModalOpen => "a dialog is open".to_owned(),
        WaitReason::Busy => "the session is busy".to_owned(),
        WaitReason::PeersFirst => "peer messages go first".to_owned(),
        WaitReason::TurnRateFull { until } => {
            format!("the turn rate is full until {}", time(until))
        }
        WaitReason::UnattendedCap { cap } => {
            format!("the cap of {cap} unattended turns is reached")
        }
        WaitReason::Backoff { until } => format!("backing off until {}", time(until)),
        WaitReason::ExpiresAt { at } => format!("expires at {}", time(at)),
    }
}

/// `kind: message`, then `(L3:9)` when the error carries a script position.
fn error_text(error: &ErrorView) -> String {
    let mut text = format!("{}: {}", error.kind, error.message);
    if let Some(line) = error.line {
        let _ = write!(text, " ({LINE_PREFIX}{line}");
        if let Some(column) = error.column {
            let _ = write!(text, ":{column}");
        }
        text.push(')');
    }
    text
}

/// Compact JSON with its `$untrusted` wrappers, cut at a character boundary past `limit`.
fn capped_json(value: &Value, stored_as_preview: bool, limit: usize) -> String {
    let mut text = value.to_string();
    if text.len() > limit {
        text.truncate(text.floor_char_boundary(limit));
        text.push_str(TRUNCATED_JSON);
    }
    if stored_as_preview {
        text.push_str(STORED_PREVIEW);
    }
    text
}

fn time(at: i64) -> String {
    Timestamp::from_millisecond(at).map_or_else(
        |_| at.to_string(),
        |at| at.strftime(TIME_FORMAT).to_string(),
    )
}

fn bounded(mut text: String) -> String {
    if text.len() > MAX_ANSWER_BYTES {
        text.truncate(text.floor_char_boundary(MAX_ANSWER_BYTES - TRUNCATED_ANSWER.len()));
        text.push_str(TRUNCATED_ANSWER);
    }
    text
}

/// The answer, bounded, with what it found kept for the folded row.
fn summarized(text: String, summary: String) -> ToolExecResult {
    ToolExecResult::from(Ok(ToolOutput::Plain(TextOutput::summarized(
        bounded(text),
        summary,
    ))))
}

fn error(failure: ToolFailure, message: String) -> ToolExecResult {
    ToolExecResult::from(Ok(ToolOutput::Plain(message.into()))).with_failure(failure)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use caudra_config::{PermissionsConfig, ToolKey};
    use caudra_hooks::host::ActionKind;
    use caudra_hooks::meta::TriggerKind;
    use caudra_hooks::snapshot::{ActionStatus, FiringStatus};
    use caudra_hooks::spec::HookKind;
    use caudra_storage::id::SessionRef;
    use serde_json::json;
    use test_case::test_case;

    use super::*;
    use crate::AgentMode;
    use crate::hooks::testing::{DESCRIPTION as FIXTURE_DESCRIPTION, HookFixture, until};
    use crate::permissions::{PermissionManager, PermissionMode};
    use crate::tools::test_support::{stub_ctx, stub_ctx_with_permissions};

    const GREETER: &str = "greeter";
    const CALL_ID: &str = "call-1";
    const FAILING: &str = "failing";
    const TURNS_DEFAULT: u32 = 3;
    const ARMED_TRIGGER: &str = r#"triggers: [{ kind: "armed" }]"#;
    const IDLE_TRIGGER: &str = r#"triggers: [{ kind: "idle" }]"#;
    const IDLE_KIND: &str = "idle";
    const QUIET_BODY: &str = r#"await log("quiet");"#;
    const SOURCE: &str = "export const meta = {};";
    const PROMPT: &str = "Run the tests.";
    const LOG_TEXT: &str = "checked";
    const THROWN: &str = "boom";
    const LOG_LINE: u32 = 2;
    const FIRE_ID: &str = "fire-1";
    const DIGEST: &str = "abc123";
    const QUEUED_AT: i64 = 1_790_000_000_000;
    const LIMIT: usize = 5;
    const SUMMARY_CHARS: usize = 200;
    /// Enough log rows to outgrow the answer on their own.
    const MANY_ACTIONS: u64 = 300;

    const FIRED: &str = "the first firing must end";
    const EVENT_CAPPED: &str = "the event must be capped before the answer is";
    const PATCH_CAPPED: &str = "the state patch must be capped before the answer is";
    const ANSWER_BOUNDED: &str = "an answer must stay within 32 KiB and say it was cut";

    /// Runs `input` as dispatch does: the arming's review, then the gateway, then the call.
    async fn run(input: Value, ctx: &ToolContext) -> ToolExecResult {
        let call = HookTool.parse(&input).unwrap();
        if let Err(refused) = call.preflight(ctx).await {
            return error(refused.failure, refused.message);
        }
        let scopes = call.permission_scopes(ctx).await.unwrap();
        let weighed = call.permission_input().unwrap_or(&input).clone();
        ctx.permissions
            .enforce_with_identity(
                &ToolKey::native(HOOK_TOOL_NAME),
                &scopes,
                &weighed,
                &ctx.event_tx,
                None,
                CALL_ID,
                &ctx.cancel,
                None,
                None,
                true,
                None,
            )
            .await
            .unwrap();
        call.execute(ctx).await
    }

    async fn execute(input: Value, ctx: &ToolContext) -> (bool, String) {
        let result = run(input, ctx).await;
        (result.is_error, text_of(result))
    }

    fn text_of(result: ToolExecResult) -> String {
        result
            .output
            .map_or_else(|error| error, |output| output.as_text())
    }

    /// The session's context, whose permissions run in Yolo so armings settle silently.
    fn session_ctx(fixture: &HookFixture) -> ToolContext {
        let permissions = Arc::new(PermissionManager::new_nonpersistent(
            PermissionsConfig::default(),
            fixture.project(),
            Arc::default(),
        ));
        permissions.set_seed_mode(PermissionMode::Yolo);
        let mut ctx = stub_ctx_with_permissions(&AgentMode::Build, permissions);
        ctx.session_id = Some(fixture.session_id().into());
        ctx.tool_use_id = Some(CALL_ID.into());
        ctx
    }

    fn failing_body() -> String {
        format!("await log(\"{LOG_TEXT}\");\nthrow new Error(\"{THROWN}\");")
    }

    fn header_meta() -> Value {
        json!({ "name": GREETER, "description": FIXTURE_DESCRIPTION, "triggers": [{ "kind": "idle" }] })
    }

    async fn first_firing(handle: &HookHandle, status: FiringStatus) -> String {
        until(handle, |state| {
            state.recent.iter().any(|firing| firing.status == status)
        })
        .await;
        handle.state().recent.first().expect(FIRED).fire_id.clone()
    }

    fn arm(spec: Option<HookSpec>, args: Option<Value>) -> HookRequest {
        HookRequest::Arm {
            name: GREETER.into(),
            spec: spec.map(Box::new),
            args,
            origin: ArmOrigin::Manual,
        }
    }

    fn prompt_spec() -> HookSpec {
        HookSpec {
            action: HookAction::Prompt(PROMPT.into()),
            meta: Some(header_meta()),
        }
    }

    #[test_case(json!({"action": "list"}), HookRequest::List; "list")]
    #[test_case(json!({"action": "arm", "name": GREETER}), arm(None, None); "arm_the_registered_hook_again")]
    #[test_case(json!({"action": "arm", "name": GREETER, "args": {"turns": TURNS_DEFAULT}}), arm(None, Some(json!({"turns": TURNS_DEFAULT}))); "arm_args")]
    #[test_case(json!({"action": "arm", "name": GREETER, "source": SOURCE}), arm(Some(HookSpec::source(SOURCE)), None); "arm_a_source")]
    #[test_case(json!({"action": "arm", "name": GREETER, "prompt": PROMPT, "meta": header_meta()}), arm(Some(prompt_spec()), None); "arm_a_prompt")]
    #[test_case(json!({"action": "disarm", "name": GREETER}), HookRequest::Disarm { name: GREETER.into() }; "disarm")]
    #[test_case(json!({"action": "history"}), HookRequest::History { name: None, fire_id: None, limit: None }; "history_of_every_hook")]
    #[test_case(json!({"action": "history", "name": GREETER, "limit": LIMIT}), HookRequest::History { name: Some(GREETER.into()), fire_id: None, limit: Some(LIMIT) }; "history_of_one_hook")]
    #[test_case(json!({"action": "history", "fire_id": FIRE_ID}), HookRequest::History { name: None, fire_id: Some(FIRE_ID.into()), limit: None }; "one_firing")]
    fn actions_map_to_runtime_requests(input: Value, expected: HookRequest) {
        assert_eq!(parse_request(&input).unwrap(), expected);
    }

    #[test_case(json!({"action": "arm"}), NAME_REQUIRED; "arm_needs_a_name")]
    #[test_case(json!({"action": "disarm"}), NAME_REQUIRED; "disarm_needs_a_name")]
    #[test_case(json!({"action": "disarm", "name": GREETER, "args": {}}), ONLY_ARM; "args_only_apply_to_arm")]
    #[test_case(json!({"action": "list", "source": SOURCE}), ONLY_ARM; "a_source_only_applies_to_arm")]
    #[test_case(json!({"action": "arm", "name": GREETER, "source": SOURCE, "prompt": PROMPT}), ONE_ACTION; "source_or_prompt")]
    #[test_case(json!({"action": "arm", "name": GREETER, "source": SOURCE, "meta": {}}), META_ONLY_PROMPT; "a_source_brings_its_own_meta")]
    #[test_case(json!({"action": "arm", "name": GREETER, "prompt": " "}), BLANK; "arm_refuses_a_blank_prompt")]
    #[test_case(json!({"action": "history", "name": ""}), BLANK; "history_refuses_a_blank_name")]
    #[test_case(json!({"action": "history", "fire_id": ""}), BLANK; "history_refuses_a_blank_fire_id")]
    fn incomplete_actions_are_refused_at_parse_time(input: Value, expected: &str) {
        let error = parse_request(&input).unwrap_err().to_string();
        assert!(error.contains(expected), "{error}");
    }

    #[test_case(json!({"action": "list"}), READ_SCOPE, ToolEffect::ReadOnly; "list")]
    #[test_case(json!({"action": "history"}), READ_SCOPE, ToolEffect::ReadOnly; "history")]
    #[test_case(json!({"action": "arm", "name": GREETER}), "hook:greeter", ToolEffect::Mutating; "arm")]
    #[test_case(json!({"action": "disarm", "name": GREETER}), "disarm:greeter", ToolEffect::ReadOnly; "disarm")]
    fn actions_have_scopes_and_effects(input: Value, expected: &str, effect: ToolEffect) {
        let call = HookCall {
            request: parse_request(&input).unwrap(),
            review: OnceLock::new(),
        };
        assert_eq!(scope(&call.request), expected);
        assert_eq!(call.call_effect(ToolEffect::ReadOnly), effect);
    }

    #[test]
    fn an_inline_hook_arms_lists_and_disarms() {
        smol::block_on(async {
            let fixture = HookFixture::default();
            let runtime = fixture.spawn(&[]).await;
            let ctx = session_ctx(&fixture);
            let spec = prompt_spec();

            let (arm_error, armed) = execute(
                json!({"action": "arm", "name": GREETER, "prompt": PROMPT, "meta": header_meta()}),
                &ctx,
            )
            .await;
            let (list_error, listed) = execute(json!({"action": "list"}), &ctx).await;
            let (disarm_error, disarmed) =
                execute(json!({"action": "disarm", "name": GREETER}), &ctx).await;

            assert!(!arm_error, "{armed}");
            assert!(armed.contains(&spec.digest()), "{armed}");
            assert!(!list_error, "{listed}");
            assert!(
                listed.starts_with(&format!("- {GREETER} [prompt] {ARMED}")),
                "{listed}"
            );
            assert!(listed.contains(IDLE_KIND), "{listed}");
            assert!(!disarm_error, "{disarmed}");
            assert!(disarmed.contains(AVAILABLE), "{disarmed}");
            runtime.shutdown().await;
        });
    }

    /// The review of `input` once preflight resolved it, as the prompt shows it.
    async fn reviewed(input: Value, ctx: &ToolContext) -> Value {
        let call = HookTool.parse(&input).unwrap();
        call.preflight(ctx).await.unwrap();
        call.permission_input().cloned().unwrap()
    }

    #[test]
    fn a_bare_rearm_is_reviewed_as_the_registration_it_arms() {
        smol::block_on(async {
            let fixture = HookFixture::default();
            let runtime = fixture.spawn(&[]).await;
            let ctx = session_ctx(&fixture);
            let full =
                json!({"action": "arm", "name": GREETER, "prompt": PROMPT, "meta": header_meta()});
            let (arm_error, armed) = execute(full.clone(), &ctx).await;

            let registered = reviewed(full, &ctx).await;
            let bare = reviewed(json!({"action": "arm", "name": GREETER}), &ctx).await;

            assert!(!arm_error, "{armed}");
            assert_eq!(bare, registered);
            assert_eq!(bare[HookKind::Prompt.as_str()], PROMPT, "{bare:#}");
            assert_eq!(bare["meta"]["triggers"][0]["kind"], IDLE_KIND, "{bare:#}");
            runtime.shutdown().await;
        });
    }

    #[test]
    fn a_source_hook_that_fires_once_armed_runs() {
        smol::block_on(async {
            let fixture = HookFixture::default();
            let runtime = fixture.spawn(&[]).await;
            let source = fixture
                .script(GREETER, ARMED_TRIGGER, QUIET_BODY)
                .action
                .text()
                .to_owned();

            let (is_error, armed) = execute(
                json!({"action": "arm", "name": GREETER, "source": source}),
                &session_ctx(&fixture),
            )
            .await;

            assert!(!is_error, "{armed}");
            first_firing(&runtime.handle(), FiringStatus::Completed).await;
            runtime.shutdown().await;
        });
    }

    #[test]
    fn an_invalid_spec_is_refused_as_invalid_input() {
        smol::block_on(async {
            let fixture = HookFixture::default();
            let runtime = fixture.spawn(&[]).await;
            let source = fixture
                .script(GREETER, IDLE_TRIGGER, "this is not TypeScript (")
                .action
                .text()
                .to_owned();

            let result = run(
                json!({"action": "arm", "name": GREETER, "source": source}),
                &session_ctx(&fixture),
            )
            .await;

            assert_eq!(result.failure, Some(ToolFailure::InvalidInput));
            runtime.shutdown().await;
        });
    }

    #[test]
    fn history_lists_this_sessions_firings_and_traces_one() {
        smol::block_on(async {
            let fixture = HookFixture::default();
            fixture.script(FAILING, ARMED_TRIGGER, &failing_body());
            let runtime = fixture.spawn(&[FAILING]).await;
            let fire_id = first_firing(&runtime.handle(), FiringStatus::Failed).await;
            let ctx = session_ctx(&fixture);

            let (is_error, listed) =
                execute(json!({"action": "history", "name": FAILING}), &ctx).await;
            let (trace_is_error, trace) =
                execute(json!({"action": "history", "fire_id": fire_id}), &ctx).await;

            assert!(!is_error, "{listed}");
            let row = format!(
                "{fire_id} {FAILING} {}[0] {}",
                spelled(TriggerKind::Armed),
                FiringStatus::Failed
            );
            let failed = listed
                .lines()
                .find(|line| line.contains(&row))
                .unwrap_or_else(|| panic!("{row:?} in {listed}"));
            assert!(failed.contains(THROWN), "{listed}");
            assert!(!trace_is_error, "{trace}");
            let log = format!(
                "#0 {LINE_PREFIX}{LOG_LINE} {} {}: {LOG_TEXT}",
                ActionKind::Log.as_str(),
                ActionStatus::Done
            );
            assert!(trace.contains(&log), "{log:?} in {trace}");
            assert!(
                trace
                    .lines()
                    .any(|line| line.starts_with(ERROR_LABEL) && line.contains(THROWN)),
                "{trace}"
            );
            assert!(
                trace.lines().any(|line| line.starts_with(EVENT_LABEL)),
                "{trace}"
            );
            runtime.shutdown().await;
        });
    }

    #[test]
    fn history_refuses_another_sessions_firing() {
        smol::block_on(async {
            let fixture = HookFixture::default();
            fixture.script(GREETER, ARMED_TRIGGER, QUIET_BODY);
            let runtime = fixture.spawn(&[]).await;
            let elsewhere = fixture
                .spawn_session(fixture.other_session(), &[GREETER])
                .await;
            let foreign = first_firing(&elsewhere.handle(), FiringStatus::Completed).await;

            let input = json!({"action": "history", "fire_id": foreign});
            let result = run(input, &session_ctx(&fixture)).await;

            assert!(result.is_error);
            assert_eq!(result.failure, Some(ToolFailure::NotFound));
            assert_eq!(
                text_of(result),
                HookError::UnknownFiring { fire_id: foreign }.to_string()
            );
            elsewhere.shutdown().await;
            runtime.shutdown().await;
        });
    }

    fn summary() -> FiringSummary {
        FiringSummary {
            fire_id: FIRE_ID.into(),
            hook: GREETER.into(),
            digest: DIGEST.into(),
            trigger: TriggerKind::Idle,
            trigger_index: 0,
            event_key: None,
            consumed: false,
            status: FiringStatus::Completed,
            reason: None,
            error: None,
            repeats: 1,
            attempts: 0,
            polls: 0,
            state_outcome: None,
            queued_at: QUEUED_AT,
            deferred_until: None,
            started_at: None,
            finished_at: None,
            action_count: 0,
            first_action: None,
        }
    }

    fn log_row(seq: u64) -> ActionRow {
        ActionRow {
            seq,
            kind: ActionKind::Log,
            line: Some(LOG_LINE),
            column: None,
            status: ActionStatus::Done,
            summary: LOG_TEXT.repeat(SUMMARY_CHARS / LOG_TEXT.len()),
            error: None,
            target: None,
            delivery: None,
            expires_at: None,
            wait: None,
            turn_outcome: None,
            turn_cost: None,
            started_at: QUEUED_AT,
            finished_at: None,
            delivered_at: None,
            request_cut: false,
            result_cut: false,
        }
    }

    /// An event and a state patch each larger than the whole answer, with `actions` log rows.
    fn huge_trace(actions: u64) -> String {
        let huge = THROWN.repeat(MAX_ANSWER_BYTES);
        bounded(render_firing(&FiringDetail {
            firing: summary(),
            event: json!({ "text": { "$untrusted": huge } }),
            event_cut: false,
            state_patch: Some(json!({ "notes": huge })),
            patch_cut: false,
            actions: (0..actions).map(log_row).collect(),
            error_source: None,
        }))
    }

    #[test]
    fn a_huge_event_and_patch_are_capped_first() {
        let trace = huge_trace(0);

        let capped = |label: &str, limit: usize, message: &str| {
            let json = trace
                .lines()
                .find_map(|line| line.strip_prefix(label))
                .expect(message);
            assert!(json.ends_with(TRUNCATED_JSON), "{message}");
            assert!(json.len() <= limit + TRUNCATED_JSON.len(), "{message}");
        };
        capped(EVENT_LABEL, MAX_EVENT_BYTES, EVENT_CAPPED);
        capped(PATCH_LABEL, MAX_PATCH_BYTES, PATCH_CAPPED);
        assert!(!trace.ends_with(TRUNCATED_ANSWER), "{EVENT_CAPPED}");
    }

    #[test]
    fn a_trace_never_outgrows_its_bound() {
        let trace = huge_trace(MANY_ACTIONS);

        assert!(trace.len() <= MAX_ANSWER_BYTES, "{ANSWER_BOUNDED}");
        assert!(trace.ends_with(TRUNCATED_ANSWER), "{ANSWER_BOUNDED}");
    }

    #[test_case(None; "no_session")]
    #[test_case(Some(SessionRef::generate()); "no_runtime")]
    fn every_action_is_unavailable_without_a_runtime(session: Option<SessionRef>) {
        smol::block_on(async {
            let mut ctx = stub_ctx(&AgentMode::Build);
            ctx.session_id = session;
            for input in [
                json!({"action": "list"}),
                json!({"action": "disarm", "name": GREETER}),
                json!({"action": "history"}),
            ] {
                let result = run(input, &ctx).await;
                assert_eq!(result.failure, Some(ToolFailure::Other));
                assert_eq!(text_of(result), UNAVAILABLE);
            }
        });
    }
}
