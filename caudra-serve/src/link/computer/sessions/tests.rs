use std::borrow::Cow;
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;

use caudra_agent::computer::servers::MAX_SERVERS;
use caudra_agent::computer::{Access as ToolAccess, Answer, Approval, TurnEnd, TurnEvent};
use caudra_agent::tools::test_support::NamedMock;
use caudra_agent::tools::{
    DescriptionContext, ExecFuture, HeaderFuture, HeaderResult, ParseError, Tool, ToolAudience,
    ToolContext, ToolEffect, ToolInvocation, ToolRegistry,
};
use caudra_computer::backend::ImageInfo;
use caudra_computer::catalog::USER_LABEL;
use caudra_computer::registry::{CreateRequest, USER_CREATOR};
use caudra_config::ComputersConfig;
use caudra_config::limits::Refusal;
use caudra_config::providers::ProvidersFile;
use caudra_link::control::{ComputerBinding, ProcessKind, read_json, write_json};
use caudra_link::transport::memory_pair;
use caudra_link::{CloseCode, ComputerHub, Link, LinkError, NodeIdentity, Session};
use caudra_storage::StateDir;
use caudra_storage::computer_history::{self, Retention};
use caudra_storage::computers::{ComputerNode, ComputerStore};
use caudra_storage::id::SessionId;
use caudra_storage::sessions::SessionDatabase;
use caudra_storage::spaces::{ALL_SPACES, ItemKind, NewSpace, Space};
use caudra_storage::usage_ledger::inference::{Amounts, ComputerUsage, Quota};
use flume::{Receiver, Sender};
use futures_lite::io::AsyncWriteExt;
use serde_json::{Value, from_value, json, to_value};
use tempfile::TempDir;
use test_case::test_case;
use tokio::net::UnixListener;
use tokio::sync::Notify;
use tokio::task::{JoinHandle, yield_now};
use tokio::time::timeout;

use super::archives::ArchiveAction;
use super::ask::client::AskError;
use super::ask::client::tests::ask;
use super::guest::workspace;
use super::history::scope;
use super::live::{OUTDATED, SessionAction, SessionRefusal, TurnKey, TurnStatus, TurnView};
use super::turn::Refused;
use super::turn::guest::GuestTools;
use super::turn::hub::LIMITS_CHANGED;
use super::{ASK_SOCKET, ComputerTarget, MAX_FRAME, Request, denied, serve};
use crate::computers::ComputerService;
use crate::link::computer::{drive, options};
use crate::link::registry::computers::WorkHost;
use crate::link::registry::computers::funding::{Access, Initiation, Selection};
use crate::link::tests::link_hub;
use crate::link::{FundingAction, FundingView, LinkHub, now_ms};
use crate::test_server::private_dir;

const CHILD_ENV: &str = "CAUDRA_TEST_COMPUTER_TURNS";
const RAN_ONE: &str = "1 passed";
const DIGEST: [u8; 32] = [3; 32];
const IMAGE: &str = "docker.io/library/ubuntu:24.04";
const NAME: &str = "workspace";
const SLUG: &str = "fixture";
const MODEL_ID: &str = "scripted";
const MODEL: &str = "fixture/scripted";
const SPARE_MODEL_ID: &str = "spare";
const SPARE_MODEL: &str = "fixture/spare";
const ACCOUNT: &str = "default";
const WINDOW: u32 = 128 * 1024;
const OUTPUT_CAP: u32 = 256;
const PROMPT: &str = "list the project";
const FOLLOW_UP: &str = "now the tests";
const ANSWER: &str = "done";
const TOKENS: u64 = 15;
const SPACE: &str = "Release";
const OTHER_SPACE: &str = "Private";
/// The tools of the computer, which ask first. The second one runs until its turn stops.
const TOOL: &str = "change";
const COMMAND: &str = "serve";
const SERVER: &str = "scripted";
const MISSING_SERVER: &str = "missing";
const SERVERS: &str =
    "[mcp.scripted]\ncommand = ['/bin/false']\n[mcp.remote]\nurl = 'https://example.com'\n";
const WAIT: Duration = Duration::from_secs(30);
const STREAM: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"done\"}}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5}}\n\n",
    "data: [DONE]\n\n",
);

static COMMAND_RUNS: Notify = Notify::const_new();

/// One request the provider received, which it answers with what it is told.
struct Call {
    body: Value,
    answer: Sender<String>,
}

/// An answer that calls [`TOOL`] under `id`.
fn calls(id: &str) -> String {
    calls_tool(TOOL, id)
}

fn calls_tool(name: &str, id: &str) -> String {
    let function = json!({ "name": name, "arguments": "{}" });
    let call = json!({ "index": 0, "id": id, "type": "function", "function": function });
    let choice = |delta, finish| json!({ "index": 0, "delta": delta, "finish_reason": finish });
    let usage = json!({ "prompt_tokens": 10, "completion_tokens": 5 });
    [
        json!({ "choices": [choice(json!({ "tool_calls": [call] }), Value::Null)] }),
        json!({ "choices": [choice(json!({}), json!("tool_calls"))] }),
        json!({ "choices": [], "usage": usage }),
    ]
    .map(|chunk| format!("data: {chunk}\n\n"))
    .concat()
        + "data: [DONE]\n\n"
}

fn provider() -> Receiver<Call> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    let mut file = ProvidersFile::load().unwrap();
    let models = [MODEL_ID, SPARE_MODEL_ID].map(|id| {
        json!({
            "id": id, "context_window": WINDOW, "max_output_tokens": WINDOW,
            "pricing_input": 0.0, "pricing_output": 0.0,
        })
    });
    let definition = json!({
        "protocol": "openai", "base_url": base_url, "api_key": "", "models": models,
    });
    file.upsert(SLUG.to_owned(), from_value(definition).unwrap())
        .unwrap();
    file.save().unwrap();
    let (calls, received) = flume::unbounded();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let calls = calls.clone();
            thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut head = String::new();
                while !head.ends_with("\r\n\r\n") {
                    if reader.read_line(&mut head).unwrap() == 0 {
                        return;
                    }
                }
                head.make_ascii_lowercase();
                let length = head
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:"))
                    .unwrap();
                let mut body = vec![0; length.trim().parse().unwrap()];
                reader.read_exact(&mut body).unwrap();
                let (answer, told) = flume::bounded(1);
                let body = serde_json::from_slice(&body).unwrap();
                if calls.send(Call { body, answer }).is_err() {
                    return;
                }
                let Ok(answer) = told.recv() else {
                    return;
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                    answer.len()
                );
            });
        }
    });
    received
}

struct LongCommand;

impl ToolInvocation for LongCommand {
    fn start_header(&self, _: &Path) -> HeaderFuture {
        HeaderFuture::Ready(HeaderResult::plain(COMMAND.into()))
    }

    fn execute<'a>(self: Box<Self>, ctx: &'a ToolContext) -> ExecFuture<'a> {
        Box::pin(async {
            COMMAND_RUNS.notify_one();
            ctx.cancel.cancelled().await;
            Err(COMMAND.to_owned()).into()
        })
    }
}

impl Tool for LongCommand {
    fn name(&self) -> &str {
        COMMAND
    }

    fn description(&self, _: &DescriptionContext) -> Cow<'_, str> {
        COMMAND.into()
    }

    fn schema(&self) -> Value {
        json!({ "type": "object" })
    }

    fn parse(&self, _: &Value) -> Result<Box<dyn ToolInvocation>, ParseError> {
        Ok(Box::new(Self))
    }
}

fn guest_tools(_: &Path) -> Option<Arc<ToolRegistry>> {
    let registry = ToolRegistry::new();
    let tools: [Arc<dyn Tool>; 2] = [
        Arc::new(NamedMock::new(TOOL, ToolAudience::all())),
        Arc::new(LongCommand),
    ];
    for tool in tools {
        registry
            .register_audited(tool, NamedMock::source(), ToolEffect::Mutating)
            .unwrap();
    }
    Some(Arc::new(registry))
}

/// A guest from before turns had limits, with no session to offer. A turn it cannot read ends its
/// link.
async fn outdated(
    link: Link,
    home: PathBuf,
    _: PathBuf,
    _: Arc<GuestTools>,
    _: UnixListener,
) -> Result<(), LinkError> {
    loop {
        let (_, responder) = link.accept().await?;
        let mut channel = responder.accept().await?;
        let answer = match read_json(&mut channel, MAX_FRAME).await? {
            Request::PrepareWorkspace { directory } => {
                json!(workspace(&home, &directory).is_some())
            }
            Request::History { .. } => Value::Null,
            Request::Servers | Request::Turn { .. } => return Err(denied()),
        };
        write_json(&mut channel, &answer, MAX_FRAME).await?;
        channel.close().await?;
    }
}

/// A guest whose turn ends with the frame `last` once the hub stops it.
async fn stopped(link: Link, last: Value) -> Result<(), LinkError> {
    loop {
        let (_, responder) = link.accept().await?;
        let mut channel = responder.accept().await?;
        let answer = match read_json(&mut channel, MAX_FRAME).await? {
            Request::PrepareWorkspace { .. } => json!(true),
            Request::History { .. } => Value::Null,
            Request::Servers => json!([]),
            Request::Turn { .. } => {
                let cancel = json!({ "type": "cancel" });
                while read_json::<Value>(&mut channel, MAX_FRAME).await? != cancel {}
                last.clone()
            }
        };
        write_json(&mut channel, &answer, MAX_FRAME).await?;
        channel.close().await?;
    }
}

struct Rig {
    hub: Arc<LinkHub>,
    service: Arc<ComputerService>,
    state: StateDir,
    node: ComputerNode,
    binding: ComputerBinding,
    calls: Receiver<Call>,
    guest: JoinHandle<Result<(), LinkError>>,
    socket: PathBuf,
    _home: TempDir,
    guest_home: TempDir,
}

impl Rig {
    /// A computer in which `guest` answers the hub.
    async fn new<G>(
        guest: impl FnOnce(Link, PathBuf, PathBuf, Arc<GuestTools>, UnixListener) -> G + Send + 'static,
    ) -> Self
    where
        G: Future<Output = Result<(), LinkError>> + Send + 'static,
    {
        let (home, guest_home) = (private_dir(), private_dir());
        let root = home.path().canonicalize().unwrap();
        let hub = Arc::new(link_hub(&root));
        hub.inference_recovered.store(true, Ordering::Release);
        let state = StateDir::from_path(root);
        let service = Arc::new(ComputerService::new(
            state.clone(),
            ComputersConfig::default(),
            Default::default(),
            Default::default(),
        ));
        service.fake_backend().unwrap().add_image(
            IMAGE,
            ImageInfo {
                labels: [(USER_LABEL.to_owned(), "ubuntu".into())].into(),
                ..ImageInfo::default()
            },
        );
        let vm = service
            .computers()
            .await
            .unwrap()
            .create(CreateRequest {
                name: NAME.into(),
                image: IMAGE.into(),
                created_by: USER_CREATOR.into(),
                ..CreateRequest::default()
            })
            .await
            .unwrap();
        let here = hub.own_id();
        let boot = vm.lifecycle.boot;
        let node = ComputerStore::open(&state)
            .unwrap()
            .enroll_node(&vm.lifecycle, here, here, DIGEST, now_ms())
            .unwrap();
        hub.reserve_local_computer(&node, boot).unwrap();
        let binding = ComputerBinding {
            hub: here,
            host: here,
            computer: node.computer,
            revision: node.revision,
            boot,
            expires_at: None,
        };
        let (route, invitation) = hub.activate_route(binding.clone()).await.unwrap();
        let (client, server) = memory_pair();
        let serving = Arc::clone(&hub);
        let computers = Arc::clone(&service);
        let via = WorkHost::Local(node.clone());
        tokio::spawn(async move {
            serving
                .accept_computer(&route, here, server, via, Some(&computers))
                .await
        });
        let guest_root = guest_home.path().canonicalize().unwrap();
        let socket = guest_root.join(ASK_SOCKET);
        let asks = UnixListener::bind(&socket).unwrap();
        let scope = binding.clone();
        let guest = tokio::spawn(async move {
            let keys = NodeIdentity::generate().unwrap();
            let pins = ComputerHub::open(&guest_root, here).unwrap();
            let session =
                Session::pair_computer(client, &keys, &invitation.unwrap(), &pins, now_ms())
                    .await
                    .unwrap();
            let options = options(&session, &scope, ProcessKind::Headless).unwrap();
            let sessions = guest_root.join("sessions");
            drive(session, options, |link| {
                guest(
                    link,
                    guest_root,
                    sessions,
                    GuestTools::new(guest_tools),
                    asks,
                )
            })
            .await
        });
        while hub.connected_local_boot(&node).is_none() {
            assert!(!guest.is_finished());
            yield_now().await;
        }
        Self {
            hub,
            service,
            state,
            node,
            binding,
            calls: provider(),
            guest,
            socket,
            _home: home,
            guest_home,
        }
    }

    /// The computer, funded, in a space of its own with `limits`.
    async fn limited(self, limits: Value) -> Self {
        self.fund(OUTPUT_CAP).await;
        self.move_to(SPACE, limits);
        self
    }

    /// Moves the computer to a new space `name` with `limits`.
    fn move_to(&self, name: &str, limits: Value) {
        let space = NewSpace {
            name: name.into(),
            parent: ALL_SPACES,
            limits: from_value(limits).unwrap(),
            default_mode: None,
        };
        let database = SessionDatabase::open_state(&self.state).unwrap();
        let space = database.spaces().create(space, USER_CREATOR).unwrap().id;
        let computer = self.binding.computer.to_string();
        database
            .spaces()
            .set_home(ItemKind::Computer, &computer, space, USER_CREATOR)
            .unwrap();
    }

    fn edit_space(&self, edit: impl FnOnce(&mut Space)) {
        let store = ComputerStore::open(&self.state).unwrap();
        let space = store.space(self.binding.computer).unwrap();
        SessionDatabase::open_state(&self.state)
            .unwrap()
            .spaces()
            .update(space, None, USER_CREATOR, edit)
            .unwrap();
    }

    /// Gives the computer's space `limits` in place of its own.
    fn limit(&self, limits: Value) {
        let limits = from_value(limits).unwrap();
        self.edit_space(|space| space.limits = limits);
    }

    async fn fund(&self, output_cap: u32) -> FundingView {
        self.allow(output_cap, Initiation::Guest, &[MODEL]).await
    }

    async fn allow(&self, output_cap: u32, initiation: Initiation, models: &[&str]) -> FundingView {
        let quota = Quota {
            maximum: Amounts {
                tokens: 100_000_000,
                cost_micros: 1_000,
            },
            attempts: 100,
            concurrent: 4,
        };
        let models = models.iter().map(|model| Selection {
            model: (*model).into(),
            account: ACCOUNT.into(),
            output_cap,
        });
        let access = Access {
            initiation,
            retention: Retention::Hub,
            models: models.collect(),
            daily: quota.clone(),
            parent: quota,
        };
        let review = self
            .hub
            .computer_funding(FundingAction::Inspect {
                host: self.binding.host,
                id: self.binding.computer,
                enrollment: self.binding.revision,
            })
            .await
            .unwrap()
            .review;
        self.hub
            .computer_funding(FundingAction::Set { review, access })
            .await
            .unwrap()
    }

    fn target(&self) -> ComputerTarget {
        ComputerTarget {
            host: self.binding.host,
            id: self.binding.computer,
            enrollment: self.binding.revision,
            boot: self.binding.boot,
        }
    }

    async fn ask(&self, action: SessionAction) -> Result<TurnKey, SessionRefusal> {
        let service = Some(Arc::clone(&self.service));
        self.hub
            .computer_session(service, action)
            .await
            .map(|view| view.turn)
    }

    async fn start(
        &self,
        directory: &str,
        retention: Option<Retention>,
    ) -> Result<TurnKey, SessionRefusal> {
        self.start_with(directory, retention, ToolAccess::ReadOnly, &[])
            .await
    }

    async fn start_with(
        &self,
        directory: &str,
        retention: Option<Retention>,
        access: ToolAccess,
        servers: &[&str],
    ) -> Result<TurnKey, SessionRefusal> {
        self.ask(SessionAction::Start {
            target: self.target(),
            directory: directory.into(),
            model: MODEL.into(),
            account: ACCOUNT.into(),
            retention,
            access,
            servers: servers.iter().map(|name| (*name).to_owned()).collect(),
            prompt: PROMPT.into(),
        })
        .await
    }

    async fn resume(&self, session: SessionId) -> Result<TurnKey, SessionRefusal> {
        self.ask(SessionAction::Continue {
            target: self.target(),
            session,
            model: MODEL.into(),
            account: ACCOUNT.into(),
            access: ToolAccess::ReadOnly,
            servers: Vec::new(),
            prompt: FOLLOW_UP.into(),
        })
        .await
    }

    async fn servers(&self) -> Vec<String> {
        self.hub
            .computer_servers(Some(&self.service), self.target())
            .await
            .unwrap()
    }

    async fn call(&self) -> Call {
        timeout(WAIT, self.calls.recv_async())
            .await
            .unwrap()
            .unwrap()
    }

    async fn watch(
        &self,
        turn: TurnKey,
        started_ms: Option<u64>,
        seen: u64,
        after: usize,
    ) -> TurnView {
        let watch = SessionAction::Watch {
            turn,
            started_ms,
            seen,
            after,
        };
        self.hub.computer_session(None, watch).await.unwrap()
    }

    async fn finish(&self, turn: TurnKey) -> (TurnStatus, String) {
        let (mut after, mut seen) = (0, 0);
        let mut answer = String::new();
        timeout(WAIT, async {
            loop {
                let view = self.watch(turn, None, seen, after).await;
                for event in view.events {
                    if let TurnEvent::Text { text } = event {
                        answer.push_str(&text);
                    }
                }
                (after, seen) = (view.next, view.revision);
                if view.status != TurnStatus::Running {
                    return (view.status, answer);
                }
            }
        })
        .await
        .unwrap()
    }

    /// The call of `turn` that waits for the owner.
    async fn asked(&self, turn: TurnKey) -> String {
        timeout(WAIT, async {
            let mut seen = 0;
            loop {
                let mut view = self.watch(turn, None, seen, 0).await;
                if let Some(ask) = view.asks.pop() {
                    return ask.id;
                }
                seen = view.revision;
            }
        })
        .await
        .unwrap()
    }

    /// Gives `answer` to the call of `turn` that waits for the owner.
    async fn approve(&self, turn: TurnKey, answer: Answer) {
        let approval = Approval {
            id: self.asked(turn).await,
            answer,
        };
        self.ask(SessionAction::Answer { turn, approval })
            .await
            .unwrap();
    }

    /// How many tool calls of `turn` ran.
    async fn ran(&self, turn: TurnKey) -> usize {
        let events = self.watch(turn, None, 0, 0).await.events;
        let ran =
            |event: &&TurnEvent| matches!(event, TurnEvent::ToolFinished { failed: false, .. });
        events.iter().filter(ran).count()
    }

    /// Checks that someone in the computer gets no turn with `model`, because of `reason`.
    async fn refuses_ask(&self, model: Option<&str>, reason: SessionRefusal) {
        let Err(AskError::Refused(message)) = ask(&self.socket, None, model, PROMPT).await else {
            panic!("{reason}");
        };
        assert_eq!(message, reason.to_string());
    }

    async fn list(&self) -> Value {
        let action = ArchiveAction::List {
            host: self.binding.host,
            id: self.binding.computer,
            before: None,
        };
        to_value(self.hub.computer_archive(action).await.unwrap()).unwrap()
    }

    async fn read(&self, session: SessionId) -> Result<Value, SessionRefusal> {
        let action = ArchiveAction::Read {
            host: self.binding.host,
            id: self.binding.computer,
            enrollment: self.binding.revision,
            session,
            after: 0,
        };
        let view = self.hub.computer_archive(action).await?;
        Ok(to_value(view).unwrap())
    }

    async fn delete(&self, session: SessionId) -> Result<(), SessionRefusal> {
        let action = ArchiveAction::Delete {
            host: self.binding.host,
            id: self.binding.computer,
            enrollment: self.binding.revision,
            session,
        };
        self.hub.computer_archive(action).await.map(|_| ())
    }

    fn authorized(&self, session: SessionId) -> bool {
        let db = SessionDatabase::open_state(&self.state).unwrap();
        computer_history::authorized(&db, &scope(&self.binding), session).unwrap()
    }

    fn usage(&self) -> ComputerUsage {
        SessionDatabase::open_state(&self.state)
            .unwrap()
            .computer_usage(0..i64::MAX as u64)
            .unwrap()
            .remove(0)
    }
}

fn answered() -> TurnStatus {
    TurnStatus::Ended {
        end: TurnEnd::EndTurn,
        failure: None,
    }
}

/// Runs `scenario` in a copy of the test that calls this, with a home and configuration of its own.
fn alone(scenario: impl Future<Output = ()>) {
    if env::var_os(CHILD_ENV).is_none() {
        let root = TempDir::new().unwrap();
        let test = thread::current().name().unwrap().to_owned();
        let output = Command::new(env::current_exe().unwrap())
            .args(["--exact", &test, "--nocapture"])
            .env(CHILD_ENV, "1")
            .env("HOME", root.path())
            .env("XDG_CONFIG_HOME", root.path().join("config"))
            .env_remove("CAUDRA_NAMESPACE")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains(RAN_ONE),
            "{stdout}\n{stderr}"
        );
        return;
    }
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(scenario);
}

#[test]
fn the_owner_runs_funded_turns_in_a_computer() {
    alone(funded_turns());
}

async fn funded_turns() {
    let rig = Rig::new(serve).await;
    assert!(matches!(
        rig.start(".", None).await,
        Err(SessionRefusal::Unfunded)
    ));
    rig.fund(OUTPUT_CAP).await;

    let turn = rig.start(".", None).await.unwrap();
    let call = rig.call().await;
    assert_eq!(call.body["max_tokens"], OUTPUT_CAP);
    assert!(call.body.to_string().contains(PROMPT));
    assert!(matches!(
        rig.resume(turn.session).await,
        Err(SessionRefusal::Busy)
    ));
    call.answer.send(STREAM.into()).unwrap();
    assert_eq!(rig.finish(turn).await, (answered(), ANSWER.into()));
    assert!(rig.authorized(turn.session));
    let usage = rig.usage();
    assert_eq!((usage.attempts, usage.active), (1, 0));
    assert_eq!(usage.settled.tokens, TOKENS);
    let archive = rig.read(turn.session).await.unwrap();
    assert_eq!(archive["incomplete"], false);
    let items = archive["items"].to_string();
    assert!(items.contains(PROMPT) && items.contains(ANSWER));

    assert_eq!(rig.resume(turn.session).await.unwrap(), turn);
    let call = rig.call().await;
    let body = call.body.to_string();
    assert!(body.contains(PROMPT) && body.contains(ANSWER) && body.contains(FOLLOW_UP));
    call.answer.send(STREAM.into()).unwrap();
    assert_eq!(rig.finish(turn).await, (answered(), ANSWER.into()));

    let private = rig.start(".", Some(Retention::GuestOnly)).await.unwrap();
    rig.call().await.answer.send(STREAM.into()).unwrap();
    assert_eq!(rig.finish(private).await.0, answered());
    assert!(!rig.authorized(private.session));
    let list = rig.list().await;
    assert_eq!(list["answering"], json!([]));
    assert_eq!(list["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(list["sessions"][0]["session"], json!(turn.session));

    let dropped = rig.start(".", None).await.unwrap();
    let call = rig.call().await;
    assert_eq!(rig.list().await["answering"], json!([dropped.session]));
    assert!(matches!(
        rig.delete(dropped.session).await,
        Err(SessionRefusal::Busy)
    ));
    call.answer.send(STREAM.into()).unwrap();
    assert_eq!(rig.finish(dropped).await.0, answered());
    rig.delete(dropped.session).await.unwrap();
    rig.resume(dropped.session).await.unwrap();
    let call = rig.call().await;
    assert!(call.body.to_string().contains(PROMPT));
    call.answer.send(STREAM.into()).unwrap();
    assert_eq!(rig.finish(dropped).await.0, answered());
    assert!(matches!(
        rig.read(dropped.session).await,
        Err(SessionRefusal::Unarchived)
    ));

    let (told, ()) = tokio::join!(ask(&rig.socket, None, None, PROMPT), async {
        rig.call().await.answer.send(STREAM.into()).unwrap();
    });
    let (finished, answer, notes) = told.unwrap();
    assert!(finished && answer.starts_with(ANSWER));
    let asked: SessionId = notes.trim().rsplit(' ').next().unwrap().parse().unwrap();
    assert!(rig.authorized(asked));
    let (told, body) = tokio::join!(
        ask(&rig.socket, Some(asked), Some(MODEL), FOLLOW_UP),
        async {
            let call = rig.call().await;
            call.answer.send(STREAM.into()).unwrap();
            call.body.to_string()
        }
    );
    assert!(told.unwrap().0 && body.contains(PROMPT) && body.contains(FOLLOW_UP));
    rig.refuses_ask(Some(SLUG), SessionRefusal::Unfunded).await;
    rig.allow(OUTPUT_CAP, Initiation::Hub, &[MODEL]).await;
    rig.refuses_ask(None, SessionRefusal::HubOnly).await;
    rig.fund(OUTPUT_CAP).await;
    let left = {
        let mut leaving = pin!(ask(&rig.socket, Some(asked), None, FOLLOW_UP));
        tokio::select! {
            told = &mut leaving => panic!("{:?}", told.map(|told| told.0)),
            call = rig.call() => call,
        }
    };
    let turn_left = TurnKey {
        host: rig.binding.host,
        id: rig.binding.computer,
        session: asked,
    };
    let stopped = TurnStatus::Ended {
        end: TurnEnd::Cancelled,
        failure: None,
    };
    assert_eq!(rig.finish(turn_left).await.0, stopped);
    drop(left);

    let absent = rig.start("absent", None).await.unwrap();
    let refused = |reason| TurnStatus::Refused { reason };
    assert_eq!(rig.finish(absent).await.0, refused(Refused::Workspace));
    assert!(!rig.authorized(absent.session));

    assert!(rig.servers().await.is_empty());
    let config = rig.guest_home.path().join(".config/caudra");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("mcp.toml"), SERVERS).unwrap();
    assert_eq!(rig.servers().await, [SERVER]);
    let access = ToolAccess::ReadOnly;
    let missing = rig.start_with(".", None, access, &[MISSING_SERVER]).await;
    let missing = missing.unwrap();
    assert_eq!(rig.finish(missing).await.0, refused(Refused::Servers));
    assert!(!rig.authorized(missing.session));
    for servers in [vec!["not a name"], vec![SERVER; MAX_SERVERS + 1]] {
        assert!(matches!(
            rig.start_with(".", None, access, &servers).await,
            Err(SessionRefusal::Invalid)
        ));
    }
    let picked = rig.start_with(".", None, access, &[SERVER]).await.unwrap();
    let call = rig.call().await;
    assert!(call.body.to_string().contains(&format!("{SERVER} (failed")));
    call.answer.send(STREAM.into()).unwrap();
    assert_eq!(rig.finish(picked).await.0, answered());
    rig.delete(picked.session).await.unwrap();

    let unknown = rig.resume(SessionId::generate()).await.unwrap();
    assert_eq!(rig.finish(unknown).await.0, refused(Refused::Mismatch));

    let before = rig.watch(turn, None, 0, 0).await;
    rig.resume(turn.session).await.unwrap();
    let held = rig.call().await;
    let watched = rig.watch(turn, Some(before.started_ms), u64::MAX, before.next);
    let later = timeout(WAIT, watched).await.unwrap();
    assert!(later.started_ms > before.started_ms);
    assert_eq!(later.status, TurnStatus::Running);
    rig.ask(SessionAction::Cancel { turn }).await.unwrap();
    let cancelled = TurnStatus::Ended {
        end: TurnEnd::Cancelled,
        failure: None,
    };
    assert_eq!(rig.finish(turn).await.0, cancelled);
    drop(held);

    rig.resume(turn.session).await.unwrap();
    let held = rig.call().await;
    rig.fund(OUTPUT_CAP * 2).await;
    assert_eq!(rig.finish(turn).await.0, TurnStatus::FundingChanged);
    drop(held);

    let settled = rig.usage().settled.tokens;
    rig.resume(turn.session).await.unwrap();
    let held = rig.call().await;
    rig.guest.abort();
    assert_eq!(rig.finish(turn).await.0, TurnStatus::Interrupted);
    held.answer.send(STREAM.into()).unwrap();
    timeout(WAIT, async {
        while rig.usage().active > 0 {
            yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(rig.usage().settled.tokens, settled + TOKENS);

    while rig.hub.connected_local_boot(&rig.node).is_some() {
        yield_now().await;
    }
    assert!(matches!(
        rig.resume(turn.session).await,
        Err(SessionRefusal::Link(LinkError::Closed(
            CloseCode::PolicyDenied
        )))
    ));
    assert!(rig.calls.try_recv().is_err());

    let archive = rig.read(turn.session).await.unwrap();
    assert_eq!(archive["incomplete"], true);
    assert!(archive["items"].to_string().contains(FOLLOW_UP));
    rig.delete(turn.session).await.unwrap();
    rig.delete(asked).await.unwrap();
    assert_eq!(rig.list().await["sessions"], json!([]));
}

#[test_case(json!({ "except": ["computer"] }); "blocked")]
#[test_case(json!({ "only": ["shell"] }); "left_out_of_the_allowed")]
fn a_space_that_blocks_computers_runs_no_turn_in_them(tools: Value) {
    alone(async {
        let rig = Rig::new(serve).await.limited(json!({})).await;
        let turn = rig.start(".", None).await.unwrap();
        rig.call().await.answer.send(STREAM.into()).unwrap();
        assert_eq!(rig.finish(turn).await.0, answered());

        rig.limit(json!({ "tools": tools }));

        assert!(matches!(
            rig.start(".", None).await,
            Err(SessionRefusal::Space(_))
        ));
        let refusal = rig.resume(turn.session).await.unwrap_err();
        assert!(matches!(refusal, SessionRefusal::Space(_)));
        rig.refuses_ask(None, refusal).await;
        assert!(rig.calls.try_recv().is_err());
    });
}

#[test]
fn a_turn_stops_once_its_space_blocks_computers() {
    alone(async {
        let rig = Rig::new(serve).await.limited(json!({})).await;
        let turn = rig.start(".", None).await.unwrap();
        let _held = rig.call().await;

        rig.limit(json!({ "tools": { "except": ["computer"] } }));

        let (status, _) = rig.finish(turn).await;
        let refusal = rig.resume(turn.session).await.unwrap_err();
        assert_eq!(status, TurnStatus::failed(refusal.to_string()));
    });
}

#[test_case(false; "that_waits_for_a_slow_reply")]
#[test_case(true; "that_runs_a_long_command")]
fn a_pause_ends_a_followed_guest_turn_with_its_reason(in_command: bool) {
    alone(async move {
        let rig = Rig::new(serve).await.limited(json!({})).await;
        let turn = rig.start_with(".", None, ToolAccess::Ask, &[]).await;
        let turn = turn.unwrap();
        let held = rig.call().await;
        if in_command {
            held.answer.send(calls_tool(COMMAND, "only")).unwrap();
            rig.approve(turn, Answer::Allow).await;
            timeout(WAIT, COMMAND_RUNS.notified()).await.unwrap();
        }

        rig.edit_space(|space| space.paused = true);

        let paused = format!("The space \"{SPACE}\" is paused");
        let (status, _) = rig.finish(turn).await;
        assert_eq!(status, TurnStatus::failed(paused.clone()));
        let refusal = rig.resume(turn.session).await.unwrap_err();
        assert_eq!(refusal.to_string(), paused);

        rig.edit_space(|space| space.paused = false);
        rig.resume(turn.session).await.unwrap();
        let next = rig.call().await;
        assert!(next.body.to_string().contains(FOLLOW_UP));
        next.answer.send(STREAM.into()).unwrap();
        assert_eq!(rig.finish(turn).await, (answered(), ANSWER.into()));
        assert!(rig.calls.try_recv().is_err());
    });
}

#[test]
fn a_picked_server_the_space_blocks_is_left_out() {
    alone(async {
        let limits = json!({ "mcp_servers": { "except": [MISSING_SERVER] } });
        let rig = Rig::new(serve).await.limited(limits).await;
        let access = ToolAccess::ReadOnly;
        let turn = rig.start_with(".", None, access, &[MISSING_SERVER]).await;
        rig.call().await.answer.send(STREAM.into()).unwrap();
        assert_eq!(rig.finish(turn.unwrap()).await.0, answered());
    });
}

#[test]
fn tightening_stops_next_guest_tool() {
    alone(async {
        let blocking = |servers: &[&str]| json!({ "mcp_servers": { "except": servers } });
        let rig = Rig::new(serve).await.limited(blocking(&[SERVER])).await;
        let turn = rig.start_with(".", None, ToolAccess::Ask, &[]).await;
        let turn = turn.unwrap();
        rig.call().await.answer.send(calls("first")).unwrap();
        rig.approve(turn, Answer::AllowTurn).await;
        let next = rig.call().await;

        rig.limit(blocking(&[SERVER, MISSING_SERVER]));
        next.answer.send(calls("second")).unwrap();

        let stopped = TurnStatus::failed(LIMITS_CHANGED.into());
        assert_eq!(rig.finish(turn).await.0, stopped);
        assert_eq!(rig.ran(turn).await, 1);
    });
}

#[test]
fn a_call_allowed_after_tightening_does_not_run() {
    alone(async {
        let rig = Rig::new(serve).await.limited(json!({})).await;
        let turn = rig.start_with(".", None, ToolAccess::Ask, &[]).await;
        let turn = turn.unwrap();
        rig.call().await.answer.send(calls("only")).unwrap();
        let approval = Approval {
            id: rig.asked(turn).await,
            answer: Answer::Allow,
        };

        rig.limit(json!({ "mcp_servers": { "except": [SERVER] } }));
        let _ = rig.ask(SessionAction::Answer { turn, approval }).await;

        let stopped = TurnStatus::failed(LIMITS_CHANGED.into());
        assert_eq!(rig.finish(turn).await.0, stopped);
        assert_eq!(rig.ran(turn).await, 0);
    });
}

/// The turn hears of the limits and whose they are, but not of the computer's own General.
#[test]
fn a_turn_goes_on_while_its_space_is_renamed() {
    alone(async {
        let limits = json!({ "mcp_servers": { "except": [SERVER] } });
        let rig = Rig::new(serve).await.limited(limits).await;
        let turn = rig.start_with(".", None, ToolAccess::Ask, &[]).await;
        let turn = turn.unwrap();
        let first = rig.call().await;
        let told = first.body.to_string();
        assert!(
            told.contains(&format!("The space \\\"{SPACE}\\\"")),
            "{told}"
        );
        assert!(!told.contains("You work in the space"), "{told}");
        first.answer.send(calls("only")).unwrap();
        rig.asked(turn).await;

        rig.edit_space(|space| space.name = OTHER_SPACE.into());
        rig.approve(turn, Answer::Allow).await;

        rig.call().await.answer.send(STREAM.into()).unwrap();
        assert_eq!(rig.finish(turn).await, (answered(), ANSWER.into()));
        assert_eq!(rig.ran(turn).await, 1);
    });
}

#[test]
fn a_turn_stops_once_its_computer_moves_to_a_space_with_other_limits() {
    alone(async {
        let rig = Rig::new(serve).await.limited(json!({})).await;
        let turn = rig.start(".", None).await.unwrap();
        let _held = rig.call().await;

        rig.move_to(
            OTHER_SPACE,
            json!({ "mcp_servers": { "except": [SERVER] } }),
        );

        let stopped = TurnStatus::failed(LIMITS_CHANGED.into());
        assert_eq!(rig.finish(turn).await.0, stopped);
    });
}

#[test_case(json!({ "type": "finished", "end": TurnEnd::EndTurn, "dropped": 0 }), answered(), true; "finished")]
#[test_case(json!({ "type": "refused", "reason": Refused::Workspace }), TurnStatus::Refused { reason: Refused::Workspace }, false; "refused")]
fn a_turn_says_how_it_ended_whatever_changed_meanwhile(
    last: Value,
    status: TurnStatus,
    kept: bool,
) {
    alone(async {
        let rig = Rig::new(|link, _, _, _, _| stopped(link, last)).await;
        let rig = rig.limited(json!({})).await;
        let turn = rig.start(".", None).await.unwrap();

        rig.limit(json!({ "mcp_servers": { "except": [SERVER] } }));

        assert_eq!(rig.finish(turn).await.0, status);
        assert_eq!(rig.authorized(turn.session), kept);
    });
}

#[test_case(json!({ "models": { "chat": { "except": [MODEL] } } }); "model")]
#[test_case(json!({ "provider_accounts": { "except": [format!("{SLUG}:{ACCOUNT}")] } }); "account")]
fn a_space_that_blocks_what_would_answer_says_so_before_the_turn(limits: Value) {
    alone(async {
        let rig = Rig::new(serve).await.limited(limits).await;
        let refusal = rig.start(".", None).await.unwrap_err();
        assert!(matches!(refusal, SessionRefusal::Space(_)));
        assert!(refusal.to_string().contains(SPACE), "{refusal}");
        rig.refuses_ask(None, refusal).await;
        assert!(rig.calls.try_recv().is_err());
    });
}

#[test]
fn a_budget_spent_during_a_turn_stops_it_and_the_next_one() {
    alone(async {
        let limits = json!({ "budget": { "tokens": TOKENS, "per": "month" } });
        let rig = Rig::new(serve).await.limited(limits).await;
        let turn = rig.start_with(".", None, ToolAccess::Ask, &[]).await;
        let turn = turn.unwrap();
        rig.call().await.answer.send(calls("only")).unwrap();
        rig.approve(turn, Answer::Allow).await;

        let (status, _) = rig.finish(turn).await;
        let refusal = rig.resume(turn.session).await.unwrap_err();
        let SessionRefusal::Space(Refusal::Spent { .. }) = refusal else {
            panic!("{refusal}");
        };
        assert_eq!(status, TurnStatus::failed(refusal.to_string()));
        assert!(rig.calls.try_recv().is_err());
    });
}

#[test]
fn someone_in_a_computer_gets_the_first_funded_model_its_space_allows() {
    alone(async {
        let limits = json!({ "models": { "chat": { "except": [MODEL] } } });
        let rig = Rig::new(serve).await.limited(limits).await;
        let models = [MODEL, SPARE_MODEL];
        rig.allow(OUTPUT_CAP, Initiation::Guest, &models).await;

        let (told, body) = tokio::join!(ask(&rig.socket, None, None, PROMPT), async {
            let call = rig.call().await;
            call.answer.send(STREAM.into()).unwrap();
            call.body
        });

        assert!(told.unwrap().0);
        assert_eq!(body["model"], SPARE_MODEL_ID);
    });
}

#[test]
fn someone_in_a_computer_hears_what_its_space_blocks_past_a_model_that_is_gone() {
    alone(async {
        let limits = json!({ "models": { "chat": { "except": [MODEL] } } });
        let rig = Rig::new(serve).await.limited(limits).await;
        let models = [SPARE_MODEL, MODEL];
        rig.allow(OUTPUT_CAP, Initiation::Guest, &models).await;
        let mut file = ProvidersFile::load().unwrap();
        let mut provider = file.get(SLUG).unwrap().clone();
        provider.models.retain(|model| model.id == MODEL_ID);
        file.upsert(SLUG.to_owned(), provider).unwrap();
        file.save().unwrap();

        rig.refuses_ask(Some(SPARE_MODEL), SessionRefusal::Unfunded)
            .await;
        let refusal = rig.start(".", None).await.unwrap_err();
        assert!(matches!(refusal, SessionRefusal::Space(_)));
        rig.refuses_ask(None, refusal).await;
    });
}

#[test]
fn a_computer_too_old_for_limits_says_so() {
    alone(async {
        let limits = json!({ "mcp_servers": { "except": [SERVER] } });
        let rig = Rig::new(outdated).await.limited(limits).await;
        let turn = rig.start(".", None).await.unwrap();
        let refused = TurnStatus::failed(OUTDATED.into());
        assert_eq!(rig.finish(turn).await.0, refused);
        assert!(!rig.authorized(turn.session));
    });
}
