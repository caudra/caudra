use std::io;
use std::sync::Arc;

use caudra_computer::backend::ComputerState;
use caudra_link::control::{ComputerBinding, Counter, read_json, write_json};
use caudra_link::identity::{Locator, random_id};
use caudra_link::{
    COMPUTER_PROTOCOL_VERSION, Channel, ChannelKind, LinkError, NodeId, OpenHeader, Result,
};
use caudra_storage::computers::{BootPurpose, ComputerKind, ComputerStore, Lifecycle};
use caudra_storage::id::ComputerId;
use caudra_storage::{StateDir, serve_lock_held};
use serde::{Deserialize, Serialize};
use tokio::time::timeout;

use super::{
    EXCHANGE, Forwarding, LinkHub, MAX_FRAME, NODE_UPDATE_LIMIT, PAIR_LIMIT, Target, blocking,
    denied, now_ms,
};
use crate::computers::NodeBuilds;
use crate::computers::nodes::Registration;
#[cfg(not(test))]
use crate::computers::nodes::verify_cache;

/// A machine's builds list a few digests and how one download goes.
const MAX_BUILDS: usize = 8192;

#[cfg(test)]
fn verify_cache(digest: [u8; 32]) -> Result<()> {
    if matches!(
        digest,
        crate::link::tests::computers::ARCHIVE | crate::link::tests::computers::REPLACEMENT
    ) {
        Ok(())
    } else {
        Err(denied())
    }
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Review {
    target: Target,
    hub_instance: Locator,
    host_instance: Locator,
    policy_revision: Counter,
    name: String,
    staged_revision: Option<u64>,
    restart: bool,
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Stage {
    enrollment: u64,
    boot: u64,
    revision: u64,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum RemoteAction {
    Review {
        host: NodeId,
        id: ComputerId,
        name: String,
        archive_sha256: [u8; 32],
    },
    Enable {
        review: Review,
    },
    Stage {
        host: NodeId,
        id: ComputerId,
        name: String,
        archive_sha256: [u8; 32],
        expected: Stage,
    },
    Restart {
        host: NodeId,
        id: ComputerId,
        name: String,
        archive_sha256: [u8; 32],
        expected: Stage,
    },
    Disable {
        host: NodeId,
        id: ComputerId,
        enrollment: u64,
    },
    Status {
        host: NodeId,
        id: ComputerId,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Inspect(Inspect),
    Builds {
        hub: NodeId,
        host: NodeId,
        epoch: Counter,
        download: bool,
    },
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Inspect {
    hub: NodeId,
    host: NodeId,
    id: ComputerId,
    name: String,
    epoch: Counter,
    protocol: u16,
    archive_sha256: [u8; 32],
    enable: bool,
    stage: Option<Stage>,
    restart: bool,
}

impl Inspect {
    fn matches(&self, review: &Review) -> bool {
        let target = &review.target;
        let binding = &target.binding;
        binding.hub == self.hub
            && binding.host == self.host
            && binding.computer == self.id
            && target.epoch == self.epoch
            && target.protocol == self.protocol
            && review.name == self.name
            && target.archive_sha256 == self.archive_sha256
            && review.restart == self.restart
            && match (&self.stage, review.staged_revision) {
                (Some(stage), Some(revision)) => {
                    stage.enrollment == binding.revision
                        && stage.boot == binding.boot
                        && (!self.restart && stage.revision == revision
                            || stage.revision.checked_add(1) == Some(revision))
                }
                (None, None) => true,
                _ => false,
            }
    }

    fn review(
        &self,
        lifecycle: &Lifecycle,
        store: &ComputerStore,
        forwarding: &Forwarding,
    ) -> Result<Review> {
        let expires_at = lifecycle.launch.deadline_ms;
        if lifecycle.computer != self.id
            || lifecycle.pending.is_some()
            || lifecycle.boot_purpose != BootPurpose::Normal
            || lifecycle.kind == ComputerKind::Draft
            || lifecycle.kind == ComputerKind::Disposable && expires_at.is_none()
            || expires_at.is_some_and(|end| end <= now_ms())
        {
            return Err(denied());
        }
        let mut staged_revision = None;
        let revision = match store.node_enrollment(self.id).map_err(io::Error::other)? {
            Some(node)
                if node.host == self.host
                    && node.hub == self.hub
                    && node.expires_at == expires_at
                    && (self.stage.is_some() || node.archive_sha256 == self.archive_sha256) =>
            {
                if let Some(stage) = &self.stage {
                    let repeated = node.archive_sha256 == self.archive_sha256
                        && (!self.restart
                            || node.restart_verified
                                && node.restart_revision == Some(lifecycle.revision))
                        && stage.revision.checked_add(1) == Some(lifecycle.revision);
                    if stage.enrollment != node.revision
                        || stage.boot != lifecycle.boot
                        || stage.revision != lifecycle.revision && !repeated
                    {
                        return Err(denied());
                    }
                    staged_revision = Some(
                        if repeated || !self.restart && node.archive_sha256 == self.archive_sha256 {
                            lifecycle.revision
                        } else {
                            lifecycle.revision.checked_add(1).ok_or_else(denied)?
                        },
                    );
                }
                node.revision
            }
            None if self.stage.is_none() => lifecycle.revision.checked_add(1).ok_or_else(denied)?,
            _ => return Err(denied()),
        };
        Ok(Review {
            hub_instance: forwarding.hub_instance.clone(),
            host_instance: forwarding.host_instance.clone(),
            policy_revision: forwarding.policy.snapshot().revision,
            target: Target {
                binding: ComputerBinding {
                    hub: self.hub,
                    host: self.host,
                    computer: self.id,
                    boot: lifecycle.boot,
                    revision,
                    expires_at,
                },
                epoch: self.epoch,
                protocol: self.protocol,
                archive_sha256: self.archive_sha256,
            },
            name: self.name.clone(),
            staged_revision,
            restart: self.restart,
        })
    }
}

impl Review {
    fn commit(&self, store: &mut ComputerStore, lifecycle: &Lifecycle) -> Result<()> {
        let binding = &self.target.binding;
        if binding.boot != lifecycle.boot
            || binding.computer != lifecycle.computer
            || binding.expires_at != lifecycle.launch.deadline_ms
        {
            return Err(denied());
        }
        if lifecycle.revision.checked_add(1) == Some(binding.revision) {
            store
                .enroll_node(
                    lifecycle,
                    binding.hub,
                    binding.host,
                    self.target.archive_sha256,
                    now_ms(),
                )
                .map_err(io::Error::other)?;
        }
        if store
            .node_for_boot(binding.computer, binding.boot, now_ms())
            .map_err(io::Error::other)?
            .is_none_or(|node| {
                node.hub != binding.hub
                    || node.host != binding.host
                    || node.revision != binding.revision
                    || node.expires_at != binding.expires_at
                    || node.archive_sha256 != self.target.archive_sha256
            })
        {
            return Err(denied());
        }
        Ok(())
    }
}

fn owned_store(state: &StateDir) -> Result<ComputerStore> {
    if serve_lock_held(state).map_err(io::Error::other)? {
        return Err(denied());
    }
    Ok(ComputerStore::open(state).map_err(io::Error::other)?)
}

impl Forwarding {
    pub(super) async fn enrollment(self: &Arc<Self>, channel: &mut Channel) -> Result<()> {
        let request: Request = timeout(EXCHANGE, read_json(channel, MAX_FRAME))
            .await
            .map_err(|_| LinkError::Timeout)??;
        let inspect = match request {
            Request::Inspect(inspect) => inspect,
            Request::Builds {
                hub,
                host,
                epoch,
                download,
            } => {
                if (hub, host, epoch) != (self.hub, self.host, self.epoch) {
                    return Err(denied());
                }
                let builds = if download {
                    self.service.download_node().await
                } else {
                    self.service.node_builds().await
                };
                return write_json(channel, &builds.map_err(|_| denied())?, MAX_BUILDS).await;
            }
        };
        if inspect.hub != self.hub
            || inspect.host != self.host
            || inspect.epoch != self.epoch
            || !self.allowed.contains(&inspect.id)
            || inspect.protocol != COMPUTER_PROTOCOL_VERSION
        {
            return Err(denied());
        }
        let computers = self.service.computers().await.map_err(|_| denied())?;
        let vm = computers.get(&inspect.name).await.map_err(|_| denied())?;
        let target_state = if inspect.restart {
            ComputerState::Running
        } else {
            ComputerState::Stopped
        };
        if vm.record.id != inspect.id
            || inspect.restart && inspect.stage.is_none()
            || inspect.stage.is_some() && (!inspect.enable || vm.state != Some(target_state))
            || vm.settings.node_user().is_none()
            || !matches!(
                vm.state,
                Some(ComputerState::Running | ComputerState::Stopped)
            )
        {
            return Err(denied());
        }
        let lifecycle = vm.lifecycle;
        let state = self.state.clone();
        let enable = inspect.enable;
        let expected = inspect.stage.as_ref().map(|stage| stage.revision);
        let forwarding = Arc::clone(self);
        let (review, lifecycle) = blocking(move || {
            verify_cache(inspect.archive_sha256).map_err(|_| denied())?;
            let review = inspect.review(&lifecycle, &owned_store(&state)?, &forwarding)?;
            Ok::<_, LinkError>((review, lifecycle))
        })
        .await??;
        write_json(channel, &review, MAX_FRAME).await?;
        if enable {
            let approved: Review = timeout(EXCHANGE, read_json(channel, MAX_FRAME))
                .await
                .map_err(|_| LinkError::Timeout)??;
            if approved != review || self.policy.snapshot().revision != review.policy_revision {
                return Err(denied());
            }
            if let Some(expected) = expected {
                let forwarding = Arc::clone(self);
                let authorized = move || {
                    matches!(serve_lock_held(&forwarding.state), Ok(false))
                        && forwarding.policy.snapshot().revision == approved.policy_revision
                };
                let target = approved.target;
                if approved.restart {
                    computers
                        .restart_linked_node(
                            target.binding,
                            expected,
                            target.archive_sha256,
                            authorized,
                        )
                        .await
                } else {
                    computers
                        .stage_linked_node(
                            target.binding,
                            lifecycle,
                            target.archive_sha256,
                            authorized,
                        )
                        .await
                }
                .map_err(|_| denied())?;
            } else {
                let forwarding = Arc::clone(self);
                blocking(move || {
                    let mut store = owned_store(&forwarding.state)?;
                    if forwarding.policy.snapshot().revision != approved.policy_revision {
                        return Err(denied());
                    }
                    approved.commit(&mut store, &lifecycle)
                })
                .await??;
            }
            write_json(channel, &review, MAX_FRAME).await?;
        }
        Ok(())
    }
}

impl LinkHub {
    /// The Linux builds linked machine `host` has for its computers. `download` starts fetching
    /// the published one there first.
    pub(crate) async fn remote_builds(&self, host: NodeId, download: bool) -> Result<NodeBuilds> {
        let hub = self.own_id();
        let (link, epoch) = self.forwarding_link(host)?;
        timeout(EXCHANGE, async {
            let header = OpenHeader::new(
                ChannelKind::ComputerEnrollment,
                random_id()?.to_string(),
                hub.to_string(),
            );
            let mut channel = link.open(header).await?;
            let request = Request::Builds {
                hub,
                host,
                epoch,
                download,
            };
            write_json(&mut channel, &request, MAX_FRAME).await?;
            read_json(&mut channel, MAX_BUILDS).await
        })
        .await
        .map_err(|_| LinkError::Timeout)?
    }

    /// The build this hub chose for the computer whose status `action` asks for.
    pub(crate) async fn remote_archive(&self, action: &RemoteAction) -> Result<Option<[u8; 32]>> {
        let RemoteAction::Status { host, id } = action else {
            return Ok(None);
        };
        let (hub, host, id) = (self.own_id(), *host, *id);
        let pairing = Arc::clone(&self.pairing);
        blocking(move || pairing.registry.remote_archive(hub, host, id)).await?
    }

    pub(crate) async fn remote_node(&self, action: RemoteAction) -> Result<Registration> {
        let hub = self.own_id();
        let pairing = Arc::clone(&self.pairing);
        let restart = matches!(action, RemoteAction::Restart { .. });
        let (host, id, name, archive_sha256, approved, stage) = match action {
            RemoteAction::Review {
                host,
                id,
                name,
                archive_sha256,
            } => (host, id, name, archive_sha256, None, None),
            RemoteAction::Stage {
                host,
                id,
                name,
                archive_sha256,
                expected,
            }
            | RemoteAction::Restart {
                host,
                id,
                name,
                archive_sha256,
                expected,
            } => (host, id, name, archive_sha256, None, Some(expected)),
            RemoteAction::Enable { review } if review.staged_revision.is_none() => {
                let binding = &review.target.binding;
                (
                    binding.host,
                    binding.computer,
                    review.name.clone(),
                    review.target.archive_sha256,
                    Some(review),
                    None,
                )
            }
            RemoteAction::Disable {
                host,
                id,
                enrollment,
            } if host != hub => {
                let saved = blocking(move || {
                    pairing.registry.revoke_computer_bindings(
                        hub,
                        host,
                        &[(id, enrollment)].into(),
                        now_ms(),
                    )
                })
                .await??;
                if !saved.contains(&(id, enrollment)) {
                    return Err(denied());
                }
                self.computer_changed();
                return Ok(Registration::Disabled);
            }
            RemoteAction::Status { host, id } if host != hub => {
                let Some((binding, pending)) =
                    blocking(move || pairing.registry.remote_registration(hub, host, id)).await??
                else {
                    return Ok(Registration::Disabled);
                };
                let enrollment = binding.revision;
                return Ok(if binding.expires_at.is_some_and(|end| end <= now_ms()) {
                    Registration::Expired { enrollment }
                } else if pending {
                    Registration::Unconfirmed { enrollment }
                } else if self.forwarding_link(host).is_err() {
                    Registration::Disconnected { enrollment }
                } else if let Some(boot) =
                    self.pairing
                        .registry
                        .connected_boot(hub, host, id, enrollment, now_ms())
                {
                    Registration::Connected { enrollment, boot }
                } else {
                    Registration::Registered { enrollment }
                });
            }
            _ => return Err(denied()),
        };
        if host == hub {
            return Err(denied());
        }
        let (link, epoch) = self.forwarding_link(host)?;
        let inspect = Inspect {
            hub,
            host,
            id,
            name,
            epoch,
            protocol: COMPUTER_PROTOCOL_VERSION,
            archive_sha256,
            enable: approved.is_some() || stage.is_some(),
            stage,
            restart,
        };
        if approved
            .as_ref()
            .is_some_and(|review| !inspect.matches(review))
        {
            return Err(denied());
        }
        let current = || {
            let (active, latest) = self.forwarding_link(host)?;
            if latest != epoch || !active.same_link(&link) {
                return Err(denied());
            }
            Ok(())
        };
        let limit = if restart {
            NODE_UPDATE_LIMIT
        } else {
            PAIR_LIMIT
        };
        timeout(limit, async {
            let header = OpenHeader::new(
                ChannelKind::ComputerEnrollment,
                random_id()?.to_string(),
                hub.to_string(),
            );
            let mut channel = link.open(header).await?;
            write_json(&mut channel, &Request::Inspect(inspect.clone()), MAX_FRAME).await?;
            let review: Review = read_json(&mut channel, MAX_FRAME).await?;
            current()?;
            if !inspect.matches(&review)
                || review.hub_instance != self.hello.instance
                || review.host_instance != link.ready().await?.peer.instance
            {
                return Err(denied());
            }
            if !inspect.enable {
                return Ok(Registration::Review { review });
            }
            if approved.is_some_and(|approved| approved != review) {
                return Err(denied());
            }
            let binding = review.target.binding.clone();
            let enrollment = binding.revision;
            let boot = binding.boot;
            let revision = review.staged_revision;
            blocking(move || {
                if let Some(revision) = revision {
                    return pairing.registry.check_remote_stage(
                        &binding,
                        revision,
                        archive_sha256,
                        restart,
                        now_ms(),
                    );
                }
                pairing
                    .registry
                    .reserve(&binding, Some(archive_sha256), now_ms())
            })
            .await??;
            current()?;
            write_json(&mut channel, &review, MAX_FRAME).await?;
            let saved: Review = read_json(&mut channel, MAX_FRAME).await?;
            if saved != review {
                return Err(denied());
            }
            current()?;
            let pairing = Arc::clone(&self.pairing);
            blocking(move || {
                if let Some(revision) = revision {
                    return pairing.registry.confirm_remote_stage(
                        &saved.target.binding,
                        revision,
                        archive_sha256,
                        restart,
                        now_ms(),
                    );
                }
                pairing
                    .registry
                    .confirm_remote(&saved.target.binding, archive_sha256, now_ms())
            })
            .await??;
            self.computer_changed();
            Ok(if restart {
                Registration::InstallationVerified {
                    enrollment,
                    boot,
                    archive_sha256,
                }
            } else if revision.is_some() {
                Registration::Staged {
                    enrollment,
                    archive_sha256,
                }
            } else {
                Registration::Registered { enrollment }
            })
        })
        .await
        .map_err(|_| LinkError::Timeout)?
    }

    pub(in crate::link) fn computer_changed(&self) {
        if let Some(projects) = self.own_projects.get() {
            projects.changes().computers();
        }
    }
}

#[cfg(test)]
mod recorded {
    use super::{NodeBuilds, Request, Review};
    use crate::link::computer::samples::assert_recorded;

    #[test]
    fn enrollments_stay_as_recorded() {
        assert_recorded::<Request>("enrollment::Request");
        assert_recorded::<Review>("enrollment::Review");
        assert_recorded::<NodeBuilds>("enrollment::NodeBuilds");
    }
}
