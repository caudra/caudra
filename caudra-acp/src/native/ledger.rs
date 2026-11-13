//! A native client's side of the control RPC: the operations it asked for and has no answer
//! to yet.
//!
//! A dropped link answers nothing it carried, so every operation still waiting becomes one
//! whose outcome is unknown. A client that still waits on such an operation once it
//! reconnects asks the host how it ended, by its id. It never sends one again: a prompt, a
//! steer or shell input sent twice would run twice.
//!
//! The TUI's remote tabs ask nothing: each waiter hears the unknown outcome as the link drops,
//! and the tab that opens the session again reads what every operation did from the host's
//! snapshot.

use std::collections::{BTreeMap, BTreeSet};

use super::rpc::{
    OperationId, WireOperation, WireOperationStatus, WireOutcome, WireReply, WireRequest,
    WireResult,
};

/// How an operation the client asked for ended, as far as it can tell.
#[derive(Debug, PartialEq)]
pub enum Settled {
    Answered {
        op: OperationId,
        result: WireResult,
    },
    /// The host has no record of it. The client never learns whether it ran.
    Unknown {
        op: OperationId,
    },
}

#[derive(Default)]
pub struct OperationLedger {
    next: u64,
    waiting: BTreeSet<OperationId>,
    unknown: BTreeSet<OperationId>,
    /// Status checks in flight, by the operation each asks about.
    checks: BTreeMap<OperationId, OperationId>,
}

impl OperationLedger {
    /// Gives `operation` the next id, waiting for its answer.
    pub fn begin(&mut self, operation: WireOperation) -> WireRequest {
        let op = self.next_id();
        self.waiting.insert(op);
        WireRequest { op, operation }
    }

    fn next_id(&mut self) -> OperationId {
        self.next += 1;
        OperationId(self.next)
    }

    /// Takes `reply`, `None` for one the client no longer waits on.
    pub fn settle(&mut self, reply: WireReply) -> Option<Settled> {
        let WireReply { op, result } = reply;
        if let Some(checked) = self.checks.remove(&op) {
            let settled = match result {
                Ok(WireOutcome::Status {
                    status: WireOperationStatus::Settled { result },
                }) => Settled::Answered {
                    op: checked,
                    result: *result,
                },
                _ => Settled::Unknown { op: checked },
            };
            self.unknown.remove(&checked);
            return Some(settled);
        }
        self.waiting
            .remove(&op)
            .then_some(Settled::Answered { op, result })
    }

    /// The link dropped: every operation waiting has an unknown outcome now, and every check
    /// in flight is lost.
    pub fn dropped(&mut self) -> Vec<OperationId> {
        self.checks.clear();
        let lost: Vec<_> = std::mem::take(&mut self.waiting).into_iter().collect();
        self.unknown.extend(&lost);
        lost
    }

    /// What to send once a link is back: a status check for every operation whose outcome
    /// is unknown, and never the operation itself.
    pub fn reconnected(&mut self) -> Vec<WireRequest> {
        let unknown: Vec<_> = self.unknown.iter().copied().collect();
        unknown
            .into_iter()
            .map(|of| {
                let op = self.next_id();
                self.checks.insert(op, of);
                WireRequest {
                    op,
                    operation: WireOperation::Status { of },
                }
            })
            .collect()
    }

    /// The operations a dropped link left without an answer, which the client tells apart
    /// from those it never sent.
    pub fn unknown(&self) -> impl Iterator<Item = OperationId> + '_ {
        self.unknown.iter().copied()
    }
}
