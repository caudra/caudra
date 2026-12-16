//! The calls a session's `computer` module sends over the command line's secret, each answered
//! with an [`AgentReply`], a refusal as much as a result.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Extension, Json, Router};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use caudra_agent::tools::native::computer::wire::{
    AGENT_PATH, AgentCall, AgentReply, AgentRequest, DEFAULT_EXEC_TIMEOUT_SECS, DEFAULT_READ_BYTES,
    DescribeReply, ExecReply, MAX_EXEC_TIMEOUT_SECS, MAX_FILE_BYTES, MAX_READ_BYTES,
    MAX_SINCE_BYTES, MIN_EXEC_TIMEOUT_SECS, PROTOCOL_VERSION, ReadReply, SinceReply,
};
use caudra_computer::backend::{
    BackendError, Command, ExecEvent, ExecRun, ExecSpec, FileRead, ProcessSpec,
};
use caudra_computer::catalog::Catalog;
use caudra_computer::registry::{AGENT_CREATOR, Computers, CreateRequest, RegistryError};
use caudra_storage::id::ComputerId;
use http::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::runtime::Handle;
use tokio::sync::oneshot;
use tokio::time::{self, Instant};
use workcell_output_filter::{
    collapse_progress_lines, decode_utf8_prefix, incomplete_escape_start,
};
use workcell_shell::{OUTPUT_LIMIT_BYTES, OutputCapture, ShellStream, StreamDecoder};

use super::{
    ComputerRefusal, ComputerService, ComputerView, created, plain, service, started, stopped,
    terminal_in,
};
use crate::lifetime::Lifetime;
use crate::node::NodeState;
use crate::terminal::{Inside, Printed, TerminalId, TerminalInfo};

/// How long past its own timeout a command's output is awaited before it counts as out of time.
const EXEC_GRACE: Duration = Duration::from_secs(5);
/// How long a caller waits for an answer: longer than the longest command.
pub(crate) const CALL_TIMEOUT: Duration = Duration::from_secs(MAX_EXEC_TIMEOUT_SECS + 60);
/// The largest call is an upload of the largest file in base64; the rest fits in the headroom.
const AGENT_BODY_LIMIT: usize = MAX_FILE_BYTES.div_ceil(3) * 4 + AGENT_CALL_HEADROOM;
const AGENT_CALL_HEADROOM: usize = 64 * 1024;
/// The most bytes a UTF-8 character continues for after its first.
const MAX_CONTINUATION_BYTES: usize = 3;
const NEWLINE: u8 = b'\n';
const TERMINAL_LOST: &str = "the terminal's start ended without an answer";
const EXEC_LOST: &str = "the command's start ended without an answer";
/// How long killing a command may take before the server gives up on it.
const KILL_BUDGET: Duration = Duration::from_secs(10);

/// The routes only the command line's secret opens. A session's agent sends the secret it read
/// from the server's record, as `caudra computer` does, so the server answers its calls as it
/// answers that command.
pub(crate) fn command_line_routes() -> Router<Arc<NodeState>> {
    Router::new().route(
        AGENT_PATH,
        post(agent).layer(DefaultBodyLimit::max(AGENT_BODY_LIMIT)),
    )
}

/// The part of an [`AgentCall`] every protocol version shares.
#[derive(Deserialize)]
struct Versioned {
    version: u32,
}

/// One call from a session. The body is read as its version first, so a caller on another
/// protocol hears which one this server speaks.
async fn agent(
    State(state): State<Arc<NodeState>>,
    Extension(lifetime): Extension<Lifetime>,
    body: Bytes,
) -> Response {
    let _hold = lifetime.hold(CALL_TIMEOUT);
    let call = match serde_json::from_slice::<Versioned>(&body) {
        Ok(Versioned { version }) if version != PROTOCOL_VERSION => {
            return Json(AgentReply::Error(format!(
                "this server speaks computer protocol {PROTOCOL_VERSION}, the caller {version}; run the same Caudra version in both"
            )))
            .into_response();
        }
        Ok(_) => serde_json::from_slice::<AgentCall>(&body),
        Err(error) => Err(error),
    };
    let call = match call {
        Ok(call) => call,
        Err(error) => {
            return ComputerRefusal::Request {
                status: StatusCode::UNPROCESSABLE_ENTITY,
                message: error.to_string(),
            }
            .into_response();
        }
    };
    Json(reply(&state, call).await).into_response()
}

pub(crate) async fn reply(state: &Arc<NodeState>, call: AgentCall) -> AgentReply {
    match answer(state, call).await {
        Ok(value) => AgentReply::Ok(value),
        Err(refusal) => {
            tracing::debug!(error = %refusal, "computer agent call refused");
            AgentReply::Error(refusal.to_string())
        }
    }
}

async fn answer(state: &Arc<NodeState>, call: AgentCall) -> Result<Value, ComputerRefusal> {
    let service = service(state)?;
    let expected = call
        .computer
        .as_deref()
        .map(str::parse::<ComputerId>)
        .transpose()
        .map_err(|error| ComputerRefusal::Request {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            message: error.to_string(),
        })?;
    if let (Some(expected), Some(terminal)) = (expected, call.request.terminal()) {
        unreplaced(state, terminal, expected)?;
    }
    let expecting = expected.as_ref();
    let session = call.session;
    Ok(match call.request {
        AgentRequest::Images => json!(Catalog::new(&service.config().images)?.images()),
        AgentRequest::List => {
            let listed = service.list().await?;
            json!(listed.iter().map(ComputerView::from).collect::<Vec<_>>())
        }
        AgentRequest::Create {
            name,
            image,
            cpus,
            memory_mib,
            disk_gib,
            network,
        } => {
            let request = CreateRequest {
                name,
                image,
                cpus,
                memory_mib,
                disk_gib,
                network,
                project: None,
                created_by: session.unwrap_or_else(|| AGENT_CREATOR.to_owned()),
            };
            json!(ComputerView::from(&created(service, request).await?))
        }
        AgentRequest::Get { name } => {
            let computer = service.computers().await?.get(&name).await?;
            if expected.is_some_and(|expected| computer.record.id != expected) {
                return Err(RegistryError::Replaced(name).into());
            }
            json!(ComputerView::from(&computer))
        }
        AgentRequest::Start { name } => {
            json!(ComputerView::from(&started(service, name, expected).await?))
        }
        AgentRequest::Stop { name } => {
            json!(ComputerView::from(&stopped(service, name, expected).await?))
        }
        AgentRequest::Remove { name, stop } => {
            let removing = name.clone();
            service
                .mutate(move |computers| async move {
                    Ok(computers.remove(&removing, stop, expected.as_ref()).await?)
                })
                .await?;
            json!({ "removed": name })
        }
        AgentRequest::Exec {
            name,
            command,
            cwd,
            env,
            timeout_sec,
        } => {
            let timeout = exec_timeout(timeout_sec)?;
            let computers = service.computers().await?;
            let spec = exec_spec(command, cwd, env, timeout);
            json!(exec(computers, name, spec, expected).await?)
        }
        AgentRequest::Read {
            name,
            path,
            offset,
            length,
        } => json!(read_page(service, &name, &path, offset, length, expecting).await?),
        AgentRequest::Write { name, path, text } => {
            write(service, &name, &path, text.as_bytes(), expecting).await?;
            json!({ "path": path, "bytes": text.len() })
        }
        AgentRequest::Upload { name, path, data } => {
            let bytes = STANDARD.decode(data)?;
            write(service, &name, &path, &bytes, expecting).await?;
            json!({ "path": path, "bytes": bytes.len() })
        }
        AgentRequest::Download { name, path } => {
            let bytes = read_whole(service, &name, &path, expecting).await?;
            json!({ "data": STANDARD.encode(&bytes), "bytes": bytes.len() })
        }
        AgentRequest::Terminal { name, terminal } => {
            let id = match terminal {
                Some(id) => TerminalId::from(id),
                None => {
                    delivered_terminal(state, name.clone(), expected, session)
                        .await?
                        .id
                }
            };
            let placed = state.terminals.placed(id)?;
            if let Some(asked) = terminal {
                attachable(service, &placed.computer, asked, &name).await?;
            }
            json!({ "terminal": id, "cols": placed.cols, "rows": placed.rows })
        }
        AgentRequest::Send { terminal, keys } => {
            let bytes = keys.len();
            state
                .terminals
                .type_keys(TerminalId::from(terminal), keys.into_bytes())
                .await?;
            json!({ "bytes": bytes })
        }
        AgentRequest::Screen { terminal } => {
            let shown = state.terminals.shown(TerminalId::from(terminal)).await?;
            json!({ "text": shown.text, "cols": shown.cols, "rows": shown.rows, "exited": shown.exited })
        }
        AgentRequest::Since { terminal, cursor } => {
            let printed =
                state
                    .terminals
                    .printed(TerminalId::from(terminal), cursor, MAX_SINCE_BYTES)?;
            json!(since(printed))
        }
        AgentRequest::Resize {
            terminal,
            cols,
            rows,
        } => {
            state
                .terminals
                .resize_in_computer(TerminalId::from(terminal), cols, rows)
                .await?;
            json!({ "cols": cols, "rows": rows })
        }
        AgentRequest::Close { terminal } => {
            let id = TerminalId::from(terminal);
            Arc::clone(&state.terminals).close_in_computer(id).await?;
            json!({ "closed": terminal })
        }
        AgentRequest::Describe { terminal } => {
            let id = TerminalId::from(terminal);
            let inside = state.terminals.placed(id)?.computer;
            let computer = service.computers().await?.get(&inside.name).await?;
            if computer.record.id != inside.id {
                return Err(RegistryError::Replaced(inside.name).into());
            }
            json!(DescribeReply {
                computer: json!(ComputerView::from(&computer)),
                opener: inside.opener,
            })
        }
    })
}

/// Refuses a call on `terminal` that the user approved in the computer `approved` when the
/// terminal runs in another: the one it opened in, which the terminal keeps the ID of.
fn unreplaced(
    state: &Arc<NodeState>,
    terminal: u64,
    approved: ComputerId,
) -> Result<(), ComputerRefusal> {
    let inside = state.terminals.placed(TerminalId::from(terminal))?.computer;
    match inside.id == approved {
        true => Ok(()),
        false => Err(RegistryError::Replaced(inside.name).into()),
    }
}

/// Refuses attaching to `terminal` under `computer`, a name or an ID, unless the computer that
/// answers to it now is the one the terminal runs in.
async fn attachable(
    service: &ComputerService,
    inside: &Inside,
    terminal: u64,
    computer: &str,
) -> Result<(), ComputerRefusal> {
    if computer
        .parse::<ComputerId>()
        .is_ok_and(|id| id == inside.id)
    {
        return Ok(());
    }
    if computer != inside.name {
        return Err(ComputerRefusal::OtherComputer {
            terminal,
            computer: inside.name.clone(),
        });
    }
    match service.computers().await?.get(computer).await?.record.id == inside.id {
        true => Ok(()),
        false => Err(RegistryError::Replaced(inside.name.clone()).into()),
    }
}

/// Opens a terminal in computer `name`, closing it again when the call that asked was dropped
/// before the terminal started, so no terminal runs that nobody holds.
async fn delivered_terminal(
    state: &Arc<NodeState>,
    name: String,
    expected: Option<ComputerId>,
    opener: Option<String>,
) -> Result<TerminalInfo, ComputerRefusal> {
    let (deliver, delivered) = oneshot::channel();
    let opening = Arc::clone(state);
    tokio::spawn(async move {
        let opened = terminal_in(Arc::clone(&opening), name, expected, opener).await;
        if let Err(Ok(undelivered)) = deliver.send(opened) {
            let terminals = Arc::clone(&opening.terminals);
            let id = undelivered.id;
            if let Err(error) = terminals.close_in_computer(id).await {
                tracing::warn!(%error, terminal = ?id, "an undelivered terminal stayed open");
            }
        }
    });
    delivered.await.map_err(|_| ComputerRefusal::Request {
        status: StatusCode::INTERNAL_SERVER_ERROR,
        message: TERMINAL_LOST.to_owned(),
    })?
}

/// The page of a UTF-8 file from `offset`: `length` bytes, run on to the end of a character the
/// page cuts, and from the start of the next character when `offset` falls inside one.
async fn read_page(
    service: &ComputerService,
    name: &str,
    path: &str,
    offset: Option<u64>,
    length: Option<usize>,
    expected: Option<&ComputerId>,
) -> Result<ReadReply, ComputerRefusal> {
    let offset = offset.unwrap_or_default();
    let length = length
        .unwrap_or(DEFAULT_READ_BYTES)
        .clamp(1, MAX_READ_BYTES);
    let read = FileRead {
        offset,
        length: length + 2 * MAX_CONTINUATION_BYTES,
        max_size: None,
    };
    let slice = service
        .computers()
        .await?
        .read_file(name, path, read, expected)
        .await?;
    let skipped = match offset {
        0 => 0,
        _ => continuations(&slice.bytes),
    };
    let body = &slice.bytes[skipped..];
    let end = length.min(body.len());
    let end = end + continuations(&body[end..]);
    let text =
        std::str::from_utf8(&body[..end]).map_err(|_| ComputerRefusal::NotText(path.to_owned()))?;
    let start = offset + skipped as u64;
    let next = start + end as u64;
    Ok(ReadReply {
        text: text.to_owned(),
        offset: start,
        next,
        eof: next >= slice.size,
    })
}

/// How many of the first bytes continue a character that started before them.
fn continuations(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .take(MAX_CONTINUATION_BYTES)
        .take_while(|byte| **byte & 0xC0 == 0x80)
        .count()
}

/// A whole file of at most [`MAX_FILE_BYTES`], refused when it grew past them after it was
/// measured.
async fn read_whole(
    service: &ComputerService,
    name: &str,
    path: &str,
    expected: Option<&ComputerId>,
) -> Result<Bytes, ComputerRefusal> {
    let read = FileRead {
        offset: 0,
        length: MAX_FILE_BYTES + 1,
        max_size: Some(MAX_FILE_BYTES as u64),
    };
    let bytes = service
        .computers()
        .await?
        .read_file(name, path, read, expected)
        .await?
        .bytes;
    bounded(path, bytes.len())?;
    Ok(bytes)
}

async fn write(
    service: &ComputerService,
    name: &str,
    path: &str,
    contents: &[u8],
    expected: Option<&ComputerId>,
) -> Result<(), ComputerRefusal> {
    bounded(path, contents.len())?;
    Ok(service
        .computers()
        .await?
        .write_file(name, path, contents, expected)
        .await?)
}

fn bounded(path: &str, bytes: usize) -> Result<(), ComputerRefusal> {
    match bytes > MAX_FILE_BYTES {
        true => Err(ComputerRefusal::TooLarge {
            path: path.to_owned(),
            bytes,
        }),
        false => Ok(()),
    }
}

fn exec_timeout(timeout_sec: Option<u64>) -> Result<Duration, ComputerRefusal> {
    match timeout_sec.unwrap_or(DEFAULT_EXEC_TIMEOUT_SECS) {
        secs @ MIN_EXEC_TIMEOUT_SECS..=MAX_EXEC_TIMEOUT_SECS => Ok(Duration::from_secs(secs)),
        secs => Err(ComputerRefusal::Timeout(secs)),
    }
}

/// Runs `command` with `sh -c` to its end, its timeout, or as much output as the shell tool lets
/// a command write, rendering each stream as the shell tool renders its own.
fn exec_spec(
    command: String,
    cwd: Option<String>,
    env: BTreeMap<String, String>,
    timeout: Duration,
) -> ExecSpec {
    ExecSpec {
        command: Command::Shell(command),
        process: ProcessSpec {
            cwd,
            env: env.into_iter().collect(),
            user: None,
        },
        timeout: Some(timeout),
    }
}

async fn exec(
    computers: Arc<Computers>,
    name: String,
    spec: ExecSpec,
    expected: Option<ComputerId>,
) -> Result<ExecReply, ComputerRefusal> {
    let timeout = spec.timeout.unwrap_or_default();
    let started = Instant::now();
    let mut run = Running(Some(started_run(computers, name, spec, expected).await?));
    let deadline = started + timeout + EXEC_GRACE;
    let mut capture = Capture::default();
    let mut exit_code = None;
    let (timed_out, output_limit_exceeded) = loop {
        match time::timeout_at(deadline, run.next()).await {
            Ok(Ok(Some(ExecEvent::Stdout(chunk)))) => {
                if !capture.push(ShellStream::Stdout, &chunk) {
                    break (false, true);
                }
            }
            Ok(Ok(Some(ExecEvent::Stderr(chunk)))) => {
                if !capture.push(ShellStream::Stderr, &chunk) {
                    break (false, true);
                }
            }
            Ok(Ok(Some(ExecEvent::Exited(code)))) => exit_code = Some(code),
            Ok(Ok(None)) => break (false, false),
            Ok(Err(BackendError::TimedOut(_))) | Err(_) => break (true, false),
            Ok(Err(error)) => return Err(RegistryError::Backend(error).into()),
        }
    };
    let killed = timed_out || output_limit_exceeded;
    match killed {
        true => run.kill().await,
        false => run.ended(),
    }
    Ok(capture.reply(Ended {
        exit_code: exit_code.filter(|_| !killed),
        timed_out,
        output_limit_exceeded,
        duration: started.elapsed(),
    }))
}

/// Starts the command in a task of its own, which kills it when the call that asked was dropped
/// before it heard of the command, so no command runs that nobody holds.
async fn started_run(
    computers: Arc<Computers>,
    name: String,
    spec: ExecSpec,
    expected: Option<ComputerId>,
) -> Result<Box<dyn ExecRun>, ComputerRefusal> {
    let (deliver, delivered) = oneshot::channel();
    tokio::spawn(async move {
        let run = computers.exec(&name, spec, expected.as_ref()).await;
        if let Err(Ok(undelivered)) = deliver.send(run) {
            terminate(undelivered).await;
        }
    });
    let run = delivered.await.map_err(|_| ComputerRefusal::Request {
        status: StatusCode::INTERNAL_SERVER_ERROR,
        message: EXEC_LOST.to_owned(),
    })?;
    Ok(run?)
}

/// A command the server killed unless it ended, so a call that is dropped or runs out of time
/// stops it. The kill runs in a task of its own, so dropping the call mid-kill keeps it going.
struct Running(Option<Box<dyn ExecRun>>);

impl Running {
    async fn next(&mut self) -> Result<Option<ExecEvent>, BackendError> {
        match &mut self.0 {
            Some(run) => run.next().await,
            None => Ok(None),
        }
    }

    fn ended(&mut self) {
        self.0 = None;
    }

    async fn kill(&mut self) {
        if let Some(run) = self.0.take()
            && let Err(error) = tokio::spawn(terminate(run)).await
        {
            tracing::warn!(%error, "a computer command's kill did not finish");
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(run) = self.0.take()
            && let Ok(runtime) = Handle::try_current()
        {
            runtime.spawn(terminate(run));
        }
    }
}

/// Kills `run`, giving up after [`KILL_BUDGET`] so a backend that never answers holds no task.
async fn terminate(mut run: Box<dyn ExecRun>) {
    match time::timeout(KILL_BUDGET, run.kill()).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::warn!(%error, "a computer command was not killed"),
        Err(_) => tracing::warn!(
            budget_secs = KILL_BUDGET.as_secs(),
            "a computer command's kill ran out of time"
        ),
    }
}

/// How a command ended.
struct Ended {
    exit_code: Option<i32>,
    timed_out: bool,
    output_limit_exceeded: bool,
    duration: Duration,
}

/// A command's output as the shell tool takes in a process's: each stream decoded as its pipe
/// would be and rendered as a terminal shows it, with every byte counted.
#[derive(Default)]
struct Capture {
    output: OutputCapture,
    stdout: StreamDecoder,
    stderr: StreamDecoder,
    stdout_utf8_bytes: u64,
    stderr_utf8_bytes: u64,
    raw_bytes: u64,
    chunks: u64,
}

impl Capture {
    /// Takes in `chunk`, and says whether the command may write on: both streams together stay
    /// within [`OUTPUT_LIMIT_BYTES`].
    fn push(&mut self, stream: ShellStream, chunk: &[u8]) -> bool {
        self.raw_bytes = self.raw_bytes.saturating_add(chunk.len() as u64);
        let mut text = String::new();
        self.decoder(stream).push(chunk, &mut text);
        self.render(stream, &text);
        self.raw_bytes <= OUTPUT_LIMIT_BYTES
    }

    fn decoder(&mut self, stream: ShellStream) -> &mut StreamDecoder {
        match stream {
            ShellStream::Stdout => &mut self.stdout,
            ShellStream::Stderr => &mut self.stderr,
        }
    }

    fn render(&mut self, stream: ShellStream, text: &str) {
        if text.is_empty() {
            return;
        }
        self.chunks += 1;
        let bytes = match stream {
            ShellStream::Stdout => &mut self.stdout_utf8_bytes,
            ShellStream::Stderr => &mut self.stderr_utf8_bytes,
        };
        *bytes = bytes.saturating_add(text.len() as u64);
        self.output.push(stream, text);
    }

    fn reply(mut self, ended: Ended) -> ExecReply {
        for stream in [ShellStream::Stdout, ShellStream::Stderr] {
            let mut text = String::new();
            self.decoder(stream).finish(&mut text);
            self.render(stream, &text);
        }
        let (stdout, stderr) = self.output.into_rendered();
        ExecReply {
            stdout,
            stderr,
            stdout_utf8_bytes: self.stdout_utf8_bytes,
            stderr_utf8_bytes: self.stderr_utf8_bytes,
            chunks: self.chunks,
            exit_code: ended.exit_code,
            timed_out: ended.timed_out,
            output_limit_exceeded: ended.output_limit_exceeded,
            duration_ms: u64::try_from(ended.duration.as_millis()).unwrap_or(u64::MAX),
        }
    }
}

/// Terminal output as text: without colours, cursor moves or controls, with progress frames
/// collapsed. A character or an escape sequence the end cuts short waits for the next call, until
/// the terminal exited, when nothing more can finish it. A window that starts after output the
/// terminal dropped starts at its first line.
fn since(printed: Printed) -> SinceReply {
    let Printed {
        bytes,
        from,
        exited,
        cut,
    } = printed;
    let skipped = match cut {
        true => bytes
            .iter()
            .position(|byte| *byte == NEWLINE)
            .map_or_else(|| continuations(&bytes), |newline| newline + 1),
        false => 0,
    };
    let bytes = &bytes[skipped..];
    let mut text = String::new();
    let mut consumed = 0;
    while consumed < bytes.len() {
        match decode_utf8_prefix(&bytes[consumed..], &mut text) {
            0 => break,
            decoded => consumed += decoded,
        }
    }
    if exited {
        text.push_str(&String::from_utf8_lossy(&bytes[consumed..]));
        consumed = bytes.len();
    } else if let Some(escape) = incomplete_escape_start(&text)
        && text[escape..].is_ascii()
    {
        consumed -= text.len() - escape;
        text.truncate(escape);
    }
    let (text, _) = collapse_progress_lines(&plain(&text));
    let from = from + skipped as u64;
    SinceReply {
        text,
        cursor: from + consumed as u64,
        from,
        exited,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::time::Duration;

    use axum::body::Bytes;
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use caudra_agent::tools::native::computer::wire::{
        AGENT_PATH, AgentCall, AgentReply, AgentRequest, DescribeReply, ExecReply, MAX_FILE_BYTES,
        MAX_KEYS_BYTES, PROTOCOL_VERSION, ReadReply, SinceReply,
    };
    use caudra_computer::backend::{BackendError, Command};
    use caudra_computer::fake::{CannedExec, FakeBackend, FakeFile};
    use caudra_computer::registry::{AGENT_CREATOR, RegistryError};
    use http::{Method, StatusCode};
    use serde_json::{Value, json};
    use test_case::test_case;
    use tokio::time::{self, Instant};
    use workcell_shell::{OUTPUT_LIMIT_BYTES, OutputCapture, ShellStream};

    use super::{Capture, ComputerRefusal, NEWLINE, since};
    use crate::terminal::{Printed, TerminalRefusal};
    use crate::test_server::{Reply, TestServer, self_path};

    const CURSOR: u64 = 100;
    const NAME: &str = "box";
    const OTHER_NAME: &str = "other";
    const IMAGE: &str = "docker.io/library/debian:stable";
    const SESSION: &str = "session-1";
    const COMMAND: &str = "cargo build";
    const HANGING: &str = "sleep infinity";
    const STDOUT: &str = "   Compiling app v0.1.0\n    Finished `dev` profile\n";
    const STDERR: &str = "warning: unused variable\n";
    const EXIT_CODE: i32 = 3;
    const FILE: &str = "/tmp/notes.txt";
    const DEVICE: &str = "/dev/zero";
    const TEXT: &str = "written by an agent\n";
    /// One character of each UTF-8 length: bytes 0, 1..3, 3..6, 6..10 and 10.
    const WIDE_TEXT: &str = "aé€😀z";
    const BINARY: &[u8] = &[0xFF, 0xFE, 0x00];
    const TYPED: &str = "typed by an agent";
    const NO_TERMINAL: u64 = 9_999;
    const COLS: u16 = 100;
    const ROWS: u16 = 30;
    const RUNNING: &str = "running";
    const PAST_THE_LONGEST: u64 = 601;
    /// Long enough for the fake terminal's echo, so one that never answers fails the test.
    const WAIT: Duration = Duration::from_secs(30);
    const POLL: Duration = Duration::from_millis(10);

    struct Rig {
        server: TestServer,
    }

    impl Rig {
        fn start() -> Self {
            Self {
                server: TestServer::start(),
            }
        }

        fn secret(&self) -> String {
            self.server.server.secret().expose().to_owned()
        }

        fn post(&self, body: &Value) -> Reply {
            let secret = self.secret();
            self.server
                .send_without_origin(Method::POST, &self_path(AGENT_PATH), |request| {
                    request.bearer_auth(secret).json(body)
                })
        }

        fn call_as(&self, session: Option<&str>, request: AgentRequest) -> Result<Value, String> {
            self.approved_in(session, None, request)
        }

        /// `request` from `session`, approved in the computer whose ID is `computer`.
        fn approved_in(
            &self,
            session: Option<&str>,
            computer: Option<&str>,
            request: AgentRequest,
        ) -> Result<Value, String> {
            let call = AgentCall {
                version: PROTOCOL_VERSION,
                session: session.map(str::to_owned),
                computer: computer.map(str::to_owned),
                request,
            };
            let reply = self.post(&json!(call));
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
            serde_json::from_str::<AgentReply>(&reply.body)
                .unwrap()
                .into()
        }

        fn call(&self, request: AgentRequest) -> Result<Value, String> {
            self.call_as(Some(SESSION), request)
        }

        fn backend(&self) -> &FakeBackend {
            self.server.server.computers().fake_backend().unwrap()
        }

        fn created(&self, name: &str) -> Value {
            self.call(create(name)).unwrap()
        }

        fn terminal(&self, name: &str) -> u64 {
            let opened = self
                .call(AgentRequest::Terminal {
                    name: name.to_owned(),
                    terminal: None,
                })
                .unwrap();
            opened["terminal"].as_u64().unwrap()
        }

        fn read(&self, offset: Option<u64>, length: Option<usize>) -> Result<ReadReply, String> {
            self.call(AgentRequest::Read {
                name: NAME.to_owned(),
                path: FILE.to_owned(),
                offset,
                length,
            })
            .map(|read| serde_json::from_value(read).unwrap())
        }

        fn download(&self, path: &str) -> Result<Value, String> {
            self.call(AgentRequest::Download {
                name: NAME.to_owned(),
                path: path.to_owned(),
            })
        }

        /// What the terminal printed once it shows `expected`, read with `since` from its start.
        fn printed_until(&self, terminal: u64, expected: &str) -> String {
            let started = Instant::now();
            let mut text = String::new();
            let mut cursor = None;
            while !text.contains(expected) && started.elapsed() < WAIT {
                let since = self.call(AgentRequest::Since { terminal, cursor }).unwrap();
                let since: SinceReply = serde_json::from_value(since).unwrap();
                text.push_str(&since.text);
                cursor = Some(since.cursor);
            }
            text
        }

        /// Waits up to [`WAIT`] for `done` to hold.
        fn until(&self, done: impl Fn() -> bool) -> bool {
            self.server.block_on(async {
                let started = Instant::now();
                while !done() && started.elapsed() < WAIT {
                    time::sleep(POLL).await;
                }
                done()
            })
        }
    }

    fn create(name: &str) -> AgentRequest {
        AgentRequest::Create {
            name: name.to_owned(),
            image: IMAGE.to_owned(),
            cpus: None,
            memory_mib: None,
            disk_gib: None,
            network: None,
        }
    }

    fn exec(command: &str, timeout_sec: Option<u64>) -> AgentRequest {
        AgentRequest::Exec {
            name: NAME.to_owned(),
            command: command.to_owned(),
            cwd: None,
            env: BTreeMap::new(),
            timeout_sec,
        }
    }

    #[test]
    fn a_computer_an_agent_creates_names_its_session() {
        let rig = Rig::start();

        let created = rig.created(NAME);
        let listed = rig.call(AgentRequest::List).unwrap();

        assert_eq!(created["name"], NAME);
        assert_eq!(created["state"], RUNNING);
        assert_eq!(created["created_by"], SESSION);
        assert_eq!(listed, json!([created]));
    }

    #[test]
    fn a_computer_created_outside_a_session_names_the_agent() {
        let rig = Rig::start();

        let created = rig.call_as(None, create(NAME)).unwrap();

        assert_eq!(created["created_by"], AGENT_CREATOR);
    }

    #[test]
    fn exec_answers_each_stream_rendered_as_the_shell_renders_it() {
        let rig = Rig::start();
        rig.created(NAME);
        rig.backend().on_exec(
            Command::Shell(COMMAND.to_owned()),
            CannedExec {
                stdout: STDOUT.as_bytes().to_vec(),
                stderr: STDERR.as_bytes().to_vec(),
                code: EXIT_CODE,
                hangs: false,
                chunk: None,
            },
        );

        let ran: ExecReply =
            serde_json::from_value(rig.call(exec(COMMAND, None)).unwrap()).unwrap();

        let mut capture = OutputCapture::default();
        capture.push(ShellStream::Stdout, STDOUT);
        capture.push(ShellStream::Stderr, STDERR);
        let (stdout, stderr) = capture.into_rendered();
        assert_eq!(
            ran,
            ExecReply {
                stdout,
                stderr,
                stdout_utf8_bytes: STDOUT.len() as u64,
                stderr_utf8_bytes: STDERR.len() as u64,
                chunks: 2,
                exit_code: Some(EXIT_CODE),
                duration_ms: ran.duration_ms,
                ..ExecReply::default()
            }
        );
    }

    #[test_case(0 ; "zero")]
    #[test_case(PAST_THE_LONGEST ; "past_the_longest")]
    fn an_exec_timeout_out_of_range_is_refused(timeout_sec: u64) {
        let rig = Rig::start();
        rig.created(NAME);

        let refused = rig.call(exec(COMMAND, Some(timeout_sec)));

        assert_eq!(
            refused,
            Err(ComputerRefusal::Timeout(timeout_sec).to_string())
        );
    }

    #[test]
    fn a_dropped_exec_call_kills_its_command() {
        let rig = Rig::start();
        rig.created(NAME);
        rig.backend().on_exec(
            Command::Shell(HANGING.to_owned()),
            CannedExec {
                hangs: true,
                ..CannedExec::default()
            },
        );
        let call = AgentCall {
            version: PROTOCOL_VERSION,
            session: Some(SESSION.to_owned()),
            computer: None,
            request: exec(HANGING, None),
        };
        let request = rig
            .server
            .request(Method::POST, &self_path(AGENT_PATH))
            .bearer_auth(rig.secret())
            .json(&call);

        let calling = rig
            .server
            .block_on(async { tokio::spawn(request.send()).abort_handle() });
        let started = rig.until(|| rig.backend().execs() == 1);
        calling.abort();
        let killed = rig.until(|| rig.backend().kills() == 1);

        assert!(started);
        assert!(killed);
    }

    #[test]
    fn a_written_file_reads_back_and_downloads() {
        let rig = Rig::start();
        rig.created(NAME);

        let written = rig.call(AgentRequest::Write {
            name: NAME.to_owned(),
            path: FILE.to_owned(),
            text: TEXT.to_owned(),
        });
        let read = rig.read(None, None);
        let downloaded = rig.download(FILE);

        assert_eq!(written, Ok(json!({ "path": FILE, "bytes": TEXT.len() })));
        assert_eq!(
            read,
            Ok(ReadReply {
                text: TEXT.to_owned(),
                offset: 0,
                next: TEXT.len() as u64,
                eof: true,
            })
        );
        assert_eq!(
            downloaded,
            Ok(json!({ "data": STANDARD.encode(TEXT), "bytes": TEXT.len() }))
        );
    }

    #[test_case(None, Some(2), "aé", 0, 3, false ; "a_page_runs_on_to_the_end_of_a_character")]
    #[test_case(Some(2), Some(3), "€", 3, 6, false ; "a_page_starts_at_the_next_character")]
    #[test_case(Some(6), None, "😀z", 6, 11, true ; "the_last_page")]
    fn a_file_reads_in_pages_of_whole_characters(
        offset: Option<u64>,
        length: Option<usize>,
        text: &str,
        starts: u64,
        next: u64,
        eof: bool,
    ) {
        let rig = Rig::start();
        rig.created(NAME);
        rig.backend()
            .put_file(NAME, FILE, FakeFile::Regular(Bytes::from(WIDE_TEXT)))
            .unwrap();

        let read = rig.read(offset, length);

        assert_eq!(
            read,
            Ok(ReadReply {
                text: text.to_owned(),
                offset: starts,
                next,
                eof,
            })
        );
    }

    #[test]
    fn a_file_that_is_not_text_is_refused_to_read_but_downloads() {
        let rig = Rig::start();
        rig.created(NAME);

        let uploaded = rig.call(AgentRequest::Upload {
            name: NAME.to_owned(),
            path: FILE.to_owned(),
            data: STANDARD.encode(BINARY),
        });
        let read = rig.read(None, None);
        let downloaded = rig.download(FILE);

        assert_eq!(uploaded, Ok(json!({ "path": FILE, "bytes": BINARY.len() })));
        assert_eq!(
            read,
            Err(ComputerRefusal::NotText(FILE.to_owned()).to_string())
        );
        assert_eq!(downloaded.unwrap()["data"], STANDARD.encode(BINARY));
    }

    #[test]
    fn a_special_file_is_refused_before_it_is_read() {
        let rig = Rig::start();
        rig.created(NAME);
        rig.backend()
            .put_file(NAME, DEVICE, FakeFile::Special)
            .unwrap();

        let downloaded = rig.download(DEVICE);

        assert_eq!(
            downloaded,
            Err(BackendError::NotAFile(DEVICE.to_owned()).to_string())
        );
    }

    #[test]
    fn a_download_past_the_limit_is_refused_before_it_is_read() {
        let rig = Rig::start();
        rig.created(NAME);
        let size = MAX_FILE_BYTES as u64 + 1;
        rig.backend()
            .put_file(NAME, FILE, FakeFile::Huge(size))
            .unwrap();

        let downloaded = rig.download(FILE);

        assert_eq!(
            downloaded,
            Err(BackendError::TooLarge {
                path: FILE.to_owned(),
                size,
                max: MAX_FILE_BYTES as u64,
            }
            .to_string())
        );
    }

    #[test]
    fn a_write_past_the_limit_is_refused() {
        let rig = Rig::start();
        rig.created(NAME);
        let text = "x".repeat(MAX_FILE_BYTES + 1);

        let refused = rig.call(AgentRequest::Write {
            name: NAME.to_owned(),
            path: FILE.to_owned(),
            text,
        });

        assert_eq!(
            refused,
            Err(ComputerRefusal::TooLarge {
                path: FILE.to_owned(),
                bytes: MAX_FILE_BYTES + 1
            }
            .to_string())
        );
    }

    #[test]
    fn a_terminal_shows_what_an_agent_types() {
        let rig = Rig::start();
        rig.created(NAME);
        let terminal = rig.terminal(NAME);

        let sent = rig.call(AgentRequest::Send {
            terminal,
            keys: TYPED.to_owned(),
        });
        let printed = rig.printed_until(terminal, TYPED);
        let screen = rig.call(AgentRequest::Screen { terminal }).unwrap();
        let attached = rig.call(AgentRequest::Terminal {
            name: NAME.to_owned(),
            terminal: Some(terminal),
        });

        assert_eq!(sent, Ok(json!({ "bytes": TYPED.len() })));
        assert!(printed.contains(TYPED), "{printed}");
        assert!(screen["text"].as_str().unwrap().contains(TYPED), "{screen}");
        assert_eq!(screen["exited"], false);
        assert_eq!(attached.unwrap()["terminal"], terminal);
    }

    #[test]
    fn a_terminal_resizes() {
        let rig = Rig::start();
        rig.created(NAME);
        let terminal = rig.terminal(NAME);

        let resized = rig.call(AgentRequest::Resize {
            terminal,
            cols: COLS,
            rows: ROWS,
        });
        let screen = rig.call(AgentRequest::Screen { terminal }).unwrap();

        assert_eq!(resized, Ok(json!({ "cols": COLS, "rows": ROWS })));
        assert_eq!(screen["cols"], COLS);
        assert_eq!(screen["rows"], ROWS);
    }

    #[test]
    fn a_closed_terminal_is_gone() {
        let rig = Rig::start();
        rig.created(NAME);
        let terminal = rig.terminal(NAME);

        let closed = rig.call(AgentRequest::Close { terminal });
        let screen = rig.call(AgentRequest::Screen { terminal });

        assert_eq!(closed, Ok(json!({ "closed": terminal })));
        assert!(screen.is_err(), "{screen:?}");
    }

    #[test]
    fn a_terminal_names_its_computer_and_the_session_that_opened_it() {
        let rig = Rig::start();
        let created = rig.created(NAME);
        let terminal = rig.terminal(NAME);

        let described: DescribeReply =
            serde_json::from_value(rig.call(AgentRequest::Describe { terminal }).unwrap()).unwrap();

        assert_eq!(described.computer["id"], created["id"]);
        assert_eq!(described.opener.as_deref(), Some(SESSION));
    }

    #[test]
    fn a_terminal_opened_outside_a_session_has_no_opener() {
        let rig = Rig::start();
        rig.created(NAME);
        let opened = rig
            .call_as(
                None,
                AgentRequest::Terminal {
                    name: NAME.to_owned(),
                    terminal: None,
                },
            )
            .unwrap();
        let terminal = opened["terminal"].as_u64().unwrap();

        let described = rig.call(AgentRequest::Describe { terminal }).unwrap();

        assert_eq!(described["opener"], Value::Null);
    }

    #[test]
    fn a_call_approved_in_a_computer_since_replaced_is_refused() {
        let rig = Rig::start();
        let approved = rig.created(NAME)["id"].as_str().unwrap().to_owned();
        rig.call(AgentRequest::Remove {
            name: NAME.to_owned(),
            stop: true,
        })
        .unwrap();
        let reused = rig.created(NAME)["id"].as_str().unwrap().to_owned();

        let refused = rig.approved_in(Some(SESSION), Some(&approved), exec(COMMAND, None));
        let looked_up = rig.approved_in(
            Some(SESSION),
            Some(&approved),
            AgentRequest::Get {
                name: NAME.to_owned(),
            },
        );
        let allowed = rig.approved_in(
            Some(SESSION),
            Some(&reused),
            AgentRequest::Get {
                name: NAME.to_owned(),
            },
        );

        assert_eq!(
            refused,
            Err(RegistryError::Replaced(NAME.to_owned()).to_string())
        );
        assert_eq!(
            looked_up,
            Err(RegistryError::Replaced(NAME.to_owned()).to_string())
        );
        assert!(allowed.is_ok(), "{allowed:?}");
    }

    #[test_case(false ; "its_name")]
    #[test_case(true ; "its_id")]
    fn a_terminal_attaches_under_its_computers(by_id: bool) {
        let rig = Rig::start();
        let created = rig.created(NAME);
        let terminal = rig.terminal(NAME);
        let computer = match by_id {
            true => created["id"].as_str().unwrap().to_owned(),
            false => NAME.to_owned(),
        };

        let attached = rig.call(AgentRequest::Terminal {
            name: computer,
            terminal: Some(terminal),
        });

        assert_eq!(attached.unwrap()["terminal"], terminal);
    }

    #[test]
    fn a_terminal_under_another_computers_id_is_refused() {
        let rig = Rig::start();
        rig.created(NAME);
        let other = rig.created(OTHER_NAME)["id"].as_str().unwrap().to_owned();
        let terminal = rig.terminal(NAME);

        let refused = rig.call(AgentRequest::Terminal {
            name: other,
            terminal: Some(terminal),
        });

        assert_eq!(
            refused,
            Err(ComputerRefusal::OtherComputer {
                terminal,
                computer: NAME.to_owned()
            }
            .to_string())
        );
    }

    #[test]
    fn a_terminal_of_another_computer_is_refused() {
        let rig = Rig::start();
        rig.created(NAME);
        rig.created(OTHER_NAME);
        let terminal = rig.terminal(OTHER_NAME);

        let refused = rig.call(AgentRequest::Terminal {
            name: NAME.to_owned(),
            terminal: Some(terminal),
        });

        assert_eq!(
            refused,
            Err(ComputerRefusal::OtherComputer {
                terminal,
                computer: OTHER_NAME.to_owned()
            }
            .to_string())
        );
    }

    #[test]
    fn keys_past_the_limit_are_refused() {
        let rig = Rig::start();
        rig.created(NAME);
        let terminal = rig.terminal(NAME);

        let refused = rig.call(AgentRequest::Send {
            terminal,
            keys: "x".repeat(MAX_KEYS_BYTES + 1),
        });

        assert_eq!(refused, Err(TerminalRefusal::InputTooLarge.to_string()));
    }

    #[test_case(AgentRequest::Screen { terminal: NO_TERMINAL } ; "screen")]
    #[test_case(AgentRequest::Close { terminal: NO_TERMINAL } ; "close")]
    fn an_unknown_terminal_is_refused(request: AgentRequest) {
        let rig = Rig::start();

        let refused = rig.call(request);

        assert!(refused.is_err(), "{refused:?}");
    }

    #[test]
    fn exec_in_a_missing_computer_is_refused() {
        let rig = Rig::start();

        let refused = rig.call(exec(COMMAND, None));

        assert!(refused.is_err(), "{refused:?}");
    }

    #[test]
    fn a_caller_on_another_protocol_is_told_this_ones_version() {
        let rig = Rig::start();

        let reply = rig.post(&json!({
            "version": PROTOCOL_VERSION + 1,
            "request": { "action": "future" },
        }));

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let AgentReply::Error(why) = serde_json::from_str(&reply.body).unwrap() else {
            panic!("another protocol was answered: {}", reply.body);
        };
        assert!(why.contains(&PROTOCOL_VERSION.to_string()), "{why}");
    }

    #[test_case(json!({ "action": "reboot", "name": NAME }); "an_unknown_action")]
    #[test_case(json!({ "action": "exec", "name": NAME }); "an_exec_without_a_command")]
    #[test_case(json!({ "action": "send", "terminal": -1, "keys": TYPED }); "a_negative_terminal")]
    fn a_malformed_call_is_unprocessable(request: Value) {
        let rig = Rig::start();

        let reply = rig.post(&json!({ "version": PROTOCOL_VERSION, "request": request }));

        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            reply.body
        );
    }

    #[test_case(0, true ; "at_the_limit")]
    #[test_case(1, false ; "past_the_limit")]
    fn output_stops_past_the_limit_the_shell_tool_stops_at(past: u64, writes_on: bool) {
        let mut capture = Capture {
            raw_bytes: OUTPUT_LIMIT_BYTES - 1,
            ..Capture::default()
        };

        let pushed = capture.push(ShellStream::Stdout, &vec![NEWLINE; 1 + past as usize]);

        assert_eq!(pushed, writes_on);
    }

    fn printed(bytes: &[u8], exited: bool, cut: bool) -> SinceReply {
        since(Printed {
            bytes: bytes.to_vec(),
            from: CURSOR,
            exited,
            cut,
        })
    }

    #[test_case(b"\x1b[32mok\x1b[0m\n", "ok\n", 12 ; "colours_are_stripped")]
    #[test_case(b"10%\r50%\r100%\n", "100%\n", 13 ; "progress_frames_collapse")]
    #[test_case(b"done\n\x1b[3", "done\n", 5 ; "a_cut_escape_waits")]
    #[test_case(&[b'a', 0xF0, 0x9F], "a", 1 ; "a_cut_character_waits")]
    #[test_case(&[0xFF, b'o', b'k', 0x1B, b'['], "\u{FFFD}ok", 3 ; "a_cut_escape_waits_after_a_replaced_byte")]
    fn since_answers_plain_text(bytes: &[u8], text: &str, consumed: u64) {
        let reply = printed(bytes, false, false);

        assert_eq!(reply.text, text);
        assert_eq!(reply.from, CURSOR);
        assert_eq!(reply.cursor, CURSOR + consumed);
    }

    #[test_case(b"done\n\x1b[3", "done\n", 8 ; "an_unfinished_escape")]
    #[test_case(&[b'a', 0xF0, 0x9F], "a\u{FFFD}", 3 ; "an_unfinished_character")]
    fn an_exited_terminal_answers_all_it_printed(bytes: &[u8], text: &str, consumed: u64) {
        let reply = printed(bytes, true, false);

        assert_eq!(reply.text, text);
        assert_eq!(reply.cursor, CURSOR + consumed);
        assert!(reply.exited);
    }

    #[test_case(b"[0m of a line\nnext\n", "next\n", 14 ; "at_its_first_line")]
    #[test_case(&[0x9F, 0x99, 0x82, b'o', b'k'], "ok", 3 ; "after_a_cut_character")]
    fn a_window_after_dropped_output_starts_on_a_boundary(bytes: &[u8], text: &str, skipped: u64) {
        let reply = printed(bytes, false, true);

        assert_eq!(reply.text, text);
        assert_eq!(reply.from, CURSOR + skipped);
        assert_eq!(reply.cursor, CURSOR + bytes.len() as u64);
    }
}
