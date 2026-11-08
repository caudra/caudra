//! The process-wide bound on foreground shell commands. Every session, subagent, and workflow in
//! this process shares it, and a command gives its slot back when it finishes or moves to the
//! background.

use std::sync::{LazyLock, Mutex, MutexGuard};

use event_listener::Event;
use futures_lite::future;

static SLOTS: LazyLock<ShellSlots> = LazyLock::new(ShellSlots::default);

#[derive(Default)]
pub(crate) struct ShellSlots {
    running: Mutex<usize>,
    freed: Event,
}

/// A running foreground command's claim on a slot, returned when dropped.
pub(crate) struct ShellSlot<'a>(&'a ShellSlots);

pub(crate) fn slots() -> &'static ShellSlots {
    &SLOTS
}

impl ShellSlots {
    fn lock(&self) -> MutexGuard<'_, usize> {
        self.running
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn try_acquire(&self, limit: usize) -> Result<ShellSlot<'_>, usize> {
        let mut running = self.lock();
        if *running < limit {
            *running += 1;
            Ok(ShellSlot(self))
        } else {
            Err(*running)
        }
    }

    /// Waits for a slot under `limit`, read per call so a changed setting applies to the next
    /// command. `on_wait` hears how many are running, once, and only when the call has to wait.
    /// `None` once `stop` ends the wait first.
    pub(crate) async fn acquire(
        &self,
        limit: usize,
        stop: impl Future<Output = ()>,
        on_wait: impl FnOnce(usize),
    ) -> Option<ShellSlot<'_>> {
        let mut on_wait = Some(on_wait);
        let admitted = async {
            loop {
                let freed = self.freed.listen();
                match self.try_acquire(limit) {
                    Ok(slot) => return Some(slot),
                    Err(running) => {
                        if let Some(on_wait) = on_wait.take() {
                            on_wait(running);
                        }
                    }
                }
                freed.await;
            }
        };
        future::or(admitted, async {
            stop.await;
            None
        })
        .await
    }
}

impl Drop for ShellSlot<'_> {
    fn drop(&mut self) {
        *self.0.lock() -= 1;
        // Waiters may hold different limits, so each one rechecks its own.
        self.0.freed.notify(usize::MAX);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CancelToken;
    use std::{cell::Cell, future::pending};
    use test_case::test_case;

    const LIMIT: usize = 1;

    fn running(slots: &ShellSlots) -> usize {
        *slots.lock()
    }

    #[test]
    fn waits_at_the_limit_until_a_slot_frees() {
        smol::block_on(async {
            let slots = ShellSlots::default();
            let held = slots.acquire(LIMIT, pending(), |_| {}).await.unwrap();
            let heard = Cell::new(None);
            let mut waiter = Box::pin(slots.acquire(LIMIT, pending(), |n| heard.set(Some(n))));
            assert!(future::poll_once(&mut waiter).await.is_none());
            assert_eq!(heard.get(), Some(LIMIT));
            drop(held);
            let admitted = waiter.await;
            assert!(admitted.is_some());
            assert_eq!(running(&slots), LIMIT);
        });
    }

    #[test]
    fn a_freed_slot_admits_exactly_one_waiter() {
        smol::block_on(async {
            let slots = ShellSlots::default();
            let held = slots.acquire(LIMIT, pending(), |_| {}).await.unwrap();
            let mut first = Box::pin(slots.acquire(LIMIT, pending(), |_| {}));
            let mut second = Box::pin(slots.acquire(LIMIT, pending(), |_| {}));
            assert!(future::poll_once(&mut first).await.is_none());
            assert!(future::poll_once(&mut second).await.is_none());
            drop(held);
            let admitted = [
                future::poll_once(&mut first).await.flatten(),
                future::poll_once(&mut second).await.flatten(),
            ];
            assert_eq!(admitted.iter().flatten().count(), 1);
            assert_eq!(running(&slots), LIMIT);
        });
    }

    #[test]
    fn stopping_a_waiter_keeps_no_slot() {
        smol::block_on(async {
            let slots = ShellSlots::default();
            let held = slots.acquire(LIMIT, pending(), |_| {}).await.unwrap();
            let (trigger, cancel) = CancelToken::new();
            let mut waiter = Box::pin(slots.acquire(LIMIT, cancel.cancelled(), |_| {}));
            assert!(future::poll_once(&mut waiter).await.is_none());
            trigger.cancel();
            assert!(waiter.await.is_none());
            drop(held);
            assert_eq!(running(&slots), 0);
        });
    }

    #[test_case(LIMIT, false; "at_the_limit")]
    #[test_case(LIMIT + 1, true; "raised_limit")]
    fn a_raised_limit_admits_without_a_freed_slot(limit: usize, admitted: bool) {
        smol::block_on(async {
            let slots = ShellSlots::default();
            let _held = slots.acquire(LIMIT, pending(), |_| {}).await.unwrap();
            let mut next = Box::pin(slots.acquire(limit, pending(), |_| {}));
            assert_eq!(
                future::poll_once(&mut next).await.flatten().is_some(),
                admitted
            );
        });
    }

    #[test]
    fn a_free_slot_never_reports_a_wait() {
        smol::block_on(async {
            let slots = ShellSlots::default();
            let waited = Cell::new(false);
            let slot = slots.acquire(LIMIT, pending(), |_| waited.set(true)).await;
            assert!(slot.is_some());
            assert!(!waited.get());
        });
    }
}
