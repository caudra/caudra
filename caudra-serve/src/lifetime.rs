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
        self.passed(self.ends).await;
    }

    /// Waits until `budget` from now has passed and no request holds the connection, so a
    /// request that took its hold only once the lifetime ended still finishes.
    pub(crate) async fn drained(&self, budget: Duration) {
        self.passed(Instant::now() + budget).await;
    }

    async fn passed(&self, ends: Instant) {
        let mut held = self.held.subscribe();
        loop {
            let until = match *held.borrow_and_update() {
                Held::Not => Some(ends),
                Held::Until(until) => Some(until.max(ends)),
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

#[cfg(test)]
mod tests {
    use std::pin::pin;
    use std::time::Duration;

    use test_case::test_case;
    use tokio::time::{self, timeout};

    use super::Lifetime;

    const LIFETIME: Duration = Duration::from_secs(10);
    const BUDGET: Duration = Duration::from_secs(1);
    const HOLD: Duration = Duration::from_secs(4);
    const TICK: Duration = Duration::from_millis(1);
    const DRAINED_EARLY: &str = "the connection drained before its budget passed";
    const DRAINED_DESPITE_HOLD: &str = "the connection drained while a request held it";
    const NOT_DRAINED: &str = "the connection never drained";

    #[tokio::test(start_paused = true)]
    async fn without_a_hold_the_connection_drains_once_the_budget_passes() {
        let lifetime = Lifetime::starting_now(LIFETIME);
        time::advance(LIFETIME).await;
        let mut drained = pin!(lifetime.drained(BUDGET));

        assert!(
            timeout(BUDGET - TICK, &mut drained).await.is_err(),
            "{DRAINED_EARLY}"
        );
        assert!(timeout(TICK, drained).await.is_ok(), "{NOT_DRAINED}");
    }

    #[test_case(true ; "until_the_hold_is_dropped")]
    #[test_case(false ; "until_the_hold_limit_passes")]
    #[tokio::test(start_paused = true)]
    async fn a_hold_taken_once_the_lifetime_ended_keeps_the_connection_past_the_budget(
        dropped: bool,
    ) {
        let lifetime = Lifetime::starting_now(LIFETIME);
        time::advance(LIFETIME).await;
        let hold = lifetime.hold(HOLD);
        let mut drained = pin!(lifetime.drained(BUDGET));

        assert!(
            timeout(BUDGET * 2, &mut drained).await.is_err(),
            "{DRAINED_DESPITE_HOLD}"
        );
        if dropped {
            drop(hold);
            assert!(timeout(TICK, drained).await.is_ok(), "{NOT_DRAINED}");
        } else {
            assert!(
                timeout(HOLD - BUDGET * 2 - TICK, &mut drained)
                    .await
                    .is_err(),
                "{DRAINED_DESPITE_HOLD}"
            );
            assert!(timeout(TICK, drained).await.is_ok(), "{NOT_DRAINED}");
        }
    }
}
