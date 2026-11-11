//! Hooks other crates' tests use to order a race against a link that would
//! otherwise land only by chance.

use std::sync::{Mutex, MutexGuard, PoisonError};

use futures::channel::oneshot;

type Watch = (u32, Box<dyn FnOnce() + Send>);

static AWAITING_ADVISORY: Mutex<Vec<Watch>> = Mutex::new(Vec::new());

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

fn watched() -> MutexGuard<'static, Vec<Watch>> {
    AWAITING_ADVISORY
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}
