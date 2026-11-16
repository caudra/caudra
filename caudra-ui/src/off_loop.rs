use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex, PoisonError};

use caudra_storage::id::SessionId;
use caudra_storage::sessions::SessionLease;

/// Lets go of `lease` on a thread of its own, since letting go of the last
/// share of a session's lease takes the lock every lease shares, which
/// another process may hold.
pub(crate) fn let_go_off_loop<Lease: Send + 'static>(lease: Lease) {
    smol::unblock(move || drop(lease)).detach();
}

/// The sessions whose leases a tab let go of off the loop, until each comes
/// free, so reopening one waits for its release instead of racing it.
#[derive(Default)]
pub(crate) struct Releases(Arc<Mutex<HashMap<SessionId, flume::Receiver<Infallible>>>>);

impl Releases {
    /// Lets go of a tab's share of `lease` off the loop, as [`let_go_off_loop`] does.
    pub(crate) fn let_go(&self, lease: Arc<SessionLease>) {
        let released = lease.released();
        {
            let mut pending = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            pending.retain(|_, released| !released.is_disconnected());
            pending.insert(lease.id(), released);
        }
        let_go_off_loop(lease);
    }

    /// Runs `job`, which leases `id`, on a thread of its own once an earlier
    /// release of `id` has ended. A lease of `id` taken meanwhile waits for
    /// `job` as it would for a release.
    pub(crate) fn lease_off_loop(&self, id: SessionId, job: impl FnOnce() + Send + 'static) {
        let (holding, held) = flume::bounded::<Infallible>(0);
        let earlier = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id, held);
        smol::unblock(move || {
            if let Some(earlier) = earlier {
                let _ = earlier.recv();
            }
            job();
            drop(holding);
        })
        .detach();
    }

    /// Waits until a release of `id`'s lease this process started has ended,
    /// which waits on the same lock acquiring the lease would.
    pub(crate) fn settle(&self, id: SessionId) {
        let released = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&id);
        if let Some(released) = released {
            let _ = released.recv();
        }
    }
}
