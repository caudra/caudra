use std::any::Any;
use std::future::Future;
use std::pin::Pin;

use caudra_storage::id::ControllerId;

use crate::session::session_queue::SessionQueue;

/// What holds a session's workspace siblings still until the restore it was taken for lands.
pub type SiblingHold = Box<dyn Any + Send>;

/// Holds the other sessions sharing a session's workspace still while it restores: a rewind,
/// revert or unrevert moves the files and history they work on. The host that runs the
/// sessions supplies it, since only the host knows which of them share a workspace.
pub trait RestoreGuard: Send + Sync {
    /// Holds the guarded session's workspace siblings still, or answers `None` while one of
    /// them works.
    fn hold_siblings(&self) -> Pin<Box<dyn Future<Output = Option<SiblingHold>> + Send + '_>>;
}

/// Keeps a session's queued turns, and the runs nobody prompted, from starting until dropped.
pub struct TurnHold {
    queue: SessionQueue,
    controller: ControllerId,
}

impl TurnHold {
    pub(crate) fn new(queue: &SessionQueue) -> Self {
        let controller = ControllerId::generate();
        queue.allow_next_turn(controller, false);
        Self {
            queue: queue.clone(),
            controller,
        }
    }
}

impl Drop for TurnHold {
    fn drop(&mut self) {
        self.queue.withdraw_controller(self.controller);
    }
}
