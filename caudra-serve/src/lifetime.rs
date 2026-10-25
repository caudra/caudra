//! How long a connection lasts. Most requests take milliseconds and live by
//! the connection's own lifetime; one that runs git over a whole tree holds
//! the connection open until it answers, up to as long as git may take.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::{self, Instant};

/// A connection's lifetime, which every request on it carries as an
/// extension.
#[derive(Clone)]
pub(crate) struct Lifetime {
    ends: Instant,
    held_until: Arc<watch::Sender<Option<Instant>>>,
}

/// Keeps the connection open until dropped, or until its limit passes.
#[must_use]
pub(crate) struct Hold(Arc<watch::Sender<Option<Instant>>>);

impl Lifetime {
    pub(crate) fn starting_now(lifetime: Duration) -> Self {
        Self {
            ends: Instant::now() + lifetime,
            held_until: Arc::new(watch::Sender::new(None)),
        }
    }

    /// Holds the connection open for up to `longest` from now, past its own
    /// lifetime.
    pub(crate) fn hold(&self, longest: Duration) -> Hold {
        self.held_until.send_replace(Some(Instant::now() + longest));
        Hold(Arc::clone(&self.held_until))
    }

    /// Waits until the lifetime has passed and no request holds it.
    pub(crate) async fn ended(&self) {
        let mut held = self.held_until.subscribe();
        loop {
            let until = held
                .borrow_and_update()
                .map_or(self.ends, |held| held.max(self.ends));
            tokio::select! {
                () = time::sleep_until(until) => return,
                changed = held.changed() => if changed.is_err() {
                    return;
                },
            }
        }
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.0.send_replace(None);
    }
}
