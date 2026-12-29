//! A server whose sessions talk to a scripted model, with some spaces and a project in each.

use std::collections::VecDeque;
use std::env;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;

use caudra_agent::projects;
use caudra_config::config_file::{CONFIG_FILE, CONFIG_VERSION};
use caudra_config::providers::{PROVIDERS_FILE, PROVIDERS_FORMAT};
use caudra_storage::StateDir;
use caudra_storage::id::SpaceId;
use caudra_storage::sessions::SessionDatabase;
use serde_json::{Value, json};
use tokio::runtime::Runtime;

use super::computer_sessions::{FAKE_COMPUTERS_ENV, FAKE_ON};
use super::session_holders::{Acp, TURN, chunk, completion, finish};
use super::{Browser, CONFIG_HOME, Home, NAMESPACE, Server};

/// `OUTER` holds `OWNER`, which holds `INNER`. `SIBLING` lies beside `OUTER`.
pub(super) const OUTER: &str = "Caudra";
pub(super) const OWNER: &str = "Release";
pub(super) const INNER: &str = "Canary";
pub(super) const SIBLING: &str = "Client";
pub(super) const GENERAL: &str = "General";
pub(super) const MODEL: &str = "scripted/scripted";
/// Edits files with patches, as models named like this one do.
pub(super) const PATCHING_MODEL: &str = "scripted/gpt-scripted";
/// Takes a schema, as Anthropic's models do, and answers [`VERDICT`] outside the script.
pub(super) const JUDGE: &str = "judge/judge";
/// How a request names it.
const JUDGED: &str = r#""model":"judge""#;
pub(super) const VERDICT: &str = r#"{"label":"good"}"#;
/// Turns a text into [`VECTOR`] once `caudra embeddings use` names it.
pub(super) const EMBEDDER: &str = "embedder";
/// How a request names it.
const EMBEDDED: &str = r#""model":"embedder""#;
pub(super) const VECTOR: &str = "[1]";
/// What the model says once its script has ended.
pub(super) const DONE: &str = "done";
/// Holds the folder of every project.
const PROJECTS: &str = "projects";
const PROMPT_TOKENS: u64 = 100;
const ANSWER_TOKENS: u64 = 10;
/// What every request takes, by the model's own account.
pub(super) const REQUEST_TOKENS: u64 = PROMPT_TOKENS + ANSWER_TOKENS;
const TOOL_CALLS: &str = "tool_calls";
const STOP: &str = "stop";
const CALL_PREFIX: &str = "call-";
const CLOSE: u64 = 7;
const LIMITS: &str = "limits.toml";

/// What happens when the model is asked next.
pub(super) enum Step {
    /// It makes these calls at once, each of a tool with its input.
    Calls(Vec<(String, Value)>),
    /// It never answers.
    Silence,
    /// The user runs this first.
    User(Command),
}

impl Step {
    pub(super) fn call(tool: &str, input: Value) -> Self {
        Self::Calls(vec![(tool.to_owned(), input)])
    }
}

/// A model that plays a script and keeps what it was asked.
pub(super) struct ScriptedModel {
    address: SocketAddr,
    script: Arc<Mutex<Script>>,
}

#[derive(Default)]
struct Script {
    /// What is still to come, before every later answer says it is done.
    steps: VecDeque<Step>,
    requests: Vec<String>,
    /// Those of the requests that it never answers.
    unanswered: Vec<TcpStream>,
}

impl Script {
    fn next(&mut self) -> Option<Step> {
        loop {
            match self.steps.pop_front()? {
                Step::User(mut command) => run(&mut command),
                step => return Some(step),
            }
        }
    }
}

impl ScriptedModel {
    fn start() -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("mock model");
        let address = listener.local_addr().expect("mock address");
        let script = Arc::<Mutex<Script>>::default();
        let played = Arc::clone(&script);
        thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                Self::answer(stream, &played);
            }
        });
        Self { address, script }
    }

    fn answer(mut stream: TcpStream, script: &Mutex<Script>) {
        let Some(request) = completion(&mut stream) else {
            return;
        };
        let judged = request.contains(JUDGED);
        let embedded = request.contains(EMBEDDED);
        let mut script = script.lock().expect("script");
        script.requests.push(request);
        if judged {
            return judge(stream);
        }
        if embedded {
            return embed(stream);
        }
        let (step, asked) = (script.next(), script.requests.len());
        let (delta, reason) = match step {
            Some(Step::Silence) => return script.unanswered.push(stream),
            Some(Step::Calls(calls)) => {
                let calls: Vec<Value> = (0..)
                    .zip(calls)
                    .map(|(index, (tool, input))| {
                        json!({
                            "index": index,
                            "id": format!("{CALL_PREFIX}{asked}-{index}"),
                            "type": "function",
                            "function": {"name": tool, "arguments": input.to_string()},
                        })
                    })
                    .collect();
                (json!({"role": "assistant", TOOL_CALLS: calls}), TOOL_CALLS)
            }
            None | Some(Step::User(_)) => (json!({"role": "assistant", "content": DONE}), STOP),
        };
        drop(script);
        chunk(&mut stream, delta, None);
        let used = json!({"choices": [], "usage": {
            "prompt_tokens": PROMPT_TOKENS,
            "completion_tokens": ANSWER_TOKENS,
            "total_tokens": REQUEST_TOKENS,
        }});
        write!(stream, "data: {used}\n\n").expect("usage chunk");
        finish(stream, reason);
    }

    /// Plays `steps` to whoever asks next, and forgets what was asked before.
    pub(super) fn play(&self, steps: impl IntoIterator<Item = Step>) {
        let mut script = self.script.lock().expect("script");
        *script = Script {
            steps: steps.into_iter().collect(),
            ..Script::default()
        };
    }

    /// Waits until whoever asked gave up each request that the model never answers.
    pub(super) fn until_given_up(&self) {
        for stream in &mut self.script.lock().expect("script").unanswered {
            let read = stream.read(&mut [0]);
            let ended = matches!(read, Ok(0))
                || read.is_err_and(|error| error.kind() == ErrorKind::ConnectionReset);
            assert!(ended, "a request still waits for its answer");
        }
    }

    pub(super) fn requests(&self) -> Vec<String> {
        self.script.lock().expect("script").requests.clone()
    }

    /// How many of the requests asked for a vector.
    pub(super) fn embedded(&self) -> usize {
        let requests = self.requests();
        requests.iter().filter(|one| one.contains(EMBEDDED)).count()
    }

    /// What the calls in the conversation of the last request were answered, in order.
    pub(super) fn answers(&self) -> Vec<String> {
        let requests = self.requests();
        let last: Value =
            serde_json::from_str(requests.last().expect("a request")).expect("completion");
        last["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .filter(|message| message["role"] == "tool")
            .map(|message| message["content"].to_string())
            .collect()
    }
}

/// Answers [`VERDICT`] in the form of Anthropic's models.
fn judge(mut stream: TcpStream) {
    let events = [
        json!({"type": "message_start", "message": {"usage": {"input_tokens": PROMPT_TOKENS}}}),
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text"}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": VERDICT}}),
        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": ANSWER_TOKENS}}),
        json!({"type": "message_stop"}),
    ];
    for event in events {
        let kind = event["type"].as_str().expect("type");
        write!(stream, "event: {kind}\ndata: {event}\n\n").expect("SSE event");
    }
}

fn embed(mut stream: TcpStream) {
    let usage = json!({"prompt_tokens": REQUEST_TOKENS});
    write!(
        stream,
        r#"{{"data": [{{"embedding": {VECTOR}}}], "usage": {usage}}}"#
    )
    .expect("a vector");
}

pub(super) struct Hub {
    pub(super) model: ScriptedModel,
    pub(super) runtime: Runtime,
    pub(super) browser: Browser,
    _server: Server,
    pub(super) home: Home,
}

impl Hub {
    pub(super) fn start() -> Self {
        Self::started(false)
    }

    /// Asks the model for a title of every session, too.
    pub(super) fn that_titles() -> Self {
        Self::started(true)
    }

    /// Has the sessions on `home` talk to a scripted model.
    pub(super) fn scripted(home: &Home, titles: bool) -> ScriptedModel {
        let model = ScriptedModel::start();
        let config = home.0.path().join(CONFIG_HOME).join(NAMESPACE);
        let (version, address) = (PROVIDERS_FORMAT.latest, model.address);
        let never_a_browser = env::current_exe().expect("this test's path");
        fs::write(
            config.join(PROVIDERS_FILE),
            format!(
                r#"version = {version}
[scripted]
protocol = "openai"
base_url = "http://{address}/v1"
api_key = "local-test-only"
discover_models = false
[[scripted.models]]
id = "scripted"
context_window = 1000000
max_output_tokens = 4096
supports_vision = true
[[scripted.models]]
id = "gpt-scripted"
context_window = 1000000
max_output_tokens = 4096
[judge]
protocol = "anthropic"
base_url = "http://{address}"
api_key = "local-test-only"
discover_models = false
[openai]
api_key = "local-test-only"
[embeddings.{EMBEDDER}]
protocol = "openai"
base_url = "http://{address}/v1"
model = "{EMBEDDER}"
"#
            ),
        )
        .expect("mock provider");
        fs::write(
            config.join(CONFIG_FILE),
            format!(
                r#"version = {CONFIG_VERSION}
always_yolo = true
[provider]
default_model = "{MODEL}"
allowed_models = ["scripted/*", "judge/*"]
[models]
refresh = false
[code_intel]
tool = true
[plugins.skill]
pstack = true
[telemetry]
enabled = false
[browser]
executable = {never_a_browser:?}
[agent]
generate_titles = {titles}
summarize_memory = false
continual_learning = false
"#
            ),
        )
        .expect("config");
        model
    }

    fn started(titles: bool) -> Self {
        let home = Home::in_short_dir();
        let model = Self::scripted(&home, titles);
        for space in [OUTER, OWNER, INNER, SIBLING, GENERAL] {
            add_project(&home, space);
        }
        for (space, parent) in [(OUTER, None), (OWNER, Some(OUTER)), (INNER, Some(OWNER))]
            .into_iter()
            .chain([(SIBLING, None)])
        {
            let mut create = home.caudra(&["space", "new", space]);
            create.args(parent.into_iter().flat_map(|parent| ["--in", parent]));
            run(&mut create);
            run(&mut home.caudra(&["space", "move", "project", &project_of(space), space]));
        }
        let mut serve = home.serve();
        serve.env(FAKE_COMPUTERS_ENV, FAKE_ON);
        let (server, browser) = home.started(serve, None);
        Self {
            model,
            runtime: Runtime::new().expect("runtime"),
            browser,
            _server: server,
            home,
        }
    }

    pub(super) fn database(&self) -> SessionDatabase {
        SessionDatabase::open_state(&StateDir::from_path(self.home.state())).expect("database")
    }

    pub(super) fn id(&self, space: &str) -> SpaceId {
        let tree = self.database().spaces().tree().expect("spaces");
        tree.find(space).expect(space)
    }

    /// The folder of the project in `space`.
    pub(super) fn folder(&self, space: &str) -> PathBuf {
        folder_of(&self.home, space)
    }

    /// Marks the folder around those of every project as `space`'s, and has Caudra match it.
    pub(super) fn mark_all_folders(&self, space: &str) {
        let folder = self.folder(space);
        let around = folder.parent().expect("the folder around it");
        let state = StateDir::from_path(self.home.state());
        let binding = projects::status(&state, &folder).expect("the projects");
        let project = binding.and_then(|binding| binding.decision.project);
        projects::write_marker(around, project.expect("its project"), false).expect("a marker");
        run(self.home.caudra(&["project", "--path"]).arg(around));
    }

    /// `caudra space` with `args`, as the user runs it.
    pub(super) fn space(&self, args: &[&str]) -> Command {
        self.home.caudra(&[&["space"], args].concat())
    }

    /// `caudra space set` with `limits`, as the user writes them, for `space`.
    pub(super) fn limit(&self, space: &str, limits: &str) -> Command {
        let file = self.home.0.path().join(LIMITS);
        fs::write(&file, limits).expect("limits");
        let file = file.to_str().expect("UTF-8 path");
        self.space(&["set", space, "--limits", file])
    }

    /// Starts a session of `model` in the folder of `space`'s project.
    pub(super) fn open(&self, space: &str, model: &str) -> (Acp<'_>, String) {
        self.open_in(&self.folder(space), json!({"model": model}))
    }

    /// Starts a session in `folder` with the `choices` of its client.
    pub(super) fn open_in(&self, folder: &Path, choices: Value) -> (Acp<'_>, String) {
        let mut acp = Acp::signed_in(&self.runtime, &self.browser);
        let session = acp.create_with(folder, json!({"caudra": choices}));
        (acp, session)
    }
}

impl Acp<'_> {
    pub(super) fn prompt(&mut self, session: &str, text: &str) -> Value {
        let ended = self.turn(session, text);
        assert!(ended["result"].is_object(), "{ended}");
        ended["result"].clone()
    }

    /// Prompts the session and waits for how the turn ends, which may be an error.
    pub(super) fn turn(&mut self, session: &str, text: &str) -> Value {
        self.begin(session, text);
        self.ended()
    }

    /// Waits for how the turn that began ends, which may be an error.
    pub(super) fn ended(&mut self) -> Value {
        self.until(|frame, _| frame["id"] == TURN)
    }

    /// Ends the session, so that whoever opens it next reads it from the disk.
    pub(super) fn close(&mut self, session: &str) {
        self.send(CLOSE, "session/close", json!({"sessionId": session}));
        self.result(CLOSE);
    }
}

/// The project of `space`, named as Caudra names one after its folder.
pub(super) fn project_of(space: &str) -> String {
    space.to_lowercase()
}

fn folder_of(home: &Home, space: &str) -> PathBuf {
    home.0.path().join(PROJECTS).join(project_of(space))
}

/// Adds [`project_of`] `space` to `home` with a repository of its own, whose folder it answers.
pub(super) fn add_project(home: &Home, space: &str) -> PathBuf {
    let (name, folder) = (project_of(space), folder_of(home, space));
    run(Command::new("git").args(["init", "-q"]).arg(&folder));
    run(home.caudra(&["project", "--path"]).arg(&folder));
    run(home
        .caudra(&["project", "bind", &name, "--path"])
        .arg(&folder));
    folder
}

pub(super) fn run(command: &mut Command) {
    let output = command.output().expect("caudra runs");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
