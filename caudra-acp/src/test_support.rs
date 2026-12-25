use std::collections::HashMap;
use std::fmt::Debug;
use std::fs;
use std::io::{self, Write};
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use agent_client_protocol_schema::v1::{RequestId, SessionId};
use arc_swap::ArcSwap;
use caudra_agent::answers::PendingAnswer;
use caudra_agent::command::{CommandScope, CommandSource, CustomCommand};
use caudra_agent::engine::run_in_process;
use caudra_agent::headless::{HeldRewinds, InteractiveHandle, Live};
use caudra_agent::mcp::call::{ElicitMode, ElicitRequest};
use caudra_agent::permissions::{
    EngineFlag, PermissionAdvisory, PermissionManager, PermissionRequest,
};
use caudra_agent::session::control::{
    Controller, QueueControl, QueueItem, QueueRemoval, SessionRequest, VacateHook, VacateRequest,
};
use caudra_agent::session::queue::{QueueReceiver, queue};
use caudra_agent::session::session_queue::SessionQueue;
use caudra_agent::session::{EnvelopeSender, ModelSlot, SessionEvents};
use caudra_agent::task_guidance::TaskGuidance;
use caudra_agent::types::HOST_EVENT_RUN_ID;
use caudra_agent::{
    AgentEvent, AgentInput, AgentMode, AnswerBroker, Envelope, EventSender, PromptAdmission,
    QueueItemId, SteeringQueue, SteeringQueueReceiver, SubagentInfo, projects, steering_queue,
};
use caudra_config::ModelPolicy;
use caudra_config::spaces::SpaceContext;
use caudra_providers::model::Model;
use caudra_providers::provider::{BoxFuture, Provider};
use caudra_providers::{
    AgentError, CacheKey, HistoryItem, Message, ModelInfo, ProviderEvent, ReasoningOption,
    ReasoningOptions, RequestOptions, StreamResponse, ThinkingConfig, ThinkingSupport, Timeouts,
    expand_message,
};
use caudra_storage::StateDir;
use caudra_storage::id::{
    ControllerId, MessageId, SessionId as CaudraSessionId, SessionRef, SpaceId,
};
use caudra_storage::project_registry::{DecidedBy, LOCAL_NODE, ProjectKind};
use caudra_storage::sessions::{SessionDatabase, SessionLease, StoredPlanTarget};
use caudra_storage::spaces::limits::Limits;
use caudra_storage::spaces::{ALL_SPACES, ItemKind, NewSpace};
use flume::{Receiver, Sender, WeakSender};
use serde_json::{Value, json};
use smol::{Timer, future};
use tempfile::TempDir;
use tracing::subscriber;

use crate::asks::{ClientProfile, ClientUpdates};
use crate::btw::Btw;
use crate::catalog::ModelSpecs;
use crate::child_work::Children;
use crate::claims::Claims;
use crate::compose::Composing;
use crate::elicitation::ReplyFormat;
use crate::lifecycle::{Incarnation, STOP_WITHIN, StartStep};
use crate::methods::MODE_BUILD;
use crate::outbound::{
    AskKind, Caller, ConnectionId, Frame, Outbound, Pending, PendingState, TURN_STARTED_METHOD,
};
use crate::ownership::SessionOwnership;
use crate::server::{Connection, ConnectionRole, Hosting, Incoming, Server, SessionSlot};
use crate::session::{LiveMode, SessionState};
use crate::structured;
use crate::translate::META_NAMESPACE;
use crate::turn::{Delivery, META_PROMPT_ID, Prompt, PromptDirective, PromptIdentity};
use crate::{
    AcpParams, AcpProviderAccounts, AcpRuntime, AcpRuntimeGuard, AcpRuntimeResolver, locked,
};

pub(crate) const ANSWERED_ID: i64 = 1001;
pub(crate) const UNKNOWN_ID: i64 = 1002;
pub(crate) const PROMPT_ID: i64 = 7;
pub(crate) const SECOND_PROMPT_ID: i64 = 8;
pub(crate) const CAUDRA_REQUEST_ID: &str = "caudra-permission-1";
pub(crate) const SECOND_CAUDRA_REQUEST_ID: &str = "caudra-permission-2";
pub(crate) const DISCOVERED_SPEC: &str = "openrouter/discovered-model";
pub(crate) const OFFLINE_SPEC: &str = "openai/gpt-5";
pub(crate) const SELECTED_SPEC: &str = "openai/gpt-5.6-sol";
pub(crate) const ADVISORY_PROBABILITY: f64 = 0.875;
pub(crate) const DELETE_CAUTION: &str = "Decision engine caution: May delete files (88%).";
pub(crate) const PLAN_FILE: &str = "plan.md";
pub(crate) const MCP_MESSAGE: &str = "Where should the release go?";
pub(crate) const MCP_TOOL_CALL: &str = "toolu_mcp";
pub(crate) const MCP_FIELD: &str = "branch";
pub(crate) const CANCELLED: &str = "cancelled";
pub(crate) const AVAILABLE_COMMANDS_UPDATE: &str = "available_commands_update";
pub(crate) const USER_MESSAGE_CHUNK: &str = "user_message_chunk";
/// Sells fast mode, which a test cannot make up the way it makes up levels.
pub(crate) const FAST_SPEC: &str = "anthropic/claude-opus-5";
pub(crate) const LEVELS: [&str; 3] = ["low", "medium", "high"];
const SHOWN_ONLY: &str = "a remote tab's own model only shows, it never runs";
pub(crate) const LOGIN_MISSING: &str =
    "no saved credentials for 'openai' — run `caudra auth login openai`";
const PROJECT: &str = "/project";
/// The space [`client_space`] makes, and the project it holds.
pub(crate) const CLIENT_SPACE: &str = "Client";
pub(crate) const ACTOR: &str = "test";
/// How long a frame or a spawned task's report may take before the test
/// fails instead of hanging.
pub(crate) const FRAME_TIMEOUT: Duration = Duration::from_secs(30);
const TURN_TOOK_PROMPT: &str = "the run took the prompt";
/// How long an ask settled at once may take before the test fails instead
/// of waiting on it for good.
const SETTLE_TIMEOUT: Duration = Duration::from_secs(5);
const CONTROL_REQUEST_MISSING: &str = "the session did not receive its command";
pub(crate) const GUARD_REFUSED: &str = "plugin host would not stop";
#[cfg(unix)]
pub(crate) const GUARD_PANICKED: &str = "plugin host panicked as it stopped";
/// Where the web client's tests read the session payloads the server sends.
const SESSION_FIXTURES: &str = "../caudra-serve/web/src/sessions/fixtures/acp";
const CHAT_FIXTURES: &str = "../caudra-serve/web/src/chat/fixtures/acp";
const SPACES_FIXTURES: &str = "../caudra-serve/web/client/src/spaces/fixtures";
/// Set to `1`, rewrites the web client's fixtures instead of checking them.
const BLESS: &str = "CAUDRA_ACP_BLESS";
/// Stand for the ids every test makes up anew, in a fixture.
pub(crate) const FIXTURE_SESSION_ID: &str = "ses_0vkjvr2phecyyz4a0pmkzqbyq8";
pub(crate) const FIXTURE_MESSAGE_ID: &str = "msg_01k8zpx2scfn79y451pb1x9sfp";
/// A one-page PDF, as a prompt's `resource` block carries it.
pub(crate) const PDF_DATA: &str = "JVBERi0xLjcKMSAwIG9iago8PCAvVHlwZSAvUGFnZSA+PgplbmRvYmoK";
pub(crate) const PDF_NAME: &str = "Q3 report.pdf";
/// Where the web composer says [`PDF_NAME`] came from.
pub(crate) const PDF_URI: &str = "attachment:0c1d/Q3%20report.pdf";
pub(crate) const PDF_QUESTION: &str = "What does the report conclude?";
pub(crate) const ZIP_MIME: &str = "application/zip";
pub(crate) const THOUGHT_CHUNK: &str = "agent_thought_chunk";
/// The project command `.caudra/commands/review.md` that [`custom_command`] stands for.
pub(crate) const CUSTOM_COMMAND: &str = "review";
pub(crate) const CUSTOM_COMMAND_NAME: &str = "project:review";
pub(crate) const CUSTOM_DESCRIPTION: &str = "Review a file for bugs";
const CUSTOM_TEMPLATE: &str = "Review $ARGUMENTS for bugs.";
pub(crate) const CUSTOM_ARGS: &str = "src/retry.rs";
pub(crate) const CUSTOM_RENDERED: &str = "Review src/retry.rs for bugs.";

#[derive(Clone, Copy)]
pub(crate) enum Wire {
    Direct,
    #[cfg(unix)]
    Link,
}

impl Wire {
    pub(crate) fn value(self, value: Value) -> Value {
        match self {
            Self::Direct => value,
            #[cfg(unix)]
            Self::Link => crate::test_link::roundtrip(&value),
        }
    }
}

pub(crate) fn transports<T: Debug + PartialEq>(scenario: impl Fn(Wire) -> T) -> T {
    let direct = scenario(Wire::Direct);
    #[cfg(unix)]
    assert_eq!(scenario(Wire::Link), direct);
    direct
}

/// Has `registry` hold `task_id` as the events of a live subagent announce it, answering the
/// queue the task reads and the reader that keeps it read.
pub(crate) fn hold_task(
    registry: &TaskGuidance,
    task_id: &str,
) -> (SteeringQueue, SteeringQueueReceiver) {
    let (queue, reader) = steering_queue();
    registry.observe_as_session(&Envelope {
        task: None,
        event: AgentEvent::TextDelta {
            text: String::new(),
        },
        subagent: Some(SubagentInfo {
            parent_tool_use_id: task_id.into(),
            task_id: task_id.into(),
            name: task_id.into(),
            prompt: None,
            model: None,
            thinking: None,
            fast: false,
            steer_tx: Some(queue.clone()),
            control: None,
        }),
        run_id: 1,
    });
    (queue, reader)
}

/// A user's guidance saying `text`, as a tab sends it to a running task.
pub(crate) fn guidance_input(text: &str) -> AgentInput {
    AgentInput {
        paste_ranges: Vec::new(),
        message: text.into(),
        message_id: None,
        mode: AgentMode::Build,
        plan: None,
        images: Vec::new(),
        documents: Vec::new(),
        mentions: Vec::new(),
        commits: Vec::new(),
        preamble: Vec::new(),
        thinking: ThinkingConfig::default(),
        fast: false,
        prompt: None,
        resume: false,
    }
}

/// A prompt block carrying `data` as `mime`, as the web composer sends a PDF.
pub(crate) fn blob_block(data: &str, mime: Option<&str>) -> Value {
    json!({"type": "resource", "resource": {"uri": PDF_URI, "blob": data, "mimeType": mime}})
}

/// What `frames` tell of thinking, in order: the message id of each thought
/// chunk, and the type of each notice saying how long a thought took.
pub(crate) fn thought_timeline(frames: &[Value]) -> Vec<Value> {
    frames
        .iter()
        .filter_map(|frame| {
            let event = &frame["params"]["event"];
            let update = &frame["params"]["update"];
            if frame["method"] == structured::EVENT_METHOD
                && event["type"] == structured::THINKING_DURATION
            {
                Some(event["type"].clone())
            } else if update["sessionUpdate"] == THOUGHT_CHUNK {
                Some(update["messageId"].clone())
            } else {
                None
            }
        })
        .collect()
}

/// What `settling` comes to, which `what` names, failing the test once
/// [`SETTLE_TIMEOUT`] passes rather than waiting on it for good.
pub(crate) async fn settled<T>(what: &str, settling: impl Future<Output = T>) -> T {
    future::or(settling, async {
        Timer::after(SETTLE_TIMEOUT).await;
        panic!("{what} was not settled within {SETTLE_TIMEOUT:?}")
    })
    .await
}

pub(crate) fn control_request(requests: &Receiver<SessionRequest>) -> SessionRequest {
    smol::block_on(future::race(requests.recv_async(), async {
        Timer::after(FRAME_TIMEOUT).await;
        panic!("{CONTROL_REQUEST_MISSING}");
    }))
    .unwrap()
}

/// Holds each start where `held` says, until the test lets it go on, and
/// counts the starts that came to read a stored size and a conversation,
/// and to launch.
pub(crate) struct HeldStarts {
    entered: Receiver<Held>,
    sized: Arc<AtomicUsize>,
    reads: Arc<AtomicUsize>,
    launches: Arc<AtomicUsize>,
}

/// A start held where it got to, which goes on once this is dropped.
pub(crate) struct Held {
    _release: Sender<()>,
}

impl HeldStarts {
    pub(crate) fn hold(
        params: &mut AcpParams,
        held: impl Fn(CaudraSessionId, StartStep) -> bool + Send + Sync + 'static,
    ) -> Self {
        let (entered_tx, entered) = flume::unbounded();
        let sized = Arc::new(AtomicUsize::new(0));
        let reads = Arc::new(AtomicUsize::new(0));
        let launches = Arc::new(AtomicUsize::new(0));
        let counts = (
            Arc::clone(&sized),
            Arc::clone(&reads),
            Arc::clone(&launches),
        );
        params.start_steps = Some(Arc::new(move |id, step| {
            let reached = match step {
                StartStep::Opening | StartStep::RecordedOpen => None,
                StartStep::SizingStored => Some(&counts.0),
                StartStep::ReadingHistory => Some(&counts.1),
                StartStep::Launching => Some(&counts.2),
            };
            if let Some(reached) = reached {
                reached.fetch_add(1, Ordering::SeqCst);
            }
            if held(id, step) {
                let (release, released) = flume::unbounded::<()>();
                let _ = entered_tx.send(Held { _release: release });
                let _ = released.recv();
            }
        }));
        Self {
            entered,
            sized,
            reads,
            launches,
        }
    }

    /// Counts the starts without holding any.
    pub(crate) fn count(params: &mut AcpParams) -> Self {
        Self::hold(params, |_, _| false)
    }

    /// The next start held.
    pub(crate) fn next(&self) -> Held {
        self.entered
            .recv_timeout(FRAME_TIMEOUT)
            .expect("a start gets to where it is held within FRAME_TIMEOUT")
    }

    pub(crate) fn sized(&self) -> usize {
        self.sized.load(Ordering::SeqCst)
    }

    pub(crate) fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }

    pub(crate) fn launches(&self) -> usize {
        self.launches.load(Ordering::SeqCst)
    }
}

/// Everything logged through it, as written.
#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        locked(&self.0).extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A tab's front end, which hands each removal asking its session to leave to the test.
struct FrontEnd(Sender<VacateRequest>);

impl VacateHook for FrontEnd {
    fn vacate(&self, request: VacateRequest) {
        let _ = self.0.send(request);
    }
}

pub(crate) fn logged(during: impl FnOnce()) -> String {
    let logs = Logs::default();
    let writer = logs.clone();
    let logger = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .finish();
    subscriber::with_default(logger, during);
    String::from_utf8(locked(&logs.0).clone()).unwrap()
}

pub(crate) struct CountingGuard(pub(crate) Arc<AtomicUsize>);

impl AcpRuntimeGuard for CountingGuard {
    fn shutdown(&mut self) -> Result<(), String> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

/// A runtime guard that never stops its runtime.
pub(crate) struct RefusingGuard;

impl AcpRuntimeGuard for RefusingGuard {
    fn shutdown(&mut self) -> Result<(), String> {
        Err(GUARD_REFUSED.into())
    }
}

pub(crate) struct StopsInto(pub(crate) Sender<()>);

impl AcpRuntimeGuard for StopsInto {
    fn shutdown(&mut self) -> Result<(), String> {
        let _ = self.0.send(());
        Ok(())
    }
}

#[cfg(unix)]
pub(crate) struct PanickingGuard;

#[cfg(unix)]
impl AcpRuntimeGuard for PanickingGuard {
    fn shutdown(&mut self) -> Result<(), String> {
        panic!("{GUARD_PANICKED}")
    }
}

/// A reasoning model declaring exactly `levels`, and the toggle that lets it
/// stop reasoning when `toggle` is set.
pub(crate) fn effort_model(levels: &[&str], toggle: bool) -> Model {
    let effort = ReasoningOption::Effort {
        values: levels.iter().map(|level| (*level).to_owned()).collect(),
    };
    let options = toggle
        .then_some(ReasoningOption::Toggle)
        .into_iter()
        .chain([effort])
        .collect();
    Model {
        reasoning_options: ReasoningOptions::new(options),
        thinking_override: Some(ThinkingSupport::Yes),
        ..Model::from_spec(SELECTED_SPEC).unwrap()
    }
}

/// Checks `value` against the web client's fixture `name`, so its parsers
/// read what the server sends.
pub(crate) fn web_fixture(name: &str, value: &Value) {
    fixture(SESSION_FIXTURES, name, value);
}

/// [`web_fixture`] for the payloads the chat panes read.
pub(crate) fn chat_fixture(name: &str, value: &Value) {
    fixture(CHAT_FIXTURES, name, value);
}

/// [`web_fixture`] for what the client reads about spaces.
pub(crate) fn spaces_fixture(name: &str, value: &Value) {
    fixture(SPACES_FIXTURES, name, value);
}

fn fixture(dir: &str, name: &str, value: &Value) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(dir)
        .join(format!("{name}.json"));
    let expected = format!("{}\n", serde_json::to_string_pretty(value).unwrap());
    if std::env::var(BLESS).as_deref() == Ok("1") {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, &expected).unwrap();
    }
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        expected,
        "{} differs; {BLESS}=1 rewrites it",
        path.display()
    );
}

pub(crate) fn custom_command() -> CustomCommand {
    CustomCommand {
        name: CUSTOM_COMMAND.into(),
        description: CUSTOM_DESCRIPTION.into(),
        content: CUSTOM_TEMPLATE.into(),
        scope: CommandScope::Project,
        accepts_args: true,
        argument_hint: None,
        source: CommandSource::Builtin,
    }
}

/// The run a prompt [`owe`] makes owed was taken in by.
pub(crate) const OWED_RUN: u64 = 1;

/// Makes `pending` owe request `id`, which named its prompt `prompt_id`, the
/// answer of the turn run [`OWED_RUN`] took its prompt in.
pub(crate) fn owe_named(pending: &PendingState, id: i64, prompt_id: &str) {
    let group = MessageId::generate();
    let prompt = Prompt::new(
        group,
        caller(id),
        PromptDirective {
            identity: PromptIdentity::new(prompt_id.to_owned()),
            delivery: Delivery::Start,
            message: None,
            plan_choice: None,
        },
        Controller {
            id: ControllerId::generate(),
            label: String::new(),
        },
        false,
    );
    let mut pending = locked(pending);
    pending.turns.push(prompt).unwrap();
    pending.turns.admitted(group, OWED_RUN);
}

/// [`owe_named`], as a client without a prompt id would send it.
pub(crate) fn owe(pending: &PendingState, id: i64) {
    owe_named(pending, id, &MessageId::generate().to_string());
}

/// Request `id` on the one connection a test speaks for.
pub(crate) fn caller(id: i64) -> Caller {
    Caller {
        connection: ConnectionId::TEST,
        request: RequestId::Number(id),
    }
}

/// The request id of the prompt `pending` owes an answer, if any.
pub(crate) fn owed_request(pending: &PendingState) -> Option<RequestId> {
    locked(pending)
        .turns
        .prompts
        .first()
        .map(|owed| owed.caller.request.clone())
}

/// Asserts `started` opens the turn of the prompt `echo` shows.
pub(crate) fn assert_turn_of(started: &Value, echo: &Value) {
    assert_eq!(started["method"], TURN_STARTED_METHOD, "{started:#?}");
    assert_eq!(
        started["params"]["promptId"],
        echo["params"]["_meta"][META_NAMESPACE][META_PROMPT_ID]
    );
}

/// A main loop that has already gone, for a pump nothing reroutes.
pub(crate) fn no_server() -> WeakSender<Incoming> {
    flume::unbounded().0.downgrade()
}

pub(crate) fn stored_local_plan(path: &Path) -> StoredPlanTarget {
    StoredPlanTarget::LocalPath {
        path: path.to_string_lossy().into_owned(),
    }
}

pub(crate) fn permission_request() -> PermissionRequest {
    PermissionRequest::from_legacy(
        CAUDRA_REQUEST_ID.into(),
        caudra_config::ToolKey::native("shell"),
        vec!["git status".into()],
        json!({"command": "git status"}),
        Path::new(PROJECT),
        false,
    )
}

pub(crate) fn advisory_request(flag: EngineFlag, probability: f64) -> PermissionRequest {
    let mut request = permission_request();
    request
        .presentation
        .advisories
        .push(PermissionAdvisory { flag, probability });
    request
}

pub(crate) fn history_items(messages: &[Message]) -> Vec<HistoryItem> {
    let mut items = Vec::new();
    for message in messages {
        let parent_id = items.last().map(|item: &HistoryItem| item.id);
        items.extend(expand_message(message, parent_id));
    }
    items
}

pub(crate) fn allow_once(id: i64) -> Value {
    selected_permission(id, "allow_once")
}

pub(crate) fn selected_permission(id: i64, option_id: &str) -> Value {
    json!({
        "id": id,
        "result": { "outcome": { "outcome": "selected", "optionId": option_id } },
    })
}

pub(crate) fn permission_manager() -> Arc<PermissionManager> {
    Arc::new(PermissionManager::new_nonpersistent(
        caudra_config::PermissionsConfig::default(),
        PathBuf::from(PROJECT),
        Arc::default(),
    ))
}

pub(crate) fn mcp_form() -> ElicitRequest {
    ElicitRequest {
        mode: ElicitMode::Form {
            schema: json!({
                "type": "object",
                "properties": {MCP_FIELD: {"type": "string"}},
            }),
        },
        message: MCP_MESSAGE.into(),
        kind: None,
    }
}

/// Where every test session keeps its lease and its stored record.
pub(crate) fn state_dir() -> StateDir {
    static DIR: OnceLock<TempDir> = OnceLock::new();
    StateDir::from_path(
        DIR.get_or_init(|| TempDir::new().unwrap())
            .path()
            .to_path_buf(),
    )
}

/// A space holding the project `folder` belongs to, so no other space's session may work there.
pub(crate) fn client_space(state: &StateDir, folder: &Path) -> SpaceId {
    run_in_process();
    let database = SessionDatabase::open_state(state).unwrap();
    let project = database
        .project_registry()
        .create(CLIENT_SPACE, ProjectKind::Folder, LOCAL_NODE, false)
        .unwrap()
        .id;
    projects::bind(state, folder, project, DecidedBy::Operator).unwrap();
    let space = NewSpace {
        name: CLIENT_SPACE.to_owned(),
        parent: ALL_SPACES,
        limits: Limits::default(),
        default_mode: None,
    };
    let space = database.spaces().create(space, ACTOR).unwrap().id;
    database
        .spaces()
        .set_home(ItemKind::Project, &project.to_string(), space, ACTOR)
        .unwrap();
    space
}

/// The directory every test session that starts runs in.
pub(crate) fn project_dir() -> &'static str {
    static DIR: OnceLock<TempDir> = OnceLock::new();
    DIR.get_or_init(|| TempDir::new().unwrap())
        .path()
        .to_str()
        .expect("a temporary directory with a UTF-8 path")
}

/// Provider accounts that are signed in or out as the test says, never the machine's.
pub(crate) struct TestProviderAccounts {
    signed_in: AtomicBool,
    /// A model with a provider account even while signed out, which resolution names
    /// once set, as a keyless custom provider's listing does.
    found: Mutex<Option<&'static str>>,
    /// Holds the next read of the models until the test lets it go.
    held: Mutex<Option<Receiver<()>>>,
    /// What a read of the models answers once set, the offline model before.
    listed: Mutex<Option<Vec<String>>>,
}

impl TestProviderAccounts {
    pub(crate) fn new(signed_in: bool) -> Arc<Self> {
        Arc::new(Self {
            signed_in: AtomicBool::new(signed_in),
            found: Mutex::new(None),
            held: Mutex::new(None),
            listed: Mutex::new(None),
        })
    }

    /// Makes `specs` what each read of the models answers from now on.
    pub(crate) fn list(&self, specs: &[&str]) {
        *locked(&self.listed) = Some(specs.iter().map(|spec| (*spec).to_owned()).collect());
    }

    /// Holds the next read of the models until the returned sender sends.
    pub(crate) fn hold_models(&self) -> Sender<()> {
        let (release, held) = flume::bounded(1);
        *locked(&self.held) = Some(held);
        release
    }

    pub(crate) fn sign_in(&self) {
        self.signed_in.store(true, Ordering::SeqCst);
    }

    pub(crate) fn find(&self, spec: &'static str) {
        *locked(&self.found) = Some(spec);
    }
}

impl AcpProviderAccounts for TestProviderAccounts {
    fn check(&self, model: &Model) -> Result<(), String> {
        if self.signed_in.load(Ordering::SeqCst) || *locked(&self.found) == Some(&*model.spec()) {
            Ok(())
        } else {
            Err(LOGIN_MISSING.to_owned())
        }
    }

    fn default_model(&self) -> Result<Model, String> {
        let spec = locked(&self.found).unwrap_or(OFFLINE_SPEC);
        Model::from_spec(spec).map_err(|error| error.to_string())
    }

    fn model_specs(&self) -> Vec<String> {
        let held = locked(&self.held).take();
        if let Some(held) = held {
            let _ = held.recv();
        }
        locked(&self.listed)
            .clone()
            .unwrap_or_else(|| vec![OFFLINE_SPEC.to_owned()])
    }
}

pub(crate) fn test_params(provider_accounts: Arc<TestProviderAccounts>) -> AcpParams {
    let resolver: AcpRuntimeResolver = Arc::new(|_| Ok(AcpRuntime::default()));
    AcpParams {
        model: Model::from_spec(SELECTED_SPEC).unwrap(),
        timeouts: Timeouts::default(),
        thinking: Default::default(),
        system_prompt_profile_override: None,
        permission_mode: None,
        model_policy: Arc::new(ModelPolicy::default()),
        runtime_resolver: resolver,
        provider_accounts,
        stored_tools: Arc::default(),
        start_steps: None,
        start_threads: None,
        start_stack: None,
        stopped: None,
        joining: None,
        pick_hold: None,
    }
}

/// The server as its one connection speaks to it, and [`Self::outbound`]
/// reaching that connection.
pub(crate) struct Connected {
    pub(crate) server: Server,
    pub(crate) outbound: Outbound,
}

impl Connected {
    pub(crate) fn handle_message(&mut self, raw: Value) {
        self.server.handle_message(ConnectionId::TEST, raw);
    }

    pub(crate) fn handle_response(&self, raw: &Value) {
        self.server.handle_response(ConnectionId::TEST, raw);
    }

    pub(crate) fn client(&mut self) -> &mut Option<ClientProfile> {
        &mut self
            .server
            .connections
            .get_mut(&ConnectionId::TEST)
            .expect("the test connection")
            .client
    }
}

impl Deref for Connected {
    type Target = Server;

    fn deref(&self) -> &Server {
        &self.server
    }
}

impl DerefMut for Connected {
    fn deref_mut(&mut self) -> &mut Server {
        &mut self.server
    }
}

pub(crate) fn pending_answer(broker: &AnswerBroker) -> PendingAnswer {
    broker.register(&EventSender::new(flume::unbounded().0, 0), |request_id| {
        AgentEvent::AuthRequired {
            request_id,
            refused: None,
        }
    })
}

pub(crate) fn elicitation_ask() -> AskKind {
    AskKind::Elicitation {
        request_id: String::new(),
        reply: ReplyFormat::Question {
            input: json!({"questions": [{"question": MCP_MESSAGE}]}),
            via_permission: false,
        },
    }
}

/// A server past `initialize`, its sessions built without an agent behind them.
pub(crate) struct TestServer {
    pub(crate) server: Connected,
    pub(crate) frames: Receiver<Frame>,
    pub(crate) answers: PendingAnswer,
    pub(crate) sid: SessionId,
    pub(crate) permissions: Arc<PermissionManager>,
    pub(crate) provider_accounts: Arc<TestProviderAccounts>,
    inbox: Receiver<Incoming>,
    /// Keeps the server's weak sender alive, as the reader task does.
    _events: Sender<Incoming>,
}

impl TestServer {
    pub(crate) fn initialized() -> Self {
        Self::with_provider_accounts(TestProviderAccounts::new(true))
    }

    /// A server whose every provider lacks credentials.
    pub(crate) fn signed_out() -> Self {
        Self::with_provider_accounts(TestProviderAccounts::new(false))
    }

    fn with_provider_accounts(provider_accounts: Arc<TestProviderAccounts>) -> Self {
        let (outbound, frames) = Outbound::channel();
        let (events, inbox) = flume::unbounded();
        let params = test_params(Arc::clone(&provider_accounts));
        let connection = Connection {
            outbound: outbound.clone(),
            client: Some(ClientProfile::default()),
            io: None,
            replaying: None,
            policy: None,
            policy_source: None,
            role: ConnectionRole::Client,
            editors: None,
        };
        let mut server = Server {
            connections: HashMap::from([(ConnectionId::TEST, connection)]),
            hosting: Hosting::Single,
            ownership: SessionOwnership::Spawned,
            default_model: params.model.clone(),
            params: Arc::new(params),
            storage: state_dir(),
            model_specs: ModelSpecs::default(),
            favorites: Vec::new(),
            selection: None,
            sessions: HashMap::new(),
            failed: HashMap::new(),
            stranded: Vec::new(),
            claims: Claims::default(),
            events: events.downgrade(),
            stopping: false,
            stop_within: STOP_WITHIN,
            incarnation: Incarnation::default(),
            drained: None,
            activity: None,
            native_opens: HashMap::new(),
            agent_sessions: HashMap::new(),
        };
        server.model_specs.set(Vec::new());
        Self {
            server: Connected { server, outbound },
            frames,
            answers: pending_answer(&AnswerBroker::default()),
            sid: SessionId::from(String::new()),
            permissions: permission_manager(),
            provider_accounts,
            inbox,
            _events: events,
        }
    }

    pub(crate) fn with_asks(
        permissions: Arc<PermissionManager>,
        mut asks: HashMap<i64, AskKind>,
    ) -> Self {
        let mut test = Self::initialized();
        test.permissions = permissions;
        test.sid = test.add_session();
        for kind in asks.values_mut() {
            if let AskKind::Elicitation { request_id, .. } = kind {
                *request_id = test.answers.request_id().to_owned();
            }
        }
        for &id in asks.keys() {
            test.session().outbound.opened(id);
        }
        locked(&test.session().pending).asks = asks;
        test
    }

    pub(crate) fn with_ask(kind: AskKind) -> Self {
        Self::with_asks(permission_manager(), HashMap::from([(ANSWERED_ID, kind)]))
    }

    pub(crate) fn with_session() -> Self {
        Self::with_asks(permission_manager(), HashMap::new())
    }

    /// A server with one session whose rewinds wait on the returned [`HeldRewinds`].
    pub(crate) fn with_held_rewinds() -> (Self, HeldRewinds) {
        let mut test = Self::initialized();
        let mut held = None;
        test.sid = test.add_session_with(|handle| {
            let (handle, rewinds) = handle.holding_rewinds();
            held = Some(rewinds);
            handle
        });
        (test, held.expect("the session was added"))
    }

    /// Adds a live session sharing this server's permission broker; the first
    /// one added answers its elicitations on [`Self::answers`].
    pub(crate) fn add_session(&mut self) -> SessionId {
        self.add_session_with(|handle| handle)
    }

    /// Adds a tab's session, whose front end the returned requests stand in for when a
    /// removal asks it to leave its worktree.
    pub(crate) fn add_tab_session(&mut self) -> (SessionId, Receiver<VacateRequest>) {
        let (requests, asked) = flume::unbounded();
        let sid =
            self.add_session_with(|handle| handle.with_vacate_hook(Arc::new(FrontEnd(requests))));
        if let Some(SessionSlot::Active(state)) = self.server.sessions.get_mut(&sid) {
            state.tab = true;
        }
        (sid, asked)
    }

    fn add_session_with(
        &mut self,
        prepare: impl FnOnce(InteractiveHandle) -> InteractiveHandle,
    ) -> SessionId {
        let answers = Arc::new(AnswerBroker::default());
        if self.server.sessions.is_empty() {
            self.answers = pending_answer(&answers);
        }
        let session = SessionRef::from(CaudraSessionId::generate());
        let lease = Arc::new(SessionLease::acquire(&state_dir(), session.id()).unwrap());
        let handle = prepare(InteractiveHandle::for_test(
            state_dir(),
            lease,
            Arc::clone(&self.permissions),
            answers,
        ));
        let state = SessionState {
            goal_changes: Default::default(),
            owner: crate::owner::Owner::sharing(handle),
            mcp: Live::default(),
            shares_mcp: false,
            tab: false,
            native_questions: false,
            published: false,
            private: false,
            stop_fence: None,
            current_mode: LiveMode::default(),
            told_mode: MODE_BUILD,
            in_force: None,
            told_in_force: None,
            plan: None,
            model: Model::from_spec(SELECTED_SPEC).unwrap(),
            thinking: ThinkingConfig::Off,
            fast: false,
            boolean_options: false,
            show_decisions: true,
            updates: ClientUpdates::default(),
            children: Children::default(),
            announced: Vec::new(),
            commands: Vec::new(),
            pending: Arc::new(Mutex::new(Pending::default())),
            outbound: self.server.outbound.session(),
            cwd: PathBuf::new(),
            runtime: Default::default(),
            space: SpaceContext::detached(),
            model_policy: Arc::new(ModelPolicy::default()),
            btw: Btw::default(),
            composing: Composing::default(),
        };
        let sid = state.id();
        self.server
            .sessions
            .insert(sid.clone(), SessionSlot::Active(Box::new(state)));
        sid
    }

    pub(crate) fn active(&self, sid: &SessionId) -> &SessionState {
        match self.server.sessions.get(sid) {
            Some(SessionSlot::Active(state)) => state,
            _ => panic!("session {sid} is not active"),
        }
    }

    pub(crate) fn session(&self) -> &SessionState {
        self.active(&self.sid)
    }

    /// The session's agent events come from the returned sender, and its
    /// pump answers prompts the way a live session does.
    pub(crate) fn pumped(&mut self) -> EnvelopeSender {
        self.pumped_hub().0
    }

    /// [`Self::pumped`], with the hub its events come from, whose boundaries the pump hears.
    pub(crate) fn pumped_hub(&mut self) -> (EnvelopeSender, SessionEvents) {
        let (event_tx, hub, mut events) = SessionEvents::channel(Default::default());
        hub.hear_boundaries(&mut events);
        let mut pump = self.session_mut().event_pump(no_server(), None);
        pump.events = events;
        pump.spawn();
        (event_tx, hub)
    }

    pub(crate) fn session_mut(&mut self) -> &mut SessionState {
        match self.server.sessions.get_mut(&self.sid) {
            Some(SessionSlot::Active(state)) => state,
            _ => panic!("the test session is not active"),
        }
    }

    /// Connects another client, attached to no session, and returns what
    /// reaches it.
    pub(crate) fn connect(&mut self) -> (ConnectionId, Receiver<Frame>) {
        self.connect_within(usize::MAX)
    }

    /// Connects another client, as [`Self::connect`] does, that is cut off
    /// once it falls `budget` bytes behind.
    pub(crate) fn connect_within(&mut self, budget: usize) -> (ConnectionId, Receiver<Frame>) {
        self.connect_limited(budget, usize::MAX)
    }

    /// Connects another client, as [`Self::connect`] does, whose lines take
    /// at most `max_line` bytes, as a browser's do.
    pub(crate) fn connect_taking(&mut self, max_line: usize) -> (ConnectionId, Receiver<Frame>) {
        self.connect_limited(usize::MAX, max_line)
    }

    fn connect_limited(
        &mut self,
        budget: usize,
        max_line: usize,
    ) -> (ConnectionId, Receiver<Frame>) {
        let id = ConnectionId::next();
        let (outbound, frames) = Outbound::connection(id, budget, max_line);
        let connection = Connection {
            outbound,
            client: Some(ClientProfile::default()),
            io: None,
            replaying: None,
            policy: None,
            policy_source: None,
            role: ConnectionRole::Client,
            editors: None,
        };
        self.server.connections.insert(id, connection);
        (id, frames.queue)
    }

    /// What a task the server spawned reports next.
    fn next_report(&self) -> Incoming {
        self.inbox
            .recv_timeout(FRAME_TIMEOUT)
            .expect("a spawned task reports back within FRAME_TIMEOUT")
    }

    /// Hands the server what the next start or close it spawned reported.
    pub(crate) fn settle_next(&mut self) {
        let incoming = self.next_report();
        assert!(self.server.handle_incoming(incoming).is_continue());
    }

    /// Hands the server what reaches it up to the next start it spawned
    /// reporting, past what its running sessions report meanwhile.
    #[cfg(unix)]
    pub(crate) fn settle_start(&mut self) {
        loop {
            let incoming = self.next_report();
            let started = matches!(incoming, Incoming::Started(_));
            assert!(self.server.handle_incoming(incoming).is_continue());
            if started {
                return;
            }
        }
    }

    pub(crate) fn next_message(&self) -> Value {
        self.frames.try_recv().expect("a queued message").message()
    }

    /// The next message, which a task the server spawned may still send.
    pub(crate) fn awaited_message(&self) -> Value {
        self.frames
            .recv_timeout(FRAME_TIMEOUT)
            .expect("a message within FRAME_TIMEOUT")
            .message()
    }
}

/// A stub agent's queue, which the test takes from as the agent would.
pub(crate) struct AgentQueue {
    pub(crate) queue: SessionQueue,
    receiver: QueueReceiver,
}

impl AgentQueue {
    pub(crate) fn detached() -> Self {
        let (sender, receiver) = queue();
        Self {
            queue: SessionQueue::new(sender, Arc::default(), Arc::new(|| None)),
            receiver,
        }
    }

    /// Gives `handle` a queue the test takes from in place of its agent.
    pub(crate) fn attach(handle: &mut InteractiveHandle) -> Self {
        let attached = Self::detached();
        handle.queue = attached.queue.clone();
        attached
    }

    fn waiting(&self, admission: PromptAdmission) -> Vec<QueueItemId> {
        self.queue
            .sender()
            .entries(|id, item, _| {
                matches!(item, QueueItem::Message { .. } if item.admission() == admission)
                    .then_some(id)
            })
            .into_iter()
            .flatten()
            .collect()
    }

    fn take(&self, admission: PromptAdmission) -> Option<(QueueItemId, AgentInput)> {
        let id = *self.waiting(admission).first()?;
        match self.queue.sender().remove_id(id)? {
            QueueItem::Message { input, .. } => Some((id, *input)),
            QueueItem::Compact { .. } => None,
        }
    }

    /// The prompt the agent starts its next turn with, claimed as an idle
    /// agent claims it: a steer no turn took before a queued prompt.
    pub(crate) fn next_prompt(&self) -> Option<AgentInput> {
        self.claim().map(|(_, input)| input)
    }

    fn claim(&self) -> Option<(QueueItemId, AgentInput)> {
        self.receiver
            .claim_idle(0)
            .into_iter()
            .find_map(|(id, item)| match item {
                QueueItem::Message { input, .. } => Some((id, *input)),
                QueueItem::Compact { .. } => None,
            })
    }

    /// Claims the next prompt as [`Self::next_prompt`] does, and tells the
    /// session on `events` that run `run_id` took it, as the agent does.
    pub(crate) fn start_turn(&self, events: &EnvelopeSender, run_id: u64) -> AgentInput {
        let (id, input) = self.claim().expect("a prompt waits for the agent");
        events
            .send(Envelope {
                event: AgentEvent::QueueItemConsumed {
                    id,
                    message_id: input.message_id,
                    text: input.message.clone(),
                    images: input.images.clone(),
                    replaced: false,
                },
                run_id,
                subagent: None,
                task: None,
            })
            .unwrap();
        input
    }

    /// Has the agent take the next prompt as run `run_id`, and hands back
    /// what reached the client of `test` until the session saw the run take
    /// it.
    pub(crate) fn started_turn(
        &self,
        test: &TestServer,
        events: &EnvelopeSender,
        run_id: u64,
    ) -> Vec<Value> {
        self.start_turn(events, run_id);
        events
            .send(Envelope {
                event: AgentEvent::TextDelta {
                    text: TURN_TOOK_PROMPT.into(),
                },
                run_id,
                subagent: None,
                task: None,
            })
            .unwrap();
        let mut seen = Vec::new();
        loop {
            let frame = test.awaited_message();
            if frame["params"]["update"]["content"]["text"] == TURN_TOOK_PROMPT {
                return seen;
            }
            seen.push(frame);
        }
    }

    /// Tells the session on `events` what leaves the queue untaken, as the
    /// agent does.
    pub(crate) fn announce_removals(&self, events: EnvelopeSender) {
        self.queue
            .sender()
            .announce_removals(Arc::new(move |removal: QueueRemoval| {
                let _ = events.send(Envelope {
                    event: AgentEvent::QueueItemRemoved {
                        id: removal.id,
                        message_id: removal.message_id,
                        failure: None,
                    },
                    run_id: HOST_EVENT_RUN_ID,
                    subagent: None,
                    task: None,
                });
            }));
    }

    /// The steer the agent takes in at its next boundary.
    pub(crate) fn next_steer(&self) -> Option<(QueueItemId, AgentInput)> {
        self.take(PromptAdmission::Steer)
    }

    pub(crate) fn prompts(&self) -> usize {
        self.waiting(PromptAdmission::Queue).len()
    }

    pub(crate) fn compactions(&self) -> usize {
        self.queue
            .sender()
            .entries(|_, item, _| matches!(item, QueueItem::Compact { .. }))
            .into_iter()
            .filter(|compact| *compact)
            .count()
    }
}

/// A provider a test only shows or carries, which never runs. A test cannot build a real one,
/// since it never reads the developer's own login.
pub(crate) struct Shown;

impl Provider for Shown {
    fn stream_message<'a>(
        &'a self,
        _: &'a Model,
        _: &'a [Message],
        _: &'a str,
        _: &'a Value,
        _: &'a Sender<ProviderEvent>,
        _: RequestOptions,
        _: Option<&'a CacheKey>,
    ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
        Box::pin(async {
            Err(AgentError::Config {
                message: SHOWN_ONLY.into(),
            })
        })
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

/// The model a remote tab shows, which never runs: the host runs the session.
pub(crate) fn shown() -> Arc<ArcSwap<ModelSlot>> {
    Arc::new(ArcSwap::from_pointee(ModelSlot {
        model: Model::from_spec(SELECTED_SPEC).unwrap(),
        provider: Arc::new(Shown),
        home: None,
    }))
}
