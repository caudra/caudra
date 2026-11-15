//! What one link has in hand: the operations it runs and the bytes of replies it has yet to
//! write. The link reads no further request while either is at its limit, so a client that
//! floods requests or stops reading replies only stops its own link.

use std::io::{self, Write};
use std::sync::{Arc, Mutex};

use flume::{Receiver, Sender};

use super::rpc::WireReply;
use crate::locked;

/// The most operations one link runs at once.
const LINK_OPERATIONS: usize = 64;
/// The most bytes of replies one link holds unwritten before it reads no further request.
const LINK_REPLY_BYTES: usize = 4 * 1024 * 1024;

/// How much one link has in hand before it reads no further request.
#[derive(Clone, Debug)]
pub(crate) struct LinkLimits {
    pub(crate) operations: usize,
    pub(crate) reply_bytes: usize,
}

impl Default for LinkLimits {
    fn default() -> Self {
        Self {
            operations: LINK_OPERATIONS,
            reply_bytes: LINK_REPLY_BYTES,
        }
    }
}

/// One link's operations running and replies unwritten, against its [`LinkLimits`].
pub(crate) struct Backlog {
    limits: LinkLimits,
    load: Mutex<Load>,
    eased: Sender<()>,
    easing: Receiver<()>,
}

#[derive(Default)]
struct Load {
    running: usize,
    unwritten: usize,
}

impl Backlog {
    pub(crate) fn new(limits: LinkLimits) -> Self {
        let (eased, easing) = flume::bounded(1);
        Self {
            limits,
            load: Mutex::default(),
            eased,
            easing,
        }
    }

    /// Room for one more operation, once the link runs fewer than its limit and holds fewer
    /// reply bytes unwritten than its budget.
    pub(crate) async fn admit(self: &Arc<Self>) -> Running {
        loop {
            {
                let mut load = locked(&self.load);
                if load.running < self.limits.operations && load.unwritten < self.limits.reply_bytes
                {
                    load.running += 1;
                    return Running(Arc::clone(self));
                }
            }
            let _ = self.easing.recv_async().await;
        }
    }

    /// Lets go of `bytes` of replies the link wrote.
    pub(crate) fn written(&self, bytes: usize) {
        let mut load = locked(&self.load);
        load.unwritten = load.unwritten.saturating_sub(bytes);
        drop(load);
        self.ease();
    }

    fn ease(&self) {
        let _ = self.eased.try_send(());
    }
}

/// An operation the link runs, which holds its room until it answers.
pub(crate) struct Running(Arc<Backlog>);

impl Running {
    /// `reply`, its bytes held unwritten until [`Backlog::written`] lets go of them.
    pub(crate) fn answer(self, reply: WireReply) -> WireReply {
        locked(&self.0.load).unwritten += reply_bytes(&reply);
        reply
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let mut load = locked(&self.0.load);
        load.running = load.running.saturating_sub(1);
        drop(load);
        self.0.ease();
    }
}

/// The bytes `reply`'s JSON takes.
pub(crate) fn reply_bytes(reply: &WireReply) -> usize {
    let mut counted = Counted(0);
    if let Err(error) = serde_json::to_writer(&mut counted, reply) {
        tracing::warn!(%error, op = reply.op.0, "a native reply did not serialize");
    }
    counted.0
}

struct Counted(usize);

impl Write for Counted {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
