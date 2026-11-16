use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Weak};

use caudra_agent::session::restore_guard::{RestoreGuard, SiblingHold};
use caudra_storage::id::SessionId;
use flume::{Receiver, Sender};

use super::SessionTransition;

/// What the runtime of a tab asks of the loop for a restore it runs.
pub(super) enum RestoreHoldRequest {
    /// Holds the tabs sharing `session`'s workspace still, answering `None` while one of them
    /// works.
    Hold {
        session: SessionId,
        reply: Sender<Option<SiblingHold>>,
    },
    /// A restore let its tabs go, so the loop looks at them again.
    Released,
}

/// The channel the runtimes of the loop's tabs ask it for restore holds on.
pub(super) struct RestoreHolds {
    pub(super) requests: Sender<RestoreHoldRequest>,
    pub(super) received: Receiver<RestoreHoldRequest>,
}

impl Default for RestoreHolds {
    fn default() -> Self {
        let (requests, received) = flume::unbounded();
        Self { requests, received }
    }
}

/// The guard the runtime of a tab restores under: the loop holds the tabs sharing its workspace.
pub(super) struct TabRestoreGuard {
    pub(super) session: SessionId,
    pub(super) requests: Sender<RestoreHoldRequest>,
}

impl RestoreGuard for TabRestoreGuard {
    fn hold_siblings(&self) -> Pin<Box<dyn Future<Output = Option<SiblingHold>> + Send + '_>> {
        Box::pin(async move {
            let (reply, held) = flume::bounded(1);
            self.requests
                .send_async(RestoreHoldRequest::Hold {
                    session: self.session,
                    reply,
                })
                .await
                .ok()?;
            held.recv_async().await.ok().flatten()
        })
    }
}

/// The tabs a restore its runtime runs holds still, until the runtime lets go.
pub(super) struct RuntimeRestoreHold {
    transitions: Vec<SessionTransition>,
    held: Option<Arc<()>>,
    released: Sender<RestoreHoldRequest>,
}

impl RuntimeRestoreHold {
    /// The hold, whose tabs are held once [`Self::over`] has them, and what tells the restoring
    /// tab it is still held.
    pub(super) fn new(released: Sender<RestoreHoldRequest>) -> (Self, Weak<()>) {
        let held = Arc::new(());
        let holding = Arc::downgrade(&held);
        (
            Self {
                transitions: Vec::new(),
                held: Some(held),
                released,
            },
            holding,
        )
    }

    /// The hold over `transitions`, or none once they could not be held, which lets the tabs go.
    pub(super) fn over<E>(
        mut self,
        transitions: Result<Vec<SessionTransition>, E>,
    ) -> Option<Self> {
        self.transitions = transitions.ok()?;
        Some(self)
    }
}

impl Drop for RuntimeRestoreHold {
    fn drop(&mut self) {
        self.transitions.clear();
        self.held = None;
        let _ = self.released.send(RestoreHoldRequest::Released);
    }
}
