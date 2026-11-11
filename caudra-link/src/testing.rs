//! Hooks other crates' tests use to order a race against a link that would
//! otherwise land only by chance.

use std::sync::{Mutex, MutexGuard, PoisonError};

use futures::channel::oneshot;

static AWAITING_ADVISORY: Mutex<Vec<(u32, oneshot::Sender<()>)>> = Mutex::new(Vec::new());

/// Hears once a read of channel `channel`, on any link, saw its stream end
/// without a close advisory and began waiting out the close deadline.
pub fn awaiting_close_advisory(channel: u32) -> oneshot::Receiver<()> {
    let (heard, hearing) = oneshot::channel();
    watched().push((channel, heard));
    hearing
}

pub(crate) fn began_awaiting_close_advisory(channel: u32) {
    for (_, heard) in watched().extract_if(.., |(watched, _)| *watched == channel) {
        let _ = heard.send(());
    }
}

fn watched() -> MutexGuard<'static, Vec<(u32, oneshot::Sender<()>)>> {
    AWAITING_ADVISORY
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}
