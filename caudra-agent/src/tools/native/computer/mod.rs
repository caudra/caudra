//! The `computer` tool, which a snippet reaches as the `computer` module of `code`: Linux
//! computers that the `caudra serve` of this state directory runs.

pub mod wire;

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fs;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, OnceLock, PoisonError, RwLock};
use std::time::Instant;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use workcell_shell::{
    OutputCapture, OutputFilter, ShellCommandAnalysis, ShellStream, analyze_command,
};

use self::wire::{
    AgentCall, AgentReply, AgentRequest, DEFAULT_EXEC_TIMEOUT_SECS, ExecReply, MAX_FILE_BYTES,
    PROTOCOL_VERSION,
};
use super::typst::{canonical, filesystem_intent};
use crate::permissions::{PermissionResourceAccess, PermissionResourceKind, PermissionRisk};
use crate::secrets::redact::Redactor;
use crate::shell_environment::LocalShell;
use crate::tool_output::{output_label, persist, shell_output_label};
use crate::tools::registry::{
    BoxFuture, ExecFuture, HeaderFuture, HeaderResult, ParseError, PermissionIntent,
    PermissionScopes, Tool, ToolEffect, ToolError, ToolExecResult, ToolFailure, ToolInvocation,
};
use crate::tools::schema::{ParamKind, ParamSchema, Property, to_json_schema, validate};
use crate::tools::{DescriptionContext, ToolAudience, ToolContext, resolve_path};
use crate::types::{ShellFilterInfo, ShellOutput, TextOutput, ToolOutput, streams_text};

pub const NAME: &str = "computer";
pub const DESCRIPTION: &str = "Create, run and control the Linux computers of `caudra serve` through the `computer` module in the code tool: `await computer.exec(name, command)`, then `read`, `write`, `terminal` and the rest. See `help(\"computer\")` in a snippet.";
pub const UNAVAILABLE: &str =
    "computer is unavailable: it needs a `caudra serve` with computers running for this state directory";
const ACTION_FIELD: &str = "action";
const TERMINAL_FIELD: &str = "terminal";
const EXEC_ACTION: &str = "exec";
const UPLOAD_ACTION: &str = "upload";
const DOWNLOAD_ACTION: &str = "download";
const UNREADABLE_ANSWER: &str = "the server's answer could not be read";
const TOO_LARGE: &str = "is larger than the 16 MiB a computer moves at once";
const GUEST_WORKDIR: &str = "~";
const MILLIS_PER_SECOND: u64 = 1_000;
const ACTIONS: &[&str] = &[
    "images", "list", "create", "get", "start", "stop", "remove", "exec", "read", "write",
    "upload", "download", "terminal", "send", "screen", "since", "resize",
];
const NETWORKS: &[&str] = &["public", "none"];

static ACTION_PARAM: ParamSchema = ParamSchema::Enum {
    variants: ACTIONS,
    description: "What to do.",
};
static NAME_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "The computer's name.",
};
static IMAGE_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "For create, an image id from images or an OCI reference.",
};
static CPUS_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::Integer,
    description: "For create, the virtual CPUs.",
};
static MEMORY_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::Integer,
    description: "For create, the memory in MiB.",
};
static DISK_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::Integer,
    description: "For create, the disk in GiB.",
};
static NETWORK_PARAM: ParamSchema = ParamSchema::Enum {
    variants: NETWORKS,
    description: "For create, whether the computer reaches the network.",
};
static STOP_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::Bool,
    description: "For remove, stop a running computer first.",
};
static COMMAND_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "For exec, the shell command.",
};
static CWD_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "For exec, the directory in the computer it runs in.",
};
static ENV_PARAM: ParamSchema = ParamSchema::Any {
    description: "For exec, environment variables as an object of strings.",
};
static TIMEOUT_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::Integer,
    description: "For exec, seconds before the command is stopped, 120 by default, at most 600.",
};
static PATH_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "A file path in the computer.",
};
static TEXT_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "For write, the file's text.",
};
static LOCAL_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "For upload and download, the file on this machine, relative to the project unless absolute.",
};
static TERMINAL_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::Integer,
    description: "A terminal id from terminal.",
};
static KEYS_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "For send, the keys to type, with \\r for Enter.",
};
static CURSOR_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::Integer,
    description: "For since, the cursor the last since answered.",
};
static COLS_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::Integer,
    description: "For resize, the columns.",
};
static ROWS_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::Integer,
    description: "For resize, the rows.",
};
static PROPERTIES: &[Property] = &[
    (ACTION_FIELD, &ACTION_PARAM, true, &[]),
    ("name", &NAME_PARAM, false, &[]),
    ("image", &IMAGE_PARAM, false, &[]),
    ("cpus", &CPUS_PARAM, false, &[]),
    ("memory_mib", &MEMORY_PARAM, false, &[]),
    ("disk_gib", &DISK_PARAM, false, &[]),
    ("network", &NETWORK_PARAM, false, &[]),
    ("stop", &STOP_PARAM, false, &[]),
    ("command", &COMMAND_PARAM, false, &[]),
    ("cwd", &CWD_PARAM, false, &[]),
    ("env", &ENV_PARAM, false, &[]),
    ("timeout_sec", &TIMEOUT_PARAM, false, &[]),
    ("path", &PATH_PARAM, false, &[]),
    ("text", &TEXT_PARAM, false, &[]),
    ("local", &LOCAL_PARAM, false, &[]),
    (TERMINAL_FIELD, &TERMINAL_PARAM, false, &[]),
    ("keys", &KEYS_PARAM, false, &[]),
    ("cursor", &CURSOR_PARAM, false, &[]),
    ("cols", &COLS_PARAM, false, &[]),
    ("rows", &ROWS_PARAM, false, &[]),
];
static SCHEMA: ParamSchema = ParamSchema::Object {
    properties: PROPERTIES,
    description: "",
    reject_unknown: true,
};

/// What the agent's calls await: the server's reply.
pub type Answer = Pin<Box<dyn Future<Output = AgentReply> + Send>>;

/// How this process's sessions reach the server's computers.
pub trait ComputerReach: Send + Sync {
    fn call(&self, call: AgentCall) -> Answer;
    /// Why no call can succeed now, with what fixes it, as far as is known without making one.
    fn unavailable(&self) -> Option<String>;
}

static REACH: RwLock<Option<Arc<dyn ComputerReach>>> = RwLock::new(None);

/// Makes `reach` the way this process's sessions reach computers, in place of any before it.
pub fn install(reach: Arc<dyn ComputerReach>) {
    *REACH.write().unwrap_or_else(PoisonError::into_inner) = Some(reach);
}

fn reach() -> Option<Arc<dyn ComputerReach>> {
    REACH.read().unwrap_or_else(PoisonError::into_inner).clone()
}

/// Why the `computer` module cannot answer, `None` when it can.
pub fn unavailable() -> Option<String> {
    match reach() {
        Some(reach) => reach.unavailable(),
        None => Some(UNAVAILABLE.to_owned()),
    }
}

pub struct ComputerTool;

impl Tool for ComputerTool {
    fn name(&self) -> &str {
        NAME
    }

    fn description(&self, _ctx: &DescriptionContext) -> Cow<'_, str> {
        Cow::Borrowed(DESCRIPTION)
    }

    fn schema(&self) -> Value {
        to_json_schema(&SCHEMA)
    }

    fn audience(&self) -> ToolAudience {
        ToolAudience::MAIN | ToolAudience::GENERAL_SUB
    }

    fn parse(&self, input: &Value) -> Result<Box<dyn ToolInvocation>, ParseError> {
        let Value::Object(mut fields) = validate(&SCHEMA, input.clone())? else {
            return Err(ParseError::custom("input must be an object"));
        };
        let action = fields
            .get(ACTION_FIELD)
            .and_then(Value::as_str)
            .map(str::to_owned);
        let request = match action.as_deref() {
            Some(EXEC_ACTION) => {
                fields.remove(ACTION_FIELD);
                let exec: Exec = parsed(fields)?;
                let analysis = analyze_command(&exec.command, None);
                Request::Exec { exec, analysis }
            }
            Some(UPLOAD_ACTION) => {
                fields.remove(ACTION_FIELD);
                Request::Upload(parsed(fields)?)
            }
            Some(DOWNLOAD_ACTION) => {
                fields.remove(ACTION_FIELD);
                Request::Download(parsed(fields)?)
            }
            _ => Request::Agent(parsed(fields)?),
        };
        Ok(Box::new(ComputerCall { request }))
    }
}

fn parsed<T: DeserializeOwned>(fields: Map<String, Value>) -> Result<T, ParseError> {
    serde_json::from_value(Value::Object(fields))
        .map_err(|error| ParseError::custom(error.to_string()))
}

enum Request {
    Agent(AgentRequest),
    /// A command whose output the agent filters as the shell tool filters its own, read once
    /// for that and for the permission asked.
    Exec {
        exec: Exec,
        analysis: ShellCommandAnalysis,
    },
    /// A project file the agent reads and the server writes into the computer.
    Upload(Transfer),
    /// A file of the computer the server reads and the agent writes into the project.
    Download(Transfer),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Exec {
    name: String,
    command: String,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    timeout_sec: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Transfer {
    name: String,
    path: String,
    local: String,
    /// `local` resolved once against the session's directory, so the permission asked and the
    /// file moved agree.
    #[serde(skip)]
    resolved: OnceLock<PathBuf>,
}

impl Transfer {
    async fn local(&self, ctx: &ToolContext) -> Result<&Path, ToolError> {
        if let Some(local) = self.resolved.get() {
            return Ok(local);
        }
        let cwd = ctx.permissions.project_cwd();
        let local = self.local.clone();
        let resolved = smol::unblock(move || {
            let named = resolve_path(&local, &cwd)
                .map_err(|error| ToolError::new(ToolFailure::InvalidInput, error))?;
            canonical(&named)
        })
        .await?;
        Ok(self.resolved.get_or_init(|| resolved))
    }
}

struct ComputerCall {
    request: Request,
}

impl ToolInvocation for ComputerCall {
    fn start_header(&self, _root: &Path) -> HeaderFuture {
        HeaderFuture::Ready(HeaderResult::plain(header(&self.request)))
    }

    fn call_effect(&self, registered: ToolEffect) -> ToolEffect {
        match &self.request {
            Request::Agent(
                AgentRequest::Images
                | AgentRequest::List
                | AgentRequest::Get { .. }
                | AgentRequest::Read { .. }
                | AgentRequest::Screen { .. }
                | AgentRequest::Since { .. },
            ) => ToolEffect::ReadOnly,
            _ => registered,
        }
    }

    fn permission_scopes<'a>(
        &'a self,
        _ctx: &'a ToolContext,
    ) -> BoxFuture<'a, Option<PermissionScopes>> {
        Box::pin(std::future::ready(asks(&self.request)))
    }

    /// Asks to read the file an upload sends, at the risk of a write since it leaves the machine,
    /// and to write the file a download brings.
    fn preflight<'a>(
        &'a self,
        ctx: &'a ToolContext,
    ) -> BoxFuture<'a, Result<Option<PermissionIntent>, ToolError>> {
        Box::pin(async move {
            let (transfer, access) = match &self.request {
                Request::Upload(transfer) => (transfer, PermissionResourceAccess::Read),
                Request::Download(transfer) => (transfer, PermissionResourceAccess::Write),
                Request::Agent(_) | Request::Exec { .. } => return Ok(None),
            };
            let local = transfer.local(ctx).await?;
            let mut intent = filesystem_intent(
                PermissionResourceKind::File,
                &[(local, access)],
                &ctx.permissions.project_cwd(),
            );
            if matches!(self.request, Request::Upload(_)) {
                intent.risk = PermissionRisk::High;
                intent.scopes.force_prompt = true;
            }
            Ok(Some(intent))
        })
    }

    fn read_targets(&self, _ctx: &ToolContext) -> Vec<PathBuf> {
        match &self.request {
            Request::Upload(transfer) => transfer.resolved.get().cloned().into_iter().collect(),
            _ => Vec::new(),
        }
    }

    fn mutation_targets(&self, _ctx: &ToolContext) -> Vec<PathBuf> {
        match &self.request {
            Request::Download(transfer) => transfer.resolved.get().cloned().into_iter().collect(),
            _ => Vec::new(),
        }
    }

    fn execute<'a>(self: Box<Self>, ctx: &'a ToolContext) -> ExecFuture<'a> {
        Box::pin(async move {
            let mut written = None;
            let answer = match self.request {
                Request::Exec { exec, analysis } => return run(ctx, exec, &analysis).await,
                Request::Agent(request) => ask(ctx, request).await,
                Request::Upload(transfer) => upload(ctx, transfer).await,
                Request::Download(transfer) => match download(ctx, &transfer).await {
                    Ok(answer) => {
                        written = transfer.resolved.get().map(|path| path.display().to_string());
                        Ok(answer)
                    }
                    Err(message) => Err(message),
                },
            };
            match answer {
                Ok(value) => {
                    if let Some(hosted) = &ctx.hosted {
                        hosted.offer(value.clone());
                    }
                    let text = serde_json::to_string_pretty(&value).unwrap_or_default();
                    ToolExecResult::from(Ok(ToolOutput::Plain(TextOutput::of_kind(text, NAME))))
                        .with_written_path(written)
                }
                Err(message) => ToolExecResult::failed(ToolFailure::Other, message),
            }
        })
    }
}

/// What the user is asked before a call runs: the one place that decides it. Creating,
/// starting, stopping or removing a computer always asks, as an upload does through its
/// [`PermissionIntent`]. A command or keys typed into a terminal ask as any change does, and so
/// does a write. A call that only reads asks nothing of its own.
fn asks(request: &Request) -> Option<PermissionScopes> {
    let request = match request {
        Request::Exec { exec, .. } => {
            return Some(PermissionScopes::single(exec.command.clone()));
        }
        Request::Upload(_) | Request::Download(_) => return None,
        Request::Agent(request) => request,
    };
    match request {
        AgentRequest::Create { name, .. }
        | AgentRequest::Start { name }
        | AgentRequest::Stop { name }
        | AgentRequest::Remove { name, .. } => Some(PermissionScopes::force_prompt(format!(
            "{} {name}",
            action(request)
        ))),
        AgentRequest::Write { name, path, .. } => {
            Some(PermissionScopes::single(format!("{name}:{path}")))
        }
        AgentRequest::Terminal { name, .. } => Some(PermissionScopes::single(name.clone())),
        AgentRequest::Send { keys, .. } => Some(PermissionScopes::single(keys.clone())),
        AgentRequest::Resize { terminal, .. } => {
            Some(PermissionScopes::single(terminal.to_string()))
        }
        AgentRequest::Images
        | AgentRequest::List
        | AgentRequest::Get { .. }
        | AgentRequest::Read { .. }
        | AgentRequest::Screen { .. }
        | AgentRequest::Since { .. }
        | AgentRequest::Exec { .. }
        | AgentRequest::Upload { .. }
        | AgentRequest::Download { .. } => None,
    }
}

fn action(request: &AgentRequest) -> String {
    serde_json::to_value(request).unwrap_or_default()[ACTION_FIELD]
        .as_str()
        .unwrap_or(NAME)
        .to_owned()
}

fn header(request: &Request) -> String {
    match request {
        Request::Exec { exec, .. } => format!("{EXEC_ACTION} {} {}", exec.name, exec.command),
        Request::Upload(transfer) => format!("{UPLOAD_ACTION} {} {}", transfer.name, transfer.path),
        Request::Download(transfer) => {
            format!("{DOWNLOAD_ACTION} {} {}", transfer.name, transfer.path)
        }
        Request::Agent(request) => {
            let value = serde_json::to_value(request).unwrap_or_default();
            let action = value[ACTION_FIELD].as_str().unwrap_or(NAME);
            let target = request
                .computer()
                .map(str::to_owned)
                .or_else(|| value[TERMINAL_FIELD].as_u64().map(|id| id.to_string()));
            match target {
                Some(target) => format!("{action} {target}"),
                None => action.to_owned(),
            }
        }
    }
}

/// Sends `request` to the server's computers and returns its answer.
async fn ask(ctx: &ToolContext, request: AgentRequest) -> Result<Value, String> {
    let reach = reach().ok_or(UNAVAILABLE)?;
    reach
        .call(AgentCall {
            version: PROTOCOL_VERSION,
            session: ctx.session_id.as_ref().map(ToString::to_string),
            request,
        })
        .await
        .into()
}

/// Runs a command and answers as the shell tool does: the model reads the output reduced by the
/// same filter and redaction, with the same status line, while the card shows it raw. When the
/// filter or the preview left something out, the raw output is saved for `tool_output`.
async fn run(ctx: &ToolContext, exec: Exec, analysis: &ShellCommandAnalysis) -> ToolExecResult {
    let label = output_label(&shell_output_label(&exec.command));
    let timeout_ms = exec.timeout_sec.unwrap_or(DEFAULT_EXEC_TIMEOUT_SECS) * MILLIS_PER_SECOND;
    let started = Instant::now();
    let request = AgentRequest::Exec {
        name: exec.name,
        command: exec.command,
        cwd: exec.cwd,
        env: exec.env,
        timeout_sec: exec.timeout_sec,
    };
    let reply = match ask(ctx, request).await.and_then(|answer| {
        serde_json::from_value::<ExecReply>(answer).map_err(|_| UNREADABLE_ANSWER.to_owned())
    }) {
        Ok(reply) => reply,
        Err(message) => return ToolExecResult::failed(ToolFailure::Other, message),
    };
    let redactor = LocalShell::capture(&ctx.config.shell_env, ctx.secrets.as_ref()).redactor;
    let filter = OutputFilter::for_command(analysis, ctx.config.shell_output_filter);
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let (output, filtered) = shell_output(&reply, filter, &redactor, timeout_ms, duration_ms);
    let left_out = output.filter.is_some()
        || output.stdout_preview_truncated
        || output.stderr_preview_truncated;
    let output_id = match left_out {
        true => {
            let raw = redactor.owned(streams_text(&reply.stdout, &reply.stderr));
            persist(ctx, raw, label).await.map(|saved| saved.id)
        }
        false => None,
    };
    if let Some(hosted) = &ctx.hosted {
        hosted.offer(json!({
            "exit_code": reply.exit_code,
            "timed_out": reply.timed_out,
            "output": filtered,
            "output_id": output_id,
        }));
    }
    let model_text = output.model_text.clone();
    let result = ToolExecResult::from(Ok::<_, String>(ToolOutput::Shell(output)))
        .with_model_output(Some(model_text));
    match reply.timed_out {
        true => result.with_failure(ToolFailure::Timeout),
        false => result,
    }
}

/// `reply` as the shell tool's card, and the reduced output the model reads in it before the
/// status line.
fn shell_output(
    reply: &ExecReply,
    filter: OutputFilter,
    redactor: &Redactor,
    timeout_ms: u64,
    duration_ms: u64,
) -> (ShellOutput, String) {
    let mut capture = OutputCapture::default();
    capture.push(ShellStream::Stdout, &reply.stdout);
    capture.push(ShellStream::Stderr, &reply.stderr);
    let captured = capture.finish(reply.exit_code, filter);
    let filtered = redactor.owned(captured.model_text);
    let mut output = ShellOutput {
        model_text: filtered.clone(),
        relative_workdir: GUEST_WORKDIR.to_owned(),
        timeout_ms,
        duration_ms,
        exit_code: reply.exit_code,
        signal: None,
        timed_out: reply.timed_out,
        output_limit_exceeded: false,
        final_sequence: 0,
        stdout_utf8_bytes: reply.stdout_bytes,
        stderr_utf8_bytes: reply.stderr_bytes,
        stdout: redactor.owned(captured.stdout),
        stderr: redactor.owned(captured.stderr),
        stdout_capture_truncated: reply.stdout_truncated || captured.stdout_capture_truncated,
        stderr_capture_truncated: reply.stderr_truncated || captured.stderr_capture_truncated,
        stdout_preview_truncated: captured.stdout_preview_truncated,
        stderr_preview_truncated: captured.stderr_preview_truncated,
        stdout_redraws_collapsed: captured.stdout_redraws_collapsed,
        stderr_redraws_collapsed: captured.stderr_redraws_collapsed,
        filter: captured.filter.map(|filter| ShellFilterInfo {
            stages: filter.stages,
            unfiltered_utf8_bytes: filter.unfiltered_utf8_bytes,
            filtered_utf8_bytes: filter.filtered_utf8_bytes,
        }),
    };
    let status = output.status_line();
    output.model_text.push_str("\n\n");
    output.model_text.push_str(&status);
    (output, filtered)
}

/// Reads the project file `transfer` names, and has the server write it into the computer.
async fn upload(ctx: &ToolContext, transfer: Transfer) -> Result<Value, String> {
    let local = transfer
        .local(ctx)
        .await
        .map_err(|error| error.message)?
        .to_owned();
    let bytes = smol::unblock(move || read_bounded(&local)).await?;
    ask(
        ctx,
        AgentRequest::Upload {
            name: transfer.name,
            path: transfer.path,
            data: STANDARD.encode(bytes),
        },
    )
    .await
}

fn read_bounded(path: &Path) -> Result<Vec<u8>, String> {
    let failed = |error: io::Error| format!("{}: {error}", path.display());
    if fs::metadata(path).map_err(failed)?.len() > MAX_FILE_BYTES as u64 {
        return Err(format!("{} {TOO_LARGE}", path.display()));
    }
    fs::read(path).map_err(failed)
}

#[derive(Deserialize)]
struct Downloaded {
    data: String,
}

/// Has the server read the computer's file `transfer` names, and writes it into the project.
async fn download(ctx: &ToolContext, transfer: &Transfer) -> Result<Value, String> {
    let local = transfer
        .local(ctx)
        .await
        .map_err(|error| error.message)?
        .to_owned();
    let answer = ask(
        ctx,
        AgentRequest::Download {
            name: transfer.name.clone(),
            path: transfer.path.clone(),
        },
    )
    .await?;
    let bytes = serde_json::from_value::<Downloaded>(answer)
        .ok()
        .and_then(|downloaded| STANDARD.decode(downloaded.data).ok())
        .ok_or(UNREADABLE_ANSWER)?;
    let size = bytes.len();
    let path = local.clone();
    smol::unblock(move || {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&path, bytes)
    })
    .await
    .map_err(|error| format!("{}: {error}", local.display()))?;
    Ok(json!({ "path": local, "bytes": size }))
}

#[cfg(test)]
pub(crate) mod testing {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use async_lock::{Mutex as TurnLock, MutexGuard};

    use super::wire::{AgentCall, AgentReply};
    use super::{Answer, ComputerReach, install};

    /// Every test installs its own reach in the one process-wide slot, so they take turns.
    static SLOT: TurnLock<()> = TurnLock::new(());
    const NO_REPLY: &str = "the fake server has no reply left";

    /// A server that answers each call with the next of `replies`.
    pub(crate) struct Fake {
        reason: Option<&'static str>,
        replies: Mutex<VecDeque<AgentReply>>,
        pub calls: Mutex<Vec<AgentCall>>,
    }

    impl ComputerReach for Fake {
        fn call(&self, call: AgentCall) -> Answer {
            self.calls.lock().unwrap().push(call);
            let reply = self
                .replies
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| AgentReply::Error(NO_REPLY.to_owned()));
            Box::pin(async move { reply })
        }

        fn unavailable(&self) -> Option<String> {
            self.reason.map(str::to_owned)
        }
    }

    pub(crate) fn installed(
        reason: Option<&'static str>,
        replies: Vec<AgentReply>,
    ) -> (Arc<Fake>, MutexGuard<'static, ()>) {
        let turn = SLOT.lock_blocking();
        let fake = Arc::new(Fake {
            reason,
            replies: Mutex::new(replies.into()),
            calls: Mutex::default(),
        });
        install(Arc::clone(&fake) as Arc<dyn ComputerReach>);
        (fake, turn)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use caudra_storage::StateDir;
    use caudra_storage::id::{SessionId, SessionRef};
    use caudra_storage::tool_outputs::ToolOutputStore;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::testing::installed;
    use super::*;
    use crate::code::hosted::HostedCall;
    use crate::{AgentMode, StoredSession};
    use crate::code::module::HostModule;
    use crate::code::tool_module::ToolModule;
    use crate::tools::test_support::stub_ctx;

    const NO_SERVER: &str = "no server runs";
    const BOX: &str = "box";
    const CARGO_BUILD: &str = "cargo build";
    const PIPED_BUILD: &str = "cargo build 2>&1 | tail";
    const CARGO_OK: &str = "cargo: ok";
    const FILTERED_NOTICE: &str = "[filtered:";
    const CALLED_AS: &str = "computer.exec";
    const CRATES: usize = 40;

    /// What `cargo build` writes to stderr for a clean build of a project with many dependencies.
    fn clean_build() -> String {
        let mut stderr: String = (0..CRATES)
            .map(|crate_index| format!("   Compiling dependency-{crate_index} v1.0.{crate_index}\n"))
            .collect();
        stderr.push_str("    Finished dev [unoptimized + debuginfo] target(s) in 4.20s\n");
        stderr
    }

    fn built() -> ExecReply {
        let stderr = clean_build();
        ExecReply {
            stderr_bytes: stderr.len() as u64,
            stderr,
            exit_code: Some(0),
            ..ExecReply::default()
        }
    }

    /// A session with a tool-output store, inside a `code` call of `computer.exec`.
    struct Session {
        _temp: TempDir,
        ctx: ToolContext,
        store: Arc<ToolOutputStore>,
        id: SessionId,
    }

    impl Session {
        fn new(filter: bool) -> Self {
            let temp = TempDir::new().unwrap();
            let dir = StateDir::from_path(temp.path().to_owned());
            let mut session = StoredSession::new("test-model", temp.path().to_str().unwrap());
            session.save(&dir).unwrap();
            let store = Arc::new(ToolOutputStore::new(dir));
            let id = session.id;
            let mut ctx = served_ctx();
            ctx.config.shell_output_filter = filter;
            ctx.tool_output_store = Some(Arc::clone(&store));
            ctx.session_id = Some(SessionRef::from_id(id));
            ctx.hosted = Some(HostedCall::new(NAME, CALLED_AS.to_owned()));
            Self {
                _temp: temp,
                ctx,
                store,
                id,
            }
        }

        fn exec(&self, command: &str, reply: ExecReply) -> (ToolExecResult, Value) {
            let (_fake, _turn) = installed(
                None,
                vec![AgentReply::Ok(serde_json::to_value(reply).unwrap())],
            );
            let result = smol::block_on(
                ComputerTool
                    .parse(&json!({"action": EXEC_ACTION, "name": BOX, "command": command}))
                    .unwrap()
                    .execute(&self.ctx),
            );
            let offered = self.ctx.hosted.as_ref().unwrap().take().unwrap();
            (result, offered)
        }
    }

    fn served_ctx() -> ToolContext {
        let ctx = stub_ctx(&AgentMode::Build);
        super::super::register(&ctx.registry).unwrap();
        ctx
    }

    /// What the shell tool's capture makes of `reply` for `command`.
    fn as_the_shell_filters(command: &str, reply: &ExecReply, enabled: bool) -> String {
        let mut capture = OutputCapture::default();
        capture.push(ShellStream::Stdout, &reply.stdout);
        capture.push(ShellStream::Stderr, &reply.stderr);
        let filter = OutputFilter::for_command(&analyze_command(command, None), enabled);
        capture.finish(reply.exit_code, filter).model_text
    }

    #[test_case(Some(NO_SERVER), Some(NO_SERVER) ; "no_server_reachable")]
    #[test_case(None, None ; "server_reachable_with_computers")]
    fn the_module_answers_only_with_a_server_reachable(
        reach_says: Option<&'static str>,
        unavailable: Option<&str>,
    ) {
        let (_fake, _turn) = installed(reach_says, Vec::new());
        let ctx = served_ctx();

        assert_eq!(
            ToolModule::computer(&ctx).unavailable().as_deref(),
            unavailable
        );
    }

    #[test]
    fn exec_output_reaches_the_model_filtered_as_the_shell_filters_it() {
        let session = Session::new(true);
        let reply = built();

        let (result, offered) = session.exec(CARGO_BUILD, reply.clone());

        let filtered = as_the_shell_filters(CARGO_BUILD, &reply, true);
        assert!(filtered.starts_with(CARGO_OK), "{filtered}");
        assert!(filtered.contains("[filtered: cargo-build]"), "{filtered}");
        assert_eq!(
            result.model_output.as_deref(),
            Some(format!("{filtered}\n\n[shell status: exit code 0]").as_str())
        );
        assert!(!result.is_error);
        assert_eq!(offered["output"], filtered);
        assert_eq!(offered["exit_code"], 0);
        let Ok(ToolOutput::Shell(card)) = result.output else {
            panic!("a shell card");
        };
        assert_eq!(card.stderr, reply.stderr);
        assert_eq!(card.filter.unwrap().stages, ["cargo-build"]);
    }

    #[test]
    fn the_raw_output_of_a_filtered_exec_is_pageable() {
        let session = Session::new(true);
        let reply = built();

        let (_, offered) = session.exec(CARGO_BUILD, reply.clone());

        let id = offered["output_id"].as_str().expect("an output id");
        let saved = session.store.load_text(session.id, id.parse().unwrap()).unwrap();
        assert_eq!(saved, reply.stderr);
    }

    #[test_case(PIPED_BUILD, true ; "a_pipeline_gets_no_rule")]
    #[test_case(CARGO_BUILD, false ; "the_filter_turned_off")]
    fn exec_output_stays_raw(command: &str, filter: bool) {
        let session = Session::new(filter);
        let reply = built();

        let (_, offered) = session.exec(command, reply.clone());

        let output = offered["output"].as_str().unwrap();
        assert_eq!(output, as_the_shell_filters(command, &reply, filter));
        assert!(!output.contains(CARGO_OK), "{output}");
        assert!(!output.contains(FILTERED_NOTICE), "{output}");
    }

    #[test]
    fn a_failing_command_is_an_answer_not_an_error() {
        let session = Session::new(true);
        let reply = ExecReply {
            stderr: "error[E0308]: mismatched types\n".to_owned(),
            exit_code: Some(101),
            ..ExecReply::default()
        };

        let (result, offered) = session.exec(CARGO_BUILD, reply);

        assert!(!result.is_error);
        assert_eq!(offered["exit_code"], 101);
    }

    #[test]
    fn a_command_out_of_time_fails_as_a_timeout() {
        let session = Session::new(true);
        let reply = ExecReply {
            stdout: "partial\n".to_owned(),
            timed_out: true,
            ..ExecReply::default()
        };

        let (result, _) = session.exec("sleep 900", reply);

        assert_eq!(result.failure, Some(ToolFailure::Timeout));
        assert!(result.model_output.unwrap().contains("partial"));
    }

    #[test_case(json!({"action": "create", "name": BOX, "image": "ubuntu"}), true ; "create")]
    #[test_case(json!({"action": "start", "name": BOX}), true ; "start")]
    #[test_case(json!({"action": "stop", "name": BOX}), true ; "stop")]
    #[test_case(json!({"action": "remove", "name": BOX}), true ; "remove")]
    #[test_case(json!({"action": "exec", "name": BOX, "command": "ls"}), false ; "exec")]
    #[test_case(json!({"action": "send", "terminal": 3, "keys": "ls\r"}), false ; "send")]
    fn lifecycle_calls_always_ask(input: Value, forced: bool) {
        let call = ComputerTool.parse(&input).unwrap();
        let ctx = stub_ctx(&AgentMode::Build);

        let scopes = smol::block_on(call.permission_scopes(&ctx)).unwrap();

        assert_eq!(scopes.force_prompt, forced);
    }

    #[test_case(json!({"action": "list"}) ; "list")]
    #[test_case(json!({"action": "read", "name": BOX, "path": "/etc/hostname"}) ; "read")]
    #[test_case(json!({"action": "since", "terminal": 3}) ; "since")]
    #[test_case(json!({"action": "screen", "terminal": 3}) ; "screen")]
    fn reads_are_read_only(input: Value) {
        let call = ComputerTool.parse(&input).unwrap();

        assert_eq!(call.call_effect(ToolEffect::Mutating), ToolEffect::ReadOnly);
    }

    #[test]
    fn an_upload_always_asks_to_read_the_file() {
        let temp = TempDir::new().unwrap();
        let file = temp.path().canonicalize().unwrap().join("notes.txt");
        fs::write(&file, "hi").unwrap();
        let ctx = stub_ctx(&AgentMode::Build);
        let call = ComputerTool
            .parse(&json!({"action": "upload", "name": BOX, "local": file, "path": "/tmp/notes.txt"}))
            .unwrap();

        let intent = smol::block_on(call.preflight(&ctx)).unwrap().unwrap();

        assert!(intent.scopes.force_prompt);
        assert_eq!(intent.risk, PermissionRisk::High);
        assert_eq!(call.read_targets(&ctx), [file]);
    }

    #[test_case(json!({"action": "upload", "name": BOX, "path": "/tmp/x"}) ; "upload_without_a_local_file")]
    #[test_case(json!({"action": "exec", "name": BOX}) ; "exec_without_a_command")]
    #[test_case(json!({"action": "send", "keys": "ls"}) ; "send_without_a_terminal")]
    #[test_case(json!({"action": "get", "name": BOX, "command": "ls"}) ; "a_field_of_another_action")]
    fn malformed_calls_are_refused(input: Value) {
        assert!(ComputerTool.parse(&input).is_err());
    }
}
