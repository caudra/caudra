//! Commissions: one agent's structured request of another, with its
//! approval, deadline, chain position and outcome. Each commission runs on
//! one work item in the internal commission group, so claiming, leases and
//! attempts are the groups' own. Every transition changes the commission and
//! its item in one transaction and appends a mail event in it, and every
//! transition but the lease holder's checks the revision the caller saw.

use std::fmt;
use std::str::FromStr;

use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::groups::{
    self, COMMISSION_GROUP, Current, LEASE_MS, WorkOutcome, WorkState, Worker, apply_outcome,
    check_lease, lease_item, recover_expired, renew, work_name,
};
use super::{
    MessageAudience, MessageLog, MessageLogError, NewMessage, insert_message, json_list, sql_ms,
};
use crate::agents::agent_id;
use crate::chains::{ChainStamp, chain_stamp};
use crate::id::{AgentId, CommissionId};
use crate::mail_events::{self, NewMailEvent};
use crate::sessions::{SessionDatabase, SessionError, deserialize_json, from_i64};
use crate::workflow::{UnknownVariant, parse_column, text_enum};

/// Schema 58.
pub(crate) const TABLE: &str = r#"
CREATE TABLE commissions (
    commission_id   TEXT PRIMARY KEY,
    requester_id    TEXT NOT NULL,
    requester_route TEXT NOT NULL,
    assignee_id     TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    digest          BLOB NOT NULL CHECK (length(digest) = 32),
    state           TEXT NOT NULL CHECK (state IN ('requested', 'accepted', 'in_progress',
        'completed', 'failed', 'declined', 'cancelled')),
    approval        TEXT NOT NULL CHECK (approval IN ('none', 'pending', 'approved', 'rejected')),
    deadline_ms     INTEGER,
    chain_id        TEXT,
    hop             INTEGER CHECK (hop >= 0),
    result          TEXT,
    evidence        TEXT NOT NULL,
    reason          TEXT,
    progress        TEXT,
    revision        INTEGER NOT NULL CHECK (revision >= 1),
    mail_row        INTEGER,
    work_id         INTEGER REFERENCES group_work(id) ON DELETE SET NULL,
    created_ms      INTEGER NOT NULL,
    updated_ms      INTEGER NOT NULL,
    UNIQUE (requester_id, idempotency_key),
    CHECK ((chain_id IS NULL) = (hop IS NULL))
) STRICT, WITHOUT ROWID;
CREATE INDEX commissions_assignee ON commissions(assignee_id, state);
CREATE INDEX commissions_work ON commissions(work_id) WHERE work_id IS NOT NULL;
CREATE INDEX commissions_deadline ON commissions(deadline_ms) WHERE deadline_ms IS NOT NULL
    AND state IN ('requested', 'accepted', 'in_progress');
CREATE INDEX commissions_updated ON commissions(updated_ms);
"#;

pub const MAX_KEY_BYTES: usize = 128;
pub const MAX_ROUTE_BYTES: usize = 512;
pub const MAX_RESULT_BYTES: usize = 4 * 1024;
pub const MAX_EVIDENCE_REFS: usize = 16;
pub const MAX_EVIDENCE_REF_BYTES: usize = 1024;
pub const MAX_REASON_BYTES: usize = 1024;
pub const MAX_PROGRESS_BYTES: usize = 1024;
/// Commissions not yet finished, across every agent.
pub const MAX_OPEN_COMMISSIONS: usize = 1_000;
pub const MAX_OPEN_PER_ASSIGNEE: usize = 100;
/// Finished commissions kept, and for how long.
pub const MAX_FINISHED_COMMISSIONS: usize = 10_000;
pub const COMMISSION_RETENTION_MS: u64 = 30 * 24 * 60 * 60 * 1000;
/// Commissions one [`Commissions::expire`] call fails, oldest deadline first.
pub const MAX_EXPIRED_PER_SWEEP: usize = 256;
/// The mail event every commission change appends.
pub const COMMISSION_EVENT: &str = "commission";
/// Why a commission past its deadline failed.
pub const DEADLINE_EXCEEDED: &str = "deadline_exceeded";

const AWAITING_ACCEPTANCE: &str = "Awaiting acceptance";
const ATTEMPT_CANCELLED: &str = "cancelled";
const OPEN_STATES: &str = "('requested', 'accepted', 'in_progress')";
const COMMISSION_COLUMNS: &str = "c.commission_id, c.requester_id, c.requester_route, \
     c.assignee_id, c.idempotency_key, c.state, c.approval, c.deadline_ms, c.chain_id, c.hop, \
     c.result, c.evidence, c.reason, c.progress, c.revision, c.mail_row, w.name, c.created_ms, \
     c.updated_ms";
const COMMISSION_FROM: &str = "FROM commissions c LEFT JOIN group_work w ON w.id = c.work_id";
const STATE_FIELD: &str = "commissions.state";
const APPROVAL_FIELD: &str = "commissions.approval";
const EVIDENCE_FIELD: &str = "commissions.evidence";
const TIME_FIELD: &str = "commission time";
const ID_FIELD: &str = "commissions.commission_id";
const NOT_DIRECT: &str = "a commission request is a direct message";
const EMPTY_KEY: &str = "idempotency key is empty";
const LONG_KEY: &str = "idempotency key is too long";
const LONG_ROUTE: &str = "requester route is too long";
const LONG_RESULT: &str = "result is too long";
const TOO_MUCH_EVIDENCE: &str = "evidence holds at most 16 references";
const LONG_EVIDENCE: &str = "an evidence reference is too long";
const LONG_REASON: &str = "reason is too long";
const LONG_PROGRESS: &str = "progress note is too long";
const HOLDER_QUERY: &str = "SELECT c.commission_id, w.owner_route FROM commissions c
     JOIN group_work w ON w.id = c.work_id WHERE w.state = 'leased'";

// `requested` until the assignee accepts or declines it; `accepted` while its
// item waits to be claimed; `in_progress` while the assignee holds the lease.
text_enum! {
    CommissionState as "commission state" {
        Requested = "requested",
        Accepted = "accepted",
        InProgress = "in_progress",
        Completed = "completed",
        Failed = "failed",
        Declined = "declined",
        Cancelled = "cancelled",
    }
}

impl CommissionState {
    pub fn is_finished(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Declined | Self::Cancelled
        )
    }
}

// Whether the owner must approve the request before the assignee may accept
// it. Approval is never acceptance.
text_enum! {
    Approval as "commission approval" {
        None = "none",
        Pending = "pending",
        Approved = "approved",
        Rejected = "rejected",
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CommissionError {
    #[error(transparent)]
    Log(#[from] MessageLogError),
    #[error("invalid commission: {0}")]
    Invalid(&'static str),
    #[error("no commission {0}")]
    Unknown(CommissionId),
    #[error("commission revision {current} is current, not {expected}")]
    RevisionConflict { expected: u32, current: u32 },
    #[error("commission is {state}, so it cannot be {action}")]
    WrongState {
        state: CommissionState,
        action: &'static str,
    },
    #[error("only the assignee may do this")]
    NotAssignee,
    #[error("the owner has not approved this commission yet")]
    ApprovalPending,
    #[error("the idempotency key was used for another request")]
    IdempotencyMismatch,
    #[error("{maximum} commissions are open already")]
    TooManyOpen { maximum: usize },
}

impl From<rusqlite::Error> for CommissionError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Log(error.into())
    }
}

impl From<SessionError> for CommissionError {
    fn from(error: SessionError) -> Self {
        Self::Log(error.into())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Commission {
    pub id: CommissionId,
    pub requester: AgentId,
    /// The route the request came from, which outcomes are mailed back to.
    pub requester_route: String,
    pub assignee: AgentId,
    pub key: String,
    pub state: CommissionState,
    pub approval: Approval,
    pub deadline_ms: Option<u64>,
    pub chain: Option<ChainStamp>,
    pub result: Option<String>,
    pub evidence: Vec<String>,
    pub reason: Option<String>,
    /// The assignee's latest progress note, recorded and never mailed.
    pub progress: Option<String>,
    pub revision: u32,
    /// The hub queue row of the request mail.
    pub mail_row: Option<i64>,
    /// The work item the commission runs on, until message retention drops it.
    pub work: Option<String>,
    pub created_ms: u64,
    pub updated_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCommission {
    pub requester: AgentId,
    pub requester_route: String,
    pub assignee: AgentId,
    pub key: String,
    /// The request as history records it, a direct message to the assignee.
    pub request: NewMessage,
    pub deadline_ms: Option<u64>,
    pub needs_approval: bool,
    pub chain: Option<ChainStamp>,
    pub mail_row: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Requested {
    Created(Commission),
    /// The requester sent the same request under the same key before.
    Replayed(Commission),
}

/// A commission the assignee claimed, and the token its lease needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claimed {
    pub commission: Commission,
    pub token: String,
    pub lease_until_ms: u64,
}

/// The commissions of a [`MessageLog`]'s database, whose writer they share.
/// Synchronous operations; callers must keep database work off async executors.
pub struct Commissions<'a> {
    database: &'a mut SessionDatabase,
}

impl MessageLog {
    pub fn commissions(&mut self) -> Commissions<'_> {
        Commissions {
            database: &mut self.database,
        }
    }
}

impl Commissions<'_> {
    pub fn commission(&self, id: &CommissionId) -> Result<Option<Commission>, CommissionError> {
        Ok(commission_on(self.database.connection(), id)?)
    }

    /// Up to `limit` commissions `agent` requested or is assigned, most
    /// recently changed first.
    pub fn of_agent(
        &self,
        agent: &AgentId,
        limit: usize,
    ) -> Result<Vec<Commission>, CommissionError> {
        let mut statement = self.database.connection().prepare(&format!(
            "SELECT {COMMISSION_COLUMNS} {COMMISSION_FROM}
             WHERE c.requester_id = ?1 OR c.assignee_id = ?1
             ORDER BY c.updated_ms DESC, c.commission_id DESC LIMIT ?2"
        ))?;
        let rows = statement.query_map(
            params![agent.to_string(), i64::try_from(limit).unwrap_or(i64::MAX)],
            |row| Ok(commission_row(row)),
        )?;
        let mut commissions = Vec::new();
        for row in rows {
            commissions.push(row??);
        }
        Ok(commissions)
    }

    /// The earliest deadline of an unfinished commission.
    pub fn next_deadline(&self) -> Result<Option<u64>, CommissionError> {
        let earliest: Option<i64> = self.database.connection().query_row(
            &format!(
                "SELECT min(deadline_ms) FROM commissions
                 WHERE deadline_ms IS NOT NULL AND state IN {OPEN_STATES}"
            ),
            [],
            |row| row.get(0),
        )?;
        Ok(earliest.map(|ms| from_i64(ms, TIME_FIELD)).transpose()?)
    }

    /// The route whose lease on `id` is live, if one is.
    pub fn holder(&self, id: &CommissionId) -> Result<Option<String>, CommissionError> {
        Ok(self
            .database
            .connection()
            .query_row(
                &format!("{HOLDER_QUERY} AND c.commission_id = ?1"),
                [id.to_string()],
                |row| row.get::<_, Option<String>>(1),
            )
            .optional()?
            .flatten())
    }

    /// The commissions whose deadline passed by `now_ms` while a lease on
    /// them was live, with the routes holding them.
    pub fn overdue_holders(
        &self,
        now_ms: u64,
    ) -> Result<Vec<(CommissionId, String)>, CommissionError> {
        let mut statement = self.database.connection().prepare(&format!(
            "{HOLDER_QUERY} AND c.deadline_ms IS NOT NULL AND c.deadline_ms <= ?1
                 AND c.state IN {OPEN_STATES}"
        ))?;
        let rows = statement.query_map([sql_ms(now_ms)?], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })?;
        let mut holders = Vec::new();
        for row in rows {
            if let (id, Some(route)) = row? {
                holders.push((parse_id(&id)?, route));
            }
        }
        Ok(holders)
    }

    /// Records a request with its paused work item. The same key with the
    /// same request answers the first commission; another request refuses.
    pub fn request(
        &mut self,
        new: &NewCommission,
        now_ms: u64,
    ) -> Result<Requested, CommissionError> {
        validate_request(new)?;
        let digest = request_digest(new);
        let now = sql_ms(now_ms)?;
        let transaction = self.immediate()?;
        let earlier = transaction
            .query_row(
                "SELECT commission_id, digest FROM commissions
                 WHERE requester_id = ?1 AND idempotency_key = ?2",
                params![new.requester.to_string(), new.key],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?)),
            )
            .optional()?;
        if let Some((id, stored)) = earlier {
            if stored != digest {
                return Err(CommissionError::IdempotencyMismatch);
            }
            let id = parse_id(&id)?;
            let commission =
                commission_on(&transaction, &id)?.ok_or(CommissionError::Unknown(id))?;
            return Ok(Requested::Replayed(commission));
        }
        check_open(&transaction, &new.assignee)?;
        let (seq, _) = insert_message(&transaction, &new.request)?;
        let group: i64 = transaction.query_row(
            "SELECT id FROM work_groups WHERE name = ?1 AND internal = 1",
            [COMMISSION_GROUP],
            |row| row.get(0),
        )?;
        let name = work_name(&transaction, group, seq)?;
        let work: i64 = transaction.query_row(
            "INSERT INTO group_work (group_id, seq, name, state, attempts, available_ms, reason,
                created_ms, updated_ms, chain_id, hop)
             VALUES (?1, ?2, ?3, 'paused', 0, ?4, ?5, ?4, ?4, ?6, ?7) RETURNING id",
            params![
                group,
                seq,
                name,
                now,
                AWAITING_ACCEPTANCE,
                new.chain.as_ref().map(|chain| chain.chain_id.as_str()),
                new.chain.as_ref().map(|chain| chain.hop),
            ],
            |row| row.get(0),
        )?;
        let id = CommissionId::generate();
        let approval = if new.needs_approval {
            Approval::Pending
        } else {
            Approval::None
        };
        transaction.execute(
            "INSERT INTO commissions (commission_id, requester_id, requester_route, assignee_id,
                idempotency_key, digest, state, approval, deadline_ms, chain_id, hop, evidence,
                revision, mail_row, work_id, created_ms, updated_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'requested', ?7, ?8, ?9, ?10, '[]', 1, ?11, ?12,
                ?13, ?13)",
            params![
                id.to_string(),
                new.requester.to_string(),
                new.requester_route,
                new.assignee.to_string(),
                new.key,
                digest,
                approval.as_str(),
                new.deadline_ms.map(sql_ms).transpose()?,
                new.chain.as_ref().map(|chain| chain.chain_id.as_str()),
                new.chain.as_ref().map(|chain| chain.hop),
                new.mail_row,
                work,
                now,
            ],
        )?;
        let commission = commission_on(&transaction, &id)?.ok_or(CommissionError::Unknown(id))?;
        record_event(&transaction, &commission)?;
        transaction.commit()?;
        Ok(Requested::Created(commission))
    }

    /// The owner's approval of a request that needs it.
    pub fn approve(
        &mut self,
        id: &CommissionId,
        expected: u32,
        now_ms: u64,
    ) -> Result<Commission, CommissionError> {
        self.transition(id, Some(expected), now_ms, |_, commission, _| {
            pending_approval(commission, "approved")?;
            commission.approval = Approval::Approved;
            Ok(())
        })
    }

    /// The owner's refusal of a request that needs approval, which declines it.
    pub fn reject(
        &mut self,
        id: &CommissionId,
        expected: u32,
        reason: &str,
        now_ms: u64,
    ) -> Result<Commission, CommissionError> {
        bounded(reason, MAX_REASON_BYTES, LONG_REASON)?;
        self.transition(
            id,
            Some(expected),
            now_ms,
            |transaction, commission, now| {
                pending_approval(commission, "rejected")?;
                cancel_item(transaction, commission, reason, now)?;
                commission.approval = Approval::Rejected;
                commission.state = CommissionState::Declined;
                commission.reason = Some(reason.to_owned());
                Ok(())
            },
        )
    }

    /// The assignee takes the request on, which queues its item for it.
    pub fn accept(
        &mut self,
        id: &CommissionId,
        assignee: &AgentId,
        expected: u32,
        now_ms: u64,
    ) -> Result<Commission, CommissionError> {
        self.transition(
            id,
            Some(expected),
            now_ms,
            |transaction, commission, now| {
                assigned(commission, assignee)?;
                require(commission, &[CommissionState::Requested], "accepted")?;
                match commission.approval {
                    Approval::None | Approval::Approved => {}
                    Approval::Pending | Approval::Rejected => {
                        return Err(CommissionError::ApprovalPending);
                    }
                }
                if let Some(work) = &commission.work {
                    transaction.execute(
                        "UPDATE group_work SET state = 'pending', reason = NULL, available_ms = ?2,
                        updated_ms = ?2
                     WHERE name = ?1 AND state = 'paused'",
                        params![work, now],
                    )?;
                }
                commission.state = CommissionState::Accepted;
                Ok(())
            },
        )
    }

    pub fn decline(
        &mut self,
        id: &CommissionId,
        assignee: &AgentId,
        expected: u32,
        reason: &str,
        now_ms: u64,
    ) -> Result<Commission, CommissionError> {
        bounded(reason, MAX_REASON_BYTES, LONG_REASON)?;
        self.transition(
            id,
            Some(expected),
            now_ms,
            |transaction, commission, now| {
                assigned(commission, assignee)?;
                require(
                    commission,
                    &[CommissionState::Requested, CommissionState::Accepted],
                    "declined",
                )?;
                cancel_item(transaction, commission, reason, now)?;
                commission.state = CommissionState::Declined;
                commission.reason = Some(reason.to_owned());
                Ok(())
            },
        )
    }

    /// Leases the commission's item to its assignee. Leases that lapsed
    /// anywhere are settled first, so a lapsed claim can be claimed again.
    pub fn claim(
        &mut self,
        id: &CommissionId,
        assignee: &AgentId,
        worker: &Worker,
        expected: u32,
        now_ms: u64,
    ) -> Result<Claimed, CommissionError> {
        let mut token = None;
        let commission =
            self.transition(id, Some(expected), now_ms, |transaction, commission, _| {
                assigned(commission, assignee)?;
                require(commission, &[CommissionState::Accepted], "claimed")?;
                let current = item(transaction, commission)?;
                if current.state != WorkState::Pending {
                    return Err(CommissionError::WrongState {
                        state: commission.state,
                        action: "claimed",
                    });
                }
                token = Some(lease_item(transaction, current.id, worker, now_ms)?);
                commission.state = CommissionState::InProgress;
                commission.progress = None;
                Ok(())
            })?;
        Ok(Claimed {
            commission,
            token: token.unwrap_or_default(),
            lease_until_ms: now_ms + LEASE_MS,
        })
    }

    /// Extends the assignee's lease, answering its new end.
    pub fn renew(
        &mut self,
        id: &CommissionId,
        token: &str,
        now_ms: u64,
    ) -> Result<u64, CommissionError> {
        let transaction = self.immediate()?;
        let commission = commission_on(&transaction, id)?.ok_or(CommissionError::Unknown(*id))?;
        require(&commission, &[CommissionState::InProgress], "renewed")?;
        let current = item(&transaction, &commission)?;
        let lease_until = renew(&transaction, &current, work(&commission)?, token, now_ms)?;
        transaction.commit()?;
        Ok(lease_until)
    }

    /// Records the assignee's progress under its live lease.
    pub fn progress(
        &mut self,
        id: &CommissionId,
        token: &str,
        note: &str,
        now_ms: u64,
    ) -> Result<Commission, CommissionError> {
        bounded(note, MAX_PROGRESS_BYTES, LONG_PROGRESS)?;
        self.transition(id, None, now_ms, |transaction, commission, now| {
            held(transaction, commission, token, now, "reported on")?;
            commission.progress = Some(note.to_owned());
            Ok(())
        })
    }

    pub fn complete(
        &mut self,
        id: &CommissionId,
        token: &str,
        result: &str,
        evidence: &[String],
        now_ms: u64,
    ) -> Result<Commission, CommissionError> {
        bounded(result, MAX_RESULT_BYTES, LONG_RESULT)?;
        if evidence.len() > MAX_EVIDENCE_REFS {
            return Err(CommissionError::Invalid(TOO_MUCH_EVIDENCE));
        }
        for reference in evidence {
            bounded(reference, MAX_EVIDENCE_REF_BYTES, LONG_EVIDENCE)?;
        }
        self.transition(id, None, now_ms, |transaction, commission, now| {
            let current = held(transaction, commission, token, now, "completed")?;
            apply_outcome(transaction, &current, &WorkOutcome::Completed(None), now)?;
            commission.state = CommissionState::Completed;
            commission.result = Some(result.to_owned());
            commission.evidence = evidence.to_vec();
            Ok(())
        })
    }

    pub fn fail(
        &mut self,
        id: &CommissionId,
        token: &str,
        reason: &str,
        now_ms: u64,
    ) -> Result<Commission, CommissionError> {
        bounded(reason, MAX_REASON_BYTES, LONG_REASON)?;
        self.transition(id, None, now_ms, |transaction, commission, now| {
            let current = held(transaction, commission, token, now, "failed")?;
            apply_outcome(
                transaction,
                &current,
                &WorkOutcome::Failed(reason.to_owned()),
                now,
            )?;
            commission.state = CommissionState::Failed;
            commission.reason = Some(reason.to_owned());
            Ok(())
        })
    }

    /// Stops an unfinished commission at once: its lease token is void from
    /// this transaction on.
    pub fn cancel(
        &mut self,
        id: &CommissionId,
        expected: u32,
        reason: &str,
        now_ms: u64,
    ) -> Result<Commission, CommissionError> {
        bounded(reason, MAX_REASON_BYTES, LONG_REASON)?;
        self.transition(
            id,
            Some(expected),
            now_ms,
            |transaction, commission, now| {
                if commission.state.is_finished() {
                    return Err(CommissionError::WrongState {
                        state: commission.state,
                        action: "cancelled",
                    });
                }
                cancel_item(transaction, commission, reason, now)?;
                commission.state = CommissionState::Cancelled;
                commission.reason = Some(reason.to_owned());
                Ok(())
            },
        )
    }

    /// Fails unfinished commissions whose deadline passed by `now_ms`, up
    /// to [`MAX_EXPIRED_PER_SWEEP`], answering them.
    pub fn expire(&mut self, now_ms: u64) -> Result<Vec<Commission>, CommissionError> {
        let now = sql_ms(now_ms)?;
        let transaction = self.immediate()?;
        let overdue = {
            let mut statement = transaction.prepare(&format!(
                "SELECT commission_id FROM commissions
                 WHERE deadline_ms IS NOT NULL AND deadline_ms <= ?1 AND state IN {OPEN_STATES}
                 ORDER BY deadline_ms LIMIT ?2"
            ))?;
            let ids = statement.query_map(
                params![
                    now,
                    i64::try_from(MAX_EXPIRED_PER_SWEEP).unwrap_or(i64::MAX)
                ],
                |row| row.get::<_, String>(0),
            )?;
            ids.collect::<Result<Vec<_>, _>>()?
        };
        let mut expired = Vec::with_capacity(overdue.len());
        for id in overdue {
            let id = parse_id(&id)?;
            let mut commission =
                commission_on(&transaction, &id)?.ok_or(CommissionError::Unknown(id))?;
            fail_item(&transaction, &commission, DEADLINE_EXCEEDED, now)?;
            commission.state = CommissionState::Failed;
            commission.reason = Some(DEADLINE_EXCEEDED.to_owned());
            store(&transaction, &mut commission, now_ms)?;
            expired.push(commission);
        }
        transaction.commit()?;
        Ok(expired)
    }

    /// Drops finished commissions past retention or the cap.
    pub fn prune(&mut self, now_ms: u64) -> Result<usize, CommissionError> {
        let transaction = self.immediate()?;
        let finished = "state NOT IN ('requested', 'accepted', 'in_progress')";
        let mut removed = transaction.execute(
            &format!("DELETE FROM commissions WHERE {finished} AND updated_ms < ?1"),
            [sql_ms(now_ms.saturating_sub(COMMISSION_RETENTION_MS))?],
        )?;
        removed += transaction.execute(
            &format!(
                "DELETE FROM commissions WHERE {finished} AND updated_ms <= (
                     SELECT updated_ms FROM commissions WHERE {finished}
                     ORDER BY updated_ms DESC LIMIT 1 OFFSET ?1)"
            ),
            [i64::try_from(MAX_FINISHED_COMMISSIONS).unwrap_or(i64::MAX)],
        )?;
        transaction.commit()?;
        Ok(removed)
    }

    /// Loads `id`, lets `change` move it and its item, then stores it under
    /// the next revision with its event, all in one transaction. With an
    /// `expected` revision, it checks that first and then settles lapsed
    /// leases; a sweep that moved the commission since the caller looked
    /// does not count as a conflict, since the caller saw it as it stood
    /// until then. Without one, the caller's lease token is the fence, and
    /// a lapsed lease is refused as it stands, swept or not.
    fn transition(
        &mut self,
        id: &CommissionId,
        expected: Option<u32>,
        now_ms: u64,
        change: impl FnOnce(&Transaction<'_>, &mut Commission, i64) -> Result<(), CommissionError>,
    ) -> Result<Commission, CommissionError> {
        let now = sql_ms(now_ms)?;
        let transaction = self.immediate()?;
        let mut commission =
            commission_on(&transaction, id)?.ok_or(CommissionError::Unknown(*id))?;
        if let Some(expected) = expected {
            if expected != commission.revision {
                return Err(CommissionError::RevisionConflict {
                    expected,
                    current: commission.revision,
                });
            }
            recover_expired(&transaction, now)?;
            commission = commission_on(&transaction, id)?.ok_or(CommissionError::Unknown(*id))?;
        }
        change(&transaction, &mut commission, now)?;
        store(&transaction, &mut commission, now_ms)?;
        transaction.commit()?;
        Ok(commission)
    }

    fn immediate(&mut self) -> Result<Transaction<'_>, CommissionError> {
        Ok(self
            .database
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?)
    }
}

/// Moves commissions after their items once a sweep settled lapsed leases:
/// a claim whose lease lapsed waits to be claimed again, and one out of
/// attempts fails with its item's reason.
pub(super) fn follow_items(connection: &Connection, now: i64) -> Result<(), MessageLogError> {
    let mut followed = Vec::new();
    for update in [
        "UPDATE commissions SET state = 'accepted', revision = revision + 1, updated_ms = ?1
         WHERE state = 'in_progress'
             AND work_id IN (SELECT id FROM group_work WHERE state = 'pending')
         RETURNING commission_id",
        "UPDATE commissions SET state = 'failed', revision = revision + 1, updated_ms = ?1,
             reason = (SELECT reason FROM group_work w WHERE w.id = commissions.work_id)
         WHERE state IN ('accepted', 'in_progress')
             AND work_id IN (SELECT id FROM group_work WHERE state = 'failed')
         RETURNING commission_id",
    ] {
        let mut statement = connection.prepare_cached(update)?;
        let ids = statement.query_map([now], |row| row.get::<_, String>(0))?;
        followed.extend(ids.collect::<Result<Vec<_>, _>>()?);
    }
    for id in followed {
        if let Some(commission) = commission_on(connection, &parse_id(&id)?)? {
            record_event(connection, &commission)?;
        }
    }
    Ok(())
}

fn validate_request(new: &NewCommission) -> Result<(), CommissionError> {
    if new.request.audience != MessageAudience::Direct {
        return Err(CommissionError::Invalid(NOT_DIRECT));
    }
    if new.key.is_empty() {
        return Err(CommissionError::Invalid(EMPTY_KEY));
    }
    bounded(&new.key, MAX_KEY_BYTES, LONG_KEY)?;
    bounded(&new.requester_route, MAX_ROUTE_BYTES, LONG_ROUTE)
}

fn bounded(value: &str, maximum: usize, refusal: &'static str) -> Result<(), CommissionError> {
    if value.len() > maximum {
        return Err(CommissionError::Invalid(refusal));
    }
    Ok(())
}

/// What makes two requests under one key the same request.
fn request_digest(new: &NewCommission) -> Vec<u8> {
    let mut hasher = Sha256::new();
    for field in [
        new.assignee.to_string().as_bytes(),
        new.request.text.as_bytes(),
    ] {
        hasher.update((field.len() as u64).to_be_bytes());
        hasher.update(field);
    }
    hasher.update(new.deadline_ms.map_or([0; 9], |deadline| {
        let mut bytes = [1; 9];
        bytes[1..].copy_from_slice(&deadline.to_be_bytes());
        bytes
    }));
    hasher.update([u8::from(new.needs_approval)]);
    hasher.finalize().to_vec()
}

fn check_open(connection: &Connection, assignee: &AgentId) -> Result<(), CommissionError> {
    let (total, assigned): (i64, i64) = connection.query_row(
        &format!(
            "SELECT (SELECT count(*) FROM commissions WHERE state IN {OPEN_STATES}),
                    (SELECT count(*) FROM commissions WHERE state IN {OPEN_STATES}
                         AND assignee_id = ?1)"
        ),
        [assignee.to_string()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    for (count, maximum) in [
        (total, MAX_OPEN_COMMISSIONS),
        (assigned, MAX_OPEN_PER_ASSIGNEE),
    ] {
        if usize::try_from(count).unwrap_or(usize::MAX) >= maximum {
            return Err(CommissionError::TooManyOpen { maximum });
        }
    }
    Ok(())
}

fn assigned(commission: &Commission, caller: &AgentId) -> Result<(), CommissionError> {
    if commission.assignee != *caller {
        return Err(CommissionError::NotAssignee);
    }
    Ok(())
}

fn require(
    commission: &Commission,
    states: &[CommissionState],
    action: &'static str,
) -> Result<(), CommissionError> {
    if !states.contains(&commission.state) {
        return Err(CommissionError::WrongState {
            state: commission.state,
            action,
        });
    }
    Ok(())
}

fn pending_approval(commission: &Commission, action: &'static str) -> Result<(), CommissionError> {
    require(commission, &[CommissionState::Requested], action)?;
    if commission.approval != Approval::Pending {
        return Err(CommissionError::WrongState {
            state: commission.state,
            action,
        });
    }
    Ok(())
}

fn work(commission: &Commission) -> Result<&str, CommissionError> {
    commission
        .work
        .as_deref()
        .ok_or(CommissionError::WrongState {
            state: commission.state,
            action: "worked on",
        })
}

fn item(connection: &Connection, commission: &Commission) -> Result<Current, CommissionError> {
    Ok(groups::current(connection, work(commission)?)?)
}

/// The item of an in-progress commission whose lease `token` still holds.
fn held(
    connection: &Connection,
    commission: &Commission,
    token: &str,
    now: i64,
    action: &'static str,
) -> Result<Current, CommissionError> {
    require(commission, &[CommissionState::InProgress], action)?;
    let current = item(connection, commission)?;
    check_lease(&current, work(commission)?, token, now)?;
    Ok(current)
}

/// Cancels the commission's unfinished item, voiding its token at once.
fn cancel_item(
    connection: &Connection,
    commission: &Commission,
    reason: &str,
    now: i64,
) -> Result<(), CommissionError> {
    end_item(connection, commission, "cancelled", reason, now)
}

fn fail_item(
    connection: &Connection,
    commission: &Commission,
    reason: &str,
    now: i64,
) -> Result<(), CommissionError> {
    end_item(connection, commission, "failed", reason, now)
}

fn end_item(
    connection: &Connection,
    commission: &Commission,
    state: &str,
    reason: &str,
    now: i64,
) -> Result<(), CommissionError> {
    let Some(work) = &commission.work else {
        return Ok(());
    };
    let ended = connection.execute(
        "UPDATE group_work SET state = ?2, owner_route = NULL, token = NULL,
            lease_until_ms = NULL, reason = ?3, updated_ms = ?4
         WHERE name = ?1 AND state NOT IN ('completed', 'failed', 'cancelled')",
        params![work, state, reason, now],
    )?;
    if ended > 0 {
        connection.execute(
            "UPDATE work_attempts SET ended_ms = ?2, outcome = ?3, detail = ?4
             WHERE work_id = (SELECT id FROM group_work WHERE name = ?1) AND ended_ms IS NULL",
            params![work, now, ATTEMPT_CANCELLED, reason],
        )?;
    }
    Ok(())
}

/// Writes `commission` back under the next revision and appends its event.
fn store(
    connection: &Connection,
    commission: &mut Commission,
    now_ms: u64,
) -> Result<(), CommissionError> {
    commission.revision += 1;
    commission.updated_ms = now_ms;
    connection.execute(
        "UPDATE commissions SET state = ?2, approval = ?3, result = ?4, evidence = ?5,
            reason = ?6, progress = ?7, revision = ?8, updated_ms = ?9
         WHERE commission_id = ?1",
        params![
            commission.id.to_string(),
            commission.state.as_str(),
            commission.approval.as_str(),
            commission.result,
            json_list(&commission.evidence, EVIDENCE_FIELD)?,
            commission.reason,
            commission.progress,
            commission.revision,
            sql_ms(now_ms)?,
        ],
    )?;
    Ok(record_event(connection, commission)?)
}

fn record_event(connection: &Connection, commission: &Commission) -> Result<(), MessageLogError> {
    mail_events::append(
        connection,
        &NewMailEvent {
            kind: COMMISSION_EVENT.to_owned(),
            topic: None,
            agent: Some(commission.assignee),
            commission: Some(commission.id),
            chain_id: commission
                .chain
                .as_ref()
                .map(|chain| chain.chain_id.clone()),
            body: serde_json::to_string(commission)
                .map_err(|_| MessageLogError::Invalid(COMMISSION_EVENT))?,
            created_ms: commission.updated_ms,
        },
    )?;
    Ok(())
}

fn commission_on(
    connection: &Connection,
    id: &CommissionId,
) -> Result<Option<Commission>, SessionError> {
    connection
        .query_row(
            &format!("SELECT {COMMISSION_COLUMNS} {COMMISSION_FROM} WHERE c.commission_id = ?1"),
            [id.to_string()],
            |row| Ok(commission_row(row)),
        )
        .optional()?
        .transpose()
}

fn parse_id(id: &str) -> Result<CommissionId, SessionError> {
    id.parse()
        .map_err(|error| SessionError::CorruptDatabaseValue {
            field: ID_FIELD,
            reason: format!("{error}"),
        })
}

fn commission_row(row: &Row<'_>) -> Result<Commission, SessionError> {
    let time = |column| from_i64(row.get(column)?, TIME_FIELD);
    Ok(Commission {
        id: parse_id(&row.get::<_, String>(0)?)?,
        requester: agent_id(row, 1)?,
        requester_route: row.get(2)?,
        assignee: agent_id(row, 3)?,
        key: row.get(4)?,
        state: parse_column(row, 5, STATE_FIELD)?,
        approval: parse_column(row, 6, APPROVAL_FIELD)?,
        deadline_ms: row
            .get::<_, Option<i64>>(7)?
            .map(|ms| from_i64(ms, TIME_FIELD))
            .transpose()?,
        chain: chain_stamp(row, 8)?,
        result: row.get(10)?,
        evidence: deserialize_json(&row.get::<_, String>(11)?, EVIDENCE_FIELD)?,
        reason: row.get(12)?,
        progress: row.get(13)?,
        revision: row.get(14)?,
        mail_row: row.get(15)?,
        work: row.get(16)?,
        created_ms: time(17)?,
        updated_ms: time(18)?,
    })
}

#[cfg(test)]
mod tests {
    use tempfile::{TempDir, tempdir};
    use test_case::test_case;

    use super::{
        COMMISSION_EVENT, CommissionError, CommissionState, Commissions, NewCommission, Requested,
    };
    use crate::StateDir;
    use crate::id::{AgentId, CommissionId};
    use crate::mail_events::MailEvents;
    use crate::messages::{
        Commission, LEASE_MS, MessageAudience, MessageLog, MessageLogError, MessageSender,
        NewMessage, Retention, WorkRefusal, Worker,
    };

    const NOW_MS: u64 = 1_800_000_000_000;
    const LAPSED_MS: u64 = NOW_MS + LEASE_MS + 1;
    const KEY: &str = "review-42";
    const ROUTE: &str = "hub:requester:1";
    const TEXT: &str = "Review the change";
    const OTHER_TEXT: &str = "Deploy the change";
    const RESULT: &str = "Approved with one nit";
    const REASON: &str = "Out of scope";
    const NOTE: &str = "Halfway";
    const WORKER: &str = "worker-session";
    const OTHER_WORKER: &str = "other-worker-session";
    const UNHELD_TOKEN: &str = "never-issued";
    const RETENTION_DAYS: u64 = 30;
    const MAX_MESSAGES: u64 = 1_000;

    #[derive(Debug, Clone, Copy)]
    enum Stage {
        Requested,
        AwaitingApproval,
        Accepted,
        InProgress,
        Completed,
        Cancelled,
    }

    #[derive(Debug, Clone, Copy)]
    enum Action {
        Approve,
        Reject,
        Accept,
        Decline,
        Claim,
        Progress,
        Complete,
        Fail,
        Cancel,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Refusal {
        WrongState,
        ApprovalPending,
        RevisionConflict,
        NotAssignee,
    }

    struct Fixture {
        _temp: TempDir,
        state: StateDir,
        log: MessageLog,
        requester: AgentId,
        assignee: AgentId,
    }

    impl Fixture {
        fn new() -> Self {
            let temp = tempdir().unwrap();
            let state = StateDir::from_path(temp.path().to_owned());
            let retention = Retention {
                days: RETENTION_DAYS,
                max_messages: MAX_MESSAGES,
            };
            let log = MessageLog::open(&state, &retention, NOW_MS).unwrap();
            Self {
                _temp: temp,
                state,
                log,
                requester: AgentId::generate(),
                assignee: AgentId::generate(),
            }
        }

        fn commissions(&mut self) -> Commissions<'_> {
            self.log.commissions()
        }

        fn new_commission(&self, text: &str, needs_approval: bool) -> NewCommission {
            NewCommission {
                requester: self.requester,
                requester_route: ROUTE.into(),
                assignee: self.assignee,
                key: KEY.into(),
                request: NewMessage {
                    message_id: KEY.into(),
                    audience: MessageAudience::Direct,
                    sender: MessageSender {
                        route: ROUTE.into(),
                        session: ROUTE.into(),
                        name: ROUTE.into(),
                        handle: None,
                        cwd: None,
                        mode: "build".into(),
                        permission: "ask".into(),
                        external: false,
                        automation: None,
                        node: None,
                        token: None,
                        node_label: None,
                        hold: false,
                    },
                    text: text.into(),
                    reply_to: None,
                    created_ms: NOW_MS,
                },
                deadline_ms: None,
                needs_approval,
                chain: None,
                mail_row: None,
            }
        }

        fn request(&mut self, needs_approval: bool) -> Commission {
            let new = self.new_commission(TEXT, needs_approval);
            match self.commissions().request(&new, NOW_MS).unwrap() {
                Requested::Created(commission) => commission,
                Requested::Replayed(_) => panic!("a fresh key replayed"),
            }
        }

        fn claim(&mut self, commission: &Commission, worker: &str, now_ms: u64) -> String {
            let assignee = self.assignee;
            self.commissions()
                .claim(
                    &commission.id,
                    &assignee,
                    &worker_named(worker),
                    commission.revision,
                    now_ms,
                )
                .unwrap()
                .token
        }

        /// A commission at `stage`, and the token its lease holds if any.
        fn reach(&mut self, stage: Stage) -> (Commission, String) {
            let commission = self.request(matches!(stage, Stage::AwaitingApproval));
            let (id, assignee) = (commission.id, self.assignee);
            let token = UNHELD_TOKEN.to_owned();
            if matches!(stage, Stage::Requested | Stage::AwaitingApproval) {
                return (commission, token);
            }
            if matches!(stage, Stage::Cancelled) {
                let cancelled = self
                    .commissions()
                    .cancel(&id, commission.revision, REASON, NOW_MS)
                    .unwrap();
                return (cancelled, token);
            }
            let accepted = self
                .commissions()
                .accept(&id, &assignee, commission.revision, NOW_MS)
                .unwrap();
            if matches!(stage, Stage::Accepted) {
                return (accepted, token);
            }
            let token = self.claim(&accepted, WORKER, NOW_MS);
            if matches!(stage, Stage::Completed) {
                let completed = self
                    .commissions()
                    .complete(&id, &token, RESULT, &[], NOW_MS)
                    .unwrap();
                return (completed, token);
            }
            (self.current(&id), token)
        }

        fn current(&mut self, id: &CommissionId) -> Commission {
            self.commissions().commission(id).unwrap().unwrap()
        }

        fn act(
            &mut self,
            action: Action,
            commission: &Commission,
            token: &str,
            revision: u32,
            caller: AgentId,
        ) -> Result<Commission, CommissionError> {
            let (id, mut store) = (commission.id, self.commissions());
            match action {
                Action::Approve => store.approve(&id, revision, NOW_MS),
                Action::Reject => store.reject(&id, revision, REASON, NOW_MS),
                Action::Accept => store.accept(&id, &caller, revision, NOW_MS),
                Action::Decline => store.decline(&id, &caller, revision, REASON, NOW_MS),
                Action::Claim => store
                    .claim(&id, &caller, &worker_named(WORKER), revision, NOW_MS)
                    .map(|claimed| claimed.commission),
                Action::Progress => store.progress(&id, token, NOTE, NOW_MS),
                Action::Complete => store.complete(&id, token, RESULT, &[], NOW_MS),
                Action::Fail => store.fail(&id, token, REASON, NOW_MS),
                Action::Cancel => store.cancel(&id, revision, REASON, NOW_MS),
            }
        }
    }

    fn worker_named(session: &str) -> Worker {
        Worker {
            session: session.into(),
            route: format!("route-{session}"),
            name: Some(session.into()),
            handle: None,
        }
    }

    fn refusal(error: CommissionError) -> Refusal {
        match error {
            CommissionError::WrongState { .. } => Refusal::WrongState,
            CommissionError::ApprovalPending => Refusal::ApprovalPending,
            CommissionError::RevisionConflict { .. } => Refusal::RevisionConflict,
            CommissionError::NotAssignee => Refusal::NotAssignee,
            error => panic!("unexpected commission error: {error}"),
        }
    }

    fn work_refusal(error: CommissionError) -> WorkRefusal {
        match error {
            CommissionError::Log(MessageLogError::Refused(refusal)) => refusal,
            error => panic!("expected a work refusal, got {error}"),
        }
    }

    #[test_case(Stage::Requested, Action::Accept, Ok(CommissionState::Accepted); "requested_accept")]
    #[test_case(Stage::Requested, Action::Decline, Ok(CommissionState::Declined); "requested_decline")]
    #[test_case(Stage::Requested, Action::Cancel, Ok(CommissionState::Cancelled); "requested_cancel")]
    #[test_case(Stage::Requested, Action::Claim, Err(Refusal::WrongState); "requested_claim")]
    #[test_case(Stage::Requested, Action::Approve, Err(Refusal::WrongState); "requested_approve_unneeded")]
    #[test_case(Stage::AwaitingApproval, Action::Accept, Err(Refusal::ApprovalPending); "awaiting_accept")]
    #[test_case(Stage::AwaitingApproval, Action::Approve, Ok(CommissionState::Requested); "awaiting_approve")]
    #[test_case(Stage::AwaitingApproval, Action::Reject, Ok(CommissionState::Declined); "awaiting_reject")]
    #[test_case(Stage::Accepted, Action::Claim, Ok(CommissionState::InProgress); "accepted_claim")]
    #[test_case(Stage::Accepted, Action::Decline, Ok(CommissionState::Declined); "accepted_decline")]
    #[test_case(Stage::Accepted, Action::Accept, Err(Refusal::WrongState); "accepted_accept")]
    #[test_case(Stage::Accepted, Action::Complete, Err(Refusal::WrongState); "accepted_complete")]
    #[test_case(Stage::InProgress, Action::Progress, Ok(CommissionState::InProgress); "in_progress_progress")]
    #[test_case(Stage::InProgress, Action::Complete, Ok(CommissionState::Completed); "in_progress_complete")]
    #[test_case(Stage::InProgress, Action::Fail, Ok(CommissionState::Failed); "in_progress_fail")]
    #[test_case(Stage::InProgress, Action::Cancel, Ok(CommissionState::Cancelled); "in_progress_cancel")]
    #[test_case(Stage::InProgress, Action::Decline, Err(Refusal::WrongState); "in_progress_decline")]
    #[test_case(Stage::InProgress, Action::Claim, Err(Refusal::WrongState); "in_progress_claim")]
    #[test_case(Stage::Completed, Action::Cancel, Err(Refusal::WrongState); "completed_cancel")]
    #[test_case(Stage::Completed, Action::Complete, Err(Refusal::WrongState); "completed_complete")]
    #[test_case(Stage::Cancelled, Action::Accept, Err(Refusal::WrongState); "cancelled_accept")]
    #[test_case(Stage::Cancelled, Action::Cancel, Err(Refusal::WrongState); "cancelled_cancel")]
    fn commission_transitions(
        stage: Stage,
        action: Action,
        expected: Result<CommissionState, Refusal>,
    ) {
        let mut fixture = Fixture::new();
        let (commission, token) = fixture.reach(stage);
        let assignee = fixture.assignee;

        let outcome = fixture.act(action, &commission, &token, commission.revision, assignee);

        let after = fixture.current(&commission.id);
        match expected {
            Ok(state) => {
                let moved = outcome.unwrap();
                assert_eq!(moved.state, state);
                assert_eq!(moved, after);
                assert_eq!(after.revision, commission.revision + 1);
            }
            Err(expected) => {
                assert_eq!(refusal(outcome.unwrap_err()), expected);
                assert_eq!(after, commission, "a refused transition changes nothing");
            }
        }
    }

    #[test_case(Action::Approve; "approve")]
    #[test_case(Action::Reject; "reject")]
    #[test_case(Action::Accept; "accept")]
    #[test_case(Action::Decline; "decline")]
    #[test_case(Action::Cancel; "cancel")]
    fn a_stale_revision_is_refused(action: Action) {
        let mut fixture = Fixture::new();
        let (commission, token) = fixture.reach(Stage::AwaitingApproval);
        let assignee = fixture.assignee;

        let outcome = fixture.act(
            action,
            &commission,
            &token,
            commission.revision - 1,
            assignee,
        );

        assert_eq!(refusal(outcome.unwrap_err()), Refusal::RevisionConflict);
        assert_eq!(fixture.current(&commission.id), commission);
    }

    #[test_case(Action::Accept; "accept")]
    #[test_case(Action::Decline; "decline")]
    #[test_case(Action::Claim; "claim")]
    fn only_the_assignee_takes_a_commission_on(action: Action) {
        let mut fixture = Fixture::new();
        let stage = match action {
            Action::Claim => Stage::Accepted,
            _ => Stage::Requested,
        };
        let (commission, token) = fixture.reach(stage);
        let requester = fixture.requester;

        let outcome = fixture.act(action, &commission, &token, commission.revision, requester);

        assert_eq!(refusal(outcome.unwrap_err()), Refusal::NotAssignee);
        assert_eq!(fixture.current(&commission.id), commission);
    }

    #[test_case(TEXT, true; "same_request")]
    #[test_case(OTHER_TEXT, false; "another_request")]
    fn a_repeated_key_replays_only_the_same_request(text: &str, replayed: bool) {
        let mut fixture = Fixture::new();
        let first = fixture.request(false);
        let events = MailEvents::open(&fixture.state).unwrap();
        let logged = events.after(0, usize::MAX).unwrap().len();

        let new = fixture.new_commission(text, false);
        let again = fixture.commissions().request(&new, NOW_MS);

        match again {
            Ok(Requested::Replayed(commission)) => assert!(replayed && commission == first),
            Err(CommissionError::IdempotencyMismatch) => assert!(!replayed),
            other => panic!("unexpected repeat outcome: {other:?}"),
        }
        assert_eq!(events.after(0, usize::MAX).unwrap().len(), logged);
    }

    #[test]
    fn every_change_appends_one_event_with_the_commission() {
        let mut fixture = Fixture::new();
        let (commission, _) = fixture.reach(Stage::Accepted);

        let events = MailEvents::open(&fixture.state)
            .unwrap()
            .after(0, usize::MAX)
            .unwrap();

        let revisions: Vec<u32> = events
            .iter()
            .map(|event| {
                assert_eq!(event.event.kind, COMMISSION_EVENT);
                assert_eq!(event.event.commission, Some(commission.id));
                serde_json::from_str::<Commission>(&event.event.body)
                    .unwrap()
                    .revision
            })
            .collect();
        assert_eq!(revisions, [1, 2]);
    }

    #[test]
    fn a_lapsed_lease_is_refused_before_any_sweep() {
        let mut fixture = Fixture::new();
        let (commission, token) = fixture.reach(Stage::InProgress);
        let id = commission.id;
        let expired = WorkRefusal::LeaseExpired {
            work: commission.work.clone().unwrap(),
        };

        assert_eq!(
            work_refusal(
                fixture
                    .commissions()
                    .renew(&id, &token, LAPSED_MS)
                    .unwrap_err()
            ),
            expired
        );
        assert_eq!(
            work_refusal(
                fixture
                    .commissions()
                    .progress(&id, &token, NOTE, LAPSED_MS)
                    .unwrap_err()
            ),
            expired
        );
        assert_eq!(
            work_refusal(
                fixture
                    .commissions()
                    .complete(&id, &token, RESULT, &[], LAPSED_MS)
                    .unwrap_err()
            ),
            expired
        );
        assert_eq!(fixture.current(&id), commission);
    }

    #[test]
    fn a_reclaimed_commission_refuses_the_old_token() {
        let mut fixture = Fixture::new();
        let (commission, old_token) = fixture.reach(Stage::InProgress);
        let id = commission.id;
        let new_token = fixture.claim(&commission, OTHER_WORKER, LAPSED_MS);
        let stale = |error| matches!(work_refusal(error), WorkRefusal::Stale { .. });

        assert!(stale(
            fixture
                .commissions()
                .renew(&id, &old_token, LAPSED_MS)
                .unwrap_err()
        ));
        assert!(stale(
            fixture
                .commissions()
                .complete(&id, &old_token, RESULT, &[], LAPSED_MS)
                .unwrap_err()
        ));
        let completed = fixture
            .commissions()
            .complete(&id, &new_token, RESULT, &[], LAPSED_MS)
            .unwrap();
        assert_eq!(completed.state, CommissionState::Completed);
        assert_eq!(completed.result.as_deref(), Some(RESULT));
    }

    #[test]
    fn a_cancelled_commission_voids_its_token() {
        let mut fixture = Fixture::new();
        let (commission, token) = fixture.reach(Stage::InProgress);
        fixture
            .commissions()
            .cancel(&commission.id, commission.revision, REASON, NOW_MS)
            .unwrap();

        let late = fixture
            .commissions()
            .complete(&commission.id, &token, RESULT, &[], NOW_MS)
            .unwrap_err();

        assert_eq!(refusal(late), Refusal::WrongState);
    }

    #[test]
    fn group_operations_never_reach_a_commission_item() {
        let mut fixture = Fixture::new();
        let (commission, _) = fixture.reach(Stage::Accepted);
        let work = commission.work.clone().unwrap();
        let retention = Retention {
            days: RETENTION_DAYS,
            max_messages: MAX_MESSAGES,
        };
        let mut log = MessageLog::open(&fixture.state, &retention, NOW_MS).unwrap();

        let cancelled = log.cancel_work(&work, NOW_MS).unwrap_err();

        assert!(matches!(
            cancelled,
            MessageLogError::Refused(WorkRefusal::UnknownWork(name)) if name == work
        ));
        assert!(log.groups().unwrap().is_empty());
        assert_eq!(fixture.current(&commission.id), commission);
    }

    #[test]
    fn the_hub_finds_deadlines_holders_and_an_agents_commissions() {
        let mut fixture = Fixture::new();
        let new = NewCommission {
            deadline_ms: Some(LAPSED_MS),
            ..fixture.new_commission(TEXT, false)
        };
        let Requested::Created(requested) = fixture.commissions().request(&new, NOW_MS).unwrap()
        else {
            panic!("a fresh key replayed");
        };
        let id = requested.id;
        let assignee = fixture.assignee;
        let accepted = fixture
            .commissions()
            .accept(&id, &assignee, requested.revision, NOW_MS)
            .unwrap();
        assert_eq!(fixture.commissions().holder(&id).unwrap(), None);
        fixture.claim(&accepted, WORKER, NOW_MS);
        let route = worker_named(WORKER).route;

        let commissions = fixture.commissions();
        assert_eq!(commissions.next_deadline().unwrap(), Some(LAPSED_MS));
        assert_eq!(commissions.holder(&id).unwrap(), Some(route.clone()));
        assert!(commissions.overdue_holders(NOW_MS).unwrap().is_empty());
        assert_eq!(
            commissions.overdue_holders(LAPSED_MS).unwrap(),
            [(id, route)]
        );
        for agent in [fixture.requester, fixture.assignee] {
            let listed = fixture.commissions().of_agent(&agent, 1).unwrap();
            assert_eq!(
                listed.iter().map(|listed| listed.id).collect::<Vec<_>>(),
                [id]
            );
        }
        assert!(
            fixture
                .commissions()
                .of_agent(&AgentId::generate(), 1)
                .unwrap()
                .is_empty()
        );
        fixture.commissions().expire(LAPSED_MS).unwrap();
        assert_eq!(fixture.commissions().next_deadline().unwrap(), None);
    }
}
