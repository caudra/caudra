//! A step that tests can hold for one session: the step reports reaching the hold, then waits
//! until the test lets it go.

use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use caudra_storage::id::SessionId;

/// The step a hold closes, one per session: it says when it got there, then waits for the
/// release.
struct Gate {
    session_id: SessionId,
    entered: flume::Sender<()>,
    released: flume::Receiver<()>,
}

pub(crate) struct Gates(Mutex<Vec<Gate>>);

impl Gates {
    pub(crate) const fn new() -> Self {
        Self(Mutex::new(Vec::new()))
    }

    pub(crate) fn hold(&self, session_id: SessionId) -> Held {
        let (entered_tx, entered) = flume::bounded(1);
        let (release, released) = flume::bounded(0);
        let mut gates = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        gates.retain(|gate| gate.session_id != session_id);
        gates.push(Gate {
            session_id,
            entered: entered_tx,
            released,
        });
        Held {
            entered,
            _release: release,
        }
    }

    /// Waits while a hold closes this step for `session_id`.
    pub(crate) async fn pass(&self, session_id: SessionId) {
        let gate = {
            let mut gates = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            let held = gates.iter().position(|gate| gate.session_id == session_id);
            held.map(|index| gates.swap_remove(index))
        };
        if let Some(Gate {
            entered, released, ..
        }) = gate
        {
            let _ = entered.send(());
            let _ = released.recv_async().await;
        }
    }
}

pub(crate) struct Held {
    entered: flume::Receiver<()>,
    _release: flume::Sender<()>,
}

impl Held {
    pub(crate) fn entered(&self, timeout: Duration) -> bool {
        self.entered.recv_timeout(timeout).is_ok()
    }
}
