//! The calls a session's `computer` module sends over the command line's secret, each answered
//! with an [`AgentReply`], a refusal as much as a result.

use std::collections::{BTreeMap, VecDeque};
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
    AGENT_PATH, AgentCall, AgentReply, AgentRequest, DEFAULT_EXEC_TIMEOUT_SECS, ExecReply,
    MAX_EXEC_TIMEOUT_SECS, MAX_FILE_BYTES, MAX_SINCE_BYTES, MAX_STREAM_BYTES, PROTOCOL_VERSION,
    SinceReply,
};
use caudra_computer::backend::{BackendError, Command, ExecEvent, ExecSpec, LogTail, ProcessSpec};
use caudra_computer::catalog::Catalog;
use caudra_computer::registry::{Computers, CreateRequest, RegistryError, USER_CREATOR};
use http::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::{self, Instant};
use workcell_output_filter::{
    collapse_progress_lines, decode_utf8_prefix, incomplete_escape_start,
};

use super::{
    ComputerRefusal, ComputerService, ComputerView, created, plain, service, started, stopped,
    terminal_in,
};
use crate::lifetime::Lifetime;
use crate::node::NodeState;
use crate::terminal::{Printed, TerminalId};

/// How long past its own timeout a command's output is awaited before it counts as out of time.
const EXEC_GRACE: Duration = Duration::from_secs(5);
/// How long a caller waits for an answer: longer than the longest command.
pub(crate) const CALL_TIMEOUT: Duration = Duration::from_secs(MAX_EXEC_TIMEOUT_SECS + 60);
/// The largest call is an upload of the largest file in base64; the rest fits in the headroom.
const AGENT_BODY_LIMIT: usize = MAX_FILE_BYTES.div_ceil(3) * 4 + AGENT_CALL_HEADROOM;
const AGENT_CALL_HEADROOM: usize = 64 * 1024;
/// The most bytes of a character cut off before the start of a terminal's output.
const MAX_CONTINUATION_BYTES: usize = 3;

/// The routes only the command line's secret opens.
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
                created_by: call.session.unwrap_or_else(|| USER_CREATOR.to_owned()),
            };
            json!(ComputerView::from(&created(service, request).await?))
        }
        AgentRequest::Get { name } => {
            json!(ComputerView::from(
                &service.computers().await?.get(&name).await?
            ))
        }
        AgentRequest::Start { name } => json!(ComputerView::from(&started(service, name).await?)),
        AgentRequest::Stop { name } => json!(ComputerView::from(&stopped(service, name).await?)),
        AgentRequest::Remove { name, stop } => {
            let removing = name.clone();
            service
                .mutate(
                    move |computers| async move { Ok(computers.remove(&removing, stop).await?) },
                )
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
            let computers = service.computers().await?;
            json!(exec(&computers, &name, command, cwd, env, timeout_sec).await?)
        }
        AgentRequest::Read { name, path } => {
            let bytes = read(service, &name, &path).await?;
            let text = String::from_utf8(bytes.into())
                .map_err(|_| ComputerRefusal::NotText(path.clone()))?;
            json!({ "path": path, "text": text })
        }
        AgentRequest::Write { name, path, text } => {
            write(service, &name, &path, text.as_bytes()).await?;
            json!({ "path": path, "bytes": text.len() })
        }
        AgentRequest::Upload { name, path, data } => {
            let bytes = STANDARD.decode(data)?;
            write(service, &name, &path, &bytes).await?;
            json!({ "path": path, "bytes": bytes.len() })
        }
        AgentRequest::Download { name, path } => {
            let bytes = read(service, &name, &path).await?;
            json!({ "data": STANDARD.encode(&bytes), "bytes": bytes.len() })
        }
        AgentRequest::Terminal { name, terminal } => {
            let id = match terminal {
                Some(id) => TerminalId::from(id),
                None => terminal_in(Arc::clone(state), name.clone()).await?.id,
            };
            let placed = state.terminals.placed(id)?;
            if let Some(asked) = terminal
                && placed.computer != name
            {
                return Err(ComputerRefusal::OtherComputer {
                    terminal: asked,
                    computer: placed.computer,
                });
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
            let shown = state.terminals.shown(TerminalId::from(terminal))?;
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
                .resize_in_computer(TerminalId::from(terminal), cols, rows)?;
            json!({ "cols": cols, "rows": rows })
        }
    })
}

async fn read(service: &ComputerService, name: &str, path: &str) -> Result<Bytes, ComputerRefusal> {
    let bytes = service.computers().await?.read_file(name, path).await?;
    bounded(path, bytes.len())?;
    Ok(bytes)
}

async fn write(
    service: &ComputerService,
    name: &str,
    path: &str,
    contents: &[u8],
) -> Result<(), ComputerRefusal> {
    bounded(path, contents.len())?;
    Ok(service
        .computers()
        .await?
        .write_file(name, path, contents)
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

/// Runs `command` with `sh -c` to its end or its timeout, keeping the newest
/// [`MAX_STREAM_BYTES`] of each stream.
async fn exec(
    computers: &Computers,
    name: &str,
    command: String,
    cwd: Option<String>,
    env: BTreeMap<String, String>,
    timeout_sec: Option<u64>,
) -> Result<ExecReply, ComputerRefusal> {
    let timeout = Duration::from_secs(
        timeout_sec
            .unwrap_or(DEFAULT_EXEC_TIMEOUT_SECS)
            .min(MAX_EXEC_TIMEOUT_SECS),
    );
    let spec = ExecSpec {
        command: Command::Shell(command),
        process: ProcessSpec {
            cwd,
            env: env.into_iter().collect(),
            user: None,
        },
        timeout: Some(timeout),
    };
    let mut run = computers.exec(name, spec).await?;
    let deadline = Instant::now() + timeout + EXEC_GRACE;
    let (mut stdout, mut stderr) = (Tail::default(), Tail::default());
    let mut exit_code = None;
    let timed_out = loop {
        match time::timeout_at(deadline, run.next()).await {
            Ok(Ok(Some(ExecEvent::Stdout(chunk)))) => stdout.push(chunk),
            Ok(Ok(Some(ExecEvent::Stderr(chunk)))) => stderr.push(chunk),
            Ok(Ok(Some(ExecEvent::Exited(code)))) => exit_code = Some(code),
            Ok(Ok(None)) => break false,
            Ok(Err(BackendError::TimedOut(_))) | Err(_) => break true,
            Ok(Err(error)) => return Err(RegistryError::Backend(error).into()),
        }
    };
    let (stdout, stdout_truncated, stdout_bytes) = stdout.finish();
    let (stderr, stderr_truncated, stderr_bytes) = stderr.finish();
    Ok(ExecReply {
        stdout,
        stderr,
        stdout_truncated,
        stderr_truncated,
        stdout_bytes,
        stderr_bytes,
        exit_code: exit_code.filter(|_| !timed_out),
        timed_out,
    })
}

/// The newest [`MAX_STREAM_BYTES`] of a stream, and how much it wrote.
#[derive(Default)]
struct Tail {
    chunks: VecDeque<Bytes>,
    kept: usize,
    written: u64,
    dropped: bool,
}

impl Tail {
    fn push(&mut self, chunk: Bytes) {
        self.written += chunk.len() as u64;
        self.kept += chunk.len();
        self.chunks.push_back(chunk);
        while let Some(oldest) = self.chunks.front()
            && self.kept - oldest.len() >= MAX_STREAM_BYTES
        {
            self.kept -= oldest.len();
            self.chunks.pop_front();
            self.dropped = true;
        }
    }

    /// The kept text, decoded lossily, whether older output was left out, and every byte written.
    fn finish(mut self) -> (String, bool, u64) {
        let tail = LogTail::of(
            self.chunks.make_contiguous(),
            MAX_STREAM_BYTES,
            self.dropped,
        );
        (
            String::from_utf8_lossy(&tail.bytes).into_owned(),
            tail.truncated,
            self.written,
        )
    }
}

/// Terminal output as text: without colours, cursor moves or controls, with progress frames
/// collapsed. A character or an escape sequence the end cuts short waits for the next call.
fn since(printed: Printed) -> SinceReply {
    let Printed {
        bytes,
        from,
        exited,
    } = printed;
    let cut_character = bytes
        .iter()
        .take(MAX_CONTINUATION_BYTES)
        .take_while(|byte| *byte & 0xC0 == 0x80)
        .count();
    let bytes = &bytes[cut_character..];
    let mut text = String::new();
    let mut consumed = 0;
    while consumed < bytes.len() {
        match decode_utf8_prefix(&bytes[consumed..], &mut text) {
            0 => break,
            decoded => consumed += decoded,
        }
    }
    if text.len() == consumed
        && let Some(escape) = incomplete_escape_start(&text)
    {
        text.truncate(escape);
        consumed = escape;
    }
    let (text, _) = collapse_progress_lines(&plain(&text));
    let from = from + cut_character as u64;
    SinceReply {
        text,
        cursor: from + consumed as u64,
        from,
        exited,
    }
}

#[cfg(test)]
mod tests {
    use caudra_agent::tools::native::computer::wire::MAX_KEYS_BYTES;
    use caudra_computer::fake::CannedExec;
    use http::Method;
    use test_case::test_case;

    use super::*;
    use crate::terminal::TerminalRefusal;
    use crate::test_server::{Reply, TestServer, self_path};

    const CURSOR: u64 = 100;
    const NAME: &str = "box";
    const OTHER_NAME: &str = "other";
    const IMAGE: &str = "docker.io/library/debian:stable";
    const SESSION: &str = "session-1";
    const COMMAND: &str = "cargo build";
    const STDOUT: &str = "   Compiling app v0.1.0\n    Finished `dev` profile\n";
    const STDERR: &str = "warning: unused variable\n";
    const EXIT_CODE: i32 = 3;
    const FILE: &str = "/tmp/notes.txt";
    const TEXT: &str = "written by an agent\n";
    const BINARY: &[u8] = &[0xFF, 0xFE, 0x00];
    const TYPED: &str = "typed by an agent";
    const NO_TERMINAL: u64 = 9_999;
    const COLS: u16 = 100;
    const ROWS: u16 = 30;
    const RUNNING: &str = "running";
    /// Long enough for the fake terminal's echo, so one that never answers fails the test.
    const WAIT: Duration = Duration::from_secs(30);

    struct Rig {
        server: TestServer,
    }

    impl Rig {
        fn start() -> Self {
            Self {
                server: TestServer::start(),
            }
        }

        fn post(&self, body: &Value) -> Reply {
            let secret = self.server.server.secret().expose().to_owned();
            self.server
                .send_without_origin(Method::POST, &self_path(AGENT_PATH), |request| {
                    request.bearer_auth(secret).json(body)
                })
        }

        fn call(&self, request: AgentRequest) -> Result<Value, String> {
            let call = AgentCall {
                version: PROTOCOL_VERSION,
                session: Some(SESSION.to_owned()),
                request,
            };
            let reply = self.post(&json!(call));
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
            serde_json::from_str::<AgentReply>(&reply.body)
                .unwrap()
                .into()
        }

        fn created(&self, name: &str) -> Value {
            self.call(AgentRequest::Create {
                name: name.to_owned(),
                image: IMAGE.to_owned(),
                cpus: None,
                memory_mib: None,
                disk_gib: None,
                network: None,
            })
            .unwrap()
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
    fn exec_answers_what_the_command_printed_and_its_exit_code() {
        let rig = Rig::start();
        rig.created(NAME);
        rig.server
            .server
            .computers()
            .fake_backend()
            .unwrap()
            .on_exec(
                Command::Shell(COMMAND.to_owned()),
                CannedExec {
                    stdout: STDOUT.as_bytes().to_vec(),
                    stderr: STDERR.as_bytes().to_vec(),
                    code: EXIT_CODE,
                },
            );

        let ran = rig
            .call(AgentRequest::Exec {
                name: NAME.to_owned(),
                command: COMMAND.to_owned(),
                cwd: None,
                env: BTreeMap::new(),
                timeout_sec: None,
            })
            .unwrap();

        assert_eq!(
            serde_json::from_value::<ExecReply>(ran).unwrap(),
            ExecReply {
                stdout: STDOUT.to_owned(),
                stderr: STDERR.to_owned(),
                stdout_bytes: STDOUT.len() as u64,
                stderr_bytes: STDERR.len() as u64,
                exit_code: Some(EXIT_CODE),
                ..ExecReply::default()
            }
        );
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
        let read = rig.call(AgentRequest::Read {
            name: NAME.to_owned(),
            path: FILE.to_owned(),
        });
        let downloaded = rig.call(AgentRequest::Download {
            name: NAME.to_owned(),
            path: FILE.to_owned(),
        });

        assert_eq!(written, Ok(json!({ "path": FILE, "bytes": TEXT.len() })));
        assert_eq!(read, Ok(json!({ "path": FILE, "text": TEXT })));
        assert_eq!(
            downloaded,
            Ok(json!({ "data": STANDARD.encode(TEXT), "bytes": TEXT.len() }))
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
        let read = rig.call(AgentRequest::Read {
            name: NAME.to_owned(),
            path: FILE.to_owned(),
        });
        let downloaded = rig.call(AgentRequest::Download {
            name: NAME.to_owned(),
            path: FILE.to_owned(),
        });

        assert_eq!(uploaded, Ok(json!({ "path": FILE, "bytes": BINARY.len() })));
        assert_eq!(
            read,
            Err(ComputerRefusal::NotText(FILE.to_owned()).to_string())
        );
        assert_eq!(downloaded.unwrap()["data"], STANDARD.encode(BINARY));
    }

    #[test]
    fn a_file_past_the_limit_is_refused() {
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

    #[test]
    fn an_unknown_terminal_is_refused() {
        let rig = Rig::start();

        let refused = rig.call(AgentRequest::Screen {
            terminal: NO_TERMINAL,
        });

        assert!(refused.is_err(), "{refused:?}");
    }

    #[test]
    fn exec_in_a_missing_computer_is_refused() {
        let rig = Rig::start();

        let refused = rig.call(AgentRequest::Exec {
            name: NAME.to_owned(),
            command: COMMAND.to_owned(),
            cwd: None,
            env: BTreeMap::new(),
            timeout_sec: None,
        });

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

    #[test_case(b"\x1b[32mok\x1b[0m\n", "ok\n", 12; "colours_are_stripped")]
    #[test_case(b"10%\r50%\r100%\n", "100%\n", 13; "progress_frames_collapse")]
    #[test_case(b"done\n\x1b[3", "done\n", 5; "a_cut_escape_waits")]
    #[test_case(&[b'a', 0xF0, 0x9F], "a", 1; "a_cut_character_waits")]
    fn since_answers_plain_text(bytes: &[u8], text: &str, consumed: u64) {
        let reply = since(Printed {
            bytes: bytes.to_vec(),
            from: CURSOR,
            exited: false,
        });

        assert_eq!(reply.text, text);
        assert_eq!(reply.from, CURSOR);
        assert_eq!(reply.cursor, CURSOR + consumed);
    }

    #[test]
    fn since_skips_a_character_cut_before_its_start() {
        let reply = since(Printed {
            bytes: [&"🙂".as_bytes()[1..], b"ok"].concat(),
            from: CURSOR,
            exited: true,
        });

        assert_eq!(reply.text, "ok");
        assert_eq!(reply.from, CURSOR + 3);
        assert_eq!(reply.cursor, CURSOR + 5);
        assert!(reply.exited);
    }

    #[test]
    fn a_stream_keeps_its_newest_bytes() {
        let mut tail = Tail::default();
        let chunk = Bytes::from(vec![b'x'; MAX_STREAM_BYTES / 2]);

        for _ in 0..4 {
            tail.push(chunk.clone());
        }
        let (text, truncated, written) = tail.finish();

        assert_eq!(text.len(), MAX_STREAM_BYTES);
        assert!(truncated);
        assert_eq!(written, 2 * MAX_STREAM_BYTES as u64);
    }
}
