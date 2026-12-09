//! A hub opens a `native` channel to a session its node shows, addressed by
//! the node's key and the session's id, and the node serves it as its host
//! joined it. Every other address, and every other protocol version, is
//! refused before the host hears of it. Only a hub that offers `native` is
//! told which sessions the node's own store saved.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use axum::extract::Request;
use axum::response::{IntoResponse, Response};
use caudra_agent::native::NATIVE_PROTOCOL_VERSION;
use caudra_link::control::{Control, Counter, Hello, Holder, Message, ProcessKind};
#[cfg(unix)]
use caudra_link::identity::Locator;
use caudra_link::identity::random_id;
use caudra_link::invitation::INVITATION_TTL;
use caudra_link::transport::memory_pair;
use caudra_link::{
    Channel, ChannelKind, CloseCode, HubTrust, Invitation, Link, LinkError, LinkOptions,
    NodeIdentity, OpenHeader, Session,
};
use caudra_storage::StateDir;
use caudra_storage::id::{ItemId, SessionId};
use caudra_storage::sessions::{Session as StoredSession, SessionDatabase, SessionName};
use futures_lite::io::{AsyncReadExt, AsyncWriteExt, copy};
use futures_util::FutureExt;
use futures_util::future::{self, BoxFuture};
use http::StatusCode;
use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::test_case;
use tokio::sync::oneshot;
use tokio::time;
use url::Url;

use super::{Agent, CWD, FIRST_EPOCH, MODEL, NoSessions, WAIT, WEBSOCKET_SCHEME, link_hub};
use crate::acp_socket::{NativeJoin, NativeServing};
use crate::link::channels::{
    HostedSessions, NodeSession, Relayed, Served, SessionSource, serve_link,
};
use crate::link::moves::Moves;
use crate::link::registry::Grant;
use crate::link::{LINK_PATH, LiveNodePolicy, hello, now_ms};
use crate::node::{AcpClient, Node};
use crate::sessions::tests::Message as StoredMessage;
use crate::test_server::{no_status, private_dir, projects_of};

const HUB_ADDRESS: &str = "127.0.0.1:1";
const REQUEST: &str = "request";
const CONTROLLER: &str = "controller";
const ECHOED: &[u8] = b"frames both ways";
const NEVER_ANSWERED: &str = "the channel never answered";
const NEVER_ANNOUNCED: &str = "the node stopped announcing its sessions";
const FIRST_ASKED: &str = "0";
const SECOND_ASKED: &str = "1";
const LAST_ASKED: &str = "2";
const SAVED: &str = "saved";
const PROMPT: &str = "why does the node's test fail";
const NODE_TITLE: &str = "Fix the node's test";

/// A host that joins every session it is asked for, serving the client by
/// echoing what it sends, and notes each join.
#[derive(Default)]
pub(super) struct Echo(Mutex<Vec<(SessionId, String)>>);

impl Echo {
    pub(super) fn joined(&self) -> Vec<(SessionId, String)> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Node for Echo {
    fn connect_acp(&self, _: AcpClient) -> Option<oneshot::Receiver<CloseCode>> {
        None
    }

    fn http(&self, _: Request) -> BoxFuture<'static, Response> {
        future::ready(StatusCode::NO_CONTENT.into_response()).boxed()
    }

    fn join_native(
        &self,
        session: SessionId,
        controller: String,
        _read_only: bool,
    ) -> Option<NativeJoin> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((session, controller));
        let serving: NativeServing = Box::new(|input, mut output| {
            async move {
                let _ = copy(input, &mut output).await;
            }
            .boxed()
        });
        Some(future::ready(Ok(serving)).boxed())
    }
}

/// The one session the node shows its hub.
pub(super) struct Shown(pub(super) SessionId);

impl SessionSource for Shown {
    fn sessions(&self) -> Vec<NodeSession> {
        vec![NodeSession {
            id: self.0,
            name: SessionName::Untitled,
            project: String::new(),
            activity: None,
        }]
    }
}

/// One session titled by how often the node asked for it, so the node
/// announces an inventory each time it asks.
struct Retitled {
    id: SessionId,
    asked: AtomicUsize,
}

impl SessionSource for Retitled {
    fn sessions(&self) -> Vec<NodeSession> {
        vec![NodeSession {
            id: self.id,
            name: SessionName::Title(self.asked.fetch_add(1, Ordering::Relaxed).to_string()),
            project: String::new(),
            activity: None,
        }]
    }
}

/// A hub and a node linked over memory, the node serving `sessions` with
/// [`Echo`] as its host.
pub(super) struct NativeLink {
    pub(super) hub: Link,
    pub(super) node_key: String,
    /// The node's process, as its inventory names it.
    #[cfg(unix)]
    pub(super) instance: Locator,
    pub(super) host: Arc<Echo>,
    _state: [TempDir; 2],
}

impl NativeLink {
    async fn start(sessions: Arc<dyn SessionSource>) -> Self {
        Self::start_in(private_dir(), sessions, true, None, None).await
    }

    /// [`Self::start`] for a node that shows its hub the sessions of its
    /// TUIs `relayed` as its own too.
    #[cfg(unix)]
    pub(super) async fn relaying(sessions: Arc<dyn SessionSource>, relayed: Relayed) -> Self {
        Self::start_in(private_dir(), sessions, true, Some(relayed), None).await
    }

    /// [`Self::relaying`] for a node whose hubs reach it as `policy` lets
    /// them.
    #[cfg(unix)]
    pub(super) async fn relaying_under(
        sessions: Arc<dyn SessionSource>,
        relayed: Relayed,
        policy: LiveNodePolicy,
    ) -> Self {
        Self::start_in(private_dir(), sessions, true, Some(relayed), Some(policy)).await
    }

    /// Links a node of the state in `node_state` to a hub that offers
    /// `native` only when `hub_native`, under `policy` where it names one.
    async fn start_in(
        node_state: TempDir,
        sessions: Arc<dyn SessionSource>,
        hub_native: bool,
        relayed: Option<Relayed>,
        policy: Option<LiveNodePolicy>,
    ) -> Self {
        let hub_state = private_dir();
        let hub = link_hub(&hub_state.path().canonicalize().unwrap());
        let node_root = node_state.path().canonicalize().unwrap();
        let identity = NodeIdentity::load_or_create(&node_root).unwrap();
        let pins = HubTrust::open(&node_root).unwrap();
        let address = Url::parse(&format!("{WEBSOCKET_SCHEME}{HUB_ADDRESS}{LINK_PATH}")).unwrap();
        let invited = hub
            .invite(&[address], INVITATION_TTL, Grant::default())
            .await
            .unwrap();
        let invitation = Invitation::parse(&invited.urls[0]).unwrap();
        let (node_frames, hub_frames) = memory_pair();
        let (node_session, hub_session) = futures_util::try_join!(
            Session::pair(node_frames, &identity, &invitation, &pins, now_ms()),
            hub.accept(hub_frames),
        )
        .unwrap();
        let options = |hello| LinkOptions {
            addresses: Vec::new(),
            hello,
            link_epoch: Counter(FIRST_EPOCH),
            authorize: Arc::new(|_| Ok(())),
        };
        let instance = random_id().unwrap();
        let node_key = identity.public().node_id().to_string();
        let hub_key = node_session.peer_identity().clone();
        let (node_link, node_driver) = Link::start(
            node_session,
            options(hello(
                identity.public(),
                instance.clone(),
                ProcessKind::Headless,
            )),
        )
        .unwrap();
        let hub_hello = Hello {
            features: if hub_native {
                hub.hello.features.clone()
            } else {
                BTreeSet::new()
            },
            ..hub.hello.clone()
        };
        let (hub_link, hub_driver) = Link::start(hub_session, options(hub_hello)).unwrap();
        tokio::spawn(node_driver);
        tokio::spawn(hub_driver);
        let host = Arc::new(Echo::default());
        let served = Served {
            node: Arc::clone(&host) as _,
            sessions,
            holder: Holder {
                instance: instance.clone(),
                kind: ProcessKind::Headless,
            },
            projects: Arc::new(projects_of(&StateDir::from_path(node_root))),
            node_key: identity.public().node_id(),
            moves: Moves {
                instance: instance.clone(),
                tenures: Arc::default(),
                releases: None,
            },
            relayed,
        };
        let policy = policy.map(|policy| {
            let admitted = policy.snapshot().revision;
            (policy, admitted)
        });
        tokio::spawn(async move {
            serve_link(node_link, &hub_key, served, policy, None, None, None).await
        });
        Self {
            hub: hub_link,
            node_key,
            #[cfg(unix)]
            instance,
            host,
            _state: [hub_state, node_state],
        }
    }

    async fn open(
        &self,
        session: Option<String>,
        native_version: Option<u32>,
    ) -> Result<Channel, LinkError> {
        let header = OpenHeader {
            session,
            native_version,
            ..OpenHeader::new(ChannelKind::Native, REQUEST.into(), CONTROLLER.into())
        };
        time::timeout(WAIT, self.hub.open(header))
            .await
            .expect(NEVER_ANSWERED)
    }

    pub(super) fn address(&self, session: SessionId) -> Option<String> {
        Some(format!("{}/{session}", self.node_key))
    }
}

fn refusal(opened: Result<Channel, LinkError>) -> CloseCode {
    match opened {
        Ok(_) => panic!("the node opened a channel it should refuse"),
        Err(error) => error.close_code(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shown_session_opens_on_the_host_as_its_controller() {
    let shown = SessionId::generate();
    let link = NativeLink::start(Arc::new(Shown(shown))).await;

    let mut channel = link
        .open(link.address(shown), Some(NATIVE_PROTOCOL_VERSION))
        .await
        .unwrap();
    channel.write_all(ECHOED).await.unwrap();
    let mut echoed = vec![0; ECHOED.len()];
    time::timeout(WAIT, channel.read_exact(&mut echoed))
        .await
        .expect(NEVER_ANSWERED)
        .unwrap();

    assert_eq!(echoed, ECHOED);
    assert_eq!(link.host.joined(), vec![(shown, CONTROLLER.to_owned())]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_guessed_private_id_is_refused_before_the_host_hears_of_it() {
    let link = NativeLink::start(Arc::new(NoSessions)).await;

    let refused = link
        .open(
            link.address(SessionId::generate()),
            Some(NATIVE_PROTOCOL_VERSION),
        )
        .await;

    assert_eq!(refusal(refused), CloseCode::PolicyDenied);
    assert!(link.host.joined().is_empty());
}

#[test_case(None ; "none")]
#[test_case(Some(NATIVE_PROTOCOL_VERSION + 1) ; "a_later_one")]
#[tokio::test(flavor = "multi_thread")]
async fn a_mismatched_native_version_is_refused_over_the_link(native_version: Option<u32>) {
    let shown = SessionId::generate();
    let link = NativeLink::start(Arc::new(Shown(shown))).await;

    let refused = link.open(link.address(shown), native_version).await;

    assert_eq!(refusal(refused), CloseCode::VersionMismatch);
    assert!(link.host.joined().is_empty());
}

/// A hub that offers no `native` may predate [`Message::Saved`], so only
/// one that offers it is told the sessions the node's store saved, each
/// once, after the inventory that lists it.
#[test_case(true, &[FIRST_ASKED, SAVED, SECOND_ASKED, LAST_ASKED] ; "a_hub_offering_native_hears_it_once")]
#[test_case(false, &[FIRST_ASKED, SECOND_ASKED, LAST_ASKED] ; "any_other_hub_never_hears_it")]
#[tokio::test(flavor = "multi_thread")]
async fn a_session_the_nodes_store_saved_is_told(hub_native: bool, expected: &[&str]) {
    let session = StoredSession::<StoredMessage, Value, Value>::new(MODEL, CWD);
    let node_state = private_dir();
    // Held open as a running node holds its store, so the node's readers
    // share it instead of waiting for it whole.
    let mut store = SessionDatabase::open_state(&StateDir::from_path(
        node_state.path().canonicalize().unwrap(),
    ))
    .unwrap();
    store.save(&session, None).unwrap();
    let source = Retitled {
        id: session.id,
        asked: AtomicUsize::default(),
    };
    let link = NativeLink::start_in(node_state, Arc::new(source), hub_native, None, None).await;

    let mut control = link.hub.control();
    let mut heard = Vec::new();
    while heard.last().is_none_or(|last| last != LAST_ASKED) {
        match time::timeout(WAIT, control.recv())
            .await
            .expect(NEVER_ANNOUNCED)
            .unwrap()
        {
            Message::Inventory { sessions, .. } => {
                heard.extend(sessions.into_iter().map(|announced| announced.title));
            }
            Message::Saved { session: told } if told == session.id.to_string() => {
                heard.push(SAVED.to_owned());
            }
            Message::Saved { session: told } => heard.push(told),
            _ => {}
        }
    }

    assert_eq!(heard, expected);
}

/// Reads what the node tells the hub on `control` until an inventory names
/// `session` `title`, else by the first line of its first prompt, `prompt`.
async fn announced_as(
    control: &mut Control,
    session: SessionId,
    title: &str,
    prompt: Option<&str>,
) {
    let session = session.to_string();
    time::timeout(WAIT, async {
        loop {
            if let Message::Inventory { sessions, .. } = control.recv().await.unwrap()
                && sessions.iter().any(|announced| {
                    announced.session == session
                        && announced.title == title
                        && announced.prompt.as_deref() == prompt
                })
            {
                return;
            }
        }
    })
    .await
    .expect(NEVER_ANNOUNCED);
}

/// A node names each session it holds as its own store does as it
/// announces, so the hub hears a title saved after the session appeared,
/// and a title derived from the first prompt as that prompt.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_announces_each_session_as_its_store_names_it() {
    let node_state = private_dir();
    let state = StateDir::from_path(node_state.path().canonicalize().unwrap());
    let mut store = SessionDatabase::open_state(&state).unwrap();
    let mut session = StoredSession::<StoredMessage, Value, Value>::new(MODEL, CWD);
    store.save(&session, None).unwrap();
    let source = HostedSessions::new(Agent::holding(session.id), no_status(), state);
    let link = NativeLink::start_in(node_state, Arc::new(source), true, None, None).await;
    let mut control = link.hub.control();
    announced_as(&mut control, session.id, "", None).await;

    session.replace_messages(vec![prompt(PROMPT)]);
    session.update_title_if_default();
    store.save(&session, None).unwrap();
    announced_as(&mut control, session.id, "", Some(PROMPT)).await;

    session.set_title(NODE_TITLE.to_owned());
    store.save(&session, None).unwrap();
    announced_as(&mut control, session.id, NODE_TITLE, None).await;
}

fn prompt(text: &str) -> StoredMessage {
    serde_json::from_value(json!({
        "id": ItemId::generate().to_string(),
        "type": "user",
        "text": text,
        "origin": "turn",
    }))
    .unwrap()
}
