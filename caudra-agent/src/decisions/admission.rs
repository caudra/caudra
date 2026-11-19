use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::time::Instant;

use async_io::Timer;
use async_lock::{Semaphore, SemaphoreGuardArc};
use futures_lite::future;
use smol::channel::{self, Receiver, Sender};

/// Content screening calls one engine runs at once, across every session on
/// it, so a batch of fetches queues rather than timing out together.
pub(super) const MAX_SCREENING_CALLS: usize = 4;
/// The screening slots inbound peer mail may hold at once, so tool results
/// always find one.
pub(super) const MAX_MAIL_SCREENING_CALLS: usize = 2;

/// What a screening call screens, which decides the slots it may take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Lane {
    ToolResult,
    Mail,
}

/// What every service on one engine shares: the calls left lingering, and the
/// slots content screening reaches the engine through.
#[derive(Clone)]
pub(super) struct EngineLimits {
    pub(super) lingering: Arc<AtomicUsize>,
    screening: Arc<Semaphore>,
    mail: Arc<Semaphore>,
}

impl Default for EngineLimits {
    fn default() -> Self {
        Self {
            lingering: Arc::default(),
            screening: Arc::new(Semaphore::new(MAX_SCREENING_CALLS)),
            mail: Arc::new(Semaphore::new(MAX_MAIL_SCREENING_CALLS)),
        }
    }
}

impl EngineLimits {
    pub(super) fn try_admit(&self, lane: Lane) -> Option<Admission> {
        let lane = match lane {
            Lane::ToolResult => None,
            Lane::Mail => Some(self.mail.try_acquire_arc()?),
        };
        Some(Admission {
            _slot: self.screening.try_acquire_arc()?,
            _lane: lane,
        })
    }

    /// A slot, or `None` once `until` passes without one.
    pub(super) async fn admit(&self, lane: Lane, until: Instant) -> Option<Admission> {
        future::race(
            async {
                let lane = match lane {
                    Lane::ToolResult => None,
                    Lane::Mail => Some(self.mail.acquire_arc().await),
                };
                Some(Admission {
                    _slot: self.screening.acquire_arc().await,
                    _lane: lane,
                })
            },
            async {
                Timer::at(until).await;
                None
            },
        )
        .await
    }
}

/// A screening slot. The request it admits holds it until that request is
/// over, lingering included, so a call its caller gave up on still counts.
pub struct Admission {
    _slot: SemaphoreGuardArc,
    /// The mail lane's own slot, held beside the shared one.
    _lane: Option<SemaphoreGuardArc>,
}

/// Rides on a request's task. Dropped when the task ends or is cancelled, it
/// frees the slot and settles the request's [`Settled`].
pub(super) struct Hold {
    _admission: Option<Admission>,
    _done: Sender<()>,
}

/// Resolves once a request's task is over, so the same question is never in
/// flight twice.
pub struct Settled(Receiver<()>);

impl Settled {
    pub async fn wait(self) {
        let _ = self.0.recv().await;
    }
}

pub(super) fn hold(admission: Option<Admission>) -> (Hold, Settled) {
    let (done, settled) = channel::bounded(1);
    (
        Hold {
            _admission: admission,
            _done: done,
        },
        Settled(settled),
    )
}

#[cfg(test)]
mod tests {
    use super::{EngineLimits, Lane, MAX_MAIL_SCREENING_CALLS, MAX_SCREENING_CALLS};

    #[test]
    fn mail_takes_at_most_its_share_of_the_screening_slots() {
        let limits = EngineLimits::default();
        let mail: Vec<_> = (0..MAX_MAIL_SCREENING_CALLS)
            .map(|_| limits.try_admit(Lane::Mail).unwrap())
            .collect();
        assert!(limits.try_admit(Lane::Mail).is_none());
        let tools: Vec<_> = (MAX_MAIL_SCREENING_CALLS..MAX_SCREENING_CALLS)
            .map(|_| limits.try_admit(Lane::ToolResult).unwrap())
            .collect();
        assert!(limits.try_admit(Lane::ToolResult).is_none());
        drop(mail);
        assert!(limits.try_admit(Lane::Mail).is_some());
        drop(tools);
    }
}
