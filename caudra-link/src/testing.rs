//! Hooks other crates' tests use to order a race against a link that would
//! otherwise land only by chance, and to dial a name no DNS knows.

use std::net::SocketAddr;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use futures::channel::oneshot;
use futures::future::{self, BoxFuture};

use crate::clock::Clock;
use crate::transport::{Frames, VerifiedLocalFrames};
use crate::{Driver, Link, LinkOptions, Result, Session};

type Watch = (u32, Box<dyn FnOnce() + Send>);

static AWAITING_ADVISORY: Mutex<Vec<Watch>> = Mutex::new(Vec::new());
static RESOLVED: Mutex<Vec<(String, SocketAddr)>> = Mutex::new(Vec::new());

/// A clock that never moves, so no deadline set on it passes.
struct StillClock(Instant);

impl Clock for StillClock {
    fn now(&self) -> Instant {
        self.0
    }
    fn until(&self, _deadline: Instant) -> BoxFuture<'_, ()> {
        Box::pin(future::pending())
    }
}

/// Starts a link whose clock stands still: its heartbeat never ticks, and
/// a read awaiting a close advisory waits until the link closes.
pub fn start_with_still_clock(session: Session, options: LinkOptions) -> Result<(Link, Driver)> {
    Link::start_with_clock(session, options, Box::new(StillClock(Instant::now())))
}

/// `frames` as though a local transport verified they come from this user on this machine, so
/// a test links a process sharing a hub's state over memory.
pub fn verified_local(frames: Frames) -> VerifiedLocalFrames {
    VerifiedLocalFrames(frames)
}

/// Hears once a read of channel `channel`, on any link, saw its stream end
/// without a close advisory and began waiting out the close deadline.
pub fn awaiting_close_advisory(channel: u32) -> oneshot::Receiver<()> {
    let (heard, hearing) = oneshot::channel();
    on_awaiting_close_advisory(channel, move || {
        let _ = heard.send(());
    });
    hearing
}

/// Runs `then` inside the read of channel `channel`, on any link, that saw
/// its stream end without a close advisory, just before it begins waiting
/// out the close deadline.
pub fn on_awaiting_close_advisory(channel: u32, then: impl FnOnce() + Send + 'static) {
    watched().push((channel, Box::new(then)));
}

pub(crate) fn began_awaiting_close_advisory(channel: u32) {
    let began: Vec<Watch> = watched()
        .extract_if(.., |(watched, _)| *watched == channel)
        .collect();
    for (_, then) in began {
        then();
    }
}

/// Makes every WebSocket dial to `host`, on any port, in this process reach
/// `at` instead, still naming `host` in TLS and HTTP, as a fake DNS would.
pub fn resolve(host: &str, at: SocketAddr) {
    let mut resolved = RESOLVED.lock().unwrap_or_else(PoisonError::into_inner);
    resolved.retain(|(name, _)| !name.eq_ignore_ascii_case(host));
    resolved.push((host.to_owned(), at));
}

pub(crate) fn resolved(host: &str) -> Option<SocketAddr> {
    RESOLVED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(host))
        .map(|(_, at)| *at)
}

fn watched() -> MutexGuard<'static, Vec<Watch>> {
    AWAITING_ADVISORY
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}
