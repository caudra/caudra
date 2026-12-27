//! The `hooks` module: arms, lists, disarms and reads the history of this session's hooks.
//! Arming is a write the gateway authorizes under `hook:<name>` with the whole registration as
//! the permission input; the other calls touch only this session's own hooks and ask nothing.

use std::ffi::OsStr;
use std::io::{self, Read};
use std::path::Path;
use std::sync::Arc;

use caudra_files::fs::confined;
use caudra_hooks::host::DeliveryMode;
use caudra_hooks::meta::MAX_SOURCE_BYTES;
use caudra_hooks::request::{HookError, HookRequest, HookResponse};
use caudra_hooks::snapshot::{ArmOrigin, Availability, HookSnapshot, HookStatus, PauseLatch};
use caudra_hooks::spec::{HookAction, HookSpec, registration_of};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::args::{bind, count, required_text};
use super::gateway::{Permission, mode_refusal};
use super::module::{
    AbsentModule, CallFailure, CallRun, HostCallPlan, HostModule, MemberDoc, ModuleDoc, Prepared,
    Reach,
};
use super::names::HOOK_MODULE;
use super::output::CodeCall;
use super::runner::{ScriptCall, ScriptError, ScriptErrorKind};
use super::types::{Fallback, NamedType, Param, Side, Type};
use crate::hooks::authorization::{
    ArmApproval, ArmReview, arm_action, arm_identity, arm_intent, arm_tool,
};
use crate::hooks::handle::HookHandle;
use crate::mcp::output::{McpBlock, McpOutput};
use crate::permissions::{PermissionResourceAccess, PermissionResourceKind};
use crate::tools::native::typst::{WhenUnsettled, ask, filesystem_intent};
use crate::tools::{ToolAudience, ToolContext, ToolFailure};

pub const NO_RUNTIME: &str = "hooks are unavailable: this session has no hook runtime, which only a saved session's main agent has";
const ARM: &str = "arm";
const LIST: &str = "list";
const DISARM: &str = "disarm";
const HISTORY: &str = "history";
const SPEC: &str = "spec";
const ID: &str = "id";
const LIMIT: &str = "limit";
const NAME_FIELD: &str = "name";
const DESCRIPTION_FIELD: &str = "description";
const TRIGGERS_FIELD: &str = "triggers";
const ARGS_FIELD: &str = "args";
const LIMITS_FIELD: &str = "limits";
const EXPIRES_FIELD: &str = "expires";
const TIMEZONE_FIELD: &str = "timezone";
const TYPE_FIELD: &str = "type";
const PROMPT_KEY: &str = "prompt";
const SOURCE_KEY: &str = "source";
const FILE_KEY: &str = "file";
const DELIVERY_KEY: &str = "delivery";
const ARG_STRING: &str = "string";
const ARG_INT: &str = "int";
const ARG_FLOAT: &str = "float";
const ARG_BOOL: &str = "bool";
const ARG_LIST: &str = "list";
const DISARMED: &str = "disarmed";
const EXPIRED: &str = "expired";
pub(crate) const REARM_HINT: &str = "; arm it again with hooks.arm to ask for approval";
const ACTION_SHAPE: &str = "spec.action must be { prompt: string, delivery?: \"settled\" | \"guide\" } or { source: string | { file: string } }";
const ARG_SHAPE: &str = "an arg must be a string, a number, true or false, or a list of strings";
const FILE_OUTSIDE: &str = "must be a relative path inside the session's working directory";
const FILE_TOO_LARGE: &str = "is larger than a hook's source may be";
const FILE_EXTENSION: &str = "must name a .ts, .js, .mts or .mjs file";
const NOT_A_REGULAR_FILE: &str = "must name a regular file, reached without a symbolic link";
const FILE_NOT_UTF8: &str = "is not UTF-8 text";
const SOURCE_EXTENSIONS: [&str; 4] = ["ts", "js", "mts", "mjs"];
const FILE_READ_TOOL: &str = "file_read";
const FILE_PATH_FIELD: &str = "filePath";
const FILE_READ_REFUSED: &str = "reading the hook's handler file was refused";
const UNEXPECTED_RESPONSE: &str =
    "the hook runtime answered with something this call does not read";

const KIND: &str = "kind";
const STRINGS: Type = Type::List(&Type::Str);
const AFTER: Param = Param::optional(
    "after",
    Type::Str,
    Fallback::Null,
    "How long the state must last first, such as \"10m\".",
);

static ON: NamedType = NamedType {
    name: "On",
    side: Side::Input,
    ty: Type::Union(&[
        Type::Object(&[
            Param::required(KIND, Type::OneOf(&["schedule"]), ""),
            Param::required(
                "cron",
                Type::Str,
                "Five-field cron, such as \"0 9 * * 1-5\".",
            ),
            Param::optional(
                "catch_up",
                Type::OneOf(&["once", "skip"]),
                Fallback::Null,
                "",
            ),
        ]),
        Type::Object(&[Param::required(KIND, Type::OneOf(&["idle"]), ""), AFTER]),
        Type::Object(&[
            Param::required(KIND, Type::OneOf(&["needs_input"]), ""),
            AFTER,
            Param::optional(
                "inputs",
                Type::List(&Type::OneOf(&[
                    "permission",
                    "question",
                    "plan",
                    "auth",
                    "plugin",
                    "messages",
                    "autopilot",
                ])),
                Fallback::Null,
                "",
            ),
        ]),
        Type::Object(&[
            Param::required(KIND, Type::OneOf(&["goal_finished"]), ""),
            Param::optional(
                "verdicts",
                Type::List(&Type::OneOf(&["met", "impossible", "cleared", "stalled"])),
                Fallback::Null,
                "",
            ),
        ]),
        Type::Object(&[
            Param::required(KIND, Type::OneOf(&["message_received"]), ""),
            Param::optional("senders", STRINGS, Fallback::Null, ""),
            Param::optional("topics", STRINGS, Fallback::Null, ""),
            Param::optional(
                "audiences",
                Type::List(&Type::OneOf(&["direct", "topic", "broadcast"])),
                Fallback::Null,
                "",
            ),
            Param::optional(
                "from_hooks",
                Type::Bool,
                Fallback::Null,
                "Also fire on mail other hooks sent.",
            ),
        ]),
        Type::Object(&[
            Param::required(KIND, Type::OneOf(&["work_finished"]), ""),
            Param::optional("groups", STRINGS, Fallback::Null, ""),
            Param::optional(
                "states",
                Type::List(&Type::OneOf(&[
                    "completed",
                    "failed",
                    "cancelled",
                    "paused",
                ])),
                Fallback::Null,
                "",
            ),
        ]),
        Type::Object(&[
            Param::required(KIND, Type::OneOf(&["commission_finished"]), ""),
            Param::optional("assignees", STRINGS, Fallback::Null, ""),
            Param::optional(
                "states",
                Type::List(&Type::OneOf(&[
                    "completed",
                    "failed",
                    "deadline_exceeded",
                    "declined",
                    "cancelled",
                ])),
                Fallback::Null,
                "",
            ),
        ]),
        Type::Object(&[Param::required(KIND, Type::OneOf(&["armed"]), "")]),
    ]),
};

static SPEC_TYPE: NamedType = NamedType {
    name: "Spec",
    side: Side::Input,
    ty: Type::Object(&[
        Param::required(
            NAME_FIELD,
            Type::Str,
            "Lowercase letters, digits and dashes.",
        ),
        Param::optional(
            DESCRIPTION_FIELD,
            Type::Str,
            Fallback::Null,
            "One line for the reminder and /hooks; the name when left out.",
        ),
        Param::required(
            "on",
            Type::List(&Type::Named(&ON)),
            "The events that fire it.",
        ),
        Param::required(
            "action",
            Type::Union(&[
                Type::Object(&[
                    Param::required(PROMPT_KEY, Type::Str, ""),
                    Param::optional(
                        DELIVERY_KEY,
                        Type::OneOf(&["settled", "guide"]),
                        Fallback::Null,
                        "\"settled\" starts a turn once the session settles; \"guide\" joins a running turn.",
                    ),
                ]),
                Type::Object(&[Param::required(
                    SOURCE_KEY,
                    Type::Union(&[
                        Type::Str,
                        Type::Object(&[Param::required(FILE_KEY, Type::Str, "")]),
                    ]),
                    "",
                )]),
            ]),
            "Fixed text the session receives, or a TypeScript handler body.",
        ),
        Param::optional(
            ARGS_FIELD,
            Type::Dict,
            Fallback::Null,
            "Values the handler reads as `args`.",
        ),
        Param::optional(
            LIMITS_FIELD,
            Type::Object(&[
                Param::optional("max_per_hour", Type::Int, Fallback::Null, ""),
                Param::optional("max_turns_per_hour", Type::Int, Fallback::Null, ""),
                Param::optional("cooldown", Type::Str, Fallback::Null, ""),
            ]),
            Fallback::Null,
            "",
        ),
        Param::optional(
            EXPIRES_FIELD,
            Type::Str,
            Fallback::Null,
            "Disarms after this long, at most \"30d\".",
        ),
        Param::optional(
            TIMEZONE_FIELD,
            Type::Str,
            Fallback::Null,
            "IANA zone for schedules and now().",
        ),
    ]),
};

static HOOK_TYPE: NamedType = NamedType {
    name: "Hook",
    side: Side::Output,
    ty: Type::Object(&[
        Param::required(ID, Type::Str, ""),
        Param::required(NAME_FIELD, Type::Str, ""),
        Param::required(KIND, Type::OneOf(&[PROMPT_KEY, SOURCE_KEY]), ""),
        Param::required("events", STRINGS, ""),
        Param::required("digest", Type::Str, ""),
        Param::required("armed", Type::Bool, ""),
        Param::required("paused", Type::Bool, ""),
        Param::optional("reason", Type::Str, Fallback::Null, ""),
        Param::optional("next", Type::Int, Fallback::Null, ""),
        Param::optional("last", Type::Dict, Fallback::Null, ""),
        Param::optional(
            EXPIRES_FIELD,
            Type::Int,
            Fallback::Null,
            "When `expires` disarms it, or did.",
        ),
    ]),
};

const ID_PARAM: Param = Param::required(ID, Type::Str, "The hook's id, its name.");

pub static DOC: ModuleDoc = ModuleDoc {
    cues: &[
        "hook",
        "automate",
        "schedule",
        "trigger",
        "remind",
        "recurring",
        "idle",
        "every morning",
        "every hour",
    ],
    namespace: HOOK_MODULE,
    reach: Reach::Local,
    summary: "`hooks`: prompts or handlers this session runs on a schedule or a session event; reminders, idle triggers, arming, disarming",
    page: "This session's hooks: a fixed prompt or a short TypeScript handler that runs when one of its events fires, such as the session going idle, a goal finishing or a schedule coming due. A hook belongs to one session and acts only while that session is open. An app runs with no session open, or has a UI or webhook. Arming asks for permission unless YOLO, an allow rule or autopilot settles it; plan and read-only modes refuse it. Listing, history and disarming ask nothing. Times are Unix milliseconds. Tell the user what you armed. The `caudra-hooks` skill has the handler's functions and examples.",
    members: &[
        MemberDoc {
            name: ARM,
            params: &[Param::required(
                SPEC,
                Type::Union(&[Type::Named(&SPEC_TYPE), Type::Str]),
                "The hook to arm, or the id of one this session registered, to arm it again.",
            )],
            returns: Type::Object(&[
                Param::required(ID, Type::Str, ""),
                Param::required("digest", Type::Str, ""),
                Param::optional("next", Type::Int, Fallback::Null, ""),
            ]),
            replay_safe: false,
            read_first: false,
            page: "Registers the hook and arms it, replacing an earlier one of the same name. `action.source` is a handler body: `event`, `args` and `state` are in scope, with `message`, `set_goal`, `notify`, `log`, `now`, `git_compare`, `skip` and `done`. `{ file }` reads the handler once, now, from a `.ts`, `.js`, `.mts` or `.mjs` file at a path relative to the session's working directory, under the `file_read` rules and never through a symbolic link. Each arg's type comes from its value. The prompt shows the whole registration; a change to any field or arg makes a new digest that needs its own approval. Returns the id, the digest and the next scheduled firing.",
        },
        MemberDoc {
            name: LIST,
            params: &[],
            returns: Type::List(&Type::Named(&HOOK_TYPE)),
            replay_safe: true,
            read_first: false,
            page: "Every hook this session registered: its events, digest, whether it is armed or paused and why (\"needs approval\" once current permissions would no longer arm it silently, \"expired\" once its `expires` lifetime ran out), its next firing, its last outcome and when it expires.",
        },
        MemberDoc {
            name: DISARM,
            params: &[ID_PARAM],
            returns: Type::Any,
            replay_safe: false,
            read_first: false,
            page: "Disarms the hook and drops its queued firings and deliveries. Works in every mode.",
        },
        MemberDoc {
            name: HISTORY,
            params: &[
                ID_PARAM,
                Param::optional(
                    LIMIT,
                    Type::Int,
                    Fallback::Int(20),
                    "Firings to list, at most 50.",
                ),
            ],
            returns: Type::List(&Type::Dict),
            replay_safe: true,
            read_first: false,
            page: "The hook's newest firings first, each with its event kind, status, reason, error with its line, and times.",
        },
    ],
};

/// This session's hooks when its runtime runs, or why a call cannot reach them.
pub fn module(ctx: &ToolContext) -> Arc<dyn HostModule> {
    let handle = ctx
        .session_id
        .as_ref()
        .filter(|_| ctx.audience == ToolAudience::MAIN)
        .and_then(|session| HookHandle::lookup(session.id()));
    match handle {
        Some(handle) => Arc::new(HooksModule { handle }),
        None => Arc::new(AbsentModule::new(&DOC, NO_RUNTIME)),
    }
}

pub struct HooksModule {
    handle: HookHandle,
}

impl HostModule for HooksModule {
    fn doc(&self) -> &'static ModuleDoc {
        &DOC
    }

    fn prepare(&self, ctx: &ToolContext, call: ScriptCall) -> Prepared {
        let handle = self.handle.clone();
        let planned = match call.name.as_str() {
            ARM => return arm(ctx, &call, handle),
            LIST => bind(LIST, &[], &call).map(|arguments| {
                local_plan(LIST, arguments, move |_| async move {
                    let pause = handle.state().session.controls.pause.clone();
                    match handle.request_from_tool(HookRequest::List, None).await {
                        Ok(HookResponse::Hooks(hooks)) => Ok(Value::Array(
                            hooks
                                .iter()
                                .map(|hook| listed(hook, pause.as_ref()))
                                .collect(),
                        )),
                        answer => Err(unexpected(answer)),
                    }
                })
            }),
            DISARM => bind(DISARM, &[ID], &call).and_then(|arguments| {
                let name = required_text(&arguments, DISARM, ID)?;
                Ok(local_plan(DISARM, arguments, move |_| async move {
                    match handle
                        .request_from_tool(HookRequest::Disarm { name }, None)
                        .await
                    {
                        Ok(HookResponse::Hook(_)) => Ok(Value::Null),
                        answer => Err(unexpected(answer)),
                    }
                }))
            }),
            HISTORY => bind(HISTORY, &[ID, LIMIT], &call).and_then(|arguments| {
                let request = HookRequest::History {
                    name: Some(required_text(&arguments, HISTORY, ID)?),
                    fire_id: None,
                    limit: count(&arguments, HISTORY, LIMIT)?,
                };
                Ok(local_plan(HISTORY, arguments, move |_| async move {
                    match handle.request_from_tool(request, None).await {
                        Ok(HookResponse::Firings(firings)) => Ok(json!(firings)),
                        answer => Err(unexpected(answer)),
                    }
                }))
            }),
            other => Err(ScriptError::new(
                ScriptErrorKind::Attribute,
                DOC.no_member(other),
            )),
        };
        Prepared::Plan(planned.map(Box::new))
    }
}

/// What an arming registers: a spec read from the call, or none to arm the registered one again.
enum Arming {
    Again(String),
    New(Box<NewHook>),
}

struct NewHook {
    name: String,
    meta: Value,
    action: Action,
    args: Map<String, Value>,
}

enum Action {
    Prompt(String, Option<DeliveryMode>),
    Source(String),
    File(String),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SpecInput {
    name: String,
    description: Option<String>,
    on: Vec<Value>,
    action: Value,
    #[serde(default)]
    args: Map<String, Value>,
    limits: Option<Value>,
    expires: Option<String>,
    timezone: Option<String>,
}

/// Reviews the arming once its source is read, then plans it as a write under `hook:<name>`
/// whose permission input is the whole registration.
fn arm(ctx: &ToolContext, call: &ScriptCall, handle: HookHandle) -> Prepared {
    if let Some(refusal) = mode_refusal(ctx, &format!("{HOOK_MODULE}.{ARM}")) {
        return Prepared::Plan(Err(refusal));
    }
    let arming = match bind(ARM, &[SPEC], call).and_then(|arguments| parse_arming(&arguments)) {
        Ok(arming) => arming,
        Err(error) => return Prepared::Plan(Err(error)),
    };
    let ctx = ctx.clone();
    Prepared::Later(Box::pin(async move {
        let (name, spec, args) = match arming {
            Arming::Again(name) => (name, None, None),
            Arming::New(hook) => {
                let NewHook {
                    name,
                    meta,
                    action,
                    args,
                } = *hook;
                let (action, delivery) = match action {
                    Action::Prompt(text, delivery) => (HookAction::Prompt(text), delivery),
                    Action::Source(text) => (HookAction::Source(text), None),
                    Action::File(path) => {
                        (HookAction::Source(read_source(&ctx, &path).await?), None)
                    }
                };
                let spec = HookSpec {
                    action,
                    delivery,
                    meta: Some(meta),
                };
                (name, Some(Box::new(spec)), Some(Value::Object(args)))
            }
        };
        let review = handle
            .review(name.clone(), spec.clone(), args.clone())
            .await
            .map_err(thrown)?;
        let permission =
            Permission::ask(arm_tool(), arm_intent(review.scope()), Some(arm_identity()))
                .with_context(arm_action(&name));
        let row = row(ARM, review.input.clone());
        let request = HookRequest::Arm {
            name: name.clone(),
            spec,
            args,
            origin: ArmOrigin::Manual,
        };
        Ok(Box::new(HostCallPlan {
            row,
            permission,
            read_only: false,
            run: Box::new(move |ctx| {
                Box::pin(async move {
                    let approval = approval(&ctx, review);
                    let value = match handle.request_from_tool(request, approval).await {
                        Ok(HookResponse::Hook(hook)) => {
                            json!({ ID: name, "digest": registration(&hook), "next": next_firing(&hook) })
                        }
                        answer => return Err(unexpected(answer)),
                    };
                    Ok(answered(value))
                })
            }),
        }))
    }))
}

/// What the gateway settled the reviewed arming with, taken once: `None` when nothing let it
/// through, which the runtime refuses.
fn approval(ctx: &ToolContext, review: ArmReview) -> Option<ArmApproval> {
    let by = ctx
        .tool_use_id
        .as_deref()
        .and_then(|id| ctx.permissions.take_arm_settlement(id))?;
    Some(ArmApproval::settled_by(review, by))
}

fn parse_arming(arguments: &Map<String, Value>) -> Result<Arming, ScriptError> {
    let spec = arguments.get(SPEC).cloned().unwrap_or(Value::Null);
    if let Value::String(name) = spec {
        return Ok(Arming::Again(name));
    }
    let input: SpecInput = serde_json::from_value(spec)
        .map_err(|error| value_error(format!("{ARM}() {SPEC}: {error}")))?;
    let action = parse_action(input.action)?;
    let mut meta = Map::new();
    meta.insert(NAME_FIELD.into(), json!(input.name));
    meta.insert(
        DESCRIPTION_FIELD.into(),
        json!(input.description.unwrap_or_else(|| input.name.clone())),
    );
    meta.insert(TRIGGERS_FIELD.into(), Value::Array(input.on));
    meta.insert(ARGS_FIELD.into(), Value::Object(declared(&input.args)?));
    for (field, value) in [
        (LIMITS_FIELD, input.limits),
        (EXPIRES_FIELD, input.expires.map(Value::String)),
        (TIMEZONE_FIELD, input.timezone.map(Value::String)),
    ] {
        if let Some(value) = value {
            meta.insert(field.into(), value);
        }
    }
    Ok(Arming::New(Box::new(NewHook {
        name: input.name,
        meta: Value::Object(meta),
        action,
        args: input.args,
    })))
}

fn parse_action(action: Value) -> Result<Action, ScriptError> {
    let shape = || value_error(ACTION_SHAPE);
    let Value::Object(mut fields) = action else {
        return Err(shape());
    };
    let delivery = fields
        .remove(DELIVERY_KEY)
        .map(serde_json::from_value::<DeliveryMode>)
        .transpose()
        .map_err(|_| shape())?;
    if fields.len() != 1 {
        return Err(shape());
    }
    match (fields.remove(PROMPT_KEY), fields.remove(SOURCE_KEY)) {
        (Some(Value::String(text)), None) => Ok(Action::Prompt(text, delivery)),
        _ if delivery.is_some() => Err(shape()),
        (None, Some(Value::String(text))) => Ok(Action::Source(text)),
        (None, Some(Value::Object(mut source))) if source.len() == 1 => {
            match source.remove(FILE_KEY) {
                Some(Value::String(path)) => Ok(Action::File(path)),
                _ => Err(shape()),
            }
        }
        _ => Err(shape()),
    }
}

/// The declaration of each arg, typed by its value. Every arg is required, since the call
/// gives them all.
fn declared(args: &Map<String, Value>) -> Result<Map<String, Value>, ScriptError> {
    args.iter()
        .map(|(name, value)| {
            let kind = match value {
                Value::String(_) => ARG_STRING,
                Value::Bool(_) => ARG_BOOL,
                Value::Number(number) if number.is_f64() => ARG_FLOAT,
                Value::Number(_) => ARG_INT,
                Value::Array(items) if items.iter().all(Value::is_string) => ARG_LIST,
                _ => return Err(value_error(format!("{ARGS_FIELD}.{name}: {ARG_SHAPE}"))),
            };
            Ok((name.clone(), json!({ TYPE_FIELD: kind })))
        })
        .collect()
}

/// The handler at `path`, relative to the session's working directory, read once: held to the
/// `file_read` rules, which refuse it or ask about it, then opened without following a link in
/// any component or waiting on a FIFO, and read whole up to a hook's source bound. Nothing else
/// asks, since the arming's own prompt shows the text read, which is the text stored.
async fn read_source(ctx: &ToolContext, path: &str) -> Result<String, ScriptError> {
    let refused = |reason: &str| value_error(format!("{SOURCE_KEY}.{FILE_KEY} {path:?} {reason}"));
    confined::validate(path).map_err(|_| refused(FILE_OUTSIDE))?;
    let extension = Path::new(path).extension().and_then(OsStr::to_str);
    if !extension.is_some_and(|extension| SOURCE_EXTENSIONS.contains(&extension)) {
        return Err(refused(FILE_EXTENSION));
    }
    let cwd = ctx.permissions.project_cwd();
    let target = cwd
        .canonicalize()
        .map_err(|error| refused(&error.to_string()))?
        .join(path);
    let intent = filesystem_intent(
        PermissionResourceKind::File,
        &[(&target, PermissionResourceAccess::Read)],
        &cwd,
    );
    let input = json!({ FILE_PATH_FIELD: target });
    ask(
        ctx,
        FILE_READ_TOOL,
        intent,
        &input,
        FILE_READ_REFUSED,
        WhenUnsettled::Allow,
    )
    .await
    .map_err(|error| ScriptError::new(ScriptErrorKind::Permission, error.message))?;
    smol::unblock(move || read_confined(&target))
        .await
        .map_err(|reason| refused(&reason))
}

/// The regular file at the canonical `target`, up to [`MAX_SOURCE_BYTES`] of UTF-8.
fn read_confined(target: &Path) -> Result<String, String> {
    let file = confined::open_no_follow(target).map_err(|error| match error {
        confined::Error::Io(error) if !through_a_link(&error) => error.to_string(),
        _ => NOT_A_REGULAR_FILE.to_owned(),
    })?;
    let limit = u64::try_from(MAX_SOURCE_BYTES).unwrap_or(u64::MAX);
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() > MAX_SOURCE_BYTES {
        return Err(FILE_TOO_LARGE.to_owned());
    }
    String::from_utf8(bytes).map_err(|_| FILE_NOT_UTF8.to_owned())
}

/// Whether an open refused a symbolic link on its way: the file's own, or a directory's.
fn through_a_link(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotADirectory || error.raw_os_error() == Some(libc::ELOOP)
}

/// One hook as `list()` answers it.
fn listed(hook: &HookSnapshot, pause: Option<&PauseLatch>) -> Value {
    let armed = matches!(hook.availability, Availability::Armed);
    let reason = match (&hook.availability, hook.status) {
        (Availability::Invalid { reason }, _) => Some(reason.clone()),
        (Availability::Armed, HookStatus::Paused) => pause.map(|latch| latch.reason.clone()),
        (Availability::Armed, _) => None,
        (Availability::Expired, _) => Some(EXPIRED.to_owned()),
        (Availability::NeedsApproval { reason }, _) => Some(format!("{reason}{REARM_HINT}")),
        (Availability::Available, _) => Some(DISARMED.to_owned()),
    };
    let last = hook.last_firing.as_ref().map(|firing| {
        json!({
            "at": firing.finished_at.or(firing.started_at).unwrap_or(firing.queued_at),
            "outcome": firing.status.to_string(),
            "reason": firing.reason,
        })
    });
    let events: Vec<Value> = hook
        .triggers
        .iter()
        .map(|trigger| json!(trigger.kind))
        .collect();
    json!({
        ID: hook.name,
        NAME_FIELD: hook.name,
        KIND: hook.kind.as_str(),
        "events": events,
        "digest": registration(hook),
        "armed": armed,
        "paused": !armed || hook.status == HookStatus::Paused,
        "reason": reason,
        "next": next_firing(hook),
        "last": last,
        EXPIRES_FIELD: hook.expires_at,
    })
}

/// The digest of the hook's spec together with its args, which changes when either does.
fn registration(hook: &HookSnapshot) -> String {
    let args = hook
        .args
        .clone()
        .unwrap_or_else(|| Value::Object(Map::new()));
    registration_of(&hook.digest, &args)
}

fn next_firing(hook: &HookSnapshot) -> Option<i64> {
    hook.triggers
        .iter()
        .filter_map(|trigger| trigger.next_due.or(trigger.after_until))
        .min()
}

/// A call that touches only this session's own hooks, so every mode may make it and it asks
/// nothing.
fn local_plan<F>(
    member: &str,
    arguments: Map<String, Value>,
    run: impl FnOnce(ToolContext) -> F + Send + 'static,
) -> HostCallPlan
where
    F: Future<Output = Result<Value, CallFailure>> + Send + 'static,
{
    let run: CallRun = Box::new(move |ctx| {
        let answer = run(ctx);
        Box::pin(async move { answer.await.map(answered) })
    });
    HostCallPlan {
        row: row(member, Value::Object(arguments)),
        permission: Permission::none(),
        read_only: true,
        run,
    }
}

fn row(member: &str, input: Value) -> CodeCall {
    CodeCall {
        server: HOOK_MODULE.to_owned(),
        tool: member.to_owned(),
        called_as: format!("{HOOK_MODULE}.{member}"),
        input,
        ..CodeCall::default()
    }
}

fn answered(value: Value) -> (McpOutput, Value) {
    let text = serde_json::to_string_pretty(&value).unwrap_or_default();
    let output = McpOutput {
        blocks: vec![McpBlock::Text { text }],
        structured: Some(value.clone()),
        ..McpOutput::default()
    };
    (output, value)
}

fn unexpected(answer: Result<HookResponse, HookError>) -> CallFailure {
    match answer {
        Ok(_) => CallFailure::new(ToolFailure::Other, UNEXPECTED_RESPONSE.to_owned()),
        Err(error) => CallFailure::new(failure_of(&error), error.to_string()),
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

/// What a review that refused the arming throws before the call has a row.
fn thrown(error: HookError) -> ScriptError {
    let kind = match error {
        HookError::UnknownHook { .. } | HookError::Invalid { .. } | HookError::Args { .. } => {
            ScriptErrorKind::Value
        }
        HookError::Refused { .. } => ScriptErrorKind::Permission,
        _ => ScriptErrorKind::Runtime,
    };
    ScriptError::new(kind, error.to_string())
}

fn value_error(message: impl Into<String>) -> ScriptError {
    ScriptError::new(ScriptErrorKind::Value, message)
}

#[cfg(test)]
mod project_hooks;

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;
    #[cfg(unix)]
    use std::process::Command;
    use std::sync::Arc;

    #[cfg(unix)]
    use caudra_config::ToolKey;
    #[cfg(unix)]
    use caudra_config::limits::LimitPart;
    use caudra_config::spaces::SpaceContext;
    use caudra_config::{
        DEFAULT_HOOK_MAX_PER_HOUR, DEFAULT_HOOK_TURNS_PER_HOUR, Effect, PermissionRule,
        PermissionsConfig,
    };
    use caudra_hooks::HOOKS_SKILL;
    use caudra_hooks::host::DeliveryMode;
    #[cfg(unix)]
    use caudra_hooks::meta::MAX_SOURCE_BYTES;
    use caudra_hooks::snapshot::{ArmOrigin, FiringStatus, HookState};
    use caudra_storage::sessions::SessionDatabase;
    #[cfg(unix)]
    use caudra_storage::spaces::GENERAL;
    use futures_lite::future;
    use serde_json::{Map, Value, json};
    use test_case::test_case;

    use super::project_hooks::{documented_spec, project_hook};
    use super::{
        ACTION_SHAPE, ARG_BOOL, ARG_FLOAT, ARG_INT, ARG_LIST, ARG_SHAPE, ARG_STRING, ARGS_FIELD,
        ARM, Action, DELIVERY_KEY, DISARM, FILE_KEY, HISTORY, ID, KIND, LIMITS_FIELD, LIST,
        NAME_FIELD, PROMPT_KEY, SOURCE_KEY, TRIGGERS_FIELD, TYPE_FIELD, declared, module,
        parse_action,
    };
    #[cfg(unix)]
    use super::{
        FILE_EXTENSION, FILE_OUTSIDE, FILE_READ_REFUSED, FILE_READ_TOOL, FILE_TOO_LARGE,
        NOT_A_REGULAR_FILE,
    };
    use crate::code::gateway::{BLOCKED_IN_PLAN, Gateway};
    use crate::code::names::HOOK_MODULE;
    use crate::code::runner::{ErrorCode, ScriptCall, ScriptErrorKind, ScriptHost, ScriptReply};
    #[cfg(unix)]
    use crate::hold::tests::limit;
    use crate::hooks::authorization::{ArmAuthorization, arm_tool};
    use crate::hooks::manager::{RATE_ABOVE_CONFIG, TURN_LIMIT_ABOVE_CONFIG};
    use crate::hooks::testing::{HookFixture, until};
    use crate::permissions::{
        PermissionAnswer, PermissionManager, PermissionMode, PermissionRequest,
    };
    use crate::tools::READ_ONLY_TOOL_RESTRICTED;
    use crate::tools::test_support::stub_ctx_with_permissions;
    use crate::{AgentEvent, AgentMode, Envelope, EventSender};

    const HOOK_NAME: &str = "reviewed";
    const ARM_SCOPE: &str = "hook:reviewed";
    const ANY_HOOK: &str = "hook:*";
    const ANY_SCOPE: &str = "*";
    const CALL_ID: &str = "code-1";
    const PLAN_FILE: &str = "/tmp/caudra-plan.md";
    const PROMPT_TEXT: &str = "Run the tests.";
    const OTHER_PROMPT: &str = "Run the linter.";
    const IDLE: &str = "idle";
    const HANDLER: &str = "await log(\"checked\");\n";
    const HANDLER_FILE: &str = "hooks/check.ts";
    const IDLE_FIELDS: &str = r#"triggers: [{ kind: "idle" }]"#;
    const REGISTRATION: &str = "registration";
    const PROMPT_EXPECTED: &str = "the arming must wait for permission";
    const NO_PROMPT_EXPECTED: &str = "the arming must settle without a prompt";
    const ARMED_BY_WHOM: &str =
        "an arming must keep whether a person approved it or the rules settled it";
    const TS_FENCE: &str = "```ts\n";
    const FENCE: &str = "```";
    const EXAMPLE: &str = "behind-base";
    const EXAMPLE_FILE: &str = "hooks/behind-base.ts";
    const UNKNOWN_FIELD: &str = "unknown field";
    const COUNT_ARG: &str = "count";
    const MAX_PER_HOUR_LIMIT: &str = "max_per_hour";
    const MAX_TURNS_LIMIT: &str = "max_turns_per_hour";
    const ARGS_IN_DIGEST: &str = "the digest must change with the args and match the listing";
    #[cfg(unix)]
    const OUTSIDE_NAME: &str = "outside.ts";
    #[cfg(unix)]
    const OUTSIDE_FILE: &str = "../outside.ts";
    #[cfg(unix)]
    const ABSOLUTE_FILE: &str = "/tmp/outside.ts";
    #[cfg(unix)]
    const TEXT_FILE: &str = "notes.txt";
    #[cfg(unix)]
    const BIG_FILE: &str = "big.ts";
    #[cfg(unix)]
    const LINKED_FILE: &str = "linked.ts";
    #[cfg(unix)]
    const LINKED_FOLDER: &str = "linked";
    #[cfg(unix)]
    const LINKED_HANDLER: &str = "linked/check.ts";
    #[cfg(unix)]
    const FIFO_FILE: &str = "fifo.ts";
    const MISSING_FILE: &str = "missing.ts";
    #[cfg(unix)]
    const MKFIFO: &str = "mkfifo";
    #[cfg(unix)]
    const HOOKS_FOLDER: &str = "hooks/**";
    const UNKNOWN_HOOK: &str = "never-registered";
    const ARMED_FIELDS: &str = r#"triggers: [{ kind: "armed" }]"#;
    const FIRINGS: usize = 2;
    const SYNC_MAIN_HOOK: &str = "sync-main";
    const PSTACK_SYNC_HOOK: &str = "pstack-sync";

    /// How the session's permissions settle a `hooks.arm` call.
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Settled {
        /// It prompts, and the person answers allow or deny.
        Prompted(bool),
        Silently,
        /// It is refused without a prompt.
        Refused,
    }

    struct Armer {
        gateway: Gateway,
        permissions: Arc<PermissionManager>,
        events: flume::Receiver<Envelope>,
    }

    impl Armer {
        /// A gateway for `fixture`'s session in `agent` and `mode`, with `rule` on the `code`
        /// tool.
        fn new(
            fixture: &HookFixture,
            agent: AgentMode,
            mode: PermissionMode,
            rule: Option<(Effect, &str)>,
        ) -> Self {
            let rules = rule
                .map(|(effect, scope)| PermissionRule {
                    tool: arm_tool(),
                    scope: Some(scope.into()),
                    effect,
                })
                .into_iter()
                .collect();
            Self::with_rules(fixture, agent, mode, rules)
        }

        /// A gateway for `fixture`'s session in `agent` and `mode`, under `rules`.
        fn with_rules(
            fixture: &HookFixture,
            agent: AgentMode,
            mode: PermissionMode,
            rules: Vec<PermissionRule>,
        ) -> Self {
            Self::within(fixture, agent, mode, rules, SpaceContext::detached())
        }

        /// [`Self::with_rules`] for a session that works in `space`.
        fn within(
            fixture: &HookFixture,
            agent: AgentMode,
            mode: PermissionMode,
            rules: Vec<PermissionRule>,
            space: SpaceContext,
        ) -> Self {
            let config = PermissionsConfig {
                rules,
                ..PermissionsConfig::default()
            };
            let permissions = Arc::new(PermissionManager::new_nonpersistent(
                config,
                fixture.project(),
                Arc::default(),
            ));
            permissions.set_session_mode(Some(mode));
            let (tx, events) = flume::unbounded();
            let mut ctx = stub_ctx_with_permissions(&agent, Arc::clone(&permissions));
            ctx.session_id = Some(fixture.session_id().into());
            ctx.event_tx = EventSender::new(tx, 0);
            ctx.answers = Some(Arc::default());
            ctx.tool_use_id = Some(CALL_ID.into());
            ctx.space = space;
            let gateway = Gateway::new(ctx.clone(), vec![module(&ctx)]);
            Self {
                gateway,
                permissions,
                events,
            }
        }

        async fn call(&self, member: &str, args: Vec<Value>) -> ScriptReply {
            self.gateway
                .call(ScriptCall {
                    namespace: Some(HOOK_MODULE.to_owned()),
                    name: member.to_owned(),
                    args,
                    kwargs: Map::new(),
                    timeout: None,
                    key: None,
                })
                .reply()
                .await
        }

        /// Arms `spec`, answering its prompt with `answer`, and hands back the prompt it showed.
        async fn arm(
            &self,
            spec: Value,
            answer: Option<PermissionAnswer>,
        ) -> (ScriptReply, Option<PermissionRequest>) {
            self.arm_after(spec, answer, || {}).await
        }

        /// [`Self::arm`], which runs `meanwhile` before it answers the prompt.
        async fn arm_after(
            &self,
            spec: Value,
            answer: Option<PermissionAnswer>,
            meanwhile: impl FnOnce(),
        ) -> (ScriptReply, Option<PermissionRequest>) {
            let mut call = std::pin::pin!(self.call(ARM, vec![spec]));
            let Some(answer) = answer else {
                let asked = async { panic!("{NO_PROMPT_EXPECTED}: {:?}", self.prompt().await) };
                let reply = future::race(call, asked).await;
                assert!(!self.prompted(), "{NO_PROMPT_EXPECTED}");
                return (reply, None);
            };
            let unasked = async { panic!("{PROMPT_EXPECTED}: {:?}", (&mut call).await) };
            let request = future::race(self.prompt(), unasked).await;
            meanwhile();
            assert!(self.permissions.answer(&request.id, answer));
            (call.await, Some(request))
        }

        async fn prompt(&self) -> PermissionRequest {
            loop {
                let event = self.events.recv_async().await.unwrap().event;
                if let AgentEvent::PermissionRequest(request) = event {
                    return *request;
                }
            }
        }

        fn prompted(&self) -> bool {
            self.events
                .try_iter()
                .any(|event| matches!(event.event, AgentEvent::PermissionRequest(_)))
        }
    }

    fn prompt_spec(text: &str) -> Value {
        json!({ NAME_FIELD: HOOK_NAME, "on": [{ KIND: IDLE }], "action": { PROMPT_KEY: text } })
    }

    /// Whether the arming the session keeps for [`HOOK_NAME`] was settled without a person.
    fn armed_silently(fixture: &HookFixture) -> bool {
        let row = SessionDatabase::open(fixture.state_dir())
            .unwrap()
            .load_hook_binding(fixture.session_id(), HOOK_NAME)
            .unwrap()
            .unwrap();
        serde_json::from_str::<ArmAuthorization>(&row.authorization)
            .unwrap()
            .silent
            .is_some()
    }

    fn plan() -> AgentMode {
        AgentMode::Plan(PathBuf::from(PLAN_FILE))
    }

    #[test_case(PermissionMode::Ask, AgentMode::Build, None, Settled::Prompted(true); "default_mode_prompts_and_arms_once_allowed")]
    #[test_case(PermissionMode::Ask, AgentMode::Build, None, Settled::Prompted(false); "default_mode_prompts_and_a_denial_refuses")]
    #[test_case(PermissionMode::Ask, AgentMode::Build, Some((Effect::Allow, ARM_SCOPE)), Settled::Silently; "an_allow_rule_arms_without_a_prompt")]
    #[test_case(PermissionMode::Ask, AgentMode::Build, Some((Effect::Allow, ANY_HOOK)), Settled::Silently; "an_allow_rule_for_every_hook_arms_without_a_prompt")]
    #[test_case(PermissionMode::Ask, AgentMode::Build, Some((Effect::Allow, ANY_SCOPE)), Settled::Prompted(true); "an_allow_rule_for_every_code_call_prompts")]
    #[test_case(PermissionMode::Ask, AgentMode::Build, Some((Effect::Deny, ANY_SCOPE)), Settled::Refused; "a_deny_rule_for_every_code_call_refuses")]
    #[test_case(PermissionMode::Yolo, AgentMode::Build, None, Settled::Silently; "yolo_arms_without_a_prompt")]
    #[test_case(PermissionMode::Yolo, AgentMode::Build, Some((Effect::Deny, ARM_SCOPE)), Settled::Refused; "a_deny_rule_refuses_even_in_yolo")]
    #[test_case(PermissionMode::Yolo, plan(), None, Settled::Refused; "plan_mode_refuses")]
    #[test_case(PermissionMode::Yolo, AgentMode::ReadOnly, None, Settled::Refused; "a_read_only_policy_refuses")]
    fn arming_obeys_permissions(
        mode: PermissionMode,
        agent: AgentMode,
        rule: Option<(Effect, &str)>,
        settled: Settled,
    ) {
        smol::block_on(async {
            let fixture = HookFixture::default();
            let runtime = fixture.spawn(&[]).await;
            let handle = runtime.handle();
            let armer = Armer::new(&fixture, agent, mode, rule);
            let answer = match settled {
                Settled::Prompted(true) => Some(PermissionAnswer::AllowOnce),
                Settled::Prompted(false) => Some(PermissionAnswer::Deny),
                Settled::Silently | Settled::Refused => None,
            };

            let (reply, request) = armer.arm(prompt_spec(PROMPT_TEXT), answer).await;

            if let Some(request) = request {
                let registration = request.input[REGISTRATION].as_str().unwrap();
                assert_eq!(request.scopes, [format!("{ARM_SCOPE}@{registration}")]);
                assert_eq!(request.input[PROMPT_KEY], PROMPT_TEXT);
                assert_eq!(request.input["meta"][TRIGGERS_FIELD][0][KIND], IDLE);
            }
            let armed = matches!(settled, Settled::Prompted(true) | Settled::Silently);
            assert_eq!(reply.is_ok(), armed, "{reply:?}");
            assert_eq!(
                handle.state().find(HOOK_NAME).and_then(|hook| hook.armed),
                armed.then_some(ArmOrigin::Manual)
            );
            if let Ok(answer) = reply {
                assert_eq!(answer[ID], HOOK_NAME);
                assert!(answer["digest"].is_string(), "{answer}");
                assert_eq!(
                    armed_silently(&fixture),
                    settled == Settled::Silently,
                    "{ARMED_BY_WHOM}"
                );
            }
            runtime.shutdown().await;
        });
    }

    /// An approval remembered for the session covers that registration only: another prompt
    /// is another digest, and asks again.
    #[test]
    fn a_changed_registration_asks_again_after_a_remembered_approval() {
        smol::block_on(async {
            let fixture = HookFixture::default();
            let runtime = fixture.spawn(&[]).await;
            let armer = Armer::new(&fixture, AgentMode::Build, PermissionMode::Ask, None);

            let (first, _) = armer
                .arm(
                    prompt_spec(PROMPT_TEXT),
                    Some(PermissionAnswer::AllowSession),
                )
                .await;
            let (again, _) = armer.arm(prompt_spec(PROMPT_TEXT), None).await;
            let (changed, request) = armer
                .arm(prompt_spec(OTHER_PROMPT), Some(PermissionAnswer::Deny))
                .await;

            assert!(first.is_ok(), "{first:?}");
            assert!(again.is_ok(), "{again:?}");
            assert!(changed.is_err(), "{changed:?}");
            assert_eq!(request.unwrap().input[PROMPT_KEY], OTHER_PROMPT);
            runtime.shutdown().await;
        });
    }

    /// Arming by id alone shows the prompt the whole registration it arms again.
    #[test]
    fn a_bare_rearm_shows_the_whole_registration() {
        smol::block_on(async {
            let fixture = HookFixture::default();
            let runtime = fixture.spawn(&[]).await;
            let armer = Armer::new(&fixture, AgentMode::Build, PermissionMode::Ask, None);

            let (_, full) = armer
                .arm(prompt_spec(PROMPT_TEXT), Some(PermissionAnswer::AllowOnce))
                .await;
            let (reply, bare) = armer
                .arm(json!(HOOK_NAME), Some(PermissionAnswer::AllowOnce))
                .await;

            assert!(reply.is_ok(), "{reply:?}");
            assert_eq!(bare.unwrap().input, full.unwrap().input);
            runtime.shutdown().await;
        });
    }

    /// `{ file }` is read when the call is made, and the prompt shows the text it read.
    #[test]
    fn a_handler_file_is_read_into_the_registration() {
        smol::block_on(async {
            let fixture = HookFixture::default();
            let path = fixture.project().join(HANDLER_FILE);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, HANDLER).unwrap();
            let runtime = fixture.spawn(&[]).await;
            let armer = Armer::new(&fixture, AgentMode::Build, PermissionMode::Ask, None);
            let spec = json!({
                NAME_FIELD: HOOK_NAME,
                "on": [{ KIND: IDLE }],
                "action": { SOURCE_KEY: { FILE_KEY: HANDLER_FILE } },
                ARGS_FIELD: { "count": 3 },
            });

            let (reply, request) = armer.arm(spec, Some(PermissionAnswer::AllowOnce)).await;

            assert!(reply.is_ok(), "{reply:?}");
            let input = request.unwrap().input;
            assert_eq!(input[SOURCE_KEY], HANDLER);
            assert_eq!(input[ARGS_FIELD], json!({ "count": 3 }));
            runtime.shutdown().await;
        });
    }

    /// The skill's handler example compiles against the declarations and arms with the spec the
    /// skill arms it with.
    #[test]
    fn the_skill_s_handler_example_arms() {
        let handler = HOOKS_SKILL
            .split_once(TS_FENCE)
            .and_then(|(_, rest)| rest.split_once(FENCE))
            .map(|(block, _)| block)
            .unwrap();
        smol::block_on(async {
            let fixture = HookFixture::default();
            let path = fixture.project().join(EXAMPLE_FILE);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, handler).unwrap();
            let runtime = fixture.spawn(&[]).await;
            let armer = Armer::new(&fixture, AgentMode::Build, PermissionMode::Yolo, None);
            let spec = json!({
                NAME_FIELD: EXAMPLE,
                "on": [{ KIND: IDLE }],
                "action": { SOURCE_KEY: { FILE_KEY: EXAMPLE_FILE } },
                ARGS_FIELD: { "base": "main" },
                LIMITS_FIELD: { "max_turns_per_hour": 2 },
            });

            let (reply, _) = armer.arm(spec, None).await;

            assert!(reply.is_ok(), "{reply:?}");
            runtime.shutdown().await;
        });
    }

    /// Each hook under `.caudra/hooks/` arms with the call its header documents.
    #[test_case(SYNC_MAIN_HOOK; "sync_main")]
    #[test_case(PSTACK_SYNC_HOOK; "pstack_sync")]
    fn a_project_hook_arms_as_its_header_documents(name: &str) {
        let (path, source) = project_hook(name);
        smol::block_on(async {
            let fixture = HookFixture::default();
            let target = fixture.project().join(&path);
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            fs::write(&target, &source).unwrap();
            let runtime = fixture.spawn(&[]).await;
            let armer = Armer::new(&fixture, AgentMode::Build, PermissionMode::Yolo, None);

            let (reply, _) = armer.arm(documented_spec(&source), None).await;

            assert_eq!(reply.unwrap()[ID], name);
            runtime.shutdown().await;
        });
    }

    #[test]
    fn the_digest_covers_the_args() {
        smol::block_on(async {
            let fixture = HookFixture::default();
            let runtime = fixture.spawn(&[]).await;
            let armer = Armer::new(&fixture, AgentMode::Build, PermissionMode::Yolo, None);
            let with_args = |count: u32| {
                let mut spec = prompt_spec(PROMPT_TEXT);
                spec[ARGS_FIELD] = json!({ COUNT_ARG: count });
                spec
            };

            let (first, _) = armer.arm(with_args(1), None).await;
            let (second, _) = armer.arm(with_args(2), None).await;
            let listed = armer.call(LIST, Vec::new()).await.unwrap();

            let (first, second) = (first.unwrap(), second.unwrap());
            assert_ne!(first["digest"], second["digest"], "{ARGS_IN_DIGEST}");
            assert_eq!(listed[0]["digest"], second["digest"], "{ARGS_IN_DIGEST}");
            runtime.shutdown().await;
        });
    }

    #[test_case(MAX_PER_HOUR_LIMIT, DEFAULT_HOOK_MAX_PER_HOUR + 1, Some(RATE_ABOVE_CONFIG) ; "a_rate_above_the_config")]
    #[test_case(MAX_PER_HOUR_LIMIT, DEFAULT_HOOK_MAX_PER_HOUR, None ; "the_config_s_rate")]
    #[test_case(MAX_TURNS_LIMIT, DEFAULT_HOOK_TURNS_PER_HOUR + 1, Some(TURN_LIMIT_ABOVE_CONFIG) ; "a_turn_budget_above_the_config")]
    #[test_case(MAX_TURNS_LIMIT, DEFAULT_HOOK_TURNS_PER_HOUR, None ; "the_config_s_turn_budget")]
    fn a_limit_may_only_tighten_the_config(limit: &str, value: u32, refusal: Option<&str>) {
        smol::block_on(async {
            let fixture = HookFixture::default();
            let runtime = fixture.spawn(&[]).await;
            let armer = Armer::new(&fixture, AgentMode::Build, PermissionMode::Yolo, None);
            let mut spec = prompt_spec(PROMPT_TEXT);
            spec[LIMITS_FIELD] = json!({ limit: value });

            let (reply, _) = armer.arm(spec, None).await;

            match refusal {
                Some(refusal) => {
                    let error = reply.unwrap_err();
                    assert!(error.message.contains(refusal), "{error:?}");
                }
                None => assert!(reply.is_ok(), "{reply:?}"),
            }
            runtime.shutdown().await;
        });
    }

    #[test_case(json!({ KIND: "message_received", "consume": true }), "consume" ; "consume")]
    #[test_case(json!({ KIND: "message_received", "scripts": ["ci"] }), "scripts" ; "scripts")]
    #[test_case(json!({ KIND: IDLE, "every": "5m" }), "every" ; "an_unknown_key")]
    fn an_event_outside_its_declared_shape_is_refused(event: Value, key: &str) {
        smol::block_on(async {
            let fixture = HookFixture::default();
            let runtime = fixture.spawn(&[]).await;
            let armer = Armer::new(&fixture, AgentMode::Build, PermissionMode::Yolo, None);
            let spec = json!({
                NAME_FIELD: HOOK_NAME,
                "on": [event],
                "action": { PROMPT_KEY: PROMPT_TEXT },
            });

            let (reply, _) = armer.arm(spec, None).await;

            let error = reply.unwrap_err();
            assert!(
                error.message.contains(&format!("{UNKNOWN_FIELD} `{key}`")),
                "{error:?}"
            );
            assert!(runtime.handle().state().find(HOOK_NAME).is_none());
            runtime.shutdown().await;
        });
    }

    /// Listing, history and disarming ask nothing and run in every mode; arming does not.
    #[test_case(AgentMode::ReadOnly, LIST, true ; "read_only_lists")]
    #[test_case(AgentMode::ReadOnly, HISTORY, true ; "read_only_reads_history")]
    #[test_case(AgentMode::ReadOnly, DISARM, true ; "read_only_disarms")]
    #[test_case(AgentMode::ReadOnly, ARM, false ; "read_only_refuses_arm")]
    #[test_case(plan(), DISARM, true ; "plan_disarms")]
    #[test_case(plan(), ARM, false ; "plan_refuses_arm")]
    #[test_case(AgentMode::Build, DISARM, true ; "build_disarms_without_asking")]
    fn only_arming_follows_the_mode(agent: AgentMode, member: &str, runs: bool) {
        smol::block_on(async {
            let fixture = HookFixture::default();
            fixture.script(HOOK_NAME, IDLE_FIELDS, "");
            let runtime = fixture.spawn(&[HOOK_NAME]).await;
            let read_only = matches!(agent, AgentMode::ReadOnly);
            let armer = Armer::new(&fixture, agent, PermissionMode::Ask, None);
            let args = match member {
                LIST => Vec::new(),
                _ => vec![json!(HOOK_NAME)],
            };

            let reply = armer.call(member, args).await;

            assert_eq!(reply.is_ok(), runs, "{reply:?}");
            assert!(!armer.prompted());
            if let Err(error) = reply {
                assert_eq!(error.kind, ScriptErrorKind::Permission);
                if read_only {
                    assert!(
                        error.message.starts_with(READ_ONLY_TOOL_RESTRICTED),
                        "{error:?}"
                    );
                }
            }
            let state = runtime.handle().state();
            assert_eq!(
                state.find(HOOK_NAME).unwrap().armed.is_some(),
                member != DISARM
            );
            runtime.shutdown().await;
        });
    }

    #[test]
    fn list_reports_events_digest_and_next_firing() {
        smol::block_on(async {
            let fixture = HookFixture::default();
            let spec = fixture.script(HOOK_NAME, IDLE_FIELDS, "");
            let runtime = fixture.spawn(&[HOOK_NAME]).await;
            let armer = Armer::new(&fixture, AgentMode::Build, PermissionMode::Ask, None);

            let listed = armer.call(LIST, Vec::new()).await.unwrap();

            let hook = &listed[0];
            assert_eq!(hook[ID], HOOK_NAME);
            assert_eq!(hook["events"], json!([IDLE]));
            assert_eq!(hook["digest"], spec.registration(&json!({})));
            assert_eq!(
                (&hook["armed"], &hook["paused"]),
                (&json!(true), &json!(false))
            );
            runtime.shutdown().await;
        });
    }

    #[test_case(DISARM ; "disarm")]
    #[test_case(HISTORY ; "history")]
    fn an_unknown_id_is_not_found(member: &str) {
        smol::block_on(async {
            let fixture = HookFixture::default();
            let runtime = fixture.spawn(&[]).await;
            let armer = Armer::new(&fixture, AgentMode::Build, PermissionMode::Ask, None);

            let error = armer
                .call(member, vec![json!(UNKNOWN_HOOK)])
                .await
                .unwrap_err();

            assert_eq!(error.code, Some(ErrorCode::NotFound), "{error:?}");
            assert!(error.message.contains(UNKNOWN_HOOK), "{error:?}");
            runtime.shutdown().await;
        });
    }

    /// Each arming fires an `armed` hook once, and its log keeps each firing a row of its own;
    /// `limit` keeps the newest.
    #[test_case(None, FIRINGS ; "every_firing_by_default")]
    #[test_case(Some(1), 1 ; "the_newest_within_the_limit")]
    fn history_lists_the_newest_firings_within_the_limit(limit: Option<usize>, listed: usize) {
        smol::block_on(async {
            let fixture = HookFixture::default();
            fixture.script(HOOK_NAME, ARMED_FIELDS, HANDLER);
            let runtime = fixture.spawn(&[]).await;
            let handle = runtime.handle();
            for fired in 1..=FIRINGS {
                fixture.arm(&handle, HOOK_NAME).await;
                until(&handle, |state| completed(state) == fired).await;
            }
            let armer = Armer::new(&fixture, AgentMode::Build, PermissionMode::Ask, None);
            let mut args = vec![json!(HOOK_NAME)];
            args.extend(limit.map(|limit| json!(limit)));

            let history = armer.call(HISTORY, args).await.unwrap();

            let newest = &handle.state().recent[0].fire_id;
            let firings = history.as_array().unwrap();
            assert_eq!(firings.len(), listed, "{history}");
            assert_eq!(&firings[0]["fire_id"], newest, "{history}");
            runtime.shutdown().await;
        });
    }

    fn completed(state: &HookState) -> usize {
        state
            .recent
            .iter()
            .filter(|firing| firing.status == FiringStatus::Completed)
            .count()
    }

    #[test_case(json!("text"), ARG_STRING ; "a_string")]
    #[test_case(json!(3), ARG_INT ; "an_int")]
    #[test_case(json!(0.5), ARG_FLOAT ; "a_float")]
    #[test_case(json!(true), ARG_BOOL ; "a_bool")]
    #[test_case(json!(["a", "b"]), ARG_LIST ; "a_list_of_strings")]
    fn an_arg_is_typed_by_its_value(value: Value, kind: &str) {
        let args = Map::from_iter([(ID.to_owned(), value)]);
        assert_eq!(declared(&args).unwrap()[ID], json!({ TYPE_FIELD: kind }));
    }

    #[test_case(json!({ "a": 1 }) ; "an_object")]
    #[test_case(json!([1]) ; "a_list_of_numbers")]
    #[test_case(Value::Null ; "null")]
    fn an_arg_of_another_shape_is_refused(value: Value) {
        let args = Map::from_iter([(ID.to_owned(), value)]);
        let error = declared(&args).unwrap_err();
        assert!(error.message.ends_with(ARG_SHAPE), "{error:?}");
    }

    #[test_case(json!({ PROMPT_KEY: PROMPT_TEXT }), None ; "settled_by_default")]
    #[test_case(json!({ PROMPT_KEY: PROMPT_TEXT, DELIVERY_KEY: "guide" }), Some(DeliveryMode::Guide) ; "guide")]
    fn a_prompt_action_keeps_its_delivery(action: Value, expected: Option<DeliveryMode>) {
        let Ok(Action::Prompt(_, delivery)) = parse_action(action) else {
            panic!("expected a prompt action");
        };
        assert_eq!(delivery, expected);
    }

    #[test_case(json!({ PROMPT_KEY: PROMPT_TEXT, SOURCE_KEY: HANDLER }) ; "both")]
    #[test_case(json!({}) ; "neither")]
    #[test_case(json!({ PROMPT_KEY: 1 }) ; "a_prompt_that_is_no_text")]
    #[test_case(json!({ SOURCE_KEY: { "path": HANDLER_FILE } }) ; "a_source_object_without_file")]
    #[test_case(json!({ SOURCE_KEY: HANDLER, DELIVERY_KEY: "guide" }) ; "a_source_with_a_delivery")]
    #[test_case(json!({ PROMPT_KEY: PROMPT_TEXT, DELIVERY_KEY: "later" }) ; "an_unknown_delivery")]
    fn an_action_of_another_shape_is_refused(action: Value) {
        let error = parse_action(action).err().unwrap();
        assert_eq!(error.message, ACTION_SHAPE);
    }

    fn file_spec(path: &str) -> Value {
        json!({
            NAME_FIELD: HOOK_NAME,
            "on": [{ KIND: IDLE }],
            "action": { SOURCE_KEY: { FILE_KEY: path } },
        })
    }

    /// The project holds a handler, a link to it and a linked folder, a FIFO, a file over the
    /// bound, and a text file, with a handler beside the project.
    #[cfg(unix)]
    fn handler_files(fixture: &HookFixture) {
        let project = fixture.project();
        let handler = project.join(HANDLER_FILE);
        fs::create_dir_all(handler.parent().unwrap()).unwrap();
        fs::write(&handler, HANDLER).unwrap();
        fs::write(project.parent().unwrap().join(OUTSIDE_NAME), HANDLER).unwrap();
        fs::write(project.join(TEXT_FILE), HANDLER).unwrap();
        fs::write(project.join(BIG_FILE), "x".repeat(MAX_SOURCE_BYTES + 1)).unwrap();
        symlink(&handler, project.join(LINKED_FILE)).unwrap();
        symlink(handler.parent().unwrap(), project.join(LINKED_FOLDER)).unwrap();
        let made = Command::new(MKFIFO)
            .arg(project.join(FIFO_FILE))
            .status()
            .unwrap();
        assert!(made.success());
    }

    #[cfg(unix)]
    #[test_case(OUTSIDE_FILE, FILE_OUTSIDE ; "a_parent_path")]
    #[test_case(ABSOLUTE_FILE, FILE_OUTSIDE ; "an_absolute_path")]
    #[test_case(TEXT_FILE, FILE_EXTENSION ; "another_extension")]
    #[test_case(LINKED_FILE, NOT_A_REGULAR_FILE ; "a_link_to_a_handler")]
    #[test_case(LINKED_HANDLER, NOT_A_REGULAR_FILE ; "a_handler_in_a_linked_folder")]
    #[test_case(FIFO_FILE, NOT_A_REGULAR_FILE ; "a_fifo")]
    #[test_case(BIG_FILE, FILE_TOO_LARGE ; "a_file_over_the_bound")]
    fn a_handler_file_is_refused(path: &str, reason: &str) {
        smol::block_on(async {
            let fixture = HookFixture::default();
            handler_files(&fixture);
            let runtime = fixture.spawn(&[]).await;
            let armer = Armer::new(&fixture, AgentMode::Build, PermissionMode::Yolo, None);

            let (reply, _) = armer.arm(file_spec(path), None).await;

            let error = reply.unwrap_err();
            assert!(error.message.ends_with(reason), "{error:?}");
            assert!(runtime.handle().state().find(HOOK_NAME).is_none());
            runtime.shutdown().await;
        });
    }

    /// A rule about reading the handlers.
    #[cfg(unix)]
    fn reads(effect: Effect) -> PermissionRule {
        PermissionRule {
            tool: ToolKey::native(FILE_READ_TOOL),
            scope: Some(HOOKS_FOLDER.into()),
            effect,
        }
    }

    /// A space that blocks `file_read` keeps the handler unread, also when it came to block it
    /// while the user was asked about the read.
    #[test_case(None ; "before_a_question")]
    #[test_case(Some(PermissionAnswer::AllowOnce) ; "while_the_user_is_asked")]
    #[cfg(unix)]
    fn a_space_that_blocks_reads_keeps_a_handler_file_unread(answer: Option<PermissionAnswer>) {
        smol::block_on(async {
            let fixture = HookFixture::default();
            handler_files(&fixture);
            let state = fixture.state_dir();
            let space = SpaceContext::enter(state, None, GENERAL).unwrap();
            let block = || {
                let limits = json!({"tools": {"except": [FILE_READ_TOOL]}});
                limit(state, GENERAL, limits);
            };
            if answer.is_none() {
                block();
            }
            let runtime = fixture.spawn(&[]).await;
            let (agent, mode) = (AgentMode::Build, PermissionMode::Ask);
            let rules = vec![reads(Effect::Ask)];
            let armer = Armer::within(&fixture, agent, mode, rules, space.clone());

            let (reply, _) = armer
                .arm_after(file_spec(HANDLER_FILE), answer, block)
                .await;

            let error = reply.unwrap_err();
            let refusal = space.check(LimitPart::Tool, FILE_READ_TOOL).unwrap_err();
            assert_eq!(error.message, format!("{FILE_READ_REFUSED}: {refusal}"));
            assert!(!armer.prompted(), "{NO_PROMPT_EXPECTED}");
            runtime.shutdown().await;
        });
    }

    /// A rule that denies reading the handler refuses the arming, even in YOLO.
    #[test]
    #[cfg(unix)]
    fn a_denied_handler_file_is_never_read() {
        smol::block_on(async {
            let fixture = HookFixture::default();
            handler_files(&fixture);
            let runtime = fixture.spawn(&[]).await;
            let armer = Armer::with_rules(
                &fixture,
                AgentMode::Build,
                PermissionMode::Yolo,
                vec![reads(Effect::Deny)],
            );

            let (reply, _) = armer.arm(file_spec(HANDLER_FILE), None).await;

            let error = reply.unwrap_err();
            assert_eq!(error.kind, ScriptErrorKind::Permission);
            assert!(error.message.starts_with(FILE_READ_REFUSED), "{error:?}");
            assert!(runtime.handle().state().find(HOOK_NAME).is_none());
            runtime.shutdown().await;
        });
    }

    /// Plan and read-only modes refuse a file arming before the file is read: one that does not
    /// exist fails as the mode says, not as a missing file.
    #[test_case(plan(), BLOCKED_IN_PLAN ; "plan")]
    #[test_case(AgentMode::ReadOnly, READ_ONLY_TOOL_RESTRICTED ; "read_only")]
    fn a_mode_that_may_not_arm_refuses_before_reading(agent: AgentMode, refusal: &str) {
        smol::block_on(async {
            let fixture = HookFixture::default();
            let runtime = fixture.spawn(&[]).await;
            let armer = Armer::new(&fixture, agent, PermissionMode::Yolo, None);

            let (reply, _) = armer.arm(file_spec(MISSING_FILE), None).await;

            let error = reply.unwrap_err();
            assert_eq!(error.kind, ScriptErrorKind::Permission);
            assert!(error.message.starts_with(refusal), "{error:?}");
            runtime.shutdown().await;
        });
    }
}
