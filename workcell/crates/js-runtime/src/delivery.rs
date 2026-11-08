use crate::{CallId, Error};

const FULFILLED: &str = "fulfilled";
const REJECTED: &str = "rejected";

/// One settlement a run applied. `seq` counts from 0 in the order the run applied settlements,
/// which is the order a replay must apply them in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delivery {
    pub seq: u32,
    pub call: CallId,
    pub ok: bool,
}

/// How a replayed run departed from its recorded delivery order.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Divergence {
    #[error(
        "delivery {seq} {} call {}, but the host {} it",
        outcome(*recorded_ok),
        call.0,
        outcome(!recorded_ok)
    )]
    Outcome {
        seq: u32,
        call: CallId,
        recorded_ok: bool,
    },
    #[error("delivery {seq} settles call {}, which the script is not waiting on", call.0)]
    Unavailable { seq: u32, call: CallId },
}

const fn outcome(ok: bool) -> &'static str {
    if ok { FULFILLED } else { REJECTED }
}

type Held = (CallId, Result<String, String>);

/// The run's delivery log and, when replaying, the recorded order it follows. A live run is a
/// replay of an empty recording: every settlement is due as it arrives.
#[derive(Default)]
pub(crate) struct Deliveries {
    recorded: Vec<Delivery>,
    applied: Vec<Delivery>,
    held: Vec<Held>,
}

impl Deliveries {
    /// Follows `recorded`, in any order, whose seqs must run densely from 0.
    pub(crate) fn replay(mut recorded: Vec<Delivery>) -> Result<Self, Error> {
        recorded.sort_by_key(|delivery| delivery.seq);
        if let Some((index, delivery)) = recorded
            .iter()
            .enumerate()
            .find(|(index, delivery)| delivery.seq as usize != *index)
        {
            return Err(Error::InvalidRecording {
                index,
                seq: delivery.seq,
            });
        }
        Ok(Self {
            recorded,
            ..Self::default()
        })
    }

    pub(crate) fn applied(&self) -> &[Delivery] {
        &self.applied
    }

    fn next_recorded(&self) -> Option<&Delivery> {
        self.recorded.get(self.applied.len())
    }

    /// A settlement whose outcome contradicts the delivery the recording still holds for it.
    pub(crate) fn check_outcome(&self, call: CallId, ok: bool) -> Result<(), Divergence> {
        match self
            .recorded
            .get(self.applied.len()..)
            .unwrap_or_default()
            .iter()
            .find(|delivery| delivery.call == call)
        {
            Some(recorded) if recorded.ok != ok => Err(Divergence::Outcome {
                seq: recorded.seq,
                call,
                recorded_ok: recorded.ok,
            }),
            _ => Ok(()),
        }
    }

    pub(crate) fn is_due(&self, call: CallId) -> bool {
        match self.next_recorded() {
            Some(next) => next.call == call,
            None => self.held.is_empty(),
        }
    }

    pub(crate) fn hold(&mut self, call: CallId, outcome: Result<&str, &str>) {
        self.held
            .push((call, outcome.map(str::to_owned).map_err(str::to_owned)));
    }

    /// The held settlement the recording delivers next or, once it is exhausted, the earliest held.
    pub(crate) fn take_due(&mut self) -> Option<Held> {
        let index = match self.next_recorded() {
            Some(next) => self.held.iter().position(|(call, _)| *call == next.call)?,
            None if self.held.is_empty() => return None,
            None => 0,
        };
        Some(self.held.remove(index))
    }

    pub(crate) fn record(&mut self, call: CallId, ok: bool) {
        let seq = self.applied.len() as u32;
        self.applied.push(Delivery { seq, call, ok });
    }

    /// The recording's next delivery must settle a call that is held or that `waiting` holds,
    /// since nothing else can start a call before it.
    pub(crate) fn check_next(&self, waiting: impl Fn(CallId) -> bool) -> Result<(), Divergence> {
        match self.next_recorded() {
            Some(next)
                if !waiting(next.call) && !self.held.iter().any(|(call, _)| *call == next.call) =>
            {
                Err(Divergence::Unavailable {
                    seq: next.seq,
                    call: next.call,
                })
            }
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    fn delivery(seq: u32, call: u32) -> Delivery {
        Delivery {
            seq,
            call: CallId(call),
            ok: true,
        }
    }

    #[test_case(vec![delivery(1, 0), delivery(0, 1)] => true; "unordered_dense")]
    #[test_case(vec![delivery(0, 0), delivery(2, 1)] => false; "gap")]
    #[test_case(vec![delivery(0, 0), delivery(0, 1)] => false; "repeated_seq")]
    fn recordings_need_dense_seqs(recorded: Vec<Delivery>) -> bool {
        Deliveries::replay(recorded).is_ok()
    }

    #[test]
    fn early_settlements_wait_for_their_turn_then_unrecorded_ones_follow() {
        let mut deliveries =
            Deliveries::replay(vec![delivery(0, 1), delivery(1, 0)]).expect("dense recording");
        for call in [2, 0] {
            assert!(!deliveries.is_due(CallId(call)));
            deliveries.hold(CallId(call), Ok("null"));
        }
        assert!(deliveries.is_due(CallId(1)));
        deliveries.record(CallId(1), true);
        let mut order = Vec::new();
        while let Some((call, outcome)) = deliveries.take_due() {
            deliveries.record(call, outcome.is_ok());
            order.push(call.0);
        }
        assert_eq!(order, [0, 2]);
    }
}
