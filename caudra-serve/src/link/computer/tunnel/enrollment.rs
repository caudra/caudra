use std::io;
use std::sync::Arc;

use caudra_computer::backend::ComputerState;
use caudra_link::control::{ComputerBinding, Counter, read_json, write_json};
use caudra_link::identity::{Locator, random_id};
use caudra_link::{ChannelKind, LinkError, NodeId, OpenHeader, Responder, Result};
use caudra_storage::computers::{
    BootPurpose, ComputerKind, ComputerNode, ComputerStore, Lifecycle,
};
use caudra_storage::id::ComputerId;
use caudra_storage::{StateDir, serve_lock_held};
use futures_lite::io::AsyncWriteExt;
use serde::{Deserialize, Serialize};
use tokio::time::timeout;

#[cfg(not(test))]
use super::build;
use super::{Forwarding, LinkHub, MAX_FRAME, PAIR_LIMIT, Target, blocking, denied, now_ms};
use crate::computers::nodes::Registration;
#[cfg(not(test))]
use crate::computers::nodes::verify_cache;

#[cfg(test)]
fn build() -> Result<String> {
    Ok("fixture+revision".into())
}

#[cfg(test)]
fn verify_cache(digest: [u8; 32]) -> Result<()> {
    if digest == crate::link::tests::computers::ARCHIVE {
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
    archive_sha256: [u8; 32],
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
#[serde(deny_unknown_fields)]
struct Inspect {
    hub: NodeId,
    host: NodeId,
    id: ComputerId,
    name: String,
    epoch: Counter,
    build: String,
    archive_sha256: [u8; 32],
    enable: bool,
}

impl Inspect {
    fn matches(&self, review: &Review) -> bool {
        let target = &review.target;
        let binding = &target.binding;
        binding.hub == self.hub
            && binding.host == self.host
            && binding.computer == self.id
            && target.epoch == self.epoch
            && target.build == self.build
            && review.name == self.name
            && review.archive_sha256 == self.archive_sha256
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
        let revision = match store.node_enrollment(self.id).map_err(io::Error::other)? {
            Some(node)
                if node.host == self.host
                    && node.hub == self.hub
                    && node.expires_at == expires_at
                    && node.archive_sha256 == self.archive_sha256 =>
            {
                node.revision
            }
            Some(_) => return Err(denied()),
            None => lifecycle.revision.checked_add(1).ok_or_else(denied)?,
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
                build: self.build.clone(),
            },
            name: self.name.clone(),
            archive_sha256: self.archive_sha256,
        })
    }
}

impl Review {
    fn commit(&self, store: &mut ComputerStore, lifecycle: &Lifecycle) -> Result<()> {
        let binding = &self.target.binding;
        let expected = ComputerNode {
            hub: binding.hub,
            host: binding.host,
            computer: binding.computer,
            revision: binding.revision,
            expires_at: binding.expires_at,
            archive_sha256: self.archive_sha256,
        };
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
                    self.archive_sha256,
                    now_ms(),
                )
                .map_err(io::Error::other)?;
        }
        if store
            .node_for_boot(binding.computer, binding.boot, now_ms())
            .map_err(io::Error::other)?
            .as_ref()
            != Some(&expected)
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
    pub(super) async fn enrollment(self: &Arc<Self>, responder: Responder) -> Result<()> {
        let mut channel = responder.accept().await?;
        let inspect: Inspect = read_json(&mut channel, MAX_FRAME).await?;
        if inspect.hub != self.hub
            || inspect.host != self.host
            || inspect.epoch != self.epoch
            || !self.allowed.contains(&inspect.id)
            || inspect.build != build()?
        {
            return Err(denied());
        }
        let computers = self.service.computers().await.map_err(|_| denied())?;
        let vm = computers.get(&inspect.name).await.map_err(|_| denied())?;
        if vm.record.id != inspect.id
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
        let forwarding = Arc::clone(self);
        let (review, lifecycle) = blocking(move || {
            verify_cache(inspect.archive_sha256).map_err(|_| denied())?;
            let review = inspect.review(&lifecycle, &owned_store(&state)?, &forwarding)?;
            Ok::<_, LinkError>((review, lifecycle))
        })
        .await??;
        write_json(&mut channel, &review, MAX_FRAME).await?;
        if enable {
            let approved: Review = read_json(&mut channel, MAX_FRAME).await?;
            if approved != review || self.policy.snapshot().revision != review.policy_revision {
                return Err(denied());
            }
            let forwarding = Arc::clone(self);
            blocking(move || {
                let mut store = owned_store(&forwarding.state)?;
                if forwarding.policy.snapshot().revision != approved.policy_revision {
                    return Err(denied());
                }
                approved.commit(&mut store, &lifecycle)
            })
            .await??;
            write_json(&mut channel, &review, MAX_FRAME).await?;
        }
        channel.close().await?;
        Ok(())
    }
}

impl LinkHub {
    pub(crate) async fn remote_node(&self, action: RemoteAction) -> Result<Registration> {
        let hub = self.own_id();
        let pairing = Arc::clone(&self.pairing);
        let (host, id, name, archive_sha256, approved) = match action {
            RemoteAction::Review {
                host,
                id,
                name,
                archive_sha256,
            } => (host, id, name, archive_sha256, None),
            RemoteAction::Enable { review } => {
                let binding = &review.target.binding;
                (
                    binding.host,
                    binding.computer,
                    review.name.clone(),
                    review.archive_sha256,
                    Some(review),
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
            build: build()?,
            archive_sha256,
            enable: approved.is_some(),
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
        timeout(PAIR_LIMIT, async {
            let header = OpenHeader::new(
                ChannelKind::ComputerEnrollment,
                random_id()?.to_string(),
                hub.to_string(),
            );
            let mut channel = link.open(header).await?;
            write_json(&mut channel, &inspect, MAX_FRAME).await?;
            let review: Review = read_json(&mut channel, MAX_FRAME).await?;
            current()?;
            if !inspect.matches(&review)
                || review.hub_instance != self.hello.instance
                || review.host_instance != link.ready().await?.peer.instance
            {
                return Err(denied());
            }
            let Some(approved) = approved else {
                return Ok(Registration::Review { review });
            };
            if approved != review {
                return Err(denied());
            }
            let binding = approved.target.binding;
            let enrollment = binding.revision;
            blocking(move || {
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
                pairing
                    .registry
                    .confirm_remote(&saved.target.binding, archive_sha256, now_ms())
            })
            .await??;
            self.computer_changed();
            Ok(Registration::Registered { enrollment })
        })
        .await
        .map_err(|_| LinkError::Timeout)?
    }

    fn computer_changed(&self) {
        if let Some(projects) = self.own_projects.get() {
            projects.changes().computers();
        }
    }
}
