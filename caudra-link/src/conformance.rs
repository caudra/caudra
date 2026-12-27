use bytes::{Bytes, BytesMut};
use caudra_storage::private_file::PrivateFileError;
use caudra_storage::thinking::{ReasoningOption, ReasoningOptions};
use caudra_terminal_host::status::{
    PaneMode, RequestDelay, SessionStall, StallCause, StalledSubagent,
};
use futures::{
    Future, FutureExt, Sink, SinkExt, Stream, StreamExt,
    channel::oneshot,
    future::{BoxFuture, Either, join, poll_fn, select},
    io::{AsyncReadExt, AsyncWriteExt},
    task::AtomicWaker,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    pin::Pin,
    sync::{
        Arc, Barrier, Mutex,
        atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering},
    },
    task::{Context, Poll, Waker, ready},
    thread,
    time::{Duration, Instant},
};
#[cfg(unix)]
use std::{fs::Permissions, os::unix::fs::PermissionsExt};
use tempfile::{Builder, TempDir};
use test_case::test_case;
use tokio::{net::TcpListener, task::JoinHandle, time::timeout};
use tokio_tungstenite::accept_async_with_config;
use tokio_util::codec::Decoder;
use url::Url;

use crate::{
    Acceptor, AddressKind, Channel, ChannelKind, CloseCode, HubAddress, HubAuthenticator, HubPin,
    HubTrust, Invitation, Link, LinkError, LinkOptions, MAX_HANDSHAKE, MAX_PLAINTEXT, MAX_RECORD,
    NodeIdentity, OpenHeader, PIPE_CAPACITY, PublicIdentity, Result, Session, TrustState,
    WIRE_VERSION,
    clock::{Clock, SystemClock},
    control::{
        Counter, HUB_ENDPOINT_VERSION, HUB_MCP_URL_MARK_CHARS, HUB_MCP_VERSION,
        HUB_PROVIDER_VERSION, Heartbeat, Hello, Holder, HubEndpoint, HubMcpAuth, HubMcpServer,
        HubModel, HubModelFields, HubProvider, HubProviderAccount, HubProviderAccountKind,
        HubVariable, HubVariableKind, Inventory, InventorySession, LIVENESS_TIMEOUT,
        LOCAL_CONTROL_SERVICE, LeaseGrant, LeaseOutcome, LeaseResource, LeasedSecret,
        MAX_CONTROL_MESSAGE, MAX_HUB_DEFAULT_MODEL_CHARS, MAX_HUB_EFFORT_VALUE_CHARS,
        MAX_HUB_EFFORT_VALUES, MAX_HUB_MCP_HEADERS, MAX_HUB_MCP_SIGN_IN_CHARS,
        MAX_HUB_MCP_TIMEOUT_MS, MAX_HUB_MODEL_ID_CHARS, MAX_HUB_MODEL_TOKENS,
        MAX_HUB_PROVIDER_MODELS, MAX_HUB_PROVIDER_SLUG_CHARS, MAX_HUB_PROVIDER_URL_CHARS,
        MAX_HUB_PURPOSE_MODELS, MAX_HUB_REASONING_OPTIONS, MAX_INVENTORY_ENTRIES, MAX_LABEL_CHARS,
        Message, MessageQueue, ModelClass, MoveOutcome, MoveWhen, NodeLabel, PING_INTERVAL, Policy,
        ProcessKind, QuotaWindowReading, REFUSED_BASE_URL, REFUSED_DEFAULT_MODEL,
        REFUSED_DEFINITION, REFUSED_DUPLICATE_NAME, REFUSED_ENDPOINT_NAME, REFUSED_MCP_NAME,
        REFUSED_MODEL_FIELDS, REFUSED_MODELS, REFUSED_NAME_TAKEN, REFUSED_PROTOCOL,
        REFUSED_PURPOSES, REFUSED_SLUG, REFUSED_TAKEN, REFUSED_VERSION, RefusedEndpoint,
        RefusedMcpServer, RefusedProvider, RefusedVariable, StatusActivity, StatusShell,
        StatusSubagent, header_value_takes, read_json, write_json,
    },
    handshake::{CLOSE_DEADLINE, HANDSHAKE_DEADLINE},
    identity::{Encoded, Locator, random_id},
    invitation::Invitations,
    testing::{awaiting_close_advisory, on_awaiting_close_advisory},
    todos::{TodoState, TodoSummary},
    transport::{Frames, RecordCodec, WebSocketTransport, memory_pair},
};

const DEADLINE: Duration = Duration::from_secs(30);
const NOW_MS: u64 = 1_800_000_000_000;
const PAYLOAD: &[u8] = b"ordered link payload";
const CONTROLLER: &str = "browser-device";
const REQUEST: &str = "request";
const APP_VERSION: &str = "test";
const TEST_ADDRESS: &str = "https://localhost/link";
const NATIVE_PROTOCOL: u32 = 7;
const REKEY_TEST_BYTES: u64 = (MAX_PLAINTEXT * 2) as u64;
const GOOD: u8 = 0;
const TAMPER: u8 = 1;
const REPLAY: u8 = 2;
const OVERSIZED: u8 = 3;
const EMPTY: u8 = 4;
#[cfg(unix)]
const DIRECTORY_MODE: u32 = 0o700;
const KEPT_HUB: &str = "kept-hub";
const REMOVED_HUB: &str = "removed-hub";
const CONCURRENT_WRITES: usize = 32;
const UNAVAILABLE: &str = "Caudra processes cannot link to this server.";
const GROUP_WRITABLE_MODE: u32 = 0o775;
const STATE_PARENT: &str = "/home/user/.local/state";
const PRE_PID_WIRE_VERSION: u16 = 2;
const PRE_CHANGED_WIRE_VERSION: u16 = 3;
/// The yamux frame header that ends a session normally: GoAway, code 0.
const NORMAL_GO_AWAY: &[u8] = &[0, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
const PRE_MAIL_WIRE_VERSION: u16 = 4;
const PRE_LOCAL_CONTROL_WIRE_VERSION: u16 = 5;
const PRE_MANAGEMENT_WIRE_VERSION: u16 = 7;
const PRE_LENT_VARIABLES_WIRE_VERSION: u16 = 8;
const PRE_NODE_ID_WIRE_VERSION: u16 = 9;
const PRE_PROVIDER_ACCOUNTS_WIRE_VERSION: u16 = 10;
const PRE_PROVIDER_ORIGIN_WIRE_VERSION: u16 = 11;
const MANAGEMENT_FIELD: &str = "management";
const UNKNOWN_CHANNEL_KIND: &str = "unknown-kind";
const REFUSED_RESPONSE: &str = "refused";
const PROTOCOL_ERROR: &str = "protocol_error";
const POLICY_DENIED: &str = "policy_denied";
const LABEL_FIELD: &str = "label";
const MISSING_FEATURE: &str = "missing";
const PROJECT_ID_BYTES: usize = 64;
const MANY_PROJECTS: usize = 1_000;
const PROCESS_ID: u32 = 3141;
const PID_FIELD: &str = "pid";
const COMPUTERS_FIELD: &str = "computers";
const POLICY_FIELD: &str = "policy";
const LINK_DISABLED_REASON: &str = "linking turned off in the TUI";
const LINK_DISABLED_WIRE: &str = "\"link_disabled\"";
const WS_POLICY_CLOSE: u16 = 1008;
const SAVED_SESSION: &str = "session";
const TITLE_FIELD: &str = "title";
const PROMPT_FIELD: &str = "prompt";
const INVENTORY_TITLE: &str = "Fix the flaky test";
const INVENTORY_PROMPT: &str = "why does the test fail";
const SPACE_FIELD: &str = "space";
const SPACE: &str = "spc_01jcq8z5mne0ct6rtbk6xwqz3v";
const HOLDER_EPOCH: Counter = Counter(42);
const IDLE_STATE: &str = "idle";
const LEASED_PROVIDER: &str = "anthropic";
const LEASED_PROVIDER_ACCOUNT: &str = "work";
const LEASED_ORIGIN: &str = "0f3a";
const ORIGIN_FIELD: &str = "origin";
const LEASED_ACCESS: &str = "sk-ant-oat-leased-canary";
const LEASED_KEY: &str = "sk-leased-key-canary";
const LEASED_WINDOW: &str = "5h";
const LEASED_USED_PERCENT: f32 = 42.0;
const DEFINED_PROVIDER: &str = "ninfer";
const DEFINED_PROTOCOL: &str = "openai";
const DEFINED_BASE_URL: &str = "https://ninfer.example.com/v1";
const DEFINED_MODEL: &str = "ninfer-large";
const DEFINED_DEFAULT_MODEL: &str = "ninfer/ninfer-large";
const DEFINED_EFFORTS: [&str; 4] = ["none", "low", "medium", "xhigh"];
const DEFINED_WINDOW: u32 = 262_144;
const DEFINED_OUTPUT: u32 = 32_768;
const DEFINED_PRICE: f64 = 0.25;
const FAST_PURPOSE: &str = "fast";
const BEST_PURPOSE: &str = "best";
const CHAT_PURPOSE: &str = "chat";
const UNKNOWN_PROVIDER_FIELD: &str = "api_key_env";
/// The shape of a hub provider before it carried model facts.
const FIRST_PROVIDER_SHAPE: u32 = 1;
const LENT_ENDPOINT: &str = "tunnel";
const LENT_MCP: &str = "issues";
const LENT_MCP_URL: &str = "https://mcp.example.com/mcp";
const LENT_URL_MARK: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const LENT_MCP_TIMEOUT_MS: u64 = 30_000;
const UNKNOWN_MCP_FIELD: &str = "scopes";
const LEASED_HEADER: &str = "X-Api-Key";
const LENT_SIGN_IN: &str = "sgn_01jcz6vq8hf3t9xw2y5kbn4m7a";
const LENT_VARIABLE_ID: &str = "env_01jcz6vq8hf3t9xw2y5kbn4m7a";
const LENT_VARIABLE_NAME: &str = "DEPLOY_TOKEN";
const LENT_VARIABLE_LABEL: &str = "staging";
const LENT_PROTOCOL: &str = "openai";
/// Well inside the close deadline, which the manual clock never reaches.
const BEFORE_THE_CLOSE_DEADLINE: Duration = HANDSHAKE_DEADLINE.checked_div(2).unwrap();
const ENDED_UNADVISED: &str = "an unadvised end must wait for the close advisory";
const NEVER_WOKEN: &str = "a read awaiting a close advisory outlived its link";
const ENDED_BEFORE_THE_CLOSE_DEADLINE: &str = "a link ended before its transport closed";
const OUTLIVED_THE_CLOSE_DEADLINE: &str = "a link outlived its close deadline";
const NO_CLOSE_DEADLINE: &str = "a closing link set no close deadline";
const PARKED_AFTER_THE_CLOSE: &str = "a parked channel slept through its link's close";

#[derive(Deserialize)]
struct LegacyHubPin {
    url: String,
    #[serde(flatten)]
    identity: PublicIdentity,
}

#[derive(Deserialize)]
struct LegacyHubRegistry {
    version: u32,
    hubs: Vec<LegacyHubPin>,
}

fn private_tempdir() -> io::Result<TempDir> {
    let builder = &mut Builder::new();
    #[cfg(unix)]
    builder.permissions(Permissions::from_mode(DIRECTORY_MODE));
    builder.tempdir()
}

#[test]
fn link_disabled_has_a_stable_wire_code_and_browser_reason() {
    let code = CloseCode::LinkDisabled;
    assert_eq!(serde_json::to_string(&code).unwrap(), LINK_DISABLED_WIRE);
    assert_eq!(
        serde_json::from_str::<CloseCode>(LINK_DISABLED_WIRE).unwrap(),
        code
    );
    assert_eq!(code.websocket_code(), WS_POLICY_CLOSE);
    assert_eq!(code.websocket_reason(), LINK_DISABLED_REASON);
}

#[tokio::test]
async fn link_disabled_channel_close_reaches_the_other_peer() {
    timeout(DEADLINE, async {
        let fixture = Fixture::new();
        let (node, hub) = fixture.pair(&TransportCase::Memory).await.unwrap();
        let running = running(node, hub).await;
        let (node, mut hub) = channel_pair(&running.node, &running.hub).await;

        node.abort(CloseCode::LinkDisabled).unwrap();

        let error = hub.read(&mut [0; 1]).await.unwrap_err();
        assert_eq!(
            error
                .get_ref()
                .unwrap()
                .downcast_ref::<LinkError>()
                .unwrap()
                .close_code(),
            CloseCode::LinkDisabled
        );
    })
    .await
    .unwrap();
}

#[derive(Clone)]
enum TransportCase {
    Memory,
    #[cfg(unix)]
    Unix,
    WebSocket,
}

impl TransportCase {
    async fn pair(&self) -> Result<(Frames, Frames)> {
        match self {
            Self::Memory => Ok(memory_pair()),
            #[cfg(unix)]
            Self::Unix => {
                use crate::transport::{Transport, UnixTransport};
                use tokio::net::UnixListener;
                let directory = private_tempdir()?;
                let path = directory.path().join("link.sock");
                let listener = UnixListener::bind(&path)?;
                let adapter = UnixTransport {
                    verify_uid: |_| Ok(()),
                };
                let (node, hub) = futures::try_join!(adapter.dial(&path), async {
                    let (stream, _) = listener.accept().await?;
                    adapter.accept(stream).await
                })?;
                Ok((node, hub))
            }
            Self::WebSocket => {
                let listener = TcpListener::bind("127.0.0.1:0").await?;
                let address = Url::parse(&format!("ws://{}/link", listener.local_addr()?)).unwrap();
                futures::try_join!(WebSocketTransport.dial(&address), async {
                    let (stream, _) = listener.accept().await?;
                    let socket =
                        accept_async_with_config(stream, Some(WebSocketTransport::config()))
                            .await
                            .map_err(std::io::Error::other)?;
                    WebSocketTransport.from_socket(socket)
                })
            }
        }
    }
}

#[derive(Default)]
struct Authority {
    invitations: Mutex<Invitations>,
    nodes: Mutex<Vec<PublicIdentity>>,
    revoked: AtomicBool,
    removed: AtomicBool,
    fail_persistence: AtomicBool,
}

impl HubAuthenticator for Arc<Authority> {
    fn invitation<'a>(&'a self, locator: &'a Locator) -> BoxFuture<'a, Result<[u8; 32]>> {
        Box::pin(async move {
            self.invitations
                .lock()
                .unwrap()
                .lookup(locator, Instant::now())
        })
    }

    fn commit_pair<'a>(
        &'a self,
        locator: &'a Locator,
        peer: &'a PublicIdentity,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.invitations
                .lock()
                .unwrap()
                .redeem(locator, Instant::now(), |_| {
                    if self.fail_persistence.load(Ordering::Acquire) {
                        return Err(LinkError::Authentication);
                    }
                    self.nodes.lock().unwrap().push(peer.clone());
                    self.removed.store(false, Ordering::Release);
                    Ok(())
                })
        })
    }

    fn authorize<'a>(&'a self, peer: &'a PublicIdentity) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            if self.revoked.load(Ordering::Acquire) {
                return Err(LinkError::Closed(CloseCode::Revoked));
            }
            if self.removed.load(Ordering::Acquire) {
                return Err(LinkError::Closed(CloseCode::Removed));
            }
            if self.nodes.lock().unwrap().contains(peer) {
                Ok(())
            } else {
                Err(LinkError::Authentication)
            }
        })
    }
}

struct Fixture {
    node: NodeIdentity,
    acceptor: Acceptor<Arc<Authority>>,
    invitation: Invitation,
    trust: HubTrust,
    authority: Arc<Authority>,
    _directory: TempDir,
}

impl Fixture {
    fn new() -> Self {
        let node = NodeIdentity::generate().unwrap();
        let hub = NodeIdentity::generate().unwrap();
        let invitation = Invitation::generate(
            Url::parse(TEST_ADDRESS).unwrap(),
            hub.public().fingerprint(),
        )
        .unwrap();
        let authority = Arc::new(Authority::default());
        authority
            .invitations
            .lock()
            .unwrap()
            .insert(&invitation, Instant::now())
            .unwrap();
        let directory = private_tempdir().unwrap();
        let trust = HubTrust::open(directory.path()).unwrap();
        Self {
            node,
            acceptor: Acceptor::new(hub, authority.clone()),
            invitation,
            trust,
            authority,
            _directory: directory,
        }
    }

    async fn pair_frames(&self, frames: (Frames, Frames)) -> Result<(Session, Session)> {
        futures::try_join!(
            Session::pair(frames.0, &self.node, &self.invitation, &self.trust, NOW_MS),
            self.acceptor.accept(frames.1)
        )
    }

    async fn pair(&self, transport: &TransportCase) -> Result<(Session, Session)> {
        self.pair_frames(transport.pair().await?).await
    }
}

fn hello(identity: &PublicIdentity) -> Hello {
    Hello {
        node_key: identity.ed25519_public.clone(),
        noise_key: identity.x25519_public.clone(),
        instance: random_id().unwrap(),
        process_kind: ProcessKind::Headless,
        pid: PROCESS_ID,
        app_version: APP_VERSION.into(),
        link_versions: BTreeSet::from([WIRE_VERSION]),
        native_version: Some(NATIVE_PROTOCOL),
        features: BTreeSet::from(["native".into(), "http".into()]),
        required_features: BTreeSet::new(),
        computer: None,
        computer_protocol: None,
        policy: Policy::default(),
        label: None,
        management: Default::default(),
        tenure: None,
    }
}

fn options(identity: &PublicIdentity) -> LinkOptions {
    LinkOptions {
        addresses: Vec::new(),
        hello: hello(identity),
        link_epoch: Counter(42),
        authorize: Arc::new(|header| {
            if header.controller == CONTROLLER {
                Ok(())
            } else {
                Err(LinkError::Closed(CloseCode::PolicyDenied))
            }
        }),
    }
}

struct Running {
    node: Link,
    hub: Link,
    node_driver: JoinHandle<Result<()>>,
    hub_driver: JoinHandle<Result<()>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.node_driver.abort();
        self.hub_driver.abort();
    }
}

async fn running(node: Session, hub: Session) -> Running {
    running_with_clock(node, hub, Box::new(SystemClock)).await
}

async fn running_with_clock(node: Session, hub: Session, clock: Box<dyn Clock>) -> Running {
    let node_options = options(&node.local);
    let hub_options = options(&hub.local);
    let (node, node_driver) = Link::start_with_clock(node, node_options, clock).unwrap();
    let (hub, hub_driver) = Link::start(hub, hub_options).unwrap();
    let running = Running {
        node,
        hub,
        node_driver: tokio::spawn(node_driver),
        hub_driver: tokio::spawn(hub_driver),
    };
    let (node, hub) = futures::try_join!(running.node.ready(), running.hub.ready()).unwrap();
    assert_eq!(node.selected, hub.selected);
    assert_eq!(node.selected.link_epoch, Counter(42));
    running
}

async fn channel_pair(node: &Link, hub: &Link) -> (Channel, Channel) {
    channel_pair_kind(node, hub, ChannelKind::Acp).await
}

#[test_case(false; "node_requests")]
#[test_case(true; "hub_requests")]
#[tokio::test]
async fn local_control_carries_status_and_move_but_no_data(hub_requests: bool) {
    timeout(DEADLINE, async {
        let fixture = Fixture::new();
        let (node, hub) = fixture.pair(&TransportCase::Memory).await.unwrap();
        let mut node_options = options(&node.local);
        let mut hub_options = options(&hub.local);
        let restricted = if hub_requests {
            &mut hub_options
        } else {
            &mut node_options
        };
        restricted
            .hello
            .policy
            .services
            .insert(LOCAL_CONTROL_SERVICE.into());
        let (node, node_driver) = Link::start(node, node_options).unwrap();
        let (hub, hub_driver) = Link::start(hub, hub_options).unwrap();
        let running = Running {
            node,
            hub,
            node_driver: tokio::spawn(node_driver),
            hub_driver: tokio::spawn(hub_driver),
        };
        let (node, hub) = futures::try_join!(running.node.ready(), running.hub.ready()).unwrap();
        assert_eq!(node.selected, hub.selected);
        assert!(node.selected.is_local_control());
        for (sender, receiver) in [(&running.node, &running.hub), (&running.hub, &running.node)] {
            for kind in [
                ChannelKind::Acp,
                ChannelKind::Http,
                ChannelKind::Native,
                ChannelKind::Mail,
            ] {
                let header = OpenHeader::new(kind, REQUEST.into(), CONTROLLER.into());
                assert!(matches!(
                    sender.open(header.clone()).await,
                    Err(LinkError::Closed(CloseCode::PolicyDenied))
                ));
                let mut stream = sender.raw_stream().await.unwrap();
                write_json(&mut stream, &header, MAX_HANDSHAKE)
                    .await
                    .unwrap();
                let response: Value = read_json(&mut stream, MAX_HANDSHAKE).await.unwrap();
                assert_eq!(response["type"], REFUSED_RESPONSE);
                assert_eq!(response["code"], POLICY_DENIED);
                assert!(matches!(
                    sender.control().recv().await.unwrap(),
                    Message::ChannelClosed {
                        code: CloseCode::PolicyDenied,
                        ..
                    }
                ));
            }
            let op_id = random_id().unwrap();
            for message in [
                Message::Inventory {
                    revision: HOLDER_EPOCH,
                    part: Counter(0),
                    last: true,
                    sessions: Vec::new(),
                },
                Message::Status {
                    session: SAVED_SESSION.into(),
                    revision: HOLDER_EPOCH,
                    run_id: Counter(0),
                    epoch: HOLDER_EPOCH,
                    state: IDLE_STATE.into(),
                    needs_attention: false,
                    queue_revision: Counter(0),
                    activity: None,
                },
                Message::Move {
                    op_id: op_id.clone(),
                    session: SAVED_SESSION.into(),
                    from_instance: node.peer.instance.clone(),
                    to_instance: hub.peer.instance.clone(),
                    expected_epoch: HOLDER_EPOCH,
                    deadline_ms: Counter(NOW_MS),
                    when: MoveWhen::Idle,
                },
                Message::move_result(op_id, MoveOutcome::TimedOut).unwrap(),
            ] {
                sender.control().send(message.clone()).unwrap();
                assert_eq!(receiver.control().recv().await.unwrap(), message);
            }
        }
        running
            .node
            .control()
            .send(Message::Policy(Policy::default()))
            .unwrap();
        assert!(matches!(
            running.node.control().recv().await,
            Err(LinkError::Closed(CloseCode::PolicyDenied))
        ));
    })
    .await
    .unwrap();
}

async fn channel_pair_kind(node: &Link, hub: &Link, kind: ChannelKind) -> (Channel, Channel) {
    futures::try_join!(
        node.open(OpenHeader::new(
            kind.clone(),
            REQUEST.into(),
            CONTROLLER.into()
        )),
        async {
            let (header, responder) = hub.accept().await?;
            assert_eq!(header.kind, kind.as_str());
            assert_eq!(header.controller, CONTROLLER);
            responder.accept().await
        }
    )
    .unwrap()
}

async fn conformance(transport: TransportCase) {
    let fixture = Fixture::new();
    let (mut node, mut hub) = fixture.pair(&transport).await.unwrap();
    assert_eq!(fixture.trust.list().unwrap()[0].state, TrustState::Active);
    node.records.set_rekey_bytes(REKEY_TEST_BYTES);
    hub.records.set_rekey_bytes(REKEY_TEST_BYTES);
    for byte in 0..8 {
        let payload = Bytes::from(vec![byte; MAX_PLAINTEXT]);
        node.records.send(payload.clone()).await.unwrap();
        assert_eq!(hub.records.next().await.unwrap().unwrap(), payload);
        hub.records.send(payload.clone()).await.unwrap();
        assert_eq!(node.records.next().await.unwrap().unwrap(), payload);
    }
    let running = running(node, hub).await;
    let (mut node_channel, mut hub_channel) =
        channel_pair_kind(&running.node, &running.hub, ChannelKind::Mail).await;
    node_channel.write_all(PAYLOAD).await.unwrap();
    node_channel.close().await.unwrap();
    let mut received = Vec::new();
    hub_channel.read_to_end(&mut received).await.unwrap();
    assert_eq!(received, PAYLOAD);
    hub_channel.write_all(PAYLOAD).await.unwrap();
    hub_channel.close().await.unwrap();
    received.clear();
    node_channel.read_to_end(&mut received).await.unwrap();
    assert_eq!(received, PAYLOAD);

    let (mut stalled, _unread) = channel_pair(&running.node, &running.hub).await;
    let (started, receive_started) = oneshot::channel();
    let producer = tokio::spawn(async move {
        let block = vec![0; MAX_PLAINTEXT];
        for _ in 0..PIPE_CAPACITY / MAX_PLAINTEXT / 2 {
            stalled.write_all(&block).await.unwrap();
        }
        let _ = started.send(());
        stalled.write_all(&vec![0; PIPE_CAPACITY * 4]).await
    });
    receive_started.await.unwrap();
    let (mut independent, mut reader) = channel_pair(&running.hub, &running.node).await;
    independent.write_all(PAYLOAD).await.unwrap();
    independent.flush().await.unwrap();
    let mut received = vec![0; PAYLOAD.len()];
    reader.read_exact(&mut received).await.unwrap();
    assert_eq!(received, PAYLOAD);
    let message = Message::PolicyAck {
        revision: Counter(5),
    };
    running.node.control().send(message.clone()).unwrap();
    assert_eq!(running.hub.control().recv().await.unwrap(), message);
    assert!(!producer.is_finished());
    producer.abort();
    assert!(producer.await.unwrap_err().is_cancelled());

    let mut unknown = running.node.raw_stream().await.unwrap();
    let mut header = OpenHeader::new(ChannelKind::Acp, REQUEST.into(), CONTROLLER.into());
    header.kind = UNKNOWN_CHANNEL_KIND.into();
    write_json(&mut unknown, &header, MAX_HANDSHAKE)
        .await
        .unwrap();
    let response: serde_json::Value = read_json(&mut unknown, MAX_HANDSHAKE).await.unwrap();
    assert_eq!(response["type"], REFUSED_RESPONSE);
    assert_eq!(response["code"], PROTOCOL_ERROR);
    assert!(matches!(
        running.node.control().recv().await.unwrap(),
        Message::ChannelClosed {
            code: CloseCode::ProtocolError,
            ..
        }
    ));

    let refused = running
        .node
        .open(OpenHeader::new(
            ChannelKind::Http,
            REQUEST.into(),
            "untrusted".into(),
        ))
        .await;
    assert!(matches!(
        refused,
        Err(LinkError::Closed(CloseCode::PolicyDenied))
    ));
    running.node.close(CloseCode::Revoked);
    assert!(running.node.control().recv().await.is_err());
    drop(running);

    let (node_frames, hub_frames) = transport.pair().await.unwrap();
    let pin = fixture.acceptor.identity().node_id().to_string();
    let (node, hub) = futures::try_join!(
        Session::reconnect(node_frames, &fixture.node, &fixture.trust, &pin, NOW_MS),
        fixture.acceptor.accept(hub_frames)
    )
    .unwrap();
    assert_eq!(node.peer, *fixture.acceptor.identity());
    assert_eq!(hub.peer, *fixture.node.public());
    fixture.authority.revoked.store(true, Ordering::Release);
    let (node_frames, hub_frames) = transport.pair().await.unwrap();
    let (node, hub) = futures::join!(
        Session::reconnect(node_frames, &fixture.node, &fixture.trust, &pin, NOW_MS),
        fixture.acceptor.accept(hub_frames)
    );
    assert!(
        matches!(node, Err(LinkError::Closed(CloseCode::Revoked))),
        "{:?}",
        node.err()
    );
    assert!(matches!(hub, Err(LinkError::Closed(CloseCode::Revoked))));
}

#[test_case(TransportCase::Memory; "memory")]
#[cfg_attr(unix, test_case(TransportCase::Unix; "unix"))]
#[test_case(TransportCase::WebSocket; "websocket")]
#[tokio::test]
async fn a_hub_drops_a_key_it_never_paired_without_a_word(transport: TransportCase) {
    timeout(DEADLINE, async {
        let fixture = Fixture::new();
        fixture.pair(&transport).await.unwrap();
        let stranger = NodeIdentity::generate().unwrap();
        let pin = fixture.acceptor.identity().node_id().to_string();
        let (node_frames, hub_frames) = transport.pair().await.unwrap();

        let (node, hub) = futures::join!(
            Session::reconnect(node_frames, &stranger, &fixture.trust, &pin, NOW_MS),
            fixture.acceptor.accept(hub_frames)
        );

        assert!(
            matches!(hub, Err(LinkError::Authentication)),
            "{:?}",
            hub.err()
        );
        let dropped = node.err().map(|error| error.close_code());
        assert_eq!(dropped, Some(CloseCode::LinkLost));
    })
    .await
    .unwrap();
}

#[test_case(TransportCase::Memory; "memory")]
#[cfg_attr(unix, test_case(TransportCase::Unix; "unix"))]
#[test_case(TransportCase::WebSocket; "websocket")]
#[tokio::test]
async fn a_hub_tells_a_node_it_removed_and_a_new_invitation_pairs_it_again(
    transport: TransportCase,
) {
    timeout(DEADLINE, async {
        let fixture = Fixture::new();
        fixture.pair(&transport).await.unwrap();
        fixture.authority.removed.store(true, Ordering::Release);
        let hub_key = fixture.acceptor.identity().clone();
        let pin = hub_key.node_id().to_string();
        let (node_frames, hub_frames) = transport.pair().await.unwrap();

        let (node, hub) = futures::join!(
            Session::reconnect(node_frames, &fixture.node, &fixture.trust, &pin, NOW_MS),
            fixture.acceptor.accept(hub_frames)
        );
        fixture
            .trust
            .mark_removed(&hub_key.ed25519_public, NOW_MS, NOW_MS)
            .unwrap();
        let removed = fixture.trust.list().unwrap().remove(0);
        let invitation =
            Invitation::generate(Url::parse(TEST_ADDRESS).unwrap(), hub_key.fingerprint()).unwrap();
        fixture
            .authority
            .invitations
            .lock()
            .unwrap()
            .insert(&invitation, Instant::now())
            .unwrap();
        let (node_frames, hub_frames) = transport.pair().await.unwrap();
        futures::try_join!(
            Session::pair(
                node_frames,
                &fixture.node,
                &invitation,
                &fixture.trust,
                NOW_MS
            ),
            fixture.acceptor.accept(hub_frames)
        )
        .unwrap();

        assert!(
            matches!(node, Err(LinkError::Closed(CloseCode::Removed))),
            "{:?}",
            node.err()
        );
        assert!(matches!(hub, Err(LinkError::Closed(CloseCode::Removed))));
        assert_eq!(removed.removed_at, Some(NOW_MS));
        assert_eq!(
            removed.authorize(NOW_MS).unwrap_err().close_code(),
            CloseCode::Removed
        );
        let paired = fixture.trust.list().unwrap();
        assert_eq!(paired.len(), 1);
        assert_eq!(paired[0].removed_at, None);
        assert_eq!(paired[0].authorize(NOW_MS).unwrap(), &hub_key);
    })
    .await
    .unwrap();
}

#[test_case("Build box", true ; "a_name")]
#[test_case(&"n".repeat(MAX_LABEL_CHARS), true ; "the_longest_name")]
#[test_case(&"n".repeat(MAX_LABEL_CHARS + 1), false ; "a_longer_name")]
#[test_case("", false ; "nothing")]
#[test_case("   ", false ; "only_spaces")]
#[test_case("build\nbox", false ; "a_control_character")]
fn a_node_label_is_short_printable_text(label: &str, valid: bool) {
    let identity = NodeIdentity::generate().unwrap();
    let mut wire = serde_json::to_value(Message::Hello(hello(identity.public()))).unwrap();
    wire["v"] = WIRE_VERSION.into();
    wire["label"] = label.into();

    let decoded = Message::decode(&serde_json::to_vec(&wire).unwrap());

    assert_eq!(label.parse::<NodeLabel>().is_ok(), valid);
    match decoded {
        Ok(Message::Hello(decoded)) => {
            assert!(valid);
            assert_eq!(decoded.label.as_ref().map(NodeLabel::as_str), Some(label));
        }
        _ => assert!(!valid, "{decoded:?}"),
    }
}

#[test_case(TransportCase::Memory; "memory")]
#[cfg_attr(unix, test_case(TransportCase::Unix; "unix"))]
#[test_case(TransportCase::WebSocket; "websocket")]
#[tokio::test]
async fn all_transports_conform(transport: TransportCase) {
    timeout(DEADLINE, conformance(transport)).await.unwrap();
}

#[test_case(TransportCase::Memory; "memory")]
#[cfg_attr(unix, test_case(TransportCase::Unix; "unix"))]
#[test_case(TransportCase::WebSocket; "websocket")]
#[tokio::test]
async fn concurrent_redemption_has_one_winner(transport: TransportCase) {
    timeout(DEADLINE, async {
        let fixture = Fixture::new();
        let first = transport.pair().await.unwrap();
        let second = transport.pair().await.unwrap();
        let other = private_tempdir().unwrap();
        let trust = HubTrust::open(other.path()).unwrap();
        let (a, b, c, d) = futures::join!(
            Session::pair(
                first.0,
                &fixture.node,
                &fixture.invitation,
                &fixture.trust,
                NOW_MS
            ),
            fixture.acceptor.accept(first.1),
            Session::pair(second.0, &fixture.node, &fixture.invitation, &trust, NOW_MS),
            fixture.acceptor.accept(second.1),
        );
        assert_eq!(usize::from(a.is_ok()) + usize::from(c.is_ok()), 1);
        assert_eq!(usize::from(b.is_ok()) + usize::from(d.is_ok()), 1);
        assert_eq!(fixture.authority.nodes.lock().unwrap().len(), 1);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_hub_answering_http_instead_of_linking_is_refused_with_what_it_said() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    timeout(DEADLINE, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address =
            Url::parse(&format!("ws://{}/link", listener.local_addr().unwrap())).unwrap();
        let answering = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(stream.read_u8().await.unwrap());
            }
            let answer = format!(
                "HTTP/1.1 503 Service Unavailable\r\ncontent-length: {}\r\n\r\n{UNAVAILABLE}\n",
                UNAVAILABLE.len() + 1
            );
            stream.write_all(answer.as_bytes()).await.unwrap();
        });

        let refused = WebSocketTransport.dial(&address).await.err();

        answering.await.unwrap();
        assert!(
            matches!(&refused, Some(LinkError::Refused { status: 503, said }) if said == UNAVAILABLE),
            "{refused:?}"
        );
        assert!(!refused.unwrap().is_storage_refusal());
    })
    .await
    .unwrap();
}

#[test_case(LinkError::Storage(PrivateFileError::DirectoryPermissions { path: STATE_PARENT.into(), mode: GROUP_WRITABLE_MODE }), true; "a_group_writable_directory")]
#[test_case(LinkError::CorruptStore("link/hubs.json"), true; "a_corrupt_store")]
#[test_case(LinkError::StoreVersion { file: "link/hubs.json", version: 3 }, true; "a_newer_store_version")]
#[test_case(LinkError::Storage(PrivateFileError::Io(io::ErrorKind::Interrupted)), false; "transient_io")]
#[test_case(LinkError::Storage(PrivateFileError::DurabilityUnknown), false; "uncertain_durability")]
#[test_case(LinkError::Storage(PrivateFileError::Busy), false; "another_writer_holding_the_lock")]
#[test_case(LinkError::Closed(CloseCode::LinkLost), false; "a_lost_link")]
#[test_case(LinkError::Authentication, false; "a_hub_that_refused_the_keys")]
fn only_storage_that_waiting_does_not_clear_is_a_storage_refusal(error: LinkError, refusal: bool) {
    assert_eq!(error.is_storage_refusal(), refusal);
}

#[test_case(TransportCase::Memory; "memory")]
#[cfg_attr(unix, test_case(TransportCase::Unix; "unix"))]
#[test_case(TransportCase::WebSocket; "websocket")]
#[tokio::test]
async fn wrong_psk_pin_and_persistence_fail_closed(transport: TransportCase) {
    timeout(DEADLINE, async {
        let fixture = Fixture::new();
        let mut wrong_psk = Invitation::generate(
            Url::parse(TEST_ADDRESS).unwrap(),
            fixture.invitation.hub.clone(),
        )
        .unwrap();
        wrong_psk.locator = fixture.invitation.locator.clone();
        let mut wrong_pin = Invitation::parse(&fixture.invitation.pairing_url()).unwrap();
        wrong_pin.hub = fixture.node.public().fingerprint();
        for invitation in [&wrong_psk, &wrong_pin] {
            let (a, b) = transport.pair().await.unwrap();
            let (node, hub) = futures::join!(
                Session::pair(a, &fixture.node, invitation, &fixture.trust, NOW_MS),
                fixture.acceptor.accept(b)
            );
            assert!(node.is_err());
            assert!(hub.is_err());
            assert!(fixture.authority.nodes.lock().unwrap().is_empty());
        }
        fixture
            .authority
            .fail_persistence
            .store(true, Ordering::Release);
        assert!(fixture.pair(&transport).await.is_err());
        assert_eq!(fixture.trust.list().unwrap()[0].state, TrustState::Pending);
    })
    .await
    .unwrap();
}

struct FaultFrames {
    inner: Frames,
    fault: Arc<AtomicU8>,
    previous: Option<Bytes>,
}

impl Stream for FaultFrames {
    type Item = Result<Bytes>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.inner).poll_next(cx)
    }
}

impl Sink<Bytes> for FaultFrames {
    type Error = LinkError;
    fn poll_ready(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<()>> {
        Pin::new(&mut self.inner).poll_ready(cx)
    }
    fn start_send(mut self: Pin<&mut Self>, mut record: Bytes) -> Result<()> {
        let original = record.clone();
        match self.fault.load(Ordering::Acquire) {
            TAMPER => {
                let mut bytes = record.to_vec();
                bytes[0] ^= 1;
                record = bytes.into();
            }
            REPLAY => record = self.previous.clone().unwrap(),
            OVERSIZED => record = vec![0; MAX_RECORD].into(),
            EMPTY => record = Bytes::new(),
            GOOD => {}
            _ => unreachable!(),
        }
        self.previous = Some(original);
        Pin::new(&mut self.inner).start_send(record)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<()>> {
        Pin::new(&mut self.inner).poll_close(cx)
    }
}

#[test_case(TransportCase::Memory; "memory")]
#[cfg_attr(unix, test_case(TransportCase::Unix; "unix"))]
#[test_case(TransportCase::WebSocket; "websocket")]
#[tokio::test]
async fn records_fail_closed(transport: TransportCase) {
    timeout(DEADLINE, async {
        for failure in [TAMPER, REPLAY, OVERSIZED, EMPTY] {
            let fixture = Fixture::new();
            let (a, b) = transport.pair().await.unwrap();
            let fault = Arc::new(AtomicU8::new(GOOD));
            let a = Box::new(FaultFrames {
                inner: a,
                fault: fault.clone(),
                previous: None,
            });
            let (mut node, mut hub) = fixture.pair_frames((a, b)).await.unwrap();
            node.records
                .send(Bytes::from_static(PAYLOAD))
                .await
                .unwrap();
            assert_eq!(hub.records.next().await.unwrap().unwrap(), PAYLOAD);
            fault.store(failure, Ordering::Release);
            let sent = node.records.send(Bytes::from_static(PAYLOAD)).await;
            if failure == EMPTY {
                assert!(sent.is_err());
            } else {
                sent.unwrap();
            }
            assert!(hub.records.next().await.unwrap().is_err());
            assert!(hub.records.next().await.is_none());
        }
    })
    .await
    .unwrap();
}

#[test_case(0; "empty")]
#[test_case(MAX_RECORD + 1; "oversized")]
#[test_case(u32::MAX as usize; "overflow")]
fn framing_rejects_before_allocating(length: usize) {
    let mut bytes = BytesMut::from(&(length as u32).to_be_bytes()[..]);
    let capacity = bytes.capacity();
    assert!(RecordCodec.decode(&mut bytes).is_err());
    assert_eq!(bytes.capacity(), capacity);
}

#[test_case(PRE_PID_WIRE_VERSION, PID_FIELD, CloseCode::VersionMismatch; "v2_hello_without_pid")]
#[test_case(WIRE_VERSION, PID_FIELD, CloseCode::ProtocolError; "current_requires_pid")]
#[test_case(PRE_PID_WIRE_VERSION, POLICY_FIELD, CloseCode::VersionMismatch; "v2_hello_without_policy")]
#[test_case(WIRE_VERSION, POLICY_FIELD, CloseCode::ProtocolError; "current_requires_policy")]
#[test_case(PRE_CHANGED_WIRE_VERSION, LABEL_FIELD, CloseCode::VersionMismatch; "v3_hello")]
#[test_case(PRE_MAIL_WIRE_VERSION, LABEL_FIELD, CloseCode::VersionMismatch; "v4_hello")]
#[test_case(PRE_LOCAL_CONTROL_WIRE_VERSION, LABEL_FIELD, CloseCode::VersionMismatch; "v5_hello")]
#[test_case(PRE_MANAGEMENT_WIRE_VERSION, MANAGEMENT_FIELD, CloseCode::VersionMismatch; "v7_hello_without_management")]
#[test_case(WIRE_VERSION, MANAGEMENT_FIELD, CloseCode::ProtocolError; "current_requires_management")]
#[test_case(PRE_NODE_ID_WIRE_VERSION, LABEL_FIELD, CloseCode::VersionMismatch; "v9_hello")]
#[test_case(PRE_PROVIDER_ACCOUNTS_WIRE_VERSION, LABEL_FIELD, CloseCode::VersionMismatch; "v10_hello")]
#[test_case(PRE_PROVIDER_ORIGIN_WIRE_VERSION, LABEL_FIELD, CloseCode::VersionMismatch; "v11_hello")]
fn hello_version_is_checked_before_its_fields(version: u16, missing: &str, expected: CloseCode) {
    let identity = NodeIdentity::generate().unwrap();
    let mut wire = serde_json::to_value(Message::Hello(hello(identity.public()))).unwrap();
    wire["v"] = version.into();
    wire.as_object_mut().unwrap().remove(missing);

    let error = Message::decode(&serde_json::to_vec(&wire).unwrap()).unwrap_err();

    assert_eq!(error.close_code(), expected);
}

#[test_case(0; "zero")]
#[test_case(u32::MAX; "largest")]
fn process_id_is_display_information_not_identity(pid: u32) {
    let identity = NodeIdentity::generate().unwrap();
    let local = hello(identity.public());
    let peer = Hello {
        pid,
        ..local.clone()
    };

    peer.verify_identity(identity.public()).unwrap();
    assert_eq!(
        local.negotiate(&peer, Counter(0)).unwrap().link_version,
        WIRE_VERSION
    );
    let message = Message::Hello(peer);
    assert_eq!(
        Message::decode(&message.encode().unwrap()).unwrap(),
        message
    );
}

#[test_case(false; "supported")]
#[test_case(true; "native_mismatch")]
fn hello_negotiation_checks_features_and_native_version(mismatch: bool) {
    let identity = NodeIdentity::generate().unwrap();
    let local = hello(identity.public());
    let mut peer = local.clone();
    peer.app_version = "different-app".into();
    peer.features.insert("optional-extension".into());
    if mismatch {
        peer.native_version = Some(NATIVE_PROTOCOL + 1);
    }
    let selected = local.negotiate(&peer, Counter(42));
    if mismatch {
        assert!(selected.is_err());
    } else {
        let selected = selected.unwrap();
        assert_eq!(selected.link_version, WIRE_VERSION);
        assert_eq!(selected.features, local.features);
    }
    peer.required_features.insert("missing".into());
    assert!(local.negotiate(&peer, Counter(42)).is_err());
    peer.link_versions.clear();
    assert!(local.negotiate(&peer, Counter(42)).is_err());
}

#[test]
fn heartbeat_uses_authenticated_progress_and_times_out_without_sleeping() {
    let now = Instant::now();
    let mut heartbeat = Heartbeat::new(now);
    assert!(heartbeat.tick(now).unwrap().is_none());
    assert!(matches!(
        heartbeat.tick(now + PING_INTERVAL).unwrap(),
        Some(Message::Ping { .. })
    ));
    heartbeat.progress(now + PING_INTERVAL);
    assert!(heartbeat.tick(now + LIVENESS_TIMEOUT).is_ok());
    assert!(matches!(
        heartbeat.tick(now + LIVENESS_TIMEOUT + PING_INTERVAL),
        Err(LinkError::Closed(CloseCode::LinkLost))
    ));
}

#[tokio::test]
async fn urgent_lane_bypasses_bulk_and_status_coalesces() {
    let queue = MessageQueue::default();
    let status = |revision| Message::Status {
        session: "s".into(),
        revision: Counter(revision),
        run_id: Counter(0),
        epoch: Counter(0),
        state: "idle".into(),
        needs_attention: false,
        queue_revision: Counter(0),
        activity: None,
    };
    queue.push(status(2)).unwrap();
    queue.push(status(1)).unwrap();
    queue.push(status(3)).unwrap();
    let urgent = Message::PolicyAck {
        revision: Counter(2),
    };
    queue.push(urgent.clone()).unwrap();
    assert_eq!(queue.pop().await.unwrap(), urgent);
    assert_eq!(queue.pop().await.unwrap(), status(3));
}

fn changed(revision: u64, browser_projects: &[&str]) -> Message {
    Message::changed(
        Counter(revision),
        Counter(revision + 1),
        Counter(revision + 2),
        Counter(revision + 3),
        Counter(revision + 4),
        browser_projects
            .iter()
            .map(|&project| project.to_owned())
            .collect(),
        Counter(revision + 5),
    )
}

#[test]
fn changed_reads_back_as_it_was_sent() {
    let message = changed(1, &["b", "a"]);

    let encoded = message.encode().unwrap();

    assert_eq!(
        serde_json::from_slice::<Value>(&encoded).unwrap(),
        json!({
            "v": WIRE_VERSION,
            "type": "changed",
            "revision": "1",
            "projects": "2",
            "sessions": "3",
            "terminals": "4",
            "browsers": "5",
            "browser_projects": ["a", "b"],
            "computers": "6",
        })
    );
    assert_eq!(Message::decode(&encoded).unwrap(), message);
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ChangedBeforeComputers {
    Changed {
        revision: Counter,
        projects: Counter,
        sessions: Counter,
        terminals: Counter,
        browsers: Counter,
        browser_projects: Vec<String>,
    },
}

#[test]
fn a_peer_from_before_computers_reads_changed_without_them() {
    let encoded = changed(1, &["a"]).encode().unwrap();

    assert_eq!(
        serde_json::from_slice::<ChangedBeforeComputers>(&encoded).unwrap(),
        ChangedBeforeComputers::Changed {
            revision: Counter(1),
            projects: Counter(2),
            sessions: Counter(3),
            terminals: Counter(4),
            browsers: Counter(5),
            browser_projects: vec!["a".into()],
        }
    );
}

#[test]
fn changed_from_a_peer_before_computers_counts_none() {
    let mut wire: Value = serde_json::from_slice(&changed(1, &[]).encode().unwrap()).unwrap();
    wire.as_object_mut().unwrap().remove(COMPUTERS_FIELD);

    let Message::Changed { computers, .. } =
        Message::decode(&serde_json::to_vec(&wire).unwrap()).unwrap()
    else {
        panic!("not a changed message");
    };
    assert_eq!(computers, Counter(0));
}

fn status(activity: Option<StatusActivity>) -> Message {
    Message::Status {
        session: SAVED_SESSION.into(),
        revision: Counter(1),
        run_id: Counter(0),
        epoch: Counter(0),
        state: "working".into(),
        needs_attention: false,
        queue_revision: Counter(0),
        activity,
    }
}

fn activity(todos: Option<TodoSummary>) -> StatusActivity {
    StatusActivity {
        subagents: vec![StatusSubagent {
            id: "task".into(),
            name: "Review".into(),
            started_at_ms: Counter(7),
            background: Some(true),
        }],
        more: 1,
        shells: 2,
        running_shells: vec![
            StatusShell {
                call_id: "call".into(),
                subagent: Some("task".into()),
                task: None,
                started_at_ms: Some(Counter(8)),
            },
            StatusShell {
                call_id: "job-call".into(),
                subagent: None,
                task: Some("job".into()),
                started_at_ms: None,
            },
        ],
        todos,
        mode: Some(PaneMode::Plan),
        request: Some(RequestDelay::Slow {
            provider: "Anthropic".into(),
        }),
        stall: Some(SessionStall {
            provider: "OpenAI".into(),
            cause: StallCause::Spent,
            until_ms: Some(9),
            subagent: Some(StalledSubagent {
                id: "task".into(),
                name: "Review".into(),
            }),
            more: 1,
        }),
    }
}

fn todo_summary() -> TodoSummary {
    TodoSummary::of(&[TodoState::Completed, TodoState::InProgress], |state| {
        ("Ship it", *state)
    })
}

#[test_case(None ; "without_todos")]
#[test_case(Some(todo_summary()) ; "with_todos")]
fn a_status_reads_back_with_what_its_session_runs(todos: Option<TodoSummary>) {
    let message = status(Some(activity(todos)));

    let encoded = message.encode().unwrap();

    assert_eq!(Message::decode(&encoded).unwrap(), message);
}

/// What a node that predates todo lists reads a status's activity as.
#[derive(Debug, PartialEq, Deserialize)]
struct OlderActivity {
    subagents: Vec<StatusSubagent>,
    more: usize,
    shells: usize,
}

#[test]
fn an_older_node_reads_a_status_without_what_it_does_not_know() {
    let told = activity(Some(todo_summary()));
    let wire = serde_json::to_value(&told).unwrap();
    assert!(wire.get("todos").is_some());
    assert!(wire.get("stall").is_some());

    let read: OlderActivity = serde_json::from_value(wire).unwrap();

    assert_eq!(
        read,
        OlderActivity {
            subagents: told.subagents,
            more: told.more,
            shells: told.shells,
        }
    );
}

#[test]
fn a_status_from_an_older_node_reads_without_todos() {
    let mut wire = serde_json::to_value(status(Some(activity(None)))).unwrap();
    wire["v"] = WIRE_VERSION.into();
    assert!(wire["activity"].get("todos").is_none());

    let decoded = Message::decode(&serde_json::to_vec(&wire).unwrap()).unwrap();

    assert_eq!(decoded, status(Some(activity(None))));
}

#[test]
fn a_status_from_a_node_that_lists_no_shells_reads_with_only_their_count() {
    let message = status(Some(StatusActivity {
        subagents: Vec::new(),
        more: 0,
        shells: 2,
        running_shells: Vec::new(),
        todos: None,
        mode: None,
        request: None,
        stall: None,
    }));
    let mut wire = serde_json::to_value(&message).unwrap();
    wire["v"] = WIRE_VERSION.into();
    assert!(wire["activity"].get("running_shells").is_none());
    assert!(wire["activity"].get("mode").is_none());
    assert!(wire["activity"].get("request").is_none());
    assert!(wire["activity"].get("stall").is_none());

    let decoded = Message::decode(&serde_json::to_vec(&wire).unwrap()).unwrap();

    assert_eq!(decoded, message);
}

#[test_case(None ; "from_an_older_node")]
#[test_case(Some("later") ; "with_a_field_this_build_does_not_know")]
fn a_status_reads_without_what_its_session_runs(unknown: Option<&str>) {
    let mut wire = serde_json::to_value(status(None)).unwrap();
    wire["v"] = WIRE_VERSION.into();
    assert!(wire.get("activity").is_none());
    if let Some(field) = unknown {
        wire[field] = true.into();
    }

    let decoded = Message::decode(&serde_json::to_vec(&wire).unwrap()).unwrap();

    assert_eq!(decoded, status(None));
}

#[test]
fn saved_reads_back_as_it_was_sent() {
    let message = Message::Saved {
        session: SAVED_SESSION.into(),
    };

    let encoded = message.encode().unwrap();

    assert_eq!(
        serde_json::from_slice::<Value>(&encoded).unwrap(),
        json!({ "v": WIRE_VERSION, "type": "saved", "session": SAVED_SESSION })
    );
    assert_eq!(Message::decode(&encoded).unwrap(), message);
}

#[test_case(&[(2, "a"), (3, "b")], (3, "b"); "a_newer_one_replaces_the_queued_one")]
#[test_case(&[(3, "a"), (2, "b")], (3, "a"); "an_older_one_is_dropped")]
#[test_case(&[(2, "a"), (2, "b")], (2, "a"); "an_equal_one_is_dropped")]
#[tokio::test]
async fn changed_coalesces_to_the_newest_revision(pushed: &[(u64, &str)], sent: (u64, &str)) {
    let queue = MessageQueue::default();
    for &(revision, project) in pushed {
        queue.push(changed(revision, &[project])).unwrap();
    }
    let ping = Message::Ping {
        nonce: REQUEST.into(),
    };
    queue.push(ping.clone()).unwrap();

    assert_eq!(queue.pop().await.unwrap(), ping);
    assert_eq!(queue.pop().await.unwrap(), changed(sent.0, &[sent.1]));
    assert!(queue.pop().now_or_never().is_none());
}

#[test]
fn changed_lists_only_the_browser_projects_that_fit() {
    let projects: Vec<String> = (0..MANY_PROJECTS)
        .map(|index| format!("{index:0PROJECT_ID_BYTES$}"))
        .collect();

    let message = Message::changed(
        Counter(1),
        Counter(0),
        Counter(0),
        Counter(0),
        Counter(0),
        projects.iter().rev().cloned().collect(),
        Counter(0),
    );

    let Message::Changed {
        browser_projects, ..
    } = &message
    else {
        panic!("{message:?}");
    };
    assert!(!browser_projects.is_empty());
    assert!(browser_projects.len() < MANY_PROJECTS);
    assert_eq!(browser_projects, &projects[..browser_projects.len()]);
    assert!(message.encode().is_ok());
}

fn inventory_session(title: &str, prompt: Option<&str>) -> InventorySession {
    InventorySession {
        session: "s".into(),
        title: title.into(),
        prompt: prompt.map(str::to_owned),
        project: "p".into(),
        holder: Holder {
            instance: random_id().unwrap(),
            kind: ProcessKind::Tui,
        },
        private: false,
        epoch: Counter(1),
        space: None,
    }
}

fn inventory_of(session: InventorySession) -> Message {
    Message::Inventory {
        revision: Counter(1),
        part: Counter(0),
        last: true,
        sessions: vec![session],
    }
}

/// A session named by its prompt is told with an empty title, which is all a
/// hub before `prompt` reads, and a titled one as such a hub's node tells it.
/// Read without `prompt`, as such a hub reads it, the title is unchanged:
/// empty for the session named by its prompt.
#[test_case(INVENTORY_TITLE, None ; "a_title_of_its_own")]
#[test_case("", Some(INVENTORY_PROMPT) ; "named_by_its_prompt")]
fn an_inventory_keeps_a_prompt_out_of_the_title(title: &str, prompt: Option<&str>) {
    let session = inventory_session(title, prompt);
    let message = inventory_of(session.clone());

    let encoded = message.encode().unwrap();

    let mut wire: Value = serde_json::from_slice(&encoded).unwrap();
    let told = &wire["sessions"][0];
    assert_eq!(told[TITLE_FIELD], title);
    assert_eq!(told.get(PROMPT_FIELD).and_then(Value::as_str), prompt);
    assert_eq!(Message::decode(&encoded).unwrap(), message);
    wire["sessions"][0]
        .as_object_mut()
        .unwrap()
        .remove(PROMPT_FIELD);
    let old_shape = Message::decode(&serde_json::to_vec(&wire).unwrap()).unwrap();
    assert_eq!(
        old_shape,
        inventory_of(InventorySession {
            prompt: None,
            ..session
        })
    );
}

#[test_case(None ; "in_general_or_from_an_older_node")]
#[test_case(Some(None) ; "undecided")]
#[test_case(Some(Some(SPACE)) ; "in_a_space")]
fn an_inventory_reads_back_with_the_space_of_a_session(space: Option<Option<&str>>) {
    let message = inventory_of(InventorySession {
        space: space.map(|space| space.map(str::to_owned)),
        ..inventory_session(INVENTORY_TITLE, None)
    });

    let encoded = message.encode().unwrap();

    let wire: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(
        wire["sessions"][0].get(SPACE_FIELD).cloned(),
        space.map(Value::from)
    );
    assert_eq!(Message::decode(&encoded).unwrap(), message);
}

/// What a hub that predates spaces reads a session of an inventory as.
#[derive(Debug, PartialEq, Deserialize)]
struct OlderInventorySession {
    session: String,
    title: String,
    prompt: Option<String>,
    project: String,
    holder: Holder,
    private: bool,
    epoch: Counter,
}

#[test_case(None ; "undecided")]
#[test_case(Some(SPACE) ; "in_a_space")]
fn an_older_hub_reads_a_session_in_a_space_as_one_without(space: Option<&str>) {
    let told = InventorySession {
        space: Some(space.map(str::to_owned)),
        ..inventory_session(INVENTORY_TITLE, Some(INVENTORY_PROMPT))
    };
    let wire = serde_json::to_value(&told).unwrap();
    assert!(wire.get(SPACE_FIELD).is_some());

    let read: OlderInventorySession = serde_json::from_value(wire).unwrap();

    assert_eq!(
        read,
        OlderInventorySession {
            session: told.session,
            title: told.title,
            prompt: told.prompt,
            project: told.project,
            holder: told.holder,
            private: told.private,
            epoch: told.epoch,
        }
    );
}

fn hub_lending_messages() -> Vec<(Message, &'static str)> {
    let (request, tenure) = (random_id().unwrap(), random_id().unwrap());
    vec![
        (
            Message::HubLending {
                tenure: Some(tenure.clone()),
                provider_accounts: vec![HubProviderAccount {
                    provider: LEASED_PROVIDER.into(),
                    provider_account: LEASED_PROVIDER_ACCOUNT.into(),
                    kind: HubProviderAccountKind::Subscription,
                    origin: Some(LEASED_ORIGIN.into()),
                }],
                providers: Vec::new(),
                endpoints: Vec::new(),
                mcp: Vec::new(),
                variables: Vec::new(),
            },
            "hub_lending",
        ),
        (
            Message::HubLending {
                tenure: Some(tenure.clone()),
                provider_accounts: vec![HubProviderAccount {
                    provider: DEFINED_PROVIDER.into(),
                    provider_account: LEASED_PROVIDER_ACCOUNT.into(),
                    kind: HubProviderAccountKind::Keyless,
                    origin: None,
                }],
                providers: vec![defined_provider()],
                endpoints: vec![lent_endpoint()],
                mcp: vec![lent_mcp()],
                variables: vec![lent_variable()],
            },
            "hub_lending",
        ),
        (
            Message::HubProvidersRefused {
                refused: vec![RefusedProvider {
                    slug: DEFINED_PROVIDER.into(),
                    code: REFUSED_TAKEN.into(),
                }],
                endpoints: vec![RefusedEndpoint {
                    class: ModelClass::Embeddings,
                    name: LENT_ENDPOINT.into(),
                    code: REFUSED_NAME_TAKEN.into(),
                }],
                mcp: vec![RefusedMcpServer {
                    name: LENT_MCP.into(),
                    code: REFUSED_NAME_TAKEN.into(),
                }],
                variables: vec![RefusedVariable {
                    id: LENT_VARIABLE_ID.into(),
                    code: REFUSED_DUPLICATE_NAME.into(),
                }],
            },
            "hub_providers_refused",
        ),
        (
            Message::LeaseRequest {
                request: request.clone(),
                resource: LeaseResource::ProviderAccount,
                provider: ModelClass::Decisions.as_str().into(),
                name: LENT_ENDPOINT.into(),
                rejected: None,
                definition: Some(lent_endpoint().digest()),
            },
            "lease_request",
        ),
        (
            Message::LeaseRequest {
                request: request.clone(),
                resource: LeaseResource::ProviderAccount,
                provider: LEASED_PROVIDER.into(),
                name: LEASED_PROVIDER_ACCOUNT.into(),
                rejected: Some(LeasedSecret::new(LEASED_ACCESS)),
                definition: None,
            },
            "lease_request",
        ),
        (
            Message::Lease {
                request: request.clone(),
                outcome: LeaseOutcome::Granted {
                    grant: LeaseGrant::Access {
                        access: LeasedSecret::new(LEASED_ACCESS),
                        expires_ms: NOW_MS,
                        account_id: None,
                    },
                    tenure: tenure.clone(),
                },
            },
            "lease",
        ),
        (
            Message::Lease {
                request: request.clone(),
                outcome: LeaseOutcome::Granted {
                    grant: LeaseGrant::ApiKey {
                        key: LeasedSecret::new(LEASED_KEY),
                        host: None,
                    },
                    tenure: tenure.clone(),
                },
            },
            "lease",
        ),
        (
            Message::LeaseRequest {
                request: request.clone(),
                resource: LeaseResource::McpServer,
                provider: String::new(),
                name: LENT_MCP.into(),
                rejected: None,
                definition: Some(lent_mcp().digest()),
            },
            "lease_request",
        ),
        (
            Message::Lease {
                request: request.clone(),
                outcome: LeaseOutcome::Granted {
                    grant: LeaseGrant::Headers {
                        headers: [(LEASED_HEADER.to_owned(), LeasedSecret::new(LEASED_KEY))].into(),
                    },
                    tenure: tenure.clone(),
                },
            },
            "lease",
        ),
        (
            Message::LeaseRequest {
                request: request.clone(),
                resource: LeaseResource::ShellVariable,
                provider: String::new(),
                name: LENT_VARIABLE_ID.into(),
                rejected: None,
                definition: Some(lent_variable().digest),
            },
            "lease_request",
        ),
        (
            Message::Lease {
                request,
                outcome: LeaseOutcome::Granted {
                    grant: LeaseGrant::Value {
                        value: LeasedSecret::new(LEASED_KEY),
                    },
                    tenure,
                },
            },
            "lease",
        ),
        (
            Message::LeaseRevoked {
                resource: LeaseResource::ProviderAccount,
                provider: LEASED_PROVIDER.into(),
                name: LEASED_PROVIDER_ACCOUNT.into(),
            },
            "lease_revoked",
        ),
        (
            Message::QuotaReading {
                provider: LEASED_PROVIDER.into(),
                provider_account: LEASED_PROVIDER_ACCOUNT.into(),
                observed_at_ms: NOW_MS,
                windows: vec![QuotaWindowReading {
                    config_name: None,
                    model_scope: None,
                    label: LEASED_WINDOW.into(),
                    used_percent: LEASED_USED_PERCENT,
                    resets_at_ms: Some(NOW_MS),
                }],
            },
            "quota_reading",
        ),
    ]
}

/// Each hub provider account message round-trips under its own type, and no debug
/// output, as a log line prints one, shows a leased credential.
#[test]
fn hub_lending_messages_round_trip_and_never_print_a_secret() {
    for (message, kind) in hub_lending_messages() {
        let encoded = message.encode().unwrap();

        let wire: Value = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(wire["type"], kind);
        assert_eq!(Message::decode(&encoded).unwrap(), message);
        let printed = format!("{message:?}");
        for secret in [LEASED_ACCESS, LEASED_KEY] {
            assert!(!printed.contains(secret), "{printed}");
        }
    }
}

fn defined_fields() -> HubModelFields {
    HubModelFields {
        context_window: Some(DEFINED_WINDOW),
        max_output_tokens: Some(DEFINED_OUTPUT),
        supports_thinking: Some(true),
        supports_cache_breakpoints: Some(true),
        reasoning_options: Some(ReasoningOptions::new(vec![ReasoningOption::Effort {
            values: DEFINED_EFFORTS.map(String::from).to_vec(),
        }])),
        ..HubModelFields::default()
    }
}

fn defined_model(id: &str) -> HubModel {
    HubModel {
        id: id.into(),
        fields: HubModelFields {
            pricing_input: Some(DEFINED_PRICE),
            ..HubModelFields::default()
        },
    }
}

fn defined_provider() -> HubProvider {
    HubProvider {
        version: HUB_PROVIDER_VERSION,
        slug: DEFINED_PROVIDER.into(),
        name: DEFINED_PROVIDER.into(),
        protocol: DEFINED_PROTOCOL.into(),
        base_url: DEFINED_BASE_URL.into(),
        discover_models: true,
        default_model: Some(DEFINED_DEFAULT_MODEL.into()),
        purposes: BTreeMap::from([(BEST_PURPOSE.into(), vec![DEFINED_MODEL.into()])]),
        model_defaults: Some(defined_fields()),
        model_list: vec![defined_model(DEFINED_MODEL)],
        origin: None,
        unknown: BTreeMap::new(),
    }
}

fn defaults(defined: &mut HubProvider) -> &mut HubModelFields {
    defined.model_defaults.get_or_insert_default()
}

fn effort_option(values: Vec<String>) -> Option<ReasoningOptions> {
    Some(ReasoningOptions::new(vec![ReasoningOption::Effort {
        values,
    }]))
}

#[test_case(|_| {}, None ; "within_bounds")]
#[test_case(|defined| defined.version += 1, Some(REFUSED_VERSION) ; "newer_shape")]
#[test_case(|defined| { defined.unknown.insert(UNKNOWN_PROVIDER_FIELD.into(), json!(UNKNOWN_PROVIDER_FIELD)); }, Some(REFUSED_DEFINITION) ; "unknown_field")]
#[test_case(|defined| { defined.model_list[0].fields.unknown.insert(UNKNOWN_PROVIDER_FIELD.into(), json!(true)); }, Some(REFUSED_DEFINITION) ; "unknown_model_field")]
#[test_case(|defined| defined.slug = "Ninfer".into(), Some(REFUSED_SLUG) ; "uppercase_slug")]
#[test_case(|defined| defined.slug = "n".repeat(MAX_HUB_PROVIDER_SLUG_CHARS + 1), Some(REFUSED_SLUG) ; "long_slug")]
#[test_case(|defined| defined.protocol = "bedrock".into(), Some(REFUSED_PROTOCOL) ; "unknown_protocol")]
#[test_case(|defined| defined.base_url = "file:///etc/passwd".into(), Some(REFUSED_BASE_URL) ; "file_url")]
#[test_case(|defined| defined.base_url = "https://user:sk@ninfer.example.com/v1".into(), Some(REFUSED_BASE_URL) ; "credentials_in_url")]
#[test_case(|defined| defined.base_url = format!("{DEFINED_BASE_URL}?key=sk"), Some(REFUSED_BASE_URL) ; "query_in_url")]
#[test_case(|defined| defined.base_url = format!("{DEFINED_BASE_URL}/{}", "v".repeat(MAX_HUB_PROVIDER_URL_CHARS)), Some(REFUSED_BASE_URL) ; "long_url")]
#[test_case(|defined| defined.model_list = vec![defined_model(DEFINED_MODEL); MAX_HUB_PROVIDER_MODELS + 1], Some(REFUSED_MODELS) ; "too_many_models")]
#[test_case(|defined| defined.model_list = vec![defined_model(&"m".repeat(MAX_HUB_MODEL_ID_CHARS + 1))], Some(REFUSED_MODELS) ; "long_model")]
#[test_case(|defined| defined.model_list = vec![defined_model(" ")], Some(REFUSED_MODELS) ; "blank_model")]
#[test_case(|defined| defaults(defined).context_window = Some(0), Some(REFUSED_MODEL_FIELDS) ; "no_context_window")]
#[test_case(|defined| defaults(defined).max_output_tokens = Some(MAX_HUB_MODEL_TOKENS + 1), Some(REFUSED_MODEL_FIELDS) ; "huge_output")]
#[test_case(|defined| defined.model_list[0].fields.pricing_output = Some(-DEFINED_PRICE), Some(REFUSED_MODEL_FIELDS) ; "negative_price")]
#[test_case(|defined| defaults(defined).pricing_cache_read = Some(f64::NAN), Some(REFUSED_MODEL_FIELDS) ; "nan_price")]
#[test_case(|defined| defaults(defined).pricing_fast_input = Some(f64::INFINITY), Some(REFUSED_MODEL_FIELDS) ; "infinite_price")]
#[test_case(|defined| defaults(defined).reasoning_options = Some(ReasoningOptions::new(vec![ReasoningOption::Toggle; MAX_HUB_REASONING_OPTIONS + 1])), Some(REFUSED_MODEL_FIELDS) ; "too_many_reasoning_options")]
#[test_case(|defined| defaults(defined).reasoning_options = effort_option(vec![DEFINED_EFFORTS[0].into(); MAX_HUB_EFFORT_VALUES + 1]), Some(REFUSED_MODEL_FIELDS) ; "too_many_efforts")]
#[test_case(|defined| defaults(defined).reasoning_options = effort_option(vec!["e".repeat(MAX_HUB_EFFORT_VALUE_CHARS + 1)]), Some(REFUSED_MODEL_FIELDS) ; "long_effort")]
#[test_case(|defined| defaults(defined).reasoning_options = Some(ReasoningOptions::new(vec![ReasoningOption::BudgetTokens { min: Some(DEFINED_OUTPUT), max: Some(DEFINED_OUTPUT - 1) }])), Some(REFUSED_MODEL_FIELDS) ; "budget_below_its_floor")]
#[test_case(|defined| defined.default_model = Some("m".repeat(MAX_HUB_DEFAULT_MODEL_CHARS + 1)), Some(REFUSED_DEFAULT_MODEL) ; "long_default_model")]
#[test_case(|defined| defined.default_model = Some(" ".into()), Some(REFUSED_DEFAULT_MODEL) ; "blank_default_model")]
#[test_case(|defined| defined.default_model = Some(format!("other/{DEFINED_MODEL}")), Some(REFUSED_DEFAULT_MODEL) ; "default_model_of_another_provider")]
#[test_case(|defined| defined.default_model = Some(DEFINED_MODEL.into()), Some(REFUSED_DEFAULT_MODEL) ; "default_model_without_a_slug")]
#[test_case(|defined| defined.default_model = Some(format!("{DEFINED_PROVIDER}/ ")), Some(REFUSED_DEFAULT_MODEL) ; "default_model_without_a_model")]
#[test_case(|defined| { defined.purposes.insert(CHAT_PURPOSE.into(), vec![DEFINED_MODEL.into()]); }, Some(REFUSED_PURPOSES) ; "unknown_purpose")]
#[test_case(|defined| { defined.purposes.insert(FAST_PURPOSE.into(), Vec::new()); }, Some(REFUSED_PURPOSES) ; "empty_purpose")]
#[test_case(|defined| { defined.purposes.insert(FAST_PURPOSE.into(), vec![DEFINED_PROVIDER.into(); MAX_HUB_PURPOSE_MODELS + 1]); }, Some(REFUSED_PURPOSES) ; "too_many_purpose_models")]
#[test_case(|defined| { defined.purposes.insert(FAST_PURPOSE.into(), vec!["m".repeat(MAX_HUB_MODEL_ID_CHARS + 1)]); }, Some(REFUSED_PURPOSES) ; "long_purpose_model")]
#[test_case(|defined| { defined.purposes.insert(FAST_PURPOSE.into(), vec![DEFINED_MODEL.into()]); }, Some(REFUSED_PURPOSES) ; "one_model_fast_and_best")]
fn a_node_takes_a_hub_provider_only_within_bounds(
    change: fn(&mut HubProvider),
    expected: Option<&str>,
) {
    let mut defined = defined_provider();
    change(&mut defined);

    assert_eq!(defined.problem(), expected);
}

/// The shape a node read before hub providers carried model facts.
#[derive(Deserialize)]
struct FirstProvider {
    version: u32,
    slug: String,
    #[serde(default)]
    models: Vec<String>,
}

/// A node of either shape decodes the other's definition, so it refuses it
/// by its version rather than failing the whole message.
#[test]
fn a_hub_provider_of_another_shape_is_refused_by_its_version() {
    let first = json!({
        "version": FIRST_PROVIDER_SHAPE,
        "slug": DEFINED_PROVIDER,
        "name": DEFINED_PROVIDER,
        "protocol": DEFINED_PROTOCOL,
        "base_url": DEFINED_BASE_URL,
        "models": [DEFINED_MODEL],
    });

    let read: HubProvider = serde_json::from_value(first).unwrap();
    let older: FirstProvider =
        serde_json::from_value(serde_json::to_value(defined_provider()).unwrap()).unwrap();

    assert_eq!(read.problem(), Some(REFUSED_VERSION));
    assert_eq!(
        (older.version, older.slug.as_str(), older.models.len()),
        (HUB_PROVIDER_VERSION, DEFINED_PROVIDER, 0)
    );
}

fn lent_endpoint() -> HubEndpoint {
    HubEndpoint {
        version: HUB_ENDPOINT_VERSION,
        class: ModelClass::Decisions,
        name: LENT_ENDPOINT.into(),
        protocol: LENT_PROTOCOL.into(),
        base_url: DEFINED_BASE_URL.into(),
        model: DEFINED_MODEL.into(),
        dimensions: None,
        images: None,
        allow_http: false,
        keyed: true,
        origin: Some(LEASED_ORIGIN.into()),
    }
}

/// A node that reads no origin, as one from before origins does, names
/// the same digest in its key's lease, and an endpoint's origin reads back
/// as the hub sent it.
#[test]
fn an_endpoints_origin_stays_out_of_its_digest() {
    let mut wire = serde_json::to_value(lent_endpoint()).unwrap();
    let read: HubEndpoint = serde_json::from_value(wire.clone()).unwrap();
    wire.as_object_mut().unwrap().remove(ORIGIN_FIELD);
    let without: HubEndpoint = serde_json::from_value(wire).unwrap();

    assert_eq!(read, lent_endpoint());
    assert_eq!(without.origin, None);
    assert_eq!(without.digest(), lent_endpoint().digest());
}

/// A model endpoint's class names its key's lease, and the wire spells it
/// as `providers.toml` names its table.
#[test_case(ModelClass::Decisions, "decisions" ; "decisions")]
#[test_case(ModelClass::Embeddings, "embeddings" ; "embeddings")]
fn a_model_class_is_spelled_as_its_table(class: ModelClass, table: &str) {
    assert_eq!(class.as_str(), table);
    assert_eq!(ModelClass::of(table), Some(class));
    assert_eq!(serde_json::to_value(class).unwrap(), table);
}

#[test_case(|_| {}, None ; "within_bounds")]
#[test_case(|lent| lent.version += 1, Some(REFUSED_VERSION) ; "newer_shape")]
#[test_case(|lent| lent.name = "Tunnel".into(), Some(REFUSED_ENDPOINT_NAME) ; "uppercase_name")]
#[test_case(|lent| lent.name = String::new(), Some(REFUSED_ENDPOINT_NAME) ; "empty_name")]
#[test_case(|lent| lent.base_url = "https://user:sk@ninfer.example.com/v1".into(), Some(REFUSED_BASE_URL) ; "credentials_in_url")]
#[test_case(|lent| lent.base_url = format!("{DEFINED_BASE_URL}?key=sk"), Some(REFUSED_BASE_URL) ; "query_in_url")]
#[test_case(|lent| lent.base_url = format!("{DEFINED_BASE_URL}#sk"), Some(REFUSED_BASE_URL) ; "fragment_in_url")]
#[test_case(|lent| lent.model = String::new(), Some(REFUSED_DEFINITION) ; "no_model")]
#[test_case(|lent| lent.model = "m".repeat(MAX_HUB_MODEL_ID_CHARS + 1), Some(REFUSED_DEFINITION) ; "long_model")]
fn a_node_takes_a_hub_endpoint_only_within_bounds(
    change: fn(&mut HubEndpoint),
    expected: Option<&str>,
) {
    let mut lent = lent_endpoint();
    change(&mut lent);

    assert_eq!(lent.problem(), expected);
}

/// A definition's digest moves with each field a node calls with, so a
/// key lease named by it never goes to another address or model.
#[test_case(|lent| lent.base_url = format!("{DEFINED_BASE_URL}/moved") ; "base_url")]
#[test_case(|lent| lent.model = format!("{DEFINED_MODEL}-next") ; "model")]
#[test_case(|lent| lent.protocol = "anthropic".into() ; "protocol")]
#[test_case(|lent| lent.allow_http = true ; "allow_http")]
#[test_case(|lent| lent.keyed = false ; "keyed")]
#[test_case(|lent| lent.dimensions = Some(1) ; "dimensions")]
fn a_hub_endpoint_digest_moves_with_its_definition(change: fn(&mut HubEndpoint)) {
    let mut changed = lent_endpoint();
    change(&mut changed);

    assert_eq!(lent_endpoint().digest(), lent_endpoint().digest());
    assert_ne!(changed.digest(), lent_endpoint().digest());
}

fn lent_mcp() -> HubMcpServer {
    HubMcpServer {
        version: HUB_MCP_VERSION,
        name: LENT_MCP.into(),
        url: LENT_MCP_URL.into(),
        timeout: LENT_MCP_TIMEOUT_MS,
        auth: HubMcpAuth::None,
        allow_private: false,
        headers: Vec::new(),
        sign_in: None,
        url_hidden: false,
        url_mark: None,
        unknown: BTreeMap::new(),
    }
}

fn lent_variable() -> HubVariable {
    HubVariable {
        id: LENT_VARIABLE_ID.into(),
        name: LENT_VARIABLE_NAME.into(),
        label: LENT_VARIABLE_LABEL.into(),
        kind: HubVariableKind::Secret,
        digest: LENT_URL_MARK.into(),
    }
}

fn signed_in_mcp(lent: &mut HubMcpServer) {
    lent.auth = HubMcpAuth::Oauth;
    lent.sign_in = Some(LENT_SIGN_IN.to_owned());
}

fn hidden_mcp(lent: &mut HubMcpServer) {
    lent.url_hidden = true;
    lent.url_mark = Some(LENT_URL_MARK.to_owned());
}

fn keyed_mcp(headers: &[&str]) -> impl Fn(&mut HubMcpServer) {
    let headers: Vec<String> = headers.iter().map(|&name| name.to_owned()).collect();
    move |lent| {
        lent.auth = HubMcpAuth::Headers;
        lent.headers.clone_from(&headers);
    }
}

#[test_case(|_| {}, None ; "within_bounds")]
#[test_case(|lent| lent.version += 1, Some(REFUSED_VERSION) ; "newer_shape")]
#[test_case(|lent| lent.name = "is sues".into(), Some(REFUSED_MCP_NAME) ; "space_in_name")]
#[test_case(|lent| lent.name = String::new(), Some(REFUSED_MCP_NAME) ; "empty_name")]
#[test_case(|lent| lent.url = "file:///etc/passwd".into(), Some(REFUSED_BASE_URL) ; "file_url")]
#[test_case(|lent| lent.url = "https://user:sk@mcp.example.com/mcp".into(), Some(REFUSED_BASE_URL) ; "credentials_in_url")]
#[test_case(|lent| lent.url = format!("{LENT_MCP_URL}?key=sk"), Some(REFUSED_BASE_URL) ; "query_in_url")]
#[test_case(|lent| lent.url = format!("{LENT_MCP_URL}#sk"), Some(REFUSED_BASE_URL) ; "fragment_in_url")]
#[test_case(|lent| lent.url = format!("{LENT_MCP_URL}/{}", "v".repeat(MAX_HUB_PROVIDER_URL_CHARS)), Some(REFUSED_BASE_URL) ; "long_url")]
#[test_case(|lent| lent.timeout = 0, Some(REFUSED_DEFINITION) ; "no_timeout")]
#[test_case(|lent| lent.timeout = MAX_HUB_MCP_TIMEOUT_MS + 1, Some(REFUSED_DEFINITION) ; "long_timeout")]
#[test_case(|lent| drop(lent.unknown.insert(UNKNOWN_MCP_FIELD.into(), Value::Bool(true))), Some(REFUSED_DEFINITION) ; "unknown_field")]
#[test_case(|lent| keyed_mcp(&[LEASED_HEADER, "x-org"])(lent), None ; "headers_in_order")]
#[test_case(|lent| keyed_mcp(&["x-org", LEASED_HEADER])(lent), Some(REFUSED_DEFINITION) ; "headers_out_of_order")]
#[test_case(|lent| keyed_mcp(&[LEASED_HEADER, "x-api-key"])(lent), Some(REFUSED_DEFINITION) ; "header_named_twice")]
#[test_case(|lent| keyed_mcp(&["X Api"])(lent), Some(REFUSED_DEFINITION) ; "header_not_a_token")]
#[test_case(|lent| keyed_mcp(&[])(lent), Some(REFUSED_DEFINITION) ; "headers_auth_without_headers")]
#[test_case(|lent| lent.headers = vec![LEASED_HEADER.into()], Some(REFUSED_DEFINITION) ; "headers_without_headers_auth")]
#[test_case(|lent| { lent.auth = HubMcpAuth::Headers; lent.headers = (0..=MAX_HUB_MCP_HEADERS).map(|index| format!("x-{index:02}")).collect() }, Some(REFUSED_DEFINITION) ; "too_many_headers")]
#[test_case(|lent| keyed_mcp(&["Authorization", "Cookie"])(lent), None ; "authorization_and_cookie")]
#[test_case(|lent| keyed_mcp(&["Host"])(lent), Some(REFUSED_DEFINITION) ; "host")]
#[test_case(|lent| keyed_mcp(&["content-length"])(lent), Some(REFUSED_DEFINITION) ; "content_length")]
#[test_case(|lent| keyed_mcp(&["Transfer-Encoding"])(lent), Some(REFUSED_DEFINITION) ; "transfer_encoding")]
#[test_case(|lent| keyed_mcp(&["Connection"])(lent), Some(REFUSED_DEFINITION) ; "connection")]
#[test_case(|lent| keyed_mcp(&["Proxy-Authorization"])(lent), Some(REFUSED_DEFINITION) ; "proxy_authorization")]
#[test_case(|lent| keyed_mcp(&["Mcp-Session-Id"])(lent), Some(REFUSED_DEFINITION) ; "the_transports_own")]
#[test_case(signed_in_mcp, None ; "a_named_sign_in")]
#[test_case(|lent| { signed_in_mcp(lent); lent.auth = HubMcpAuth::None }, Some(REFUSED_DEFINITION) ; "a_sign_in_without_oauth")]
#[test_case(|lent| { signed_in_mcp(lent); lent.sign_in = Some("a b".into()) }, Some(REFUSED_DEFINITION) ; "a_sign_in_out_of_shape")]
#[test_case(|lent| { signed_in_mcp(lent); lent.sign_in = Some("a".repeat(MAX_HUB_MCP_SIGN_IN_CHARS + 1)) }, Some(REFUSED_DEFINITION) ; "a_long_sign_in")]
#[test_case(hidden_mcp, None ; "a_hidden_url_with_its_mark")]
#[test_case(|lent| lent.url_hidden = true, Some(REFUSED_DEFINITION) ; "a_hidden_url_without_a_mark")]
#[test_case(|lent| { hidden_mcp(lent); lent.url_hidden = false }, Some(REFUSED_DEFINITION) ; "a_mark_without_a_hidden_url")]
#[test_case(|lent| { hidden_mcp(lent); lent.url_mark = Some("a".repeat(HUB_MCP_URL_MARK_CHARS - 1)) }, Some(REFUSED_DEFINITION) ; "a_short_mark")]
#[test_case(|lent| { hidden_mcp(lent); lent.url_mark = Some(format!("{}/", "a".repeat(HUB_MCP_URL_MARK_CHARS - 1))) }, Some(REFUSED_DEFINITION) ; "a_mark_out_of_shape")]
fn a_node_takes_a_hub_mcp_server_only_within_bounds(
    change: fn(&mut HubMcpServer),
    expected: Option<&str>,
) {
    let mut lent = lent_mcp();
    change(&mut lent);

    assert_eq!(lent.problem(), expected);
}

/// A field this build does not read survives decoding, so the node
/// refuses the definition instead of running what it half read.
#[test]
fn a_hub_mcp_server_keeps_a_field_it_does_not_read() {
    let mut encoded = serde_json::to_value(lent_mcp()).unwrap();
    encoded[UNKNOWN_MCP_FIELD] = Value::Bool(true);

    let decoded: HubMcpServer = serde_json::from_value(encoded).unwrap();

    assert_eq!(decoded.problem(), Some(REFUSED_DEFINITION));
}

/// A lent MCP server's digest moves with each field a node sends with, so
/// a lease named by it never goes to another address.
#[test_case(|lent| lent.url = format!("{LENT_MCP_URL}/moved") ; "url")]
#[test_case(|lent| lent.timeout += 1 ; "timeout")]
#[test_case(|lent| lent.auth = HubMcpAuth::Oauth ; "auth")]
#[test_case(|lent| lent.allow_private = true ; "allow_private")]
#[test_case(|lent| keyed_mcp(&[LEASED_HEADER])(lent) ; "headers")]
#[test_case(signed_in_mcp ; "sign_in")]
#[test_case(hidden_mcp ; "hidden_url")]
fn a_hub_mcp_server_digest_moves_with_its_definition(change: fn(&mut HubMcpServer)) {
    let mut changed = lent_mcp();
    change(&mut changed);

    assert_eq!(lent_mcp().digest(), lent_mcp().digest());
    assert_ne!(changed.digest(), lent_mcp().digest());
}

/// A hidden URL's digest moves with its mark and holds nothing of the URL
/// itself, so nobody who sees the digest learns the URL.
#[test]
fn a_hidden_url_reaches_the_digest_only_through_its_mark() {
    let mut hidden = lent_mcp();
    hidden_mcp(&mut hidden);
    let mut elsewhere = hidden.clone();
    elsewhere.url = format!("{LENT_MCP_URL}/moved");
    let mut remarked = hidden.clone();
    remarked.url_mark = Some("b".repeat(HUB_MCP_URL_MARK_CHARS));

    assert_eq!(elsewhere.digest(), hidden.digest());
    assert_ne!(remarked.digest(), hidden.digest());
}

/// A hidden URL prints as a placeholder, so a debug line never shows it.
#[test_case(false, true ; "shown_url")]
#[test_case(true, false ; "hidden_url")]
fn a_hub_mcp_server_prints_its_url_unless_hidden(hidden: bool, shows_url: bool) {
    let mut lent = lent_mcp();
    if hidden {
        hidden_mcp(&mut lent);
    }

    let printed = format!("{lent:?}");

    assert_eq!(printed.contains(LENT_MCP_URL), shows_url, "{printed}");
}

#[test_case("Bearer sk-1", true ; "a_token")]
#[test_case("a\tb c", true ; "spaces_and_tabs")]
#[test_case("a\r\nHost: b", false ; "a_line_break")]
#[test_case("", false ; "empty")]
#[test_case("caf\u{e9}", false ; "not_ascii")]
fn a_lent_header_value_is_one_http_carries_as_sent(value: &str, takes: bool) {
    assert_eq!(header_value_takes(value), takes);
}

#[test_case(1, true ; "a_short_token")]
#[test_case(MAX_CONTROL_MESSAGE, false ; "a_token_as_long_as_a_message")]
fn a_lease_grant_fits_only_within_one_control_message(length: usize, fits: bool) {
    let grant = LeaseGrant::Access {
        access: LeasedSecret::new("a".repeat(length)),
        expires_ms: 0,
        account_id: None,
    };

    assert_eq!(grant.fits(), fits);
}

#[test]
fn inventory_is_atomic_bounded_and_excludes_private_sessions() {
    let session = inventory_session(INVENTORY_TITLE, None);
    let mut inventory = Inventory::default();
    let chunk = Message::Inventory {
        revision: Counter(1),
        part: Counter(0),
        last: false,
        sessions: vec![session.clone()],
    };
    assert!(inventory.push(&chunk).unwrap().is_none());
    let last = Message::Inventory {
        revision: Counter(1),
        part: Counter(1),
        last: true,
        sessions: vec![session.clone()],
    };
    assert_eq!(inventory.push(&last).unwrap().unwrap().1.len(), 2);
    let mut private = session.clone();
    private.private = true;
    assert!(inventory_of(private).encode().is_err());
    let mut inventory = Inventory::default();
    for part in 0..MAX_INVENTORY_ENTRIES {
        let chunk = Message::Inventory {
            revision: Counter(2),
            part: Counter(part as u64),
            last: false,
            sessions: vec![session.clone()],
        };
        inventory.push(&chunk).unwrap();
    }
    let overflow = Message::Inventory {
        revision: Counter(2),
        part: Counter(MAX_INVENTORY_ENTRIES as u64),
        last: true,
        sessions: vec![session],
    };
    assert!(matches!(
        inventory.push(&overflow),
        Err(LinkError::Oversized)
    ));
}

#[test_case("1", true; "decimal_string")]
#[test_case("01", false; "leading_zero")]
#[test_case("-1", false; "negative")]
fn counters_have_canonical_wire_strings(text: &str, valid: bool) {
    assert_eq!(
        serde_json::from_value::<Counter>(text.into()).is_ok(),
        valid
    );
    assert!(serde_json::from_value::<Counter>(1.into()).is_err());
}

fn hub_pin(id: &str) -> HubPin {
    HubPin {
        id: id.into(),
        url: TEST_ADDRESS.into(),
        url_kind: AddressKind::Direct,
        addresses: vec![HubAddress {
            url: TEST_ADDRESS.into(),
            kind: AddressKind::Direct,
        }],
        label: String::new(),
        identity: NodeIdentity::generate().unwrap().public().clone(),
        state: TrustState::Active,
        created_at: NOW_MS,
        expires_at: None,
        revoked_at: None,
        removed_at: None,
        management: Default::default(),
    }
}

#[test_case(""; "direct")]
#[test_case("&via=connect"; "connect")]
fn invitation_address_kind_round_trips(via: &str) {
    let identity = NodeIdentity::generate().unwrap();
    let invitation = Invitation::generate(
        Url::parse(TEST_ADDRESS).unwrap(),
        identity.public().fingerprint(),
    )
    .unwrap();
    let text = format!("{}{via}", invitation.pairing_url());
    let parsed = Invitation::parse(&text).unwrap();
    assert_eq!(parsed.pairing_url(), text);
    assert_eq!(
        parsed.kind(),
        if via.is_empty() {
            &AddressKind::Direct
        } else {
            &AddressKind::Connect
        }
    );
    assert_eq!(parsed.dial_address().scheme(), "wss");
    assert_eq!(parsed.dial_address().path(), "/link");
}

#[test_case("&other=connect"; "unknown_key")]
#[test_case("&via=other"; "unknown_kind")]
#[test_case("&via=connect&via=connect"; "duplicate_kind")]
fn invitation_refuses_unknown_address_hints(hint: &str) {
    let identity = NodeIdentity::generate().unwrap();
    let invitation = Invitation::generate(
        Url::parse(TEST_ADDRESS).unwrap(),
        identity.public().fingerprint(),
    )
    .unwrap();
    assert!(matches!(
        Invitation::parse(&format!("{}{hint}", invitation.pairing_url())),
        Err(LinkError::Invitation)
    ));
}

#[test_case(false, AddressKind::Direct; "missing_addresses")]
#[test_case(true, AddressKind::Direct; "empty_addresses")]
#[test_case(true, AddressKind::Connect; "withdrawn_connect_address")]
fn old_hub_pin_loads_one_direct_address_and_keeps_url(empty: bool, kind: AddressKind) {
    let directory = private_tempdir().unwrap();
    let mut pin = hub_pin(CONTROLLER);
    pin.url_kind = kind.clone();
    pin.addresses[0].kind = kind;
    let trust = HubTrust::open(directory.path()).unwrap();
    trust.pair(&pin).unwrap();
    let mut encoded = serde_json::to_value(&pin).unwrap();
    if empty {
        encoded["addresses"] = json!([]);
    } else {
        encoded.as_object_mut().unwrap().remove("addresses");
    }
    let path = directory.path().join("link/hubs.json");
    std::fs::write(
        &path,
        serde_json::to_vec(&json!({"version": 1, "hubs": [encoded]})).unwrap(),
    )
    .unwrap();
    let loaded = trust.list().unwrap().pop().unwrap();
    assert_eq!(loaded.addresses, pin.addresses);
    assert_eq!(loaded.url_kind, pin.url_kind);
    trust.save(&loaded).unwrap();
    let saved: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(saved["hubs"][0]["url"], TEST_ADDRESS);
    let legacy: LegacyHubRegistry = serde_json::from_value(saved.clone()).unwrap();
    assert_eq!(legacy.version, crate::trust::HUBS_VERSION);
    assert_eq!(legacy.hubs[0].url, TEST_ADDRESS);
    assert_eq!(legacy.hubs[0].identity, pin.identity);
    assert_eq!(
        saved["hubs"][0]["addresses"],
        serde_json::to_value(pin.addresses).unwrap()
    );
}

#[test_case(false; "old_hello_ack")]
#[test_case(true; "empty_addresses")]
fn hello_ack_accepts_old_shape(empty: bool) {
    let mut value = json!({"type": "hello_ack", "link_version": WIRE_VERSION, "features": [], "link_epoch": "1"});
    if empty {
        value["addresses"] = json!([]);
    }
    let Message::HelloAck(ack) = serde_json::from_value(value).unwrap() else {
        panic!()
    };
    assert!(ack.addresses.is_empty());
    assert_eq!(ack.link_epoch, Counter(1));
}

/// Runs `write` until no other writer holds the hubs file's lock.
fn when_unlocked<T>(write: impl Fn() -> Result<T>) -> T {
    loop {
        match write() {
            Err(LinkError::Storage(PrivateFileError::Busy)) => thread::yield_now(),
            written => return written.unwrap(),
        }
    }
}

#[test]
fn removing_a_hub_never_pinned_keeps_the_others() {
    let directory = private_tempdir().unwrap();
    let trust = HubTrust::open(directory.path()).unwrap();
    let kept = hub_pin(KEPT_HUB);
    trust.pair(&kept).unwrap();

    assert!(!trust.remove(REMOVED_HUB).unwrap());
    assert_eq!(trust.list().unwrap(), vec![kept]);
}

#[tokio::test]
async fn a_node_pairs_again_with_a_hub_it_removed_after_revoking() {
    timeout(DEADLINE, async {
        let fixture = Fixture::new();
        let (node, _hub) = fixture.pair(&TransportCase::Memory).await.unwrap();
        let hub = node.peer_identity().clone();
        fixture.trust.revoke(&hub.ed25519_public, NOW_MS).unwrap();
        let again =
            Invitation::generate(Url::parse(TEST_ADDRESS).unwrap(), hub.fingerprint()).unwrap();
        fixture
            .authority
            .invitations
            .lock()
            .unwrap()
            .insert(&again, Instant::now())
            .unwrap();

        assert!(fixture.trust.remove(&hub.node_id().to_string()).unwrap());
        let frames = memory_pair();
        futures::try_join!(
            Session::pair(frames.0, &fixture.node, &again, &fixture.trust, NOW_MS),
            fixture.acceptor.accept(frames.1)
        )
        .unwrap();

        let pins = fixture.trust.list().unwrap();
        assert_eq!(pins.len(), 1);
        assert_eq!(pins[0].authorize(NOW_MS).unwrap(), &hub);
    })
    .await
    .unwrap();
}

#[test]
fn removing_a_hub_while_another_writer_saves_keeps_every_other_pin() {
    let directory = private_tempdir().unwrap();
    let saver = HubTrust::open(directory.path()).unwrap();
    let remover = HubTrust::open(directory.path()).unwrap();
    let kept: Vec<HubPin> = (0..CONCURRENT_WRITES)
        .map(|index| hub_pin(&format!("{KEPT_HUB}-{index}")))
        .collect();
    let removed = hub_pin(REMOVED_HUB);
    let barrier = Barrier::new(2);

    thread::scope(|scope| {
        scope.spawn(|| {
            barrier.wait();
            for pin in &kept {
                when_unlocked(|| saver.pair(pin));
            }
        });
        scope.spawn(|| {
            barrier.wait();
            for _ in 0..CONCURRENT_WRITES {
                when_unlocked(|| remover.pair(&removed));
                assert!(when_unlocked(|| remover.remove(&removed.id)));
            }
        });
    });

    let stored: BTreeSet<String> = saver
        .list()
        .unwrap()
        .into_iter()
        .map(|pin| pin.id)
        .collect();
    assert_eq!(stored, kept.into_iter().map(|pin| pin.id).collect());
}

#[cfg(unix)]
#[test]
fn persisted_identity_and_hubs_are_private_and_versioned() {
    use std::{
        fs,
        os::unix::fs::{MetadataExt, symlink},
    };
    let directory = private_tempdir().unwrap();
    let identity = NodeIdentity::load_or_create(directory.path()).unwrap();
    assert_eq!(
        identity.public(),
        NodeIdentity::load_or_create(directory.path())
            .unwrap()
            .public()
    );
    identity.public().verify().unwrap();
    let key_path = directory.path().join("link/node-key.json");
    assert_eq!(fs::metadata(&key_path).unwrap().mode() & 0o777, 0o600);
    let trust = HubTrust::open(directory.path()).unwrap();
    let pin = HubPin {
        id: "hub".into(),
        url: TEST_ADDRESS.into(),
        url_kind: AddressKind::Direct,
        addresses: vec![HubAddress {
            url: TEST_ADDRESS.into(),
            kind: AddressKind::Direct,
        }],
        label: "test hub".into(),
        identity: identity.public().clone(),
        state: TrustState::Pending,
        created_at: NOW_MS,
        expires_at: None,
        revoked_at: None,
        removed_at: None,
        management: Default::default(),
    };
    trust.pair(&pin).unwrap();
    assert_eq!(trust.list().unwrap(), vec![pin.clone()]);
    assert_eq!(
        fs::metadata(directory.path().join("link/hubs.json"))
            .unwrap()
            .mode()
            & 0o777,
        0o600
    );
    trust.revoke(&pin.identity.ed25519_public, NOW_MS).unwrap();
    assert!(trust.save(&pin).is_err());
    assert!(trust.list().unwrap()[0].authorize(NOW_MS).is_err());
    let mut json: serde_json::Value =
        serde_json::from_slice(&fs::read(&key_path).unwrap()).unwrap();
    json["version"] = 2.into();
    fs::write(&key_path, serde_json::to_vec(&json).unwrap()).unwrap();
    assert!(matches!(
        NodeIdentity::load_or_create(directory.path()),
        Err(LinkError::StoreVersion { .. })
    ));
    fs::write(&key_path, b"broken-json").unwrap();
    assert!(matches!(
        NodeIdentity::load_or_create(directory.path()),
        Err(LinkError::CorruptStore(_))
    ));
    fs::remove_file(&key_path).unwrap();
    symlink("other", &key_path).unwrap();
    assert!(NodeIdentity::load_or_create(directory.path()).is_err());
}

#[test]
fn invitation_round_trip_redacts_dial_and_rejects_duplicate_fields() {
    let fixture = Fixture::new();
    let url = fixture.invitation.pairing_url();
    let parsed = Invitation::parse(&url).unwrap();
    assert_eq!(parsed.psk().unwrap(), fixture.invitation.psk().unwrap());
    assert_eq!(parsed.locator, fixture.invitation.locator);
    assert!(parsed.dial_address().fragment().is_none());
    assert!(Invitation::parse(&format!("{url}&v=1")).is_err());
    let mut bad_binding = fixture.node.public().clone();
    bad_binding.x25519_public = Encoded([0; 32]);
    assert!(bad_binding.verify().is_err());
}

struct ManualClock {
    now: Mutex<Instant>,
    timers: Mutex<Vec<(Instant, Waker)>>,
    registered: AtomicWaker,
}

impl ManualClock {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            now: Mutex::new(Instant::now()),
            timers: Mutex::default(),
            registered: AtomicWaker::new(),
        })
    }
    fn advance(&self, duration: Duration) {
        *self.now.lock().unwrap() += duration;
        for (_, waker) in self.timers.lock().unwrap().drain(..) {
            waker.wake();
        }
    }

    async fn wait_for_timer(&self, duration: Duration) {
        poll_fn(|cx| {
            self.registered.register(cx.waker());
            let expected = *self.now.lock().unwrap() + duration;
            if self
                .timers
                .lock()
                .unwrap()
                .iter()
                .any(|(deadline, _)| *deadline == expected)
            {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
    }
}

impl Clock for Arc<ManualClock> {
    fn now(&self) -> Instant {
        *self.now.lock().unwrap()
    }
    fn until(&self, deadline: Instant) -> BoxFuture<'_, ()> {
        Box::pin(poll_fn(move |cx| {
            if self.now() >= deadline {
                Poll::Ready(())
            } else {
                let mut timers = self.timers.lock().unwrap();
                if !timers
                    .iter()
                    .any(|(time, waker)| *time == deadline && waker.will_wake(cx.waker()))
                {
                    timers.push((deadline, cx.waker().clone()));
                }
                drop(timers);
                self.registered.wake();
                Poll::Pending
            }
        }))
    }
}

#[test_case(TransportCase::Memory; "memory")]
#[cfg_attr(unix, test_case(TransportCase::Unix; "unix"))]
#[test_case(TransportCase::WebSocket; "websocket")]
#[tokio::test]
async fn heartbeat_closes_the_real_driver_without_sleeping(transport: TransportCase) {
    timeout(DEADLINE, async {
        let fixture = Fixture::new();
        let (node, hub) = fixture.pair(&transport).await.unwrap();
        let node_options = options(&node.local);
        let hub_options = options(&hub.local);
        let clock = ManualClock::new();
        let (node, mut node_driver) =
            Link::start_with_clock(node, node_options, Box::new(clock.clone())).unwrap();
        let (hub, mut hub_driver) = Link::start(hub, hub_options).unwrap();
        let ready = async { futures::try_join!(node.ready(), hub.ready()).unwrap() };
        match select(
            Box::pin(ready),
            Box::pin(join(&mut node_driver, &mut hub_driver)),
        )
        .await
        {
            Either::Left(_) => {}
            Either::Right(_) => panic!("drivers ended before hello"),
        }
        poll_fn(|cx| {
            assert!(Pin::new(&mut node_driver).poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        clock.advance(LIVENESS_TIMEOUT);
        assert!(matches!(
            node_driver.await,
            Err(LinkError::Closed(CloseCode::LinkLost))
        ));
        assert!(matches!(
            node.control().recv().await,
            Err(LinkError::Closed(CloseCode::LinkLost))
        ));
    })
    .await
    .unwrap();
}

#[test_case(TransportCase::Memory; "memory")]
#[cfg_attr(unix, test_case(TransportCase::Unix; "unix"))]
#[test_case(TransportCase::WebSocket; "websocket")]
#[tokio::test]
async fn mismatched_hello_never_admits_data(transport: TransportCase) {
    timeout(DEADLINE, async {
        let mismatches: [fn(&mut Hello); 10] = [
            |hello| {
                hello.required_features.insert(MISSING_FEATURE.into());
            },
            |hello| hello.native_version = Some(NATIVE_PROTOCOL + 1),
            |hello| hello.link_versions = BTreeSet::from([PRE_CHANGED_WIRE_VERSION]),
            |hello| hello.link_versions = BTreeSet::from([PRE_MAIL_WIRE_VERSION]),
            |hello| hello.link_versions = BTreeSet::from([PRE_LOCAL_CONTROL_WIRE_VERSION]),
            |hello| hello.link_versions = BTreeSet::from([PRE_MANAGEMENT_WIRE_VERSION]),
            |hello| hello.link_versions = BTreeSet::from([PRE_LENT_VARIABLES_WIRE_VERSION]),
            |hello| hello.link_versions = BTreeSet::from([PRE_NODE_ID_WIRE_VERSION]),
            |hello| hello.link_versions = BTreeSet::from([PRE_PROVIDER_ACCOUNTS_WIRE_VERSION]),
            |hello| hello.link_versions = BTreeSet::from([PRE_PROVIDER_ORIGIN_WIRE_VERSION]),
        ];
        for mismatch in mismatches {
            let fixture = Fixture::new();
            let (node, hub) = fixture.pair(&transport).await.unwrap();
            let node_options = options(&node.local);
            let mut hub_options = options(&hub.local);
            mismatch(&mut hub_options.hello);
            let (node, node_driver) = Link::start(node, node_options).unwrap();
            let (hub, hub_driver) = Link::start(hub, hub_options).unwrap();
            let running = Running {
                node,
                hub,
                node_driver: tokio::spawn(node_driver),
                hub_driver: tokio::spawn(hub_driver),
            };
            let (node, hub) = futures::join!(running.node.ready(), running.hub.ready());
            assert!(node.is_err());
            assert!(matches!(
                hub,
                Err(LinkError::Closed(CloseCode::VersionMismatch))
            ));
            assert!(
                running
                    .node
                    .open(OpenHeader::new(
                        ChannelKind::Acp,
                        REQUEST.into(),
                        CONTROLLER.into()
                    ))
                    .await
                    .is_err()
            );
        }
    })
    .await
    .unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn local_enrollment_requires_same_identity_verified_uid_and_policy() {
    use crate::transport::UnixTransport;
    use tokio::net::UnixStream;
    timeout(DEADLINE, async {
        let directory = private_tempdir().unwrap();
        let hub = NodeIdentity::load_or_create(directory.path()).unwrap();
        let node = NodeIdentity::load_or_create(directory.path()).unwrap();
        let acceptor = Acceptor::new(hub, Arc::new(Authority::default()));
        let adapter = UnixTransport {
            verify_uid: |_| Ok(()),
        };
        let (left, right) = UnixStream::pair().unwrap();
        let (node, hub) = futures::try_join!(
            Session::local(adapter.local(left).await.unwrap(), &node, true),
            acceptor.accept_local(adapter.local(right).await.unwrap(), true)
        )
        .unwrap();
        assert_eq!(node.peer, hub.peer);
        let running = running(node, hub).await;
        let _ = channel_pair(&running.node, &running.hub).await;
        let (left, right) = UnixStream::pair().unwrap();
        assert!(
            acceptor
                .accept_local(adapter.local(left).await.unwrap(), false)
                .await
                .is_err()
        );
        let denied = UnixTransport {
            verify_uid: |_| Err(LinkError::Closed(CloseCode::PolicyDenied)),
        };
        assert!(denied.local(right).await.is_err());
        let other = NodeIdentity::generate().unwrap();
        let (left, right) = UnixStream::pair().unwrap();
        let (node, hub) = futures::join!(
            Session::local(adapter.local(left).await.unwrap(), &other, true),
            acceptor.accept_local(adapter.local(right).await.unwrap(), true)
        );
        assert!(node.is_err());
        assert!(hub.is_err());
    })
    .await
    .unwrap();
}

#[test]
fn expired_invitations_and_failed_redemption_are_not_successful() {
    let fixture = Fixture::new();
    let now = Instant::now();
    let mut invitations: Invitations = Invitations::new();
    invitations.insert(&fixture.invitation, now).unwrap();
    let failed: Result<()> = invitations.redeem(&fixture.invitation.locator, now, |_| {
        Err(LinkError::Authentication)
    });
    assert!(failed.is_err());
    assert!(invitations.lookup(&fixture.invitation.locator, now).is_ok());
    assert!(
        invitations
            .lookup(
                &fixture.invitation.locator,
                now + crate::invitation::INVITATION_TTL
            )
            .is_err()
    );
}

#[test_case(TransportCase::Memory; "memory")]
#[cfg_attr(unix, test_case(TransportCase::Unix; "unix"))]
#[test_case(TransportCase::WebSocket; "websocket")]
#[tokio::test]
async fn fin_and_reset_without_advisory_are_failures(transport: TransportCase) {
    timeout(DEADLINE, async {
        for send_fin in [false, true] {
            let fixture = Fixture::new();
            let (node, hub) = fixture.pair(&transport).await.unwrap();
            let clock = ManualClock::new();
            let running = running_with_clock(node, hub, Box::new(clock.clone())).await;
            let (mut node, mut hub) = channel_pair(&running.node, &running.hub).await;
            hub.close().await.unwrap();
            assert_eq!(node.read(&mut [0; 1]).await.unwrap(), 0);
            let (mut raw, mut node) = futures::try_join!(
                async {
                    let mut raw = running.hub.raw_stream().await?;
                    write_json(
                        &mut raw,
                        &OpenHeader::new(ChannelKind::Acp, REQUEST.into(), CONTROLLER.into()),
                        MAX_HANDSHAKE,
                    )
                    .await?;
                    let response: serde_json::Value = read_json(&mut raw, MAX_HANDSHAKE).await?;
                    assert_eq!(response["type"], "opened");
                    Ok::<_, LinkError>(raw)
                },
                async {
                    let (_, responder) = running.node.accept().await?;
                    responder.accept().await
                }
            )
            .unwrap();
            if send_fin {
                raw.close().await.unwrap();
            }
            drop(raw);
            let mut buffer = [0; 1];
            let mut read = Box::pin(node.read(&mut buffer));
            match select(
                Box::pin(clock.wait_for_timer(HANDSHAKE_DEADLINE)),
                read.as_mut(),
            )
            .await
            {
                Either::Left(_) => {}
                Either::Right(_) => {
                    panic!("unadvised EOF must wait for the bounded close-advisory deadline")
                }
            }
            clock.advance(HANDSHAKE_DEADLINE);
            assert!(read.await.is_err());
            assert!(node.read(&mut buffer).await.is_err());
        }
    })
    .await
    .unwrap();
}

/// A link closed on its own side tells its peer it ended normally, and
/// ends its transport cleanly rather than dropping it, which a transport
/// over QUIC would otherwise reset with what it holds.
#[test_case(TransportCase::Memory; "memory")]
#[cfg_attr(unix, test_case(TransportCase::Unix; "unix"))]
#[test_case(TransportCase::WebSocket; "websocket")]
#[tokio::test]
async fn a_link_closed_here_tells_its_peer_and_ends_its_transport_cleanly(
    transport: TransportCase,
) {
    timeout(DEADLINE, async {
        let fixture = Fixture::new();
        let (node, mut hub) = fixture.pair(&transport).await.unwrap();
        let node_options = options(&node.local);
        let (link, driver) = Link::start(node, node_options).unwrap();

        link.close(CloseCode::Normal);
        let ended = driver.await;

        assert!(matches!(ended, Err(LinkError::Closed(CloseCode::Normal))));
        let heard: Vec<Result<Bytes>> = hub.records.by_ref().collect().await;
        let [.., Ok(last), Err(end)] = &heard[..] else {
            panic!("{heard:?}");
        };
        assert_eq!(&last[..], NORMAL_GO_AWAY);
        assert!(
            matches!(end, LinkError::Closed(CloseCode::LinkLost)),
            "{end:?}"
        );
    })
    .await
    .unwrap();
}

/// What became of a link's frames: whether they closed, and whether a read
/// of them failed.
#[derive(Default)]
struct FramesWatch {
    closed: AtomicBool,
    failed: AtomicBool,
}

struct WatchedFrames {
    inner: Frames,
    watch: Arc<FramesWatch>,
}

impl WatchedFrames {
    fn boxed(inner: Frames, watch: &Arc<FramesWatch>) -> Frames {
        Box::new(Self {
            inner,
            watch: Arc::clone(watch),
        })
    }
}

impl Stream for WatchedFrames {
    type Item = Result<Bytes>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let next = ready!(Pin::new(&mut self.inner).poll_next(cx));
        if matches!(next, Some(Err(_))) {
            self.watch.failed.store(true, Ordering::SeqCst);
        }
        Poll::Ready(next)
    }
}

impl Sink<Bytes> for WatchedFrames {
    type Error = LinkError;
    fn poll_ready(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<()>> {
        Pin::new(&mut self.inner).poll_ready(cx)
    }
    fn start_send(mut self: Pin<&mut Self>, record: Bytes) -> Result<()> {
        Pin::new(&mut self.inner).start_send(record)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<()>> {
        ready!(Pin::new(&mut self.inner).poll_close(cx))?;
        self.watch.closed.store(true, Ordering::SeqCst);
        Poll::Ready(Ok(()))
    }
}

/// A running link whose control writer waits idle when it is closed here
/// still takes the close as its own: it closes its transport, and its peer
/// sees the link end without a failed read.
#[test_case(TransportCase::Memory; "memory")]
#[cfg_attr(unix, test_case(TransportCase::Unix; "unix"))]
#[test_case(TransportCase::WebSocket; "websocket")]
#[tokio::test]
async fn a_running_link_closed_here_closes_its_transport(transport: TransportCase) {
    timeout(DEADLINE, async {
        let fixture = Fixture::new();
        let (node, hub) = transport.pair().await.unwrap();
        let (node_watch, hub_watch) = (Arc::default(), Arc::default());
        let (node, hub) = fixture
            .pair_frames((
                WatchedFrames::boxed(node, &node_watch),
                WatchedFrames::boxed(hub, &hub_watch),
            ))
            .await
            .unwrap();
        let mut running = running(node, hub).await;

        running.node.close(CloseCode::Normal);
        let ended = (&mut running.node_driver).await.unwrap();
        let _ = (&mut running.hub_driver).await;

        assert!(matches!(ended, Err(LinkError::Closed(CloseCode::Normal))));
        assert!(node_watch.closed.load(Ordering::SeqCst));
        assert!(!hub_watch.failed.load(Ordering::SeqCst));
    })
    .await
    .unwrap();
}

#[derive(Clone, Copy)]
enum Parked {
    Reading,
    Writing,
}

/// A channel parked on a read, or on a write its peer never reads, wakes
/// with the close code once its link is closed here, though the link's
/// graceful close leaves its stream asleep.
#[test_case(Parked::Reading; "reading")]
#[test_case(Parked::Writing; "writing")]
#[tokio::test]
async fn a_parked_channel_wakes_when_its_link_is_closed_here(parked: Parked) {
    let fixture = Fixture::new();
    let (node, hub) = fixture.pair(&TransportCase::Memory).await.unwrap();
    let running = running(node, hub).await;
    let (mut channel, _unread) = channel_pair(&running.node, &running.hub).await;
    let written = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&written);
    let waiting = tokio::spawn(async move {
        match parked {
            Parked::Reading => channel.read(&mut [0; 1]).await,
            Parked::Writing => write_until_it_fails(&mut channel, &counted).await,
        }
    });
    let mut seen = None;
    while seen != Some(written.load(Ordering::SeqCst)) {
        seen = Some(written.load(Ordering::SeqCst));
        let message = Message::PolicyAck {
            revision: Counter(5),
        };
        running.node.control().send(message.clone()).unwrap();
        assert_eq!(running.hub.control().recv().await.unwrap(), message);
    }
    assert!(!waiting.is_finished());

    running.node.close(CloseCode::Revoked);
    let woken = within(BEFORE_THE_CLOSE_DEADLINE, PARKED_AFTER_THE_CLOSE, waiting).await;

    assert_eq!(close_code(woken.unwrap()), Some(CloseCode::Revoked));
}

/// Writes to `channel` until a write fails, counting what it wrote in
/// `written`.
async fn write_until_it_fails(channel: &mut Channel, written: &AtomicUsize) -> io::Result<usize> {
    let block = vec![0; MAX_PLAINTEXT];
    loop {
        channel.write_all(&block).await?;
        written.fetch_add(block.len(), Ordering::SeqCst);
    }
}

/// Frames whose close never finishes, as a peer that stopped reading
/// leaves them.
struct UnclosableFrames(Frames);

impl Stream for UnclosableFrames {
    type Item = Result<Bytes>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.0).poll_next(cx)
    }
}

impl Sink<Bytes> for UnclosableFrames {
    type Error = LinkError;
    fn poll_ready(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<()>> {
        Pin::new(&mut self.0).poll_ready(cx)
    }
    fn start_send(mut self: Pin<&mut Self>, record: Bytes) -> Result<()> {
        Pin::new(&mut self.0).start_send(record)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<()>> {
        Poll::Pending
    }
}

/// A link closed here whose transport never finishes closing still ends,
/// once the close deadline passes.
#[tokio::test]
async fn a_link_whose_transport_never_closes_ends_at_the_close_deadline() {
    let fixture = Fixture::new();
    let (node, hub) = memory_pair();
    let (node, _hub) = fixture
        .pair_frames((Box::new(UnclosableFrames(node)), hub))
        .await
        .unwrap();
    let node_options = options(&node.local);
    let clock = ManualClock::new();
    let (link, driver) =
        Link::start_with_clock(node, node_options, Box::new(clock.clone())).unwrap();
    let mut driver = Box::pin(driver);

    link.close(CloseCode::Normal);
    let waited = select(
        Box::pin(clock.wait_for_timer(CLOSE_DEADLINE)),
        driver.as_mut(),
    );
    if let Either::Right(_) = within(BEFORE_THE_CLOSE_DEADLINE, NO_CLOSE_DEADLINE, waited).await {
        panic!("{ENDED_BEFORE_THE_CLOSE_DEADLINE}");
    }
    clock.advance(CLOSE_DEADLINE);
    let ended = within(
        BEFORE_THE_CLOSE_DEADLINE,
        OUTLIVED_THE_CLOSE_DEADLINE,
        driver,
    )
    .await;

    assert!(matches!(ended, Err(LinkError::Closed(CloseCode::Normal))));
}

/// Why `read` failed, as the link error it carries.
fn close_code(read: io::Result<usize>) -> Option<CloseCode> {
    read.err()?
        .get_ref()?
        .downcast_ref::<LinkError>()
        .map(LinkError::close_code)
}

/// `waited`'s output, or a panic with `failure` once `bound` passes. The
/// bound is polled first, unlike `timeout`, so a future that finishes only
/// because the bound's own wake polled it again still fails.
async fn within<F: Future + Unpin>(bound: Duration, failure: &str, waited: F) -> F::Output {
    match select(Box::pin(tokio::time::sleep(bound)), waited).await {
        Either::Left(_) => panic!("{failure} within {bound:?}"),
        Either::Right((output, _)) => output,
    }
}

/// A read waiting out the close deadline for an advisory ends as soon as
/// its link closes, with the error any later read of that link gets.
#[tokio::test]
async fn a_read_awaiting_a_close_advisory_ends_once_its_link_is_lost() {
    let fixture = Fixture::new();
    let (node, hub) = fixture.pair(&TransportCase::Memory).await.unwrap();
    let running = running_with_clock(node, hub, Box::new(ManualClock::new())).await;
    let (mut node, hub) = channel_pair(&running.node, &running.hub).await;
    let awaiting = awaiting_close_advisory(node.id());
    let mut buffer = [0; 1];

    drop(hub);
    let mut read = Box::pin(node.read(&mut buffer));
    if let Either::Right(_) = select(awaiting, read.as_mut()).await {
        panic!("{ENDED_UNADVISED}");
    }
    running.hub_driver.abort();
    let ended = within(BEFORE_THE_CLOSE_DEADLINE, NEVER_WOKEN, read).await;

    assert_eq!(close_code(ended), Some(CloseCode::LinkLost));
    assert_eq!(
        close_code(node.read(&mut buffer).await),
        Some(CloseCode::LinkLost)
    );
}

/// A link's driver drops its streams before it marks the link closed, so a
/// read can see its stream end while the link is open and find the link
/// closed by the time it would wait. It fails as lost, not as unadvised.
#[tokio::test]
async fn a_read_whose_link_closes_as_it_begins_awaiting_an_advisory_fails_as_lost() {
    let fixture = Fixture::new();
    let (node, hub) = fixture.pair(&TransportCase::Memory).await.unwrap();
    let running = running_with_clock(node, hub, Box::new(ManualClock::new())).await;
    let (mut node, hub) = channel_pair(&running.node, &running.hub).await;
    let link = running.node.clone();
    on_awaiting_close_advisory(node.id(), move || link.close(CloseCode::LinkLost));
    let mut buffer = [0; 1];

    drop(hub);
    let ended = within(
        BEFORE_THE_CLOSE_DEADLINE,
        NEVER_WOKEN,
        node.read(&mut buffer),
    )
    .await;

    assert_eq!(close_code(ended), Some(CloseCode::LinkLost));
}

#[test]
fn memory_link_runs_without_a_tokio_runtime() {
    futures::executor::block_on(async {
        let fixture = Fixture::new();
        let (node, hub) = fixture.pair(&TransportCase::Memory).await.unwrap();
        let node_options = options(&node.local);
        let hub_options = options(&hub.local);
        let (node, node_driver) = Link::start(node, node_options).unwrap();
        let (hub, hub_driver) = Link::start(hub, hub_options).unwrap();
        let exchange = async {
            futures::try_join!(node.ready(), hub.ready()).unwrap();
            let (mut writer, mut reader) = channel_pair(&node, &hub).await;
            writer.write_all(PAYLOAD).await.unwrap();
            writer.close().await.unwrap();
            let mut bytes = Vec::new();
            reader.read_to_end(&mut bytes).await.unwrap();
            assert_eq!(bytes, PAYLOAD);
        };
        assert!(matches!(
            select(Box::pin(exchange), Box::pin(join(node_driver, hub_driver))).await,
            Either::Left(_)
        ));
    });
}

#[test_case(ChannelKind::Acp; "acp")]
#[test_case(ChannelKind::Mail; "mail")]
#[test_case(ChannelKind::Memory; "memory")]
#[test_case(ChannelKind::Library; "library")]
#[test_case(ChannelKind::Projects; "projects")]
#[test_case(ChannelKind::Firewall; "firewall")]
#[test_case(ChannelKind::Agent; "agent")]
#[tokio::test]
async fn stream_limit_keeps_control_available_and_revocation_wakes_readers(kind: ChannelKind) {
    timeout(DEADLINE, async {
        let fixture = Fixture::new();
        let (node, hub) = fixture.pair(&TransportCase::Memory).await.unwrap();
        let mut running = running(node, hub).await;
        let mut streams = Vec::new();
        for _ in 0..crate::MAX_DATA_STREAMS {
            streams.push(channel_pair_kind(&running.node, &running.hub, kind.clone()).await);
        }
        assert!(matches!(
            running
                .node
                .open(OpenHeader::new(kind, REQUEST.into(), CONTROLLER.into()))
                .await,
            Err(LinkError::Closed(CloseCode::SlowConsumer))
        ));
        let message = Message::PolicyAck {
            revision: Counter(3),
        };
        running.node.control().send(message.clone()).unwrap();
        assert_eq!(running.hub.control().recv().await.unwrap(), message);
        running.node.close(CloseCode::Revoked);
        assert!(matches!(
            (&mut running.node_driver).await.unwrap(),
            Err(LinkError::Closed(CloseCode::Revoked))
        ));
        for (mut node, mut hub) in streams {
            assert!(node.read(&mut [0; 1]).await.is_err());
            assert!(hub.read(&mut [0; 1]).await.is_err());
        }
    })
    .await
    .unwrap();
}
