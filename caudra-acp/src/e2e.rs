//! The real server loop over in-memory pipes, with a scripted model behind
//! every session. Each test runs in a child copy of this binary whose state,
//! data, config, and cache directories are fresh, because a session's store
//! resolves from the process's own directories.

use std::borrow::Cow;
use std::collections::HashMap;
use std::env;
use std::fs::{self, DirBuilder, Permissions};
use std::io::{self, BufRead, BufReader, PipeReader, PipeWriter, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use agent_client_protocol_schema::v1::SessionId;
use caudra_agent::agent::mention_preamble::test_support::register_text_read;
use caudra_agent::prompt::TITLE_SYSTEM;
use caudra_agent::session::hooks::SessionHooks;
use caudra_agent::tools::native::task::TaskTool;
use caudra_agent::tools::native::view_image::ViewImage;
use caudra_agent::tools::test_support::{GUARDED_TOOL_NAME, GuardedMock, NamedMock};
use caudra_agent::tools::{
    DescriptionContext, ExecFuture, FILE_APPLY_PATCH_TOOL_NAME, FILE_WRITE_TOOL_NAME, HeaderFuture,
    HeaderResult, ParseError, TASK_TOOL_NAME, TODOWRITE_TOOL_NAME, Tool, ToolContext, ToolEffect,
    ToolExecResult, ToolInvocation, ToolRegistry, VIEW_IMAGE_TOOL_NAME,
};
use caudra_agent::{AgentConfig, ToolOutput};
use caudra_config::limits::Refusal;
use caudra_config::{ModelPolicy, ResumeInterrupted};
use caudra_providers::model::Model;
use caudra_providers::provider::{BoxFuture, Provider};
use caudra_providers::{
    AgentError, CacheKey, ContentBlock, Message, ModelInfo, ProviderEvent, RequestOptions, Role,
    StopReason, StreamResponse, Timeouts, TokenUsage,
};
use caudra_storage::StateDir;
use caudra_storage::sessions::SessionLease;
use color_eyre::Result as ServeResult;
use flume::{Receiver, RecvTimeoutError, Sender};
use serde_json::{Value, json};
use smol::Unblock;
use tempfile::TempDir;

use crate::activity::ActivitySink;
use crate::lifecycle::STOP_WITHIN;
use crate::ownership::SessionOwnership;
use crate::policy::{ConnectionPolicy, PolicySource, RemotePolicy};
use crate::server::{AcpHost, CONNECTION_BUDGET_BYTES, Discovery, serve_on};
use crate::tabs::TabChannel;
use crate::test_support::{FRAME_TIMEOUT, SELECTED_SPEC, StopsInto, TestProviderAccounts};
use crate::transport::UNLIMITED_LINE_BYTES;
use crate::{AcpParams, AcpRuntime, AcpRuntimeGuard, AcpRuntimeResolver, locked};

mod agent_open;
mod child_sessions;
mod hooks;
mod joins;
mod lifetime;
mod native;
mod observe;
mod plans;
mod questions;
pub(crate) mod remote;
mod reverts;
mod spaces;
mod start_modes;
mod start_stack;
mod tab_inputs;
mod tabs;
mod tool_paths;

const CHILD_ENV: &str = "CAUDRA_ACP_E2E_CHILD";
const NAMESPACE_ENV: &str = "CAUDRA_NAMESPACE";
const ISOLATED_DIRS: [&str; 4] = [
    "XDG_STATE_HOME",
    "XDG_DATA_HOME",
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
];
/// Lets the real provider resolve before the script replaces it; nothing is sent with it.
const API_KEY_ENV: &str = "OPENAI_API_KEY";
const FAKE_API_KEY: &str = "sk-e2e-never-sent";
const ONE_PASSED: &str = "1 passed";
/// Caudra writes plans only below directories no one else can write to.
const PRIVATE_DIR_MODE: u32 = 0o700;
const INPUT_TOKENS: u64 = 120;
const OUTPUT_TOKENS: u64 = 8;
const PROTOCOL_VERSION: u64 = 1;
const SUBAGENT_DESCRIPTION: &str = "Find the callers";
const SUBAGENT_PROMPT: &str = "List every caller of foo.";
const SESSION_TITLE: &str = "Renaming foo";
/// Arguments cut off mid-value, which still name the call's title.
const PARTIAL_INPUT: &str = r#"{"path": "READ"#;
const WRITING_TOOL_NAME: &str = "writing_mock";

const SESSION_ID_FIELD: &[u8] = br#""sessionId""#;
const SESSION_UPDATE: &str = "session/update";
const REQUEST_PERMISSION: &str = "session/request_permission";
const PERMISSION_OUTCOME_SELECTED: &str = "selected";
const LATE_STOP_FAILED: &str = "the runtime failed once its stop was let go on";

/// Runs `scenario` in a child copy of this test binary, so nothing it stores
/// reaches the machine's own directories.
fn isolated(scenario: impl FnOnce()) {
    isolated_with(&[], scenario);
}

/// [`isolated`], in a child that also has `vars` set.
fn isolated_with(vars: &[(&str, &str)], scenario: impl FnOnce()) {
    run_children(vars, None, scenario);
}

/// [`isolated`], whose failure leads with `advice`, for a child that dies
/// before it can say what went wrong.
fn isolated_advising(advice: &str, scenario: impl FnOnce()) {
    run_children(&[], Some(advice), scenario);
}

fn run_children(vars: &[(&str, &str)], advice: Option<&str>, scenario: impl FnOnce()) {
    if env::var_os(CHILD_ENV).is_some() {
        return scenario();
    }
    let name = thread::current()
        .name()
        .expect("libtest names each test's thread")
        .to_owned();
    for transport in crate::test_link::TRANSPORTS {
        run_isolated(&name, vars, advice, transport);
    }
}

fn run_isolated(name: &str, vars: &[(&str, &str)], advice: Option<&str>, transport: &str) {
    let home = tempfile::Builder::new()
        .permissions(Permissions::from_mode(PRIVATE_DIR_MODE))
        .tempdir()
        .unwrap();
    let mut command = Command::new(env::current_exe().unwrap());
    command
        .args(["--exact", name, "--nocapture"])
        .env(CHILD_ENV, "1")
        .env(crate::test_link::TRANSPORT_ENV, transport)
        .env(API_KEY_ENV, FAKE_API_KEY)
        .envs(vars.iter().copied())
        .env_remove(NAMESPACE_ENV);
    for dir in ISOLATED_DIRS {
        let path = home.path().join(dir);
        DirBuilder::new()
            .mode(PRIVATE_DIR_MODE)
            .create(&path)
            .unwrap();
        command.env(dir, path);
    }
    let output = command.output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains(ONE_PASSED),
        "{}{transport}: {stdout}\n{}",
        advice.map_or_else(String::new, |advice| format!("{advice}\n")),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// One model turn as the scripted provider plays it.
enum Reply {
    Text(&'static str),
    HeldText {
        prefix: &'static str,
        suffix: &'static str,
        release: Receiver<()>,
    },
    TwoTasks {
        first: &'static str,
        second: &'static str,
    },
    Tool {
        id: &'static str,
    },
    /// Starts a call and never finishes its input, as a model still writing
    /// the call when the turn is cancelled.
    StreamingTool {
        id: &'static str,
    },
    /// Starts a `todo_write`, writes `fragments` of its list, and never
    /// finishes it.
    StreamingTodos {
        id: &'static str,
        fragments: &'static [&'static str],
    },
    /// Never answers, as a model still thinking when the turn is cancelled.
    Hang,
    /// Delegates to a subagent, which asks the model for its own replies.
    Task {
        id: &'static str,
    },
    /// Delegates to a subagent in the background, so the turn goes on.
    BackgroundTask {
        id: &'static str,
    },
    /// Answers the parent's request with `parent` and a subagent's with
    /// `subagent`, whichever of them takes it. A subagent with no answer
    /// fails, as on a lost connection.
    Routed {
        parent: &'static str,
        subagent: Option<&'static str>,
    },
    /// Answers the parent's request with `parent` at once, and a subagent's with `subagent`
    /// once `release` lets go, so the subagent runs on as background work until then.
    HeldSubagent {
        parent: &'static str,
        subagent: &'static str,
        release: Receiver<()>,
    },
    /// Views the image at `path`, as the model wrote it.
    ViewImage {
        id: &'static str,
        path: &'static str,
    },
    /// Writes the file at `path`, as [`WritingMock`] reports it.
    Write {
        id: &'static str,
        path: &'static str,
    },
    /// Calls the `file_write` tool with `content` for `path`, as the model
    /// wrote them.
    FileWrite {
        id: &'static str,
        path: &'static str,
        content: &'static str,
    },
    /// Calls the `file_apply_patch` tool with `patch`.
    FilePatch {
        id: &'static str,
        patch: &'static str,
    },
    /// Calls the tool `name` with `input`, as the model wrote them.
    Call {
        id: &'static str,
        name: &'static str,
        input: Value,
    },
    /// Fails, as a provider does whose only account a space blocks.
    Refused(Refusal),
}

/// Plays the replies a test queued, one per request, waiting for the next
/// one when none is queued. A request for a title is answered at once.
#[derive(Clone)]
struct ScriptedModel {
    replies: Receiver<Reply>,
    requests: Sender<()>,
    /// The messages of each request a reply answers.
    sent: Sender<Vec<Message>>,
    /// The system prompt of each request a reply answers.
    systems: Sender<String>,
}

impl Provider for ScriptedModel {
    fn stream_message<'a>(
        &'a self,
        _: &'a Model,
        messages: &'a [Message],
        system: &'a str,
        _: &'a Value,
        event_tx: &'a Sender<ProviderEvent>,
        _: RequestOptions,
        _: Option<&'a CacheKey>,
    ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
        Box::pin(async move {
            let reply = if system == TITLE_SYSTEM {
                Reply::Text(SESSION_TITLE)
            } else {
                let _ = self.sent.send(messages.to_vec());
                let _ = self.systems.send(system.to_owned());
                let _ = self.requests.send(());
                self.replies.recv_async().await.expect("the script ended")
            };
            let reply = match reply {
                Reply::Routed { subagent, .. } if delegated(messages) => {
                    Reply::Text(subagent.ok_or(AgentError::Channel)?)
                }
                Reply::Routed { parent, .. } => Reply::Text(parent),
                Reply::HeldSubagent {
                    subagent, release, ..
                } if delegated(messages) => {
                    let _ = release.recv_async().await;
                    Reply::Text(subagent)
                }
                Reply::HeldSubagent { parent, .. } => Reply::Text(parent),
                reply => reply,
            };
            let (content, stop_reason) = match reply {
                Reply::Text(text) => {
                    let _ = event_tx.send(ProviderEvent::TextDelta { text: text.into() });
                    (
                        ContentBlock::Text { text: text.into() },
                        StopReason::EndTurn,
                    )
                }
                Reply::HeldText {
                    prefix,
                    suffix,
                    release,
                } => {
                    let _ = event_tx.send(ProviderEvent::TextDelta {
                        text: prefix.into(),
                    });
                    let _ = release.recv_async().await;
                    let _ = event_tx.send(ProviderEvent::TextDelta {
                        text: suffix.into(),
                    });
                    (
                        ContentBlock::Text {
                            text: format!("{prefix}{suffix}"),
                        },
                        StopReason::EndTurn,
                    )
                }
                Reply::TwoTasks { first, second } => {
                    let content = [first, second].into_iter().map(|id| call(event_tx, id, TASK_TOOL_NAME, json!({"description": SUBAGENT_DESCRIPTION, "prompt": SUBAGENT_PROMPT})).0).collect();
                    return Ok(scripted_response(content, StopReason::ToolUse));
                }
                Reply::Tool { id } => call(event_tx, id, GUARDED_TOOL_NAME, json!({})),
                Reply::ViewImage { id, path } => {
                    call(event_tx, id, VIEW_IMAGE_TOOL_NAME, json!({ "path": path }))
                }
                Reply::Write { id, path } => {
                    call(event_tx, id, WRITING_TOOL_NAME, json!({ "path": path }))
                }
                Reply::FileWrite { id, path, content } => call(
                    event_tx,
                    id,
                    FILE_WRITE_TOOL_NAME,
                    json!({ "filePath": path, "content": content }),
                ),
                Reply::FilePatch { id, patch } => call(
                    event_tx,
                    id,
                    FILE_APPLY_PATCH_TOOL_NAME,
                    json!({ "patchText": patch }),
                ),
                Reply::Call { id, name, input } => call(event_tx, id, name, input),
                Reply::Task { id } => call(
                    event_tx,
                    id,
                    TASK_TOOL_NAME,
                    json!({"description": SUBAGENT_DESCRIPTION, "prompt": SUBAGENT_PROMPT}),
                ),
                Reply::BackgroundTask { id } => call(
                    event_tx,
                    id,
                    TASK_TOOL_NAME,
                    json!({
                        "description": SUBAGENT_DESCRIPTION,
                        "prompt": SUBAGENT_PROMPT,
                        "background": true,
                    }),
                ),
                Reply::Routed { .. } | Reply::HeldSubagent { .. } => {
                    unreachable!("routed to a text reply above")
                }
                Reply::StreamingTool { id } => {
                    let _ = event_tx.send(ProviderEvent::ToolUseStart {
                        id: id.into(),
                        name: GUARDED_TOOL_NAME.into(),
                        source_ordinal: None,
                    });
                    let _ = event_tx.send(ProviderEvent::ToolInputDelta {
                        id: id.into(),
                        delta: PARTIAL_INPUT.into(),
                    });
                    smol::future::pending().await
                }
                Reply::StreamingTodos { id, fragments } => {
                    let _ = event_tx.send(ProviderEvent::ToolUseStart {
                        id: id.into(),
                        name: TODOWRITE_TOOL_NAME.into(),
                        source_ordinal: None,
                    });
                    for fragment in fragments {
                        let _ = event_tx.send(ProviderEvent::ToolInputDelta {
                            id: id.into(),
                            delta: (*fragment).into(),
                        });
                    }
                    smol::future::pending().await
                }
                Reply::Hang => smol::future::pending().await,
                Reply::Refused(refusal) => return Err(refusal.into()),
            };
            Ok(scripted_response(vec![content], stop_reason))
        })
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

fn scripted_response(content: Vec<ContentBlock>, stop_reason: StopReason) -> StreamResponse {
    StreamResponse {
        message: Message {
            role: Role::Assistant,
            content,
            ..Default::default()
        },
        usage: TokenUsage {
            input: INPUT_TOKENS,
            output: OUTPUT_TOKENS,
            ..Default::default()
        },
        stop_reason: Some(stop_reason),
        ..Default::default()
    }
}

/// Whether `messages` are a subagent's, which open on the prompt its
/// parent delegated.
fn delegated(messages: &[Message]) -> bool {
    messages.first().is_some_and(|first| {
        first.content.iter().any(
            |block| matches!(block, ContentBlock::Text { text } if text.contains(SUBAGENT_PROMPT)),
        )
    })
}

/// Streams a call to `name` with `input`, then ends the reply on it.
fn call(
    event_tx: &Sender<ProviderEvent>,
    id: &str,
    name: &str,
    input: Value,
) -> (ContentBlock, StopReason) {
    let _ = event_tx.send(ProviderEvent::ToolUseStart {
        id: id.into(),
        name: name.into(),
        source_ordinal: None,
    });
    let _ = event_tx.send(ProviderEvent::ToolInputDelta {
        id: id.into(),
        delta: input.to_string(),
    });
    let block = ContentBlock::ToolUse {
        id: id.into(),
        name: name.into(),
        input,
        thought_signature: None,
    };
    (block, StopReason::ToolUse)
}

/// The model behind every session opened in one project directory.
struct Script {
    replies: Sender<Reply>,
    requests: Receiver<()>,
    sent: Receiver<Vec<Message>>,
    systems: Receiver<String>,
}

impl Script {
    /// Queues `reply`. The requests made before it are forgotten, so
    /// [`Self::requested`] waits for one that comes after.
    fn reply(&self, reply: Reply) {
        self.requests.drain();
        self.replies.send(reply).unwrap();
    }

    /// Waits until the agent asks the model for its next turn.
    fn requested(&self) {
        self.requests
            .recv_timeout(FRAME_TIMEOUT)
            .expect("the agent asks the model");
    }

    /// The messages of the latest request a reply answered.
    fn last_sent(&self) -> Vec<Message> {
        self.sent
            .try_iter()
            .last()
            .expect("the agent asked the model")
    }

    /// The system prompt of the latest request a reply answered.
    fn last_system(&self) -> String {
        self.systems
            .try_iter()
            .last()
            .expect("the agent asked the model")
    }
}

type Models = Arc<Mutex<HashMap<PathBuf, Arc<ScriptedModel>>>>;

/// The script sessions in `cwd` answer from, among `models`.
fn script_for(models: &Models, cwd: &Path) -> Script {
    let (replies_tx, replies) = flume::unbounded();
    let (requests_tx, requests) = flume::unbounded();
    let (sent_tx, sent) = flume::unbounded();
    let (systems_tx, systems) = flume::unbounded();
    let model = ScriptedModel {
        replies,
        requests: requests_tx,
        sent: sent_tx,
        systems: systems_tx,
    };
    locked(models).insert(cwd.to_path_buf(), Arc::new(model));
    Script {
        replies: replies_tx,
        requests,
        sent,
        systems,
    }
}

fn runtime_for(models: &Models, cwd: &Path) -> Result<AcpRuntime, String> {
    let model = locked(models)
        .get(cwd)
        .cloned()
        .ok_or_else(|| format!("no script for {}", cwd.display()))?;
    let registry = ToolRegistry::new();
    registry
        .register(Arc::new(GuardedMock), NamedMock::source())
        .map_err(|error| error.to_string())?;
    Ok(AcpRuntime {
        config: AgentConfig {
            generate_titles: false,
            summarize_memory: false,
            ..AgentConfig::default()
        },
        registry: Arc::new(registry),
        provider: Some(model),
        ..AcpRuntime::default()
    })
}

fn params(spec: &str, models: &Models) -> AcpParams {
    let models = Arc::clone(models);
    let resolver: AcpRuntimeResolver = Arc::new(move |cwd| runtime_for(&models, &cwd));
    AcpParams {
        model: Model::from_spec(spec).unwrap(),
        timeouts: Timeouts::default(),
        thinking: Default::default(),
        system_prompt_profile_override: None,
        permission_mode: None,
        model_policy: Arc::new(ModelPolicy::default()),
        runtime_resolver: resolver,
        provider_accounts: TestProviderAccounts::new(true),
        stored_tools: Arc::default(),
        start_steps: None,
        start_threads: None,
        start_stack: None,
        stopped: None,
        joining: None,
        pick_hold: None,
    }
}

/// `params` whose sessions can also delegate to subagents.
fn delegating(mut params: AcpParams) -> AcpParams {
    let resolve = Arc::clone(&params.runtime_resolver);
    params.runtime_resolver = Arc::new(move |cwd| {
        let runtime = resolve(cwd)?;
        runtime
            .registry
            .register_audited(
                Arc::new(TaskTool),
                NamedMock::source(),
                ToolEffect::Orchestrator,
            )
            .map_err(|error| error.to_string())?;
        Ok(runtime)
    });
    params
}

/// `params` whose sessions read the files in their directory.
fn reading_files(mut params: AcpParams) -> AcpParams {
    let resolve = Arc::clone(&params.runtime_resolver);
    params.runtime_resolver = Arc::new(move |cwd| {
        let runtime = resolve(cwd.clone())?;
        register_text_read(&runtime.registry, &cwd);
        Ok(runtime)
    });
    params
}

/// Hooks that keep each event they hear, in order, with the directory it names.
#[derive(Default)]
struct HeardHooks(Mutex<Vec<(String, Option<PathBuf>)>>);

impl SessionHooks for HeardHooks {
    fn fire(&self, event: &str, _: Value, dir: Option<PathBuf>) {
        locked(&self.0).push((event.to_owned(), dir));
    }
}

/// `params` whose sessions fire `hooks`.
fn hooked(mut params: AcpParams, hooks: &Arc<HeardHooks>) -> AcpParams {
    let resolve = Arc::clone(&params.runtime_resolver);
    let hooks = Arc::clone(hooks);
    params.runtime_resolver = Arc::new(move |cwd| {
        let mut runtime = resolve(cwd)?;
        runtime.session_hooks = Some(Arc::clone(&hooks) as Arc<dyn SessionHooks>);
        Ok(runtime)
    });
    params
}

/// `params` whose sessions can view images.
fn viewing_images(mut params: AcpParams) -> AcpParams {
    let resolve = Arc::clone(&params.runtime_resolver);
    params.runtime_resolver = Arc::new(move |cwd| {
        let runtime = resolve(cwd)?;
        runtime
            .registry
            .register_audited(
                Arc::new(ViewImage),
                NamedMock::source(),
                ToolEffect::ReadOnly,
            )
            .map_err(|error| error.to_string())?;
        Ok(runtime)
    });
    params
}

/// Reports a one-line write of the `path` it is called with, without touching
/// the disk, so a session's changes list it.
struct WritingMock;

struct WritingInvocation(String);

impl ToolInvocation for WritingInvocation {
    fn start_header(&self, _root: &Path) -> HeaderFuture {
        HeaderFuture::Ready(HeaderResult::plain(self.0.clone()))
    }

    fn execute<'a>(self: Box<Self>, _: &'a ToolContext) -> ExecFuture<'a> {
        Box::pin(async move {
            ToolExecResult::from(Ok::<_, String>(ToolOutput::WriteCode {
                byte_count: self.0.len(),
                lines: vec![self.0.clone()],
                path: self.0,
            }))
        })
    }
}

impl Tool for WritingMock {
    fn name(&self) -> &str {
        WRITING_TOOL_NAME
    }

    fn description(&self, _: &DescriptionContext) -> Cow<'_, str> {
        WRITING_TOOL_NAME.into()
    }

    fn schema(&self) -> Value {
        json!({"type": "object", "properties": {"path": {"type": "string"}}})
    }

    fn parse(&self, input: &Value) -> Result<Box<dyn ToolInvocation>, ParseError> {
        let path = input["path"].as_str().unwrap_or_default();
        Ok(Box::new(WritingInvocation(path.to_owned())))
    }
}

/// `params` whose sessions can write files through [`WritingMock`].
fn writing_files(mut params: AcpParams) -> AcpParams {
    let resolve = Arc::clone(&params.runtime_resolver);
    params.runtime_resolver = Arc::new(move |cwd| {
        let runtime = resolve(cwd)?;
        runtime
            .registry
            .register_audited(
                Arc::new(WritingMock),
                NamedMock::source(),
                ToolEffect::Mutating,
            )
            .map_err(|error| error.to_string())?;
        Ok(runtime)
    });
    params
}

/// `params` whose sessions are named after the prompt that opens them.
fn titling(mut params: AcpParams) -> AcpParams {
    let resolve = Arc::clone(&params.runtime_resolver);
    params.runtime_resolver = Arc::new(move |cwd| {
        let mut runtime = resolve(cwd)?;
        runtime.config.generate_titles = true;
        Ok(runtime)
    });
    params
}

/// `params` whose sessions resume what a stop cut off as `setting` says.
fn resuming_interrupted(setting: ResumeInterrupted, mut params: AcpParams) -> AcpParams {
    let resolve = Arc::clone(&params.runtime_resolver);
    params.runtime_resolver = Arc::new(move |cwd| {
        let mut runtime = resolve(cwd)?;
        runtime.config.resume_interrupted = setting;
        Ok(runtime)
    });
    params
}

/// The server's ends of a connection's pipes, and the client's.
struct Pipes {
    server_in: PipeReader,
    server_out: PipeWriter,
    input: PipeWriter,
    /// Each line the server wrote, as it wrote it.
    frames: Receiver<String>,
}

impl Pipes {
    fn new() -> Self {
        let (server_in, input) = io::pipe().unwrap();
        let (output, server_out) = io::pipe().unwrap();
        let (server_in, server_out) = if crate::test_link::enabled() {
            let (linked_in, link_to_server) = io::pipe().unwrap();
            let (server_to_link, linked_out) = io::pipe().unwrap();
            crate::test_link::bridge(server_in, server_out, server_to_link, link_to_server)
                .detach();
            (linked_in, linked_out)
        } else {
            (server_in, server_out)
        };
        let (frame_tx, frames) = flume::unbounded();
        thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                let Ok(line) = line else { break };
                if frame_tx.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            server_in,
            server_out,
            input,
            frames,
        }
    }
}

/// Hands the client every write up to the first holding `marker`, then never
/// finishes flushing it, as a client that stopped reading right there.
struct StopsReadingAt {
    pipe: PipeWriter,
    marker: &'static [u8],
    marked: bool,
    /// Never sent on: the flush waits until the test ends.
    released: Receiver<()>,
}

impl Write for StopsReadingAt {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.marked |= bytes
            .windows(self.marker.len())
            .any(|window| window == self.marker);
        self.pipe.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.marked {
            let _ = self.released.recv();
        }
        self.pipe.flush()
    }
}

/// A start that waits once its runtime resolves, on a runtime that reports
/// when it is shut down.
struct HeldStart {
    entered: Receiver<()>,
    release: Sender<()>,
    stopped: Receiver<()>,
}

impl HeldStart {
    fn hold(params: &mut AcpParams) -> Self {
        let (entered_tx, entered) = flume::bounded(1);
        let (release, released) = flume::bounded::<()>(1);
        let (stopped_tx, stopped) = flume::unbounded();
        let resolve = Arc::clone(&params.runtime_resolver);
        params.runtime_resolver = Arc::new(move |cwd| {
            let _ = entered_tx.send(());
            let _ = released.recv();
            Ok(AcpRuntime {
                guard: Some(Box::new(StopsInto(stopped_tx.clone()))),
                ..resolve(cwd)?
            })
        });
        Self {
            entered,
            release,
            stopped,
        }
    }
}

/// How a runtime [`stopping_slowly`] gives ends its stop once released.
#[derive(Clone, Copy)]
enum Ending {
    Stops,
    Fails,
}

/// A runtime whose shutdown waits until the sender beside its receiver
/// drops, then ends as told.
struct StopsOnceReleased(Receiver<()>, Ending);

impl AcpRuntimeGuard for StopsOnceReleased {
    fn shutdown(&mut self) -> Result<(), String> {
        let _ = self.0.recv();
        match self.1 {
            Ending::Stops => Ok(()),
            Ending::Fails => Err(LATE_STOP_FAILED.to_owned()),
        }
    }
}

/// What a test holds of the runtimes [`stopping_slowly`] gives: none stops
/// until `release` drops, and `stopped` hears each session that was still
/// stopping once the host settled its stop.
struct SlowStops {
    release: Sender<()>,
    stopped: Receiver<SessionId>,
}

fn stopping_slowly(mut params: AcpParams, ending: Ending) -> (AcpParams, SlowStops) {
    let (release, released) = flume::bounded(1);
    let (heard, stopped) = flume::unbounded();
    let resolve = Arc::clone(&params.runtime_resolver);
    params.runtime_resolver = Arc::new(move |cwd| {
        Ok(AcpRuntime {
            guard: Some(Box::new(StopsOnceReleased(released.clone(), ending))),
            ..resolve(cwd)?
        })
    });
    params.stopped = Some(heard);
    (params, SlowStops { release, stopped })
}

/// Whether nothing holds the lease of session `sid` any longer.
fn lease_is_free(sid: &Value) -> bool {
    let id = sid.as_str().unwrap().parse().unwrap();
    SessionLease::acquire(&StateDir::resolve().unwrap(), id).is_ok()
}

/// Clients connecting to one host and sharing its sessions.
struct Host {
    host: AcpHost,
    models: Models,
    projects: Arc<TempDir>,
}

impl Host {
    fn start() -> Self {
        Self::start_with(CONNECTION_BUDGET_BYTES, |models| {
            params(SELECTED_SPEC, models)
        })
    }

    /// A host whose connections each queue at most `budget` unread bytes.
    fn start_with(budget: usize, params: impl FnOnce(&Models) -> AcpParams) -> Self {
        Self::stopping_within(STOP_WITHIN, budget, params)
    }

    /// A host that gives each closing session `within` to stop.
    fn stopping_within(
        within: Duration,
        budget: usize,
        params: impl FnOnce(&Models) -> AcpParams,
    ) -> Self {
        let models = Models::default();
        let storage = StateDir::resolve().unwrap();
        let host = AcpHost::start(
            params(&models),
            storage,
            Discovery::Off,
            budget,
            within,
            None,
        );
        Self {
            host,
            models,
            projects: Arc::new(TempDir::new().unwrap()),
        }
    }

    /// A host serving a front end's tabs, asking it for each tab a client opens through
    /// `tabs`, and telling `activity` what each published session does.
    fn for_tabs(tabs: Option<TabChannel>, activity: Option<ActivitySink>) -> Self {
        Self::for_tabs_with(tabs, activity, STOP_WITHIN, |_| {})
    }

    /// A host serving tabs, as [`Self::for_tabs`] starts one, that gives each closing session
    /// `within` to stop, on the params `adjust` changed.
    fn for_tabs_with(
        tabs: Option<TabChannel>,
        activity: Option<ActivitySink>,
        within: Duration,
        adjust: impl FnOnce(&mut AcpParams),
    ) -> Self {
        Self::serving_tabs(tabs, activity, within, |models| {
            let mut params = params(SELECTED_SPEC, models);
            adjust(&mut params);
            params
        })
    }

    /// A host serving tabs with no front end, on the params `params` builds, where a tab
    /// attaches its session.
    fn tabs_on(params: impl FnOnce(&Models) -> AcpParams) -> Self {
        Self::serving_tabs(None, None, STOP_WITHIN, params)
    }

    fn serving_tabs(
        tabs: Option<TabChannel>,
        activity: Option<ActivitySink>,
        within: Duration,
        params: impl FnOnce(&Models) -> AcpParams,
    ) -> Self {
        let models = Models::default();
        let host = AcpHost::start_as(
            params(&models),
            StateDir::resolve().unwrap(),
            Discovery::Off,
            CONNECTION_BUDGET_BYTES,
            within,
            activity,
            SessionOwnership::Tabs(tabs),
        );
        Self {
            host,
            models,
            projects: Arc::new(TempDir::new().unwrap()),
        }
    }

    /// A client past `initialize`.
    fn connect(&self) -> Client {
        self.connect_as(&json!({}))
    }

    /// A client past an `initialize` that also claimed `capabilities`.
    fn connect_as(&self, capabilities: &Value) -> Client {
        let mut client = self.connect_through(|pipe| pipe);
        client.initialize_as(capabilities);
        client
    }

    /// A client past `initialize` that takes lines of at most `max_line`
    /// bytes, as a browser does.
    fn connect_taking(&self, max_line: usize) -> Client {
        let mut client = self.connect_limited_through(max_line, None, None, |pipe| pipe);
        client.initialize_as(&json!({}));
        client
    }

    /// A client past `initialize` whom its hub names `controller`.
    fn connect_held_by(&self, controller: &str) -> Client {
        let mut client = self.connect_limited_through(
            UNLIMITED_LINE_BYTES,
            Some(controller.into()),
            None,
            |pipe| pipe,
        );
        client.initialize_as(&json!({}));
        client
    }

    /// A client past `initialize` from a hub, held to whatever `policy` says at each message.
    fn connect_under(&self, policy: &Arc<Mutex<ConnectionPolicy>>) -> Client {
        let policy = Arc::clone(policy);
        let source: PolicySource = Arc::new(move || RemotePolicy {
            connection: locked(&policy).clone(),
            paused: false,
            enabled: true,
        });
        let mut client =
            self.connect_limited_through(UNLIMITED_LINE_BYTES, None, Some(source), |pipe| pipe);
        client.initialize_as(&json!({}));
        client
    }

    /// A client the host writes to through what `output` makes of the pipe
    /// the client reads.
    fn connect_through<W: Write + Send + 'static>(
        &self,
        output: impl FnOnce(PipeWriter) -> W,
    ) -> Client {
        self.connect_limited_through(UNLIMITED_LINE_BYTES, None, None, output)
    }

    fn connect_limited_through<W: Write + Send + 'static>(
        &self,
        max_line: usize,
        controller: Option<String>,
        policy: Option<PolicySource>,
        output: impl FnOnce(PipeWriter) -> W,
    ) -> Client {
        let pipes = Pipes::new();
        self.host.connect_for(
            smol::io::BufReader::new(Unblock::new(pipes.server_in)),
            Unblock::new(output(pipes.server_out)),
            max_line,
            controller,
            policy,
        );
        self.client(pipes.input, pipes.frames)
    }

    /// A client past `initialize` that the hub vouches for as its agent
    /// host, holding `controller`.
    fn connect_agent_host(&self, controller: &str) -> Client {
        let pipes = Pipes::new();
        self.host.connect_agent_host(
            smol::io::BufReader::new(Unblock::new(pipes.server_in)),
            Unblock::new(pipes.server_out),
            UNLIMITED_LINE_BYTES,
            controller.into(),
            None,
        );
        let mut client = self.client(pipes.input, pipes.frames);
        client.initialize_as(&json!({}));
        client
    }

    fn client(&self, input: PipeWriter, frames: Receiver<String>) -> Client {
        Client {
            input: Some(input),
            frames,
            next_id: 0,
            models: Arc::clone(&self.models),
            served: None,
            projects: Arc::clone(&self.projects),
        }
    }

    fn shutdown(self) {
        smol::block_on(self.host.shutdown()).unwrap();
    }
}

/// A JSON-RPC client on the other end of the server's pipes.
struct Client {
    input: Option<PipeWriter>,
    frames: Receiver<String>,
    next_id: i64,
    models: Models,
    /// How serving ended, for the one client a stdio loop serves.
    served: Option<Receiver<ServeResult<()>>>,
    projects: Arc<TempDir>,
}

impl Client {
    fn start() -> Self {
        Self::opening_on(SELECTED_SPEC)
    }

    /// A server whose new sessions open on `spec`.
    fn opening_on(spec: &str) -> Self {
        Self::serving(|models| params(spec, models))
    }

    /// A server whose sessions are named after the prompt that opens them.
    fn titling() -> Self {
        Self::serving(|models| titling(params(SELECTED_SPEC, models)))
    }

    fn serving(params: impl FnOnce(&Models) -> AcpParams) -> Self {
        let pipes = Pipes::new();
        let models = Models::default();
        let params = params(&models);
        let storage = StateDir::resolve().unwrap();
        let (served_tx, served) = flume::bounded(1);
        thread::spawn(move || {
            let served = smol::block_on(serve_on(
                params,
                storage,
                smol::io::BufReader::new(Unblock::new(pipes.server_in)),
                Unblock::new(pipes.server_out),
                Discovery::Off,
            ));
            let _ = served_tx.send(served);
        });
        Self {
            input: Some(pipes.input),
            frames: pipes.frames,
            next_id: 0,
            models,
            served: Some(served),
            projects: Arc::new(TempDir::new().unwrap()),
        }
    }

    /// A project directory whose sessions answer from the returned script.
    fn project(&self, name: &str) -> (PathBuf, Script) {
        let cwd = self.projects.path().join(name);
        fs::create_dir_all(&cwd).unwrap();
        let script = script_for(&self.models, &cwd);
        (cwd, script)
    }

    fn send_raw(&mut self, line: &[u8]) {
        let input = self.input.as_mut().expect("input is open");
        input.write_all(line).unwrap();
        input.write_all(b"\n").unwrap();
    }

    fn send(&mut self, message: &Value) {
        self.send_raw(&serde_json::to_vec(message).unwrap());
    }

    fn request(&mut self, method: &str, params: Value) -> i64 {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        id
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.send(&json!({"jsonrpc": "2.0", "method": method, "params": params}));
    }

    fn next(&self) -> Value {
        parse(&self.next_line())
    }

    fn next_line(&self) -> String {
        match self.frames.recv_timeout(FRAME_TIMEOUT) {
            Ok(line) => line,
            Err(RecvTimeoutError::Timeout) => panic!("no frame within {FRAME_TIMEOUT:?}"),
            Err(RecvTimeoutError::Disconnected) => panic!("the server closed its output"),
        }
    }

    /// Every frame up to and including the first that `last` accepts.
    fn until(&self, last: impl Fn(&Value) -> bool) -> Vec<Value> {
        let mut frames = Vec::new();
        loop {
            let frame = self.next();
            let done = last(&frame);
            frames.push(frame);
            if done {
                return frames;
            }
        }
    }

    /// Every frame up to and including the response to `id`.
    fn until_response(&self, id: i64) -> Vec<Value> {
        self.until(|frame| is_response(frame, id))
    }

    fn response(&self, id: i64) -> Value {
        self.until_response(id).pop().unwrap()
    }

    /// The responses to `ids`, in that order whatever order they arrive in.
    fn responses(&self, ids: &[i64]) -> Vec<Value> {
        let mut answered = HashMap::new();
        while answered.len() < ids.len() {
            let frame = self.next();
            if let Some(&id) = ids.iter().find(|&&id| is_response(&frame, id)) {
                answered.insert(id, frame);
            }
        }
        ids.iter().map(|id| answered.remove(id).unwrap()).collect()
    }

    /// Every frame up to the response to `id`, answering each permission
    /// request with the option of kind `answer`.
    fn turn(&mut self, id: i64, answer: &str) -> Vec<Value> {
        let mut frames = Vec::new();
        loop {
            let frame = self.next();
            if frame["method"] == REQUEST_PERMISSION {
                self.answer(&frame, answer);
            }
            let done = is_response(&frame, id);
            frames.push(frame);
            if done {
                return frames;
            }
        }
    }

    /// Answers the permission request `ask` with its option of kind `kind`.
    fn answer(&mut self, ask: &Value, kind: &str) {
        let option = option_of_kind(ask, kind);
        let outcome =
            json!({"outcome": {"outcome": PERMISSION_OUTCOME_SELECTED, "optionId": option}});
        self.send(&json!({"jsonrpc": "2.0", "id": ask["id"], "result": outcome}));
    }

    fn initialize(&mut self) -> Value {
        self.initialize_as(&json!({}))
    }

    fn initialize_as(&mut self, capabilities: &Value) -> Value {
        let mut params = orca_initialize();
        let claimed = params["clientCapabilities"].as_object_mut().unwrap();
        claimed.extend(capabilities.as_object().unwrap().clone());
        let id = self.request(methods::INITIALIZE, params);
        self.response(id)["result"].take()
    }

    /// Opens a session in `cwd` and returns its id and the response, after
    /// checking its commands are announced right behind the response.
    fn open(&mut self, cwd: &Path) -> (Value, Value) {
        let id = self.request(methods::SESSION_NEW, json!({"cwd": cwd, "mcpServers": []}));
        let frames = self.until_response(id);
        assert_eq!(frames.len(), 1, "nothing precedes the response: {frames:?}");
        let mut result = frames[0]["result"].clone();
        assert_eq!(
            update_kind(&self.next()),
            Some(updates::AVAILABLE_COMMANDS),
            "commands follow the response"
        );
        (result["sessionId"].take(), result)
    }

    fn prompt(&mut self, sid: &Value, text: &str) -> i64 {
        self.request(methods::SESSION_PROMPT, prompt_params(sid, text))
    }

    fn cancel(&mut self, sid: &Value) {
        self.notify(methods::SESSION_CANCEL, json!({"sessionId": sid}));
    }

    /// Every frame until the server lets go of this connection's output.
    fn rest(&self) -> Vec<Value> {
        self.rest_lines().iter().map(|line| parse(line)).collect()
    }

    fn rest_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        loop {
            match self.frames.recv_timeout(FRAME_TIMEOUT) {
                Ok(line) => lines.push(line),
                Err(RecvTimeoutError::Disconnected) => return lines,
                Err(RecvTimeoutError::Timeout) => panic!("the server kept the connection open"),
            }
        }
    }

    /// Closes this connection's input and returns every frame written until
    /// the server let go of its output, and how a stdio loop ended.
    fn hang_up(&mut self) -> (ServeResult<()>, Vec<Value>) {
        drop(self.input.take());
        let frames = self.rest();
        let served = self.served.as_ref().map_or(Ok(()), |served| {
            served
                .recv_timeout(FRAME_TIMEOUT)
                .expect("the server ends once its input does")
        });
        (served, frames)
    }

    /// Attaches to `sid` and returns every frame up to the response.
    fn load(&mut self, sid: &Value, cwd: &Path) -> Vec<Value> {
        self.reopen(methods::SESSION_LOAD, sid, cwd)
    }

    /// Reopens `sid` with `method` and returns every frame up to the response.
    fn reopen(&mut self, method: &str, sid: &Value, cwd: &Path) -> Vec<Value> {
        let id = self.request(
            method,
            json!({"sessionId": sid, "cwd": cwd, "mcpServers": []}),
        );
        self.until_response(id)
    }
}

mod methods {
    pub(super) const INITIALIZE: &str = "initialize";
    pub(super) const SESSION_NEW: &str = "session/new";
    pub(super) const SESSION_PROMPT: &str = "session/prompt";
    pub(super) const SESSION_CANCEL: &str = "session/cancel";
    pub(super) const SESSION_LOAD: &str = "session/load";
    pub(super) const SESSION_RESUME: &str = "session/resume";
    pub(super) const SESSION_LIST: &str = "session/list";
    pub(super) const SESSION_FORK: &str = "session/fork";
    pub(super) const SESSION_CLOSE: &str = "session/close";
    pub(super) const SESSION_DELETE: &str = "session/delete";
    pub(super) const SESSION_SET_CONFIG_OPTION: &str = "session/set_config_option";
    pub(super) const SESSION_REWIND: &str = "_caudra/session/rewind";
    pub(super) const SESSION_REWOUND: &str = "_caudra/session/rewound";
    pub(super) const SESSION_BOUNDARY: &str = "_caudra/session/boundary";
    pub(super) const SESSION_FORK_BEFORE: &str = "_caudra/session/fork";
    pub(super) const SESSION_RETRY: &str = "_caudra/session/retry";
    pub(super) const SESSION_RENAME: &str = "_caudra/session/rename";
    pub(super) const SESSION_RENAMED: &str = "_caudra/session/renamed";
    pub(super) const TASK_GUIDE: &str = "_caudra/task/guide";
    pub(super) const TASK_LIST: &str = "_caudra/task/list";
    pub(super) const TASK_TRANSCRIPT: &str = "_caudra/task/transcript";
    pub(super) const EVENT: &str = "_caudra/event";
}

mod updates {
    pub(super) const AGENT_MESSAGE_CHUNK: &str = "agent_message_chunk";
    pub(super) const USER_MESSAGE_CHUNK: &str = "user_message_chunk";
    pub(super) const USAGE: &str = "usage_update";
    pub(super) const TOOL_CALL: &str = "tool_call";
    pub(super) const TOOL_CALL_UPDATE: &str = "tool_call_update";
    pub(super) const AVAILABLE_COMMANDS: &str = "available_commands_update";
    pub(super) const CONFIG_OPTION: &str = "config_option_update";
    pub(super) const CURRENT_MODE: &str = "current_mode_update";
    pub(super) const SUBAGENT: &str = "subagent_update";
    pub(super) const SESSION_INFO: &str = "session_info_update";
    pub(super) const PLAN: &str = "plan";
}

fn parse(line: &str) -> Value {
    serde_json::from_str(line).expect("every frame is JSON")
}

fn is_response(frame: &Value, id: i64) -> bool {
    frame["id"] == id && frame.get("method").is_none()
}

fn update_kind(frame: &Value) -> Option<&str> {
    if frame["method"] != SESSION_UPDATE {
        return None;
    }
    frame["params"]["update"]["sessionUpdate"].as_str()
}

fn option_of_kind<'a>(request: &'a Value, kind: &str) -> &'a Value {
    let options = request["params"]["options"].as_array().unwrap();
    &options
        .iter()
        .find(|option| option["kind"] == kind)
        .unwrap_or_else(|| panic!("no {kind} option in {request}"))["optionId"]
}

fn prompt_params(sid: &Value, text: &str) -> Value {
    json!({"sessionId": sid, "prompt": [{"type": "text", "text": text}]})
}

/// What Orca sends: no file system, no terminal, nothing optional.
fn orca_initialize() -> Value {
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "clientCapabilities": {
            "fs": {"readTextFile": false, "writeTextFile": false},
            "terminal": false,
        },
        "clientInfo": {"name": "orca", "version": "1"},
    })
}

mod tests {
    use std::cell::Cell;
    use std::fs::File;
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::{Duration, Instant};
    use std::{env, fs, io, slice, thread};

    use agent_client_protocol_schema::v1::ErrorCode;
    use caudra_agent::StoredSession;
    use caudra_agent::agent::mention_preamble::test_support::pdf_bytes;
    use caudra_agent::headless::PickHold;
    use caudra_agent::prompt::PLAN_MODE_MARKER;
    use caudra_agent::restart::{NUDGE_OPEN, is_held_notice};
    use caudra_agent::session::hooks::{TOOL_DONE, TOOL_START, TURN_END, TURN_START};
    use caudra_agent::session::persist::SessionWriter;
    use caudra_agent::tools::ToolRegistry;
    use caudra_agent::worktree::CLOSING_WITHIN;
    use caudra_config::ResumeInterrupted;
    use caudra_providers::model::Model;
    use caudra_providers::pdf::PDF_PAGES_OVER_BUDGET;
    use caudra_providers::{
        ContentBlock, DOCUMENT_UNREADABLE_PREFIX, DocumentSource, HistoryItemKind, Message,
        PDF_MEDIA_TYPE, ThinkingConfig, TokenUsage,
    };
    use caudra_storage::StateDir;
    use caudra_storage::background::{StoredTranscript, TaskRecord, TranscriptWrite};
    use caudra_storage::id::{MessageId, SessionId as CaudraSessionId, SessionRef};
    use caudra_storage::now_epoch;
    use caudra_storage::prefs::SelectionPrefs;
    use caudra_storage::sessions::{
        OpenSession, RuntimeRetry, SESSIONS_DB_LOCK_FILE, SessionDatabase, StoredMode,
        StoredOpenRun, set_eager_load_limit,
    };
    use caudra_storage::spaces::GENERAL;
    use caudra_storage::usage_ledger::{LedgerPurpose, UsageLedger, UsageSlice};
    use flume::Sender;
    use serde_json::{Value, json};
    use smol::{Timer, future};
    use tempfile::TempDir;
    use test_case::test_case;
    use url::Url;

    use super::{
        Client, Ending, FAKE_API_KEY, FRAME_TIMEOUT, HeardHooks, HeldStart, Host, INPUT_TOKENS,
        Models, OUTPUT_TOKENS, PROTOCOL_VERSION, REQUEST_PERMISSION, Reply, SESSION_ID_FIELD,
        SESSION_TITLE, SESSION_UPDATE, SUBAGENT_PROMPT, Script, SlowStops, StopsReadingAt,
        delegated, delegating, hooked, is_response, isolated, isolated_with, lease_is_free,
        methods, option_of_kind, orca_initialize, params, parse, prompt_params, reading_files,
        resuming_interrupted, script_for, stopping_slowly, titling, update_kind, updates,
        viewing_images, writing_files,
    };
    use crate::asks::CLIENT_PLAN_CHOICE;
    use crate::btw::{BTW_ASK, BTW_CANCEL, BTW_ENDED, BTW_STARTED, BTW_UPDATE, STILL_ANSWERING};
    use crate::changes::{
        DIFF, MAX_DIFF_BYTES, SESSION_CHANGES, SESSION_CHANGES_DIFF, TOO_LARGE, UNKNOWN_TURN,
    };
    use crate::child_work::{
        CLIENT_CHILD_SESSIONS, CLIENT_CHILD_WORK, SUBAGENT_CANCEL, SUBAGENT_FINISHED,
        SUBAGENT_SPAWNED,
    };
    use crate::claims::{IdleClose, SESSION_CLOSED_METHOD};
    use crate::dispatch::{SESSION_CANCEL_FENCED, SESSION_SET_MODE};
    use crate::errors::{
        BEING_REMOVED, DATA_DETAILS, DATA_KIND, LIMIT_REFUSED_KIND, PROMPT_ACTIVE, SHUTTING_DOWN,
        START_FAILED, STILL_STOPPING, TRY_AGAIN_ERROR_CODE,
    };
    use crate::lifecycle::{
        META_INTERRUPTED, META_INTERRUPTION_OPEN, META_LEAVE_INTERRUPTED, META_MODEL, StartStep,
    };
    use crate::methods::{MODE_BUILD, MODE_PLAN};
    use crate::outbound::shape::NOT_SHOWN_IN_THE_BROWSER;
    use crate::outbound::{
        CANCEL_REQUEST_METHOD, INTERRUPTION_ENDED_METHOD, REQUEST_RESOLVED_METHOD,
        TURN_ENDED_METHOD, TURN_STARTED_METHOD,
    };
    use crate::prompt_queue::{QUEUE_ADMISSION, QUEUE_CHANGED, QUEUE_LIST};
    use crate::restore::replay_stored;
    use crate::server::{
        AcpHost, CONNECTION_BUDGET_BYTES, Hosting, Incoming, Open, Server, TabParams,
    };
    use crate::session::{BINARY_RESOURCE, META_IN_FORCE};
    use crate::task_queue::{
        CLIENT_TASK_QUEUE, TASK_QUEUE_CHANGED, TASK_QUEUE_FEATURE, TASK_QUEUE_LIST,
    };
    use crate::tasks::SNAPSHOT_ID_FIELD;
    use crate::test_support::{
        CANCELLED, CountingGuard, FAST_SPEC, GUARD_PANICKED, GUARD_REFUSED, HeldStarts,
        OFFLINE_SPEC, PDF_DATA, PDF_NAME, PDF_QUESTION, PLAN_FILE, PanickingGuard, RefusingGuard,
        SELECTED_SPEC, TestServer, ZIP_MIME, blob_block, history_items, stored_local_plan,
    };
    use crate::translate::{META_DOCUMENTS, META_NAMESPACE};
    use crate::transport::MAX_LINE_BYTES;
    use crate::turn::{
        DELIVERY_INTERRUPT, DELIVERY_QUEUE, DELIVERY_STEER, META_DELIVERY, META_MESSAGE_ID,
        META_PLAN_CHOICE, META_RUN_ID, PLAN_CHOICE_STOP,
    };
    use crate::{AcpParams, AcpRuntime, AcpRuntimeGuard, locked};

    const PROJECT: &str = "project";
    const SIDE_SPEND_GOAL: &str = "Finish the change";
    const SIDE_QUESTIONS: u64 = 2;
    const SIDE_SPEND_COUNTED: &str =
        "each ACP side question counts once toward the goal and autopilot";
    const OTHER_PROJECT: &str = "other";
    const LINKED_PROJECT: &str = "linked";
    const NESTED_DIR: &str = "src/nested";
    const RAN_AFTER_CLOSE: &str = "a prompt the host got after the close must never run";
    const LEASE_KEPT: &str = "a session closed for a removal must let go of its lease";
    const CLAIMED_WHILE_STOPPING: &str = "a stopping host must refuse a new claim";
    const SHORT_STOP: Duration = Duration::from_millis(50);
    const STOPPING_LEASE_FREED: &str = "a session still stopping must keep its lease";
    const STOPPED_AFTER_LATE_FAILURE: &str =
        "a shutdown must fail while a runtime whose late stop failed still runs";
    const STOPPED_WHILE_STOPPING: &str = "a shutdown must fail while a session is still stopping, so the server keeps its signs of running";
    const TURN_UNSTARTED: &str = "a turn's start asks the storage writer for a pass";
    const TURN_UNSAVED: &str = "a turn's end asks the storage writer for a pass";
    const LOST_AT_STOP: &str =
        "what a session handed its storage writer must be on disk once the host stopped";
    const RESOLVED_WHEN_ASKED: &str =
        "a claim must resolve its path once awaited, never while its caller holds the host";
    const PROMPT: &str = "rename foo to bar";
    const AFTER_THE_CRASH: &str = "where were we?";
    const RESUMED_ONCE: &str = "a crashed session must resume on its own, once";
    const AUTOMATIC_RESUME_LEFT: &str =
        "a resume that leaves the notice must hold the automatic resume for a client's run";
    const REPLY: &str = "Renamed.";
    /// What a browser connection takes in one line here: far below a real
    /// browser's, which splits alike, so a prompt over a few of them replays
    /// well within [`FRAME_TIMEOUT`] on a loaded host.
    const BROWSER_LINE_BYTES: usize = 256 * 1024;
    /// Over three browser lines, yet under what storage keeps of one message.
    const LONG_PROMPT_BYTES: usize = 3 * BROWSER_LINE_BYTES;
    const LONG_PROMPT_LINE: &str = "a line of a prompt pasted whole, \"quoted\", é\n";
    /// Base64 of an image over the browser's limit, yet under what storage
    /// keeps of one.
    const LARGE_IMAGE_BASE64_BYTES: usize = 12 * 1024 * 1024;
    const IMAGE_BASE64_CHARACTER: &str = "A";
    const PNG_MIME: &str = "image/png";
    const OTHER_REPLY: &str = "Nothing to rename.";
    const STEER: &str = "and rename baz too";
    const QUEUED: &str = "then rename qux";
    const EDITED: &str = "rename qux instead";
    const RETRIED_REPLY: &str = "Renamed again.";
    /// Lets a Claude model resolve as one that reads PDFs; nothing is sent with it.
    const ANTHROPIC_KEY_ENV: &str = "ANTHROPIC_API_KEY";
    /// `%PDF-1.7\n` and `<< /Type /Page >>\n` in base64. Each is a whole
    /// number of three-byte groups, so their encodings join into a PDF's.
    const PDF_HEADER_BASE64: &str = "JVBERi0xLjcK";
    const PAGE_OBJECT_BASE64: &str = "PDwgL1R5cGUgL1BhZ2UgPj4K";
    const LINKED_PDF: &str = "spec.pdf";
    const LINKED_PDF_PAGES: usize = 2;
    /// The block types a rewound prompt that linked a PDF comes back as.
    const REWOUND_LINKED_PDF: [&str; 3] = ["text", "resource_link", "resource"];
    const USER_TITLE: &str = "Renaming foo across the tree";
    const BTW_QUESTION: &str = "why bar and not baz?";
    const TEXT_STEP: &str = "text";
    const BTW_FOLLOW_UP: &str = "and qux?";
    const BTW_ANSWER: &str = "Bar was the name the issue asked for.";
    const DEVICE: &str = "Pixel 8";
    const UNNAMED_CONTROLLER: &str = "ACP ";
    const GUIDANCE: &str = "Skip the generated files.";
    const GUIDANCE_QUEUED: &str = "queued";
    const GUIDANCE_QUEUED_EVENT: &str = "task_guidance_queued";
    const UNDELIVERED_GUIDANCE: &str = "undelivered_guidance";
    const STRUCTURED_OUTPUT: &str = "caudra/structuredOutput";
    const AGENT_KIND: &str = "agent";
    const SUCCEEDED: &str = "succeeded";
    const TRANSCRIPT_SAVED_EVENT: &str = "task_transcript_saved";
    const FROM_END: &str = "end";
    /// Fields whose values differ from run to run.
    const VOLATILE_FIELDS: [&str; 7] = [
        "sessionId",
        "controller",
        "messageId",
        "promptId",
        "durationMs",
        "updatedAt",
        "version",
    ];
    const CWD_MASK: &str = "<cwd>";
    const EXE_MASK: &str = "<exe>";
    const BLESS_ENV: &str = "CAUDRA_ACP_BLESS";
    const GOLDEN_STDIO_PATH: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/testdata/stdio_conversation.jsonl"
    );
    const GOLDEN_STDIO_RELOAD_PATH: &str =
        concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/stdio_reload.jsonl");
    const RELOADS: usize = 2;
    const CLIENT_PROMPT_ID: &str = "client-prompt-1";
    const STEER_PROMPT_ID: &str = "client-prompt-2";
    const TOOL_ID: &str = "toolu_guarded";
    const VIEW_IMAGE_ID: &str = "toolu_view_image";
    const SESSION_IMAGE: &str = "session-image.png";
    const ONE_PIXEL_PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
        0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0x64,
        0x60, 0xf8, 0x5f, 0x0f, 0x00, 0x02, 0x87, 0x01, 0x80, 0xeb, 0x47, 0xba, 0x92, 0x00, 0x00,
        0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];
    const TASK_CALL_ID: &str = "toolu_task";
    const RUNNING: &str = "running";
    const IDLE: &str = "idle";
    const END_TURN: &str = "end_turn";
    const COMPLETED: &str = "completed";
    const FAILED: &str = "failed";
    /// The continued subagent's turn, and the turn its parent may be woken
    /// to for each of the subagent's two ends.
    const CONTINUATION_REPLIES: usize = 3;
    /// The turn's call delegating to a background subagent, the turn going on, and the subagent.
    const BUILD_WORK_REQUESTS: usize = 3;
    /// The parent's turn after it delegates, and the subagent's first request.
    const BACKGROUND_TURN_REQUESTS: usize = 2;
    /// The run that reports a finished subagent, and the prompt's.
    const REPORT_THEN_PROMPT_REQUESTS: usize = 2;
    const APPLIED: &str = "applied";
    const ALLOW_ONCE: &str = "allow_once";
    const REJECT_ONCE: &str = "reject_once";
    const RESOURCE_NOT_FOUND: i64 = -32002;
    const INVALID_REQUEST: i64 = -32600;
    const UNKNOWN_SESSION: &str = "no-such-session";
    const LOGIN_METHOD: &str = "caudra-login";
    const SESSION_CAPABILITIES: [&str; 5] = ["list", "delete", "fork", "resume", "close"];
    const MODEL_CATEGORY: &str = "model";
    const THOUGHT_LEVEL_CATEGORY: &str = "thought_level";
    const EFFORT_LEVEL: &str = "low";
    /// Out of the range the client numbers its own requests from.
    const OVERSIZED_ID: i64 = 9_000;
    const START_ID: i64 = 1;
    const GARBAGE: &[u8] = b"{ this is not json";
    const SMALL_BUDGET_BYTES: usize = 64 * 1024;
    const LOAD_IDS: [i64; 3] = [41, 42, 43];
    const BLOCKING_MAX_THREADS_ENV: &str = "BLOCKING_MAX_THREADS";
    /// The blocking pool's size in a test that runs more starts than that.
    const POOL_THREADS: usize = 2;
    const NO_THREAD: &str = "no thread for this start";
    const START_PANIC: &str = "this start broke";

    fn kinds(frames: &[Value]) -> Vec<&str> {
        frames.iter().filter_map(update_kind).collect()
    }

    fn position(frames: &[Value], found: impl Fn(&Value) -> bool) -> usize {
        frames
            .iter()
            .position(found)
            .unwrap_or_else(|| panic!("frame missing from {frames:#?}"))
    }

    fn option<'a>(options: &'a Value, field: &str, value: &str) -> &'a Value {
        options
            .as_array()
            .unwrap()
            .iter()
            .find(|option| option[field] == value)
            .unwrap_or_else(|| panic!("no option with {field} {value} in {options}"))
    }

    fn set_option(client: &mut Client, sid: &Value, config: &Value, value: &str) -> Vec<Value> {
        let id = client.request(
            methods::SESSION_SET_CONFIG_OPTION,
            json!({"sessionId": sid, "configId": config, "value": value}),
        );
        client.until_response(id)
    }

    /// A session that answered one prompt, so it is stored.
    fn prompted(client: &mut Client, cwd: &Path, script: &Script) -> Value {
        let (sid, _) = client.open(cwd);
        script.reply(Reply::Text(REPLY));
        let id = client.prompt(&sid, PROMPT);
        assert_eq!(client.response(id)["result"]["stopReason"], END_TURN);
        sid
    }

    #[test_case(true; "publish before success")]
    #[test_case(false; "publication failed")]
    fn a_session_holder_keeps_its_one_lease_until_stopped(published: bool) {
        isolated(|| {
            let models = Models::default();
            let (send, received) = flume::unbounded();
            let host = Host {
                host: crate::session_holder(
                    params(SELECTED_SPEC, &models),
                    StateDir::resolve().unwrap(),
                    None,
                    Arc::new(move |open| {
                        send.send(open).unwrap();
                        if published {
                            Ok(())
                        } else {
                            Err(START_FAILED.into())
                        }
                    }),
                ),
                models,
                projects: Arc::new(TempDir::new().unwrap()),
            };
            let mut client = host.connect();
            let (cwd, _script) = client.project(PROJECT);
            let new = json!({"cwd": cwd, "mcpServers": []});
            let id = client.request(methods::SESSION_NEW, new.clone());
            let response = client.response(id);
            let open = received.try_recv().unwrap();
            let sid = json!(open.id.to_string());
            if !published {
                assert!(response["error"].is_object());
                host.shutdown();
                assert!(lease_is_free(&sid));
                return;
            }
            assert_eq!(response["result"]["sessionId"], sid);
            let id = client.request(methods::SESSION_NEW, new);
            assert!(client.response(id)["error"].is_object());
            let id = client.request(methods::SESSION_CLOSE, json!({"sessionId": sid}));
            assert!(client.response(id)["result"].is_object());
            let status = smol::block_on(host.host.holder_status(true, true)).unwrap();
            assert_eq!(status.viewers, 0);
            assert!(!status.stopped);
            let resumed = client.reopen(methods::SESSION_RESUME, &sid, &cwd);
            assert!(resumed.last().unwrap()["result"].is_object());
            assert!(received.is_empty());
            let _ = client.hang_up();
            assert!(!lease_is_free(&sid));
            assert!(
                smol::block_on(host.host.holder_status(true, false))
                    .unwrap()
                    .stopped
            );
            assert!(smol::block_on(host.host.holder_status(false, false)).is_none());
            let reopened = host.host.open_native(
                Open::Load {
                    session: open.id,
                    cwd,
                },
                TabParams::default(),
            );
            assert!(smol::block_on(reopened).is_err());
            host.shutdown();
            assert!(lease_is_free(&sid));
        });
    }

    #[test]
    fn initialize_advertises_what_clients_build_on() {
        isolated(|| {
            let mut client = Client::start();
            let result = client.initialize();
            assert_eq!(result["protocolVersion"], PROTOCOL_VERSION);
            let capabilities = &result["agentCapabilities"];
            assert_eq!(capabilities["loadSession"], true);
            for capability in SESSION_CAPABILITIES {
                assert!(
                    capabilities["sessionCapabilities"][capability].is_object(),
                    "{capability} missing from {capabilities}"
                );
            }
            assert_eq!(capabilities["promptCapabilities"]["embeddedContext"], true);
            assert_eq!(capabilities["_meta"]["caudra"]["steering"], true);
            assert_eq!(result["authMethods"][0]["id"], LOGIN_METHOD);
            assert_eq!(result["_meta"]["caudra"]["defaultModel"], SELECTED_SPEC);
        });
    }

    #[test]
    fn a_new_session_opens_on_the_model_its_client_chose() {
        isolated(|| {
            let mut client = Client::start();
            client.initialize();
            let (cwd, _script) = client.project(PROJECT);

            let id = client.request(
                methods::SESSION_NEW,
                json!({"cwd": cwd, "mcpServers": [], "_meta": {META_NAMESPACE: {META_MODEL: OFFLINE_SPEC}}}),
            );
            let result = client.response(id)["result"].take();

            let model = option(&result["configOptions"], "category", MODEL_CATEGORY);
            assert_eq!(model["currentValue"], OFFLINE_SPEC);
        });
    }

    #[test_case(Some(CLIENT_PROMPT_ID) ; "client_prompt_id")]
    #[test_case(None ; "generated_prompt_id")]
    fn a_text_reply_streams_its_chunk_and_usage_before_end_turn(prompt_id: Option<&str>) {
        isolated(|| {
            let mut client = Client::start();
            client.initialize();
            let (cwd, script) = client.project(PROJECT);
            let (sid, _) = client.open(&cwd);
            script.reply(Reply::Text(REPLY));
            let mut params = prompt_params(&sid, PROMPT);
            if let Some(prompt_id) = prompt_id {
                params["_meta"] = json!({"promptId": prompt_id});
            }
            let id = client.request(methods::SESSION_PROMPT, params);

            let frames = client.until_response(id);

            assert_eq!(
                kinds(&frames),
                [updates::AGENT_MESSAGE_CHUNK, updates::USAGE]
            );
            assert_eq!(frames.len(), 3, "{frames:#?}");
            let chunk = &frames[0]["params"];
            assert_eq!(chunk["sessionId"], sid);
            assert_eq!(chunk["update"]["content"]["text"], REPLY);
            assert!(chunk["update"]["messageId"].is_string(), "{chunk}");
            let turn_id = &chunk["_meta"]["caudra"]["promptId"];
            if let Some(prompt_id) = prompt_id {
                assert_eq!(turn_id, prompt_id);
            }
            assert_eq!(frames[1]["params"]["_meta"]["caudra"]["promptId"], *turn_id);
            let result = &frames[2]["result"];
            assert_eq!(result["stopReason"], END_TURN);
            assert_eq!(result["_meta"]["caudra"]["promptId"], *turn_id);
            assert_eq!(result["usage"]["inputTokens"], INPUT_TOKENS);
            assert_eq!(result["usage"]["outputTokens"], OUTPUT_TOKENS);
        });
    }

    #[test]
    fn a_tool_call_waits_for_permission_then_completes() {
        isolated(|| {
            let mut client = Client::start();
            client.initialize();
            let (cwd, script) = client.project(PROJECT);
            let (sid, _) = client.open(&cwd);
            script.reply(Reply::Tool { id: TOOL_ID });
            script.reply(Reply::Text(REPLY));
            let id = client.prompt(&sid, PROMPT);

            let frames = client.turn(id, ALLOW_ONCE);

            let announced = position(&frames, |frame| {
                update_kind(frame) == Some(updates::TOOL_CALL)
                    && frame["params"]["update"]["toolCallId"] == TOOL_ID
            });
            let asked = position(&frames, |frame| frame["method"] == REQUEST_PERMISSION);
            assert_eq!(frames[asked]["params"]["toolCall"]["toolCallId"], TOOL_ID);
            assert_eq!(frames[asked]["params"]["sessionId"], sid);
            let completed = position(&frames, |frame| {
                update_kind(frame) == Some(updates::TOOL_CALL_UPDATE)
                    && frame["params"]["update"]["status"] == COMPLETED
            });
            let replied = position(&frames, |frame| {
                update_kind(frame) == Some(updates::AGENT_MESSAGE_CHUNK)
            });
            // The ask carries the call's own title and input, so it can come
            // before the call is announced, which waits for the go-ahead.
            assert!(
                asked < announced && announced < completed && completed < replied,
                "{frames:#?}"
            );
            assert_eq!(frames.last().unwrap()["result"]["stopReason"], END_TURN);
        });
    }

    /// One server runs sessions in many directories, so a relative path names
    /// a file in the session's, never in the directory the server runs in.
    #[test]
    fn a_relative_tool_path_resolves_in_the_session_directory() {
        isolated(|| {
            let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
                viewing_images(params(SELECTED_SPEC, models))
            });
            let mut client = host.connect();
            let (cwd, script) = client.project(PROJECT);
            assert_ne!(env::current_dir().unwrap(), cwd);
            fs::write(cwd.join(SESSION_IMAGE), ONE_PIXEL_PNG).unwrap();
            let (sid, _) = client.open(&cwd);
            script.reply(Reply::ViewImage {
                id: VIEW_IMAGE_ID,
                path: SESSION_IMAGE,
            });
            script.reply(Reply::Text(REPLY));
            let id = client.prompt(&sid, PROMPT);

            client.turn(id, ALLOW_ONCE);
            let result = script
                .last_sent()
                .iter()
                .flat_map(|message| &message.content)
                .find_map(|block| match block {
                    ContentBlock::ToolResult {
                        tool_use_id,
                        content,
                        is_error,
                        ..
                    } if tool_use_id == VIEW_IMAGE_ID => Some((content.clone(), *is_error)),
                    _ => None,
                })
                .expect("the model got the image's result");
            host.shutdown();

            assert!(!result.1, "{}", result.0);
            assert!(
                result.0.starts_with(&format!("[image: {SESSION_IMAGE} ")),
                "{}",
                result.0
            );
        });
    }

    /// No TUI runs an ACP client's session, so the session fires its own hooks: each turn and
    /// tool once, in order, in the session's directory.
    #[test]
    fn an_acp_session_fires_its_hooks_once_per_turn_and_tool() {
        isolated(|| {
            let hooks = Arc::new(HeardHooks::default());
            let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
                hooked(params(SELECTED_SPEC, models), &hooks)
            });
            let mut client = host.connect();
            let (cwd, script) = client.project(PROJECT);
            let (sid, _) = client.open(&cwd);
            script.reply(Reply::Tool { id: TOOL_ID });
            script.reply(Reply::Text(REPLY));
            let id = client.prompt(&sid, PROMPT);

            client.turn(id, ALLOW_ONCE);
            host.shutdown();

            let heard = locked(&hooks.0).clone();
            let events: Vec<&str> = heard.iter().map(|(event, _)| event.as_str()).collect();
            assert_eq!(events, [TURN_START, TOOL_START, TOOL_DONE, TURN_END]);
            let session_dir = fs::canonicalize(&cwd).unwrap();
            assert!(
                heard.iter().all(|(_, dir)| dir
                    .as_ref()
                    .is_some_and(|dir| fs::canonicalize(dir).unwrap() == session_dir)),
                "{heard:?}"
            );
        });
    }

    #[test]
    fn a_cancel_mid_turn_withdraws_the_ask_and_fails_the_open_tool() {
        isolated(|| {
            let mut client = Client::start();
            client.initialize();
            let (cwd, script) = client.project(PROJECT);
            let (sid, _) = client.open(&cwd);
            script.reply(Reply::Tool { id: TOOL_ID });
            let id = client.prompt(&sid, PROMPT);
            let asked = client
                .until(|frame| frame["method"] == REQUEST_PERMISSION)
                .pop()
                .unwrap();

            client.cancel(&sid);
            let frames = client.until_response(id);

            position(&frames, |frame| {
                frame["method"] == CANCEL_REQUEST_METHOD
                    && frame["params"]["requestId"] == asked["id"]
            });
            position(&frames, |frame| {
                update_kind(frame) == Some(updates::TOOL_CALL_UPDATE)
                    && frame["params"]["update"]["toolCallId"] == TOOL_ID
                    && frame["params"]["update"]["status"] == FAILED
            });
            assert_eq!(frames.last().unwrap()["result"]["stopReason"], CANCELLED);

            script.reply(Reply::Text(REPLY));
            let next = client.prompt(&sid, PROMPT);
            assert_eq!(client.response(next)["result"]["stopReason"], END_TURN);
        });
    }

    /// A todo list streams into the plan an item at a time, and a list the
    /// call never stored is withdrawn when its turn ends.
    #[test]
    fn a_streaming_todo_list_updates_the_plan_and_a_cancel_withdraws_it() {
        const TODO_ID: &str = "toolu_todos";
        const FIRST: &str = "Read the parser";
        const FRAGMENTS: &[&str] = &[
            r#"{"todos": [{"content": "Read the parser", "status": "completed"}"#,
            r#", {"content": "Write the rea"#,
        ];
        let entries = |frame: &Value| -> Vec<String> {
            frame["params"]["update"]["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|entry| entry["content"].as_str().unwrap().to_owned())
                .collect()
        };
        isolated(|| {
            let mut client = Client::start();
            client.initialize();
            let (cwd, script) = client.project(PROJECT);
            let (sid, _) = client.open(&cwd);
            script.reply(Reply::StreamingTodos {
                id: TODO_ID,
                fragments: FRAGMENTS,
            });
            let id = client.prompt(&sid, PROMPT);
            let drafted = client
                .until(|frame| update_kind(frame) == Some(updates::PLAN))
                .pop()
                .unwrap();
            assert_eq!(entries(&drafted), [FIRST], "only closed items are sent");

            client.cancel(&sid);
            let frames = client.until_response(id);
            let withdrawn = position(&frames, |frame| update_kind(frame) == Some(updates::PLAN));
            assert!(entries(&frames[withdrawn]).is_empty(), "{frames:#?}");
            assert_eq!(frames.last().unwrap()["result"]["stopReason"], CANCELLED);
        });
    }

    #[test]
    fn concurrent_sessions_get_only_their_own_updates() {
        isolated(|| {
            let mut client = Client::start();
            client.initialize();
            let (cwd, script) = client.project(PROJECT);
            let (other_cwd, other_script) = client.project(OTHER_PROJECT);
            let (sid, _) = client.open(&cwd);
            let (other_sid, _) = client.open(&other_cwd);
            let first = client.prompt(&sid, PROMPT);
            let second = client.prompt(&other_sid, PROMPT);
            script.requested();
            other_script.requested();

            other_script.reply(Reply::Text(OTHER_REPLY));
            let other_frames = client.until_response(second);
            script.reply(Reply::Text(REPLY));
            let frames = client.until_response(first);

            for (frames, sid, reply) in [
                (&other_frames, &other_sid, OTHER_REPLY),
                (&frames, &sid, REPLY),
            ] {
                let updates: Vec<&Value> = frames
                    .iter()
                    .filter(|frame| update_kind(frame).is_some())
                    .collect();
                assert!(!updates.is_empty());
                for update in updates {
                    assert_eq!(update["params"]["sessionId"], *sid, "{update}");
                }
                let chunk = position(frames, |frame| {
                    update_kind(frame) == Some(updates::AGENT_MESSAGE_CHUNK)
                });
                assert_eq!(frames[chunk]["params"]["update"]["content"]["text"], reply);
                assert_eq!(frames.last().unwrap()["result"]["stopReason"], END_TURN);
            }
        });
    }

    #[test]
    fn a_prompt_to_an_unknown_session_is_not_found() {
        isolated(|| {
            let mut client = Client::start();
            client.initialize();
            let id = client.prompt(&json!(UNKNOWN_SESSION), PROMPT);
            assert_eq!(client.response(id)["error"]["code"], RESOURCE_NOT_FOUND);
        });
    }

    #[test]
    fn a_second_prompt_to_a_busy_session_is_refused() {
        isolated(|| {
            let mut client = Client::start();
            client.initialize();
            let (cwd, script) = client.project(PROJECT);
            let (sid, _) = client.open(&cwd);
            script.reply(Reply::Hang);
            let running = client.prompt(&sid, PROMPT);
            script.requested();

            let refused = client.prompt(&sid, PROMPT);
            assert_eq!(client.response(refused)["error"]["code"], INVALID_REQUEST);

            client.cancel(&sid);
            assert_eq!(client.response(running)["result"]["stopReason"], CANCELLED);
        });
    }

    #[test]
    fn a_cancelled_compaction_reports_cancelled_and_keeps_the_conversation() {
        const COMPACT: &str = "/compact";
        const COMPACTION_UPDATE: &str = "compaction_update";
        const IN_PROGRESS: &str = "in_progress";
        const COMPACTION_CANCELLED: &str = "cancelled";
        const KEPT: &str = "a cancelled compaction must leave the conversation unsummarized";
        isolated(|| {
            let mut client = Client::start();
            client.initialize_as(&json!({"session": {"compaction": {}}}));
            let (cwd, script) = client.project(PROJECT);
            let sid = prompted(&mut client, &cwd, &script);
            script.reply(Reply::Hang);
            let compact = client.prompt(&sid, COMPACT);
            script.requested();

            client.cancel(&sid);
            let frames = client.until_response(compact);
            let statuses: Vec<&str> = frames
                .iter()
                .filter(|frame| update_kind(frame) == Some(COMPACTION_UPDATE))
                .filter_map(|frame| frame["params"]["update"]["status"].as_str())
                .collect();
            assert_eq!(statuses, [IN_PROGRESS, COMPACTION_CANCELLED]);
            assert_eq!(frames.last().unwrap()["result"]["stopReason"], CANCELLED);

            script.reply(Reply::Text(REPLY));
            let next = client.prompt(&sid, PROMPT);
            assert_eq!(client.response(next)["result"]["stopReason"], END_TURN);
            assert!(
                !script
                    .last_sent()
                    .iter()
                    .any(|message| message.is_compaction_summary),
                "{KEPT}"
            );
        });
    }

    fn keyed_prompt(sid: &Value, group: MessageId) -> Value {
        let mut params = prompt_params(sid, PROMPT);
        params["_meta"] = json!({META_NAMESPACE: {META_MESSAGE_ID: group}});
        params
    }

    #[test_case(false ; "while_running")]
    #[test_case(true ; "while_queued")]
    fn a_resent_prompt_waits_for_the_original_turn(queued: bool) {
        isolated(|| {
            let host = Host::start();
            let mut sender = host.connect();
            let mut resender = host.connect();
            let (cwd, script) = sender.project(PROJECT);
            let (sid, _) = sender.open(&cwd);
            resender.load(&sid, &cwd);
            let group = MessageId::generate();
            let mut original = keyed_prompt(&sid, group);
            if queued {
                sender.prompt(&sid, STEER);
                script.requested();
                original["_meta"][META_NAMESPACE][META_DELIVERY] = json!(DELIVERY_QUEUE);
            }
            let first = sender.request(methods::SESSION_PROMPT, original);
            if queued {
                sender.until(|f| {
                    f["method"] == QUEUE_CHANGED
                        && f["params"]["items"][0][META_MESSAGE_ID] == json!(group)
                });
            } else {
                script.requested();
            }

            let duplicate = resender.request(methods::SESSION_PROMPT, keyed_prompt(&sid, group));
            let fence = resender.request(QUEUE_LIST, json!({"sessionId": sid}));
            let waiting = resender.until_response(fence);
            assert!(!waiting.iter().any(|f| is_response(f, duplicate)));
            assert_eq!(
                waiting.last().unwrap()["result"]["items"]
                    .as_array()
                    .unwrap()
                    .len(),
                usize::from(queued)
            );

            script.reply(Reply::Text(REPLY));
            if queued {
                script.reply(Reply::Text(OTHER_REPLY));
            }
            let outcome = sender.response(first)["result"].take();
            assert_eq!(outcome["stopReason"], END_TURN);
            assert_eq!(resender.response(duplicate)["result"], outcome);
            let again = resender.request(methods::SESSION_PROMPT, keyed_prompt(&sid, group));
            assert_eq!(resender.response(again)["result"], outcome);
            assert_eq!(script.sent.len(), 1 + usize::from(queued));
            host.shutdown();
        });
    }

    #[test_case(())]
    fn a_resent_prompt_after_reload_is_scoped_to_its_stored_session(_: ()) {
        isolated(|| {
            let mut first = Client::start();
            first.initialize();
            let (cwd, script) = first.project(PROJECT);
            let (sid, _) = first.open(&cwd);
            let group = MessageId::generate();
            script.reply(Reply::Text(REPLY));
            let sent = first.request(methods::SESSION_PROMPT, keyed_prompt(&sid, group));
            assert_eq!(first.response(sent)["result"]["stopReason"], END_TURN);
            first.hang_up().0.unwrap();

            let mut client = Client::start();
            client.initialize();
            let script = script_for(&client.models, &cwd);
            let (other, _) = client.open(&cwd);
            client.load(&sid, &cwd);
            let duplicate = client.request(methods::SESSION_PROMPT, keyed_prompt(&sid, group));
            assert_eq!(
                client.response(duplicate)["result"],
                json!({"stopReason": END_TURN})
            );
            assert!(script.sent.is_empty());

            script.reply(Reply::Text(OTHER_REPLY));
            let independent = client.request(methods::SESSION_PROMPT, keyed_prompt(&other, group));
            assert_eq!(
                client.response(independent)["result"]["stopReason"],
                END_TURN
            );
            assert_eq!(script.sent.len(), 1);
        });
    }

    /// The session is stored by one server and loaded by the next, which
    /// opens new sessions on another model.
    #[test]
    fn a_load_replays_the_conversation_and_keeps_the_stored_model() {
        isolated(|| {
            let mut first = Client::opening_on(OFFLINE_SPEC);
            first.initialize();
            let (cwd, script) = first.project(PROJECT);
            let sid = prompted(&mut first, &cwd, &script);
            first.hang_up().0.unwrap();
            let mut client = Client::start();
            client.initialize();
            script_for(&client.models, &cwd);

            let load = client.request(
                methods::SESSION_LOAD,
                json!({"sessionId": sid, "cwd": cwd, "mcpServers": []}),
            );
            let frames = client.until_response(load);

            let replayed: Vec<(&str, &Value)> = frames
                .iter()
                .filter_map(|frame| {
                    let kind = update_kind(frame)?;
                    [updates::USER_MESSAGE_CHUNK, updates::AGENT_MESSAGE_CHUNK]
                        .contains(&kind)
                        .then(|| (kind, &frame["params"]["update"]["content"]["text"]))
                })
                .collect();
            assert_eq!(
                replayed,
                [
                    (updates::USER_MESSAGE_CHUNK, &json!(PROMPT)),
                    (updates::AGENT_MESSAGE_CHUNK, &json!(REPLY)),
                ]
            );
            let result = &frames.last().unwrap()["result"];
            let model = option(&result["configOptions"], "category", MODEL_CATEGORY);
            assert_eq!(model["currentValue"], OFFLINE_SPEC);
        });
    }

    #[test]
    fn a_session_past_the_load_ceiling_loads_and_takes_prompts() {
        isolated(|| {
            let mut first = Client::start();
            first.initialize();
            let (cwd, script) = first.project(PROJECT);
            let sid = prompted(&mut first, &cwd, &script);
            first.hang_up().0.unwrap();
            set_eager_load_limit(1);
            let mut client = Client::start();
            client.initialize();
            let script = script_for(&client.models, &cwd);

            let frames = client.load(&sid, &cwd);

            assert!(frames.last().unwrap()["result"].is_object(), "{frames:?}");
            script.reply(Reply::Text(REPLY));
            let id = client.prompt(&sid, PROMPT);
            assert_eq!(client.response(id)["result"]["stopReason"], END_TURN);
        });
    }

    #[test]
    fn a_stored_session_is_listed_with_its_directory() {
        isolated(|| {
            let mut client = Client::start();
            client.initialize();
            let (cwd, script) = client.project(PROJECT);
            let sid = prompted(&mut client, &cwd, &script);

            let id = client.request(methods::SESSION_LIST, json!({}));
            let result = client.response(id)["result"].take();

            let listed = option(&result["sessions"], "sessionId", sid.as_str().unwrap());
            assert_eq!(listed["cwd"], json!(cwd));
        });
    }

    #[test]
    fn a_fork_is_a_new_session_that_takes_prompts() {
        isolated(|| {
            let mut client = Client::start();
            client.initialize();
            let (cwd, script) = client.project(PROJECT);
            let sid = prompted(&mut client, &cwd, &script);

            let id = client.request(
                methods::SESSION_FORK,
                json!({"sessionId": sid, "cwd": cwd, "mcpServers": []}),
            );
            let forked = client.response(id)["result"]["sessionId"].take();

            assert!(forked.is_string() && forked != sid, "{forked}");
            script.reply(Reply::Text(REPLY));
            let id = client.prompt(&forked, PROMPT);
            let frames = client.until_response(id);
            assert_eq!(frames.last().unwrap()["result"]["stopReason"], END_TURN);
            for frame in frames.iter().filter(|frame| update_kind(frame).is_some()) {
                assert_eq!(frame["params"]["sessionId"], forked);
            }
        });
    }

    fn stored(sid: &Value) -> StoredSession {
        let id = sid.as_str().unwrap().parse().unwrap();
        StoredSession::load(id, &StateDir::resolve().unwrap()).unwrap()
    }

    fn fork_into(client: &mut Client, sid: &Value, cwd: &Path) -> Value {
        let id = client.request(
            methods::SESSION_FORK,
            json!({"sessionId": sid, "cwd": cwd, "mcpServers": []}),
        );
        client.response(id)["result"]["sessionId"].take()
    }

    fn close(client: &mut Client, sid: &Value) {
        let close = client.request(methods::SESSION_CLOSE, json!({"sessionId": sid}));
        assert!(client.response(close)["result"].is_object());
    }

    /// A session that answered one prompt, still running or closed.
    fn fork_source(client: &mut Client, cwd: &Path, script: &Script, running: bool) -> Value {
        let sid = prompted(client, cwd, script);
        if !running {
            close(client, &sid);
        }
        sid
    }

    #[test_case(true ; "running")]
    #[test_case(false ; "stored")]
    fn a_fork_in_its_sources_directory_keeps_its_workspace(running: bool) {
        isolated(|| {
            let mut client = Client::serving(|models| params(SELECTED_SPEC, models));
            client.initialize();
            let (cwd, script) = client.project(PROJECT);
            let sid = fork_source(&mut client, &cwd, &script, running);

            let forked = fork_into(&mut client, &sid, &cwd);

            let (source, fork) = (stored(&sid), stored(&forked));
            assert_eq!(fork.cwd, source.cwd);
            assert!(source.workspace_binding().is_some());
            assert_eq!(fork.workspace_binding(), source.workspace_binding());
        });
    }

    /// A reload reopens a session where it is listed, so a fork into
    /// another directory is stored there, on a workspace of its own.
    #[test_case(true ; "running")]
    #[test_case(false ; "stored")]
    fn a_fork_elsewhere_is_stored_and_reopened_there(running: bool) {
        isolated(|| {
            let mut client = Client::serving(|models| params(SELECTED_SPEC, models));
            client.initialize();
            let (cwd, script) = client.project(PROJECT);
            let (elsewhere, _) = client.project(OTHER_PROJECT);
            let sid = fork_source(&mut client, &cwd, &script, running);

            let forked = fork_into(&mut client, &sid, &elsewhere);
            close(&mut client, &forked);
            let list = client.request(methods::SESSION_LIST, json!({}));
            let listed = client.response(list)["result"].take();
            let reopened = client.load(&forked, &elsewhere);

            let (source, fork) = (stored(&sid), stored(&forked));
            assert_eq!(fork.cwd, elsewhere.to_str().unwrap());
            assert_ne!(fork.workspace_binding(), source.workspace_binding());
            let entry = option(&listed["sessions"], "sessionId", forked.as_str().unwrap());
            assert_eq!(entry["cwd"], json!(elsewhere));
            assert_eq!(prompts(&reopened), [PROMPT]);
        });
    }

    #[test]
    fn a_closed_session_is_not_found() {
        isolated(|| {
            let mut client = Client::start();
            client.initialize();
            let (cwd, _script) = client.project(PROJECT);
            let (sid, _) = client.open(&cwd);
            let close = client.request(methods::SESSION_CLOSE, json!({"sessionId": sid}));
            assert!(client.response(close)["result"].is_object());

            let id = client.prompt(&sid, PROMPT);
            assert_eq!(client.response(id)["error"]["code"], RESOURCE_NOT_FOUND);
        });
    }

    #[test_case("effort", "high", &[updates::CONFIG_OPTION] ; "effort")]
    #[test_case("mode", "plan", &[updates::CURRENT_MODE, updates::CONFIG_OPTION] ; "mode")]
    fn setting_an_option_answers_the_full_list_and_announces_it(
        config: &str,
        value: &str,
        announced: &[&str],
    ) {
        isolated(|| {
            let mut client = Client::start();
            client.initialize();
            let (cwd, _script) = client.project(PROJECT);
            let (sid, opened) = client.open(&cwd);
            let offered: Vec<&Value> = opened["configOptions"]
                .as_array()
                .unwrap()
                .iter()
                .map(|option| &option["id"])
                .collect();

            let mut frames = set_option(&mut client, &sid, &json!(config), value);
            // Both updates are queued before the response, which a client reads last.
            let result = frames.pop().unwrap()["result"].take();

            let answered: Vec<&Value> = result["configOptions"]
                .as_array()
                .unwrap()
                .iter()
                .map(|option| &option["id"])
                .collect();
            assert_eq!(answered, offered);
            assert_eq!(
                option(&result["configOptions"], "id", config)["currentValue"],
                value
            );
            assert_eq!(kinds(&frames), announced, "{frames:#?}");
            let update = position(&frames, |frame| {
                update_kind(frame) == Some(updates::CONFIG_OPTION)
            });
            let update = &frames[update]["params"]["update"]["configOptions"];
            assert_eq!(option(update, "id", config)["currentValue"], value);
        });
    }

    /// Every line up to the response to `id`, as written, allowing each call
    /// the turn asks about.
    fn lines_until_response(client: &mut Client, id: i64) -> Vec<String> {
        lines_until(client, |frame| is_response(frame, id))
    }

    /// Waits, up to [`FRAME_TIMEOUT`], until loading `sid` would replay
    /// `replies`: a prompt is answered before storage holds its run, and
    /// stdio replays what storage holds.
    fn until_stored(sid: &Value, cwd: &Path, replies: &[&str]) {
        let session: CaudraSessionId = sid.as_str().unwrap().parse().unwrap();
        let storage = StateDir::resolve().unwrap();
        let registry = ToolRegistry::default();
        let deadline = Instant::now() + FRAME_TIMEOUT;
        loop {
            let stored = replay_stored(&registry, &storage, session, cwd, false).map(|replayed| {
                replayed
                    .into_iter()
                    .map(|update| serde_json::to_value(update).unwrap())
                    .filter(|update| update["sessionUpdate"] == updates::AGENT_MESSAGE_CHUNK)
                    .map(|mut update| update["content"]["text"].take())
                    .collect::<Vec<_>>()
            });
            if stored.as_ref().is_ok_and(|stored| stored == replies) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "storage never held {replies:?}: {stored:?}"
            );
            thread::yield_now();
        }
    }

    /// Every line up to the first that `last` accepts, as
    /// [`lines_until_response`] reads them.
    fn lines_until(client: &mut Client, last: impl Fn(&Value) -> bool) -> Vec<String> {
        let mut lines = Vec::new();
        loop {
            let line = client.next_line();
            let frame = parse(&line);
            lines.push(line);
            if frame["method"] == REQUEST_PERMISSION {
                client.answer(&frame, ALLOW_ONCE);
            }
            if last(&frame) {
                return lines;
            }
        }
    }

    /// `lines`, masked, are the expectation at `golden`, or become it when
    /// `CAUDRA_ACP_BLESS` is set.
    fn assert_golden(golden: &str, lines: &[String], cwd: &Path) {
        let transcript: String = lines.iter().map(|line| masked(line, cwd) + "\n").collect();
        if env::var_os(BLESS_ENV).is_some() {
            fs::write(golden, &transcript).unwrap();
        } else {
            assert_eq!(transcript, fs::read_to_string(golden).unwrap());
        }
    }

    /// Masks what differs from run to run: each volatile field's value, the
    /// project directory, and the binary the login command names.
    fn masked(line: &str, cwd: &Path) -> String {
        let mut found = Vec::new();
        volatile_fields(&parse(line), &mut found);
        let exe = env::current_exe().unwrap();
        let line = line
            .replace(cwd.to_str().unwrap(), CWD_MASK)
            .replace(exe.to_str().unwrap(), EXE_MASK);
        found.into_iter().fold(line, |line, (key, value)| {
            line.replace(
                &format!(r#""{key}":{value}"#),
                &format!(r#""{key}":"<{key}>""#),
            )
        })
    }

    fn volatile_fields(value: &Value, found: &mut Vec<(String, String)>) {
        match value {
            Value::Object(fields) => {
                for (key, value) in fields {
                    if VOLATILE_FIELDS.contains(&key.as_str()) {
                        found.push((key.clone(), value.to_string()));
                    } else {
                        volatile_fields(value, found);
                    }
                }
            }
            Value::Array(items) => {
                for item in items {
                    volatile_fields(item, found);
                }
            }
            _ => {}
        }
    }

    /// Stdio writes the bytes it always has for one scripted conversation,
    /// once what differs per run is masked. Run with `CAUDRA_ACP_BLESS` set
    /// to write what it writes now as the expectation.
    #[test]
    fn stdio_writes_the_bytes_it_always_has() {
        isolated(|| {
            let mut client = Client::start();
            let (cwd, script) = client.project(PROJECT);
            script.reply(Reply::Tool { id: TOOL_ID });
            script.reply(Reply::Text(REPLY));
            let mut lines = Vec::new();
            let initialize = client.request(methods::INITIALIZE, orca_initialize());
            lines.extend(lines_until_response(&mut client, initialize));
            let opened =
                client.request(methods::SESSION_NEW, json!({"cwd": cwd, "mcpServers": []}));
            lines.extend(lines_until_response(&mut client, opened));
            let sid = parse(lines.last().unwrap())["result"]["sessionId"].clone();
            let id = prompt_named(&mut client, &sid);
            lines.extend(lines_until_response(&mut client, id));
            drop(client.input.take());
            lines.extend(client.rest_lines());

            assert_golden(GOLDEN_STDIO_PATH, &lines, &cwd);
        });
    }

    /// Stdio loading the named session it already serves, twice, writes what
    /// it always has: the stored conversation and the answer each time, and
    /// nothing it told the client of the session before, such as its name.
    #[test]
    fn stdio_reloads_a_named_session_as_it_always_has() {
        isolated(|| {
            let mut client = Client::titling();
            let (cwd, script) = client.project(PROJECT);
            let mut lines = Vec::new();
            let initialize = client.request(methods::INITIALIZE, orca_initialize());
            lines.extend(lines_until_response(&mut client, initialize));
            let opened =
                client.request(methods::SESSION_NEW, json!({"cwd": cwd, "mcpServers": []}));
            lines.extend(lines_until_response(&mut client, opened));
            let sid = parse(lines.last().unwrap())["result"]["sessionId"].clone();
            let id = client.request(methods::SESSION_PROMPT, prompt_params(&sid, PROMPT));
            lines.extend(lines_until(&mut client, |frame| {
                update_kind(frame) == Some(updates::SESSION_INFO)
            }));
            script.reply(Reply::Text(REPLY));
            lines.extend(lines_until_response(&mut client, id));
            script.reply(Reply::Text(OTHER_REPLY));
            let id = client.request(methods::SESSION_PROMPT, prompt_params(&sid, PROMPT));
            lines.extend(lines_until_response(&mut client, id));
            until_stored(&sid, &cwd, &[REPLY, OTHER_REPLY]);
            for _ in 0..RELOADS {
                let id = client.request(
                    methods::SESSION_LOAD,
                    json!({"sessionId": sid, "cwd": cwd, "mcpServers": []}),
                );
                lines.extend(lines_until_response(&mut client, id));
            }
            drop(client.input.take());
            lines.extend(client.rest_lines());

            assert_golden(GOLDEN_STDIO_RELOAD_PATH, &lines, &cwd);
        });
    }

    #[test]
    fn garbage_and_oversized_lines_leave_the_server_serving() {
        isolated(|| {
            let mut client = Client::start();
            client.initialize();
            client.send_raw(GARBAGE);
            let oversized = json!({
                "jsonrpc": "2.0",
                "id": OVERSIZED_ID,
                "method": methods::SESSION_LIST,
                "params": {"pad": "x".repeat(MAX_LINE_BYTES)},
            });
            client.send(&oversized);
            let refused = client.response(OVERSIZED_ID);
            assert_eq!(refused["error"]["code"], INVALID_REQUEST);

            let id = client.request(methods::SESSION_LIST, json!({}));
            assert!(client.response(id)["result"]["sessions"].is_array());
        });
    }

    /// Stdio ending its input stops every session it opened, answering the
    /// prompt each was running.
    #[test_case(&[PROJECT] ; "one_session")]
    #[test_case(&[PROJECT, OTHER_PROJECT] ; "two_sessions")]
    fn end_of_input_answers_the_running_prompts_and_ends_serving(projects: &[&str]) {
        isolated(|| {
            let mut client = Client::start();
            client.initialize();
            let mut ids = Vec::new();
            for project in projects {
                let (cwd, script) = client.project(project);
                let (sid, _) = client.open(&cwd);
                script.reply(Reply::Hang);
                ids.push(client.prompt(&sid, PROMPT));
                script.requested();
            }

            let (served, frames) = client.hang_up();

            served.unwrap();
            for id in ids {
                let answered = &frames[position(&frames, |frame| is_response(frame, id))];
                assert_eq!(answered["result"]["stopReason"], CANCELLED);
            }
        });
    }

    #[test]
    fn a_second_cancel_answers_the_prompt_waiting_behind_the_first() {
        isolated(|| {
            let mut client = Client::start();
            client.initialize();
            let (cwd, script) = client.project(PROJECT);
            let (sid, _) = client.open(&cwd);
            script.reply(Reply::Hang);
            let first = client.prompt(&sid, PROMPT);
            script.requested();

            client.cancel(&sid);
            let waiting = client.prompt(&sid, PROMPT);
            client.cancel(&sid);

            for answered in client.responses(&[first, waiting]) {
                assert_eq!(answered["result"]["stopReason"], CANCELLED, "{answered}");
            }
        });
    }

    const PROMPT_AFTER_CANCEL_CANCELLED: &str =
        "a prompt sent right after a cancel of an idle session must run, never be cancelled";

    /// A client that cancels its idle session and prompts at once has the prompt run, though the
    /// session's loop, held once it found no stop waiting, hears the cancel only after the
    /// prompt was queued.
    #[test]
    fn a_prompt_sent_right_after_an_idle_cancel_runs() {
        isolated(|| {
            let hold = Arc::new(PickHold::default());
            let mut client = Client::serving(|models| {
                let mut held = params(SELECTED_SPEC, models);
                held.pick_hold = Some(Arc::clone(&hold));
                held
            });
            client.initialize();
            let (cwd, script) = client.project(PROJECT);
            let (sid, _) = client.open(&cwd);
            let (held, release) = hold.arm_claim();
            // The loop takes this stop at rest, then looks at its queue.
            client.cancel(&sid);
            held.recv_timeout(FRAME_TIMEOUT).unwrap();

            client.cancel(&sid);
            script.reply(Reply::Text(REPLY));
            let mut queued = prompt_params(&sid, PROMPT);
            queued["_meta"] = json!({"caudra": {META_DELIVERY: DELIVERY_QUEUE}});
            let prompted = client.request(methods::SESSION_PROMPT, queued);
            client.until(|frame| frame["method"] == QUEUE_CHANGED);
            release.send(()).unwrap();

            let answered = client.response(prompted);
            assert_eq!(
                answered["result"]["stopReason"], END_TURN,
                "{PROMPT_AFTER_CANCEL_CANCELLED}: {answered}"
            );
        });
    }

    const STEER_ENDED_WITH_THE_CANCEL: &str =
        "a steer another client sent that the cancelled turn had not taken must run next";

    /// One client cancels its turn while the turn, held as it looks for steers, has not taken
    /// the steer another client sent: the steer waits on and runs as the next turn.
    #[test]
    fn a_steer_another_client_sent_runs_after_the_turn_a_cancel_ends() {
        isolated(|| {
            let hold = Arc::new(PickHold::default());
            let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
                let mut held = params(SELECTED_SPEC, models);
                held.pick_hold = Some(Arc::clone(&hold));
                held
            });
            let mut canceller = host.connect();
            let mut steerer = host.connect();
            let (cwd, script) = canceller.project(PROJECT);
            let (sid, _) = canceller.open(&cwd);
            steerer.load(&sid, &cwd);
            script.reply(Reply::Tool { id: TOOL_ID });
            canceller.prompt(&sid, PROMPT);
            let asked = canceller
                .until(|frame| frame["method"] == REQUEST_PERMISSION)
                .pop()
                .unwrap();
            let shown = steerer
                .until(|frame| update_kind(frame) == Some(updates::USER_MESSAGE_CHUNK))
                .pop()
                .unwrap();
            let run_id = shown["params"]["_meta"][META_NAMESPACE][META_RUN_ID].clone();
            let mut steer = prompt_params(&sid, STEER);
            steer["_meta"] = json!({META_NAMESPACE: {META_DELIVERY: DELIVERY_STEER}});
            let steered = steerer.request(methods::SESSION_PROMPT, steer);
            steerer.until(|frame| frame["method"] == QUEUE_CHANGED);
            let (held, release) = hold.arm_steers();
            canceller.answer(&asked, ALLOW_ONCE);
            held.recv_timeout(FRAME_TIMEOUT).unwrap();

            let cancel = canceller.request(
                SESSION_CANCEL_FENCED,
                json!({"sessionId": sid, "_meta": {META_NAMESPACE: {META_RUN_ID: run_id}}}),
            );
            canceller.response(cancel);
            script.reply(Reply::Text(REPLY));
            release.send(()).unwrap();

            let answered = steerer.response(steered);
            assert_eq!(
                answered["result"]["stopReason"], END_TURN,
                "{STEER_ENDED_WITH_THE_CANCEL}: {answered}"
            );
            host.shutdown();
        });
    }

    /// Whether `frame` is about the call `id`: an update to it, or an ask for it.
    fn names_call(frame: &Value, id: &str) -> bool {
        let params = &frame["params"];
        params["update"]["toolCallId"] == id || params["toolCall"]["toolCallId"] == id
    }

    fn prompt_id_of(frame: &Value) -> &Value {
        &frame["params"]["_meta"]["caudra"]["promptId"]
    }

    /// Orca steers by cancelling and prompting at once. The cancelled turn's
    /// call ends with it, and the prompt behind it runs as a turn of its own.
    #[test_case(Reply::StreamingTool { id: TOOL_ID }, SESSION_UPDATE ; "while_its_input_streams")]
    #[test_case(Reply::Tool { id: TOOL_ID }, REQUEST_PERMISSION ; "while_it_awaits_permission")]
    fn a_steer_past_a_call_in_flight_runs_the_new_prompt_alone(in_flight: Reply, seen: &str) {
        isolated(|| {
            let mut client = Client::start();
            client.initialize();
            let (cwd, script) = client.project(PROJECT);
            let (sid, _) = client.open(&cwd);
            script.reply(in_flight);
            let mut params = prompt_params(&sid, PROMPT);
            params["_meta"] = json!({"promptId": CLIENT_PROMPT_ID});
            let first = client.request(methods::SESSION_PROMPT, params);
            client.until(|frame| frame["method"] == seen && names_call(frame, TOOL_ID));

            client.cancel(&sid);
            script.reply(Reply::Text(OTHER_REPLY));
            let mut params = prompt_params(&sid, PROMPT);
            params["_meta"] = json!({"promptId": STEER_PROMPT_ID});
            let steering = client.request(methods::SESSION_PROMPT, params);
            let frames = client.until_response(steering);

            let answered = &frames[position(&frames, |frame| is_response(frame, first))];
            assert_eq!(answered["result"]["stopReason"], CANCELLED, "{answered}");
            let steered = frames.last().unwrap();
            assert_eq!(steered["result"]["stopReason"], END_TURN, "{steered}");
            assert_eq!(
                steered["result"]["_meta"]["caudra"]["promptId"],
                STEER_PROMPT_ID
            );
            let chunk = position(&frames, |frame| {
                update_kind(frame) == Some(updates::AGENT_MESSAGE_CHUNK)
            });
            assert_eq!(prompt_id_of(&frames[chunk]), STEER_PROMPT_ID);
            assert_eq!(
                frames[chunk]["params"]["update"]["content"]["text"],
                OTHER_REPLY
            );
            for frame in frames.iter().filter(|frame| names_call(frame, TOOL_ID)) {
                assert_ne!(prompt_id_of(frame), STEER_PROMPT_ID, "{frame}");
            }
            let (_, rest) = client.hang_up();
            assert!(
                !rest
                    .iter()
                    .any(|frame| is_response(frame, first) || is_response(frame, steering)),
                "{rest:#?}"
            );
        });
    }

    const LEVEL_OPENED: &str = "a new session must open on the configured level, else on the one last chosen for its model";

    /// A new session opens as the TUI opens one: on `always_thinking`, else on the level last
    /// chosen for its model.
    #[test_case(false ; "remembered")]
    #[test_case(true ; "configured")]
    fn a_new_session_opens_on_the_level_chosen_for_it(configured: bool) {
        isolated(|| {
            let model = Model::from_spec(SELECTED_SPEC).unwrap();
            let mut levels = ThinkingConfig::choices(&model)
                .into_iter()
                .filter(|level| matches!(level, ThinkingConfig::Effort(_)));
            let (remembered, setting) = (levels.next().unwrap(), levels.next().unwrap());
            SelectionPrefs::shared(&StateDir::resolve().unwrap())
                .remember_thinking(SELECTED_SPEC, remembered.clone().into());
            let expected = if configured { &setting } else { &remembered }.to_string();
            let mut client = Client::serving(|models| AcpParams {
                thinking: configured.then_some(setting),
                ..params(SELECTED_SPEC, models)
            });
            client.initialize();
            let (cwd, _script) = client.project(PROJECT);

            let (_, opened) = client.open(&cwd);

            let effort = option(&opened["configOptions"], "category", THOUGHT_LEVEL_CATEGORY);
            assert_eq!(effort["currentValue"], json!(expected), "{LEVEL_OPENED}");
        });
    }

    /// Orca drives Caudra as a generic ACP agent: the exact requests it
    /// sends, its pickers drawn by category, and steering as cancel plus a
    /// new prompt sent right behind it.
    #[test]
    fn orca_generic_client_contract() {
        isolated(|| {
            let mut client = Client::start();
            client.initialize();
            let (cwd, script) = client.project(PROJECT);
            let (sid, opened) = client.open(&cwd);
            let options = &opened["configOptions"];
            let model = option(options, "category", MODEL_CATEGORY)["id"].clone();
            let effort = option(options, "category", THOUGHT_LEVEL_CATEGORY)["id"].clone();

            // Ends on the model it opened on: a turn on another model would
            // build that model's real provider in place of the script.
            for (config, value) in [
                (&model, OFFLINE_SPEC),
                (&effort, EFFORT_LEVEL),
                (&model, SELECTED_SPEC),
            ] {
                let frames = set_option(&mut client, &sid, config, value);
                let result = &frames.last().unwrap()["result"]["configOptions"];
                let id = config.as_str().unwrap();
                assert_eq!(option(result, "id", id)["currentValue"], value);
            }

            script.reply(Reply::Tool { id: TOOL_ID });
            script.reply(Reply::Text(REPLY));
            let id = client.prompt(&sid, PROMPT);
            let frames = client.turn(id, ALLOW_ONCE);
            let asked = position(&frames, |frame| frame["method"] == REQUEST_PERMISSION);
            assert_eq!(option_of_kind(&frames[asked], ALLOW_ONCE), ALLOW_ONCE);
            assert_eq!(frames.last().unwrap()["result"]["stopReason"], END_TURN);

            script.reply(Reply::Hang);
            let steered = client.prompt(&sid, PROMPT);
            script.requested();
            client.cancel(&sid);
            script.reply(Reply::Text(OTHER_REPLY));
            let steering = client.prompt(&sid, PROMPT);

            let frames = client.until_response(steered);
            assert_eq!(frames.last().unwrap()["result"]["stopReason"], CANCELLED);
            let frames = client.until_response(steering);
            let answered = frames.last().unwrap();
            assert_eq!(answered["result"]["stopReason"], END_TURN, "{answered}");
        });
    }

    fn session_updates(frames: &[Value]) -> Vec<&Value> {
        frames
            .iter()
            .filter(|frame| {
                update_kind(frame).is_some_and(|kind| kind != updates::AVAILABLE_COMMANDS)
            })
            .map(|frame| &frame["params"])
            .collect()
    }

    /// Asks `client` for something unrelated and returns every frame it read
    /// before the answer, which is everything sent to it until then.
    fn drained(client: &mut Client) -> Vec<Value> {
        let id = client.request(methods::SESSION_LIST, json!({}));
        let mut frames = client.until_response(id);
        frames.pop();
        frames
    }

    /// The text of each user message chunk in `frames`.
    fn prompts_in(frames: &[Value]) -> Vec<&Value> {
        frames
            .iter()
            .filter(|frame| update_kind(frame) == Some(updates::USER_MESSAGE_CHUNK))
            .map(|frame| &frame["params"]["update"]["content"]["text"])
            .collect()
    }

    fn is_completed_call(frame: &Value) -> bool {
        update_kind(frame) == Some(updates::TOOL_CALL_UPDATE)
            && frame["params"]["update"]["status"] == COMPLETED
    }

    /// Every connection attached sees the turn whichever one prompts: the
    /// others read the prompt first, the prompter only what answers it.
    #[test_case(false ; "opener_prompts")]
    #[test_case(true ; "observer_prompts")]
    fn two_connections_see_one_turn(observer_prompts: bool) {
        isolated(|| {
            let host = Host::start();
            let mut opener = host.connect();
            let mut observer = host.connect();
            let (cwd, script) = opener.project(PROJECT);
            let (sid, _) = opener.open(&cwd);
            observer.load(&sid, &cwd);
            assert_eq!(
                update_kind(&observer.next()),
                Some(updates::AVAILABLE_COMMANDS)
            );
            let (prompter, watcher) = if observer_prompts {
                (&mut observer, &mut opener)
            } else {
                (&mut opener, &mut observer)
            };

            script.reply(Reply::Text(REPLY));
            let id = prompter.prompt(&sid, PROMPT);
            let mut frames = prompter.until_response(id);
            let answered = frames.pop().unwrap();
            let seen = drained(watcher);

            assert_eq!(answered["result"]["stopReason"], END_TURN);
            assert_eq!(
                kinds(&frames),
                [updates::AGENT_MESSAGE_CHUNK, updates::USAGE]
            );
            let watched = session_updates(&seen);
            let (echo, rest) = watched.split_first().expect("the watcher sees the turn");
            assert_eq!(echo["update"]["sessionUpdate"], updates::USER_MESSAGE_CHUNK);
            assert_eq!(echo["update"]["content"]["text"], PROMPT);
            assert_eq!(echo["_meta"], rest[0]["_meta"], "the prompt names its turn");
            assert_eq!(rest, session_updates(&frames).as_slice());
            assert!(
                seen.iter().all(|frame| frame.get("result").is_none()),
                "only the prompting connection hears the answer: {seen:#?}"
            );
            host.shutdown();
        });
    }

    /// The message id of each update of `kind` in `frames`.
    fn message_ids<'a>(frames: &'a [Value], kind: &str) -> Vec<&'a Value> {
        frames
            .iter()
            .filter(|frame| update_kind(frame) == Some(kind))
            .map(|frame| &frame["params"]["update"]["messageId"])
            .collect()
    }

    /// The prompt the other connections are shown carries the id a load
    /// from storage gives it, so a client that dedupes by id shows it once.
    #[test]
    fn a_prompt_echo_carries_the_id_storage_gives_it() {
        isolated(|| {
            let host = Host::start();
            let mut opener = host.connect();
            let mut observer = host.connect();
            let (cwd, script) = opener.project(PROJECT);
            let (sid, _) = opener.open(&cwd);
            observer.load(&sid, &cwd);
            script.reply(Reply::Text(REPLY));
            let id = opener.prompt(&sid, PROMPT);
            opener.until_response(id);
            let seen = drained(&mut observer);
            host.shutdown();

            let host = Host::start();
            script_for(&host.models, &cwd);
            let replayed = host.connect().load(&sid, &cwd);

            let echoed = message_ids(&seen, updates::USER_MESSAGE_CHUNK);
            assert_eq!(
                echoed.len(),
                1,
                "the observer is shown the prompt: {seen:#?}"
            );
            assert_eq!(echoed, message_ids(&replayed, updates::USER_MESSAGE_CHUNK));
            host.shutdown();
        });
    }

    /// The other connections of a session Caudra runs itself are shown who sent a prompt and
    /// the run that took it in, on its echo and on every update of its turn.
    #[test]
    fn a_prompt_echo_names_the_controller_and_run_that_sent_it() {
        isolated(|| {
            let host = Host::start();
            let mut opener = host.connect();
            let mut observer = host.connect();
            let (cwd, script) = opener.project(PROJECT);
            let (sid, _) = opener.open(&cwd);
            observer.load(&sid, &cwd);
            script.reply(Reply::Text(REPLY));
            let id = opener.prompt(&sid, PROMPT);
            opener.until_response(id);
            let seen = drained(&mut observer);
            host.shutdown();

            let named = |kind| {
                seen.iter()
                    .filter(|frame| update_kind(frame) == Some(kind))
                    .map(|frame| &frame["params"]["_meta"]["caudra"])
                    .collect::<Vec<_>>()
            };
            let echoed = named(updates::USER_MESSAGE_CHUNK);
            let replied = named(updates::AGENT_MESSAGE_CHUNK);
            assert_eq!(echoed.len(), 1, "{seen:#?}");
            assert!(!replied.is_empty(), "{seen:#?}");
            let label = echoed[0]["controller"]["label"]
                .as_str()
                .unwrap_or_default();
            assert!(label.starts_with(UNNAMED_CONTROLLER), "{seen:#?}");
            assert!(echoed[0]["runId"].is_u64(), "{seen:#?}");
            for update in replied {
                assert_eq!(update["controller"], echoed[0]["controller"]);
                assert_eq!(update["runId"], echoed[0]["runId"]);
            }
        });
    }

    /// The text of every prompt `frames` show.
    fn prompts(frames: &[Value]) -> Vec<&Value> {
        frames
            .iter()
            .filter(|frame| update_kind(frame) == Some(updates::USER_MESSAGE_CHUNK))
            .map(|frame| &frame["params"]["update"]["content"]["text"])
            .collect()
    }

    /// Opens a session in `PROJECT` and runs two turns on it, the second
    /// prompt, [`STEER`], stored under the returned message id.
    fn two_turns(opener: &mut Client) -> (Value, PathBuf, String, Script) {
        let (cwd, script) = opener.project(PROJECT);
        let (sid, _) = opener.open(&cwd);
        script.reply(Reply::Text(REPLY));
        let first = opener.prompt(&sid, PROMPT);
        opener.until_response(first);
        script.reply(Reply::Text(OTHER_REPLY));
        let message = MessageId::generate().to_string();
        let mut second = prompt_params(&sid, STEER);
        second["_meta"] = json!({"caudra": {"messageId": message}});
        let second = opener.request(methods::SESSION_PROMPT, second);
        opener.until_response(second);
        (sid, cwd, message, script)
    }

    /// A rewind takes the session back to before one of its prompts: every
    /// connection on it hears so, the rewinding one gets the prompt back to
    /// edit, and a load shows nothing from that prompt on.
    #[test]
    fn a_rewind_leaves_the_prompt_and_what_followed_out_of_a_load() {
        isolated(|| {
            let host = Host::start();
            let mut opener = host.connect();
            let mut observer = host.connect();
            let (sid, cwd, message, _) = two_turns(&mut opener);
            observer.load(&sid, &cwd);

            let rewind = opener.request(
                methods::SESSION_REWIND,
                json!({"sessionId": sid, "messageId": message}),
            );
            let answered = opener.until_response(rewind);
            let heard = observer.until(|frame| frame["method"] == methods::SESSION_REWOUND);
            let replayed = host.connect().load(&sid, &cwd);
            host.shutdown();

            let rewound = json!({"sessionId": sid, "messageId": message});
            let told = answered
                .iter()
                .find(|frame| frame["method"] == methods::SESSION_REWOUND);
            assert_eq!(
                answered.last().unwrap()["result"]["prompt"][0]["text"],
                STEER
            );
            assert_eq!(told.map(|frame| &frame["params"]), Some(&rewound));
            assert_eq!(heard.last().unwrap()["params"], rewound);
            assert_eq!(prompts(&replayed), [PROMPT]);
        });
    }

    /// A spawned session rewinds in place, so a prompt sent while it does
    /// lands on whichever side of the boundary it reaches the loop on, runs
    /// once and gets one reply.
    #[test]
    fn a_prompt_sent_during_a_rewind_runs_once_with_one_reply() {
        isolated(|| {
            let host = Host::start();
            let mut opener = host.connect();
            let (sid, cwd, message, script) = two_turns(&mut opener);
            script.reply(Reply::Text(RETRIED_REPLY));

            let rewind = opener.request(
                methods::SESSION_REWIND,
                json!({"sessionId": sid, "messageId": message}),
            );
            let prompt = opener.prompt(&sid, EDITED);
            let mut frames = opener.until_response(prompt);
            if !frames.iter().any(|frame| is_response(frame, rewind)) {
                frames.extend(opener.until_response(rewind));
            }
            let replayed = host.connect().load(&sid, &cwd);
            host.shutdown();

            let replies: Vec<_> = frames
                .iter()
                .filter(|frame| is_response(frame, prompt))
                .collect();
            assert_eq!(replies.len(), 1, "{frames:#?}");
            assert_eq!(replies[0]["result"]["stopReason"], END_TURN);
            assert!(
                frames
                    .iter()
                    .any(|frame| is_response(frame, rewind) && frame.get("error").is_none()),
                "{frames:#?}"
            );
            let shown = prompts(&replayed);
            assert_eq!(shown[0], PROMPT);
            assert!(shown.len() <= 2 && shown[1..].iter().all(|text| *text == EDITED));
        });
    }

    /// A retry runs the last prompt again, or the one sent in its place:
    /// every connection hears of the rewind and of the boundary it opened,
    /// the retrying one too, and a load shows the rerun turn where the one
    /// it replaced was.
    #[test_case(None, STEER ; "the_same_prompt")]
    #[test_case(Some(EDITED), EDITED ; "an_edited_prompt")]
    fn a_retry_runs_the_last_prompt_again_in_its_place(edited: Option<&str>, rerun: &str) {
        isolated(|| {
            let host = Host::start();
            let mut opener = host.connect();
            let mut observer = host.connect();
            let (sid, cwd, message, script) = two_turns(&mut opener);
            observer.load(&sid, &cwd);
            script.reply(Reply::Text(RETRIED_REPLY));
            let mut retry = json!({"sessionId": sid});
            if let Some(edited) = edited {
                retry["prompt"] = json!([{"type": "text", "text": edited}]);
            }

            let id = opener.request(methods::SESSION_RETRY, retry);
            let answered = opener.until_response(id);
            let notices = Cell::new(0);
            let seen = observer.until(|frame| {
                if frame["method"] == methods::SESSION_REWOUND
                    || frame["method"] == methods::SESSION_BOUNDARY
                {
                    notices.set(notices.get() + 1);
                }
                notices.get() == 2
            });
            let replayed = host.connect().load(&sid, &cwd);
            host.shutdown();

            let rewound = json!({"sessionId": sid, "messageId": message});
            for frames in [&answered, &seen] {
                let told = frames
                    .iter()
                    .find(|frame| frame["method"] == methods::SESSION_REWOUND);
                assert_eq!(told.map(|frame| &frame["params"]), Some(&rewound));
                assert!(
                    frames
                        .iter()
                        .any(|frame| frame["method"] == methods::SESSION_BOUNDARY),
                    "{frames:#?}"
                );
            }
            assert_eq!(answered.last().unwrap()["result"]["stopReason"], END_TURN);
            assert_eq!(prompts(&replayed), [PROMPT, rerun]);
            let replies: Vec<_> = replayed
                .iter()
                .filter(|frame| update_kind(frame) == Some(updates::AGENT_MESSAGE_CHUNK))
                .map(|frame| &frame["params"]["update"]["content"]["text"])
                .collect();
            assert_eq!(replies, [REPLY, RETRIED_REPLY]);
        });
    }

    /// A rename of an open session reaches every connection on it, as the
    /// rename and as the session's info, and is the title a listing shows.
    #[test]
    fn a_rename_of_an_open_session_reaches_every_connection_and_the_listing() {
        isolated(|| {
            let host = Host::start();
            let mut opener = host.connect();
            let mut observer = host.connect();
            let (sid, cwd, _, _) = two_turns(&mut opener);
            observer.load(&sid, &cwd);

            let id = opener.request(
                methods::SESSION_RENAME,
                json!({"sessionId": sid, "title": format!(" {USER_TITLE}\n")}),
            );
            let answered = opener.until_response(id);
            let heard = observer.until(|frame| {
                update_kind(frame) == Some(updates::SESSION_INFO)
                    && frame["params"]["update"]["title"] == USER_TITLE
            });
            let list = opener.request(methods::SESSION_LIST, json!({"cwd": cwd}));
            let listed = opener.response(list);
            host.shutdown();

            let renamed = json!({"sessionId": sid, "title": USER_TITLE});
            assert_eq!(
                answered.last().unwrap()["result"],
                json!({"title": USER_TITLE})
            );
            for frames in [&answered, &heard] {
                let told = frames
                    .iter()
                    .find(|frame| frame["method"] == methods::SESSION_RENAMED);
                assert_eq!(told.map(|frame| &frame["params"]), Some(&renamed));
            }
            assert_eq!(
                heard.last().unwrap()["params"]["update"]["title"],
                USER_TITLE
            );
            assert_eq!(listed["result"]["sessions"][0]["title"], USER_TITLE);
        });
    }

    /// The response to `request` and the frames that came before it, which
    /// may already carry what a side question streamed.
    fn answered(client: &mut Client, method: &str, params: Value) -> (Value, Vec<Value>) {
        let id = client.request(method, params);
        let mut frames = client.until_response(id);
        let response = frames.pop().unwrap();
        (response, frames)
    }

    fn ask_btw(client: &mut Client, sid: &Value, question: &str) -> (Value, Vec<Value>) {
        answered(
            client,
            BTW_ASK,
            json!({"sessionId": sid, "question": question}),
        )
    }

    /// `frames`, followed by every frame up to the side question's end.
    fn btw_ended(client: &Client, mut frames: Vec<Value>) -> Vec<Value> {
        let ended = |frame: &Value| frame["method"] == BTW_ENDED;
        if !frames.iter().any(ended) {
            frames.extend(client.until(ended));
        }
        frames
    }

    /// A session publishes its prefix as it opens, so a side question asked
    /// before any prompt answers from it.
    #[test]
    fn a_side_question_before_any_prompt_answers_from_the_opened_prefix() {
        isolated(|| {
            let host = Host::start();
            let mut client = host.connect();
            let (cwd, script) = client.project(PROJECT);
            let (sid, _) = client.open(&cwd);
            script.reply(Reply::Text(BTW_ANSWER));
            let (asked, early) = ask_btw(&mut client, &sid, BTW_QUESTION);
            let streamed = btw_ended(&client, early);
            host.shutdown();

            assert!(asked["result"]["asideId"].is_string(), "{asked}");
            let texts: Vec<&Value> = streamed
                .iter()
                .filter(|frame| {
                    frame["method"] == BTW_UPDATE && frame["params"]["type"] == TEXT_STEP
                })
                .map(|frame| &frame["params"]["text"])
                .collect();
            assert_eq!(texts, [BTW_ANSWER]);
        });
    }

    /// What the usage ledger holds under side questions.
    fn btw_spend(storage: &StateDir) -> Option<UsageSlice> {
        spend_on(storage, LedgerPurpose::Btw)
    }

    /// What the usage ledger holds under `purpose`.
    fn spend_on(storage: &StateDir, purpose: LedgerPurpose) -> Option<UsageSlice> {
        UsageLedger::open(storage)
            .unwrap()
            .lifetime()
            .unwrap()
            .by_purpose
            .into_iter()
            .find(|slice| slice.label == purpose.storage_name())
    }

    /// A session whose stop outlasts its time, held up by a storage writer
    /// that lags, has its last turn's spend and answer on disk once the
    /// host's stop returns, so a process that exits then loses neither.
    #[test]
    fn a_session_outlasting_its_stop_has_its_last_turn_on_disk_once_the_host_stopped() {
        isolated(|| {
            let host = Host::stopping_within(SHORT_STOP, CONNECTION_BUDGET_BYTES, |models| {
                params(SELECTED_SPEC, models)
            });
            let mut client = host.connect();
            let (cwd, script) = client.project(PROJECT);
            let (sid, _) = client.open(&cwd);
            script.reply(Reply::Text(REPLY));
            let first = client.prompt(&sid, PROMPT);
            client.until_response(first);
            let storage = StateDir::resolve().unwrap();
            let writer = SessionWriter::shared(&storage);
            let held = writer.pause();
            script.reply(Reply::Text(OTHER_REPLY));
            client.prompt(&sid, STEER);
            held.passes()
                .recv_timeout(FRAME_TIMEOUT)
                .expect(TURN_UNSTARTED);
            drop(held);
            let held = writer.pause();
            client.until(|frame| update_kind(frame) == Some(updates::USAGE));
            held.passes()
                .recv_timeout(FRAME_TIMEOUT)
                .expect(TURN_UNSAVED);
            let Host {
                host,
                models: _models,
                projects: _projects,
            } = host;
            let stopping = thread::spawn(move || smol::block_on(host.shutdown()));
            client.rest();
            drop(held);
            drop(writer);
            let stopped = stopping.join().unwrap();

            assert!(stopped.is_err(), "{STOPPED_WHILE_STOPPING}");
            let chat = spend_on(&storage, LedgerPurpose::Chat).unwrap();
            assert_eq!(chat.turns, 2, "{LOST_AT_STOP}");
            let id = sid.as_str().unwrap().parse().unwrap();
            let stored = StoredSession::load(id, &storage).unwrap();
            let answered = stored.messages().iter().any(|item| match &item.kind {
                HistoryItemKind::AssistantText { text, .. } => text == OTHER_REPLY,
                _ => false,
            });
            assert!(answered, "{LOST_AT_STOP}");
        });
    }

    /// A side question's spend reaches the ledger once, through the
    /// session's writer, and a follow-up asked as the answer ends never
    /// waits on that write, even when the session stops right after.
    #[test]
    fn a_side_question_is_ledgered_once_and_its_follow_up_never_waits_on_it() {
        isolated(|| {
            let host = Host::start();
            let mut client = host.connect();
            let (cwd, script) = client.project(PROJECT);
            let (sid, _) = client.open(&cwd);
            let storage = StateDir::resolve().unwrap();
            let writer = SessionWriter::shared(&storage);
            let held = writer.pause();
            script.reply(Reply::Text(BTW_ANSWER));
            let (_, early) = ask_btw(&mut client, &sid, BTW_QUESTION);
            btw_ended(&client, early);
            script.reply(Reply::Text(OTHER_REPLY));
            let (followed, early) = ask_btw(&mut client, &sid, BTW_FOLLOW_UP);
            btw_ended(&client, early);
            let unwritten = btw_spend(&storage);
            drop(held);
            drop(writer);
            host.shutdown();

            assert!(followed["result"]["asideId"].is_string(), "{followed}");
            assert_eq!(unwritten, None);
            let spend = btw_spend(&storage).unwrap();
            assert_eq!(spend.turns, 2);
            assert_eq!(spend.input, 2 * INPUT_TOKENS);
        });
    }

    #[test]
    fn acp_side_questions_count_once_toward_goal_autopilot_and_the_usage_ledger() {
        isolated(|| {
            let host = Host::start();
            let mut client = host.connect();
            let (cwd, script) = client.project(PROJECT);
            let sid = prompted(&mut client, &cwd, &script);
            let attachment = smol::block_on(host.host.open_native(
                Open::Running {
                    session: sid.as_str().unwrap().parse().unwrap(),
                },
                TabParams::default(),
            ))
            .unwrap();
            let goal = &attachment.reads.goal;
            let autopilot = attachment.reads.autopilot.as_ref().unwrap();
            goal.set(SIDE_SPEND_GOAL).unwrap();
            autopilot.engage(false, None);
            let usage = TokenUsage {
                input: INPUT_TOKENS,
                output: OUTPUT_TOKENS,
                ..TokenUsage::default()
            };
            let cost = Model::from_spec(SELECTED_SPEC)
                .unwrap()
                .billed_cost(&usage, false)
                .unwrap();
            assert!(cost > 0.0, "{SIDE_SPEND_COUNTED}");

            for questions in 1..=SIDE_QUESTIONS {
                script.reply(Reply::Text(BTW_ANSWER));
                let (asked, early) = ask_btw(&mut client, &sid, BTW_QUESTION);
                assert!(asked.get("error").is_none(), "{asked}");
                btw_ended(&client, early);
                let counted = goal.snapshot().unwrap();
                assert_eq!(
                    (
                        counted.usage.input,
                        counted.usage.output,
                        counted.cost,
                        autopilot.stored().unwrap().cost_usd
                    ),
                    (
                        questions * INPUT_TOKENS,
                        questions * OUTPUT_TOKENS,
                        Some(questions as f64 * cost),
                        questions as f64 * cost
                    ),
                    "{SIDE_SPEND_COUNTED}",
                );
            }
            host.shutdown();
            let ledgered = btw_spend(&StateDir::resolve().unwrap()).unwrap();
            assert_eq!(
                (
                    ledgered.turns,
                    ledgered.input,
                    ledgered.tokens,
                    ledgered.cost
                ),
                (
                    SIDE_QUESTIONS,
                    SIDE_QUESTIONS * INPUT_TOKENS,
                    SIDE_QUESTIONS * (INPUT_TOKENS + OUTPUT_TOKENS),
                    SIDE_QUESTIONS as f64 * cost
                ),
                "{SIDE_SPEND_COUNTED}",
            );
        });
    }

    /// A side question streams its answer beside the session and never
    /// enters it, and a follow-up carries the earlier exchange.
    #[test]
    fn a_side_question_answers_beside_the_conversation_and_keeps_its_thread() {
        isolated(|| {
            let host = Host::start();
            let mut client = host.connect();
            let (sid, cwd, _, script) = two_turns(&mut client);

            script.reply(Reply::Text(BTW_ANSWER));
            let (asked, early) = ask_btw(&mut client, &sid, BTW_QUESTION);
            let streamed = btw_ended(&client, early);
            let first = script.last_sent();
            script.reply(Reply::Text(OTHER_REPLY));
            let (_, early) = ask_btw(&mut client, &sid, BTW_FOLLOW_UP);
            btw_ended(&client, early);
            let follow_up = script.last_sent();
            let loaded = host.connect().load(&sid, &cwd);
            host.shutdown();

            let aside_id = &asked["result"]["asideId"];
            let run_id = &asked["result"]["runId"];
            assert!(aside_id.is_string(), "{asked}");
            let texts: Vec<&Value> = streamed
                .iter()
                .filter(|frame| {
                    frame["method"] == BTW_UPDATE && frame["params"]["type"] == TEXT_STEP
                })
                .map(|frame| &frame["params"]["text"])
                .collect();
            assert_eq!(texts, [BTW_ANSWER]);
            let mut ended = streamed.last().unwrap()["params"].clone();
            let controller = ended.as_object_mut().unwrap().remove("controller");
            assert!(controller.is_some_and(|controller| controller["label"].is_string()));
            assert_eq!(
                ended,
                json!({
                    "sessionId": sid, "asideId": aside_id, "runId": run_id, "threadId": 1,
                    "outcome": "answered", "answer": BTW_ANSWER,
                })
            );
            let sent = |messages: &[Message]| format!("{messages:?}");
            assert!(sent(&first).contains(REPLY), "the conversation goes out");
            assert!(sent(&follow_up).contains(BTW_ANSWER), "the thread goes out");
            assert!(
                !format!("{loaded:?}").contains(BTW_ANSWER),
                "the transcript stays clean"
            );
        });
    }

    /// A second question waits for the first, and a cancel ends the first
    /// with nothing kept.
    #[test]
    fn a_side_question_runs_one_at_a_time_and_cancels() {
        isolated(|| {
            let host = Host::start();
            let mut client = host.connect();
            let (sid, _, _, script) = two_turns(&mut client);

            script.reply(Reply::Hang);
            ask_btw(&mut client, &sid, BTW_QUESTION);
            script.requested();
            let (busy, _) = ask_btw(&mut client, &sid, BTW_FOLLOW_UP);
            let (cancelled, early) = answered(&mut client, BTW_CANCEL, json!({"sessionId": sid}));
            let ended = btw_ended(&client, early);
            host.shutdown();

            assert_eq!(busy["error"]["message"], json!(STILL_ANSWERING));
            assert_eq!(cancelled["result"], json!({"cancelled": true}));
            assert_eq!(ended.last().unwrap()["params"]["outcome"], "cancelled");
        });
    }

    /// A side question in a server-held session reaches every client under
    /// its run, its thread and whoever asked it, as the hub names them, and
    /// either client follows up in that thread or stops its run.
    #[test]
    fn a_side_question_reaches_every_client_under_its_asker() {
        isolated(|| {
            let host = Host::start();
            let mut asker = host.connect_held_by(DEVICE);
            let mut other = host.connect();
            let (sid, cwd, _, script) = two_turns(&mut asker);
            other.load(&sid, &cwd);
            drained(&mut other);

            script.reply(Reply::Text(BTW_ANSWER));
            let (asked, early) = ask_btw(&mut asker, &sid, BTW_QUESTION);
            btw_ended(&asker, early);
            let heard = other.until(|frame| frame["method"] == BTW_ENDED);
            script.reply(Reply::Hang);
            let (followed, _) = ask_btw(&mut other, &sid, BTW_FOLLOW_UP);
            script.requested();
            let follow_up = &followed["result"]["runId"];
            let (stopped, early) = answered(
                &mut asker,
                BTW_CANCEL,
                json!({"sessionId": sid, "runId": follow_up}),
            );
            let follow_up_heard = btw_ended(&asker, early);
            host.shutdown();

            let btw: Vec<&Value> = heard
                .iter()
                .filter(|frame| {
                    frame["method"]
                        .as_str()
                        .is_some_and(|method| method.starts_with("_caudra/btw/"))
                })
                .collect();
            assert_eq!(btw.first().unwrap()["method"], BTW_STARTED);
            assert_eq!(btw.first().unwrap()["params"]["question"], BTW_QUESTION);
            let thread = &btw[0]["params"]["threadId"];
            assert!(
                btw.iter()
                    .all(|frame| frame["params"]["runId"] == asked["result"]["runId"]
                        && frame["params"]["threadId"] == *thread
                        && frame["params"]["controller"]["label"] == DEVICE)
            );
            assert_eq!(stopped["result"], json!({"cancelled": true}));
            let ended = &follow_up_heard.last().unwrap()["params"];
            assert_eq!(ended["runId"], *follow_up);
            assert_eq!(ended["threadId"], *thread);
            assert_eq!(ended["outcome"], "cancelled");
            assert_ne!(ended["controller"]["label"], DEVICE);
        });
    }

    /// A session whose turns only talked lists no changes, and a diff of a
    /// turn it never had is refused.
    #[test]
    fn turns_that_changed_nothing_list_no_changes() {
        isolated(|| {
            let host = Host::start();
            let mut client = host.connect();
            let (sid, _, message, _) = two_turns(&mut client);
            let (listed, _) = answered(&mut client, SESSION_CHANGES, json!({"sessionId": sid}));
            let (one, _) = answered(
                &mut client,
                SESSION_CHANGES,
                json!({"sessionId": sid, "messageId": message}),
            );
            let (refused, _) = answered(
                &mut client,
                SESSION_CHANGES_DIFF,
                json!({"sessionId": sid, "messageId": MessageId::generate(), "path": "a.rs"}),
            );
            host.shutdown();

            assert_eq!(
                listed["result"],
                json!({"source": "toolOutputs", "turns": []})
            );
            assert_eq!(one["result"]["turns"][0]["messageId"], json!(message));
            assert_eq!(one["result"]["turns"][0]["files"], json!([]));
            assert_eq!(refused["error"]["message"], json!(UNKNOWN_TURN));
        });
    }

    /// A client holding one edit's texts gets them back with their
    /// structure, and one past the bound is refused.
    #[test]
    fn a_client_diffs_an_edit_it_holds() {
        isolated(|| {
            let host = Host::start();
            let mut client = host.connect();
            let (drawn, _) = answered(
                &mut client,
                DIFF,
                json!({"path": "a.rs", "before": "fn a() {}\n", "after": "fn b() {}\n"}),
            );
            let (refused, _) = answered(
                &mut client,
                DIFF,
                json!({"patch": "+".repeat(MAX_DIFF_BYTES + 1)}),
            );
            host.shutdown();

            assert_eq!(drawn["result"]["after"], json!("fn b() {}\n"), "{drawn}");
            assert_eq!(
                drawn["result"]["structure"]["stat"]["added"],
                json!(1),
                "{drawn}"
            );
            assert_eq!(refused["error"]["data"], json!(TOO_LARGE), "{refused}");
        });
    }

    const REUSED_CALL_ID: &str = "fixture-0";
    const FIRST_WRITE: &str = "first.rs";
    const SECOND_WRITE: &str = "second.rs";

    /// A model that names a call in a later prompt with an id it already
    /// used still gets both writes listed, each under its own turn.
    #[test]
    fn a_call_id_reused_in_a_later_turn_keeps_both_turns_changes() {
        isolated(|| {
            let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
                writing_files(params(SELECTED_SPEC, models))
            });
            let mut client = host.connect();
            let (cwd, script) = client.project(PROJECT);
            let (sid, _) = client.open(&cwd);
            for (path, prompt, reply) in [
                (FIRST_WRITE, PROMPT, REPLY),
                (SECOND_WRITE, STEER, OTHER_REPLY),
            ] {
                script.reply(Reply::Write {
                    id: REUSED_CALL_ID,
                    path,
                });
                script.reply(Reply::Text(reply));
                let id = client.prompt(&sid, prompt);
                client.turn(id, ALLOW_ONCE);
            }
            let (listed, _) = answered(&mut client, SESSION_CHANGES, json!({"sessionId": sid}));
            host.shutdown();

            let written: Vec<&Value> = listed["result"]["turns"]
                .as_array()
                .unwrap()
                .iter()
                .map(|turn| &turn["files"][0]["path"])
                .collect();
            assert_eq!(written, [FIRST_WRITE, SECOND_WRITE], "{listed}");
        });
    }

    fn queued_guidance(frame: &Value) -> bool {
        frame["method"] == methods::EVENT
            && frame["params"]["event"]["type"] == GUIDANCE_QUEUED_EVENT
    }

    /// A subagent the session runs is listed while it works and takes the
    /// client's guidance at its next step, which every structured client
    /// sees queued. Its transcript shows the turn the guidance started.
    #[test]
    fn a_running_subagent_is_listed_takes_guidance_and_shows_its_transcript() {
        isolated(|| {
            let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
                delegating(params(SELECTED_SPEC, models))
            });
            let mut prompter = host.connect_as(&json!({"_meta": {STRUCTURED_OUTPUT: 1}}));
            let (cwd, script) = prompter.project(PROJECT);
            let (sid, _) = prompter.open(&cwd);
            script.reply(Reply::Task { id: TASK_CALL_ID });
            let id = prompter.prompt(&sid, PROMPT);
            script.requested();
            script.requested();

            let list = prompter.request(methods::TASK_LIST, json!({"sessionId": sid}));
            let listed = prompter.response(list)["result"].take();
            let task_id = listed["tasks"][0]["task_id"].clone();
            let guide = prompter.request(
                methods::TASK_GUIDE,
                json!({"sessionId": sid, "taskId": task_id, "message": GUIDANCE}),
            );
            let mut guided = prompter.until_response(guide);
            if !guided.iter().any(queued_guidance) {
                guided.extend(prompter.until(queued_guidance));
            }
            script.reply(Reply::Text(REPLY));
            script.reply(Reply::Text(RETRIED_REPLY));
            script.reply(Reply::Text(OTHER_REPLY));
            prompter.turn(id, ALLOW_ONCE);
            let read = prompter.request(
                methods::TASK_TRANSCRIPT,
                json!({"sessionId": sid, "taskId": task_id}),
            );
            let page = prompter.response(read)["result"].take();
            host.shutdown();

            assert_eq!(listed["tasks"][0]["kind"], AGENT_KIND, "{listed}");
            assert_eq!(listed["tasks"][0]["state"], RUNNING, "{listed}");
            let answer = guided.iter().find(|frame| is_response(frame, guide));
            assert_eq!(
                answer.map(|frame| &frame["result"]),
                Some(&json!({"taskId": task_id, "state": RUNNING, "guidance": GUIDANCE_QUEUED}))
            );
            let queued = &guided.iter().find(|frame| queued_guidance(frame)).unwrap()["params"];
            assert_eq!(queued["event"]["task_id"], task_id);
            assert!(
                queued["event"]["text"]
                    .as_str()
                    .unwrap()
                    .ends_with(GUIDANCE)
            );
            assert_eq!(page["taskId"], task_id);
            assert_eq!(page["nextCursor"], Value::Null);
            let replies: Vec<&Value> = page["updates"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|update| update["sessionUpdate"] == updates::AGENT_MESSAGE_CHUNK)
                .map(|update| &update["content"]["text"])
                .collect();
            assert_eq!(replies, [REPLY, RETRIED_REPLY], "{page:#}");
        });
    }

    fn subagent_finished(frame: &Value) -> bool {
        frame["method"] == SUBAGENT_FINISHED
    }

    /// Guidance a client sends a background subagent that failed answers
    /// as queued, and the subagent takes it as the turn it runs next.
    #[test]
    fn guidance_to_a_failed_background_subagent_is_queued_and_runs() {
        isolated(|| {
            let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
                delegating(params(SELECTED_SPEC, models))
            });
            let mut prompter =
                host.connect_as(&json!({"_meta": {STRUCTURED_OUTPUT: 1, CLIENT_CHILD_WORK: true, CLIENT_CHILD_SESSIONS: true}}));
            let (cwd, script) = prompter.project(PROJECT);
            let (sid, _) = prompter.open(&cwd);
            script.reply(Reply::BackgroundTask { id: TASK_CALL_ID });
            let fails = || Reply::Routed {
                parent: REPLY,
                subagent: None,
            };
            script.reply(fails());
            script.reply(fails());
            let id = prompter.prompt(&sid, PROMPT);
            let mut turn = prompter.turn(id, ALLOW_ONCE);
            if !turn.iter().any(subagent_finished) {
                turn.extend(prompter.until(subagent_finished));
            }

            let failed =
                turn.iter().rfind(|frame| subagent_finished(frame)).unwrap()["params"].clone();
            let task_id = &failed["subagentId"];
            let guide = prompter.request(
                methods::TASK_GUIDE,
                json!({"sessionId": sid, "taskId": task_id, "message": GUIDANCE}),
            );
            let guided = prompter.response(guide)["result"].take();
            for _ in 0..CONTINUATION_REPLIES {
                script.reply(Reply::Routed {
                    parent: OTHER_REPLY,
                    subagent: Some(RETRIED_REPLY),
                });
            }
            let ended = prompter.until(subagent_finished).pop().unwrap()["params"].take();
            let continued = script.sent.try_iter().filter(|sent| delegated(sent)).last();
            host.shutdown();

            assert_eq!(failed["status"], FAILED, "{failed}");
            assert_eq!(
                guided,
                json!({"taskId": task_id, "state": GUIDANCE_QUEUED, "guidance": GUIDANCE_QUEUED})
            );
            let asked = continued.as_deref().and_then(<[Message]>::last).unwrap();
            assert!(
                asked.content.iter().any(
                    |block| matches!(block, ContentBlock::Text { text } if text.contains(GUIDANCE))
                ),
                "{asked:?}"
            );
            assert_eq!(&ended["subagentId"], task_id, "{ended}");
            assert_eq!(ended["status"], COMPLETED, "{ended}");
        });
    }

    fn keeping_task_queues(keeps: bool) -> Value {
        json!({"_meta": {STRUCTURED_OUTPUT: 1, CLIENT_CHILD_WORK: true, CLIENT_CHILD_SESSIONS: true, CLIENT_TASK_QUEUE: keeps}})
    }

    fn task_queue_changed(frame: &Value) -> bool {
        frame["method"] == TASK_QUEUE_CHANGED
    }

    fn task_queue_ended(frame: &Value) -> bool {
        frame["method"] == TASK_QUEUE_CHANGED && frame["params"]["ended"] == true
    }

    /// A client in a session whose turn left a subagent waiting on the model in the background.
    struct WaitingSubagent {
        client: Client,
        cwd: PathBuf,
        sid: Value,
        /// The answer that opened the session.
        opened: Value,
        task_id: Value,
        _script: Script,
        /// Holds the subagent's model request until it drops.
        _release: Sender<()>,
    }

    impl WaitingSubagent {
        /// Opens one for a client that claimed `capabilities`.
        fn open(host: &Host, capabilities: &Value) -> Self {
            let mut client = host.connect_as(capabilities);
            let (cwd, script) = client.project(PROJECT);
            let (sid, opened) = client.open(&cwd);
            let (release, held) = flume::bounded(0);
            script.reply(Reply::BackgroundTask { id: TASK_CALL_ID });
            for _ in 0..BACKGROUND_TURN_REQUESTS {
                script.reply(Reply::HeldSubagent {
                    parent: REPLY,
                    subagent: OTHER_REPLY,
                    release: held.clone(),
                });
            }
            let id = client.prompt(&sid, PROMPT);
            let mut turn = client.turn(id, ALLOW_ONCE);
            if !turn.iter().any(subagent_spawned) {
                turn.extend(client.until(subagent_spawned));
            }
            for _ in 0..BUILD_WORK_REQUESTS {
                script.requested();
            }
            let spawned = turn.iter().find(|frame| subagent_spawned(frame)).unwrap();
            Self {
                task_id: spawned["params"]["subagentId"].clone(),
                client,
                cwd,
                sid,
                opened,
                _script: script,
                _release: release,
            }
        }

        /// What the subagent's stored outcome handed back to the agent of its unread guidance,
        /// once the host stopped.
        fn handed_back(&self) -> Value {
            let session = self.sid.as_str().unwrap().parse::<SessionRef>().unwrap();
            let tasks = SessionDatabase::open(&StateDir::resolve().unwrap())
                .unwrap()
                .background_tasks(session.id())
                .unwrap();
            let task = tasks
                .iter()
                .find(|task| self.task_id == task.task_id.as_str())
                .unwrap();
            task.outcome.as_ref().unwrap()[UNDELIVERED_GUIDANCE].clone()
        }

        fn offers_task_queues(&self) -> bool {
            self.opened["_meta"][META_NAMESPACE]["features"]
                .as_array()
                .unwrap()
                .contains(&json!(TASK_QUEUE_FEATURE))
        }

        /// Sends the client's guidance to the subagent, which waits unread, answering every
        /// frame up to the answer.
        fn guide(&mut self) -> Vec<Value> {
            let guide = self.client.request(
                methods::TASK_GUIDE,
                json!({"sessionId": self.sid, "taskId": self.task_id, "message": GUIDANCE}),
            );
            let frames = self.client.until_response(guide);
            let guided = frames.last().unwrap();
            assert_eq!(guided["result"]["guidance"], GUIDANCE_QUEUED, "{guided}");
            frames
        }
    }

    /// Has `client` cancel `task_id`, answering every frame up to its queue's end.
    fn cancel_until_ended(client: &mut Client, sid: &Value, task_id: &Value) -> Vec<Value> {
        client.request(
            SUBAGENT_CANCEL,
            json!({"sessionId": sid, "subagentId": task_id}),
        );
        client.until(task_queue_ended)
    }

    /// A client keeping task queues lists the guidance it sent a task, and takes it back when
    /// the task ends without reading it.
    #[test]
    fn a_capable_clients_unread_guidance_returns_to_it() {
        isolated(|| {
            let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
                delegating(params(SELECTED_SPEC, models))
            });
            let mut waiting = WaitingSubagent::open(&host, &keeping_task_queues(true));
            waiting.guide();
            let list = waiting
                .client
                .request(TASK_QUEUE_LIST, json!({"sessionId": waiting.sid}));
            let listed = waiting.client.response(list)["result"].take();

            let ending = cancel_until_ended(&mut waiting.client, &waiting.sid, &waiting.task_id);
            host.shutdown();

            assert!(waiting.offers_task_queues(), "{}", waiting.opened);
            let queue = &listed["tasks"][0];
            assert_eq!(queue["taskId"], waiting.task_id, "{listed}");
            assert_eq!(queue["items"][0]["text"], GUIDANCE, "{listed}");
            assert!(queue["items"][0]["id"].is_string(), "{listed}");
            let ended = &ending.last().unwrap()["params"];
            assert_eq!(
                ended["withdrawn"],
                json!([{"id": queue["items"][0]["id"], "text": GUIDANCE}]),
                "{ended}"
            );
            assert_eq!(ended["items"], json!([]), "{ended}");
            assert_eq!(waiting.handed_back(), Value::Null);
        });
    }

    /// Guidance whose client is no longer attached when its task ends, or that never kept
    /// task queues, goes back to the agent: a client watching the queue sees it end without
    /// any coming back.
    #[test_case(true ; "a_detached_clients_guidance_goes_back_to_the_agent")]
    #[test_case(false ; "a_plain_clients_guidance_still_goes_back_to_the_agent")]
    fn guidance_its_author_cannot_take_back_goes_back_to_the_agent(capable: bool) {
        isolated(|| {
            let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
                delegating(params(SELECTED_SPEC, models))
            });
            let mut waiting = WaitingSubagent::open(&host, &keeping_task_queues(capable));
            let mut watcher = host.connect_as(&keeping_task_queues(true));
            watcher.reopen(methods::SESSION_RESUME, &waiting.sid, &waiting.cwd);
            let guided = waiting.guide();
            if capable {
                if !guided.iter().any(task_queue_changed) {
                    waiting.client.until(task_queue_changed);
                }
                waiting.client.hang_up().0.unwrap();
            }

            let mut ending = cancel_until_ended(&mut watcher, &waiting.sid, &waiting.task_id);
            if !ending.iter().any(subagent_finished) {
                ending.extend(watcher.until(subagent_finished));
            }
            let rest = if capable {
                Vec::new()
            } else {
                waiting.client.until(subagent_finished)
            };
            host.shutdown();

            assert_eq!(waiting.handed_back(), json!([GUIDANCE]));
            let ended = &ending.iter().find(|frame| task_queue_ended(frame)).unwrap()["params"];
            assert!(ended.get("withdrawn").is_none(), "{ended}");
            assert_eq!(waiting.offers_task_queues(), capable, "{}", waiting.opened);
            assert!(!rest.iter().any(task_queue_changed), "{rest:?}");
        });
    }

    /// A Plan prompt whose choice is to stop the Build work in hand stops the running turn and
    /// the session's background work with it, as the TUI's Stop does, and then runs.
    #[test]
    fn a_plan_choice_to_stop_ends_the_turn_and_its_background_work() {
        isolated(|| {
            let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
                delegating(params(SELECTED_SPEC, models))
            });
            let mut prompter = host.connect_as(&json!({"_meta": {
                STRUCTURED_OUTPUT: 1,
                CLIENT_CHILD_WORK: true, CLIENT_CHILD_SESSIONS: true,
                CLIENT_PLAN_CHOICE: true,
            }}));
            let (cwd, script) = prompter.project(PROJECT);
            let (sid, _) = prompter.open(&cwd);
            script.reply(Reply::BackgroundTask { id: TASK_CALL_ID });
            script.reply(Reply::Hang);
            script.reply(Reply::Hang);
            let running = prompter.prompt(&sid, PROMPT);
            loop {
                let frame = prompter.next();
                if frame["method"] == REQUEST_PERMISSION {
                    prompter.answer(&frame, ALLOW_ONCE);
                }
                if frame["method"] == SUBAGENT_SPAWNED {
                    break;
                }
            }
            for _ in 0..BUILD_WORK_REQUESTS {
                script.requested();
            }
            let planning = prompter.request(
                SESSION_SET_MODE,
                json!({"sessionId": sid, "modeId": MODE_PLAN}),
            );
            prompter.response(planning);

            let mut params = prompt_params(&sid, QUEUED);
            params["_meta"] = json!({META_NAMESPACE: {
                META_DELIVERY: DELIVERY_QUEUE,
                META_PLAN_CHOICE: PLAN_CHOICE_STOP,
            }});
            let stopping = prompter.request(methods::SESSION_PROMPT, params);
            let mut seen = prompter.until_response(running);
            script.reply(Reply::Text(REPLY));
            seen.extend(prompter.until_response(stopping));
            if !seen.iter().any(subagent_finished) {
                seen.extend(prompter.until(subagent_finished));
            }
            host.shutdown();

            let answered =
                |id| &seen.iter().find(|frame| is_response(frame, id)).unwrap()["result"];
            assert_eq!(answered(running)["stopReason"], CANCELLED);
            assert_eq!(answered(stopping)["stopReason"], END_TURN);
            let ended = &seen.iter().find(|frame| subagent_finished(frame)).unwrap()["params"];
            assert_eq!(ended["status"], CANCELLED, "{ended}");
        });
    }

    /// A structured client that never announced `caudra/planChoice`, in a session whose turn
    /// left a subagent running in the background and that then switched to Plan. Dropping the
    /// returned sender lets the subagent finish.
    fn plan_pending_on_a_subagent(host: &Host) -> (Client, Script, Value, Sender<()>) {
        let mut prompter =
            host.connect_as(&json!({"_meta": {STRUCTURED_OUTPUT: 1, CLIENT_CHILD_WORK: true, CLIENT_CHILD_SESSIONS: true}}));
        let (cwd, script) = prompter.project(PROJECT);
        let (sid, _) = prompter.open(&cwd);
        let (release, held) = flume::bounded(0);
        script.reply(Reply::BackgroundTask { id: TASK_CALL_ID });
        for _ in 0..BACKGROUND_TURN_REQUESTS {
            script.reply(Reply::HeldSubagent {
                parent: REPLY,
                subagent: OTHER_REPLY,
                release: held.clone(),
            });
        }
        let id = prompter.prompt(&sid, PROMPT);
        let turn = prompter.turn(id, ALLOW_ONCE);
        if !turn.iter().any(subagent_spawned) {
            prompter.until(subagent_spawned);
        }
        let planning = prompter.request(
            SESSION_SET_MODE,
            json!({"sessionId": sid, "modeId": MODE_PLAN}),
        );
        prompter.response(planning);
        (prompter, script, sid, release)
    }

    fn subagent_spawned(frame: &Value) -> bool {
        frame["method"] == SUBAGENT_SPAWNED
    }

    /// A stored session in `cwd` whose move into Plan waits on a background subagent a stop
    /// cut off.
    fn plan_pending_on_a_cut_off_subagent(cwd: &Path) -> Value {
        let state_dir = StateDir::resolve().unwrap();
        let plan = cwd.join(PLAN_FILE);
        fs::write(&plan, PROMPT).unwrap();
        let mut stored = StoredSession::new(SELECTED_SPEC, cwd.to_str().unwrap());
        stored.replace_messages(history_items(&[Message::user(PROMPT.into())]));
        stored.meta.mode = Some(StoredMode::Plan);
        stored.meta.execution_mode = Some(StoredMode::Build);
        stored.meta.plan_target = Some(stored_local_plan(&plan));
        stored.save(&state_dir).unwrap();
        let transcript = json!([Message::user(SUBAGENT_PROMPT.into())]).to_string();
        SessionDatabase::open(&state_dir)
            .unwrap()
            .save_background_task_runtime(
                stored.id,
                &TaskRecord {
                    payload: Default::default(),
                    owner: Default::default(),
                    created_at: 1,
                    updated_at: now_epoch(),
                    sequence: 1,
                    task_id: TASK_CALL_ID.into(),
                    invocation_id: TASK_CALL_ID.into(),
                    root_call_id: TASK_CALL_ID.into(),
                    generation: 1,
                    state: RUNNING.into(),
                    background: true,
                    receipt_accepted: true,
                    mode: MODE_BUILD.into(),
                    request: json!({"call_id": TASK_CALL_ID, "label": TASK_CALL_ID, "prompt": SUBAGENT_PROMPT}),
                    outcome: None,
                    output_ref: None,
                    spec: json!({ "mode": StoredMode::Build }),
                    events: Vec::new(),
                },
                &TranscriptWrite::Save(StoredTranscript::new(&transcript).unwrap()),
                &RuntimeRetry::new(None, &|| false),
            )
            .unwrap();
        json!(SessionRef::from(stored.id).to_string())
    }

    /// A session reopened on a move into Plan that waits for the background subagent a stop cut
    /// off, by a client that makes the Plan choice. Its load answer names Build in force while
    /// the restarted subagent runs, and an update clears it once Plan is adopted.
    #[test]
    fn a_reopened_switch_into_plan_names_the_mode_in_force_until_plan_is_adopted() {
        isolated(|| {
            let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
                resuming_interrupted(
                    ResumeInterrupted::Auto,
                    delegating(params(SELECTED_SPEC, models)),
                )
            });
            let (cwd, script) = host.connect().project(PROJECT);
            let sid = plan_pending_on_a_cut_off_subagent(&cwd);
            let mut chooser = host.connect_as(&json!({"_meta": {CLIENT_PLAN_CHOICE: true}}));

            let loaded = chooser.reopen(methods::SESSION_LOAD, &sid, &cwd);
            for _ in 0..REPORT_THEN_PROMPT_REQUESTS {
                script.reply(Reply::Text(RETRIED_REPLY));
            }
            let adopted = chooser.until(|frame| update_kind(frame) == Some(updates::CURRENT_MODE));
            host.shutdown();

            let modes = &loaded.last().unwrap()["result"]["modes"];
            assert_eq!(
                (
                    &modes["currentModeId"],
                    &modes["_meta"][META_NAMESPACE][META_IN_FORCE],
                    &adopted.last().unwrap()["params"]["update"],
                ),
                (
                    &json!(MODE_PLAN),
                    &json!(MODE_BUILD),
                    &json!({"sessionUpdate": updates::CURRENT_MODE, "currentModeId": MODE_PLAN}),
                ),
                "{IN_FORCE_SHOWN}"
            );
        });
    }

    /// The first queue listing that shows a prompt waiting.
    fn waiting_listing(client: &Client) -> Value {
        loop {
            let mut frames = client.until(|frame| frame["method"] == QUEUE_CHANGED);
            let listing = frames.pop().unwrap()["params"].take();
            if listing["items"]
                .as_array()
                .is_some_and(|items| !items.is_empty())
            {
                return listing;
            }
        }
    }

    fn request_texts(request: &[Message]) -> impl Iterator<Item = &str> {
        request
            .iter()
            .flat_map(|message| &message.content)
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
    }

    /// For each request sent so far that carried `text`, whether it ran in Plan.
    fn planned_carrying(sent: &[Vec<Message>], text: &str) -> Vec<bool> {
        sent.iter()
            .filter(|request| request_texts(request).any(|sent| sent.contains(text)))
            .map(|request| request_texts(request).any(|sent| sent.contains(PLAN_MODE_MARKER)))
            .collect()
    }

    const RUNS_ONCE_IN_PLAN: &str = "the prompt runs once, in Plan";

    const IN_FORCE_SHOWN: &str =
        "a reopened switch into Plan must name Build in force until Plan is adopted";

    const RUNS_AFTER_THE_REPORT: &str = "the prompt runs after the subagent and its report";

    /// A Plan prompt from a client that never announced `caudra/planChoice` is not refused
    /// while a background subagent runs. It waits for the subagent and its report, then runs
    /// in Plan.
    #[test]
    fn a_plain_plan_prompt_waits_for_a_background_subagent_and_runs_in_plan() {
        isolated(|| {
            let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
                delegating(params(SELECTED_SPEC, models))
            });
            let (mut prompter, script, sid, release) = plan_pending_on_a_subagent(&host);
            let planned = prompter.prompt(&sid, QUEUED);
            let waiting = waiting_listing(&prompter);
            for _ in 0..REPORT_THEN_PROMPT_REQUESTS {
                script.reply(Reply::Text(RETRIED_REPLY));
            }
            drop(release);
            let answered = prompter.response(planned);
            let sent: Vec<_> = script.sent.try_iter().collect();
            host.shutdown();

            assert_eq!(waiting["items"][0]["lane"], DELIVERY_QUEUE, "{waiting}");
            assert_eq!(answered["result"]["stopReason"], END_TURN, "{answered}");
            assert_eq!(
                planned_carrying(&sent, QUEUED),
                [true],
                "{RUNS_ONCE_IN_PLAN}"
            );
            assert!(
                request_texts(sent.last().unwrap()).any(|text| text.contains(QUEUED)),
                "{RUNS_AFTER_THE_REPORT}"
            );
        });
    }

    /// `session/cancel` without `runId`, on a session that runs no turn, withdraws the waiting
    /// Plan prompt and stops the background subagent it waited for.
    #[test]
    fn a_cancel_without_a_run_id_withdraws_a_waiting_plan_prompt_and_stops_the_work() {
        isolated(|| {
            let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
                delegating(params(SELECTED_SPEC, models))
            });
            let (mut prompter, _script, sid, _release) = plan_pending_on_a_subagent(&host);
            let planned = prompter.prompt(&sid, QUEUED);
            waiting_listing(&prompter);

            prompter.cancel(&sid);
            let mut seen = prompter.until_response(planned);
            if !seen.iter().any(subagent_finished) {
                seen.extend(prompter.until(subagent_finished));
            }
            host.shutdown();

            let answered = seen
                .iter()
                .find(|frame| is_response(frame, planned))
                .unwrap();
            assert_eq!(answered["result"]["stopReason"], CANCELLED, "{answered}");
            let ended = &seen.iter().find(|frame| subagent_finished(frame)).unwrap()["params"];
            assert_eq!(ended["status"], CANCELLED, "{ended}");
        });
    }

    /// `_caudra/queue/admission` with `interrupt` on the waiting Plan prompt stops the
    /// background subagent that would never end, and the prompt runs in Plan.
    #[test]
    fn an_interrupt_admission_frees_a_waiting_plan_prompt_from_background_work() {
        isolated(|| {
            let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
                delegating(params(SELECTED_SPEC, models))
            });
            let (mut prompter, script, sid, _release) = plan_pending_on_a_subagent(&host);
            let planned = prompter.prompt(&sid, QUEUED);
            let waiting = waiting_listing(&prompter);
            script.reply(Reply::Text(RETRIED_REPLY));

            let admitted = prompter.request(
                QUEUE_ADMISSION,
                json!({
                    "sessionId": sid,
                    "id": waiting["items"][0]["id"],
                    "expectedRevision": waiting["revision"],
                    "admission": DELIVERY_INTERRUPT,
                }),
            );
            let mut seen = prompter.until_response(planned);
            if !seen.iter().any(|frame| is_response(frame, admitted)) {
                seen.extend(prompter.until_response(admitted));
            }
            if !seen.iter().any(subagent_finished) {
                seen.extend(prompter.until(subagent_finished));
            }
            let sent: Vec<_> = script.sent.try_iter().collect();
            host.shutdown();

            let answer = |id| &seen.iter().find(|frame| is_response(frame, id)).unwrap()["result"];
            assert_eq!(answer(admitted)["outcome"]["status"], APPLIED, "{seen:#?}");
            assert_eq!(answer(planned)["stopReason"], END_TURN, "{seen:#?}");
            let ended = &seen.iter().find(|frame| subagent_finished(frame)).unwrap()["params"];
            assert_eq!(ended["status"], CANCELLED, "{ended}");
            assert_eq!(
                planned_carrying(&sent, QUEUED),
                [true],
                "{RUNS_ONCE_IN_PLAN}"
            );
        });
    }

    /// A client that reads `_caudra/*` hears that a subagent ended only once
    /// the task list says so, so a list read on hearing it agrees.
    #[test]
    fn a_task_list_read_on_a_subagent_end_shows_it_ended() {
        isolated(|| {
            let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
                delegating(params(SELECTED_SPEC, models))
            });
            let mut prompter =
                host.connect_as(&json!({"_meta": {STRUCTURED_OUTPUT: 1, CLIENT_CHILD_WORK: true, CLIENT_CHILD_SESSIONS: true}}));
            let (cwd, script) = prompter.project(PROJECT);
            let (sid, _) = prompter.open(&cwd);
            script.reply(Reply::Task { id: TASK_CALL_ID });
            script.reply(Reply::Text(REPLY));
            script.reply(Reply::Text(OTHER_REPLY));
            let id = prompter.prompt(&sid, PROMPT);

            let heard = prompter.until(|frame| frame["method"] == SUBAGENT_FINISHED);
            let list = prompter.request(methods::TASK_LIST, json!({"sessionId": sid}));
            let answered = prompter.responses(&[list, id]);
            host.shutdown();

            let finished = &heard.last().unwrap()["params"];
            assert_eq!(finished["status"], COMPLETED);
            let task = &answered[0]["result"]["tasks"][0];
            assert_eq!(task["task_id"], finished["subagentId"], "{task}");
            assert_eq!(task["state"], SUCCEEDED, "{task}");
            assert_eq!(answered[1]["result"]["stopReason"], END_TURN);
        });
    }

    fn transcript_saved(frame: &Value) -> bool {
        frame["method"] == methods::EVENT
            && frame["params"]["event"]["type"] == TRANSCRIPT_SAVED_EVENT
    }

    /// The first save of a running subagent's transcript that a read from
    /// its end then agrees with, and the page that read returned. A
    /// subagent whose transcript stopped changing is sure to have one.
    fn agreeing_save(client: &mut Client, sid: &Value) -> (Value, Value) {
        let mut heard = Vec::new();
        loop {
            if heard.is_empty() {
                heard = client.until(transcript_saved);
            }
            let saved = heard.pop().unwrap()["params"].take();
            let read = client.request(
                methods::TASK_TRANSCRIPT,
                json!({"sessionId": sid, "taskId": saved["event"]["taskId"], "from": FROM_END}),
            );
            let mut frames = client.until_response(read);
            let page = frames.pop().unwrap()["result"].take();
            if page["total"] == saved["event"]["messages"] {
                return (saved, page);
            }
            heard = frames.into_iter().filter(transcript_saved).collect();
        }
    }

    /// A structured client hears a running subagent's transcript saved, and
    /// reads what it saved back from its end, while the subagent waits on
    /// the client's answer to its call. Only a client of child sessions is
    /// told which snapshot the save is.
    #[test_case(json!({"_meta": {STRUCTURED_OUTPUT: 1}}), false ; "projected_hears_the_plain_save")]
    #[test_case(
        json!({"_meta": {STRUCTURED_OUTPUT: 1, CLIENT_CHILD_WORK: true, CLIENT_CHILD_SESSIONS: true}}),
        true
        ; "sessions_hear_its_snapshot"
    )]
    fn a_running_subagent_save_is_heard_and_read_back_from_its_end(
        capabilities: Value,
        snapshot: bool,
    ) {
        isolated(|| {
            let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
                delegating(params(SELECTED_SPEC, models))
            });
            let mut prompter = host.connect_as(&capabilities);
            let (cwd, script) = prompter.project(PROJECT);
            let (sid, _) = prompter.open(&cwd);
            script.reply(Reply::Task { id: TASK_CALL_ID });
            script.reply(Reply::Tool { id: TOOL_ID });
            let id = prompter.prompt(&sid, PROMPT);

            let mut asked = prompter.until(|frame| frame["method"] == REQUEST_PERMISSION);
            let (saved, page) = agreeing_save(&mut prompter, &sid);
            prompter.answer(&asked.pop().unwrap(), ALLOW_ONCE);
            script.reply(Reply::Text(REPLY));
            script.reply(Reply::Text(OTHER_REPLY));
            prompter.turn(id, ALLOW_ONCE);
            host.shutdown();

            assert_eq!(saved["sessionId"], sid);
            assert_eq!(saved["runId"], Value::Null);
            assert_eq!(page["taskId"], saved["event"]["taskId"]);
            assert_eq!(page["invocationId"], saved["event"]["invocationId"]);
            assert_eq!(page["prevCursor"], Value::Null, "{page:#}");
            assert_eq!(page["nextCursor"], Value::Null, "{page:#}");
            assert!(
                page["updates"]
                    .as_array()
                    .is_some_and(|updates| !updates.is_empty()),
                "{page:#}"
            );
            assert_eq!(
                saved["event"].get(SNAPSHOT_ID_FIELD).is_some(),
                snapshot,
                "{saved:#}"
            );
        });
    }

    /// A subagent cancelled once its transcript grew past a save the client
    /// heard is heard saved once more before its end, with every message a
    /// read from its end then shows.
    #[test]
    fn a_cancelled_subagent_last_save_is_heard_before_its_end() {
        isolated(|| {
            let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
                delegating(params(SELECTED_SPEC, models))
            });
            let mut prompter =
                host.connect_as(&json!({"_meta": {STRUCTURED_OUTPUT: 1, CLIENT_CHILD_WORK: true, CLIENT_CHILD_SESSIONS: true}}));
            let (cwd, script) = prompter.project(PROJECT);
            let (sid, _) = prompter.open(&cwd);
            script.reply(Reply::Task { id: TASK_CALL_ID });
            script.reply(Reply::Tool { id: TOOL_ID });
            let id = prompter.prompt(&sid, PROMPT);

            let mut asked = prompter.until(|frame| frame["method"] == REQUEST_PERMISSION);
            let (first, _) = agreeing_save(&mut prompter, &sid);
            script.reply(Reply::Hang);
            script.reply(Reply::Text(REPLY));
            prompter.answer(&asked.pop().unwrap(), ALLOW_ONCE);
            script.requested();
            let task_id = &first["event"]["taskId"];
            prompter.request(
                SUBAGENT_CANCEL,
                json!({"sessionId": sid, "subagentId": task_id}),
            );
            let ending = prompter.until(|frame| frame["method"] == SUBAGENT_FINISHED);
            let read = prompter.request(
                methods::TASK_TRANSCRIPT,
                json!({"sessionId": sid, "taskId": task_id, "from": FROM_END}),
            );
            let answered = prompter.responses(&[read, id]);
            host.shutdown();

            assert_eq!(ending.last().unwrap()["params"]["status"], CANCELLED);
            let last = &ending
                .iter()
                .rfind(|frame| transcript_saved(frame))
                .expect("the end's save is heard before the end")["params"]["event"];
            let total = &answered[0]["result"]["total"];
            assert_eq!(&last["messages"], total, "{ending:#?}");
            assert!(total.as_u64() > first["event"]["messages"].as_u64());
        });
    }

    /// A fork before a prompt opens on what came before it alone.
    #[test]
    fn a_fork_before_a_prompt_opens_on_what_came_before_it() {
        isolated(|| {
            let host = Host::start();
            let mut opener = host.connect();
            let (sid, cwd, message, _) = two_turns(&mut opener);

            let fork = opener.request(
                methods::SESSION_FORK_BEFORE,
                json!({"sessionId": sid, "cwd": cwd, "mcpServers": [], "messageId": message}),
            );
            let forked = opener.response(fork)["result"]["sessionId"].clone();
            let replayed = host.connect().load(&forked, &cwd);
            let source = host.connect().load(&sid, &cwd);
            host.shutdown();

            assert_ne!(forked, sid);
            assert_eq!(prompts(&replayed), [PROMPT]);
            assert_eq!(prompts(&source), [PROMPT, STEER]);
        });
    }

    fn pdf_prompt(sid: &Value, pdf: &str, message: &str) -> Value {
        json!({
            "sessionId": sid,
            "prompt": [
                {"type": "text", "text": PDF_QUESTION},
                blob_block(pdf, Some(PDF_MEDIA_TYPE)),
            ],
            "_meta": {"caudra": {"messageId": message}},
        })
    }

    /// The bytes of each PDF a request hands the model.
    fn sent_pdfs(messages: &[Message]) -> Vec<Option<&str>> {
        messages
            .iter()
            .flat_map(|message| &message.documents)
            .map(|document| document.data.as_deref())
            .collect()
    }

    /// The stored hash of each PDF the user's messages among `frames` list.
    fn shown_pdfs(frames: &[Value]) -> Vec<&Value> {
        frames
            .iter()
            .filter(|frame| update_kind(frame) == Some(updates::USER_MESSAGE_CHUNK))
            .filter_map(|frame| {
                frame["params"]["update"]["_meta"][META_NAMESPACE][META_DOCUMENTS].as_array()
            })
            .flatten()
            .map(|document| &document["stored"]["sha256"])
            .collect()
    }

    fn refusal(answer: &Value) -> &str {
        assert_eq!(answer["error"]["code"], i32::from(ErrorCode::InvalidParams));
        answer["error"]["data"].as_str().unwrap()
    }

    /// A PDF sent with a prompt reaches a model that reads PDFs with its
    /// bytes, and shows by its stored hash to the session's connections. After
    /// a restart a load shows it again, a retry sends it again, and a rewind
    /// gives it back whole. More pages than the model reads are refused.
    #[test]
    fn a_pdf_prompt_survives_a_restart_a_retry_and_a_rewind() {
        isolated_with(&[(ANTHROPIC_KEY_ENV, FAKE_API_KEY)], || {
            let reading = |models: &Models| params(FAST_SPEC, models);
            let mut model = Model::from_spec(FAST_SPEC).unwrap();
            model.supports_pdf = true;
            let too_long = format!(
                "{PDF_HEADER_BASE64}{}",
                PAGE_OBJECT_BASE64.repeat(model.pdf_page_budget() + 1)
            );
            let structured = json!({"_meta": {STRUCTURED_OUTPUT: 1}});
            let host = Host::start_with(CONNECTION_BUDGET_BYTES, reading);
            let mut opener = host.connect();
            let mut observer = host.connect_as(&structured);
            let (cwd, script) = opener.project(PROJECT);
            let (sid, _) = opener.open(&cwd);
            observer.load(&sid, &cwd);
            let message = MessageId::generate().to_string();
            let refused = opener.request(
                methods::SESSION_PROMPT,
                pdf_prompt(&sid, &too_long, &message),
            );
            let refused = opener.response(refused);
            script.reply(Reply::Text(REPLY));
            let id = opener.request(
                methods::SESSION_PROMPT,
                pdf_prompt(&sid, PDF_DATA, &message),
            );
            opener.until_response(id);
            let echoed =
                observer.until(|frame| frame["params"]["update"]["content"]["text"] == REPLY);
            let sent = script.last_sent();
            until_stored(&sid, &cwd, &[REPLY]);
            host.shutdown();

            let host = Host::start_with(CONNECTION_BUDGET_BYTES, reading);
            let script = script_for(&host.models, &cwd);
            let mut client = host.connect_as(&structured);
            let loaded = client.load(&sid, &cwd);
            script.reply(Reply::Text(RETRIED_REPLY));
            let retried = MessageId::generate().to_string();
            let retry = client.request(
                methods::SESSION_RETRY,
                json!({"sessionId": sid, "_meta": {"caudra": {"messageId": retried}}}),
            );
            client.until_response(retry);
            let resent = script.last_sent();
            client.load(&sid, &cwd);
            let rewind = client.request(
                methods::SESSION_REWIND,
                json!({"sessionId": sid, "messageId": retried}),
            );
            let rewound = client.response(rewind);
            host.shutdown();

            assert!(
                refusal(&refused).starts_with(PDF_PAGES_OVER_BUDGET),
                "{refused}"
            );
            assert_eq!(sent_pdfs(&sent), [Some(PDF_DATA)]);
            assert_eq!(sent_pdfs(&resent), [Some(PDF_DATA)]);
            let shown = shown_pdfs(&echoed);
            assert_eq!(shown.len(), 1, "{echoed:#?}");
            assert_eq!(shown_pdfs(&loaded), shown);
            assert_eq!(
                rewound["result"]["prompt"],
                json!([
                    {"type": "text", "text": PDF_QUESTION},
                    blob_block(PDF_DATA, Some(PDF_MEDIA_TYPE)),
                ])
            );
        });
    }

    /// A model that reads no PDF is told that one came with the prompt, by
    /// name and pages, and any other binary is refused.
    #[test]
    fn a_model_that_reads_no_pdf_is_told_one_was_attached() {
        isolated(|| {
            let host = Host::start();
            let mut client = host.connect();
            let (cwd, script) = client.project(PROJECT);
            let (sid, _) = client.open(&cwd);
            let mut zipped = pdf_prompt(&sid, PDF_DATA, &MessageId::generate().to_string());
            zipped["prompt"][1] = blob_block(PDF_DATA, Some(ZIP_MIME));
            let refused = client.request(methods::SESSION_PROMPT, zipped);
            let refused = client.response(refused);
            script.reply(Reply::Text(REPLY));
            let id = client.request(
                methods::SESSION_PROMPT,
                pdf_prompt(&sid, PDF_DATA, &MessageId::generate().to_string()),
            );
            client.until_response(id);
            let sent = script.last_sent();
            host.shutdown();

            assert_eq!(refusal(&refused), format!("{BINARY_RESOURCE}: {ZIP_MIME}"));
            assert!(sent_pdfs(&sent).is_empty());
            let note = sent
                .iter()
                .flat_map(|message| &message.content)
                .find_map(|block| match block {
                    ContentBlock::Text { text } if text.starts_with(DOCUMENT_UNREADABLE_PREFIX) => {
                        Some(text)
                    }
                    _ => None,
                })
                .expect("a note in place of the PDF");
            assert!(note.contains(PDF_NAME), "{note}");
        });
    }

    /// A resource link to a PDF in the session's directory reaches a model
    /// that reads PDFs as the PDF, and a load shows it by its stored hash. A
    /// rewind hands it back as the link and the PDF, and sending that again
    /// attaches the PDF once.
    #[test]
    fn a_linked_pdf_reaches_the_model_once_through_a_rewind() {
        isolated_with(&[(ANTHROPIC_KEY_ENV, FAKE_API_KEY)], || {
            let reading = |models: &Models| reading_files(params(FAST_SPEC, models));
            let structured = json!({"_meta": {STRUCTURED_OUTPUT: 1}});
            let host = Host::start_with(CONNECTION_BUDGET_BYTES, reading);
            let mut client = host.connect_as(&structured);
            let (cwd, script) = client.project(PROJECT);
            let pdf = pdf_bytes(LINKED_PDF_PAGES);
            fs::write(cwd.join(LINKED_PDF), &pdf).unwrap();
            let link = Url::from_file_path(cwd.canonicalize().unwrap().join(LINKED_PDF)).unwrap();
            let (sid, _) = client.open(&cwd);
            let message = MessageId::generate().to_string();
            script.reply(Reply::Text(REPLY));
            let id = client.request(
                methods::SESSION_PROMPT,
                json!({
                    "sessionId": sid,
                    "prompt": [
                        {"type": "text", "text": PDF_QUESTION},
                        {"type": "resource_link", "name": LINKED_PDF, "uri": link.as_str()},
                    ],
                    "_meta": {"caudra": {"messageId": message}},
                }),
            );
            client.until_response(id);
            let sent = script.last_sent();
            let rewind = client.request(
                methods::SESSION_REWIND,
                json!({"sessionId": sid, "messageId": message}),
            );
            let mut rewound = client.response(rewind);
            let prompt = rewound["result"]["prompt"].take();
            client.load(&sid, &cwd);
            script.reply(Reply::Text(RETRIED_REPLY));
            let resend = client.request(
                methods::SESSION_PROMPT,
                json!({
                    "sessionId": sid,
                    "prompt": prompt,
                    "_meta": {"caudra": {"messageId": MessageId::generate().to_string()}},
                }),
            );
            client.until_response(resend);
            let resent = script.last_sent();
            until_stored(&sid, &cwd, &[RETRIED_REPLY]);
            host.shutdown();

            let host = Host::start_with(CONNECTION_BUDGET_BYTES, reading);
            script_for(&host.models, &cwd);
            let loaded = host.connect_as(&structured).load(&sid, &cwd);
            host.shutdown();

            let encoded = DocumentSource::attached_bytes(LINKED_PDF, &pdf)
                .unwrap()
                .data;
            assert_eq!(sent_pdfs(&sent), [encoded.as_deref()]);
            let kinds: Vec<_> = prompt
                .as_array()
                .unwrap()
                .iter()
                .map(|block| block["type"].as_str())
                .collect();
            assert_eq!(kinds, REWOUND_LINKED_PDF.map(Some));
            assert_eq!(prompt[2]["resource"]["blob"].as_str(), encoded.as_deref());
            assert_eq!(sent_pdfs(&resent), [encoded.as_deref()]);
            assert_eq!(shown_pdfs(&loaded).len(), 1, "{loaded:#?}");
        });
    }

    /// The session's other connections see a linked PDF by its stored hash
    /// once the turn stores it, under the prompt's message id, and a load
    /// shows it once.
    #[test]
    fn a_linked_pdf_shows_live_to_other_connections_and_once_on_load() {
        isolated_with(&[(ANTHROPIC_KEY_ENV, FAKE_API_KEY)], || {
            let reading = |models: &Models| reading_files(params(FAST_SPEC, models));
            let structured = json!({"_meta": {STRUCTURED_OUTPUT: 1}});
            let host = Host::start_with(CONNECTION_BUDGET_BYTES, reading);
            let mut opener = host.connect();
            let mut observer = host.connect_as(&structured);
            let (cwd, script) = opener.project(PROJECT);
            fs::write(cwd.join(LINKED_PDF), pdf_bytes(LINKED_PDF_PAGES)).unwrap();
            let link = Url::from_file_path(cwd.canonicalize().unwrap().join(LINKED_PDF)).unwrap();
            let (sid, _) = opener.open(&cwd);
            observer.load(&sid, &cwd);
            let message = MessageId::generate().to_string();
            script.reply(Reply::Text(REPLY));
            let id = opener.request(
                methods::SESSION_PROMPT,
                json!({
                    "sessionId": sid,
                    "prompt": [
                        {"type": "text", "text": PDF_QUESTION},
                        {"type": "resource_link", "name": LINKED_PDF, "uri": link.as_str()},
                    ],
                    "_meta": {"caudra": {"messageId": message}},
                }),
            );
            opener.until_response(id);
            let watched =
                observer.until(|frame| frame["params"]["update"]["content"]["text"] == REPLY);
            until_stored(&sid, &cwd, &[REPLY]);
            host.shutdown();

            let host = Host::start_with(CONNECTION_BUDGET_BYTES, reading);
            script_for(&host.models, &cwd);
            let loaded = host.connect_as(&structured).load(&sid, &cwd);
            host.shutdown();

            let shown = shown_pdfs(&watched);
            assert_eq!(shown.len(), 1, "{watched:#?}");
            assert_eq!(shown_pdfs(&loaded), shown, "{loaded:#?}");
            let listed: Vec<_> = watched
                .iter()
                .filter(|frame| {
                    frame["params"]["update"]["_meta"][META_NAMESPACE][META_DOCUMENTS].is_array()
                })
                .map(|frame| &frame["params"]["update"]["messageId"])
                .collect();
            assert_eq!(listed, [message.as_str()]);
        });
    }

    /// Stores `prompt` as the one turn of a session, then loads it after a
    /// restart on a connection that takes lines of at most
    /// [`BROWSER_LINE_BYTES`], as a browser does, and returns every update
    /// of the prompt the load replays.
    fn prompt_loaded_in_a_browser(prompt: Value) -> Vec<Value> {
        let host = Host::start();
        let mut opener = host.connect();
        let (cwd, script) = opener.project(PROJECT);
        let (sid, _) = opener.open(&cwd);
        script.reply(Reply::Text(REPLY));
        let id = opener.request(
            methods::SESSION_PROMPT,
            json!({"sessionId": sid, "prompt": prompt}),
        );
        opener.until_response(id);
        until_stored(&sid, &cwd, &[REPLY]);
        host.shutdown();

        let host = Host::start();
        script_for(&host.models, &cwd);
        let mut browser = host.connect_taking(BROWSER_LINE_BYTES);
        let id = browser.request(
            methods::SESSION_LOAD,
            json!({"sessionId": sid, "cwd": cwd, "mcpServers": []}),
        );
        let mut lines = Vec::new();
        loop {
            let line = browser.next_line();
            let answered = is_response(&parse(&line), id);
            lines.push(line);
            if answered {
                break;
            }
        }
        host.shutdown();

        assert!(
            lines.iter().all(|line| line.len() <= BROWSER_LINE_BYTES),
            "a line is over the limit"
        );
        lines
            .iter()
            .map(|line| parse(line))
            .filter(|frame| update_kind(frame) == Some(updates::USER_MESSAGE_CHUNK))
            .map(|mut frame| frame["params"]["update"].take())
            .collect()
    }

    /// A stored prompt longer than a browser takes in one line loads there
    /// whole, in chunks of the one message, each within the browser's limit.
    #[test]
    fn stored_prompt_over_a_connections_line_limit_loads_whole_in_chunks() {
        isolated(|| {
            let prompt = LONG_PROMPT_LINE.repeat(LONG_PROMPT_BYTES / LONG_PROMPT_LINE.len());

            let chunks = prompt_loaded_in_a_browser(json!([{"type": "text", "text": prompt}]));

            assert!(chunks.len() > 1, "the prompt went in one chunk");
            assert!(
                chunks
                    .iter()
                    .all(|chunk| chunk["messageId"] == chunks[0]["messageId"])
            );
            let loaded: String = chunks
                .iter()
                .map(|chunk| chunk["content"]["text"].as_str().unwrap())
                .collect();
            assert!(
                loaded == prompt,
                "the prompt loaded {} of {} bytes",
                loaded.len(),
                prompt.len()
            );
        });
    }

    /// A stored image larger than a browser takes in one line loads there as
    /// a notice in its place, beside the prompt's text.
    #[test]
    fn stored_image_over_a_connections_line_limit_loads_as_a_notice() {
        isolated(|| {
            let image = json!({
                "type": "image",
                "data": IMAGE_BASE64_CHARACTER.repeat(LARGE_IMAGE_BASE64_BYTES),
                "mimeType": PNG_MIME,
            });

            let blocks =
                prompt_loaded_in_a_browser(json!([{"type": "text", "text": PROMPT}, image]));

            let contents: Vec<&Value> = blocks.iter().map(|block| &block["content"]).collect();
            assert!(
                contents.iter().all(|content| content["type"] == "text"),
                "{contents:#?}"
            );
            assert_eq!(contents[0]["text"], PROMPT);
            assert!(
                contents[1]["text"]
                    .as_str()
                    .unwrap()
                    .contains(NOT_SHOWN_IN_THE_BROWSER),
                "{contents:#?}"
            );
        });
    }

    #[test]
    fn first_answer_resolves_the_ask_for_everyone() {
        isolated(|| {
            let host = Host::start();
            let mut first = host.connect();
            let mut second = host.connect();
            let (cwd, script) = first.project(PROJECT);
            let (sid, _) = first.open(&cwd);
            second.load(&sid, &cwd);
            script.reply(Reply::Tool { id: TOOL_ID });
            script.reply(Reply::Text(REPLY));
            let id = first.prompt(&sid, PROMPT);
            let asked = first
                .until(|frame| frame["method"] == REQUEST_PERMISSION)
                .pop()
                .unwrap();
            let also_asked = second
                .until(|frame| frame["method"] == REQUEST_PERMISSION)
                .pop()
                .unwrap();
            assert_eq!(also_asked["id"], asked["id"]);

            second.answer(&also_asked, ALLOW_ONCE);
            let mut frames = first.until(|frame| frame["method"] == REQUEST_RESOLVED_METHOD);
            first.answer(&asked, REJECT_ONCE);
            frames.extend(first.until_response(id));

            let resolved = position(&frames, |frame| frame["method"] == REQUEST_RESOLVED_METHOD);
            assert_eq!(frames[resolved]["params"]["requestId"], asked["id"]);
            position(&frames, is_completed_call);
            assert_eq!(frames.last().unwrap()["result"]["stopReason"], END_TURN);
            assert!(
                drained(&mut second)
                    .iter()
                    .all(|frame| frame["method"] != REQUEST_RESOLVED_METHOD),
                "the connection that answered is not told it was answered"
            );
            host.shutdown();
        });
    }

    /// A connection that attaches mid-turn reads the stored conversation,
    /// then what the turn sent so far, its prompt first, then the rest of it
    /// live: exactly what a connection attached all along read of the turn.
    #[test]
    fn late_attach_replays_then_streams_without_gap() {
        isolated(|| {
            let host = Host::start();
            let mut first = host.connect();
            let (cwd, script) = first.project(PROJECT);
            let sid = prompted(&mut first, &cwd, &script);
            let mut watcher = host.connect();
            watcher.load(&sid, &cwd);
            script.reply(Reply::Tool { id: TOOL_ID });
            let id = first.prompt(&sid, PROMPT);
            let asked = first
                .until(|frame| frame["method"] == REQUEST_PERMISSION)
                .pop()
                .unwrap();
            first.answer(&asked, ALLOW_ONCE);
            first.until(is_completed_call);

            let mut late = host.connect();
            let attached = late.load(&sid, &cwd);
            script.reply(Reply::Text(OTHER_REPLY));
            first.until_response(id);
            let streamed = drained(&mut late);
            let watched = drained(&mut watcher);

            let started = position(&attached, |frame| frame["method"] == TURN_STARTED_METHOD);
            let (stored, kept) = attached.split_at(started);
            assert_eq!(prompts_in(stored), [&json!(PROMPT)]);
            assert!(
                stored.iter().all(|frame| !names_call(frame, TOOL_ID)),
                "storage does not hold the running turn yet: {stored:#?}"
            );
            let mut seen = session_updates(kept);
            seen.extend(session_updates(&streamed));
            let live = session_updates(&watched);
            assert_eq!(live[0]["update"]["content"]["text"], PROMPT);
            assert_eq!(seen, live);
            host.shutdown();
        });
    }

    /// Loading again mid-turn replays the conversation again, but tells of
    /// the turn and its open question only once, and repeats nothing live.
    #[test]
    fn a_repeated_load_mid_turn_tells_of_the_turn_once() {
        isolated(|| {
            let host = Host::start();
            let mut prompter = host.connect();
            let mut observer = host.connect();
            let (cwd, script) = prompter.project(PROJECT);
            let (sid, _) = prompter.open(&cwd);
            script.reply(Reply::Tool { id: TOOL_ID });
            script.reply(Reply::Text(REPLY));
            let id = prompt_named(&mut prompter, &sid);
            let asked = prompter
                .until(|frame| frame["method"] == REQUEST_PERMISSION)
                .pop()
                .unwrap();

            let loads = [observer.load(&sid, &cwd), observer.load(&sid, &cwd)];
            prompter.answer(&asked, ALLOW_ONCE);
            prompter.until_response(id);
            let mut after = observer.until(|frame| frame["method"] == TURN_ENDED_METHOD);
            after.extend(drained(&mut observer));

            for load in &loads {
                assert_eq!(prompts_in(load), [&json!(PROMPT)], "{load:#?}");
            }
            assert!(prompts_in(&after).is_empty(), "{after:#?}");
            let seen = [loads.concat(), after].concat();
            assert_eq!(
                turn_notices(&seen),
                started_then_ended(&sid, END_TURN).each_ref()
            );
            let asks = seen
                .iter()
                .filter(|frame| frame["method"] == REQUEST_PERMISSION)
                .count();
            assert_eq!(asks, 1, "{seen:#?}");
            host.shutdown();
        });
    }

    /// What a frame tells a client of a subagent, in either shape a client
    /// reads subagents in. A progress report leaves it working as it was.
    #[derive(Debug, PartialEq)]
    enum Shown {
        Working,
        Ended,
    }

    fn shown(frame: &Value) -> Option<Shown> {
        if update_kind(frame) == Some(updates::SUBAGENT) {
            return match frame["params"]["update"]["state"]["state"].as_str() {
                Some(RUNNING) => Some(Shown::Working),
                Some(IDLE) => Some(Shown::Ended),
                _ => None,
            };
        }
        match frame["method"].as_str() {
            Some(SUBAGENT_SPAWNED) => Some(Shown::Working),
            Some(SUBAGENT_FINISHED) => Some(Shown::Ended),
            _ => None,
        }
    }

    fn subagent_frames(frames: &[Value]) -> Vec<(Shown, &Value)> {
        frames
            .iter()
            .filter_map(|frame| shown(frame).map(|shown| (shown, frame)))
            .collect()
    }

    /// A connection that attaches while a subagent works is shown it
    /// working, then its end, as a connection attached all along was shown
    /// it, and that one is sent nothing twice.
    #[test_case(json!({"_meta": {STRUCTURED_OUTPUT: 1, CLIENT_CHILD_WORK: true, CLIENT_CHILD_SESSIONS: true}}), methods::SESSION_LOAD ; "sessions_load")]
    #[test_case(json!({"_meta": {STRUCTURED_OUTPUT: 1, CLIENT_CHILD_WORK: true, CLIENT_CHILD_SESSIONS: true}}), methods::SESSION_RESUME ; "sessions_resume")]
    #[test_case(json!({"subagents": {}}), methods::SESSION_LOAD ; "standard_load")]
    #[test_case(json!({"subagents": {}}), methods::SESSION_RESUME ; "standard_resume")]
    fn a_connection_attaching_mid_subagent_is_shown_it_working_then_ended(
        capabilities: Value,
        reopen: &str,
    ) {
        isolated(|| {
            let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
                delegating(params(SELECTED_SPEC, models))
            });
            let mut prompter = host.connect_as(&capabilities);
            let mut watcher = host.connect_as(&capabilities);
            let (cwd, script) = prompter.project(PROJECT);
            let (sid, _) = prompter.open(&cwd);
            watcher.load(&sid, &cwd);
            script.reply(Reply::Task { id: TASK_CALL_ID });
            let id = prompter.prompt(&sid, PROMPT);
            let mut watched = watcher.until(|frame| shown(frame) == Some(Shown::Working));

            let mut late = host.connect_as(&capabilities);
            let mut attached = late.reopen(reopen, &sid, &cwd);
            attached.extend(drained(&mut late));
            watched.extend(drained(&mut watcher));
            script.reply(Reply::Text(REPLY));
            script.reply(Reply::Text(OTHER_REPLY));
            prompter.turn(id, ALLOW_ONCE);
            let after = late.until(|frame| frame["method"] == TURN_ENDED_METHOD);
            watched.extend(watcher.until(|frame| frame["method"] == TURN_ENDED_METHOD));

            let watched = subagent_frames(&watched);
            let kinds: Vec<&Shown> = watched.iter().map(|(shown, _)| shown).collect();
            assert_eq!(kinds, [&Shown::Working, &Shown::Ended], "{watched:#?}");
            let attached = subagent_frames(&attached);
            assert_eq!(attached, watched[..1], "shown it working on attach");
            assert_eq!(subagent_frames(&after), watched[1..], "then shown its end");
            host.shutdown();
        });
    }

    /// What every frame of a subagent's work carries to name it, in the
    /// shape `announce` shows it in: the subagent id a child-sessions client reads
    /// it by, or the child session a standard one reads it on.
    fn subagent_marker(announce: &Value) -> String {
        let params = &announce["params"];
        params["subagentId"]
            .as_str()
            .or(params["update"]["sessionId"].as_str())
            .expect("an announce names its subagent")
            .to_owned()
    }

    /// A connection attaching after a subagent ran a call is introduced to
    /// the subagent before anything it did, in either shape a client reads
    /// subagents in.
    #[test_case(json!({"_meta": {STRUCTURED_OUTPUT: 1, CLIENT_CHILD_WORK: true, CLIENT_CHILD_SESSIONS: true}}), methods::SESSION_LOAD ; "sessions_load")]
    #[test_case(json!({"_meta": {STRUCTURED_OUTPUT: 1, CLIENT_CHILD_WORK: true, CLIENT_CHILD_SESSIONS: true}}), methods::SESSION_RESUME ; "sessions_resume")]
    #[test_case(json!({"subagents": {}}), methods::SESSION_LOAD ; "standard_load")]
    #[test_case(json!({"subagents": {}}), methods::SESSION_RESUME ; "standard_resume")]
    fn a_connection_attaching_mid_subagent_is_introduced_to_it_before_its_work(
        capabilities: Value,
        reopen: &str,
    ) {
        isolated(|| {
            let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
                delegating(params(SELECTED_SPEC, models))
            });
            let mut prompter = host.connect_as(&capabilities);
            let (cwd, script) = prompter.project(PROJECT);
            let (sid, _) = prompter.open(&cwd);
            script.reply(Reply::Task { id: TASK_CALL_ID });
            script.reply(Reply::Tool { id: TOOL_ID });
            let id = prompter.prompt(&sid, PROMPT);
            lines_until(&mut prompter, |frame| {
                update_kind(frame) == Some(updates::TOOL_CALL_UPDATE)
                    && [COMPLETED, FAILED].contains(
                        &frame["params"]["update"]["status"]
                            .as_str()
                            .unwrap_or_default(),
                    )
            });

            let mut late = host.connect_as(&capabilities);
            let mut seen = late.reopen(reopen, &sid, &cwd);
            script.reply(Reply::Text(REPLY));
            script.reply(Reply::Text(OTHER_REPLY));
            prompter.turn(id, ALLOW_ONCE);
            seen.extend(late.until(|frame| frame["method"] == TURN_ENDED_METHOD));

            let (_, announce) = subagent_frames(&seen)
                .into_iter()
                .next()
                .expect("the subagent is shown");
            let marker = subagent_marker(announce);
            let naming: Vec<&Value> = seen
                .iter()
                .filter(|frame| frame.to_string().contains(&marker))
                .collect();
            assert_eq!(naming.first(), Some(&announce), "{seen:#?}");
            assert!(
                naming.iter().any(|frame| shown(frame).is_none()),
                "{seen:#?}"
            );
            host.shutdown();
        });
    }

    fn titling_host() -> Host {
        Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
            titling(params(SELECTED_SPEC, models))
        })
    }

    fn titles(frames: &[Value]) -> Vec<&Value> {
        frames
            .iter()
            .filter(|frame| update_kind(frame) == Some(updates::SESSION_INFO))
            .map(|frame| &frame["params"]["update"]["title"])
            .collect()
    }

    /// A session its first prompt named, past a second turn: a turn starts
    /// only once storage holds the one before it, so nothing kept of the
    /// first run reaches a connection attaching now.
    fn named(client: &mut Client, cwd: &Path, script: &Script) -> Value {
        let (sid, _) = client.open(cwd);
        let id = client.prompt(&sid, PROMPT);
        client.until(|frame| update_kind(frame) == Some(updates::SESSION_INFO));
        script.reply(Reply::Text(REPLY));
        client.until_response(id);
        script.reply(Reply::Text(OTHER_REPLY));
        let id = client.prompt(&sid, PROMPT);
        client.until_response(id);
        sid
    }

    /// A connection attaching to a named session is told its name once, as
    /// the one attached already was, which is told nothing again.
    #[test_case(false, methods::SESSION_LOAD ; "load")]
    #[test_case(false, methods::SESSION_RESUME ; "resume")]
    #[test_case(true, methods::SESSION_LOAD ; "load_after_a_restart")]
    #[test_case(true, methods::SESSION_RESUME ; "resume_after_a_restart")]
    fn a_connection_attaching_to_a_named_session_is_told_its_name(restarted: bool, reopen: &str) {
        isolated(|| {
            let host = titling_host();
            let mut opener = host.connect();
            let (cwd, script) = opener.project(PROJECT);
            let sid = named(&mut opener, &cwd, &script);
            let (host, mut first) = if restarted {
                host.shutdown();
                let host = titling_host();
                script_for(&host.models, &cwd);
                let mut first = host.connect();
                let mut opened = first.reopen(reopen, &sid, &cwd);
                opened.extend(drained(&mut first));
                assert_eq!(titles(&opened), [SESSION_TITLE], "{opened:#?}");
                (host, first)
            } else {
                (host, opener)
            };

            let mut late = host.connect();
            let mut attached = late.reopen(reopen, &sid, &cwd);
            attached.extend(drained(&mut late));
            let after = drained(&mut first);

            assert_eq!(titles(&attached), [SESSION_TITLE], "{attached:#?}");
            assert!(titles(&after).is_empty(), "{after:#?}");
            host.shutdown();
        });
    }

    fn asking_host() -> Host {
        Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
            resuming_interrupted(ResumeInterrupted::Ask, params(SELECTED_SPEC, models))
        })
    }

    fn texts(messages: &[Message]) -> impl Iterator<Item = &str> {
        messages
            .iter()
            .flat_map(|message| &message.content)
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
    }

    /// How many times each request the model got carries the resume reminder.
    fn resumes_in(sent: &[Vec<Message>]) -> Vec<usize> {
        sent.iter()
            .map(|messages| {
                texts(messages)
                    .filter(|text| text.contains(NUDGE_OPEN))
                    .count()
            })
            .collect()
    }

    /// Whether `messages` carry the client's prompt once, after the resume reminder.
    fn ends_with_prompt(messages: &[Message]) -> bool {
        let said: Vec<_> = texts(messages).collect();
        let prompts: Vec<_> = (0..said.len())
            .filter(|&at| said[at] == AFTER_THE_CRASH)
            .collect();
        let resumed = said.iter().rposition(|text| text.contains(NUDGE_OPEN));
        matches!((prompts.as_slice(), resumed), ([prompt], Some(resume)) if *prompt > resume)
    }

    /// Whether `response` was told a main turn was cut off, and whether it
    /// says the interruption is still open.
    fn interruption(response: &Value) -> (Option<bool>, bool) {
        let caudra = &response["result"]["_meta"][META_NAMESPACE];
        (
            caudra[META_INTERRUPTED]["main"].as_bool(),
            caudra[META_INTERRUPTION_OPEN] == true,
        )
    }

    /// A stored session a crash cut off mid-turn, its project, and the
    /// script its turns answer from.
    fn crashed(host: &Host) -> (PathBuf, Script, Value) {
        let (cwd, script) = host.connect().project(PROJECT);
        let mut stored = StoredSession::new(SELECTED_SPEC, cwd.to_str().unwrap());
        stored.replace_messages(history_items(&[Message::user(PROMPT.into())]));
        stored.meta.open_run = Some(StoredOpenRun::start(None, false, 0));
        stored.save(&StateDir::resolve().unwrap()).unwrap();
        (cwd, script, json!(SessionRef::from(stored.id).to_string()))
    }

    /// Resumes `sid`, asking to leave what was cut off if `leaves`, as a
    /// take-over does for the page it opens the session for.
    fn resume_leaving(client: &mut Client, sid: &Value, cwd: &Path, leaves: bool) -> Value {
        let id = client.request(
            methods::SESSION_RESUME,
            json!({
                "sessionId": sid,
                "cwd": cwd,
                "mcpServers": [],
                "_meta": { META_NAMESPACE: { META_LEAVE_INTERRUPTED: leaves } },
            }),
        );
        client.response(id)
    }

    /// Under `ask`, a resume that opens a session a crash cut off mid-turn, asking to
    /// leave what was cut off, answers without it, and the next load is
    /// told; one that does not ask is told itself. Both say it is open.
    #[test_case(true, [(None, true), (Some(true), true)] ; "leaves_it_for_the_next_load")]
    #[test_case(false, [(Some(true), true), (None, true)] ; "is_told_itself")]
    fn a_resume_after_a_crash_can_leave_the_interrupted_notice_for_the_next_load(
        leaves: bool,
        told: [(Option<bool>, bool); 2],
    ) {
        isolated(|| {
            let host = asking_host();
            let (cwd, _script, sid) = crashed(&host);

            let resumed = resume_leaving(&mut host.connect(), &sid, &cwd, leaves);
            let loaded = host.connect().load(&sid, &cwd).pop().unwrap();

            assert_eq!(
                [interruption(&resumed), interruption(&loaded)],
                told,
                "{resumed:#?} {loaded:#?}"
            );
            host.shutdown();
        });
    }

    /// Under `ask`, a run that starts after a resume left what was cut off picks it back
    /// up, so a load after it is told nothing was cut off, nor that anything
    /// still is.
    #[test]
    fn a_run_after_a_resume_that_left_the_interrupted_notice_ends_it() {
        isolated(|| {
            let host = asking_host();
            let (cwd, script, sid) = crashed(&host);
            let mut opener = host.connect();
            resume_leaving(&mut opener, &sid, &cwd, true);

            script.reply(Reply::Text(REPLY));
            let id = opener.prompt(&sid, PROMPT);
            opener.until_response(id);
            let loaded = host.connect().load(&sid, &cwd).pop().unwrap();

            assert_eq!(interruption(&loaded), (None, false), "{loaded:#?}");
            host.shutdown();
        });
    }

    /// Under `ask`, what a crash cut off stays open for every client that loads the
    /// session, though only the first is told what it was, until a run
    /// starts: every client attached then is told it ended, and a load while
    /// the run still waits on its model, having stored no reply, finds it
    /// closed.
    #[test]
    fn the_interruption_stays_open_for_every_load_until_a_run_starts() {
        isolated(|| {
            let host = asking_host();
            let (cwd, script, sid) = crashed(&host);
            let mut first = host.connect();
            let told = first.load(&sid, &cwd).pop().unwrap();
            let mut second = host.connect();
            let attached = second.load(&sid, &cwd).pop().unwrap();

            script.reply(Reply::Hang);
            let running = first.prompt(&sid, PROMPT);
            script.requested();
            let ended = [&first, &second].map(|client| {
                client
                    .until(|frame| frame["method"] == INTERRUPTION_ENDED_METHOD)
                    .pop()
                    .unwrap()["params"]["sessionId"]
                    .clone()
            });
            let during = host.connect().load(&sid, &cwd).pop().unwrap();
            first.cancel(&sid);
            first.until_response(running);

            assert_eq!(ended, [sid.clone(), sid]);
            assert_eq!(
                [&told, &attached, &during].map(interruption),
                [(Some(true), true), (None, true), (None, false)],
            );
            host.shutdown();
        });
    }

    /// Under `auto`, a resume that asks to leave what was cut off holds the
    /// automatic resume, so the next load is still told, and the cut-off
    /// turn resumes once, in the first run a client starts.
    #[test]
    fn a_resume_that_leaves_the_notice_holds_the_automatic_resume() {
        isolated(|| {
            let host = Host::start();
            let (cwd, script, sid) = crashed(&host);
            let resumed = resume_leaving(&mut host.connect(), &sid, &cwd, true);
            let mut loader = host.connect();
            let loaded = loader.load(&sid, &cwd).pop().unwrap();

            script.reply(Reply::Text(REPLY));
            let id = loader.prompt(&sid, AFTER_THE_CRASH);
            loader.until_response(id);
            let sent: Vec<_> = script.sent.try_iter().collect();

            assert_eq!(
                [interruption(&resumed), interruption(&loaded)],
                [(None, true), (Some(true), true)],
                "{AUTOMATIC_RESUME_LEFT}"
            );
            assert_eq!(resumes_in(&sent), [1], "{AUTOMATIC_RESUME_LEFT}");
            assert!(ends_with_prompt(&sent[0]), "{AUTOMATIC_RESUME_LEFT}");
            host.shutdown();
        });
    }

    /// Only what the crash cut off is left: a turn a pause cuts off later goes on by itself.
    #[test]
    fn a_resume_that_leaves_the_notice_still_holds_a_paused_turn() {
        isolated(|| {
            let host = Host::start();
            let (cwd, script, sid) = crashed(&host);
            let mut client = host.connect();
            resume_leaving(&mut client, &sid, &cwd, true);

            script.reply(Reply::Hang);
            let running = client.prompt(&sid, AFTER_THE_CRASH);
            script.requested();
            SessionDatabase::open_state(&StateDir::resolve().unwrap())
                .unwrap()
                .spaces()
                .changed(GENERAL, |space| space.paused = true);
            let ended = client.response(running);

            let message = ended["error"]["message"].as_str().unwrap();
            assert!(is_held_notice(message), "{ended:#?}");
            assert_eq!(ended["error"]["data"][DATA_KIND], LIMIT_REFUSED_KIND);
            host.shutdown();
        });
    }

    /// Under `auto`, loading a session a crash cut off mid-turn resumes it on
    /// its own, once: the client's next prompt runs after it and resumes
    /// nothing again, and a later load finds nothing open.
    #[test]
    fn a_crashed_session_resumes_once_on_load() {
        isolated(|| {
            let host = Host::start();
            let (cwd, script, sid) = crashed(&host);
            let mut loader = host.connect();

            script.reply(Reply::Text(REPLY));
            loader.load(&sid, &cwd);
            script.requested();
            script.reply(Reply::Text(OTHER_REPLY));
            let id = loader.prompt(&sid, AFTER_THE_CRASH);
            loader.until_response(id);
            let sent: Vec<_> = script.sent.try_iter().collect();
            let later = host.connect().load(&sid, &cwd).pop().unwrap();

            assert_eq!(resumes_in(&sent), [1, 1], "{RESUMED_ONCE}");
            assert!(ends_with_prompt(&sent[1]), "{RESUMED_ONCE}");
            assert_eq!(interruption(&later), (None, false), "{RESUMED_ONCE}");
            host.shutdown();
        });
    }

    /// Two clients loading a crashed session at once start one session, and
    /// it resumes once.
    #[test]
    fn two_clients_loading_a_crashed_session_at_once_resume_it_once() {
        isolated(|| {
            let host = Host::start();
            let (cwd, script, sid) = crashed(&host);
            let mut first = host.connect();
            let mut second = host.connect();
            let load = json!({"sessionId": sid, "cwd": cwd, "mcpServers": []});

            script.reply(Reply::Text(REPLY));
            let first_load = first.request(methods::SESSION_LOAD, load.clone());
            let second_load = second.request(methods::SESSION_LOAD, load);
            first.until_response(first_load);
            second.until_response(second_load);
            script.requested();
            script.reply(Reply::Text(OTHER_REPLY));
            let id = first.prompt(&sid, AFTER_THE_CRASH);
            first.until_response(id);
            let sent: Vec<_> = script.sent.try_iter().collect();

            assert_eq!(resumes_in(&sent), [1, 1], "{RESUMED_ONCE}");
            assert!(ends_with_prompt(&sent[1]), "{RESUMED_ONCE}");
            host.shutdown();
        });
    }

    /// A prompt sent with the load of a crashed session goes first if it
    /// reaches the queue before the automatic resume starts, and then carries
    /// the resume in its own run; otherwise it waits for the resume's run.
    /// Either way the cut-off turn resumes once and the prompt is answered
    /// last.
    #[test]
    fn a_prompt_sent_with_the_load_of_a_crashed_session_resumes_it_once() {
        isolated(|| {
            let host = Host::start();
            let (cwd, script, sid) = crashed(&host);
            let mut loader = host.connect();

            script.reply(Reply::Text(REPLY));
            script.replies.send(Reply::Text(OTHER_REPLY)).unwrap();
            let load = loader.request(
                methods::SESSION_LOAD,
                json!({"sessionId": sid, "cwd": cwd, "mcpServers": []}),
            );
            let id = loader.prompt(&sid, AFTER_THE_CRASH);
            let answered = loader.responses(&[load, id]).pop().unwrap();
            let sent: Vec<_> = script.sent.try_iter().collect();

            assert_eq!(answered["result"]["stopReason"], END_TURN, "{answered:#?}");
            assert!(
                matches!(resumes_in(&sent).as_slice(), [1] | [1, 1]),
                "{RESUMED_ONCE}"
            );
            assert!(ends_with_prompt(sent.last().unwrap()), "{RESUMED_ONCE}");
            host.shutdown();
        });
    }

    /// A prompt steered into a running turn reaches every connection, its
    /// own prompter's too, once the turn takes it in, ahead of what answers
    /// it. The prompt that started the turn is not shown back to its client.
    #[test]
    fn a_steer_reaches_every_connection_when_the_turn_takes_it() {
        isolated(|| {
            let host = Host::start();
            let mut prompter = host.connect();
            let mut observer = host.connect();
            let (cwd, script) = prompter.project(PROJECT);
            let (sid, _) = prompter.open(&cwd);
            observer.load(&sid, &cwd);
            script.reply(Reply::Tool { id: TOOL_ID });
            let id = prompter.prompt(&sid, PROMPT);
            let asked = prompter
                .until(|frame| frame["method"] == REQUEST_PERMISSION)
                .pop()
                .unwrap();

            let mut params = prompt_params(&sid, STEER);
            params["_meta"] = json!({"promptId": STEER_PROMPT_ID, "caudra": {"delivery": "steer"}});
            let steered = prompter.request(methods::SESSION_PROMPT, params);
            script.reply(Reply::Text(REPLY));
            prompter.answer(&asked, ALLOW_ONCE);
            let mut frames = prompter.until_response(id);
            frames.extend(prompter.until_response(steered));
            let seen = drained(&mut observer);

            assert_eq!(prompts_in(&frames), [&json!(STEER)], "{frames:#?}");
            assert_eq!(prompts_in(&seen), [&json!(PROMPT), &json!(STEER)]);
            let steer = position(&seen, |frame| {
                update_kind(frame) == Some(updates::USER_MESSAGE_CHUNK)
                    && frame["params"]["update"]["content"]["text"] == STEER
            });
            let reply = position(&seen, |frame| {
                frame["params"]["update"]["content"]["text"] == REPLY
            });
            assert!(steer < reply, "{seen:#?}");
            host.shutdown();
        });
    }

    /// The last connection leaves a turn running, and the session runs on:
    /// one that attaches after finds it still busy with that turn.
    #[test]
    fn a_session_runs_on_after_its_last_connection_leaves() {
        isolated(|| {
            let host = Host::start();
            let mut first = host.connect();
            let (cwd, script) = first.project(PROJECT);
            let sid = prompted(&mut first, &cwd, &script);
            script.reply(Reply::Hang);
            first.prompt(&sid, PROMPT);
            script.requested();

            first.hang_up().0.unwrap();
            let mut second = host.connect();
            second.load(&sid, &cwd);
            let id = second.prompt(&sid, PROMPT);
            let refused = second.response(id);

            assert_eq!(refused["error"]["code"], INVALID_REQUEST, "{refused}");
            assert_eq!(refused["error"]["message"], PROMPT_ACTIVE);
            host.shutdown();
        });
    }

    /// The opener stops reading as its session opens, then leaves. The
    /// session goes on serving the connection still there.
    #[test]
    fn a_session_whose_opener_stopped_reading_serves_the_rest() {
        isolated(|| {
            let host = Host::start();
            let (_release, released) = flume::bounded(0);
            let mut opener = host.connect_through(|pipe| StopsReadingAt {
                pipe,
                marker: SESSION_ID_FIELD,
                marked: false,
                released,
            });
            opener.initialize();
            let (cwd, script) = opener.project(PROJECT);
            let id = opener.request(methods::SESSION_NEW, json!({"cwd": cwd, "mcpServers": []}));
            let sid = opener.response(id)["result"]["sessionId"].take();
            drop(opener.input.take());

            let mut other = host.connect();
            other.load(&sid, &cwd);
            script.reply(Reply::Text(REPLY));
            let id = other.prompt(&sid, PROMPT);
            let frames = other.until_response(id);

            position(&frames, |frame| {
                update_kind(frame) == Some(updates::AGENT_MESSAGE_CHUNK)
            });
            assert_eq!(frames.last().unwrap()["result"]["stopReason"], END_TURN);
            host.shutdown();
        });
    }

    /// A host whose connections each queue at most [`SMALL_BUDGET_BYTES`].
    fn small_host() -> Host {
        Host::start_with(SMALL_BUDGET_BYTES, |models| params(SELECTED_SPEC, models))
    }

    /// A prompt that alone outgrows [`SMALL_BUDGET_BYTES`].
    fn past_the_budget() -> String {
        PROMPT.repeat(2 * SMALL_BUDGET_BYTES / PROMPT.len())
    }

    /// A conversation larger than the connection's budget loads for a client
    /// that keeps reading, and the next turn reaches it after the replay.
    #[test]
    fn a_conversation_past_the_budget_loads_for_a_client_that_reads() {
        isolated(|| {
            let host = small_host();
            let mut opener = host.connect();
            let (cwd, script) = opener.project(PROJECT);
            let (sid, _) = opener.open(&cwd);
            let long_prompt = past_the_budget();
            script.reply(Reply::Text(REPLY));
            let id = opener.prompt(&sid, &long_prompt);
            opener.until_response(id);

            let mut loader = host.connect();
            let replayed = loader.load(&sid, &cwd);
            script.reply(Reply::Text(OTHER_REPLY));
            let id = opener.prompt(&sid, PROMPT);
            opener.until_response(id);
            let live = drained(&mut loader);

            assert_eq!(prompts_in(&replayed), [&json!(long_prompt)]);
            assert_eq!(prompts_in(&live), [&json!(PROMPT)]);
            host.shutdown();
        });
    }

    /// A stored conversation larger than the connection's budget loads for
    /// a client that keeps reading once the host restarted, which runs the
    /// session no more.
    #[test]
    fn a_conversation_past_the_budget_loads_cold_after_a_restart() {
        isolated(|| {
            let host = small_host();
            let mut opener = host.connect();
            let (cwd, script) = opener.project(PROJECT);
            let (sid, _) = opener.open(&cwd);
            let long_prompt = past_the_budget();
            script.reply(Reply::Text(REPLY));
            let id = opener.prompt(&sid, &long_prompt);
            opener.until_response(id);
            host.shutdown();

            let host = small_host();
            let _script = script_for(&host.models, &cwd);
            let mut loader = host.connect();
            let replayed = loader.load(&sid, &cwd);

            assert_eq!(prompts_in(&replayed), [&json!(long_prompt)]);
            host.shutdown();
        });
    }

    /// Polls a shutdown once, which asks the host to stop, then drops it.
    fn shut_down_midway(host: AcpHost) {
        let _ = future::block_on(future::poll_once(host.shutdown()));
    }

    /// Dropping the host, or a shutdown of it before that finished, stops it
    /// as shutting it down does: the running prompt is answered, the session
    /// lets go of its lease, and the client is hung up on.
    #[test_case(drop ; "dropped")]
    #[test_case(shut_down_midway ; "shutdown_dropped_midway")]
    fn dropping_the_host_stops_its_sessions(stop: fn(AcpHost)) {
        isolated(|| {
            let host = Host::start();
            let mut client = host.connect();
            let (cwd, script) = client.project(PROJECT);
            let (sid, _) = client.open(&cwd);
            script.reply(Reply::Hang);
            let id = client.prompt(&sid, PROMPT);
            script.requested();

            stop(host.host);
            let frames = client.rest();

            let answered = &frames[position(&frames, |frame| is_response(frame, id))];
            assert_eq!(answered["result"]["stopReason"], CANCELLED);
            assert!(lease_is_free(&sid));
        });
    }

    /// A session still starting when the host shuts down is started and
    /// stopped with the rest: its runtime shuts down and its lease is free.
    /// What arrives meanwhile is refused.
    #[test]
    fn shutdown_settles_a_session_still_starting() {
        isolated(|| {
            let mut held = None;
            let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
                let mut params = params(SELECTED_SPEC, models);
                held = Some(HeldStart::hold(&mut params));
                params
            });
            let held = held.unwrap();
            let mut client = host.connect();
            let (cwd, _script) = client.project(PROJECT);
            let starting =
                client.request(methods::SESSION_NEW, json!({"cwd": cwd, "mcpServers": []}));
            held.entered.recv_timeout(FRAME_TIMEOUT).unwrap();

            let mut stopping = Box::pin(host.host.shutdown());
            let _ = future::block_on(future::poll_once(&mut stopping));
            let listed = client.request(methods::SESSION_LIST, json!({}));
            let refused = client.response(listed);
            held.release.send(()).unwrap();
            smol::block_on(stopping).unwrap();
            let frames = client.rest();

            assert_eq!(refused["error"]["data"][DATA_DETAILS], SHUTTING_DOWN);
            let started = &frames[position(&frames, |frame| is_response(frame, starting))];
            assert!(held.stopped.try_recv().is_ok(), "the runtime shut down");
            assert!(lease_is_free(&started["result"]["sessionId"]));
        });
    }

    /// The host names a session with its directory from the start it begins
    /// until its close settles.
    #[test]
    fn host_lists_its_sessions_from_start_until_closed() {
        isolated(|| {
            let mut held = None;
            let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
                let mut params = params(SELECTED_SPEC, models);
                held = Some(HeldStart::hold(&mut params));
                params
            });
            let held = held.unwrap();
            let mut client = host.connect();
            let (cwd, _script) = client.project(PROJECT);
            let listed = || smol::block_on(host.host.sessions());
            let starting =
                client.request(methods::SESSION_NEW, json!({"cwd": cwd, "mcpServers": []}));
            held.entered.recv_timeout(FRAME_TIMEOUT).unwrap();

            let while_starting = listed();
            held.release.send(()).unwrap();
            let sid = client.response(starting)["result"]["sessionId"].take();
            let open = listed();
            let close = client.request(methods::SESSION_CLOSE, json!({"sessionId": sid}));
            let settled = client.request(methods::SESSION_CLOSE, json!({"sessionId": sid}));
            client.responses(&[close, settled]);
            let closed = listed();
            host.shutdown();

            let id = sid.as_str().unwrap().parse().unwrap();
            let session = OpenSession { id, cwd: Some(cwd) };
            assert_eq!(while_starting, slice::from_ref(&session));
            assert_eq!(open, [session]);
            assert!(closed.is_empty(), "{closed:?}");
        });
    }

    /// A start the host took before a removal claimed its worktree is
    /// listed there, holding the removal off, and one sent after the claim
    /// is refused: exactly one of the two goes ahead, in either order. The
    /// start is held before it opens storage, so no lease names it yet.
    #[test_case(true ; "start_first")]
    #[test_case(false ; "claim_first")]
    fn a_start_and_a_claim_on_one_worktree_never_both_go_ahead(start_first: bool) {
        isolated(|| {
            let mut held = None;
            let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
                let mut params = params(SELECTED_SPEC, models);
                held = Some(HeldStarts::hold(&mut params, |_, step| {
                    step == StartStep::Opening
                }));
                params
            });
            let held = held.unwrap();
            let mut client = host.connect();
            let (cwd, _script) = client.project(PROJECT);
            let new_session = json!({"cwd": cwd, "mcpServers": []});
            let claim = || smol::block_on(host.host.claim(&cwd)).unwrap();
            let listed = || smol::block_on(host.host.sessions());

            let (answer, listing, _claim) = if start_first {
                let starting = client.request(methods::SESSION_NEW, new_session);
                let paused = held.next();
                let claimed = claim();
                let listing = listed();
                drop(paused);
                (client.response(starting), listing, claimed)
            } else {
                let claimed = claim();
                let starting = client.request(methods::SESSION_NEW, new_session);
                (client.response(starting), listed(), claimed)
            };

            let held_off = listing
                .iter()
                .any(|open| open.cwd.as_ref().is_some_and(|open| open.starts_with(&cwd)));
            let refused = answer["error"]["message"]
                .as_str()
                .is_some_and(|message| message.ends_with(BEING_REMOVED));
            assert_eq!((held_off, refused), (start_first, !start_first), "{answer}");
        });
    }

    /// A claim covers its worktree however the start or the claim reaches
    /// it, and lets starts in again once dropped.
    #[test_case(true ; "start_through_a_symlink")]
    #[test_case(false ; "claim_through_a_symlink")]
    fn a_claim_refuses_starts_where_a_symlink_leads(start_through_link: bool) {
        isolated(|| {
            let host = Host::start();
            let mut client = host.connect();
            let (cwd, _script) = client.project(PROJECT);
            let link = cwd.with_file_name(LINKED_PROJECT);
            symlink(&cwd, &link).unwrap();
            let _link_script = script_for(&client.models, &link);
            let (claimed, started) = if start_through_link {
                (&cwd, &link)
            } else {
                (&link, &cwd)
            };
            let new_session = json!({"cwd": started, "mcpServers": []});
            let claim = smol::block_on(host.host.claim(claimed)).unwrap();

            let refused = client.request(methods::SESSION_NEW, new_session.clone());
            let refused = client.response(refused);
            drop(claim);
            let started = client.request(methods::SESSION_NEW, new_session);
            let started = client.response(started);

            let message = refused["error"]["message"].as_str().unwrap_or_default();
            assert!(message.ends_with(BEING_REMOVED), "{refused}");
            assert!(started["result"]["sessionId"].is_string(), "{started}");
            host.shutdown();
        });
    }

    /// A front end opening a tab outside the host's loop finds a claimed
    /// worktree being removed, anywhere inside it, until the claim is
    /// dropped.
    #[test]
    fn a_front_end_finds_a_claimed_worktree_being_removed_until_the_claim_goes() {
        isolated(|| {
            let host = Host::start();
            let client = host.connect();
            let (cwd, _script) = client.project(PROJECT);
            let inside = cwd.join(NESTED_DIR);
            let publisher = host.host.publisher();
            let claim = smol::block_on(host.host.claim(&cwd)).unwrap();

            let while_claimed = (
                publisher.being_removed(&cwd),
                publisher.being_removed(&inside),
            );
            drop(claim);
            smol::block_on(host.host.sessions());
            let after = publisher.being_removed(&cwd);

            assert_eq!(while_claimed, (true, true));
            assert!(!after);
            host.shutdown();
        });
    }

    /// A turn the session took first keeps it open, named, and a prompt the
    /// host gets after the close is answered as for any closed session,
    /// never run: whichever comes first, the other does not go ahead.
    #[test_case(true ; "prompt_first")]
    #[test_case(false ; "close_first")]
    fn a_prompt_and_a_removal_close_never_both_go_ahead(prompt_first: bool) {
        isolated(|| {
            let host = Host::start();
            let mut client = host.connect();
            let (cwd, script) = client.project(PROJECT);
            let sid = prompted(&mut client, &cwd, &script);
            let id: CaudraSessionId = sid.as_str().unwrap().parse().unwrap();
            let claim = smol::block_on(host.host.claim(&cwd)).unwrap();

            if prompt_first {
                script.reply(Reply::Hang);
                let running = client.prompt(&sid, PROMPT);
                script.requested();
                let answer =
                    smol::block_on(claim.close_idle(&[id], None, Instant::now() + CLOSING_WITHIN));
                client.cancel(&sid);
                let ended = client.response(running);

                assert_eq!(
                    answer,
                    IdleClose::Busy {
                        working: vec![id],
                        stopping: Vec::new()
                    }
                );
                assert_eq!(ended["result"]["stopReason"], CANCELLED);
            } else {
                script.reply(Reply::Text(REPLY));
                let closing = claim.close_idle(&[id], None, Instant::now() + CLOSING_WITHIN);
                let refused = client.prompt(&sid, PROMPT);
                let answer = smol::block_on(closing);
                let frames = client.until_response(refused);

                assert_eq!(answer, IdleClose::Closed);
                let told = frames
                    .iter()
                    .find(|frame| frame["method"] == SESSION_CLOSED_METHOD)
                    .unwrap_or_else(|| panic!("no close notice in {frames:#?}"));
                assert_eq!(told["params"], json!({"sessionId": sid, "worktree": cwd}));
                let refused = frames.last().unwrap();
                assert_eq!(refused["error"]["code"], RESOURCE_NOT_FOUND, "{refused}");
                assert!(script.requests.is_empty(), "{RAN_AFTER_CLOSE}");
                assert!(lease_is_free(&sid), "{LEASE_KEPT}");
            }
            host.shutdown();
        });
    }

    /// A stopping host closes nothing for a removal, since it keeps each
    /// session until it has stopped, and says so.
    #[test]
    fn a_stopping_host_closes_nothing_for_a_removal() {
        isolated(|| {
            let mut held = None;
            let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
                let mut params = params(SELECTED_SPEC, models);
                held = Some(HeldStarts::hold(&mut params, |_, step| {
                    step == StartStep::Opening
                }));
                params
            });
            let held = held.unwrap();
            let mut client = host.connect();
            let (cwd, _script) = client.project(PROJECT);
            let (other, _other_script) = client.project(OTHER_PROJECT);
            let claim = smol::block_on(host.host.claim(&other)).unwrap();
            let running =
                smol::block_on(claim.close_idle(&[], None, Instant::now() + CLOSING_WITHIN));
            let claimed_late = host.host.claim(&other);
            client.request(methods::SESSION_NEW, json!({"cwd": cwd, "mcpServers": []}));
            let paused = held.next();

            let mut stopping = Box::pin(host.host.shutdown());
            let _ = future::block_on(future::poll_once(&mut stopping));
            let listed = client.request(methods::SESSION_LIST, json!({}));
            let refused = client.response(listed);
            let while_stopping =
                smol::block_on(claim.close_idle(&[], None, Instant::now() + CLOSING_WITHIN));
            let late = smol::block_on(claimed_late);
            drop(paused);
            smol::block_on(stopping).unwrap();

            assert_eq!(refused["error"]["data"][DATA_DETAILS], SHUTTING_DOWN);
            assert_eq!(running, IdleClose::Closed);
            assert_eq!(while_stopping, IdleClose::Stopping);
            assert!(late.is_none(), "{CLAIMED_WHILE_STOPPING}");
        });
    }

    /// A host whose sessions stop once the test lets them, giving each
    /// [`SHORT_STOP`] first, with a client and a stored session it runs in
    /// `cwd`.
    fn slow_to_stop(ending: Ending) -> (Host, SlowStops, Client, PathBuf, Value) {
        let mut slow = None;
        let host = Host::stopping_within(SHORT_STOP, CONNECTION_BUDGET_BYTES, |models| {
            let (params, stops) = stopping_slowly(params(SELECTED_SPEC, models), ending);
            slow = Some(stops);
            params
        });
        let mut client = host.connect();
        let (cwd, script) = client.project(PROJECT);
        let sid = prompted(&mut client, &cwd, &script);
        (host, slow.unwrap(), client, cwd, sid)
    }

    /// Has the host close `id` for a removal of `cwd`, and returns its answer.
    fn close_for_removal(host: &Host, cwd: &Path, id: CaudraSessionId) -> IdleClose {
        let claim = smol::block_on(host.host.claim(cwd)).unwrap();
        smol::block_on(claim.close_idle(&[id], None, Instant::now() + CLOSING_WITHIN))
    }

    fn still_stopping(id: CaudraSessionId) -> IdleClose {
        IdleClose::Busy {
            working: Vec::new(),
            stopping: vec![id],
        }
    }

    /// A session whose stop outlasts its time still runs in its worktree:
    /// the host lists it there and keeps its lease, a removal hears it is
    /// still stopping however often it asks, and a load is refused at once.
    /// Once its stop ends, the removal goes ahead and the session loads
    /// again, with no restart.
    #[test]
    fn a_session_still_stopping_holds_its_worktree_until_its_stop_ends() {
        isolated(|| {
            let (host, SlowStops { release, stopped }, mut client, cwd, sid) =
                slow_to_stop(Ending::Stops);
            let id: CaudraSessionId = sid.as_str().unwrap().parse().unwrap();

            let first = close_for_removal(&host, &cwd, id);
            let listed = smol::block_on(host.host.sessions());
            let refused = client.load(&sid, &cwd).pop().unwrap();
            let again = close_for_removal(&host, &cwd, id);
            let leased = !lease_is_free(&sid);
            drop(release);
            let settled = stopped
                .recv_timeout(FRAME_TIMEOUT)
                .map(|session| session.0.to_string());
            let after = close_for_removal(&host, &cwd, id);
            let reloaded = client.load(&sid, &cwd).pop().unwrap();

            assert_eq!(first, still_stopping(id));
            assert_eq!(
                listed,
                [OpenSession {
                    id,
                    cwd: Some(cwd.clone())
                }]
            );
            let message = refused["error"]["message"].as_str().unwrap_or_default();
            assert!(message.ends_with(STILL_STOPPING), "{refused}");
            assert_eq!(again, still_stopping(id));
            assert!(leased, "{STOPPING_LEASE_FREED}");
            assert_eq!(settled.as_deref(), Ok(sid.as_str().unwrap()));
            assert_eq!(after, IdleClose::Closed);
            assert!(reloaded["result"].is_object(), "{reloaded}");
            // SHORT_STOP also bounds the reloaded session's own stop, which a
            // loaded machine can outlast, failing the shutdown as it should.
            drop(host);
        });
    }

    /// A shutdown fails while a session is still stopping, whether its stop
    /// outlasted its time before or as the host stops it, so the server
    /// keeps every sign that it runs, and the session keeps its lease.
    #[test_case(true ; "closed_before")]
    #[test_case(false ; "stopped_by_the_shutdown")]
    fn a_shutdown_while_a_session_is_still_stopping_fails(closed_before: bool) {
        isolated(|| {
            let (host, SlowStops { release, .. }, _client, cwd, sid) = slow_to_stop(Ending::Stops);
            let id: CaudraSessionId = sid.as_str().unwrap().parse().unwrap();
            if closed_before {
                assert_eq!(close_for_removal(&host, &cwd, id), still_stopping(id));
            }

            let stopped = smol::block_on(host.host.shutdown());
            let leased = !lease_is_free(&sid);
            drop(release);

            assert!(stopped.is_err(), "{STOPPED_WHILE_STOPPING}");
            assert!(leased, "{STOPPING_LEASE_FREED}");
        });
    }

    /// A session whose stop outlasted its time, then failed, leaves a
    /// runtime that may still run, so the host's shutdown fails and the
    /// server keeps every sign that it runs.
    #[test]
    fn a_shutdown_after_a_late_stop_failed_fails() {
        isolated(|| {
            let (host, SlowStops { release, stopped }, _client, cwd, sid) =
                slow_to_stop(Ending::Fails);
            let id: CaudraSessionId = sid.as_str().unwrap().parse().unwrap();
            assert_eq!(close_for_removal(&host, &cwd, id), still_stopping(id));
            drop(release);
            let settled = stopped
                .recv_timeout(FRAME_TIMEOUT)
                .map(|session| session.0.to_string());

            let shutdown = smol::block_on(host.host.shutdown());

            assert_eq!(settled.as_deref(), Ok(sid.as_str().unwrap()));
            assert!(shutdown.is_err(), "{STOPPED_AFTER_LATE_FAILURE}");
        });
    }

    /// Asking for a claim returns before its worktree's path is resolved,
    /// which happens once the answer is awaited, so an owner that asks while
    /// holding the host, as `caudra serve` does, never holds it through
    /// file system work.
    #[test]
    fn a_claim_resolves_its_path_once_awaited() {
        isolated(|| {
            let mut host = Host::start();
            let (cwd, _script) = host.connect().project(PROJECT);
            let (entered, resolving) = mpsc::channel();
            let (release, released) = mpsc::channel::<()>();
            let released = Mutex::new(released);
            host.host.resolving = Some(Arc::new(move || {
                let _ = entered.send(());
                let _ = released.lock().unwrap().recv();
            }));
            let (asked, returned) = mpsc::channel();

            let claimed = thread::scope(|scope| {
                let claiming = scope.spawn(|| {
                    let claim = host.host.claim(&cwd);
                    let _ = asked.send(());
                    smol::block_on(claim)
                });
                let returned_first = returned.recv_timeout(FRAME_TIMEOUT).is_ok();
                let resolved_after = resolving.recv_timeout(FRAME_TIMEOUT).is_ok();
                let _ = release.send(());
                let claimed = claiming.join().unwrap();
                assert!(returned_first && resolved_after, "{RESOLVED_WHEN_ASKED}");
                claimed
            });

            assert!(claimed.is_some());
            host.shutdown();
        });
    }

    /// A start that ends once its server stopped listening stops the session
    /// it started rather than leave it running unseen.
    #[test]
    fn a_start_its_server_no_longer_hears_stops_its_session() {
        isolated(|| {
            let models = Models::default();
            let cwd = TempDir::new().unwrap();
            let _script = script_for(&models, cwd.path());
            let mut params = params(SELECTED_SPEC, &models);
            let held = HeldStart::hold(&mut params);
            let storage = StateDir::resolve().unwrap();
            let mut test = TestServer::initialized();
            test.server.params = Arc::new(params);
            test.server.storage = storage.clone();
            test.server.handle_message(json!({
                "jsonrpc": "2.0",
                "id": START_ID,
                "method": methods::SESSION_NEW,
                "params": {"cwd": cwd.path(), "mcpServers": []},
            }));
            held.entered.recv_timeout(FRAME_TIMEOUT).unwrap();

            drop(test);
            held.release.send(()).unwrap();

            held.stopped
                .recv_timeout(FRAME_TIMEOUT)
                .expect("the started session's runtime shut down");
            let started = StoredSession::list(cwd.path().to_str().unwrap(), &storage).unwrap();
            assert_eq!(started.len(), 1, "the session started");
        });
    }

    /// Sessions holding conversations past [`SMALL_BUDGET_BYTES`], stored by
    /// a host since shut down, and a server to load them that `held` holds
    /// each read of them for.
    struct StoredPastTheBudget {
        test: TestServer,
        held: HeldStarts,
        sids: Vec<Value>,
        cwd: PathBuf,
        /// Keeps the project the sessions ran in.
        _opener: Client,
        _script: Script,
    }

    impl StoredPastTheBudget {
        fn new(sessions: usize) -> Self {
            let host = small_host();
            let mut opener = host.connect();
            let (cwd, script) = opener.project(PROJECT);
            let long_prompt = past_the_budget();
            let sids = (0..sessions)
                .map(|_| {
                    let (sid, _) = opener.open(&cwd);
                    script.reply(Reply::Text(REPLY));
                    let id = opener.prompt(&sid, &long_prompt);
                    opener.until_response(id);
                    sid
                })
                .collect();
            host.shutdown();
            let models = Models::default();
            let script = script_for(&models, &cwd);
            let mut params = params(SELECTED_SPEC, &models);
            let held = HeldStarts::hold(&mut params, |_, step| step == StartStep::ReadingHistory);
            let mut test = TestServer::initialized();
            test.server.params = Arc::new(params);
            test.server.storage = StateDir::resolve().unwrap();
            Self {
                test,
                held,
                sids,
                cwd,
                _opener: opener,
                _script: script,
            }
        }

        fn load(&self, id: i64, sid: &Value) -> Value {
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": methods::SESSION_LOAD,
                "params": {"sessionId": sid, "cwd": self.cwd, "mcpServers": []},
            })
        }
    }

    /// A load counts against the budget of a connection that stopped
    /// reading from its admission: while one past the budget waits to read
    /// its conversation, the loads after it are asked to try again at once,
    /// none reads its conversation, and none is left running.
    #[test]
    fn loads_past_a_stalled_connections_budget_are_refused_before_reading_their_conversations() {
        isolated(|| {
            let mut stored = StoredPastTheBudget::new(LOAD_IDS.len());
            let (stalled, frames) = stored.test.connect_within(SMALL_BUDGET_BYTES);
            let answered = || -> Vec<(i64, Value)> {
                frames
                    .drain()
                    .map(|frame| frame.message())
                    .filter_map(|message| {
                        Some((message["id"].as_i64()?, message["error"]["code"].clone()))
                    })
                    .collect()
            };

            let [first, later @ ..] = LOAD_IDS;
            let load = stored.load(first, &stored.sids[0]);
            Server::handle_message(&mut stored.test.server, stalled, load);
            let reading = stored.held.next();
            for (&id, sid) in later.iter().zip(&stored.sids[1..]) {
                let load = stored.load(id, sid);
                Server::handle_message(&mut stored.test.server, stalled, load);
            }
            let refused: Vec<(i64, Value)> = later
                .iter()
                .map(|&id| (id, json!(TRY_AGAIN_ERROR_CODE)))
                .collect();
            assert_eq!(answered(), refused);
            drop(reading);
            stored.test.settle_start();

            assert_eq!(answered(), [(first, Value::Null)]);
            assert_eq!(
                stored.held.reads(),
                1,
                "no refused load read its conversation"
            );
            assert!(stored.sids[1..].iter().all(lease_is_free));
            assert_eq!(stored.test.server.sessions.len(), 1);
        });
    }

    /// A connection that closes while its load waits to read the
    /// conversation leaves nothing of that load counted once it ends.
    #[test]
    fn a_load_counts_no_more_once_it_ends_after_its_connection_closed() {
        isolated(|| {
            let mut stored = StoredPastTheBudget::new(1);
            stored.test.server.hosting = Hosting::Shared {
                budget: SMALL_BUDGET_BYTES,
            };
            let (closing, frames) = stored.test.connect_within(SMALL_BUDGET_BYTES);
            let counted = stored.test.server.reach(closing).unwrap().clone();
            let load = stored.load(LOAD_IDS[0], &stored.sids[0]);

            Server::handle_message(&mut stored.test.server, closing, load);
            let reading = stored.held.next();
            let counted_while_held = counted.behind_on_replays();
            drop(frames);
            let closed = stored
                .test
                .server
                .handle_incoming(Incoming::Disconnected(closing));
            drop(reading);
            stored.test.settle_start();

            assert!(closed.is_continue());
            assert!(counted_while_held, "the load counts from its admission");
            assert_eq!(counted.replays_counted(), 0);
            assert_eq!(stored.test.server.sessions.len(), 1, "the load runs on");
        });
    }

    /// Stores a session that ran in `cwd` and that no process has open.
    fn stored_in(cwd: &Path) -> Value {
        let mut stored = StoredSession::new(SELECTED_SPEC, cwd.to_str().unwrap());
        stored.replace_messages(history_items(&[Message::user(PROMPT.into())]));
        stored.save(&StateDir::resolve().unwrap()).unwrap();
        json!(SessionRef::from(stored.id).to_string())
    }

    /// A stored session no process has open, and a host serving its project
    /// whose starts `held` holds where it says.
    struct StoredOnAHost {
        host: Host,
        held: HeldStarts,
        opening: Client,
        cwd: PathBuf,
        stored: Value,
        _script: Script,
    }

    impl StoredOnAHost {
        fn new(held: impl Fn(CaudraSessionId, StartStep) -> bool + Send + Sync + 'static) -> Self {
            let mut holding = None;
            let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
                let mut params = params(SELECTED_SPEC, models);
                holding = Some(HeldStarts::hold(&mut params, held));
                params
            });
            let opening = host.connect();
            let (cwd, script) = opening.project(PROJECT);
            Self {
                held: holding.expect("the host was given its params"),
                host,
                opening,
                stored: stored_in(&cwd),
                cwd,
                _script: script,
            }
        }

        /// What `method` is sent with: a new session in the stored one's
        /// project, or the stored session itself.
        fn params_of(&self, method: &str) -> Value {
            let mut params = json!({"cwd": self.cwd, "mcpServers": []});
            if method != methods::SESSION_NEW {
                params["sessionId"] = self.stored.clone();
            }
            params
        }

        /// Whether a connection opened now is answered within
        /// [`FRAME_TIMEOUT`].
        fn answers_another_connection(&self) -> bool {
            let mut other = self.host.connect_through(|pipe| pipe);
            let id = other.request(methods::INITIALIZE, orca_initialize());
            other
                .frames
                .recv_timeout(FRAME_TIMEOUT)
                .is_ok_and(|line| is_response(&parse(&line), id))
        }
    }

    /// A start held reading the stored conversation it opens, as a long
    /// one takes, holds up no other connection.
    #[test_case(methods::SESSION_LOAD ; "load")]
    #[test_case(methods::SESSION_RESUME ; "resume")]
    #[test_case(methods::SESSION_FORK ; "fork")]
    fn a_start_reading_a_stored_conversation_holds_up_no_other_connection(method: &str) {
        isolated(|| {
            let mut reopened = StoredOnAHost::new(|_, step| step == StartStep::ReadingHistory);

            let id = reopened.opening.request(method, reopened.params_of(method));
            let reading = reopened.held.next();
            let answered = reopened.answers_another_connection();
            assert!(answered, "another connection is answered meanwhile");
            drop(reading);
            let opened = reopened.opening.response(id);

            assert!(opened.get("error").is_none(), "{opened}");
            reopened.host.shutdown();
        });
    }

    /// A start waiting on storage held for itself, as a migration or a
    /// backup holds it, holds up no other connection, and goes on once
    /// storage is free.
    #[test_case(methods::SESSION_NEW ; "new")]
    #[test_case(methods::SESSION_LOAD ; "load")]
    #[test_case(methods::SESSION_RESUME ; "resume")]
    #[test_case(methods::SESSION_FORK ; "fork")]
    fn a_start_waiting_on_held_storage_holds_up_no_other_connection(method: &str) {
        isolated(|| {
            let mut reopened = StoredOnAHost::new(|_, step| step == StartStep::Opening);
            let lock = StateDir::resolve()
                .unwrap()
                .path()
                .join(SESSIONS_DB_LOCK_FILE);
            let (locked, on_locked) = mpsc::channel();
            thread::spawn(move || {
                let storage = File::open(lock).unwrap();
                storage.lock().unwrap();
                let _ = locked.send(storage);
            });
            let storage = on_locked
                .recv_timeout(FRAME_TIMEOUT)
                .expect("storage is free once the host's own reads at its start end");

            let id = reopened.opening.request(method, reopened.params_of(method));
            drop(reopened.held.next());
            let answered = reopened.answers_another_connection();
            assert!(answered, "another connection is answered meanwhile");
            let opened_early = reopened
                .opening
                .frames
                .try_iter()
                .any(|line| is_response(&parse(&line), id));
            assert!(!opened_early, "the start waits on storage");
            storage.unlock().unwrap();
            let opened = reopened.opening.response(id);

            assert!(opened.get("error").is_none(), "{opened}");
            reopened.host.shutdown();
        });
    }

    /// More starts than the blocking pool has threads run side by side, and
    /// while every one of them waits the pool still runs what else is asked
    /// of it.
    #[test]
    fn more_starts_than_the_blocking_pool_has_threads_leave_it_free() {
        let pool_threads = POOL_THREADS.to_string();
        isolated_with(&[(BLOCKING_MAX_THREADS_ENV, &pool_threads)], || {
            let models = Models::default();
            let cwd = TempDir::new().unwrap();
            let _script = script_for(&models, cwd.path());
            let mut params = params(SELECTED_SPEC, &models);
            let held = HeldStarts::hold(&mut params, |_, step| step == StartStep::Opening);
            let mut test = TestServer::initialized();
            test.server.params = Arc::new(params);
            test.server.storage = StateDir::resolve().unwrap();
            let ids: Vec<i64> = (START_ID..).take(POOL_THREADS + 1).collect();

            for &id in &ids {
                test.server.handle_message(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": methods::SESSION_NEW,
                    "params": {"cwd": cwd.path(), "mcpServers": []},
                }));
            }
            let waiting: Vec<_> = ids.iter().map(|_| held.next()).collect();
            let (ran, pooled) = flume::bounded(1);
            smol::unblock(move || ran.send(())).detach();
            let pool_ran = pooled.recv_timeout(FRAME_TIMEOUT).is_ok();
            assert!(pool_ran, "the pool runs other work while every start waits");
            drop(waiting);
            for _ in &ids {
                test.settle_start();
            }

            let mut started: Vec<i64> = test
                .frames
                .try_iter()
                .map(|frame| frame.message())
                .filter(|message| message.get("result").is_some())
                .filter_map(|message| message["id"].as_i64())
                .collect();
            started.sort_unstable();
            assert_eq!(started, ids);
        });
    }

    /// How the first start fails before it can run to its end.
    #[derive(Clone, Copy)]
    enum StartFailure {
        NoThread,
        /// Once its lease is taken and its load counted.
        Panics,
    }

    impl StartFailure {
        const fn text(self) -> &'static str {
            match self {
                Self::NoThread => NO_THREAD,
                Self::Panics => START_FAILED,
            }
        }

        /// Fails the first start `params` runs this way, and lets the rest run.
        fn fail_first(self, params: &mut AcpParams) {
            let failed = AtomicBool::new(false);
            let first = move || !failed.swap(true, Ordering::SeqCst);
            match self {
                Self::NoThread => {
                    params.start_threads = Some(Arc::new(move || {
                        if first() {
                            return Err(io::Error::other(NO_THREAD));
                        }
                        Ok(())
                    }));
                }
                Self::Panics => {
                    params.start_steps = Some(Arc::new(move |_, step| {
                        if step == StartStep::ReadingHistory && first() {
                            panic!("{START_PANIC}");
                        }
                    }));
                }
            }
        }
    }

    /// A start that gets no thread, or panics, is answered as failed: the
    /// replay its load was counted for from its admission is let go, and so
    /// is the session, which the next load starts.
    #[test_case(StartFailure::NoThread ; "with_no_thread")]
    #[test_case(StartFailure::Panics ; "that_panics")]
    fn a_start_that_cannot_run_fails_counts_nothing_and_frees_its_session(failure: StartFailure) {
        isolated(|| {
            let models = Models::default();
            let cwd = TempDir::new().unwrap();
            let _script = script_for(&models, cwd.path());
            let mut params = params(SELECTED_SPEC, &models);
            failure.fail_first(&mut params);
            let mut test = TestServer::initialized();
            test.server.params = Arc::new(params);
            test.server.storage = StateDir::resolve().unwrap();
            let (loading, frames) = test.connect_within(SMALL_BUDGET_BYTES);
            let counted = test.server.reach(loading).unwrap().clone();
            let sid = stored_in(cwd.path());
            let load = |id| {
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": methods::SESSION_LOAD,
                    "params": {"sessionId": sid, "cwd": cwd.path(), "mcpServers": []},
                })
            };

            Server::handle_message(&mut test.server, loading, load(LOAD_IDS[0]));
            test.settle_start();
            let failed = frames.try_recv().expect("the load is answered").message();
            assert_eq!(failed["id"], LOAD_IDS[0]);
            assert_eq!(failed["error"]["code"], i32::from(ErrorCode::InternalError));
            assert_eq!(failed["error"]["message"], failure.text());
            assert_eq!(counted.replays_counted(), 0);

            Server::handle_message(&mut test.server, loading, load(LOAD_IDS[1]));
            test.settle_start();
            let reloaded = frames
                .try_iter()
                .map(|frame| frame.message())
                .find(|message| message["id"] == LOAD_IDS[1])
                .expect("the next load is answered");
            assert!(reloaded.get("error").is_none(), "{reloaded}");
        });
    }

    /// A host whose start panicked answers it as failed and still shuts down.
    #[test]
    fn a_host_whose_start_panicked_shuts_down() {
        isolated(|| {
            let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
                let mut params = params(SELECTED_SPEC, models);
                StartFailure::Panics.fail_first(&mut params);
                params
            });
            let mut loading = host.connect();
            let (cwd, _script) = loading.project(PROJECT);
            let sid = stored_in(&cwd);

            let id = loading.request(
                methods::SESSION_LOAD,
                json!({"sessionId": sid, "cwd": cwd, "mcpServers": []}),
            );
            let failed = loading.response(id);
            let shut_down = smol::block_on(future::or(
                async move { host.host.shutdown().await.is_ok() },
                async {
                    Timer::after(FRAME_TIMEOUT).await;
                    false
                },
            ));

            assert_eq!(failed["error"]["code"], i32::from(ErrorCode::InternalError));
            assert!(shut_down, "the host shuts down within FRAME_TIMEOUT");
        });
    }

    /// A server that has settled a start, asked for with `method`, of a
    /// stored session, which panicked at `step` past resolving a runtime
    /// that `guard` guards.
    fn panicked_past_its_runtime(
        method: &str,
        step: StartStep,
        guard: impl Fn() -> Box<dyn AcpRuntimeGuard> + Send + Sync + 'static,
    ) -> TestServer {
        let models = Models::default();
        let cwd = TempDir::new().unwrap();
        let _script = script_for(&models, cwd.path());
        let mut params = params(SELECTED_SPEC, &models);
        let resolve = Arc::clone(&params.runtime_resolver);
        params.runtime_resolver = Arc::new(move |cwd| {
            Ok(AcpRuntime {
                guard: Some(guard()),
                ..resolve(cwd)?
            })
        });
        params.start_steps = Some(Arc::new(move |_, reached| {
            if reached == step {
                panic!("{START_PANIC}");
            }
        }));
        let mut test = TestServer::initialized();
        test.server.params = Arc::new(params);
        test.server.storage = StateDir::resolve().unwrap();
        let sid = stored_in(cwd.path());
        test.server.handle_message(json!({
            "jsonrpc": "2.0",
            "id": START_ID,
            "method": method,
            "params": {"sessionId": sid, "cwd": cwd.path(), "mcpServers": []},
        }));
        test.settle_start();
        test
    }

    /// A start that panics past resolving its runtime is answered as failed,
    /// lets its session go, and shuts that runtime down once, as a failed
    /// start does.
    #[test_case(methods::SESSION_LOAD, StartStep::Launching ; "load")]
    #[test_case(methods::SESSION_FORK, StartStep::Launching ; "fork")]
    fn a_start_that_panics_past_its_runtime_shuts_it_down_once(method: &str, step: StartStep) {
        isolated(|| {
            let stops = Arc::new(AtomicUsize::new(0));
            let counted = Arc::clone(&stops);
            let test = panicked_past_its_runtime(method, step, move || {
                Box::new(CountingGuard(Arc::clone(&counted)))
            });

            let failed = test.next_message();
            assert_eq!(failed["id"], START_ID);
            assert_eq!(failed["error"]["code"], i32::from(ErrorCode::InternalError));
            assert_eq!(failed["error"]["message"], START_FAILED);
            assert!(test.server.sessions.is_empty(), "the session is let go");
            assert_eq!(stops.load(Ordering::SeqCst), 1);
            assert!(test.server.failed.is_empty());
        });
    }

    #[derive(Clone, Copy)]
    enum WouldNotStop {
        Refuses,
        Panics,
    }

    impl WouldNotStop {
        fn guard(self) -> Box<dyn AcpRuntimeGuard> {
            match self {
                Self::Refuses => Box::new(RefusingGuard),
                Self::Panics => Box::new(PanickingGuard),
            }
        }

        const fn error(self) -> &'static str {
            match self {
                Self::Refuses => GUARD_REFUSED,
                Self::Panics => GUARD_PANICKED,
            }
        }
    }

    /// A runtime that would not stop for a start that panicked is kept, as
    /// one is for a start that failed, and the start is still answered.
    #[test_case(methods::SESSION_LOAD, StartStep::Launching, WouldNotStop::Refuses ; "load_on_a_runtime_that_refuses")]
    #[test_case(methods::SESSION_FORK, StartStep::Launching, WouldNotStop::Refuses ; "fork_on_a_runtime_that_refuses")]
    #[test_case(methods::SESSION_LOAD, StartStep::Launching, WouldNotStop::Panics ; "load_on_a_runtime_that_panics")]
    #[test_case(methods::SESSION_FORK, StartStep::Launching, WouldNotStop::Panics ; "fork_on_a_runtime_that_panics")]
    fn a_panicked_start_keeps_a_runtime_that_would_not_stop(
        method: &str,
        step: StartStep,
        stopping: WouldNotStop,
    ) {
        isolated(|| {
            let test = panicked_past_its_runtime(method, step, move || stopping.guard());

            assert_eq!(test.next_message()["error"]["message"], START_FAILED);
            assert!(test.server.sessions.is_empty(), "the session is let go");
            let kept: Vec<&str> = test
                .server
                .failed
                .values()
                .map(|failure| failure.error.as_str())
                .collect();
            assert_eq!(kept, [stopping.error()]);
        });
    }

    fn prompt_named(client: &mut Client, sid: &Value) -> i64 {
        let mut params = prompt_params(sid, PROMPT);
        params["_meta"] = json!({"promptId": CLIENT_PROMPT_ID});
        client.request(methods::SESSION_PROMPT, params)
    }

    fn turn_notices(frames: &[Value]) -> Vec<&Value> {
        frames
            .iter()
            .filter(|frame| {
                frame["method"] == TURN_STARTED_METHOD || frame["method"] == TURN_ENDED_METHOD
            })
            .collect()
    }

    fn turn_notice(method: &str, sid: &Value, stop: Option<&str>) -> Value {
        let mut notice = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": {"sessionId": sid, "promptId": CLIENT_PROMPT_ID},
        });
        if let Some(stop) = stop {
            notice["params"]["stopReason"] = json!(stop);
        }
        notice
    }

    fn started_then_ended(sid: &Value, stop: &str) -> [Value; 2] {
        [
            turn_notice(TURN_STARTED_METHOD, sid, None),
            turn_notice(TURN_ENDED_METHOD, sid, Some(stop)),
        ]
    }

    /// A connection that did not prompt is told the turn started and how it
    /// ended; the prompter reads only its answer, and a connection attaching
    /// after the end reads only the stored conversation.
    #[test_case(Reply::Text(REPLY), false, END_TURN ; "when_it_ends")]
    #[test_case(Reply::Hang, true, CANCELLED ; "when_the_observer_cancels")]
    fn an_observer_is_told_the_turn_started_and_how_it_ended(
        reply: Reply,
        observer_cancels: bool,
        stop: &str,
    ) {
        isolated(|| {
            let host = Host::start();
            let mut prompter = host.connect();
            let mut observer = host.connect();
            let (cwd, script) = prompter.project(PROJECT);
            let (sid, _) = prompter.open(&cwd);
            observer.load(&sid, &cwd);

            script.reply(reply);
            let id = prompt_named(&mut prompter, &sid);
            let mut seen = observer.until(|frame| frame["method"] == TURN_STARTED_METHOD);
            if observer_cancels {
                script.requested();
                observer.cancel(&sid);
            }
            let mut answered = prompter.until_response(id);
            let answer = answered.pop().unwrap();
            answered.extend(drained(&mut prompter));
            seen.extend(observer.until(|frame| frame["method"] == TURN_ENDED_METHOD));
            seen.extend(drained(&mut observer));
            let attached = host.connect().load(&sid, &cwd);

            assert_eq!(answer["result"]["stopReason"], stop);
            assert_eq!(
                turn_notices(&seen),
                started_then_ended(&sid, stop).each_ref()
            );
            assert!(turn_notices(&answered).is_empty(), "{answered:#?}");
            assert!(turn_notices(&attached).is_empty(), "{attached:#?}");
            host.shutdown();
        });
    }

    /// The prompter leaves mid-turn, and the turn still starts and ends for
    /// a connection that watched it, or that attached after the prompter left.
    #[test_case(false ; "for_one_watching")]
    #[test_case(true ; "for_one_attaching_after")]
    fn a_turn_its_prompter_left_ends_for_the_connections_attached(attaches_after: bool) {
        isolated(|| {
            let host = Host::start();
            let mut prompter = host.connect();
            let mut observer = host.connect();
            let (cwd, script) = prompter.project(PROJECT);
            let (sid, _) = prompter.open(&cwd);
            if !attaches_after {
                observer.load(&sid, &cwd);
            }

            prompt_named(&mut prompter, &sid);
            script.requested();
            prompter.hang_up().0.unwrap();
            let mut seen = if attaches_after {
                observer.load(&sid, &cwd)
            } else {
                Vec::new()
            };
            script.reply(Reply::Text(REPLY));
            seen.extend(observer.until(|frame| frame["method"] == TURN_ENDED_METHOD));
            seen.extend(drained(&mut observer));

            assert_eq!(
                turn_notices(&seen),
                started_then_ended(&sid, END_TURN).each_ref()
            );
            host.shutdown();
        });
    }

    /// A prompt queued behind a running turn leads a turn of its own once
    /// that one ends. Its client waits for it to run rather than showing it
    /// as it sends it, so its prompter is told that turn started and how it
    /// ended, but never of the turn its prompt sent to start one leads.
    #[test]
    fn the_prompter_of_a_queued_prompt_is_told_its_turn_started_and_ended() {
        isolated(|| {
            let host = Host::start();
            let mut prompter = host.connect();
            let (cwd, script) = prompter.project(PROJECT);
            let (sid, _) = prompter.open(&cwd);
            let first = prompter.prompt(&sid, PROMPT);
            script.requested();

            let mut params = prompt_params(&sid, QUEUED);
            params["_meta"] =
                json!({"promptId": CLIENT_PROMPT_ID, "caudra": {"delivery": DELIVERY_QUEUE}});
            let queued = prompter.request(methods::SESSION_PROMPT, params);
            let mut seen = prompter.until(|frame| frame["method"] == QUEUE_CHANGED);
            script.reply(Reply::Text(REPLY));
            seen.extend(prompter.until_response(first));
            script.reply(Reply::Text(REPLY));
            seen.extend(prompter.until_response(queued));
            seen.extend(prompter.until(|frame| frame["method"] == TURN_ENDED_METHOD));

            assert_eq!(
                turn_notices(&seen),
                started_then_ended(&sid, END_TURN).each_ref()
            );
            host.shutdown();
        });
    }

    /// A retry's sender is shown the rerun prompt as every other connection
    /// is, so it is told the turn started and how it ended too.
    #[test]
    fn the_sender_of_a_retry_is_told_its_turn_started_and_ended() {
        isolated(|| {
            let host = Host::start();
            let mut opener = host.connect();
            let (sid, _, _, script) = two_turns(&mut opener);
            script.reply(Reply::Text(RETRIED_REPLY));

            let id = opener.request(
                methods::SESSION_RETRY,
                json!({"sessionId": sid, "_meta": {"promptId": CLIENT_PROMPT_ID}}),
            );
            let mut seen = opener.until_response(id);
            seen.extend(opener.until(|frame| frame["method"] == TURN_ENDED_METHOD));

            assert_eq!(
                turn_notices(&seen),
                started_then_ended(&sid, END_TURN).each_ref()
            );
            host.shutdown();
        });
    }

    #[test_case(Reply::Text(REPLY), false, END_TURN ; "when_it_ends")]
    #[test_case(Reply::Hang, true, CANCELLED ; "when_cancelled")]
    fn stdio_sends_no_turn_notices(reply: Reply, cancels: bool, stop: &str) {
        isolated(|| {
            let mut client = Client::start();
            client.initialize();
            let (cwd, script) = client.project(PROJECT);
            let (sid, _) = client.open(&cwd);

            script.reply(reply);
            let id = prompt_named(&mut client, &sid);
            if cancels {
                script.requested();
                client.cancel(&sid);
            }
            let mut frames = client.until_response(id);
            let answer = frames.pop().unwrap();
            frames.extend(drained(&mut client));

            assert_eq!(answer["result"]["stopReason"], stop);
            assert!(turn_notices(&frames).is_empty(), "{frames:#?}");
        });
    }
}
