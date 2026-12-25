//! A server whose sessions talk to a scripted model, with some spaces and a project in each.

use std::collections::VecDeque;
use std::env;
use std::fs;
use std::io::Write;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;

use caudra_agent::projects;
use caudra_config::config_file::{CONFIG_FILE, CONFIG_VERSION};
use caudra_config::providers::{PROVIDERS_FILE, PROVIDERS_FORMAT};
use caudra_storage::StateDir;
use caudra_storage::sessions::SessionDatabase;
use serde_json::{Value, json};
use tokio::runtime::Runtime;

use super::computer_sessions::{FAKE_COMPUTERS_ENV, FAKE_ON};
use super::session_holders::{Acp, chunk, completion, finish};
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

/// What happens when the model is asked next.
pub(super) enum Step {
    /// It makes these calls at once, each of a tool with its input.
    Calls(Vec<(String, Value)>),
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
}

impl Script {
    fn next_calls(&mut self) -> Option<Vec<(String, Value)>> {
        loop {
            match self.steps.pop_front()? {
                Step::Calls(calls) => return Some(calls),
                Step::User(mut command) => run(&mut command),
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
        let (calls, asked) = {
            let mut script = script.lock().expect("script");
            script.requests.push(request);
            (script.next_calls(), script.requests.len())
        };
        let (delta, reason) = match calls {
            None => (json!({"role": "assistant", "content": DONE}), STOP),
            Some(calls) => {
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
        };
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
            requests: Vec::new(),
        };
    }

    pub(super) fn requests(&self) -> Vec<String> {
        self.script.lock().expect("script").requests.clone()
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

pub(super) struct Hub {
    pub(super) model: ScriptedModel,
    runtime: Runtime,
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

    fn started(titles: bool) -> Self {
        let home = Home::in_short_dir();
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
[openai]
api_key = "local-test-only"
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
allowed_models = ["scripted/*"]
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
        for space in [OUTER, OWNER, INNER, SIBLING, GENERAL] {
            let (name, folder) = (project_of(space), folder_of(&home, space));
            run(Command::new("git").args(["init", "-q"]).arg(&folder));
            run(home.caudra(&["project", "--path"]).arg(&folder));
            run(home
                .caudra(&["project", "bind", &name, "--path"])
                .arg(folder));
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

    /// Starts a session of `model` in the folder of `space`'s project.
    pub(super) fn open(&self, space: &str, model: &str) -> (Acp<'_>, String) {
        let mut acp = Acp::signed_in(&self.runtime, &self.browser);
        let meta = json!({"caudra": {"model": model}});
        let session = acp.create_with(&self.folder(space), meta);
        (acp, session)
    }
}

/// The project of `space`, named as Caudra names one after its folder.
pub(super) fn project_of(space: &str) -> String {
    space.to_lowercase()
}

fn folder_of(home: &Home, space: &str) -> PathBuf {
    home.0.path().join(PROJECTS).join(project_of(space))
}

pub(super) fn run(command: &mut Command) {
    let output = command.output().expect("caudra runs");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
