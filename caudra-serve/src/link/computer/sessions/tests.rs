use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::pin::pin;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;

use caudra_agent::computer::servers::MAX_SERVERS;
use caudra_agent::computer::{Access as ToolAccess, TurnEnd, TurnEvent};
use caudra_agent::tools::ToolRegistry;
use caudra_computer::backend::ImageInfo;
use caudra_computer::catalog::USER_LABEL;
use caudra_computer::registry::{CreateRequest, USER_CREATOR};
use caudra_config::ComputersConfig;
use caudra_config::providers::ProvidersFile;
use caudra_link::control::{ComputerBinding, ProcessKind};
use caudra_link::transport::memory_pair;
use caudra_link::{CloseCode, ComputerHub, LinkError, NodeIdentity, Session};
use caudra_storage::StateDir;
use caudra_storage::computer_history::{self, Retention};
use caudra_storage::computers::{ComputerNode, ComputerStore};
use caudra_storage::id::SessionId;
use caudra_storage::sessions::SessionDatabase;
use caudra_storage::usage_ledger::inference::{Amounts, ComputerUsage, Quota};
use flume::{Receiver, Sender};
use serde_json::{Value, from_value, json, to_value};
use tempfile::TempDir;
use tokio::net::UnixListener;
use tokio::task::{JoinHandle, yield_now};
use tokio::time::timeout;

use super::archives::ArchiveAction;
use super::ask::client::AskError;
use super::ask::client::tests::ask;
use super::history::scope;
use super::live::{SessionAction, SessionRefusal, TurnKey, TurnStatus, TurnView};
use super::turn::Refused;
use super::turn::guest::GuestTools;
use super::{ASK_SOCKET, ComputerTarget, serve};
use crate::computers::ComputerService;
use crate::link::computer::{drive, options};
use crate::link::registry::computers::WorkHost;
use crate::link::registry::computers::funding::{Access, Initiation, Selection};
use crate::link::tests::link_hub;
use crate::link::{FundingAction, FundingView, LinkHub, now_ms};
use crate::test_server::private_dir;

const CHILD_ENV: &str = "CAUDRA_TEST_COMPUTER_TURNS";
const TEST: &str = "link::computer::sessions::tests::the_owner_runs_funded_turns_in_a_computer";
const RAN_ONE: &str = "1 passed";
const BUILD: &str = "fixture+revision";
const DIGEST: [u8; 32] = [3; 32];
const IMAGE: &str = "docker.io/library/ubuntu:24.04";
const NAME: &str = "workspace";
const SLUG: &str = "fixture";
const MODEL_ID: &str = "scripted";
const MODEL: &str = "fixture/scripted";
const ACCOUNT: &str = "default";
const WINDOW: u32 = 128 * 1024;
const OUTPUT_CAP: u32 = 256;
const PROMPT: &str = "list the project";
const FOLLOW_UP: &str = "now the tests";
const ANSWER: &str = "done";
const TOKENS: u64 = 15;
const SERVER: &str = "scripted";
const SERVERS: &str =
    "[mcp.scripted]\ncommand = ['/bin/false']\n[mcp.remote]\nurl = 'https://example.com'\n";
const WAIT: Duration = Duration::from_secs(30);
const STREAM: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"done\"}}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5}}\n\n",
    "data: [DONE]\n\n",
);

/// One request the provider received, which it answers when told to.
struct Call {
    body: Value,
    answer: Sender<()>,
}

fn provider() -> Receiver<Call> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    let mut file = ProvidersFile::load().unwrap();
    let definition = json!({
        "protocol": "openai", "base_url": base_url, "api_key": "",
        "models": [{
            "id": MODEL_ID, "context_window": WINDOW, "max_output_tokens": WINDOW,
            "pricing_input": 0.0, "pricing_output": 0.0,
        }],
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
                if calls.send(Call { body, answer }).is_err() || told.recv().is_err() {
                    return;
                }
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{STREAM}",
                    STREAM.len()
                );
            });
        }
    });
    received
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
    async fn new() -> Self {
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
                .accept_computer(&route, here, server, BUILD.into(), via, Some(&computers))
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
            let options = options(&session, &scope, ProcessKind::Headless, BUILD.into()).unwrap();
            let sessions = guest_root.join("sessions");
            drive(session, options, |link| {
                let tools = GuestTools::new(|_| Some(Arc::new(ToolRegistry::new())));
                serve(link, guest_root, sessions, tools, asks)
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

    async fn fund(&self, output_cap: u32) -> FundingView {
        self.allow(output_cap, Initiation::Guest).await
    }

    async fn allow(&self, output_cap: u32, initiation: Initiation) -> FundingView {
        let quota = Quota {
            maximum: Amounts {
                tokens: 100_000_000,
                cost_micros: 1_000,
            },
            attempts: 100,
            concurrent: 4,
        };
        let access = Access {
            initiation,
            retention: Retention::Hub,
            models: vec![Selection {
                model: MODEL.into(),
                account: ACCOUNT.into(),
                output_cap,
            }],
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
        self.start_with(directory, retention, &[]).await
    }

    async fn start_with(
        &self,
        directory: &str,
        retention: Option<Retention>,
        servers: &[&str],
    ) -> Result<TurnKey, SessionRefusal> {
        self.ask(SessionAction::Start {
            target: self.target(),
            directory: directory.into(),
            model: MODEL.into(),
            account: ACCOUNT.into(),
            retention,
            access: ToolAccess::ReadOnly,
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

#[test]
fn the_owner_runs_funded_turns_in_a_computer() {
    if env::var_os(CHILD_ENV).is_none() {
        let root = TempDir::new().unwrap();
        let output = Command::new(env::current_exe().unwrap())
            .args(["--exact", TEST, "--nocapture"])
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
        .block_on(scenario());
}

async fn scenario() {
    let rig = Rig::new().await;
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
    call.answer.send(()).unwrap();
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
    call.answer.send(()).unwrap();
    assert_eq!(rig.finish(turn).await, (answered(), ANSWER.into()));

    let private = rig.start(".", Some(Retention::GuestOnly)).await.unwrap();
    rig.call().await.answer.send(()).unwrap();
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
    call.answer.send(()).unwrap();
    assert_eq!(rig.finish(dropped).await.0, answered());
    rig.delete(dropped.session).await.unwrap();
    rig.resume(dropped.session).await.unwrap();
    let call = rig.call().await;
    assert!(call.body.to_string().contains(PROMPT));
    call.answer.send(()).unwrap();
    assert_eq!(rig.finish(dropped).await.0, answered());
    assert!(matches!(
        rig.read(dropped.session).await,
        Err(SessionRefusal::Unarchived)
    ));

    let (told, ()) = tokio::join!(ask(&rig.socket, None, None, PROMPT), async {
        rig.call().await.answer.send(()).unwrap();
    });
    let (finished, answer, notes) = told.unwrap();
    assert!(finished && answer.starts_with(ANSWER));
    let asked: SessionId = notes.trim().rsplit(' ').next().unwrap().parse().unwrap();
    assert!(rig.authorized(asked));
    let (told, body) = tokio::join!(
        ask(&rig.socket, Some(asked), Some(MODEL), FOLLOW_UP),
        async {
            let call = rig.call().await;
            call.answer.send(()).unwrap();
            call.body.to_string()
        }
    );
    assert!(told.unwrap().0 && body.contains(PROMPT) && body.contains(FOLLOW_UP));
    let refused_ask = async |model, reason: SessionRefusal| {
        let Err(AskError::Refused(message)) = ask(&rig.socket, None, model, PROMPT).await else {
            panic!("{reason}");
        };
        assert_eq!(message, reason.to_string());
    };
    refused_ask(Some(SLUG), SessionRefusal::Unfunded).await;
    rig.allow(OUTPUT_CAP, Initiation::Hub).await;
    refused_ask(None, SessionRefusal::HubOnly).await;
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
    let missing = rig.start_with(".", None, &["missing"]).await.unwrap();
    assert_eq!(rig.finish(missing).await.0, refused(Refused::Servers));
    assert!(!rig.authorized(missing.session));
    for servers in [vec!["not a name"], vec![SERVER; MAX_SERVERS + 1]] {
        assert!(matches!(
            rig.start_with(".", None, &servers).await,
            Err(SessionRefusal::Invalid)
        ));
    }
    let picked = rig.start_with(".", None, &[SERVER]).await.unwrap();
    let call = rig.call().await;
    assert!(call.body.to_string().contains(&format!("{SERVER} (failed")));
    call.answer.send(()).unwrap();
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
    held.answer.send(()).unwrap();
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
