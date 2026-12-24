#[cfg(target_os = "linux")]
mod guest;
#[cfg(caudra_computers)]
mod local;
#[cfg(all(test, caudra_computers))]
mod samples;
#[cfg(caudra_computers)]
mod sessions;
#[cfg(caudra_computers)]
pub(crate) use sessions::ComputerTarget;
#[cfg(caudra_computers)]
pub(crate) use sessions::archives::{ArchiveAction, ArchiveView};
#[cfg(caudra_computers)]
pub(super) use sessions::live::LiveTurns;
#[cfg(caudra_computers)]
pub(crate) use sessions::live::{SessionAction, SessionRefusal, TurnView};
#[cfg(caudra_computers)]
mod tunnel;
#[cfg(target_os = "linux")]
pub use guest::managed_computer_node;
#[cfg(target_os = "linux")]
pub use sessions::ask::client::{AskError, ComputerAsk, ask_from_computer};
#[cfg(caudra_computers)]
pub(super) use tunnel::Forwarding;
#[cfg(caudra_computers)]
pub(crate) use tunnel::{RemoteAction, Review};

use std::sync::Arc;
use std::time::{Duration, Instant};

use caudra_link::control::{COMPUTER_NODE_FEATURE, Counter, ProcessKind};
use caudra_link::identity::{Locator, random_id};
use caudra_link::invitation::Invitations;
use caudra_link::transport::Frames;
use caudra_link::{
    Acceptor, COMPUTER_PROTOCOL_VERSION, CloseCode, ComputerInvitation, HubAuthenticator, Link,
    LinkError, LinkOptions, NodeId, PublicIdentity, Result, Session,
};
#[cfg(caudra_computers)]
use caudra_storage::computers::ComputerNode;
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use tokio::sync::Mutex;

#[cfg(caudra_computers)]
use super::LinkHub;
use super::registry::computers::{ComputerBinding, ComputerPermit};
use super::{Pairing, Trust, blocking, hello, now_ms};

const PAIR_LIMIT: Duration = Duration::from_secs(60);

fn options(session: &Session, binding: &ComputerBinding, kind: ProcessKind) -> Result<LinkOptions> {
    let (hub, guest) = match kind {
        ProcessKind::Headless => (session.peer_identity(), session.local_identity()),
        ProcessKind::Server => (session.local_identity(), session.peer_identity()),
        ProcessKind::Tui => return Err(LinkError::Authentication),
    };
    if hub.node_id() != binding.hub || [binding.host, binding.hub].contains(&guest.node_id()) {
        return Err(LinkError::Authentication);
    }
    let mut hello = hello(session.local_identity(), random_id()?, kind);
    hello.computer = Some(binding.clone());
    hello.computer_protocol = Some(COMPUTER_PROTOCOL_VERSION);
    hello.native_version = None;
    hello.features = [COMPUTER_NODE_FEATURE.to_owned()].into();
    hello.required_features.clone_from(&hello.features);
    let controller = binding.hub.to_string();
    Ok(LinkOptions {
        addresses: Vec::new(),
        hello,
        link_epoch: Counter(binding.boot),
        authorize: Arc::new(move |header| {
            if header.kind == COMPUTER_NODE_FEATURE && header.controller == controller {
                Ok(())
            } else {
                Err(LinkError::Closed(CloseCode::PolicyDenied))
            }
        }),
    })
}

async fn drive<F: Future<Output = Result<()>>>(
    session: Session,
    options: LinkOptions,
    ready: impl FnOnce(Link) -> F,
) -> Result<()> {
    let peer = match options.hello.process_kind {
        ProcessKind::Server => ProcessKind::Headless,
        ProcessKind::Headless => ProcessKind::Server,
        ProcessKind::Tui => return Err(LinkError::Authentication),
    };
    let boot = options.link_epoch;
    let (link, driver) = Link::start(session, options)?;
    tokio::select! {
        result = driver => result,
        result = async {
            let negotiated = link.ready().await?;
            if negotiated.peer.process_kind != peer || negotiated.selected.link_epoch != boot {
                return Err(LinkError::Authentication);
            }
            let mut control = link.control();
            tokio::select! {
                result = ready(link) => result,
                message = control.recv() => {
                    message?;
                    Err(LinkError::Closed(CloseCode::PolicyDenied))
                }
            }
        } => result,
    }
}

#[cfg(caudra_computers)]
impl LinkHub {
    pub(crate) fn local_computer_reserved(&self, node: &ComputerNode) -> Result<bool> {
        if node.host != self.own_id() || node.hub != node.host {
            return Err(LinkError::Authentication);
        }
        self.pairing
            .registry
            .has_computer(node.hub, node.host, node.computer, node.revision)
    }

    pub(crate) fn reserve_local_computer(&self, node: &ComputerNode, boot: u64) -> Result<()> {
        if self.local_computer_reserved(node)? {
            return Ok(());
        }
        self.pairing.registry.reserve_computer(
            &ComputerBinding {
                hub: node.hub,
                host: node.host,
                computer: node.computer,
                revision: node.revision,
                expires_at: node.expires_at,
                boot,
            },
            now_ms(),
        )
    }

    pub(crate) fn revoke_local_computer(&self, node: &ComputerNode) -> Result<()> {
        if node.host != self.own_id() || node.hub != node.host {
            return Err(LinkError::Authentication);
        }
        self.pairing
            .registry
            .revoke_computer_bindings(
                node.hub,
                node.host,
                &[(node.computer, node.revision)].into(),
                now_ms(),
            )
            .map(drop)
    }
}

pub(super) struct ComputerLink {
    pairing: Arc<Pairing>,
    permit: Arc<ComputerPermit>,
    invitation: Arc<Mutex<Invitations<()>>>,
}

impl ComputerLink {
    async fn serve<F: Future<Output = Result<()>>>(
        &self,
        session: Session,
        ready: impl FnOnce(Link) -> F,
    ) -> Result<()> {
        let binding = self.permit.check(now_ms())?;
        let options = options(&session, binding, ProcessKind::Server)?;
        tokio::select! {
            biased;
            () = self.permit.ended() => Err(LinkError::Closed(CloseCode::Revoked)),
            result = drive(session, options, ready) => result,
        }
    }

    pub(super) async fn new(
        pairing: Arc<Pairing>,
        binding: ComputerBinding,
        invitation: Option<&ComputerInvitation>,
    ) -> Result<Self> {
        let mut pending = Invitations::new();
        if let Some(invitation) = invitation {
            if invitation.hub_id() != binding.hub {
                return Err(LinkError::Authentication);
            }
            pending.grant_private(invitation, Instant::now(), PAIR_LIMIT, ())?;
        }
        let source = Arc::clone(&pairing);
        let permit = blocking(move || source.registry.computer_permit(binding, now_ms())).await??;
        Ok(Self {
            pairing,
            permit,
            invitation: Arc::new(Mutex::new(pending)),
        })
    }

    pub(super) async fn accept(
        &self,
        acceptor: &Acceptor<Trust>,
        host: NodeId,
        frames: Frames,
    ) -> Result<Session> {
        let binding = self.permit.check(now_ms())?;
        if binding.host != host || binding.hub != acceptor.identity().node_id() {
            return Err(LinkError::Authentication);
        }
        tokio::select! {
            biased;
            () = self.permit.ended() => Err(LinkError::Closed(CloseCode::Revoked)),
            result = acceptor.accept_with(frames, self) => result,
        }
    }
}

impl HubAuthenticator for ComputerLink {
    fn invitation<'a>(&'a self, locator: &'a Locator) -> BoxFuture<'a, Result<[u8; 32]>> {
        async move {
            self.permit.check(now_ms())?;
            self.invitation.lock().await.lookup(locator, Instant::now())
        }
        .boxed()
    }

    fn commit_pair<'a>(
        &'a self,
        locator: &'a Locator,
        peer: &'a PublicIdentity,
    ) -> BoxFuture<'a, Result<()>> {
        let pairing = Arc::clone(&self.pairing);
        let invitation = Arc::clone(&self.invitation);
        let permit = Arc::clone(&self.permit);
        let locator = locator.clone();
        let peer = peer.clone();
        async move {
            blocking(move || {
                invitation
                    .blocking_lock()
                    .redeem(&locator, Instant::now(), |()| {
                        pairing.registry.commit_guest(&permit, &peer, now_ms())
                    })
            })
            .await?
        }
        .boxed()
    }

    fn authorize<'a>(&'a self, peer: &'a PublicIdentity) -> BoxFuture<'a, Result<()>> {
        let pairing = Arc::clone(&self.pairing);
        let permit = Arc::clone(&self.permit);
        let peer = peer.clone();
        async move {
            blocking(move || {
                pairing
                    .registry
                    .authorize_computer(permit.check(now_ms())?, &peer, now_ms())?;
                permit.check(now_ms()).map(drop)
            })
            .await?
        }
        .boxed()
    }
}

#[cfg(test)]
mod tests {
    use std::future::pending;
    use std::sync::Arc;

    use caudra_link::control::{Counter, Hello, ProcessKind};
    use caudra_link::transport::memory_pair;
    use caudra_link::{
        Acceptor, ChannelKind, CloseCode, ComputerHub, ComputerInvitation, HubPins, HubTrust,
        LinkError, Management, NodeIdentity, OpenHeader, Session,
    };
    use caudra_storage::computers::ComputerNode;
    use caudra_storage::id::ComputerId;
    use test_case::test_case;
    #[cfg(caudra_computers)]
    use tokio::net::UnixListener;
    use tokio::sync::{Mutex, oneshot};
    use tokio::time::timeout;

    #[cfg(caudra_computers)]
    use super::sessions::ASK_SOCKET;
    use super::{
        COMPUTER_PROTOCOL_VERSION, ComputerBinding, ComputerLink, PAIR_LIMIT, Pairing, Trust,
        drive, now_ms, options,
    };
    use crate::link::registry::NodeRegistry;
    use crate::link::registry::computers::{ComputerConnection, WorkHost};
    use crate::test_server::private_dir;

    #[test_case(true; "revoke_during_connection")]
    #[test_case(false; "stop_during_connection")]
    #[tokio::test]
    async fn private_link_requires_matching_protocol_and_boot_until_disconnect(revoke: bool) {
        let root = private_dir();
        let guest_home = private_dir();
        let pairing = Arc::new(Pairing {
            registry: NodeRegistry::open(&root.path().canonicalize().unwrap()).unwrap(),
            invitations: Mutex::default(),
        });
        let acceptor = Acceptor::new(
            NodeIdentity::generate().unwrap(),
            Trust(Arc::clone(&pairing)),
        );
        let host = acceptor.identity().node_id();
        let binding = ComputerBinding {
            hub: host,
            host,
            computer: ComputerId::generate(),
            revision: 1,
            boot: 0,
            expires_at: None,
        };
        let registry = &pairing.registry;
        assert!(registry.activate_computer(&binding, now_ms()).is_err());
        registry.reserve_computer(&binding, now_ms()).unwrap();
        registry.stop_running_computer(&binding, now_ms()).unwrap();
        assert!(registry.activate_computer(&binding, now_ms()).unwrap());
        let invitation = ComputerInvitation::generate(acceptor.identity().fingerprint()).unwrap();
        let route = ComputerLink::new(Arc::clone(&pairing), binding.clone(), Some(&invitation))
            .await
            .unwrap();
        let keys = NodeIdentity::generate().unwrap();
        let pins = ComputerHub::open(&guest_home.path().canonicalize().unwrap(), host).unwrap();
        let (client, server) = memory_pair();
        let (guest, hub) = tokio::join!(
            Session::pair_computer(client, &keys, &invitation, &pins, now_ms()),
            route.accept(&acceptor, host, server)
        );
        let (guest, hub) = (guest.unwrap(), hub.unwrap());
        assert!(!registry.activate_computer(&binding, now_ms()).unwrap());
        let node = options(&guest, &binding, ProcessKind::Headless).unwrap();
        let server = options(&hub, &binding, ProcessKind::Server).unwrap();
        for kind in [
            ChannelKind::Http,
            ChannelKind::Acp,
            ChannelKind::Mail,
            ChannelKind::Native,
            ChannelKind::Agent,
        ] {
            let header = OpenHeader::new(kind, host.to_string(), host.to_string());
            assert!((node.authorize)(&header).is_err());
            assert!((server.authorize)(&header).is_err());
        }
        let mut header = OpenHeader::new(
            ChannelKind::ComputerSession,
            host.to_string(),
            host.to_string(),
        );
        assert!((node.authorize)(&header).is_ok());
        assert!((server.authorize)(&header).is_ok());
        header.controller = keys.public().node_id().to_string();
        assert!((node.authorize)(&header).is_err());
        assert!((server.authorize)(&header).is_err());
        let reject = |change: fn(&mut Hello)| {
            let mut changed = node.hello.clone();
            change(&mut changed);
            assert!(
                server
                    .hello
                    .negotiate(&changed, Counter(binding.boot))
                    .is_err()
            );
        };
        reject(|hello| hello.computer_protocol = Some(COMPUTER_PROTOCOL_VERSION + 1));
        reject(|hello| hello.computer_protocol = None);
        reject(|hello| hello.computer = None);
        reject(|hello| hello.computer.as_mut().unwrap().boot += 1);
        reject(|hello| {
            hello.computer.as_mut().unwrap().host =
                NodeIdentity::generate().unwrap().public().node_id()
        });
        reject(|hello| hello.required_features.clear());
        reject(|hello| {
            hello.features = ["computer_node_v1".into()].into();
            hello.required_features.clone_from(&hello.features);
        });
        reject(|hello| hello.policy.allow_new_sessions = true);
        reject(|hello| hello.management = Management::Managing);
        reject(|hello| {
            hello.features.insert(ChannelKind::Native.as_str().into());
        });
        let connected =
            || registry.connected_boot(host, host, binding.computer, binding.revision, now_ms());
        assert_eq!(connected(), None);
        let (node_tx, node_rx) = oneshot::channel();
        let (hub_tx, hub_rx) = oneshot::channel();
        let stop = async {
            node_rx.await.unwrap();
            hub_rx.await.unwrap();
            assert_eq!(connected(), Some(binding.boot));
            #[cfg(caudra_computers)]
            {
                let connection = route.permit.connection().unwrap();
                assert_eq!(connection.guest, keys.public().node_id());
                for (directory, allowed) in [
                    (".", true),
                    ("/", false),
                    ("../.caudra-managed", false),
                    ("missing", false),
                ] {
                    assert_eq!(
                        super::sessions::prepare(&connection.link, &binding, directory.into())
                            .await
                            .unwrap(),
                        allowed
                    );
                }
                super::sessions::history::tests::exchange(
                    &route.permit,
                    guest_home.path(),
                    root.path(),
                )
                .await;
            }
            if revoke {
                registry
                    .revoke_computer_bindings(
                        host,
                        host,
                        &[(binding.computer, binding.revision)].into(),
                        now_ms(),
                    )
                    .unwrap();
            } else {
                registry.stop_running_computer(&binding, now_ms()).unwrap();
            }
            assert_eq!(connected(), None);
        };
        let (_, result, ()) = timeout(PAIR_LIMIT, async {
            tokio::join!(
                drive(guest, node, |link| async {
                    node_tx.send(()).unwrap();
                    #[cfg(caudra_computers)]
                    return super::sessions::serve(
                        link,
                        guest_home.path().canonicalize().unwrap(),
                        guest_home.path().join("sessions"),
                        super::sessions::turn::guest::GuestTools::none(),
                        UnixListener::bind(guest_home.path().join(ASK_SOCKET)).unwrap(),
                    )
                    .await;
                    #[cfg(not(caudra_computers))]
                    {
                        drop(link);
                        pending().await
                    }
                }),
                route.serve(hub, |link| async {
                    let via = WorkHost::Local(ComputerNode {
                        computer: binding.computer,
                        hub: host,
                        host,
                        revision: binding.revision,
                        expires_at: None,
                        archive_sha256: [0; 32],
                        restart_revision: None,
                        restart_verified: false,
                    });
                    route.permit.publish(ComputerConnection {
                        link,
                        guest: keys.public().node_id(),
                        via,
                    })?;
                    hub_tx.send(()).unwrap();
                    pending().await
                }),
                stop
            )
        })
        .await
        .unwrap();
        assert!(matches!(result, Err(LinkError::Closed(CloseCode::Revoked))));
        assert!(registry.activate_computer(&binding, now_ms()).is_err());
    }

    #[test_case(true; "old_boot")]
    #[test_case(false; "ordinary_acceptor")]
    #[tokio::test]
    async fn pair_and_reconnect_only_on_the_bound_transport(stale: bool) {
        let home = private_dir();
        let state = private_dir();
        let path = home.path().canonicalize().unwrap();
        let pairing = Arc::new(Pairing {
            registry: NodeRegistry::open(&path).unwrap(),
            invitations: Mutex::default(),
        });
        let acceptor = Acceptor::new(
            NodeIdentity::generate().unwrap(),
            Trust(Arc::clone(&pairing)),
        );
        let host = acceptor.identity().node_id();
        let id = host.to_string();
        let binding = ComputerBinding {
            hub: host,
            host,
            computer: ComputerId::generate(),
            revision: 1,
            boot: 1,
            expires_at: None,
        };
        pairing
            .registry
            .enable_computer(&binding, now_ms())
            .unwrap();
        let first = ComputerInvitation::generate(acceptor.identity().fingerprint()).unwrap();
        let original = ComputerLink::new(Arc::clone(&pairing), binding.clone(), Some(&first))
            .await
            .unwrap();
        let invitation = ComputerInvitation::generate(acceptor.identity().fingerprint()).unwrap();
        let route = ComputerLink::new(Arc::clone(&pairing), binding.clone(), Some(&invitation))
            .await
            .unwrap();
        assert!(original.permit.check(now_ms()).is_err());
        let guest = NodeIdentity::generate().unwrap();
        let wrong = ComputerInvitation::generate(guest.public().fingerprint()).unwrap();
        assert!(
            ComputerLink::new(Arc::clone(&pairing), binding.clone(), Some(&wrong))
                .await
                .is_err()
        );
        let state_dir = state.path().canonicalize().unwrap();
        let pins = ComputerHub::open(&state_dir, host).unwrap();
        for endpoint in [&original, &route] {
            let (client, server) = memory_pair();
            let (node, hub) = tokio::join!(
                Session::pair_computer(client, &guest, &first, &pins, now_ms()),
                endpoint.accept(&acceptor, host, server)
            );
            assert!(node.is_err() && hub.is_err());
        }
        let invitation = ComputerInvitation::decode(invitation.encode().as_slice()).unwrap();
        let (client, server) = memory_pair();
        let (node, hub) = tokio::join!(
            Session::pair_computer(client, &guest, &invitation, &pins, now_ms()),
            route.accept(&acceptor, host, server)
        );
        assert_eq!(node.unwrap().peer_identity(), acceptor.identity());
        assert_eq!(hub.unwrap().peer_identity(), guest.public());
        let pins = ComputerHub::open(&state_dir, host).unwrap();
        let pin = pins.load_pin(&id).await.unwrap().unwrap();
        assert_eq!(pin.management, Management::Operational);
        assert!(pin.url.is_empty() && pin.addresses.is_empty());
        assert!(
            HubTrust::open(&state_dir)
                .unwrap()
                .list()
                .unwrap()
                .is_empty()
        );
        assert!(pairing.registry.list().unwrap().is_empty());
        let (client, server) = memory_pair();
        let (node, hub) = tokio::join!(
            Session::reconnect(client, &guest, &pins, &id, now_ms()),
            route.accept(&acceptor, host, server)
        );
        assert!(node.is_ok() && hub.is_ok());
        let (client, server) = memory_pair();
        let (node, hub) = tokio::join!(
            Session::pair_computer(client, &guest, &invitation, &pins, now_ms()),
            route.accept(&acceptor, host, server)
        );
        assert!(node.is_err() && hub.is_err());
        if stale {
            pairing
                .registry
                .next_computer_boot(&binding, binding.boot + 1, now_ms())
                .unwrap();
        }
        let (client, server) = memory_pair();
        let (node, hub) = tokio::join!(
            Session::reconnect(client, &guest, &pins, &id, now_ms()),
            async {
                if stale {
                    route.accept(&acceptor, host, server).await
                } else {
                    acceptor.accept(server).await
                }
            }
        );
        assert!(node.is_err() && hub.is_err());
    }
}

#[cfg(all(test, caudra_computers))]
mod recorded {
    use caudra_computer::microsandbox::node::NodeBootstrap;

    use super::samples::assert_recorded;

    #[test]
    fn the_bootstrap_stays_as_recorded() {
        assert_recorded::<NodeBootstrap>("NodeBootstrap");
    }
}
