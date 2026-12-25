//! A commission between persistent agents on two linked machines, through a
//! `caudra serve` hub: the hub and each machine's `caudra node` run as
//! separate copies of this binary with directories of their own, and each
//! machine's agents ask a model the test serves over HTTP, which answers
//! what a real agent would from what its conversation holds. The requester's
//! machine stops and crashes while mail is owed to it.

use std::collections::HashMap;
use std::env;
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::net::SocketAddr;
use std::num::NonZeroU32;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use caudra_acp::OBSERVING;
use caudra_config::config_file::CONFIG_VERSION;
use caudra_config::link_limits::{LimitsStore, LinkLimits};
use caudra_config::providers::PROVIDERS_FORMAT;
use caudra_config::{CODE_TOOL_NAME, LinkConfig};
use caudra_serve::agents::CreateAgent;
use caudra_serve::{Claim, Instance, LinkStore, READY_LINE, pair_hub};
use caudra_storage::StateDir;
use caudra_storage::agents::{AgentDefinition, WakeLimits};
use caudra_storage::sessions::PermissionMode;
use clap::Parser;
use flume::{Receiver, Sender};
use http::Method;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::{Builder, Runtime};
use tokio::sync::watch;
use tokio::time::timeout;

use super::messaging::message;
use super::{
    ANY_PORT, Acp, CLAIM_BUDGET, HUB_LABEL, Hub, ID_FIELD, INVITATIONS_PATH, LOOPBACK, NODES_PATH,
    ONLINE_FIELD, PRIVATE_DIR_MODE, PROMPT, RUNTIME_PARENT, UPDATE, WAIT, answer, eventually,
};
use crate::cli::Cli;
use crate::cmd::{self, HeldToExit};
use crate::startup::Startup;

const ROLE_ENV: &str = "CAUDRA_COMMISSION_E2E_ROLE";
const LABEL_ENV: &str = "CAUDRA_COMMISSION_E2E_LABEL";
const SERVE_ROLE: &str = "serve";
const NODE_ROLE: &str = "node";
const NAMESPACE: &str = "caudra-com-e2e";
const MACHINE_DIRS: [&str; 6] = ["home", "state", "config", "data", "cache", "project"];
const STDOUT_LOG: &str = "stdout.log";
const STDERR_LOG: &str = "stderr.log";
const LOG_TAIL_BYTES: usize = 4096;
/// The main thread's stack, which a copy playing a process runs on.
const PROCESS_STACK: usize = 8 << 20;
const IO_BUDGET: Duration = Duration::from_secs(5);
const BUFFER_BYTES: usize = 8192;
const HEAD_END: &[u8] = b"\r\n\r\n";
const CONTENT_LENGTH: &str = "content-length:";
const MODEL_ID: &str = "model";
const COMPLETION_ID: &str = "scripted";
const USAGE_TOKENS: u64 = 1;
const MODELS_PATH: &str = "/models";
const UNREACHABLE_PROVIDER: &str = "http://127.0.0.1:9/v1";
const HUB_MACHINE: &str = "hub";
const LEAD_MACHINE: &str = "lead-box";
const BUILD_MACHINE: &str = "build-box";
const LEAD: &str = "peer_lead";
const BUILDER: &str = "peer_builder";
const BUILDER_ADDRESS: &str = "@peer_builder";
const KEY: &str = "nightly-fix";
const KICKOFF: &str = "Kickoff: ask @builder to fix the nightly build.";
const TASK: &str = "Task: fix the nightly build.";
const QUESTION: &str = "Question: should the fix target the release branch?";
const GUIDANCE: &str = "Guidance: target the release branch.";
const RESULT: &str = "Result: the nightly build passes on the release branch.";
const ACKNOWLEDGED: &str = "Noted.";
const DONE: &str = "Done.";
const THANKS: &str = "Thanks for the fix.";
const TITLE: &str = "Title";
const COMMISSION_PREFIX: &str = "com_";
const COMMISSION_ID_CHARS: usize = 26;
const BUILD_MODE: &str = "build";
const ACCEPT_POLICY: &str = "accept";
const YOLO: &str = "yolo";
const PER_HOUR: NonZeroU32 = NonZeroU32::new(60).unwrap();
const AGENTS_PATH: &str = "/api/agents";
const COMMISSIONS_PATH: &str = "/api/commissions";
const OBSERVE: &str = "_caudra/session/observe";
const LABEL_FIELD: &str = "label";
const COMPLETED: &str = "completed";
const TOOL_CALL: &str = "tool_call";
const QUESTION_KIND: &str = "question";
const MESSAGING_CALL: &str = "messaging.";
/// Reads the module's reference first, as `messaging.commission` needs before its first call.
const READ_HELP: &str = "await help(\"messaging\");";
const REQUEST_MEMBER: &str = "commission";
const ACCEPT_MEMBER: &str = "accept_commission";
const REPORT_MEMBER: &str = "report_commission";
const GUIDE_MEMBER: &str = "guide_commission";
const COMPLETE_MEMBER: &str = "complete_commission";
const CODE_FIELD: &str = "code";
const NOT_SERVING: &str = "the hub's copy never served";
const NEVER_LINKED: &str = "the hub never listed the machine as linked";
const NEVER_UNLINKED: &str = "the hub kept the stopped machine linked";
const NEVER_DECIDED: &str = "the agent never asked the model for that step";
const NEVER_NOTED: &str = "the hub never noted the question on the commission";
const NEVER_COMPLETED: &str = "the hub never recorded the commission completed";
const NEVER_STOPPED: &str = "the stopped copy never exited";
const NEVER_WATCHED: &str = "the watcher never saw the assignee's tool call live";
const READ_GUIDANCE: &str = "the assignee reads the guidance at its next step";
const ASLEEP_REQUESTER_WOKEN: &str = "the question wakes the requester its machine had stopped";
const OUTCOME_BEFORE_RESTART: &str =
    "the requester's machine was down, so the outcome must wait at the hub";
const OUTCOME_ONCE: &str = "the requester's model reads the outcome exactly once";
const OUTCOME_IDENTITY: &str =
    "the outcome names its commission and reaches the requester's own conversation";
const REQUESTED: &str = "requested";

/// What one machine's agent asks of the model.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Agent {
    Lead,
    Builder,
}

/// What the model answered a request with, named for the step of the story.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Step {
    Commission,
    Committed,
    Accept,
    Ask,
    Asked,
    Guide,
    Guided,
    Complete,
    Done,
    Thank,
    Idle,
}

/// A step whose answer waits until the test releases it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Gate {
    Ask,
    Complete,
}

impl Step {
    fn gate(self) -> Option<Gate> {
        match self {
            Self::Ask => Some(Gate::Ask),
            Self::Complete => Some(Gate::Complete),
            _ => None,
        }
    }
}

enum Reply {
    Text(&'static str),
    /// A `code` call of one `messaging` member with these arguments.
    Call(&'static str, Vec<Value>),
}

/// A request the model answered with `step`, and the conversation it read.
#[derive(Clone)]
struct Decided {
    agent: Agent,
    step: Step,
    messages: Vec<Value>,
}

/// The model both machines' agents ask, each on an address of its own.
struct Script {
    decided: Mutex<Vec<Decided>>,
    heard: (Sender<()>, Receiver<()>),
    gates: HashMap<Gate, watch::Sender<bool>>,
}

impl Script {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            decided: Mutex::default(),
            heard: flume::unbounded(),
            gates: [Gate::Ask, Gate::Complete]
                .into_iter()
                .map(|gate| (gate, watch::Sender::new(false)))
                .collect(),
        })
    }

    /// Serves `agent`'s model on `runtime`, answering its base URL.
    fn serve(self: &Arc<Self>, runtime: &Runtime, agent: Agent) -> String {
        let listener = runtime
            .block_on(TcpListener::bind(SocketAddr::from((LOOPBACK, ANY_PORT))))
            .unwrap();
        let address = listener.local_addr().unwrap();
        let script = Arc::clone(self);
        runtime.spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                tokio::spawn(Arc::clone(&script).answer(agent, socket));
            }
        });
        format!("http://{address}/v1")
    }

    async fn answer(self: Arc<Self>, agent: Agent, mut socket: TcpStream) {
        let Ok(Some((path, body))) = timeout(IO_BUDGET, read_request(&mut socket)).await else {
            return;
        };
        let streamed = body["stream"] == true;
        let reply = if path.ends_with(MODELS_PATH) {
            json!({ "data": [{ "id": MODEL_ID, "object": "model" }] }).to_string()
        } else if body["tools"].as_array().is_none_or(Vec::is_empty) {
            completion(&Reply::Text(TITLE), streamed, 0)
        } else {
            let messages = body["messages"].as_array().cloned().unwrap_or_default();
            let (step, reply) = decide(agent, &messages);
            let call = self.record(agent, step, messages);
            if let Some(gate) = step.gate() {
                let _ = self.gates[&gate].subscribe().wait_for(|open| *open).await;
            }
            completion(&reply, streamed, call)
        };
        let content_type = if streamed {
            "text/event-stream"
        } else {
            "application/json"
        };
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
            reply.len()
        );
        let _ = socket.write_all(response.as_bytes()).await;
    }

    /// Notes that `agent` was answered `step`, answering how many answers came before.
    fn record(&self, agent: Agent, step: Step, messages: Vec<Value>) -> usize {
        let mut decided = self.decided.lock().unwrap();
        decided.push(Decided {
            agent,
            step,
            messages,
        });
        let _ = self.heard.0.send(());
        decided.len()
    }

    fn release(&self, gate: Gate) {
        self.gates[&gate].send_replace(true);
    }

    fn all(&self, agent: Agent, step: Step) -> Vec<Decided> {
        self.decided
            .lock()
            .unwrap()
            .iter()
            .filter(|decided| decided.agent == agent && decided.step == step)
            .cloned()
            .collect()
    }

    /// The first request `agent`'s model answered with `step`, once one came.
    fn until(&self, agent: Agent, step: Step) -> Decided {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(decided) = self.all(agent, step).into_iter().next() {
                return decided;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(
                !left.is_zero(),
                "{NEVER_DECIDED}: {agent:?} {step:?}\n{}",
                self.story()
            );
            let _ = self.heard.1.recv_timeout(left);
        }
    }

    /// The steps answered so far, in order, for a failure to show.
    fn story(&self) -> String {
        self.decided
            .lock()
            .unwrap()
            .iter()
            .map(|decided| format!("{:?} {:?}", decided.agent, decided.step))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// The path and JSON body of the one HTTP request on `socket`.
async fn read_request(socket: &mut TcpStream) -> Option<(String, Value)> {
    let mut bytes = Vec::new();
    let mut chunk = [0; BUFFER_BYTES];
    loop {
        let count = socket.read(&mut chunk).await.ok()?;
        if count == 0 {
            return None;
        }
        bytes.extend_from_slice(&chunk[..count]);
        let Some(end) = bytes
            .windows(HEAD_END.len())
            .position(|window| window == HEAD_END)
        else {
            continue;
        };
        let head = String::from_utf8_lossy(&bytes[..end]).into_owned();
        let length = head
            .lines()
            .find_map(|line| {
                line.to_ascii_lowercase()
                    .strip_prefix(CONTENT_LENGTH)
                    .and_then(|length| length.trim().parse::<usize>().ok())
            })
            .unwrap_or(0);
        let start = end + HEAD_END.len();
        if bytes.len() >= start + length {
            let path = head.split_whitespace().nth(1)?.to_owned();
            let body = serde_json::from_slice(&bytes[start..start + length]).unwrap_or_default();
            return Some((path, body));
        }
    }
}

/// `reply` as a chat completion, streamed or whole, its call numbered `call`.
fn completion(reply: &Reply, streamed: bool, call: usize) -> String {
    let (message, finish) = match reply {
        Reply::Text(text) => (json!({ "role": "assistant", "content": text }), "stop"),
        Reply::Call(member, arguments) => {
            let arguments: Vec<String> = arguments.iter().map(Value::to_string).collect();
            let snippet = format!(
                "{READ_HELP} return await {MESSAGING_CALL}{member}({});",
                arguments.join(", ")
            );
            let call = json!({
                "index": 0,
                "id": format!("call-{call}"),
                "type": "function",
                "function": {
                    "name": CODE_TOOL_NAME,
                    "arguments": json!({ CODE_FIELD: snippet }).to_string(),
                },
            });
            (
                json!({ "role": "assistant", "tool_calls": [call] }),
                "tool_calls",
            )
        }
    };
    let usage = json!({ "prompt_tokens": USAGE_TOKENS, "completion_tokens": USAGE_TOKENS });
    if !streamed {
        return json!({
            "id": COMPLETION_ID,
            "object": "chat.completion",
            "choices": [{ "index": 0, "message": message, "finish_reason": finish }],
            "usage": usage,
        })
        .to_string();
    }
    let delta = json!({ "id": COMPLETION_ID, "choices": [{ "index": 0, "delta": message, "finish_reason": null }] });
    let done = json!({ "id": COMPLETION_ID, "choices": [{ "index": 0, "delta": {}, "finish_reason": finish }], "usage": usage });
    format!("data: {delta}\n\ndata: {done}\n\ndata: [DONE]\n\n")
}

/// The text of `message`, whether its content is a string or parts.
fn text(message: &Value) -> String {
    match &message["content"] {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .concat(),
        _ => String::new(),
    }
}

/// The `messaging` member the last `code` call the model made in `messages` called.
fn last_member(messages: &[Value]) -> Option<String> {
    let call = messages
        .iter()
        .rev()
        .find_map(|message| message["tool_calls"].as_array()?.first().cloned())?;
    let arguments: Value = serde_json::from_str(call["function"]["arguments"].as_str()?).ok()?;
    let (_, called) = arguments[CODE_FIELD].as_str()?.split_once(MESSAGING_CALL)?;
    called.split_once('(').map(|(member, _)| member.to_owned())
}

/// The first commission id `text` names.
fn commission_in(text: &str) -> Option<String> {
    text.match_indices(COMMISSION_PREFIX).find_map(|(at, _)| {
        let id: String = text[at..]
            .chars()
            .take(COMMISSION_PREFIX.len() + COMMISSION_ID_CHARS)
            .collect();
        let suffix = &id[COMMISSION_PREFIX.len()..];
        (suffix.len() == COMMISSION_ID_CHARS && suffix.chars().all(|c| c.is_ascii_alphanumeric()))
            .then_some(id)
    })
}

/// What `agent` does next with the conversation `messages`: answers the tool
/// result it was handed last, or acts on what reached it since it last spoke.
fn decide(agent: Agent, messages: &[Value]) -> (Step, Reply) {
    if messages.last().is_some_and(|last| last["role"] == "tool") {
        return match (agent, last_member(messages).as_deref()) {
            (Agent::Lead, Some(REQUEST_MEMBER)) => (Step::Committed, Reply::Text(ACKNOWLEDGED)),
            (Agent::Lead, Some(GUIDE_MEMBER)) => (Step::Guided, Reply::Text(ACKNOWLEDGED)),
            (Agent::Builder, Some(ACCEPT_MEMBER)) => {
                let commission = commission_in(&everything(messages));
                (
                    Step::Ask,
                    Reply::Call(
                        REPORT_MEMBER,
                        vec![
                            json!(commission),
                            json!(QUESTION),
                            json!({ "kind": QUESTION_KIND }),
                        ],
                    ),
                )
            }
            (Agent::Builder, Some(REPORT_MEMBER)) => (Step::Asked, Reply::Text(ACKNOWLEDGED)),
            (Agent::Builder, Some(COMPLETE_MEMBER)) => (Step::Done, Reply::Text(DONE)),
            _ => (Step::Idle, Reply::Text(ACKNOWLEDGED)),
        };
    }
    let spoke = messages
        .iter()
        .rposition(|message| message["role"] == "assistant")
        .map_or(0, |at| at + 1);
    let input: String = messages[spoke..].iter().map(text).collect();
    let commission = commission_in(&input).or_else(|| commission_in(&everything(messages)));
    match agent {
        Agent::Lead if input.contains(RESULT) => (Step::Thank, Reply::Text(THANKS)),
        Agent::Lead if input.contains(QUESTION) => (
            Step::Guide,
            Reply::Call(GUIDE_MEMBER, vec![json!(commission), json!(GUIDANCE)]),
        ),
        Agent::Lead if input.contains(KICKOFF) => (
            Step::Commission,
            Reply::Call(
                REQUEST_MEMBER,
                vec![json!(BUILDER_ADDRESS), json!(TASK), json!({ "key": KEY })],
            ),
        ),
        Agent::Builder if input.contains(GUIDANCE) => (
            Step::Complete,
            Reply::Call(COMPLETE_MEMBER, vec![json!(commission), json!(RESULT)]),
        ),
        Agent::Builder if input.contains(TASK) => (
            Step::Accept,
            Reply::Call(ACCEPT_MEMBER, vec![json!(commission)]),
        ),
        _ => (Step::Idle, Reply::Text(ACKNOWLEDGED)),
    }
}

fn everything(messages: &[Value]) -> String {
    messages.iter().map(Value::to_string).collect()
}

/// How many of `messages` carry `needle`.
fn carrying(messages: &[Value], needle: &str) -> usize {
    messages
        .iter()
        .filter(|message| text(message).contains(needle))
        .count()
}

fn mkdir(path: &Path) {
    DirBuilder::new()
        .recursive(true)
        .mode(PRIVATE_DIR_MODE)
        .create(path)
        .unwrap();
}

/// One machine: its directories, its config, and the copy of this binary
/// that plays its process while it runs.
struct Machine {
    root: TempDir,
    label: &'static str,
    role: &'static str,
    child: Option<Child>,
}

impl Machine {
    /// A machine whose agents ask the model at `provider`. Under `/tmp`, so
    /// the server's socket in its state directory stays within its length limit.
    fn new(label: &'static str, role: &'static str, provider: &str) -> Self {
        let root = tempfile::Builder::new()
            .permissions(Permissions::from_mode(PRIVATE_DIR_MODE))
            .tempdir_in(RUNTIME_PARENT)
            .unwrap();
        for directory in MACHINE_DIRS {
            mkdir(&root.path().join(directory));
        }
        let config = root.path().join("config").join(NAMESPACE);
        mkdir(&config);
        let state = root.path().join("state").join(NAMESPACE);
        mkdir(&state);
        LimitsStore::open(&state.canonicalize().unwrap())
            .unwrap()
            .set_own(
                None,
                LinkLimits {
                    max_permission_mode: Some(PermissionMode::Yolo),
                    ..LinkLimits::default()
                },
            )
            .unwrap();
        fs::write(
            config.join("caudra.toml"),
            format!(
                r#"version = {CONFIG_VERSION}
always_yolo = true
[provider]
default_model = "fixture/{MODEL_ID}"
[models]
refresh = false
[telemetry]
enabled = false
[ui]
update_check = false
[link]
auto_local = false
"#
            ),
        )
        .unwrap();
        fs::write(
            config.join("providers.toml"),
            format!(
                r#"version = {}
[fixture]
protocol = "openai"
base_url = "{provider}"
api_key = "local-test-only"
discover_models = false
default_model = "{MODEL_ID}"
[[fixture.models]]
id = "{MODEL_ID}"
context_window = 65536
max_output_tokens = 1024
"#,
                PROVIDERS_FORMAT.latest
            ),
        )
        .unwrap();
        Self {
            root,
            label,
            role,
            child: None,
        }
    }

    fn path(&self, directory: &str) -> PathBuf {
        self.root.path().join(directory)
    }

    fn state(&self) -> StateDir {
        StateDir::from_path(self.path("state").join(NAMESPACE))
    }

    fn project(&self) -> String {
        self.path("project")
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned()
    }

    fn log(&self, name: &str) -> File {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.root.path().join(name))
            .unwrap()
    }

    /// Starts the copy of this test that plays this machine's process.
    fn start(&mut self) {
        let name = thread::current().name().unwrap().to_owned();
        let mut command = Command::new(env::current_exe().unwrap());
        command
            .args(["--exact", &name, "--nocapture"])
            .env_clear()
            .env("PATH", env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.path("home"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_DATA_HOME", self.path("data"))
            .env("XDG_CACHE_HOME", self.path("cache"))
            .env("TMPDIR", self.root.path())
            .env("CAUDRA_NAMESPACE", NAMESPACE)
            .env("SHELL", "/bin/sh")
            .env("LANG", "C.UTF-8")
            .env(ROLE_ENV, self.role)
            .env(LABEL_ENV, self.label)
            .current_dir(self.path("project"))
            .stdin(Stdio::null())
            .stdout(self.log(STDOUT_LOG))
            .stderr(self.log(STDERR_LOG));
        self.child = Some(command.spawn().unwrap());
    }

    /// Stops the process as its user does, letting it close what it runs.
    fn stop(&mut self) {
        let mut child = self.child.take().unwrap();
        let status = Command::new("kill")
            .args(["-TERM", &child.id().to_string()])
            .status()
            .unwrap();
        assert!(status.success());
        eventually(NEVER_STOPPED, || child.try_wait().unwrap());
    }

    /// Kills the process outright, as a crash or a power cut does.
    fn crash(&mut self) {
        let mut child = self.child.take().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
    }

    fn tail(&self, name: &str) -> String {
        let text = fs::read_to_string(self.root.path().join(name)).unwrap_or_default();
        let mut start = text.len().saturating_sub(LOG_TAIL_BYTES);
        while !text.is_char_boundary(start) {
            start += 1;
        }
        text[start..].to_owned()
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if thread::panicking() {
            eprintln!(
                "{} stdout:\n{}\n{} stderr:\n{}",
                self.label,
                self.tail(STDOUT_LOG),
                self.label,
                self.tail(STDERR_LOG)
            );
        }
    }
}

/// Runs the process the copy's role names, as `caudra` would on that machine.
fn play(role: &str) {
    let label = env::var(LABEL_ENV).unwrap();
    let args = match role {
        SERVE_ROLE => vec!["caudra", "serve", "--port", "0"],
        _ => vec!["caudra", "node", "--name", &label],
    };
    let cli = Cli::try_parse_from(args).unwrap();
    thread::Builder::new()
        .stack_size(PROCESS_STACK)
        .spawn(|| cmd::dispatch(cli, Startup::load(), &mut HeldToExit::default()).unwrap())
        .unwrap()
        .join()
        .unwrap();
}

/// The hub of `machine`'s server, once it serves, with a browser signed in.
fn signed_in(machine: &Machine) -> Hub {
    eventually(NOT_SERVING, || {
        machine.tail(STDOUT_LOG).contains(READY_LINE).then_some(())
    });
    let Claim::Running(running) = Instance::claim(&machine.state(), CLAIM_BUDGET).unwrap() else {
        panic!("{NOT_SERVING}");
    };
    Hub::signed_in(&running.login_url, None)
}

fn pair(hub: &Hub, machine: &Machine) {
    let invitation = hub.json(Method::POST, INVITATIONS_PATH, None);
    let state = machine.path("state").join(NAMESPACE);
    mkdir(&state);
    pair_hub(
        &LinkStore::open(&state).unwrap(),
        invitation["urls"][0].as_str().unwrap(),
        Some(HUB_LABEL),
        true,
    )
    .unwrap();
}

/// The id of the node the hub lists as `label`, and whether it is linked.
fn node(hub: &Hub, label: &str) -> Option<(String, bool)> {
    let nodes = hub.json(Method::GET, NODES_PATH, None);
    let node = nodes
        .as_array()?
        .iter()
        .find(|node| node[LABEL_FIELD] == label)?;
    Some((
        node[ID_FIELD].as_str()?.to_owned(),
        node[ONLINE_FIELD] == true,
    ))
}

fn until_linked(hub: &Hub, label: &str, linked: bool) -> String {
    let what = if linked { NEVER_LINKED } else { NEVER_UNLINKED };
    eventually(what, || {
        node(hub, label).and_then(|(id, online)| (online == linked).then_some(id))
    })
}

/// Creates the persistent agent `alias` on `node`, working in `cwd`.
fn create_agent(hub: &Hub, alias: &str, node: &str, cwd: String) {
    let request = CreateAgent {
        space: None,
        alias: Some(alias.to_owned()),
        node: Some(node.to_owned()),
        definition: AgentDefinition {
            cwd,
            model: None,
            profile: None,
            mode: BUILD_MODE.to_owned(),
            inbound_policy: ACCEPT_POLICY.to_owned(),
            permission_ceiling: YOLO.to_owned(),
            enabled: true,
            wake: WakeLimits {
                max_concurrent: NonZeroU32::MIN,
                per_hour: PER_HOUR,
            },
            budget: None,
            limits: Default::default(),
            subscriptions: Default::default(),
        },
    };
    hub.json(
        Method::POST,
        AGENTS_PATH,
        Some(serde_json::to_value(request).unwrap()),
    );
}

fn agent(hub: &Hub, alias: &str) -> Value {
    hub.json(Method::GET, &format!("{AGENTS_PATH}/{alias}"), None)
}

fn commission(hub: &Hub, id: &str) -> Value {
    hub.json(Method::GET, &format!("{COMMISSIONS_PATH}/{id}"), None)
}

/// The frames `acp` hears until the agent's tool call of `kind` is reported live.
fn until_tool_call(acp: &mut Acp, runtime: &Runtime) -> Vec<Value> {
    let deadline = Instant::now() + WAIT;
    let mut heard = Vec::new();
    loop {
        assert!(Instant::now() < deadline, "{NEVER_WATCHED}: {heard:?}");
        let frame = acp.next(runtime);
        let called =
            frame["method"] == UPDATE && frame["params"]["update"]["sessionUpdate"] == TOOL_CALL;
        heard.push(frame);
        if called {
            return heard;
        }
    }
}

/// A requester and an assignee, persistent agents on two machines linked to
/// one hub, work a commission through: mail wakes the asleep assignee, which
/// accepts; its question waits at the hub while the requester's machine is
/// stopped and wakes the requester once it links again; the requester's
/// guidance reaches the assignee at its next step, which the hub's owner
/// watches read-only across the link; and the outcome, owed while the
/// requester's machine is crashed, reaches its model once after it relinks.
#[test]
fn a_commission_between_agents_on_two_linked_machines_reaches_its_requester_across_restarts() {
    if let Ok(role) = env::var(ROLE_ENV) {
        return play(&role);
    }
    let runtime = Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let script = Script::new();
    let mut hub_machine = Machine::new(HUB_MACHINE, SERVE_ROLE, UNREACHABLE_PROVIDER);
    let mut lead_machine = Machine::new(
        LEAD_MACHINE,
        NODE_ROLE,
        &script.serve(&runtime, Agent::Lead),
    );
    let mut build_machine = Machine::new(
        BUILD_MACHINE,
        NODE_ROLE,
        &script.serve(&runtime, Agent::Builder),
    );
    hub_machine.start();
    let hub = signed_in(&hub_machine);
    for machine in [&mut lead_machine, &mut build_machine] {
        pair(&hub, machine);
        machine.start();
    }
    let lead_node = until_linked(&hub, LEAD_MACHINE, true);
    let build_node = until_linked(&hub, BUILD_MACHINE, true);
    create_agent(&hub, LEAD, &lead_node, lead_machine.project());
    create_agent(&hub, BUILDER, &build_node, build_machine.project());

    let (sent, _, warned) = message(
        &hub_machine.state(),
        &LinkConfig::default(),
        &["send", "--to", LEAD, KICKOFF],
    );
    assert_eq!(sent, ExitCode::SUCCESS, "{warned}");
    script.until(Agent::Builder, Step::Ask);
    script.until(Agent::Lead, Step::Committed);
    let listed = hub.json(Method::GET, COMMISSIONS_PATH, None);
    let id = listed["items"][0][ID_FIELD].as_str().unwrap().to_owned();
    let accepted = commission(&hub, &id);
    let builder = agent(&hub, BUILDER);
    let lead_before = agent(&hub, LEAD);

    lead_machine.stop();
    until_linked(&hub, LEAD_MACHINE, false);
    script.release(Gate::Ask);
    script.until(Agent::Builder, Step::Asked);
    eventually(NEVER_NOTED, || {
        commission(&hub, &id)["notes"]
            .as_array()?
            .iter()
            .any(|note| note["body"] == QUESTION)
            .then_some(())
    });
    lead_machine.start();
    let guiding = script.until(Agent::Lead, Step::Guide);
    script.until(Agent::Lead, Step::Guided);
    let completing = script.until(Agent::Builder, Step::Complete);

    let mut watcher = hub.acp(&runtime, &build_node);
    let session = &accepted["live"]["session"];
    let observed = watcher.call(
        &runtime,
        OBSERVE,
        json!({ "sessionId": session, "commission": id }),
    );
    let prompted = watcher.call(
        &runtime,
        PROMPT,
        json!({ "sessionId": session, "prompt": [{ "type": "text", "text": GUIDANCE }] }),
    );

    lead_machine.crash();
    until_linked(&hub, LEAD_MACHINE, false);
    script.release(Gate::Complete);
    let watched = until_tool_call(&mut watcher, &runtime);
    script.until(Agent::Builder, Step::Done);
    let completed = eventually(NEVER_COMPLETED, || {
        let shown = commission(&hub, &id);
        (shown["state"] == COMPLETED).then_some(shown)
    });
    let thanked_before_restart = script.all(Agent::Lead, Step::Thank).len();
    lead_machine.start();
    let thanked = script.until(Agent::Lead, Step::Thank);
    let lead = agent(&hub, LEAD);
    for machine in [&mut lead_machine, &mut build_machine, &mut hub_machine] {
        machine.stop();
    }

    assert_ne!(accepted["state"], REQUESTED, "{accepted}");
    assert_eq!(accepted["assignee_alias"], BUILDER, "{accepted}");
    assert_eq!(accepted["requester_alias"], LEAD, "{accepted}");
    assert!(
        session
            .as_str()
            .unwrap()
            .ends_with(builder["conversation"]["session"].as_str().unwrap()),
        "{accepted}\n{builder}"
    );
    assert_eq!(
        carrying(&guiding.messages, QUESTION),
        1,
        "{ASLEEP_REQUESTER_WOKEN}"
    );
    assert_eq!(
        carrying(&completing.messages, GUIDANCE),
        1,
        "{READ_GUIDANCE}"
    );
    assert_eq!(answer(&observed)["live"], true, "{observed:?}");
    assert_eq!(answer_error(&prompted), OBSERVING, "{prompted:?}");
    assert!(
        watched
            .iter()
            .any(|frame| frame.to_string().contains(COMPLETE_MEMBER)),
        "{watched:?}"
    );
    assert_eq!(completed["result"], RESULT, "{completed}");
    assert_eq!(thanked_before_restart, 0, "{OUTCOME_BEFORE_RESTART}");
    assert_eq!(carrying(&thanked.messages, RESULT), 1, "{OUTCOME_ONCE}");
    assert_eq!(
        script.all(Agent::Lead, Step::Thank).len(),
        1,
        "{OUTCOME_ONCE}"
    );
    let outcome = thanked
        .messages
        .iter()
        .map(text)
        .find(|text| text.contains(RESULT));
    assert_eq!(
        outcome.as_deref().and_then(commission_in),
        Some(id),
        "{OUTCOME_IDENTITY}"
    );
    assert_eq!(
        lead["conversation"]["session"], lead_before["conversation"]["session"],
        "{OUTCOME_IDENTITY}: {lead}"
    );
    assert_eq!(lead["conversation"]["generation"], 3, "{lead}");
}

fn answer_error(frames: &[Value]) -> &Value {
    &frames.last().unwrap()["error"]["message"]
}
