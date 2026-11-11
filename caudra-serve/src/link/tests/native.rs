//! A hub opens a `native` channel to a session its node shows, addressed by
//! the node's key and the session's id, and the node serves it as its host
//! joined it. Every other address, and every other protocol version, is
//! refused before the host hears of it.

use std::sync::{Arc, Mutex, PoisonError};

use axum::extract::Request;
use axum::response::{IntoResponse, Response};
use caudra_agent::native::NATIVE_PROTOCOL_VERSION;
use caudra_link::control::{Counter, Holder, ProcessKind};
use caudra_link::identity::random_id;
use caudra_link::transport::memory_pair;
use caudra_link::{
    Channel, ChannelKind, CloseCode, HubTrust, Invitation, Link, LinkError, LinkOptions,
    NodeIdentity, OpenHeader, Session,
};
use caudra_storage::StateDir;
use caudra_storage::id::CaudraId;
use futures_lite::io::{AsyncReadExt, AsyncWriteExt, copy};
use futures_util::FutureExt;
use futures_util::future::{self, BoxFuture};
use http::StatusCode;
use tempfile::TempDir;
use test_case::test_case;
use tokio::sync::oneshot;
use tokio::time;
use url::Url;

use super::{FIRST_EPOCH, NoSessions, WAIT, WEBSOCKET_SCHEME, link_hub};
use crate::acp_socket::{NativeJoin, NativeServing};
use crate::link::channels::{NodeSession, Served, SessionSource, serve_link};
use crate::link::registry::node_id;
use crate::link::{LINK_PATH, hello, now_ms};
use crate::node::{AcpClient, Node};
use crate::test_server::{private_dir, projects_of};

const HUB_ADDRESS: &str = "127.0.0.1:1";
const REQUEST: &str = "request";
const CONTROLLER: &str = "controller";
const ECHOED: &[u8] = b"frames both ways";
const NEVER_ANSWERED: &str = "the channel never answered";

/// A host that joins every session it is asked for, serving the client by
/// echoing what it sends, and notes each join.
#[derive(Default)]
struct Echo(Mutex<Vec<(CaudraId, String)>>);

impl Echo {
    fn joined(&self) -> Vec<(CaudraId, String)> {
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

    fn join_native(&self, session: CaudraId, controller: String) -> Option<NativeJoin> {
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
struct Shown(CaudraId);

impl SessionSource for Shown {
    fn sessions(&self) -> Vec<NodeSession> {
        vec![NodeSession {
            id: self.0,
            title: String::new(),
            project: String::new(),
            state: None,
        }]
    }
}

/// A hub and a node linked over memory, the node serving `sessions` with
/// [`Echo`] as its host.
struct NativeLink {
    hub: Link,
    node_key: String,
    host: Arc<Echo>,
    _state: [TempDir; 2],
}

impl NativeLink {
    async fn start(sessions: Arc<dyn SessionSource>) -> Self {
        let (hub_state, node_state) = (private_dir(), private_dir());
        let hub = link_hub(&hub_state.path().canonicalize().unwrap());
        let node_root = node_state.path().canonicalize().unwrap();
        let identity = NodeIdentity::load_or_create(&node_root).unwrap();
        let pins = HubTrust::open(&node_root).unwrap();
        let address = Url::parse(&format!("{WEBSOCKET_SCHEME}{HUB_ADDRESS}{LINK_PATH}")).unwrap();
        let invited = hub.invite(&[address]).await.unwrap();
        let invitation = Invitation::parse(&invited.urls[0]).unwrap();
        let (node_frames, hub_frames) = memory_pair();
        let (node_session, hub_session) = futures_util::try_join!(
            Session::pair(node_frames, &identity, &invitation, &pins, now_ms()),
            hub.accept(hub_frames),
        )
        .unwrap();
        let options = |hello| LinkOptions {
            hello,
            link_epoch: Counter(FIRST_EPOCH),
            authorize: Arc::new(|_| Ok(())),
        };
        let instance = random_id().unwrap();
        let node_key = node_id(identity.public());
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
        let (hub_link, hub_driver) = Link::start(hub_session, options(hub.hello.clone())).unwrap();
        tokio::spawn(node_driver);
        tokio::spawn(hub_driver);
        let host = Arc::new(Echo::default());
        let served = Served {
            node: Arc::clone(&host) as _,
            sessions,
            holder: Holder {
                instance,
                kind: ProcessKind::Headless,
            },
            projects: Arc::new(projects_of(&StateDir::from_path(node_root))),
            node_key: node_key.clone(),
        };
        tokio::spawn(async move { serve_link(node_link, &hub_key, served, None, None).await });
        Self {
            hub: hub_link,
            node_key,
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

    fn address(&self, session: CaudraId) -> Option<String> {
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
    let shown = CaudraId::generate();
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
            link.address(CaudraId::generate()),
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
    let shown = CaudraId::generate();
    let link = NativeLink::start(Arc::new(Shown(shown))).await;

    let refused = link.open(link.address(shown), native_version).await;

    assert_eq!(refusal(refused), CloseCode::VersionMismatch);
    assert!(link.host.joined().is_empty());
}
