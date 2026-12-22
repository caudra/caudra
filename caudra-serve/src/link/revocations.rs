use std::collections::BTreeSet;
use std::future::pending;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use caudra_link::control::{ProcessKind, read_json, write_json};
use caudra_link::identity::random_id;
use caudra_link::{ChannelKind, Link, LinkError, NodeId, OpenHeader, Responder, Result};
use caudra_storage::StateDir;
use caudra_storage::computers::ComputerStore;
use caudra_storage::id::ComputerId;
use futures_lite::io::AsyncWriteExt;
use tokio::sync::OwnedSemaphorePermit;
use tokio::time;

use super::dial::LinkStore;
use super::{LinkHub, blocking, now_ms};

const RESCAN: Duration = Duration::from_secs(15);
const EXCHANGE: Duration = Duration::from_secs(10);
const MAX_FRAME: usize = 16 * 1024;

type Revocations = BTreeSet<(ComputerId, u64)>;

impl LinkHub {
    async fn persist_revocations(&self, host: NodeId, revoked: Revocations) -> Result<Revocations> {
        let pairing = Arc::clone(&self.pairing);
        let hub = self.own_id();
        blocking(move || {
            pairing
                .registry
                .revoke_computer_bindings(hub, host, &revoked, now_ms())
        })
        .await?
    }

    pub(super) async fn receive_revocations(
        self: Arc<Self>,
        host: NodeId,
        responder: Responder,
        _slot: OwnedSemaphorePermit,
    ) {
        let exchange = async {
            let mut channel = responder.accept().await?;
            let revoked: Revocations = read_json(&mut channel, MAX_FRAME).await?;
            let saved = self.persist_revocations(host, revoked).await?;
            write_json(&mut channel, &saved, MAX_FRAME).await?;
            channel.close().await?;
            Ok::<_, LinkError>(())
        };
        if let Ok(Err(error)) = time::timeout(EXCHANGE, exchange).await {
            tracing::debug!(%error, %host, "computer revocations were not acknowledged");
        }
    }

    #[cfg(caudra_computers)]
    pub(crate) async fn reconcile_local_revocations(self: Arc<Self>) {
        let here = self.own_id();
        tokio::select! {
            () = self.stop.cancelled() => {}
            () = reconcile(&self.store, here, here, |batch| self.persist_revocations(here, batch)) => {}
        }
    }
}

pub(super) async fn forward(
    link: &Link,
    store: Option<&LinkStore>,
    kind: &ProcessKind,
    hub: NodeId,
) -> LinkError {
    if let Some(store) = store
        && kind == &ProcessKind::Headless
        && let Ok(negotiated) = link.ready().await
        && negotiated
            .selected
            .features
            .contains(ChannelKind::ComputerRevocations.as_str())
    {
        let state = StateDir::from_path(store.root().to_path_buf());
        let host = store.identity().public().node_id();
        if host != hub {
            reconcile(&state, hub, host, |batch| send(link, host, batch)).await;
        }
    }
    pending().await
}

async fn send(link: &Link, host: NodeId, revoked: Revocations) -> Result<Revocations> {
    let header = OpenHeader::new(
        ChannelKind::ComputerRevocations,
        random_id()?.to_string(),
        host.to_string(),
    );
    time::timeout(EXCHANGE, async {
        let mut channel = link.open(header).await?;
        write_json(&mut channel, &revoked, MAX_FRAME).await?;
        let saved: Revocations = read_json(&mut channel, MAX_FRAME).await?;
        if !saved.is_subset(&revoked) {
            return Err(LinkError::Authentication);
        }
        Ok(saved)
    })
    .await
    .map_err(|_| LinkError::Timeout)?
}

async fn reconcile<F: Future<Output = Result<Revocations>>>(
    state: &StateDir,
    hub: NodeId,
    host: NodeId,
    deliver: impl Fn(Revocations) -> F,
) {
    loop {
        let source = state.clone();
        let result = async {
            let batch = blocking(move || {
                ComputerStore::open(&source)
                    .map_err(io::Error::other)?
                    .pending_node_revocations(hub, host, now_ms())
                    .map_err(io::Error::other)
            })
            .await??;
            if batch.is_empty() {
                return Ok(false);
            }
            let revoked = batch.iter().map(|b| (b.computer, b.revision)).collect();
            let saved = deliver(revoked).await?;
            if saved.is_empty() {
                return Ok(false);
            }
            let state = state.clone();
            blocking(move || {
                let mut store = ComputerStore::open(&state).map_err(io::Error::other)?;
                for binding in batch {
                    if !saved.contains(&(binding.computer, binding.revision)) {
                        continue;
                    }
                    store
                        .acknowledge_node_revocation(&binding)
                        .map_err(io::Error::other)?;
                }
                Ok::<_, io::Error>(())
            })
            .await??;
            Ok::<_, LinkError>(true)
        }
        .await;
        match result {
            Ok(true) => continue,
            Ok(false) => (),
            Err(error) => tracing::debug!(%hub, %error, "could not sync computer revocations"),
        }
        time::sleep(RESCAN).await;
    }
}
