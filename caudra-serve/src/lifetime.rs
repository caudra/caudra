//! How long a connection lasts. Most requests take milliseconds and live by
//! the connection's own lifetime; one that runs git over a whole tree holds
//! the connection open until it answers, up to as long as git may take, and
//! a session status stream holds it until the stream ends.

use std::future;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::{self, Instant};

/// A connection's lifetime, which every request on it carries as an
/// extension.
#[derive(Clone)]
pub(crate) struct Lifetime {
    ends: Instant,
    held: Arc<watch::Sender<Held>>,
}

/// What keeps a connection open past its own lifetime.
#[derive(Clone, Copy)]
enum Held {
    Not,
    Until(Instant),
    Open,
}

/// Keeps the connection open until dropped, or until its limit passes.
#[must_use]
pub(crate) struct Hold(Arc<watch::Sender<Held>>);

impl Lifetime {
    pub(crate) fn starting_now(lifetime: Duration) -> Self {
        Self {
            ends: Instant::now() + lifetime,
            held: Arc::new(watch::Sender::new(Held::Not)),
        }
    }

    /// Holds the connection open for up to `longest` from now, past its own
    /// lifetime.
    pub(crate) fn hold(&self, longest: Duration) -> Hold {
        self.held_as(Held::Until(Instant::now() + longest))
    }

    /// Holds the connection open past its own lifetime until dropped.
    pub(crate) fn hold_open(&self) -> Hold {
        self.held_as(Held::Open)
    }

    fn held_as(&self, held: Held) -> Hold {
        self.held.send_replace(held);
        Hold(Arc::clone(&self.held))
    }

    /// Waits until the lifetime has passed and no request holds it.
    pub(crate) async fn ended(&self) {
        let mut held = self.held.subscribe();
        loop {
            let until = match *held.borrow_and_update() {
                Held::Not => Some(self.ends),
                Held::Until(until) => Some(until.max(self.ends)),
                Held::Open => None,
            };
            let passed = async {
                match until {
                    Some(until) => time::sleep_until(until).await,
                    None => future::pending().await,
                }
            };
            tokio::select! {
                () = passed => return,
                changed = held.changed() => if changed.is_err() {
                    return;
                },
            }
        }
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.0.send_replace(Held::Not);
    }
}
