use std::collections::BTreeSet;
use std::fs::Permissions;
use std::io::{self, PipeReader, PipeWriter};
use std::os::unix::fs::PermissionsExt;
use std::process;
use std::sync::Arc;

use caudra_agent::native::NATIVE_PROTOCOL_VERSION;
use caudra_link::control::{Counter, Hello, Policy, ProcessKind};
use caudra_link::identity::{Locator, random_id};
use caudra_link::transport::memory_pair;
use caudra_link::{
    Acceptor, Channel, ChannelKind, HubAuthenticator, HubPin, HubTrust, Link, LinkError,
    LinkOptions, NodeIdentity, OpenHeader, PublicIdentity, Result as LinkResult, Session,
    TrustState, WIRE_VERSION,
};
use futures::future::BoxFuture;
use futures::io::{AsyncReadExt, AsyncWriteExt, copy};
use serde_json::Value;
use smol::{Async, Task, Timer, future};
use tempfile::TempDir;

use crate::test_support::FRAME_TIMEOUT;

pub(crate) const TRANSPORT_ENV: &str = "CAUDRA_ACP_TEST_TRANSPORT";
pub(crate) const TRANSPORTS: [&str; 2] = ["pipes", "link"];
const CONTROLLER: &str = "ACP test controller";
const REQUEST: &str = "ACP test channel";
const HUB: &str = "ACP test hub";
const HUB_URL: &str = "http://localhost/link";
const PRIVATE_MODE: u32 = 0o700;
const LINK_TIMEOUT: &str = "in-memory ACP link did not finish before its deadline";

pub(crate) fn enabled() -> bool {
    std::env::var(TRANSPORT_ENV).as_deref() == Ok(TRANSPORTS[1])
}

struct Authority(PublicIdentity);

impl HubAuthenticator for Authority {
    fn invitation<'a>(&'a self, _: &'a Locator) -> BoxFuture<'a, LinkResult<[u8; 32]>> {
        Box::pin(async { Err(LinkError::Authentication) })
    }

    fn commit_pair<'a>(
        &'a self,
        _: &'a Locator,
        _: &'a PublicIdentity,
    ) -> BoxFuture<'a, LinkResult<()>> {
        Box::pin(async { Err(LinkError::Authentication) })
    }

    fn authorize<'a>(&'a self, peer: &'a PublicIdentity) -> BoxFuture<'a, LinkResult<()>> {
        Box::pin(async move {
            if peer == &self.0 {
                Ok(())
            } else {
                Err(LinkError::Authentication)
            }
        })
    }
}

/// A link over memory, which runs until dropped.
pub(crate) struct MemoryLink {
    _node: Task<LinkResult<()>>,
    _hub: Task<LinkResult<()>>,
    _directory: TempDir,
}

fn options(identity: &PublicIdentity, process_kind: ProcessKind) -> LinkOptions {
    LinkOptions {
        addresses: Vec::new(),
        hello: Hello {
            node_key: identity.ed25519_public.clone(),
            noise_key: identity.x25519_public.clone(),
            instance: random_id().unwrap(),
            process_kind,
            pid: process::id(),
            app_version: env!("CARGO_PKG_VERSION").into(),
            link_versions: BTreeSet::from([WIRE_VERSION]),
            native_version: Some(NATIVE_PROTOCOL_VERSION),
            features: BTreeSet::from([ChannelKind::Native.as_str().to_owned()]),
            required_features: BTreeSet::new(),
            computer: None,
            computer_protocol: None,
            policy: Policy::default(),
            label: None,
            management: Default::default(),
            tenure: None,
        },
        link_epoch: Counter(1),
        authorize: Arc::new(|header| {
            if header.controller == CONTROLLER {
                Ok(())
            } else {
                Err(LinkError::Authentication)
            }
        }),
    }
}

impl MemoryLink {
    async fn channels() -> (Self, Channel, Channel) {
        Self::opened(OpenHeader::new(
            ChannelKind::Acp,
            REQUEST.into(),
            CONTROLLER.into(),
        ))
        .await
    }

    /// A link whose hub opened `header`'s channel, which the node accepted: the hub's end,
    /// then the node's.
    async fn opened(header: OpenHeader) -> (Self, Channel, Channel) {
        let node = NodeIdentity::generate().unwrap();
        let hub = NodeIdentity::generate().unwrap();
        let directory = tempfile::Builder::new()
            .permissions(Permissions::from_mode(PRIVATE_MODE))
            .tempdir()
            .unwrap();
        let trust = HubTrust::open(directory.path()).unwrap();
        trust
            .pair(&HubPin {
                id: HUB.into(),
                url: HUB_URL.into(),
                url_kind: Default::default(),
                addresses: Vec::new(),
                label: HUB.into(),
                identity: hub.public().clone(),
                state: TrustState::Active,
                created_at: 0,
                expires_at: None,
                revoked_at: None,
                removed_at: None,
                management: Default::default(),
            })
            .unwrap();
        let acceptor = Acceptor::new(hub, Authority(node.public().clone()));
        let (node_frames, hub_frames) = memory_pair();
        let (node, hub) = futures::try_join!(
            Session::reconnect(node_frames, &node, &trust, HUB, 0),
            acceptor.accept(hub_frames),
        )
        .unwrap();
        let node_options = options(node.local_identity(), ProcessKind::Headless);
        let hub_options = options(hub.local_identity(), ProcessKind::Server);
        let (node, node_driver) = Link::start(node, node_options).unwrap();
        let (hub, hub_driver) = Link::start(hub, hub_options).unwrap();
        let running = Self {
            _node: smol::spawn(node_driver),
            _hub: smol::spawn(hub_driver),
            _directory: directory,
        };
        futures::try_join!(node.ready(), hub.ready()).unwrap();
        let kind = header.kind.clone();
        let (client, server) = futures::try_join!(hub.open(header), async {
            let (header, responder) = node.accept().await?;
            assert_eq!(header.kind, kind);
            responder.accept().await
        },)
        .unwrap();
        (running, client, server)
    }
}

/// A native channel across an in-memory link to `session`, opened by the hub's controller
/// [`CONTROLLER`]: the hub's end, then the node's, while the returned link runs.
pub(crate) fn native_channels(session: String) -> (MemoryLink, Channel, Channel) {
    smol::block_on(future::race(
        MemoryLink::opened(OpenHeader {
            session: Some(session),
            native_version: Some(NATIVE_PROTOCOL_VERSION),
            ..OpenHeader::new(ChannelKind::Native, REQUEST.into(), CONTROLLER.into())
        }),
        async {
            Timer::after(FRAME_TIMEOUT).await;
            panic!("{LINK_TIMEOUT}");
        },
    ))
}

pub(crate) fn roundtrip(value: &Value) -> Value {
    smol::block_on(future::race(
        async {
            let (_link, mut writer, mut reader) = MemoryLink::channels().await;
            let bytes = serde_json::to_vec(value).unwrap();
            let send = async {
                writer.write_all(&bytes).await?;
                writer.close().await
            };
            let read = async {
                let mut bytes = Vec::new();
                reader.read_to_end(&mut bytes).await?;
                Ok::<_, io::Error>(bytes)
            };
            let (_, bytes) = futures::try_join!(send, read).unwrap();
            serde_json::from_slice(&bytes).unwrap()
        },
        async {
            Timer::after(FRAME_TIMEOUT).await;
            panic!("{LINK_TIMEOUT}");
        },
    ))
}

pub(crate) fn bridge(
    client_in: PipeReader,
    client_out: PipeWriter,
    server_out: PipeReader,
    server_in: PipeWriter,
) -> Task<io::Result<()>> {
    smol::spawn(async move {
        let (_link, client, server) = future::race(MemoryLink::channels(), async {
            Timer::after(FRAME_TIMEOUT).await;
            panic!("{LINK_TIMEOUT}");
        })
        .await;
        futures::try_join!(
            relay(client_in, client_out, client),
            relay(server_out, server_in, server),
        )?;
        Ok(())
    })
}

async fn relay(input: PipeReader, output: PipeWriter, channel: Channel) -> io::Result<()> {
    let (mut reader, mut writer) = channel.split();
    let send = async {
        copy(Async::new(input)?, &mut writer).await?;
        writer.close().await
    };
    let receive = async {
        let mut output = Async::new(output)?;
        copy(&mut reader, &mut output).await?;
        output.close().await
    };
    futures::try_join!(send, receive)?;
    Ok(())
}
