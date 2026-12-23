use std::collections::HashMap;
use std::io;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use caudra_computer::backend::ComputerState;
use caudra_computer::registry::Computers;
use caudra_link::control::ComputerBinding;
use caudra_link::transport::{Frames, records};
use caudra_link::{CloseCode, ComputerInvitation, LinkError, NodeId, Result};
use caudra_storage::computers::{ComputerNode, ComputerStore};
use caudra_storage::id::ComputerId;
use caudra_storage::usage_ledger::UsageLedger;
use tokio::time::sleep;
use tokio_util::compat::TokioAsyncReadCompatExt;
use tokio_util::task::AbortOnDropHandle;

use super::sessions::history;
use super::{ComputerLink, ComputerPermit, LinkHub, blocking, build, now_ms};
use crate::computers::ComputerService;
use crate::link::registry::computers::{ComputerConnection, WorkHost};

const DISCOVER: Duration = Duration::from_secs(10);
pub(super) const RECHECK: Duration = Duration::from_secs(1);

struct Connected<'a> {
    hub: &'a LinkHub,
    permit: &'a ComputerPermit,
}

impl Connected<'_> {
    fn changed(&self) {
        self.hub.computer_changed();
    }
}

impl Drop for Connected<'_> {
    fn drop(&mut self) {
        self.permit.disconnect();
        self.changed();
    }
}

impl LinkHub {
    pub(crate) fn connected_local_boot(&self, node: &ComputerNode) -> Option<u64> {
        let here = self.own_id();
        self.pairing
            .registry
            .connected_boot(here, here, node.computer, node.revision, now_ms())
    }

    pub(crate) async fn supervise_computers(self: Arc<Self>, service: Arc<ComputerService>) {
        let Ok(version) = build() else { return };
        let mut active = HashMap::<(NodeId, ComputerId), AbortOnDropHandle<()>>::new();
        let here = self.own_id();
        loop {
            self.recover_inference().await;
            let state = self.store.clone();
            let candidates = blocking(move || {
                ComputerStore::open(&state)
                    .map_err(io::Error::other)?
                    .node_candidates(here, here, now_ms())
                    .map_err(io::Error::other)
            })
            .await;
            active.retain(|_, task| !task.is_finished());
            if let Ok(Ok(candidates)) = candidates {
                for (node, name, boot) in candidates {
                    active.entry((here, node.computer)).or_insert_with(|| {
                        let hub = Arc::clone(&self);
                        let service = Arc::clone(&service);
                        let version = version.clone();
                        AbortOnDropHandle::new(tokio::spawn(async move {
                            if let Err(error) = hub.connect_computer(&service, &node, &name, boot, version).await {
                                tracing::debug!(computer = %node.computer, boot, %error, "private computer link unavailable");
                            }
                        }))
                    });
                }
            }
            let pairing = Arc::clone(&self.pairing);
            if let Ok(Ok(remote)) =
                blocking(move || pairing.registry.remote_computers(here, now_ms())).await
            {
                for (binding, digest) in remote {
                    active.entry((binding.host, binding.computer)).or_insert_with(|| {
                        let hub = Arc::clone(&self);
                        let version = version.clone();
                        AbortOnDropHandle::new(tokio::spawn(async move {
                            if let Err(error) = hub.connect_remote(&binding, digest, version).await {
                                tracing::debug!(computer = %binding.computer, host = %binding.host, %error, "linked computer tunnel unavailable");
                            }
                        }))
                    });
                }
            }
            tokio::select! {
                () = self.stop.cancelled() => return,
                () = sleep(DISCOVER) => (),
            }
        }
    }

    async fn recover_inference(&self) {
        if self.inference_recovered.load(Ordering::Acquire) {
            return;
        }
        let state = self.store.clone();
        match blocking(move || UsageLedger::open(&state)?.recover_inference()).await {
            Ok(Ok(unresolved)) => {
                tracing::debug!(unresolved, "recovered computer model requests");
                self.inference_recovered.store(true, Ordering::Release);
            }
            Ok(Err(error)) => {
                tracing::warn!(%error, "could not recover computer model requests");
            }
            Err(error) => {
                tracing::warn!(%error, "could not recover computer model requests");
            }
        }
    }

    async fn connect_computer(
        self: &Arc<Self>,
        service: &Arc<ComputerService>,
        node: &ComputerNode,
        name: &str,
        boot: u64,
        version: String,
    ) -> Result<()> {
        let denied = || LinkError::Closed(CloseCode::PolicyDenied);
        let hub = Arc::clone(&self.pairing);
        let reviewed = node.clone();
        let here = self.own_id();
        if !blocking(move || {
            hub.registry
                .has_computer(here, here, reviewed.computer, reviewed.revision)
        })
        .await??
        {
            return Err(denied());
        }
        let computers = service.computers().await.map_err(|_| denied())?;
        let binding = ComputerBinding {
            hub: here,
            host: here,
            computer: node.computer,
            revision: node.revision,
            boot,
            expires_at: node.expires_at,
        };
        let vm = computers.get(name).await.map_err(|_| denied())?;
        if vm.record.id != node.computer || vm.lifecycle.boot != boot {
            return Err(denied());
        }
        let pairing = Arc::clone(&self.pairing);
        if vm.state == Some(ComputerState::Stopped) {
            return blocking(move || pairing.registry.stop_running_computer(&binding, now_ms()))
                .await?;
        }
        computers
            .check_node_boot(name, node, boot)
            .await
            .map_err(|_| denied())?;
        let (route, invitation) = self.activate_route(binding).await?;
        let process = tokio::select! {
            biased;
            () = route.permit.ended() => return Err(LinkError::Closed(CloseCode::Revoked)),
            result = computers.start_managed_node(name, node, here, boot, invitation) => result.map_err(io::Error::other)?,
        };
        tokio::select! {
            biased;
            () = invalidated(&computers, node, name, boot) => Err(denied()),
            result = self.accept_computer(&route, here, records(process.compat()), version, WorkHost::Local(node.clone()), Some(service)) => result,
        }
    }

    pub(super) async fn activate_route(
        &self,
        binding: ComputerBinding,
    ) -> Result<(ComputerLink, Option<ComputerInvitation>)> {
        let current = binding.clone();
        let pairing = Arc::clone(&self.pairing);
        let pair =
            blocking(move || pairing.registry.activate_computer(&current, now_ms())).await??;
        let invitation = pair
            .then(|| ComputerInvitation::generate(self.acceptor.identity().fingerprint()))
            .transpose()?;
        let route =
            ComputerLink::new(Arc::clone(&self.pairing), binding, invitation.as_ref()).await?;
        Ok((route, invitation))
    }

    pub(super) async fn accept_computer(
        self: &Arc<Self>,
        route: &ComputerLink,
        host: NodeId,
        frames: Frames,
        version: String,
        via: WorkHost,
        service: Option<&Arc<ComputerService>>,
    ) -> Result<()> {
        let session = route.accept(&self.acceptor, host, frames).await?;
        let guest = session.peer_identity().node_id();
        route
            .serve(session, version, |link| async move {
                let connected = Connected {
                    hub: self,
                    permit: &route.permit,
                };
                route
                    .permit
                    .publish(ComputerConnection { link, guest, via })?;
                connected.changed();
                tokio::select! {
                    result = history::replicate(&self.store, &route.permit, || connected.changed()) => result,
                    result = self.answer_asks(service, &route.permit) => result,
                }
            })
            .await
    }
}

pub(super) async fn invalidated(computers: &Computers, node: &ComputerNode, name: &str, boot: u64) {
    loop {
        sleep(RECHECK).await;
        if computers.check_node_boot(name, node, boot).await.is_err() {
            return;
        }
    }
}
