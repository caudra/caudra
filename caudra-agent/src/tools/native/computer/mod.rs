//! The `computer` tool, which a snippet reaches as the `computer` module of `code`: Linux
//! computers that the `caudra serve` of this state directory runs.

pub mod wire;

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fs::{self, File, Metadata};
use std::future::Future;
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, OnceLock, PoisonError, RwLock};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use caudra_storage::paths::incremental_canonicalize;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use tempfile::Builder;
use workcell_shell::{
    OutputCapture, OutputFilter, ShellCommandAnalysis, ShellExecution, ShellOutput as RanOutput,
    analyze_command,
};

use self::wire::{
    AgentCall, AgentReply, AgentRequest, DEFAULT_EXEC_TIMEOUT_SECS, ExecReply,
    MAX_EXEC_TIMEOUT_SECS, MAX_FILE_BYTES, MIN_EXEC_TIMEOUT_SECS, PROTOCOL_VERSION,
};
use super::typst::{canonical, filesystem_intent};
use crate::permissions::{PermissionResourceAccess, PermissionResourceKind, PermissionRisk};
use crate::shell_environment::LocalShell;
use crate::tool_output::shell_output_label;
use crate::tools::registry::{
    BoxFuture, ExecFuture, HeaderFuture, HeaderResult, ParseError, PermissionIntent,
    PermissionScopes, Tool, ToolEffect, ToolError, ToolExecResult, ToolFailure, ToolInvocation,
};
use crate::tools::schema::{ParamKind, ParamSchema, Property, to_json_schema, validate};
use crate::tools::shell_result::shell_result;
use crate::tools::{DescriptionContext, ToolAudience, ToolContext, resolve_path};
use crate::types::{TextOutput, ToolOutput};

pub const NAME: &str = "computer";
pub const DESCRIPTION: &str = "Create, run and control the Linux computers of `caudra serve` through the `computer` module in the code tool: `await computer.exec(name, command)`, then `read`, `write`, `terminal` and the rest. See `help(\"computer\")` in a snippet. Creating, starting, stopping, removing and uploading ask the user every time, unless Caudra runs with `--yolo`.";
pub const UNAVAILABLE: &str = "computer is unavailable: it needs a `caudra serve` with computers running for this state directory";
const ACTION_FIELD: &str = "action";
const TERMINAL_FIELD: &str = "terminal";
const EXEC_ACTION: &str = "exec";
const UPLOAD_ACTION: &str = "upload";
const DOWNLOAD_ACTION: &str = "download";
const UNREADABLE_ANSWER: &str = "the server's answer could not be read";
const TOO_LARGE: &str = "is larger than the 16 MiB a computer moves at once";
const NOT_A_FILE: &str = "is not a regular file";
const MOVED: &str = "changed after it was approved: a link or another file took its place";
const GUEST_WORKDIR: &str = "~";
const MILLIS_PER_SECOND: u64 = 1_000;
const DOWNLOAD_PREFIX: &str = ".caudra-download-";
/// What a file a download creates may be, before the umask.
#[cfg(unix)]
const NEW_FILE_MODE: u32 = 0o666;
const DEFAULT_SETTING: &str = "default";
const ACTIONS: &[&str] = &[
    "images", "list", "create", "get", "start", "stop", "remove", "exec", "read", "write",
    "upload", "download", "terminal", "send", "screen", "since", "resize", "close",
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
    description: "For exec, seconds before the command is stopped, from 1 to 600: 120 by default.",
};
static PATH_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "A file path in the computer.",
};
static OFFSET_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::Integer,
    description: "For read, the byte to start at.",
};
static LENGTH_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::Integer,
    description: "For read, the bytes to read: 256 KiB by default, at most 1 MiB.",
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
    ("offset", &OFFSET_PARAM, false, &[]),
    ("length", &LENGTH_PARAM, false, &[]),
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
                exec_timeout_secs(exec.timeout_sec)?;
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

fn exec_timeout_secs(timeout_sec: Option<u64>) -> Result<u64, ParseError> {
    match timeout_sec.unwrap_or(DEFAULT_EXEC_TIMEOUT_SECS) {
        secs @ MIN_EXEC_TIMEOUT_SECS..=MAX_EXEC_TIMEOUT_SECS => Ok(secs),
        secs => Err(ParseError::custom(format!(
            "timeout_sec must be from {MIN_EXEC_TIMEOUT_SECS} to {MAX_EXEC_TIMEOUT_SECS} seconds, not {secs}"
        ))),
    }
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

    fn output_label(&self) -> Option<String> {
        match &self.request {
            Request::Exec { exec, .. } => Some(shell_output_label(&exec.command)),
            _ => None,
        }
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
                        written = transfer
                            .resolved
                            .get()
                            .map(|path| path.display().to_string());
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
        AgentRequest::Create { .. }
        | AgentRequest::Start { .. }
        | AgentRequest::Stop { .. }
        | AgentRequest::Remove { .. } => Some(PermissionScopes::force_prompt(lifecycle(request))),
        AgentRequest::Write { name, path, .. } => {
            Some(PermissionScopes::single(format!("{name}:{path}")))
        }
        AgentRequest::Terminal { name, .. } => Some(PermissionScopes::single(name.clone())),
        AgentRequest::Send { keys, .. } => Some(PermissionScopes::single(keys.clone())),
        AgentRequest::Resize { terminal, .. } | AgentRequest::Close { terminal } => {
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

/// The line a lifecycle prompt shows: the action and the computer, and for a create what it
/// will be given.
fn lifecycle(request: &AgentRequest) -> String {
    let action = action(request);
    match request {
        AgentRequest::Create {
            name,
            image,
            cpus,
            memory_mib,
            disk_gib,
            network,
        } => {
            let setting = |value: Option<String>| value.unwrap_or_else(|| DEFAULT_SETTING.into());
            let network = network
                .and_then(|network| serde_json::to_value(network).ok())
                .and_then(|network| network.as_str().map(str::to_owned));
            format!(
                "{action} {name} · image {image} · CPUs {} · memory {} · disk {} · network {}",
                setting(cpus.map(|cpus| cpus.to_string())),
                setting(memory_mib.map(|mib| format!("{mib} MiB"))),
                setting(disk_gib.map(|gib| format!("{gib} GiB"))),
                setting(network),
            )
        }
        _ => format!("{action} {}", request.computer().unwrap_or_default()),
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

/// Runs a command and answers as the shell tool does, through the same capture, filter,
/// redaction and result: the server rendered each stream as the shell tool renders its own. The
/// snippet's deadline bounds the command's timeout.
async fn run(ctx: &ToolContext, exec: Exec, analysis: &ShellCommandAnalysis) -> ToolExecResult {
    let redactor = LocalShell::capture(&ctx.config.shell_env, ctx.secrets.as_ref()).redactor;
    let asked = exec_timeout_secs(exec.timeout_sec).unwrap_or(DEFAULT_EXEC_TIMEOUT_SECS);
    let timeout_secs = match ctx.deadline.remaining() {
        Ok(Some(remaining)) => asked.min(remaining.as_secs().max(MIN_EXEC_TIMEOUT_SECS)),
        Ok(None) => asked,
        Err(message) => return ToolExecResult::failed(ToolFailure::Timeout, message),
    };
    let relative_workdir = exec.cwd.clone().unwrap_or_else(|| GUEST_WORKDIR.to_owned());
    let request = AgentRequest::Exec {
        name: exec.name,
        command: exec.command,
        cwd: exec.cwd,
        env: exec.env,
        timeout_sec: Some(timeout_secs),
    };
    let reply = match ask(ctx, request).await.and_then(|answer| {
        serde_json::from_value::<ExecReply>(answer).map_err(|_| UNREADABLE_ANSWER.to_owned())
    }) {
        Ok(reply) => reply,
        Err(message) => return ToolExecResult::failed(ToolFailure::Other, message),
    };
    let execution = execution(
        reply,
        OutputFilter::for_command(analysis, ctx.config.shell_output_filter),
        relative_workdir,
        timeout_secs.saturating_mul(MILLIS_PER_SECOND),
    );
    if let Some(hosted) = &ctx.hosted {
        hosted.offer(json!({
            "exit_code": execution.output.exit_code,
            "timed_out": execution.output.timed_out,
            "output": redactor.owned(execution.model_text.clone()),
            "output_id": Value::Null,
        }));
    }
    shell_result(execution, &redactor)
}

/// `reply` as the shell tool's own run of the command would have ended.
fn execution(
    reply: ExecReply,
    filter: OutputFilter,
    relative_workdir: String,
    timeout_ms: u64,
) -> ShellExecution {
    let captured =
        OutputCapture::from_rendered(reply.stdout, reply.stderr).finish(reply.exit_code, filter);
    ShellExecution {
        output: RanOutput {
            version: RanOutput::VERSION,
            kind: RanOutput::KIND,
            relative_workdir,
            timeout_ms,
            duration_ms: reply.duration_ms,
            exit_code: reply.exit_code,
            signal: None,
            timed_out: reply.timed_out,
            output_limit_exceeded: reply.output_limit_exceeded,
            final_sequence: reply.chunks,
            stdout_utf8_bytes: reply.stdout_utf8_bytes,
            stderr_utf8_bytes: reply.stderr_utf8_bytes,
            stdout: captured.stdout,
            stderr: captured.stderr,
            stdout_capture_truncated: captured.stdout_capture_truncated,
            stderr_capture_truncated: captured.stderr_capture_truncated,
            stdout_preview_truncated: captured.stdout_preview_truncated,
            stderr_preview_truncated: captured.stderr_preview_truncated,
            stdout_redraws_collapsed: captured.stdout_redraws_collapsed,
            stderr_redraws_collapsed: captured.stderr_redraws_collapsed,
        },
        model_text: captured.model_text,
        filter: captured.filter,
    }
}

/// Reads the project file `transfer` names, and has the server write it into the computer.
async fn upload(ctx: &ToolContext, transfer: Transfer) -> Result<Value, String> {
    let local = transfer
        .local(ctx)
        .await
        .map_err(|error| error.message)?
        .to_owned();
    let bytes = smol::unblock(move || read_approved(&local)).await?;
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

/// The regular file at `path`, the one the user approved: refused when a link, a directory or a
/// device is there now, when another file took its place, or when it holds more than
/// [`MAX_FILE_BYTES`].
fn read_approved(path: &Path) -> Result<Vec<u8>, String> {
    let failed = |error: io::Error| format!("{}: {error}", path.display());
    let file = open_unfollowed(path).map_err(failed)?;
    let opened = file.metadata().map_err(failed)?;
    if !opened.is_file() {
        return Err(format!("{} {NOT_A_FILE}", path.display()));
    }
    if !unmoved(path) || !same_file(path, &opened).map_err(failed)? {
        return Err(format!("{} {MOVED}", path.display()));
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(failed)?;
    match bytes.len() > MAX_FILE_BYTES {
        true => Err(format!("{} {TOO_LARGE}", path.display())),
        false => Ok(bytes),
    }
}

/// Opens `path` to read without following a link at its end, and without waiting on a pipe.
#[cfg(unix)]
fn open_unfollowed(path: &Path) -> io::Result<File> {
    File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
}

#[cfg(not(unix))]
fn open_unfollowed(path: &Path) -> io::Result<File> {
    match fs::symlink_metadata(path)?.file_type().is_symlink() {
        true => Err(io::Error::new(io::ErrorKind::InvalidInput, MOVED)),
        false => File::open(path),
    }
}

/// Whether `path` still resolves to itself, through no link on the way.
fn unmoved(path: &Path) -> bool {
    incremental_canonicalize(path).as_deref() == Some(path)
}

#[cfg(unix)]
fn same_file(path: &Path, opened: &Metadata) -> io::Result<bool> {
    let now = fs::metadata(path)?;
    Ok(now.dev() == opened.dev() && now.ino() == opened.ino())
}

#[cfg(not(unix))]
fn same_file(path: &Path, opened: &Metadata) -> io::Result<bool> {
    let now = fs::metadata(path)?;
    Ok(now.len() == opened.len() && now.modified().ok() == opened.modified().ok())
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
    smol::unblock(move || write_approved(&path, &bytes))
        .await
        .map_err(|error| format!("{}: {error}", local.display()))?;
    Ok(json!({ "path": local, "bytes": size }))
}

/// Writes `bytes` to the approved `path` whole or not at all: into a file beside it, renamed over
/// it, so a link at `path` is replaced rather than followed. Refused when a link now leads the
/// way to `path`.
fn write_approved(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, NOT_A_FILE))?;
    fs::create_dir_all(parent)?;
    let mut builder = Builder::new();
    builder.prefix(DOWNLOAD_PREFIX);
    #[cfg(unix)]
    builder.permissions(fs::Permissions::from_mode(NEW_FILE_MODE));
    if let Ok(existing) = fs::symlink_metadata(path)
        && existing.is_file()
    {
        builder.permissions(existing.permissions());
    }
    let mut staged = builder.tempfile_in(parent)?;
    if !unmoved(parent) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, MOVED));
    }
    staged.write_all(bytes)?;
    staged.as_file().sync_data()?;
    staged.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod testing {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex, PoisonError};

    use async_lock::{Mutex as TurnLock, MutexGuard};

    use super::wire::{AgentCall, AgentReply};
    use super::{Answer, ComputerReach, REACH, install};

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

    /// A test's turn at the slot, which takes its reach out again when it ends.
    pub(crate) struct Turn {
        _held: MutexGuard<'static, ()>,
    }

    impl Drop for Turn {
        fn drop(&mut self) {
            *REACH.write().unwrap_or_else(PoisonError::into_inner) = None;
        }
    }

    pub(crate) fn installed(
        reason: Option<&'static str>,
        replies: Vec<AgentReply>,
    ) -> (Arc<Fake>, Turn) {
        let turn = Turn {
            _held: SLOT.lock_blocking(),
        };
        let fake = Arc::new(Fake {
            reason,
            replies: Mutex::new(replies.into()),
            calls: Mutex::default(),
        });
        install(Arc::clone(&fake) as Arc<dyn ComputerReach>);
        (fake, turn)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::os::unix::net::UnixListener;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use serde_json::{Value, json};
    use tempfile::TempDir;
    use test_case::test_case;
    use workcell_shell::{OutputCapture, RenderedStream, ShellStream};

    use super::testing::installed;
    use super::wire::{AgentReply, AgentRequest, ExecReply, MAX_FILE_BYTES};
    use super::{
        ComputerTool, EXEC_ACTION, MOVED, NAME, NOT_A_FILE, TOO_LARGE, read_approved, unavailable,
        write_approved,
    };
    use crate::AgentMode;
    use crate::code::hosted::HostedCall;
    use crate::permissions::PermissionRisk;
    use crate::tool_output::shell_output_label;
    use crate::tools::registry::{Tool, ToolEffect, ToolExecResult, ToolFailure};
    use crate::tools::test_support::stub_ctx;
    use crate::tools::{Deadline, ToolContext};
    use crate::types::ToolOutput;

    const NO_SERVER: &str = "no server runs";
    const BOX: &str = "box";
    const CARGO_BUILD: &str = "cargo build";
    const PIPED_BUILD: &str = "cargo build 2>&1 | tail";
    const CARGO_OK: &str = "cargo: ok";
    const CARGO_FILTERED: &str = "[filtered: cargo-build]";
    const FILTERED_NOTICE: &str = "[filtered:";
    const CALLED_AS: &str = "computer.exec";
    const CRATES: usize = 40;
    const BUILD_FAILED: i32 = 101;
    const COMPILE_ERROR: &str = "error[E0308]: mismatched types\n";
    const PARTIAL: &str = "partial\n";
    const SNIPPET_SECS_LEFT: u64 = 30;
    const NOTES: &str = "notes.txt";
    const ELSEWHERE: &str = "elsewhere.txt";
    const APPROVED_TEXT: &str = "approved";
    const OTHER_TEXT: &str = "not approved";
    const DOWNLOADED: &[u8] = b"from the computer";

    /// What `cargo build` writes to stderr for a clean build of a project with many dependencies.
    fn clean_build() -> String {
        let mut stderr: String = (0..CRATES)
            .map(|crate_index| {
                format!("   Compiling dependency-{crate_index} v1.0.{crate_index}\n")
            })
            .collect();
        stderr.push_str("    Finished dev [unoptimized + debuginfo] target(s) in 4.20s\n");
        stderr
    }

    /// `stderr` rendered as the server renders a stream.
    fn rendered(stderr: &str) -> (RenderedStream, RenderedStream) {
        let mut capture = OutputCapture::default();
        capture.push(ShellStream::Stderr, stderr);
        capture.into_rendered()
    }

    fn reply(stderr: &str, exit_code: Option<i32>) -> ExecReply {
        let (stdout, rendered_stderr) = rendered(stderr);
        ExecReply {
            stdout,
            stderr: rendered_stderr,
            stderr_utf8_bytes: stderr.len() as u64,
            exit_code,
            ..ExecReply::default()
        }
    }

    fn served_ctx() -> ToolContext {
        let ctx = stub_ctx(&AgentMode::Build);
        super::super::register(&ctx.registry).unwrap();
        ctx
    }

    /// Runs `input` inside a `code` call of `computer.exec`, against a server that answers `reply`:
    /// the result, what the snippet was offered, and what the server was asked.
    fn exec(
        input: Value,
        reply: ExecReply,
        prepare: impl FnOnce(&mut ToolContext),
    ) -> (ToolExecResult, Value, AgentRequest) {
        let mut ctx = served_ctx();
        ctx.hosted = Some(HostedCall::new(NAME, CALLED_AS.to_owned()));
        prepare(&mut ctx);
        let (fake, _turn) = installed(None, vec![AgentReply::Ok(json!(reply))]);
        let result = smol::block_on(ComputerTool.parse(&input).unwrap().execute(&ctx));
        let offered = ctx.hosted.as_ref().unwrap().take().unwrap();
        let asked = fake.calls.lock().unwrap().remove(0).request;
        (result, offered, asked)
    }

    fn exec_of(command: &str) -> Value {
        json!({"action": EXEC_ACTION, "name": BOX, "command": command})
    }

    fn filtering(enabled: bool) -> impl FnOnce(&mut ToolContext) {
        move |ctx| ctx.config.shell_output_filter = enabled
    }

    #[test_case(Some(NO_SERVER), Some(NO_SERVER) ; "no_server_reachable")]
    #[test_case(None, None ; "server_reachable_with_computers")]
    fn the_module_answers_only_with_a_server_reachable(
        reach_says: Option<&'static str>,
        expected: Option<&str>,
    ) {
        let (_fake, _turn) = installed(reach_says, Vec::new());

        assert_eq!(unavailable().as_deref(), expected);
    }

    #[test]
    fn a_finished_turn_takes_its_reach_out() {
        drop(installed(None, Vec::new()));

        assert_eq!(unavailable().as_deref(), Some(super::UNAVAILABLE));
    }

    #[test]
    fn exec_output_reaches_the_model_filtered_as_the_shell_filters_it() {
        let (result, offered, _) = exec(
            exec_of(CARGO_BUILD),
            reply(&clean_build(), Some(0)),
            filtering(true),
        );

        let output = offered["output"].as_str().unwrap();
        assert!(output.starts_with(CARGO_OK), "{output}");
        assert!(output.contains(CARGO_FILTERED), "{output}");
        assert_eq!(
            result.model_output.as_deref(),
            Some(format!("{output}\n\n[shell status: exit code 0]").as_str())
        );
        assert!(!result.is_error);
        assert_eq!(offered["exit_code"], 0);
        assert_eq!(offered["output_id"], Value::Null);
        let Ok(ToolOutput::Shell(card)) = result.output else {
            panic!("a shell card");
        };
        assert_eq!(card.stderr, clean_build());
        assert_eq!(card.filter.unwrap().stages, ["cargo-build"]);
    }

    #[test_case(PIPED_BUILD, true ; "a_pipeline_gets_no_rule")]
    #[test_case(CARGO_BUILD, false ; "the_filter_turned_off")]
    fn exec_output_stays_raw(command: &str, enabled: bool) {
        let (_, offered, _) = exec(
            exec_of(command),
            reply(&clean_build(), Some(0)),
            filtering(enabled),
        );

        let output = offered["output"].as_str().unwrap();
        assert!(output.contains(&clean_build()), "{output}");
        assert!(!output.contains(FILTERED_NOTICE), "{output}");
    }

    #[test]
    fn a_failing_command_answers_with_its_exit_code_and_fails_as_the_shell_does() {
        let (result, offered, _) = exec(
            exec_of(CARGO_BUILD),
            reply(COMPILE_ERROR, Some(BUILD_FAILED)),
            filtering(true),
        );

        assert!(result.is_error);
        assert_eq!(result.failure, None);
        assert_eq!(offered["exit_code"], BUILD_FAILED);
    }

    #[test]
    fn a_command_out_of_time_fails_as_a_timeout() {
        let reply = ExecReply {
            timed_out: true,
            ..reply(PARTIAL, None)
        };

        let (result, _, _) = exec(exec_of(CARGO_BUILD), reply, filtering(true));

        assert_eq!(result.failure, Some(ToolFailure::Timeout));
        assert!(result.model_output.unwrap().contains(PARTIAL));
    }

    #[test]
    fn the_snippets_deadline_bounds_the_commands_timeout() {
        let input =
            json!({"action": EXEC_ACTION, "name": BOX, "command": CARGO_BUILD, "timeout_sec": 600});

        let (result, _, asked) = exec(input, reply(PARTIAL, Some(0)), |ctx| {
            ctx.deadline = Deadline::after(Duration::from_secs(SNIPPET_SECS_LEFT));
        });

        let AgentRequest::Exec {
            timeout_sec: Some(secs),
            ..
        } = asked
        else {
            panic!("an exec with a timeout");
        };
        assert!(secs < SNIPPET_SECS_LEFT, "{secs}");
        let Ok(ToolOutput::Shell(card)) = result.output else {
            panic!("a shell card");
        };
        assert_eq!(card.timeout_ms, secs * 1_000);
    }

    #[test_case(0 ; "zero")]
    #[test_case(601 ; "past_the_most")]
    fn a_timeout_out_of_range_is_refused(timeout_sec: u64) {
        let input = json!({"action": EXEC_ACTION, "name": BOX, "command": CARGO_BUILD, "timeout_sec": timeout_sec});

        let Err(error) = ComputerTool.parse(&input) else {
            panic!("refused");
        };
        assert!(error.to_string().contains("from 1 to 600"), "{error}");
    }

    #[test]
    fn an_execs_saved_output_is_named_as_the_shells() {
        let call = ComputerTool.parse(&exec_of(CARGO_BUILD)).unwrap();

        assert_eq!(call.output_label(), Some(shell_output_label(CARGO_BUILD)));
    }

    #[test_case(json!({"action": "create", "name": BOX, "image": "ubuntu"}), true ; "create")]
    #[test_case(json!({"action": "start", "name": BOX}), true ; "start")]
    #[test_case(json!({"action": "stop", "name": BOX}), true ; "stop")]
    #[test_case(json!({"action": "remove", "name": BOX}), true ; "remove")]
    #[test_case(json!({"action": "exec", "name": BOX, "command": "ls"}), false ; "exec")]
    #[test_case(json!({"action": "send", "terminal": 3, "keys": "ls\r"}), false ; "send")]
    #[test_case(json!({"action": "close", "terminal": 3}), false ; "close")]
    fn lifecycle_calls_ask_every_time(input: Value, forced: bool) {
        let call = ComputerTool.parse(&input).unwrap();
        let ctx = stub_ctx(&AgentMode::Build);

        let scopes = smol::block_on(call.permission_scopes(&ctx)).unwrap();

        assert_eq!(scopes.force_prompt, forced);
    }

    #[test_case(json!({"action": "create", "name": BOX, "image": "ubuntu", "cpus": 2, "memory_mib": 4096, "network": "none"}),
        "create box · image ubuntu · CPUs 2 · memory 4096 MiB · disk default · network none" ; "create_with_settings")]
    #[test_case(json!({"action": "stop", "name": BOX}), "stop box" ; "stop")]
    fn a_lifecycle_prompt_names_what_it_does(input: Value, expected: &str) {
        let call = ComputerTool.parse(&input).unwrap();
        let ctx = stub_ctx(&AgentMode::Build);

        let scopes = smol::block_on(call.permission_scopes(&ctx)).unwrap();

        assert_eq!(scopes.scopes, [expected]);
    }

    #[test_case(json!({"action": "list"}) ; "list")]
    #[test_case(json!({"action": "read", "name": BOX, "path": "/etc/hostname", "offset": 10, "length": 20}) ; "read")]
    #[test_case(json!({"action": "since", "terminal": 3}) ; "since")]
    #[test_case(json!({"action": "screen", "terminal": 3}) ; "screen")]
    fn reads_are_read_only(input: Value) {
        let call = ComputerTool.parse(&input).unwrap();

        assert_eq!(call.call_effect(ToolEffect::Mutating), ToolEffect::ReadOnly);
    }

    #[test]
    fn an_upload_always_asks_to_read_the_file() {
        let temp = TempDir::new().unwrap();
        let file = temp.path().canonicalize().unwrap().join(NOTES);
        fs::write(&file, APPROVED_TEXT).unwrap();
        let ctx = stub_ctx(&AgentMode::Build);
        let call = ComputerTool
            .parse(
                &json!({"action": "upload", "name": BOX, "local": file, "path": "/tmp/notes.txt"}),
            )
            .unwrap();

        let intent = smol::block_on(call.preflight(&ctx)).unwrap().unwrap();

        assert!(intent.scopes.force_prompt);
        assert_eq!(intent.risk, PermissionRisk::High);
        assert_eq!(call.read_targets(&ctx), [file]);
    }

    /// A directory with the approved file in it, and another file elsewhere.
    struct Files {
        _temp: TempDir,
        root: PathBuf,
    }

    impl Files {
        fn new() -> Self {
            let temp = TempDir::new().unwrap();
            let root = temp.path().canonicalize().unwrap();
            fs::create_dir(root.join(BOX)).unwrap();
            fs::write(root.join(BOX).join(NOTES), APPROVED_TEXT).unwrap();
            fs::write(root.join(ELSEWHERE), OTHER_TEXT).unwrap();
            Self { _temp: temp, root }
        }

        fn approved(&self) -> PathBuf {
            self.root.join(BOX).join(NOTES)
        }

        fn elsewhere(&self) -> PathBuf {
            self.root.join(ELSEWHERE)
        }

        /// Puts a link to a directory holding another file where the approved file's directory was.
        fn swap_directory(&self) -> PathBuf {
            let other = self.root.join("other");
            fs::create_dir(&other).unwrap();
            fs::write(other.join(NOTES), OTHER_TEXT).unwrap();
            fs::remove_dir_all(self.root.join(BOX)).unwrap();
            symlink(&other, self.root.join(BOX)).unwrap();
            other
        }
    }

    #[test]
    fn an_upload_reads_the_approved_file() {
        let files = Files::new();

        assert_eq!(
            read_approved(&files.approved()).unwrap(),
            APPROVED_TEXT.as_bytes()
        );
    }

    #[test]
    fn an_upload_refuses_a_link_swapped_in() {
        let files = Files::new();
        fs::remove_file(files.approved()).unwrap();
        symlink(files.elsewhere(), files.approved()).unwrap();

        assert!(read_approved(&files.approved()).is_err());
    }

    #[test]
    fn an_upload_refuses_a_directory_swapped_for_a_link() {
        let files = Files::new();
        files.swap_directory();

        let error = read_approved(&files.approved()).unwrap_err();

        assert!(error.ends_with(MOVED), "{error}");
    }

    #[test]
    fn an_upload_refuses_a_directory() {
        let files = Files::new();
        let directory = files.root.join(BOX);

        let error = read_approved(&directory).unwrap_err();

        assert!(error.ends_with(NOT_A_FILE), "{error}");
    }

    #[test]
    fn an_upload_refuses_a_socket() {
        let files = Files::new();
        let socket = files.root.join("socket");
        let _listener = UnixListener::bind(&socket).unwrap();

        assert!(read_approved(&socket).is_err());
    }

    #[test]
    fn an_upload_refuses_a_file_past_the_limit() {
        let files = Files::new();
        fs::File::options()
            .write(true)
            .open(files.approved())
            .unwrap()
            .set_len(MAX_FILE_BYTES as u64 + 1)
            .unwrap();

        let error = read_approved(&files.approved()).unwrap_err();

        assert!(error.ends_with(TOO_LARGE), "{error}");
    }

    fn read(path: &Path) -> Vec<u8> {
        fs::read(path).unwrap()
    }

    #[test]
    fn a_download_replaces_a_link_rather_than_following_it() {
        let files = Files::new();
        fs::remove_file(files.approved()).unwrap();
        symlink(files.elsewhere(), files.approved()).unwrap();

        write_approved(&files.approved(), DOWNLOADED).unwrap();

        assert!(fs::symlink_metadata(files.approved()).unwrap().is_file());
        assert_eq!(read(&files.approved()), DOWNLOADED);
        assert_eq!(read(&files.elsewhere()), OTHER_TEXT.as_bytes());
    }

    #[test]
    fn a_download_refuses_a_directory_swapped_for_a_link() {
        let files = Files::new();
        let other = files.swap_directory();

        let error = write_approved(&files.approved(), DOWNLOADED).unwrap_err();

        assert_eq!(error.to_string(), MOVED);
        assert_eq!(read(&other.join(NOTES)), OTHER_TEXT.as_bytes());
        assert_eq!(fs::read_dir(&other).unwrap().count(), 1);
    }

    #[test_case(json!({"action": "upload", "name": BOX, "path": "/tmp/x"}) ; "upload_without_a_local_file")]
    #[test_case(json!({"action": "exec", "name": BOX}) ; "exec_without_a_command")]
    #[test_case(json!({"action": "send", "keys": "ls"}) ; "send_without_a_terminal")]
    #[test_case(json!({"action": "close"}) ; "close_without_a_terminal")]
    #[test_case(json!({"action": "get", "name": BOX, "command": "ls"}) ; "a_field_of_another_action")]
    fn malformed_calls_are_refused(input: Value) {
        assert!(ComputerTool.parse(&input).is_err());
    }
}
