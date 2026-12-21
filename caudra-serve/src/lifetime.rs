//! How long a connection lasts. Once its lifetime passes it takes no new
//! request, held or not. Most requests take milliseconds and finish within
//! the drain budget; one that runs git over a whole tree holds the
//! connection open until it answers, up to as long as git may take, and an
//! event stream or a socket holds it until it ends. An HTTP/2 connection
//! carries many requests and sockets at once, so each holds it apart. A
//! request that lets go may not have written all of its answer yet, so the
//! connection then has the drain budget again to finish it.

use std::future;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use futures_util::StreamExt;
use tokio::sync::watch;
use tokio::time::{self, Instant};

/// A connection's lifetime, which every request on it carries as an
/// extension.
#[derive(Clone)]
pub(crate) struct Lifetime {
    ends: Instant,
    holds: Arc<watch::Sender<Vec<Held>>>,
}

/// What keeps a connection open past its own lifetime.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Held {
    Until(Instant),
    Open,
}

/// Keeps the connection open until dropped, or until its limit passes.
#[must_use]
pub(crate) struct Hold {
    holds: Arc<watch::Sender<Vec<Held>>>,
    held: Held,
}

impl Lifetime {
    pub(crate) fn starting_now(lifetime: Duration) -> Self {
        Self {
            ends: Instant::now() + lifetime,
            holds: Arc::new(watch::Sender::new(Vec::new())),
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
        self.holds.send_modify(|holds| holds.push(held));
        Hold {
            holds: Arc::clone(&self.holds),
            held,
        }
    }

    /// Waits until the lifetime has passed, held or not, so the connection
    /// takes no new request after it.
    pub(crate) async fn ended(&self) {
        time::sleep_until(self.ends).await;
    }

    /// Waits until no request holds the connection and `budget` has passed
    /// since the wait began and since a hold was last taken or let go, so a
    /// request that took its hold only once the lifetime ended still
    /// finishes, and one that lets go before its answer is written out, as
    /// an event stream at its age does, still sends the rest of it.
    pub(crate) async fn drained(&self, budget: Duration) {
        let mut ends = Instant::now() + budget;
        let mut holds = self.holds.subscribe();
        loop {
            let until =
                holds
                    .borrow_and_update()
                    .iter()
                    .try_fold(ends, |latest, held| match held {
                        Held::Until(until) => Some(latest.max(*until)),
                        Held::Open => None,
                    });
            let passed = async {
                match until {
                    Some(until) => time::sleep_until(until).await,
                    None => future::pending().await,
                }
            };
            tokio::select! {
                () = passed => return,
                changed = holds.changed() => match changed {
                    Ok(()) => ends = Instant::now() + budget,
                    Err(_) => return,
                },
            }
        }
    }
}

impl Hold {
    pub(crate) fn through(self, body: Body) -> Body {
        Body::from_stream(body.into_data_stream().inspect(move |chunk| {
            let _held = &self;
            if chunk.is_err() {
                tracing::debug!("media stream failed after headers");
            }
        }))
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.holds.send_modify(|holds| {
            if let Some(index) = holds.iter().position(|held| *held == self.held) {
                holds.swap_remove(index);
            }
        });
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
    const ENDED_EARLY: &str = "the lifetime ended before it passed";
    const NOT_ENDED: &str = "a hold kept the lifetime from ending";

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

    #[test_case(true ; "open")]
    #[test_case(false ; "timed")]
    #[tokio::test(start_paused = true)]
    async fn the_lifetime_ends_on_time_while_a_request_holds_the_connection(open: bool) {
        let lifetime = Lifetime::starting_now(LIFETIME);
        let _hold = if open {
            lifetime.hold_open()
        } else {
            lifetime.hold(LIFETIME * 2)
        };
        let mut ended = pin!(lifetime.ended());

        assert!(
            timeout(LIFETIME - TICK, &mut ended).await.is_err(),
            "{ENDED_EARLY}"
        );
        assert!(timeout(TICK, ended).await.is_ok(), "{NOT_ENDED}");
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
            drains_a_budget_after_the_last_hold(drained).await;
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

    /// A request lets go of its hold before hyper has written all of its
    /// answer, so the connection waits the budget out again before it drops.
    async fn drains_a_budget_after_the_last_hold(drained: impl Future<Output = ()>) {
        let mut drained = pin!(drained);
        assert!(
            timeout(BUDGET - TICK, &mut drained).await.is_err(),
            "{DRAINED_EARLY}"
        );
        assert!(timeout(TICK, drained).await.is_ok(), "{NOT_DRAINED}");
    }

    /// One HTTP/2 connection carries a socket and requests at once, so a
    /// request that lets go leaves the socket's hold in place.
    #[test_case(true ; "open_hold_outlives_a_timed_one")]
    #[test_case(false ; "timed_hold_outlives_an_open_one")]
    #[tokio::test(start_paused = true)]
    async fn each_hold_keeps_the_connection_until_the_last_lets_go(open_last: bool) {
        let lifetime = Lifetime::starting_now(LIFETIME);
        time::advance(LIFETIME).await;
        let (first, last) = if open_last {
            (lifetime.hold(HOLD), lifetime.hold_open())
        } else {
            (lifetime.hold_open(), lifetime.hold(HOLD))
        };
        drop(first);
        let mut drained = pin!(lifetime.drained(BUDGET));

        assert!(
            timeout(BUDGET * 2, &mut drained).await.is_err(),
            "{DRAINED_DESPITE_HOLD}"
        );
        drop(last);
        drains_a_budget_after_the_last_hold(drained).await;
    }
}
