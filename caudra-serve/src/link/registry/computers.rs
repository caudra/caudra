pub(in crate::link) mod funding;

use std::collections::BTreeSet;
use std::sync::{Arc, OnceLock, PoisonError};
use std::time::Duration;

pub(crate) use caudra_link::control::ComputerBinding;
use caudra_link::{CloseCode, Link, LinkError, NodeId, PublicIdentity, Result};
use caudra_storage::auth::now_millis;
use caudra_storage::computers::ComputerNode;
use caudra_storage::id::ComputerId;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, MutexGuard, watch};
use tokio::time;
use tokio_util::sync::CancellationToken;

use self::funding::Funding;
use super::{FIRST_COMPUTERS_VERSION, NodeRegistry, Registry, corrupt};
use crate::access::Scope;

pub(in crate::link) enum WorkHost {
    Local(ComputerNode),
    Linked { link: Link, tunnel: u32 },
}

pub(in crate::link) struct ComputerConnection {
    pub link: Link,
    pub guest: NodeId,
    pub via: WorkHost,
}

pub(in crate::link) struct ComputerPermit {
    binding: ComputerBinding,
    deadline: Option<u64>,
    stop: CancellationToken,
    funding: watch::Sender<u64>,
    connected: OnceLock<ComputerConnection>,
    archiving: Mutex<()>,
}

impl ComputerPermit {
    /// What the permit covers, whether or not it still holds.
    pub(in crate::link) fn binding(&self) -> &ComputerBinding {
        &self.binding
    }

    /// Held by whoever compares the computer's sessions with their archives, one at a time.
    pub(in crate::link) async fn archiving(&self) -> MutexGuard<'_, ()> {
        self.archiving.lock().await
    }

    pub(in crate::link) fn publish(&self, connection: ComputerConnection) -> Result<()> {
        self.check(now_millis())?;
        self.connected.set(connection).map_err(|_| denied())
    }

    pub(in crate::link) fn connection(&self) -> Result<&ComputerConnection> {
        self.check(now_millis())?;
        self.connected.get().ok_or_else(denied)
    }

    pub(in crate::link) fn disconnect(&self) {
        self.stop.cancel();
    }

    pub(super) fn retain(&self, registry: &Registry) -> bool {
        match registry.bound(&self.binding, now_millis()) {
            Ok(entry) => {
                let revision = entry.funding_revision();
                self.funding.send_if_modified(|current| {
                    let changed = *current != revision;
                    *current = revision;
                    changed
                });
            }
            Err(_) => self.stop.cancel(),
        }
        !self.stop.is_cancelled()
    }

    #[cfg(caudra_computers)]
    pub(in crate::link) fn funding(&self) -> watch::Receiver<u64> {
        self.funding.subscribe()
    }

    pub(in crate::link) fn check(&self, now: u64) -> Result<&ComputerBinding> {
        if self.stop.is_cancelled() || self.deadline.is_some_and(|end| end <= now) {
            return Err(LinkError::Closed(CloseCode::Revoked));
        }
        Ok(&self.binding)
    }

    pub(in crate::link) async fn ended(&self) {
        let Some(deadline) = self.deadline else {
            return self.stop.cancelled().await;
        };
        let remaining = Duration::from_millis(deadline.saturating_sub(now_millis()));
        tokio::select! {
            () = self.stop.cancelled() => {}
            () = time::sleep(remaining) => self.stop.cancel(),
        }
    }
}

#[derive(PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum BootState {
    Pending,
    Reserved,
    Running,
    Stopped,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ComputerTrust {
    binding: ComputerBinding,
    guest: Option<PublicIdentity>,
    state: BootState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    archive_sha256: Option<[u8; 32]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    archive_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    funding: Option<Funding>,
    revoked_at: Option<u64>,
}

fn denied() -> LinkError {
    LinkError::Closed(CloseCode::PolicyDenied)
}

impl Registry {
    #[cfg(caudra_computers)]
    fn stage_target(
        &mut self,
        binding: &ComputerBinding,
        revision: u64,
        digest: [u8; 32],
        restart: bool,
        now: u64,
    ) -> Result<&mut ComputerTrust> {
        self.check_host(binding, now)?;
        self.computers
            .iter_mut()
            .find(|entry| {
                let saved = &entry.binding;
                binding.host != binding.hub
                    && saved.same_computer(binding)
                    && saved.hub == binding.hub
                    && saved.revision == binding.revision
                    && saved.expires_at == binding.expires_at
                    && saved.boot <= binding.boot
                    && !(restart && saved.boot == binding.boot && entry.state == BootState::Stopped)
                    && revision >= saved.revision
                    && entry.revoked_at.is_none()
                    && entry.state != BootState::Pending
                    && entry.archive_sha256.is_some()
                    && entry.archive_revision.is_none_or(|last| {
                        last < revision || last == revision && entry.archive_sha256 == Some(digest)
                    })
            })
            .ok_or_else(denied)
    }

    fn check_host(&self, binding: &ComputerBinding, now: u64) -> Result<()> {
        if binding.expires_at.is_some_and(|end| end <= now) {
            return Err(LinkError::Closed(CloseCode::Revoked));
        }
        if binding.host != binding.hub {
            let host = self
                .nodes
                .iter()
                .find(|host| host.identity.node_id() == binding.host)
                .ok_or_else(denied)?;
            host.trusts(&host.identity, now)?;
            if !host.scopes.contains(&Scope::Sessions) || !host.scopes.contains(&Scope::Terminal) {
                return Err(denied());
            }
        }
        Ok(())
    }
}

impl ComputerTrust {
    pub(super) fn owns(&self, id: NodeId) -> bool {
        self.guest
            .as_ref()
            .is_some_and(|guest| guest.node_id() == id)
    }

    fn revoke(&mut self, now: u64) {
        self.state = BootState::Stopped;
        self.funding = None;
        self.revoked_at.get_or_insert(now);
    }
}

impl Registry {
    pub(super) fn validate_computers(&self, version: u32) -> Result<()> {
        if self.computers.is_empty() {
            return Ok(());
        }
        let mut identities: BTreeSet<_> = self
            .nodes
            .iter()
            .map(|node| node.id.clone())
            .chain(self.removed.iter().map(|node| node.id.clone()))
            .collect();
        let mut enabled = BTreeSet::new();
        for entry in &self.computers {
            let binding = &entry.binding;
            if binding.revision == 0
                || entry.funding.as_ref().is_some_and(|funding| {
                    entry.guest.is_none() || entry.revoked_at.is_some() || !funding.valid(version)
                })
                || entry.archive_revision.is_some_and(|revision| {
                    version <= FIRST_COMPUTERS_VERSION
                        || revision < binding.revision
                        || binding.host == binding.hub
                        || entry.archive_sha256.is_none()
                        || matches!(entry.state, BootState::Pending | BootState::Reserved)
                })
                || entry.state != BootState::Stopped && entry.revoked_at.is_some()
                || matches!(entry.state, BootState::Pending | BootState::Reserved)
                    && entry.guest.is_some()
                || entry.state == BootState::Pending
                    && (binding.host == binding.hub || entry.archive_sha256.is_none())
                || entry.revoked_at.is_none() && !enabled.insert((binding.host, binding.computer))
            {
                return Err(corrupt(()));
            }
            if let Some(guest) = &entry.guest {
                guest.verify().map_err(corrupt)?;
                let id = guest.node_id();
                if id == binding.host || id == binding.hub || !identities.insert(id.to_string()) {
                    return Err(corrupt(()));
                }
            }
        }
        Ok(())
    }

    pub(super) fn revoke_computers(&mut self, host: &str, now: u64) {
        for entry in &mut self.computers {
            if entry.binding.host.to_string() == host {
                entry.revoke(now);
            }
        }
    }

    fn bound(&self, binding: &ComputerBinding, now: u64) -> Result<&ComputerTrust> {
        self.check_host(binding, now)?;
        self.computers
            .iter()
            .find(|entry| {
                entry.binding == *binding
                    && entry.state == BootState::Running
                    && entry.revoked_at.is_none()
            })
            .ok_or_else(denied)
    }
}

impl NodeRegistry {
    #[cfg(caudra_computers)]
    pub(in crate::link) fn remote_computers(
        &self,
        hub: NodeId,
        now: u64,
    ) -> Result<Vec<(ComputerBinding, [u8; 32])>> {
        let registry = self.read()?;
        Ok(registry
            .computers
            .iter()
            .filter(|entry| {
                entry.binding.hub == hub
                    && entry.binding.host != hub
                    && entry.state != BootState::Pending
                    && entry.revoked_at.is_none()
                    && registry.check_host(&entry.binding, now).is_ok()
            })
            .filter_map(|entry| Some((entry.binding.clone(), entry.archive_sha256?)))
            .collect())
    }

    pub(in crate::link) fn connected_boot(
        &self,
        hub: NodeId,
        host: NodeId,
        computer: ComputerId,
        revision: u64,
        now: u64,
    ) -> Option<u64> {
        self.connected_computer(hub, host, computer, revision, now)
            .map(|permit| permit.binding.boot)
    }

    pub(in crate::link) fn connected_computer(
        &self,
        hub: NodeId,
        host: NodeId,
        computer: ComputerId,
        revision: u64,
        now: u64,
    ) -> Option<Arc<ComputerPermit>> {
        self.writing
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find_map(|route| {
                let permit = route.upgrade()?;
                let binding = permit.check(now).ok()?;
                (binding.hub == hub
                    && binding.host == host
                    && binding.computer == computer
                    && binding.revision == revision
                    && permit.connected.get().is_some())
                .then_some(permit)
            })
    }

    pub(in crate::link) fn computer_permit(
        &self,
        binding: ComputerBinding,
        now: u64,
    ) -> Result<Arc<ComputerPermit>> {
        self.save_revocations(now)?;
        let mut routes = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        let registry = self.read()?;
        let revision = registry.bound(&binding, now)?.funding_revision();
        let host_deadline = registry
            .nodes
            .iter()
            .find(|host| host.identity.node_id() == binding.host)
            .and_then(|host| host.expires_at);
        let deadline = binding.expires_at.into_iter().chain(host_deadline).min();
        routes.retain(|route| {
            let Some(route) = route.upgrade() else {
                return false;
            };
            if route.binding.same_computer(&binding) {
                route.stop.cancel();
                return false;
            }
            true
        });
        let permit = Arc::new(ComputerPermit {
            binding,
            deadline,
            stop: CancellationToken::new(),
            funding: watch::Sender::new(revision),
            connected: OnceLock::new(),
            archiving: Mutex::default(),
        });
        routes.push(Arc::downgrade(&permit));
        Ok(permit)
    }

    pub(crate) fn has_computer(
        &self,
        hub: NodeId,
        host: NodeId,
        computer: ComputerId,
        revision: u64,
    ) -> Result<bool> {
        Ok(self.read()?.computers.iter().any(|entry| {
            let binding = &entry.binding;
            binding.hub == hub
                && binding.host == host
                && binding.computer == computer
                && binding.revision == revision
                && entry.revoked_at.is_none()
        }))
    }

    pub(crate) fn reserve_computer(&self, binding: &ComputerBinding, now: u64) -> Result<()> {
        self.reserve(binding, None, now)
    }

    #[cfg(caudra_computers)]
    pub(in crate::link) fn remote_registration(
        &self,
        hub: NodeId,
        host: NodeId,
        computer: ComputerId,
    ) -> Result<Option<(ComputerBinding, bool)>> {
        Ok(self
            .read()?
            .computers
            .into_iter()
            .find(|entry| {
                entry.binding.hub == hub
                    && entry.binding.host == host
                    && entry.binding.computer == computer
                    && entry.revoked_at.is_none()
            })
            .map(|entry| (entry.binding, entry.state == BootState::Pending)))
    }

    #[cfg(caudra_computers)]
    pub(in crate::link) fn remote_archive(
        &self,
        hub: NodeId,
        host: NodeId,
        computer: ComputerId,
    ) -> Result<Option<[u8; 32]>> {
        Ok(self
            .read()?
            .computers
            .into_iter()
            .find(|entry| {
                entry.binding.hub == hub
                    && entry.binding.host == host
                    && entry.binding.computer == computer
                    && entry.revoked_at.is_none()
            })
            .and_then(|entry| entry.archive_sha256))
    }

    #[cfg(caudra_computers)]
    pub(in crate::link) fn check_remote_stage(
        &self,
        binding: &ComputerBinding,
        revision: u64,
        digest: [u8; 32],
        restart: bool,
        now: u64,
    ) -> Result<()> {
        self.read()?
            .stage_target(binding, revision, digest, restart, now)
            .map(drop)
    }

    #[cfg(caudra_computers)]
    pub(in crate::link) fn confirm_remote_stage(
        &self,
        binding: &ComputerBinding,
        revision: u64,
        digest: [u8; 32],
        restart: bool,
        now: u64,
    ) -> Result<()> {
        self.update(|registry| {
            let entry = registry.stage_target(binding, revision, digest, restart, now)?;
            entry.archive_sha256 = Some(digest);
            entry.archive_revision = Some(revision);
            entry.state = if restart {
                BootState::Running
            } else {
                BootState::Stopped
            };
            entry.binding.boot = binding.boot;
            Ok(())
        })
    }

    #[cfg(caudra_computers)]
    pub(in crate::link) fn confirm_remote(
        &self,
        binding: &ComputerBinding,
        digest: [u8; 32],
        now: u64,
    ) -> Result<()> {
        self.update(|registry| {
            registry.check_host(binding, now)?;
            let entry = registry
                .computers
                .iter_mut()
                .find(|entry| {
                    entry.binding == *binding
                        && entry.revoked_at.is_none()
                        && entry.archive_sha256 == Some(digest)
                })
                .ok_or_else(denied)?;
            if entry.state == BootState::Pending {
                entry.state = BootState::Reserved;
            }
            Ok(())
        })
    }

    pub(in crate::link) fn reserve(
        &self,
        binding: &ComputerBinding,
        archive_sha256: Option<[u8; 32]>,
        now: u64,
    ) -> Result<()> {
        if binding.host == binding.hub && archive_sha256.is_some() {
            return Err(denied());
        }
        self.save_revocations(now)?;
        self.update(|registry| {
            registry.check_host(binding, now)?;
            if let Some(entry) = registry
                .computers
                .iter_mut()
                .find(|entry| entry.binding.same_computer(binding) && entry.revoked_at.is_none())
            {
                let mut expected = entry.binding.clone();
                if entry.state == BootState::Pending && binding.boot > expected.boot {
                    expected.boot = binding.boot;
                }
                if expected != *binding || entry.archive_sha256 != archive_sha256 {
                    return Err(denied());
                }
                entry.binding = expected;
                return Ok(());
            }
            if binding.revision == 0
                || registry.computers.iter().any(|entry| {
                    entry.binding.same_computer(binding)
                        && (entry.binding.revision >= binding.revision
                            || entry.binding.hub != binding.hub)
                })
            {
                return Err(denied());
            }
            registry.computers.push(ComputerTrust {
                binding: binding.clone(),
                guest: None,
                state: if archive_sha256.is_some() {
                    BootState::Pending
                } else {
                    BootState::Reserved
                },
                archive_sha256,
                archive_revision: None,
                funding: None,
                revoked_at: None,
            });
            Ok(())
        })
    }

    #[cfg(test)]
    pub(crate) fn enable_computer(&self, binding: &ComputerBinding, now: u64) -> Result<()> {
        self.reserve_computer(binding, now)?;
        self.next_computer_boot(binding, binding.boot, now)
            .map(drop)
    }

    #[cfg(test)]
    pub(crate) fn pair_computer(
        &self,
        binding: &ComputerBinding,
        guest: &PublicIdentity,
        now: u64,
    ) -> Result<()> {
        let permit = self.computer_permit(binding.clone(), now)?;
        self.commit_guest(&permit, guest, now)
    }

    pub(in crate::link) fn commit_guest(
        &self,
        permit: &ComputerPermit,
        guest: &PublicIdentity,
        now: u64,
    ) -> Result<()> {
        guest.verify()?;
        self.save_revocations(now)?;
        self.update(|registry| {
            let binding = permit.check(now)?;
            if registry.bound(binding, now)?.guest.is_some() {
                return Err(denied());
            }
            let entry = registry
                .computers
                .iter_mut()
                .find(|entry| entry.binding == *binding)
                .ok_or_else(denied)?;
            entry.guest = Some(guest.clone());
            registry
                .validate_computers(registry.version)
                .map_err(|_| denied())
        })
    }

    pub(crate) fn authorize_computer(
        &self,
        binding: &ComputerBinding,
        guest: &PublicIdentity,
        now: u64,
    ) -> Result<()> {
        self.save_revocations(now)?;
        if self.read()?.bound(binding, now)?.guest.as_ref() != Some(guest) {
            return Err(LinkError::Authentication);
        }
        Ok(())
    }

    pub(crate) fn stop_computer(&self, binding: &ComputerBinding) -> Result<()> {
        self.update(|registry| {
            let entry = registry
                .computers
                .iter_mut()
                .find(|entry| entry.binding == *binding && entry.state != BootState::Pending)
                .ok_or_else(denied)?;
            entry.state = BootState::Stopped;
            Ok(())
        })
    }

    pub(in crate::link) fn activate_computer(
        &self,
        binding: &ComputerBinding,
        now: u64,
    ) -> Result<bool> {
        let registry = self.read()?;
        let entry = registry
            .computers
            .iter()
            .find(|entry| {
                entry.binding.same_computer(binding)
                    && entry.binding.hub == binding.hub
                    && entry.binding.revision == binding.revision
                    && entry.binding.expires_at == binding.expires_at
                    && entry.revoked_at.is_none()
            })
            .ok_or_else(denied)?;
        if entry.binding != *binding || entry.state != BootState::Running {
            self.next_computer_boot(&entry.binding, binding.boot, now)?;
        }
        Ok(self.read()?.bound(binding, now)?.guest.is_none())
    }

    pub(in crate::link) fn stop_running_computer(
        &self,
        binding: &ComputerBinding,
        now: u64,
    ) -> Result<()> {
        if self.read()?.bound(binding, now).is_ok() {
            self.stop_computer(binding)?;
        }
        Ok(())
    }

    pub(crate) fn next_computer_boot(
        &self,
        binding: &ComputerBinding,
        boot: u64,
        now: u64,
    ) -> Result<ComputerBinding> {
        self.save_revocations(now)?;
        self.update(|registry| {
            registry.check_host(binding, now)?;
            let entry = registry
                .computers
                .iter_mut()
                .find(|entry| entry.binding == *binding)
                .ok_or_else(denied)?;
            if entry.revoked_at.is_some()
                || entry.state == BootState::Pending
                || boot < entry.binding.boot
                || boot == entry.binding.boot && entry.state != BootState::Reserved
            {
                return Err(denied());
            }
            entry.binding.boot = boot;
            entry.state = BootState::Running;
            Ok(entry.binding.clone())
        })
    }

    pub(in crate::link) fn revoked_computers(
        &self,
        hub: NodeId,
        host: NodeId,
        active: &BTreeSet<(ComputerId, u64)>,
    ) -> Result<BTreeSet<(ComputerId, u64)>> {
        Ok(self
            .read()?
            .computers
            .iter()
            .filter_map(|entry| {
                let binding = &entry.binding;
                let key = (binding.computer, binding.revision);
                (binding.hub == hub
                    && binding.host == host
                    && entry.revoked_at.is_some()
                    && active.contains(&key))
                .then_some(key)
            })
            .collect())
    }

    pub(crate) fn revoke_computer_bindings(
        &self,
        hub: NodeId,
        host: NodeId,
        revoked: &BTreeSet<(ComputerId, u64)>,
        now: u64,
    ) -> Result<BTreeSet<(ComputerId, u64)>> {
        let matches = |entry: &ComputerTrust| {
            let binding = &entry.binding;
            binding.hub == hub
                && binding.host == host
                && revoked.contains(&(binding.computer, binding.revision))
        };
        let current = self.read()?;
        let known = current.computers.iter().filter(|entry| matches(entry));
        if known.clone().all(|entry| entry.revoked_at.is_some())
            && (hub != host || known.clone().count() == revoked.len())
        {
            return Ok(known
                .map(|entry| (entry.binding.computer, entry.binding.revision))
                .collect());
        }
        self.update(|registry| {
            let mut saved = BTreeSet::new();
            for entry in registry.computers.iter_mut().filter(|entry| matches(entry)) {
                entry.revoke(now);
                saved.insert((entry.binding.computer, entry.binding.revision));
            }
            if hub == host {
                for &(computer, revision) in revoked.difference(&saved) {
                    registry.computers.push(ComputerTrust {
                        binding: ComputerBinding {
                            hub,
                            host,
                            computer,
                            revision,
                            boot: 0,
                            expires_at: None,
                        },
                        guest: None,
                        state: BootState::Stopped,
                        archive_sha256: None,
                        archive_revision: None,
                        funding: None,
                        revoked_at: Some(now),
                    });
                }
                return Ok(revoked.clone());
            }
            Ok(saved)
        })
    }
}
