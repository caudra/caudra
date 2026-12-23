mod enrollment;
mod work;

use std::collections::BTreeSet;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use caudra_config::LinkService;
use caudra_link::control::{ComputerBinding, Counter, Message, ProcessKind, read_json, write_json};
use caudra_link::identity::{Locator, random_id};
use caudra_link::transport::records;
use caudra_link::{
    COMPUTER_PROTOCOL_VERSION, Channel, ChannelKind, CloseCode, ComputerInvitation, Link,
    LinkError, NodeId, OpenHeader, PublicIdentity, Responder, Result,
};
use caudra_storage::computers::ComputerStore;
use caudra_storage::id::ComputerId;
use caudra_storage::{StateDir, serve_lock_held};
use futures_lite::io::AsyncWriteExt;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite, copy, split};
use tokio::sync::Semaphore;
use tokio::time::{sleep, timeout};
use tokio_util::compat::FuturesAsyncReadCompatExt;

use super::local::{RECHECK, invalidated};
use super::{LinkHub, PAIR_LIMIT, blocking, now_ms};
use crate::access::Scope;
use crate::computers::ComputerService;
use crate::computers::nodes::NODE_UPDATE_LIMIT;
use crate::link::channels::Served;
use crate::link::registry::computers::WorkHost;
use crate::link::{LinkStore, LiveNodePolicy, NodeKind, PolicyAdmission};
pub(crate) use enrollment::{RemoteAction, Review};

const MAX_FRAME: usize = 2048;
const MAX_TUNNELS: usize = 8;
const EXCHANGE: Duration = Duration::from_secs(15);

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Target {
    binding: ComputerBinding,
    archive_sha256: [u8; 32],
    epoch: Counter,
    protocol: u16,
}

impl Target {
    fn advance(&mut self, current: Self) -> Result<()> {
        if current.binding.boot < self.binding.boot
            || current.archive_sha256 != self.archive_sha256
            || current.epoch != self.epoch
            || current.protocol != self.protocol
        {
            return Err(denied());
        }
        let expected = ComputerBinding {
            boot: current.binding.boot,
            ..self.binding.clone()
        };
        if current.binding != expected {
            return Err(denied());
        }
        self.binding = expected;
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    target: Target,
    pair: bool,
}

fn denied() -> LinkError {
    LinkError::Closed(CloseCode::PolicyDenied)
}

pub(in crate::link) struct Forwarding {
    hub_instance: Locator,
    host_instance: Locator,
    hub: NodeId,
    host: NodeId,
    epoch: Counter,
    state: StateDir,
    policy: LiveNodePolicy,
    service: Arc<ComputerService>,
    allowed: BTreeSet<ComputerId>,
    slots: Semaphore,
    enrollment_slots: Semaphore,
    work_slots: Semaphore,
    active: work::Tunnels,
}

impl Forwarding {
    pub(in crate::link) fn kind(header: &OpenHeader) -> Option<ChannelKind> {
        [
            ChannelKind::ComputerEnrollment,
            ChannelKind::ComputerTunnel,
            ChannelKind::ComputerWork,
        ]
        .into_iter()
        .find(|kind| header.kind == kind.as_str())
    }

    pub(in crate::link) async fn for_link(
        link: &Link,
        hub: &PublicIdentity,
        served: &Served,
        pins: Option<&LinkStore>,
        policy: Option<&(LiveNodePolicy, Counter)>,
    ) -> Option<Arc<Self>> {
        let pins = pins?;
        let host = pins.identity().public().node_id();
        let hub = hub.node_id();
        if served.holder.kind != ProcessKind::Headless || served.node_key != host || host == hub {
            return None;
        }
        let negotiated = link.ready().await.ok()?;
        if negotiated.peer.process_kind != ProcessKind::Server
            || !negotiated
                .selected
                .features
                .contains(ChannelKind::ComputerEnrollment.as_str())
            || !negotiated
                .selected
                .features
                .contains(ChannelKind::ComputerTunnel.as_str())
        {
            return None;
        }
        let allowed: BTreeSet<_> = pins
            .forwarding
            .iter()
            .filter_map(|(owner, id)| (*owner == hub).then_some(*id))
            .collect();
        if allowed.is_empty() {
            return None;
        }
        Some(Arc::new(Self {
            hub_instance: negotiated.peer.instance,
            host_instance: served.holder.instance.clone(),
            allowed,
            hub,
            host,
            epoch: negotiated.selected.link_epoch,
            state: StateDir::from_path(pins.root().to_path_buf()),
            policy: policy?.0.clone(),
            service: served.node.computers()?,
            slots: Semaphore::new(MAX_TUNNELS),
            enrollment_slots: Semaphore::new(MAX_TUNNELS),
            work_slots: Semaphore::new(MAX_TUNNELS),
            active: work::Tunnels::default(),
        }))
    }

    pub(in crate::link) async fn serve(self: Arc<Self>, responder: Responder, kind: ChannelKind) {
        let slots = match kind {
            ChannelKind::ComputerEnrollment => &self.enrollment_slots,
            ChannelKind::ComputerTunnel => &self.slots,
            ChannelKind::ComputerWork => &self.work_slots,
            _ => {
                let _ = responder.refuse(CloseCode::PolicyDenied);
                return;
            }
        };
        let Ok(_slot) = slots.try_acquire() else {
            let _ = responder.refuse(CloseCode::PolicyDenied);
            return;
        };
        let guard = self.policy.channel(
            LinkService::Terminal,
            None,
            PolicyAdmission(self.policy.snapshot().revision),
        );
        let mut channel = tokio::select! {
            biased;
            _ = guard.revoked() => return,
            accepted = responder.accept() => match accepted {
                Ok(channel) => channel,
                Err(_) => return,
            },
        };
        let result = tokio::select! {
            biased;
            _ = guard.revoked() => Err(denied()),
            () = self.ownership_lost() => Err(denied()),
            result = async {
                match kind {
                    ChannelKind::ComputerEnrollment => timeout(NODE_UPDATE_LIMIT, self.enrollment(&mut channel)).await.unwrap_or(Err(LinkError::Timeout)),
                    ChannelKind::ComputerWork => self.active.work(&self.service, &mut channel).await,
                    _ => self.forward(&mut channel).await,
                }
            } => result,
        };
        if let Err(error) = result {
            let _ = channel.abort(error.close_code());
            tracing::debug!(%error, "computer tunnel ended");
        } else {
            let _ = channel.close().await;
        }
    }

    async fn ownership_lost(&self) {
        loop {
            let state = self.state.clone();
            if !matches!(
                blocking(move || serve_lock_held(&state)).await,
                Ok(Ok(false))
            ) {
                return;
            }
            sleep(RECHECK).await;
        }
    }

    async fn forward(&self, channel: &mut Channel) -> Result<()> {
        let mut target: Target = timeout(EXCHANGE, read_json(channel, MAX_FRAME))
            .await
            .map_err(|_| LinkError::Timeout)??;
        let (hub, host) = (self.hub, self.host);
        if target.epoch != self.epoch
            || !self.allowed.contains(&target.binding.computer)
            || target.protocol != COMPUTER_PROTOCOL_VERSION
            || target.binding.hub != hub
            || target.binding.host != host
        {
            return Err(denied());
        }
        let state = self.state.clone();
        let id = target.binding.computer;
        let (node, name, boot) = blocking(move || {
            if serve_lock_held(&state).map_err(io::Error::other)? {
                return Err(denied());
            }
            ComputerStore::open(&state)
                .map_err(io::Error::other)?
                .node_candidates(hub, host, now_ms())
                .map_err(io::Error::other)?
                .into_iter()
                .find(|(node, _, _)| node.computer == id)
                .ok_or_else(denied)
        })
        .await??;
        if boot < target.binding.boot
            || node.archive_sha256 != target.archive_sha256
            || node.revision != target.binding.revision
            || node.expires_at != target.binding.expires_at
        {
            return Err(denied());
        }
        target.binding.boot = boot;
        let computers = self.service.computers().await.map_err(|_| denied())?;
        computers
            .check_node_boot(&name, &node, boot)
            .await
            .map_err(|_| denied())?;
        let proof = timeout(EXCHANGE, offer(channel, &target))
            .await
            .map_err(|_| LinkError::Timeout)??;
        let process = timeout(
            PAIR_LIMIT,
            computers.start_managed_node(&name, &node, host, boot, proof),
        )
        .await
        .map_err(|_| LinkError::Timeout)?
        .map_err(io::Error::other)?;
        let _active = self.active.track(channel.id(), &target.binding, &node)?;
        tokio::select! {
            biased;
            () = invalidated(&computers, &node, &name, boot) => Err(denied()),
            result = async {
                write_json(channel, &target, MAX_FRAME).await?;
                relay(channel.compat(), process).await?;
                Ok(())
            } => result,
        }
    }
}

async fn offer(channel: &mut Channel, target: &Target) -> Result<Option<ComputerInvitation>> {
    write_json(channel, target, MAX_FRAME).await?;
    let start: Start = read_json(channel, MAX_FRAME).await?;
    if start.target != *target {
        return Err(denied());
    }
    if !start.pair {
        return Ok(None);
    }
    let invitation = ComputerInvitation::receive(channel).await?;
    if invitation.hub_id() != target.binding.hub {
        return Err(denied());
    }
    Ok(Some(invitation))
}

async fn relay(
    outer: impl AsyncRead + AsyncWrite,
    guest: impl AsyncRead + AsyncWrite,
) -> io::Result<()> {
    let (mut from_hub, mut to_hub) = split(outer);
    let (mut from_guest, mut to_guest) = split(guest);
    tokio::select! {
        result = copy(&mut from_hub, &mut to_guest) => result.map(drop),
        result = copy(&mut from_guest, &mut to_hub) => result.map(drop),
    }
}

impl LinkHub {
    fn forwarding_link(&self, host: NodeId) -> Result<(Link, Counter)> {
        let linked = self.linked();
        let node = linked.get(&host.to_string()).ok_or_else(denied)?;
        if node.kind != NodeKind::Remote
            || !node.scopes.contains(&Scope::Sessions)
            || !node.scopes.contains(&Scope::Terminal)
        {
            return Err(denied());
        }
        let attached = node
            .serving()
            .filter(|attached| attached.process_kind == ProcessKind::Headless)
            .max_by_key(|attached| attached.epoch)
            .ok_or_else(denied)?;
        if attached.policy.paused
            || !attached
                .policy
                .services
                .contains(LinkService::Terminal.name())
        {
            return Err(denied());
        }
        Ok((attached.link.link.clone(), Counter(attached.epoch)))
    }

    pub(super) async fn connect_remote(
        self: &Arc<Self>,
        binding: &ComputerBinding,
        archive_sha256: [u8; 32],
    ) -> Result<()> {
        if binding.hub != self.own_id() || binding.host == binding.hub {
            return Err(denied());
        }
        let (link, epoch) = self.forwarding_link(binding.host)?;
        if !link
            .ready()
            .await?
            .selected
            .features
            .contains(ChannelKind::ComputerEnrollment.as_str())
        {
            return Err(LinkError::Closed(CloseCode::VersionMismatch));
        }
        let mut target = Target {
            binding: binding.clone(),
            archive_sha256,
            epoch,
            protocol: COMPUTER_PROTOCOL_VERSION,
        };
        let header = OpenHeader::new(
            ChannelKind::ComputerTunnel,
            random_id()?.to_string(),
            binding.hub.to_string(),
        );
        let mut channel = timeout(EXCHANGE, async {
            let mut channel = link.open(header).await?;
            write_json(&mut channel, &target, MAX_FRAME).await?;
            target.advance(read_json(&mut channel, MAX_FRAME).await?)?;
            Ok::<_, LinkError>(channel)
        })
        .await
        .map_err(|_| LinkError::Timeout)??;
        let (route, proof) = self.activate_route(target.binding.clone()).await?;
        let start = Start {
            target,
            pair: proof.is_some(),
        };
        let replaced = async {
            loop {
                let (current, active) = self.forwarding_link(binding.host)?;
                if active != epoch || !current.same_link(&link) {
                    return Err(denied());
                }
                sleep(RECHECK).await;
            }
        };
        let id = channel.id();
        let result = tokio::select! {
            biased;
            () = route.permit.ended() => Err(LinkError::Closed(CloseCode::Revoked)),
            result = replaced => result,
            result = async {
                timeout(PAIR_LIMIT, async {
                    write_json(&mut channel, &start, MAX_FRAME).await?;
                    if let Some(proof) = proof {
                        channel.write_all(proof.encode().as_slice()).await?;
                        channel.flush().await?;
                    }
                    let ready: Target = read_json(&mut channel, MAX_FRAME).await?;
                    if ready != start.target {
                        return Err(denied());
                    }
                    Ok(())
                }).await.map_err(|_| LinkError::Timeout)??;
                let via = WorkHost::Linked { link: link.clone(), tunnel: id };
                self.accept_computer(&route, binding.host, records(channel), via, None).await
            } => result,
        };
        if let Err(error) = &result {
            let _ = link.control().send(Message::ChannelClosed {
                channel: id.to_string(),
                code: error.close_code(),
            });
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use caudra_computer::backend::ImageInfo;
    use caudra_computer::catalog::USER_LABEL;
    use caudra_computer::registry::{CreateRequest, USER_CREATOR};
    use caudra_config::{ComputersConfig, LinkService};
    use caudra_link::control::{ComputerBinding, Counter, ProcessKind, read_json, write_json};
    use caudra_link::identity::random_id;
    use caudra_link::invitation::INVITATION_TTL;
    use caudra_link::transport::{memory_pair, records};
    use caudra_link::{
        COMPUTER_PROTOCOL_VERSION, ChannelKind, CloseCode, ComputerHub, HubTrust, Invitation, Link,
        LinkError, LinkOptions, NodeIdentity, PIPE_CAPACITY, Session,
    };
    use caudra_storage::StateDir;
    use caudra_storage::computers::ComputerStore;
    use caudra_storage::id::{ComputerId, NodeId};
    use futures_lite::io::AsyncWriteExt;
    use test_case::test_case;
    use tokio::io::duplex;
    use tokio::net::UnixListener;
    use tokio::sync::oneshot;
    use tokio::task::yield_now;
    use tokio::time::timeout;
    use tokio_util::compat::{FuturesAsyncReadCompatExt, TokioAsyncReadCompatExt};
    use url::Url;

    use super::work::Tunnels;
    use super::{ComputerService, EXCHANGE, MAX_FRAME, Target, offer, relay};
    use crate::link::channels::admit_from_hub;
    use crate::link::computer::{ComputerTarget, drive, options, sessions};
    use crate::link::registry::computers::WorkHost;
    use crate::link::tests::link_hub;
    use crate::link::{Grant, hello, now_ms};
    use crate::route::tests::loopback;
    use crate::test_server::private_dir;

    const DIGEST: [u8; 32] = [3; 32];
    const ADDRESS: &str = "ws://127.0.0.1/link";
    const IMAGE: &str = "docker.io/library/ubuntu:24.04";
    const NAME: &str = "workspace";

    fn binding(hub: NodeId, host: NodeId) -> ComputerBinding {
        ComputerBinding {
            hub,
            host,
            computer: ComputerId::generate(),
            revision: 1,
            boot: 1,
            expires_at: None,
        }
    }

    #[test]
    fn only_a_newer_boot_of_the_same_enrollment_can_replace_the_target() {
        let target = Target {
            binding: binding(NodeId::generate(), NodeId::generate()),
            archive_sha256: DIGEST,
            epoch: Counter(1),
            protocol: COMPUTER_PROTOCOL_VERSION,
        };
        let reject = |change: fn(&mut Target)| {
            let mut offered = target.clone();
            offered.binding.boot += 1;
            change(&mut offered);
            let mut previous = target.clone();
            assert!(previous.advance(offered).is_err());
            assert!(previous == target);
        };
        reject(|t| t.epoch.0 += 1);
        reject(|t| t.protocol += 1);
        reject(|t| t.archive_sha256[0] += 1);
        reject(|t| t.binding.boot = 0);
        reject(|t| t.binding.revision += 1);
        reject(|t| t.binding.host = NodeId::generate());
        reject(|t| t.binding.hub = NodeId::generate());
        reject(|t| t.binding.computer = ComputerId::generate());
        reject(|t| t.binding.expires_at = Some(1));
    }

    #[test_case(true; "host_link_lost")]
    #[test_case(false; "computer_revoked")]
    #[tokio::test]
    async fn private_pairing_terminates_at_the_hub_through_a_linked_host(lost: bool) {
        let (home, machine, guest) = (private_dir(), private_dir(), private_dir());
        let hub = Arc::new(link_hub(&home.path().canonicalize().unwrap()));
        let host = NodeIdentity::generate().unwrap();
        let trust = HubTrust::open(&machine.path().canonicalize().unwrap()).unwrap();
        let url = Url::parse(ADDRESS).unwrap();
        let invite = hub
            .invite(&[url], INVITATION_TTL, Grant::default())
            .await
            .unwrap();
        let invite = Invitation::parse(&invite.urls[0]).unwrap();
        let (client, server) = memory_pair();
        let (node, accepted) = tokio::join!(
            Session::pair(client, &host, &invite, &trust, now_ms()),
            hub.accept(server)
        );
        let mut hello = hello(host.public(), random_id().unwrap(), ProcessKind::Headless);
        hello.policy.paused = false;
        hello
            .policy
            .services
            .insert(LinkService::Terminal.name().into());
        let (outer, driver) = Link::start(
            node.unwrap(),
            LinkOptions {
                addresses: Vec::new(),
                hello,
                link_epoch: Counter(0),
                authorize: Arc::new(admit_from_hub),
            },
        )
        .unwrap();
        let driver = tokio::spawn(driver);
        let serving = tokio::spawn(Arc::clone(&hub).serve(accepted.unwrap(), loopback(), None));
        let state = StateDir::from_path(machine.path().canonicalize().unwrap());
        let service = ComputerService::new(
            state.clone(),
            ComputersConfig::default(),
            Default::default(),
            Default::default(),
        );
        service.fake_backend().unwrap().add_image(
            IMAGE,
            ImageInfo {
                labels: [(USER_LABEL.to_owned(), "ubuntu".into())].into(),
                ..ImageInfo::default()
            },
        );
        let computers = service.computers().await.unwrap();
        let vm = computers
            .create(CreateRequest {
                name: NAME.into(),
                image: IMAGE.into(),
                created_by: USER_CREATOR.into(),
                ..CreateRequest::default()
            })
            .await
            .unwrap();
        let mut binding = binding(hub.own_id(), host.public().node_id());
        let enrolled = ComputerStore::open(&state)
            .unwrap()
            .enroll_node(&vm.lifecycle, binding.hub, binding.host, DIGEST, now_ms())
            .unwrap();
        binding.computer = enrolled.computer;
        binding.revision = enrolled.revision;
        binding.boot = vm.lifecycle.boot;
        computers.stop(NAME, None).await.unwrap();
        computers.start(NAME, None).await.unwrap();
        let registry = &hub.pairing.registry;
        let connected = || {
            registry.connected_boot(
                binding.hub,
                binding.host,
                binding.computer,
                binding.revision,
                now_ms(),
            )
        };
        let pins = ComputerHub::open(&guest.path().canonicalize().unwrap(), binding.hub).unwrap();
        let identity = NodeIdentity::generate().unwrap();
        timeout(EXCHANGE, async {
            let epoch = outer.ready().await.unwrap().selected.link_epoch;
            while hub.forwarding_link(binding.host).is_err() {
                yield_now().await;
            }
            registry.reserve(&binding, Some(DIGEST), now_ms()).unwrap();
            registry.confirm_remote(&binding, DIGEST, now_ms()).unwrap();
            let (ready, reached) = oneshot::channel();
            let answering = async {
                let (header, responder) = outer.accept().await.unwrap();
                assert_eq!(header.kind, ChannelKind::ComputerTunnel.as_str());
                assert_eq!(header.controller, binding.hub.to_string());
                let mut channel = responder.accept().await.unwrap();
                let mut request: Target = read_json(&mut channel, MAX_FRAME).await.unwrap();
                assert_eq!(request.epoch, epoch);
                assert_eq!(request.binding, binding);
                assert_eq!(request.archive_sha256, DIGEST);
                request.binding.boot += 1;
                let proof = offer(&mut channel, &request).await.unwrap().unwrap();
                let active = Tunnels::default();
                let _guard = active
                    .track(channel.id(), &request.binding, &enrolled)
                    .unwrap();
                let work = async {
                    for _ in 0..2 {
                        let (header, responder) = outer.accept().await.unwrap();
                        assert_eq!(header.kind, ChannelKind::ComputerWork.as_str());
                        let mut work = responder.accept().await.unwrap();
                        active.work(&service, &mut work).await.unwrap();
                        work.close().await.unwrap();
                    }
                };
                write_json(&mut channel, &request, MAX_FRAME).await.unwrap();
                let (machine, vm) = duplex(PIPE_CAPACITY);
                let guest = async {
                    let session = Session::pair_computer(
                        records(vm.compat()),
                        &identity,
                        &proof,
                        &pins,
                        now_ms(),
                    )
                    .await
                    .unwrap();
                    let opts = options(&session, &request.binding, ProcessKind::Headless).unwrap();
                    drive(session, opts, |link| async {
                        ready.send(()).unwrap();
                        sessions::serve(
                            link,
                            guest.path().canonicalize().unwrap(),
                            guest.path().join("sessions"),
                            sessions::turn::guest::GuestTools::none(),
                            UnixListener::bind(guest.path().join(sessions::ASK_SOCKET)).unwrap(),
                        )
                        .await
                    })
                    .await
                };
                let (forwarded, _, ()) =
                    tokio::join!(relay(channel.compat(), machine), guest, work);
                if !lost {
                    let error = forwarded.unwrap_err();
                    assert!(
                        matches!(
                            error
                                .get_ref()
                                .and_then(|cause| cause.downcast_ref::<LinkError>()),
                            Some(LinkError::Closed(CloseCode::Revoked))
                        ),
                        "{error}"
                    );
                }
            };
            let end = async {
                reached.await.unwrap();
                while connected().is_none() {
                    yield_now().await;
                }
                assert_eq!(connected(), Some(binding.boot + 1));
                let mut current = binding.clone();
                current.boot += 1;
                let target = |boot| ComputerTarget {
                    host: current.host,
                    id: current.computer,
                    enrollment: current.revision,
                    boot,
                };
                assert!(
                    hub.prepare_computer_workspace(None, target(binding.boot), ".".into())
                        .await
                        .is_err()
                );
                let (peer, _, available) = hub
                    .prepare_computer_workspace(None, target(current.boot), ".".into())
                    .await
                    .unwrap();
                assert!(available);
                assert_eq!(peer, identity.public().node_id());
                assert!(guest.path().join(NAME).is_dir());
                assert!(!machine.path().join(NAME).exists());
                let permit = registry
                    .connected_computer(
                        current.hub,
                        current.host,
                        current.computer,
                        current.revision,
                        now_ms(),
                    )
                    .unwrap();
                let WorkHost::Linked { link, tunnel } = &permit.connection().unwrap().via else {
                    panic!()
                };
                let idle = || computers.stop_if_idle(NAME, current.computer, u64::MAX, || false);
                hub.linked_work(&current, link, *tunnel, async {
                    assert!(!idle().await.unwrap());
                    Ok(())
                })
                .await
                .unwrap();
                assert!(idle().await.unwrap());
                registry
                    .authorize_computer(&current, identity.public(), now_ms())
                    .unwrap();
                assert!(
                    registry
                        .authorize_computer(&current, host.public(), now_ms())
                        .is_err()
                );
                if lost {
                    driver.abort();
                } else {
                    registry
                        .revoke_computer_bindings(
                            binding.hub,
                            binding.host,
                            &[(binding.computer, binding.revision)].into(),
                            now_ms(),
                        )
                        .unwrap();
                }
            };
            let (result, (), ()) =
                tokio::join!(hub.connect_remote(&binding, DIGEST), answering, end);
            if !lost {
                assert!(matches!(result, Err(LinkError::Closed(CloseCode::Revoked))));
            }
            assert_eq!(connected(), None);
        })
        .await
        .unwrap();
        driver.abort();
        serving.abort();
    }
}

#[cfg(test)]
mod recorded {
    use super::{Start, Target};
    use crate::link::computer::samples::assert_recorded;

    #[test]
    fn targets_stay_as_recorded() {
        assert_recorded::<Target>("tunnel::Target");
        assert_recorded::<Start>("tunnel::Start");
    }
}
