use caudra_storage::background::JobOwner;

use crate::TaskCard;

use super::{BackgroundTasks, deliverable, eligible, wakes_held};

#[derive(Debug, Default, PartialEq, Eq)]
pub struct SessionWork {
    pub running: bool,
    /// Admissions, drivers, stops and claims under way, and running shell commands.
    pub active: bool,
    /// Results that wait to be delivered.
    pub undelivered: bool,
    pub unavailable: bool,
}

/// What the main session's undelivered results wait on, for logs: the inputs of
/// [`BackgroundTasks::has_pending`] that [`SessionWork::undelivered`] leaves out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeliveryHold {
    pub open: bool,
    pub wakes_paused: bool,
    pub owner_closed: bool,
    pub transition: bool,
    pub failed: bool,
    /// Results a claim already holds.
    pub claimed: usize,
    /// Results nothing claimed.
    pub unclaimed: usize,
}

impl SessionWork {
    pub fn capture(background: Option<&BackgroundTasks>, foreground_tasks: usize) -> Self {
        let mut work = background.map(BackgroundTasks::work).unwrap_or_default();
        work.running |= foreground_tasks > 0;
        work
    }

    /// This work and `other`'s together.
    pub fn with(self, other: Self) -> Self {
        Self {
            running: self.running || other.running,
            active: self.active || other.active,
            undelivered: self.undelivered || other.undelivered,
            unavailable: self.unavailable || other.unavailable,
        }
    }

    pub fn pending(&self) -> bool {
        self.running || self.active || self.undelivered || self.unavailable
    }
}

impl BackgroundTasks {
    pub fn resident_status(&self, task_id: &str) -> Option<TaskCard> {
        self.lock()
            .records
            .values()
            .filter(|record| record.task_id == task_id)
            .max_by_key(|record| record.sequence)
            .map(TaskCard::from)
    }

    pub fn resident_invocation_status(
        &self,
        task_id: &str,
        invocation_id: &str,
    ) -> Option<TaskCard> {
        self.lock()
            .records
            .get(invocation_id)
            .filter(|record| record.task_id == task_id)
            .map(TaskCard::from)
    }

    /// Every invocation the runtime holds, as [`Self::resident_status`] reads it, oldest first.
    pub fn resident_cards(&self) -> Vec<TaskCard> {
        let state = self.lock();
        let mut records: Vec<_> = state.records.values().collect();
        records.sort_by_key(|record| record.sequence);
        records.into_iter().map(TaskCard::from).collect()
    }

    /// A held workspace transition is left out: it is its holder's admission
    /// lock, taken only once every job has joined, and the holder waits for
    /// the session to go idle before releasing it.
    pub fn work(&self) -> SessionWork {
        let state = self.lock();
        SessionWork {
            running: state.records.values().any(|record| record.active()),
            active: !state.admitting.is_empty()
                || state.restarting > 0
                || !state.drivers.is_empty()
                || state.pending_stops > 0
                || !state.claims.is_empty()
                || self.0.shells.pending(),
            undelivered: state.open
                && state.records.values().any(|record| {
                    eligible(record, state.generation)
                        && !wakes_held(&state, &record.owner)
                        && record.events.iter().any(|event| deliverable(record, event))
                }),
            unavailable: state.failure.is_some(),
        }
    }

    pub fn delivery_hold(&self) -> DeliveryHold {
        let state = self.lock();
        let (claimed, unclaimed) = state
            .records
            .values()
            .filter(|record| record.owner == JobOwner::Main && eligible(record, state.generation))
            .flat_map(|record| {
                record
                    .events
                    .iter()
                    .filter(move |event| deliverable(record, event))
            })
            .fold((0, 0), |(claimed, unclaimed), event| {
                if state.claims.contains_key(&event.event_id) {
                    (claimed + 1, unclaimed)
                } else {
                    (claimed, unclaimed + 1)
                }
            });
        DeliveryHold {
            open: state.open,
            wakes_paused: state.wakes_paused,
            owner_closed: state.closed_owners.contains(&JobOwner::Main),
            transition: state.transition.is_some(),
            failed: state.failure.is_some(),
            claimed,
            unclaimed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::SessionWork;
    use test_case::test_case;

    #[test_case(false, false, false, false, false; "idle")]
    #[test_case(true, false, false, false, true; "running")]
    #[test_case(false, true, false, false, true; "active")]
    #[test_case(false, false, true, false, true; "delivery")]
    #[test_case(false, false, false, true, true; "unavailable")]
    fn readiness_requires_settled_work(
        running: bool,
        active: bool,
        undelivered: bool,
        unavailable: bool,
        pending: bool,
    ) {
        assert_eq!(
            SessionWork {
                running,
                active,
                undelivered,
                unavailable
            }
            .pending(),
            pending
        );
    }
}
