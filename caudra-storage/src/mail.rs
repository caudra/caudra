//! The hub's queued mail in the shared session database: alias pins over
//! [`crate::agents`], the queue, admission and settlement, terminal outcomes,
//! and the inbox read model.
//!
//! A queued message moves through admission (the receiver took it, the
//! payload stays) to settlement (the receiver committed it, the payload
//! goes). Every way a row leaves the queue except a plain [`MailQueue::delete`]
//! leaves an outcome record under the same id, so ids stay unique across the
//! queue and the outcomes and order the inbox stably.

use std::fmt;
use std::str::FromStr;

use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::StateDir;
use crate::agents::{self, AgentError, NewAgent, agent_id};
use crate::chains::{self, ChainError, ChainStamp, LinkRecipient, MailLink, chain_stamp};
use crate::columns::{UnknownVariant, parse_column, text_enum};
use crate::id::{AgentId, SessionId};
use crate::mail_events::EventKind;
use crate::sessions::{SessionDatabase, SessionError, from_i64, from_i64_usize, to_i64};

/// Schema 58: the queue, one row per receiving agent with its admission and
/// chain position, and the outcome records.
pub(crate) const TABLES: &str = r#"
CREATE TABLE mail_queue (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    agent_id         TEXT NOT NULL REFERENCES agents(agent_id),
    sender_route     TEXT NOT NULL,
    message_id       TEXT NOT NULL,
    delivery         TEXT NOT NULL,
    created_ms       INTEGER NOT NULL,
    expires_ms       INTEGER NOT NULL,
    attempts         INTEGER NOT NULL DEFAULT 0,
    problem          TEXT,
    admission        TEXT CHECK (admission IN ('delivered', 'held', 'queued')),
    settlement_token TEXT,
    admitted_ms      INTEGER,
    chain_id         TEXT,
    hop              INTEGER CHECK (hop >= 0),
    CHECK ((admission IS NULL) = (settlement_token IS NULL)),
    CHECK ((admission IS NULL) = (admitted_ms IS NULL)),
    CHECK ((chain_id IS NULL) = (hop IS NULL)),
    UNIQUE (agent_id, sender_route, message_id)
) STRICT;
CREATE INDEX mail_queue_agent_id ON mail_queue(agent_id, id);
CREATE INDEX mail_queue_expires ON mail_queue(expires_ms);
CREATE INDEX mail_queue_chain ON mail_queue(chain_id) WHERE chain_id IS NOT NULL;
CREATE TABLE mail_outcomes (
    id           INTEGER PRIMARY KEY,
    agent_id     TEXT NOT NULL,
    sender_route TEXT NOT NULL,
    message_id   TEXT NOT NULL,
    outcome      TEXT NOT NULL
        CHECK (outcome IN ('settled', 'rejected', 'expired', 'dead_lettered')),
    reason       TEXT,
    delivery     TEXT,
    created_ms   INTEGER NOT NULL,
    finished_ms  INTEGER NOT NULL,
    attempts     INTEGER NOT NULL,
    chain_id     TEXT,
    hop          INTEGER CHECK (hop >= 0),
    CHECK ((delivery IS NOT NULL) = (outcome IN ('expired', 'dead_lettered')))
) STRICT;
CREATE INDEX mail_outcomes_kind ON mail_outcomes(outcome, id);
CREATE INDEX mail_outcomes_agent ON mail_outcomes(agent_id, id);
CREATE INDEX mail_outcomes_message ON mail_outcomes(sender_route, message_id);
CREATE INDEX mail_outcomes_finished ON mail_outcomes(finished_ms);
"#;

/// Settled and rejected records kept, each.
pub const MAX_OUTCOME_RECORDS: usize = 10_000;
/// Expired and dead-lettered records kept, each. They keep their payload.
pub const MAX_DEAD_LETTERS: usize = 1_000;
/// How long any outcome record is kept.
pub const OUTCOME_RETENTION_MS: u64 = 30 * 24 * 60 * 60 * 1000;
pub const MAX_INBOX_PAGE: usize = 200;

const QUEUE_COLUMNS: &str = "id, agent_id, sender_route, message_id, delivery, created_ms, \
     expires_ms, attempts, problem, admission, settlement_token, admitted_ms, chain_id, hop";
const OUTCOME_COLUMNS: &str = "id, agent_id, sender_route, message_id, outcome, reason, \
     delivery, created_ms, finished_ms, attempts, chain_id, hop";
const TIME_FIELD: &str = "mail time";
const HOLDER_FIELD: &str = "agents.holder_session";
const COUNT_FIELD: &str = "mail count";
const ADMISSION_FIELD: &str = "mail_queue.admission";
const OUTCOME_FIELD: &str = "mail_outcomes.outcome";
const INBOX_KIND_FIELD: &str = "mail inbox kind";
/// Appends a mail event for each queue row its `WHERE` clause, appended
/// after it, selects: ?1 kind, ?2 status, ?3 reason, ?4 time.
const ROW_EVENTS: &str = "INSERT INTO mail_events (kind, agent_id, chain_id, body, created_ms)
     SELECT ?1, agent_id, chain_id, json_object('row', id, 'message_id', message_id,
         'sender_route', sender_route, 'status', ?2,
         'reason', substr(coalesce(?3, problem), 1, 1024)), ?4
     FROM mail_queue WHERE";
const PRUNABLE_AGENTS: &str = "SELECT agent_id FROM agents
     WHERE generated = 1 AND persistent = 0 AND seen_ms < ?1
     AND NOT EXISTS (SELECT 1 FROM mail_queue q WHERE q.agent_id = agents.agent_id)
     AND NOT EXISTS (SELECT 1 FROM agent_aliases t WHERE t.agent_id = agents.agent_id
         AND t.retired_ms IS NOT NULL)";

// What the receiver did with an admitted message: put it in the live inbox,
// held it for review, or queued it behind the current turn.
text_enum! {
    AdmissionStatus as "mail admission" {
        Delivered = "delivered",
        Held = "held",
        Queued = "queued",
    }
}

// `settled`: the receiver committed it durably. `rejected`: the receiver
// refused it for good. `dead_lettered`: given up on before expiry.
text_enum! {
    OutcomeKind as "mail outcome" {
        Settled = "settled",
        Rejected = "rejected",
        Expired = "expired",
        DeadLettered = "dead_lettered",
    }
}

// `queue_problem`: not admitted, with the last delivery problem recorded.
text_enum! {
    InboxKind as "mail inbox kind" {
        Held = "held",
        QueueProblem = "queue_problem",
        Expired = "expired",
        DeadLettered = "dead_lettered",
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentPin {
    pub agent: AgentId,
    pub alias: String,
    pub node: String,
    pub origin_hub: String,
    pub generated: bool,
    pub created_ms: u64,
    pub seen_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMail {
    pub agent: AgentId,
    pub sender_route: String,
    pub message_id: String,
    pub delivery: String,
    pub created_ms: u64,
    pub expires_ms: u64,
    /// The chain position the hub stamped on the message for this agent.
    pub chain: Option<ChainStamp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Admission {
    pub status: AdmissionStatus,
    /// What the receiver must present to settle the row. Admitting again
    /// replaces it, so a stale settlement cannot settle a redelivery.
    pub token: String,
    pub admitted_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedMail {
    pub id: i64,
    pub mail: NewMail,
    pub attempts: u32,
    /// The last reason a delivery attempt failed.
    pub problem: Option<String>,
    pub admission: Option<Admission>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailCounts {
    pub agent: usize,
    pub total: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Settlement {
    Settled,
    /// An earlier settlement of the same row and agent already landed.
    AlreadySettled,
    NotAdmitted,
    /// The row exists for another agent or under another token.
    Mismatch,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailOutcome {
    pub id: i64,
    pub agent: AgentId,
    pub sender_route: String,
    pub message_id: String,
    pub kind: OutcomeKind,
    pub reason: Option<String>,
    /// Kept for expired and dead-lettered mail only.
    pub delivery: Option<String>,
    pub created_ms: u64,
    pub finished_ms: u64,
    pub attempts: u32,
    pub chain: Option<ChainStamp>,
}

/// Opaque position in the inbox: entries strictly older than it follow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct InboxCursor(pub i64);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboxQuery {
    /// Empty lists every kind.
    pub kinds: Vec<InboxKind>,
    pub agent: Option<AgentId>,
    pub before: Option<InboxCursor>,
    /// Clamped to `1..=MAX_INBOX_PAGE`.
    pub limit: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxEntry {
    pub id: i64,
    pub kind: InboxKind,
    pub agent: AgentId,
    pub sender_route: String,
    pub message_id: String,
    pub delivery: String,
    pub created_ms: u64,
    /// When a queued entry expires.
    pub expires_ms: Option<u64>,
    /// When an expired or dead-lettered entry left the queue.
    pub finished_ms: Option<u64>,
    pub attempts: u32,
    pub reason: Option<String>,
}

/// Newest first. `next` continues after the last entry when more follow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxPage {
    pub entries: Vec<InboxEntry>,
    pub next: Option<InboxCursor>,
}

/// Synchronous operations; callers must keep database work off async executors.
pub struct MailQueue {
    database: SessionDatabase,
}

impl MailQueue {
    pub fn open(state: &StateDir) -> Result<Self, SessionError> {
        Ok(Self {
            database: SessionDatabase::open_state(state)?,
        })
    }

    /// The agent `alias` is live for, whether or not bare-name mail may
    /// reach it; [`crate::agents::AgentRegistry::resolve`] answers that.
    pub fn pin(&self, alias: &str) -> Result<Option<AgentPin>, SessionError> {
        let mut statement = self.database.connection().prepare_cached(
            "SELECT a.agent_id, b.alias, a.node, a.origin_hub, a.generated, a.created_ms, a.seen_ms
             FROM agent_aliases b JOIN agents a ON a.agent_id = b.agent_id
             WHERE b.alias = ?1 AND b.retired_ms IS NULL",
        )?;
        let mut rows = statement.query([alias])?;
        rows.next()?.map(pin_row).transpose()
    }

    /// The agents whose live alias `session` last held.
    pub fn held_by(&self, session: SessionId) -> Result<Vec<AgentPin>, SessionError> {
        let mut statement = self.database.connection().prepare_cached(
            "SELECT a.agent_id, b.alias, a.node, a.origin_hub, a.generated, a.created_ms, a.seen_ms
             FROM agent_aliases b JOIN agents a ON a.agent_id = b.agent_id
             WHERE a.holder_session = ?1 AND b.retired_ms IS NULL",
        )?;
        let mut rows = statement.query([session.to_string()])?;
        let mut pins = Vec::new();
        while let Some(row) = rows.next()? {
            pins.push(pin_row(row)?);
        }
        Ok(pins)
    }

    /// Registers `pin` as a non-persistent agent bound to its alias. A live
    /// alias keeps its first pin; a retired one refuses.
    pub fn insert_pin(&mut self, pin: &AgentPin) -> Result<(), AgentError> {
        let transaction = self.immediate()?;
        match agents::latest_binding(&transaction, &pin.alias)? {
            Some(binding) if binding.retired_ms.is_none() => return Ok(()),
            Some(_) => return Err(AgentError::AliasRetired(pin.alias.clone())),
            None => {}
        }
        agents::register_on(
            &transaction,
            &NewAgent {
                id: pin.agent,
                node: pin.node.clone(),
                origin_hub: pin.origin_hub.clone(),
                generated: pin.generated,
                created_ms: pin.created_ms,
            },
        )?;
        transaction.execute(
            "UPDATE agents SET seen_ms = ?2 WHERE agent_id = ?1",
            params![pin.agent.to_string(), to_i64(pin.seen_ms, TIME_FIELD)?],
        )?;
        agents::bind_on(&transaction, &pin.alias, &pin.agent, pin.created_ms)?;
        transaction.commit()?;
        Ok(())
    }

    /// The session that last held `agent`'s alias, when the hub recorded one.
    pub fn holder(&self, agent: &AgentId) -> Result<Option<SessionId>, SessionError> {
        let holder: Option<Option<String>> = self
            .database
            .connection()
            .query_row(
                "SELECT holder_session FROM agents WHERE agent_id = ?1",
                [agent.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        holder
            .flatten()
            .map(|session| {
                session
                    .parse()
                    .map_err(|error| SessionError::CorruptDatabaseValue {
                        field: HOLDER_FIELD,
                        reason: format!("{error}"),
                    })
            })
            .transpose()
    }

    pub fn hold(&self, agent: &AgentId, session: SessionId) -> Result<(), SessionError> {
        self.database.connection().execute(
            "UPDATE agents SET holder_session = ?2 WHERE agent_id = ?1",
            params![agent.to_string(), session.to_string()],
        )?;
        Ok(())
    }

    pub fn touch(&self, agent: &AgentId, seen_ms: u64) -> Result<(), SessionError> {
        self.database.connection().execute(
            "UPDATE agents SET seen_ms = ?2 WHERE agent_id = ?1",
            params![agent.to_string(), to_i64(seen_ms, TIME_FIELD)?],
        )?;
        Ok(())
    }

    /// Drops non-persistent agents with generated names last seen before
    /// `seen_before_ms`, with their live aliases, answering how many. An
    /// agent with queued mail or a tombstone stays: a tombstone is permanent.
    /// Outcome records outlive a pruned agent, which cannot requeue them.
    pub fn prune(&mut self, seen_before_ms: u64) -> Result<usize, SessionError> {
        let cutoff = to_i64(seen_before_ms, TIME_FIELD)?;
        let transaction = self.immediate()?;
        transaction.execute(
            &format!("DELETE FROM agent_aliases WHERE agent_id IN ({PRUNABLE_AGENTS})"),
            [cutoff],
        )?;
        let pruned = transaction.execute(
            &format!("DELETE FROM agents WHERE agent_id IN ({PRUNABLE_AGENTS})"),
            [cutoff],
        )?;
        transaction.commit()?;
        Ok(pruned)
    }

    pub fn queued_id(
        &self,
        agent: &AgentId,
        sender_route: &str,
        message_id: &str,
    ) -> Result<Option<i64>, SessionError> {
        Ok(self
            .database
            .connection()
            .query_row(
                "SELECT id FROM mail_queue
                 WHERE agent_id = ?1 AND sender_route = ?2 AND message_id = ?3",
                params![agent.to_string(), sender_route, message_id],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Queues `mail` for its agent, answering the row id, and links the
    /// agent to its chain in the same transaction. The same message for the
    /// same agent answers the row it already has.
    pub fn enqueue(&mut self, mail: &NewMail) -> Result<i64, ChainError> {
        let transaction = self.immediate()?;
        let id = transaction.query_row(
            "INSERT INTO mail_queue
             (agent_id, sender_route, message_id, delivery, created_ms, expires_ms, chain_id, hop)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT (agent_id, sender_route, message_id)
                 DO UPDATE SET message_id = mail_queue.message_id
             RETURNING id",
            params![
                mail.agent.to_string(),
                mail.sender_route,
                mail.message_id,
                mail.delivery,
                to_i64(mail.created_ms, TIME_FIELD)?,
                to_i64(mail.expires_ms, TIME_FIELD)?,
                mail.chain.as_ref().map(|chain| chain.chain_id.as_str()),
                mail.chain.as_ref().map(|chain| chain.hop),
            ],
            |row| row.get(0),
        )?;
        if let Some(stamp) = &mail.chain {
            chains::link_on(
                &transaction,
                &MailLink {
                    recipient: LinkRecipient::Agent(mail.agent),
                    sender_route: mail.sender_route.clone(),
                    message_id: mail.message_id.clone(),
                    stamp: stamp.clone(),
                    created_ms: mail.created_ms,
                },
            )?;
        }
        transaction.commit()?;
        Ok(id)
    }

    /// Puts the message `message_id` with `delivery` in place of row `id`,
    /// keeping its place, while no receiver admitted the row, and links the
    /// new message to the row's chain. Answers whether it did.
    pub fn replace(
        &mut self,
        id: i64,
        message_id: &str,
        delivery: &str,
    ) -> Result<bool, ChainError> {
        let transaction = self.immediate()?;
        let replaced = transaction
            .query_row(
                "UPDATE mail_queue SET message_id = ?2, delivery = ?3, attempts = 0, problem = NULL
                 WHERE id = ?1 AND admission IS NULL
                 RETURNING agent_id, sender_route, chain_id, hop, created_ms",
                params![id, message_id, delivery],
                |row| Ok(replaced_link(row, message_id)),
            )
            .optional()?
            .transpose()?;
        let Some(link) = replaced else {
            return Ok(false);
        };
        if let Some(link) = link {
            chains::link_on(&transaction, &link)?;
        }
        transaction.commit()?;
        Ok(true)
    }

    /// `agent`'s mail, admitted or not, oldest row first.
    pub fn queued(&self, agent: &AgentId) -> Result<Vec<QueuedMail>, SessionError> {
        let mut statement = self.database.connection().prepare_cached(&format!(
            "SELECT {QUEUE_COLUMNS} FROM mail_queue WHERE agent_id = ?1 ORDER BY id"
        ))?;
        let mut rows = statement.query([agent.to_string()])?;
        let mut queue = Vec::new();
        while let Some(row) = rows.next()? {
            queue.push(queued_row(row)?);
        }
        Ok(queue)
    }

    pub fn queued_row(&self, id: i64) -> Result<Option<QueuedMail>, SessionError> {
        self.database
            .connection()
            .query_row(
                &format!("SELECT {QUEUE_COLUMNS} FROM mail_queue WHERE id = ?1"),
                [id],
                |row| Ok(queued_row(row)),
            )
            .optional()?
            .transpose()
    }

    pub fn attempted(&self, id: i64) -> Result<(), SessionError> {
        self.database.connection().execute(
            "UPDATE mail_queue SET attempts = attempts + 1 WHERE id = ?1",
            [id],
        )?;
        Ok(())
    }

    /// Takes back an attempt [`Self::attempted`] counted.
    pub fn unattempted(&self, id: i64) -> Result<(), SessionError> {
        self.database.connection().execute(
            "UPDATE mail_queue SET attempts = attempts - 1 WHERE id = ?1 AND attempts > 0",
            [id],
        )?;
        Ok(())
    }

    /// Records why the last delivery attempt of an unadmitted row failed,
    /// which lists it in the inbox as a queue problem. Answers whether that
    /// is news.
    pub fn note_problem(&self, id: i64, reason: &str) -> Result<bool, SessionError> {
        Ok(self.database.connection().execute(
            "UPDATE mail_queue SET problem = ?2
             WHERE id = ?1 AND admission IS NULL AND problem IS NOT ?2",
            params![id, reason],
        )? > 0)
    }

    /// Records that the receiver took row `id`, keeping its payload until it
    /// settles, and a `held` event when the receiver now holds it for
    /// review. Answers whether the row is still queued.
    pub fn mark_admitted(&self, id: i64, admission: &Admission) -> Result<bool, SessionError> {
        let admitted_ms = to_i64(admission.admitted_ms, TIME_FIELD)?;
        // Write first, so the deferred transaction takes the write lock under
        // the busy timeout instead of upgrading a read snapshot.
        let transaction = self.database.connection().unchecked_transaction()?;
        if admission.status == AdmissionStatus::Held {
            // What kept the mail in the queue is not why the receiver holds it.
            transaction.execute("UPDATE mail_queue SET problem = NULL WHERE id = ?1", [id])?;
            transaction.execute(
                &format!("{ROW_EVENTS} id = ?5 AND admission IS NOT ?2"),
                params![
                    EventKind::Held.as_str(),
                    AdmissionStatus::Held.as_str(),
                    None::<&str>,
                    admitted_ms,
                    id
                ],
            )?;
        }
        let updated = transaction.execute(
            "UPDATE mail_queue SET admission = ?2, settlement_token = ?3, admitted_ms = ?4,
                 problem = NULL
             WHERE id = ?1",
            params![id, admission.status.as_str(), admission.token, admitted_ms],
        )?;
        transaction.commit()?;
        Ok(updated > 0)
    }

    /// Drops row `id`'s payload and records it settled, in one transaction,
    /// when `agent` and `token` match its admission.
    pub fn settle(
        &mut self,
        id: i64,
        agent: &AgentId,
        token: &str,
        now_ms: u64,
    ) -> Result<Settlement, SessionError> {
        let transaction = self.immediate()?;
        let queued = transaction
            .query_row(
                "SELECT agent_id, admission, settlement_token FROM mail_queue WHERE id = ?1",
                [id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .optional()?;
        let settlement = match queued {
            None => {
                let settled = transaction
                    .query_row(
                        "SELECT 1 FROM mail_outcomes
                         WHERE id = ?1 AND agent_id = ?2 AND outcome = 'settled'",
                        params![id, agent.to_string()],
                        |_| Ok(()),
                    )
                    .optional()?;
                return Ok(match settled {
                    Some(()) => Settlement::AlreadySettled,
                    None => Settlement::Unknown,
                });
            }
            Some((owner, _, _)) if owner != agent.to_string() => Settlement::Mismatch,
            Some((_, None, _)) => Settlement::NotAdmitted,
            Some((_, Some(_), stored)) if stored.as_deref() != Some(token) => Settlement::Mismatch,
            Some(_) => {
                finish(&transaction, id, OutcomeKind::Settled, None, now_ms)?;
                Settlement::Settled
            }
        };
        transaction.commit()?;
        Ok(settlement)
    }

    /// Records row `id` refused by its receiver for good, without its payload.
    pub fn reject(&mut self, id: i64, reason: &str, now_ms: u64) -> Result<bool, SessionError> {
        self.finish_one(id, OutcomeKind::Rejected, Some(reason), now_ms)
    }

    /// Gives up on row `id`, keeping its payload in the dead letters.
    pub fn dead_letter(
        &mut self,
        id: i64,
        reason: &str,
        now_ms: u64,
    ) -> Result<bool, SessionError> {
        self.finish_one(id, OutcomeKind::DeadLettered, Some(reason), now_ms)
    }

    pub fn delete(&self, id: i64) -> Result<(), SessionError> {
        self.database
            .connection()
            .execute("DELETE FROM mail_queue WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Moves mail that expired by `now_ms` into the expired records and drops
    /// outcome records past retention, answering how much mail expired.
    pub fn expire(&mut self, now_ms: u64) -> Result<usize, SessionError> {
        let now = to_i64(now_ms, TIME_FIELD)?;
        let transaction = self.immediate()?;
        transaction.execute(
            &format!("{ROW_EVENTS} expires_ms <= ?4 ORDER BY id"),
            params![
                EventKind::Undelivered.as_str(),
                OutcomeKind::Expired.as_str(),
                None::<&str>,
                now
            ],
        )?;
        let expired = transaction.execute(
            &format!(
                "INSERT INTO mail_outcomes ({OUTCOME_COLUMNS})
                 SELECT id, agent_id, sender_route, message_id, 'expired', problem, delivery,
                     created_ms, ?1, attempts, chain_id, hop
                 FROM mail_queue WHERE expires_ms <= ?1"
            ),
            [now],
        )?;
        transaction.execute("DELETE FROM mail_queue WHERE expires_ms <= ?1", [now])?;
        trim(&transaction, OutcomeKind::Expired)?;
        transaction.execute(
            "DELETE FROM mail_outcomes WHERE finished_ms <= ?1",
            [to_i64(
                now_ms.saturating_sub(OUTCOME_RETENTION_MS),
                TIME_FIELD,
            )?],
        )?;
        transaction.commit()?;
        Ok(expired)
    }

    pub fn counts(&self, agent: &AgentId) -> Result<MailCounts, SessionError> {
        let (agent, total): (i64, i64) = self.database.connection().query_row(
            "SELECT (SELECT count(*) FROM mail_queue WHERE agent_id = ?1),
                    (SELECT count(*) FROM mail_queue)",
            [agent.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        Ok(MailCounts {
            agent: from_i64_usize(agent, COUNT_FIELD)?,
            total: from_i64_usize(total, COUNT_FIELD)?,
        })
    }

    /// How many queued messages their receivers hold for review.
    pub fn held(&self) -> Result<usize, SessionError> {
        let held: i64 = self.database.connection().query_row(
            "SELECT count(*) FROM mail_queue WHERE admission = 'held'",
            [],
            |row| row.get(0),
        )?;
        from_i64_usize(held, COUNT_FIELD)
    }

    pub fn outcome(&self, id: i64) -> Result<Option<MailOutcome>, SessionError> {
        self.database
            .connection()
            .query_row(
                &format!("SELECT {OUTCOME_COLUMNS} FROM mail_outcomes WHERE id = ?1"),
                [id],
                |row| Ok(outcome_row(row)),
            )
            .optional()?
            .transpose()
    }

    /// The newest outcome of a sender's message to `agent`, for answering a
    /// resend after the row left the queue.
    pub fn outcome_of(
        &self,
        agent: &AgentId,
        sender_route: &str,
        message_id: &str,
    ) -> Result<Option<MailOutcome>, SessionError> {
        self.database
            .connection()
            .query_row(
                &format!(
                    "SELECT {OUTCOME_COLUMNS} FROM mail_outcomes
                     WHERE agent_id = ?1 AND sender_route = ?2 AND message_id = ?3
                     ORDER BY id DESC LIMIT 1"
                ),
                params![agent.to_string(), sender_route, message_id],
                |row| Ok(outcome_row(row)),
            )
            .optional()?
            .transpose()
    }

    /// Drops an expired or dead-lettered record the owner dealt with.
    pub fn dismiss(&self, id: i64) -> Result<bool, SessionError> {
        Ok(self.database.connection().execute(
            "DELETE FROM mail_outcomes WHERE id = ?1 AND outcome IN ('expired', 'dead_lettered')",
            [id],
        )? > 0)
    }

    /// Queues an expired or dead-lettered message again under its old id,
    /// unless its sender queued the same message since. Answers whether it
    /// went back.
    pub fn requeue(&mut self, id: i64, expires_ms: u64) -> Result<bool, SessionError> {
        let transaction = self.immediate()?;
        let requeued = transaction.execute(
            "INSERT INTO mail_queue
             (id, agent_id, sender_route, message_id, delivery, created_ms, expires_ms, attempts,
              chain_id, hop)
             SELECT id, agent_id, sender_route, message_id, delivery, created_ms, ?2, attempts,
                 chain_id, hop
             FROM mail_outcomes
             WHERE id = ?1 AND outcome IN ('expired', 'dead_lettered')
                 AND EXISTS (SELECT 1 FROM agents WHERE agents.agent_id = mail_outcomes.agent_id)
             ON CONFLICT (agent_id, sender_route, message_id) DO NOTHING",
            params![id, to_i64(expires_ms, TIME_FIELD)?],
        )? > 0;
        if requeued {
            transaction.execute("DELETE FROM mail_outcomes WHERE id = ?1", [id])?;
        }
        transaction.commit()?;
        Ok(requeued)
    }

    /// Held, problem, expired and dead-lettered mail across agents, newest
    /// first. The order is the row id, which a row keeps between kinds.
    pub fn inbox(&self, query: &InboxQuery) -> Result<InboxPage, SessionError> {
        let wants = |kind| query.kinds.is_empty() || query.kinds.contains(&kind);
        let limit = query.limit.clamp(1, MAX_INBOX_PAGE);
        let mut statement = self.database.connection().prepare_cached(
            "SELECT id, kind, agent_id, sender_route, message_id, delivery, created_ms,
                 expires_ms, finished_ms, attempts, reason
             FROM (
                 SELECT id, CASE WHEN admission = 'held' THEN 'held' ELSE 'queue_problem' END
                         AS kind, agent_id, sender_route, message_id, delivery, created_ms,
                     expires_ms, NULL AS finished_ms, attempts, problem AS reason
                 FROM mail_queue
                 WHERE ((?1 AND admission = 'held')
                         OR (?2 AND admission IS NULL AND problem IS NOT NULL))
                     AND (?5 IS NULL OR agent_id = ?5) AND (?6 IS NULL OR id < ?6)
                 UNION ALL
                 SELECT id, outcome, agent_id, sender_route, message_id, delivery, created_ms,
                     NULL, finished_ms, attempts, reason
                 FROM mail_outcomes
                 WHERE ((?3 AND outcome = 'expired') OR (?4 AND outcome = 'dead_lettered'))
                     AND (?5 IS NULL OR agent_id = ?5) AND (?6 IS NULL OR id < ?6)
             )
             ORDER BY id DESC LIMIT ?7",
        )?;
        let mut rows = statement.query(params![
            wants(InboxKind::Held),
            wants(InboxKind::QueueProblem),
            wants(InboxKind::Expired),
            wants(InboxKind::DeadLettered),
            query.agent.map(|agent| agent.to_string()),
            query.before.map(|cursor| cursor.0),
            to_i64(limit + 1, COUNT_FIELD)?,
        ])?;
        let mut entries = Vec::new();
        while let Some(row) = rows.next()? {
            entries.push(inbox_row(row)?);
        }
        let next = (entries.len() > limit).then(|| {
            entries.truncate(limit);
            InboxCursor(entries[limit - 1].id)
        });
        Ok(InboxPage { entries, next })
    }

    /// Gives up on every row of `chain_id` no receiver admitted yet, keeping
    /// their payloads in the dead letters, and answers their ids.
    pub fn dead_letter_chain(
        &mut self,
        chain_id: &str,
        reason: &str,
        now_ms: u64,
    ) -> Result<Vec<i64>, SessionError> {
        let transaction = self.immediate()?;
        let ids = {
            let mut statement = transaction.prepare_cached(
                "SELECT id FROM mail_queue WHERE chain_id = ?1 AND admission IS NULL ORDER BY id",
            )?;
            statement
                .query_map([chain_id], |row| row.get(0))?
                .collect::<Result<Vec<i64>, _>>()?
        };
        for id in &ids {
            finish(
                &transaction,
                *id,
                OutcomeKind::DeadLettered,
                Some(reason),
                now_ms,
            )?;
        }
        transaction.commit()?;
        Ok(ids)
    }

    /// The agents with mail no receiver admitted yet, under their live alias.
    pub fn waiting(&self) -> Result<Vec<AgentPin>, SessionError> {
        let mut statement = self.database.connection().prepare_cached(
            "SELECT a.agent_id, b.alias, a.node, a.origin_hub, a.generated, a.created_ms, a.seen_ms
             FROM agents a JOIN agent_aliases b ON b.agent_id = a.agent_id
             WHERE b.retired_ms IS NULL AND EXISTS (
                 SELECT 1 FROM mail_queue q WHERE q.agent_id = a.agent_id AND q.admission IS NULL)",
        )?;
        let mut rows = statement.query([])?;
        let mut pins = Vec::new();
        while let Some(row) = rows.next()? {
            pins.push(pin_row(row)?);
        }
        Ok(pins)
    }

    fn finish_one(
        &mut self,
        id: i64,
        kind: OutcomeKind,
        reason: Option<&str>,
        now_ms: u64,
    ) -> Result<bool, SessionError> {
        let transaction = self.immediate()?;
        let finished = finish(&transaction, id, kind, reason, now_ms)?;
        transaction.commit()?;
        Ok(finished)
    }

    fn immediate(&mut self) -> Result<Transaction<'_>, SessionError> {
        Ok(self
            .database
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?)
    }
}

fn pin_row(row: &Row<'_>) -> Result<AgentPin, SessionError> {
    Ok(AgentPin {
        agent: agent_id(row, 0)?,
        alias: row.get(1)?,
        node: row.get(2)?,
        origin_hub: row.get(3)?,
        generated: row.get(4)?,
        created_ms: from_i64(row.get(5)?, TIME_FIELD)?,
        seen_ms: from_i64(row.get(6)?, TIME_FIELD)?,
    })
}

/// Moves row `id` out of the queue into an outcome record, keeping the
/// payload only for the dead-letter kinds.
fn finish(
    connection: &Connection,
    id: i64,
    kind: OutcomeKind,
    reason: Option<&str>,
    now_ms: u64,
) -> Result<bool, SessionError> {
    let keeps_payload = matches!(kind, OutcomeKind::Expired | OutcomeKind::DeadLettered);
    if keeps_payload {
        connection.execute(
            &format!("{ROW_EVENTS} id = ?5"),
            params![
                EventKind::Undelivered.as_str(),
                kind.as_str(),
                reason,
                to_i64(now_ms, TIME_FIELD)?,
                id
            ],
        )?;
    }
    let moved = connection.execute(
        &format!(
            "INSERT INTO mail_outcomes ({OUTCOME_COLUMNS})
             SELECT id, agent_id, sender_route, message_id, ?2, ?3,
                 CASE WHEN ?4 THEN delivery END, created_ms, ?5, attempts, chain_id, hop
             FROM mail_queue WHERE id = ?1"
        ),
        params![
            id,
            kind.as_str(),
            reason,
            keeps_payload,
            to_i64(now_ms, TIME_FIELD)?,
        ],
    )?;
    if moved == 0 {
        return Ok(false);
    }
    connection.execute("DELETE FROM mail_queue WHERE id = ?1", [id])?;
    trim(connection, kind)?;
    Ok(true)
}

fn trim(connection: &Connection, kind: OutcomeKind) -> Result<(), SessionError> {
    let kept = match kind {
        OutcomeKind::Settled | OutcomeKind::Rejected => MAX_OUTCOME_RECORDS,
        OutcomeKind::Expired | OutcomeKind::DeadLettered => MAX_DEAD_LETTERS,
    };
    connection.execute(
        "DELETE FROM mail_outcomes WHERE outcome = ?1 AND id <= (
             SELECT id FROM mail_outcomes WHERE outcome = ?1
             ORDER BY id DESC LIMIT 1 OFFSET ?2)",
        params![kind.as_str(), to_i64(kept, COUNT_FIELD)?],
    )?;
    Ok(())
}

fn queued_row(row: &Row<'_>) -> Result<QueuedMail, SessionError> {
    let admission = match row.get::<_, Option<String>>(9)? {
        None => None,
        Some(_) => Some(Admission {
            status: parse_column(row, 9, ADMISSION_FIELD)?,
            token: row.get(10)?,
            admitted_ms: from_i64(row.get(11)?, TIME_FIELD)?,
        }),
    };
    Ok(QueuedMail {
        id: row.get(0)?,
        mail: NewMail {
            agent: agent_id(row, 1)?,
            sender_route: row.get(2)?,
            message_id: row.get(3)?,
            delivery: row.get(4)?,
            created_ms: from_i64(row.get(5)?, TIME_FIELD)?,
            expires_ms: from_i64(row.get(6)?, TIME_FIELD)?,
            chain: chain_stamp(row, 12)?,
        },
        attempts: row.get(7)?,
        problem: row.get(8)?,
        admission,
    })
}

/// The chain link `message_id` takes over from the replaced row `row`
/// returns, unless the row has no chain.
fn replaced_link(row: &Row<'_>, message_id: &str) -> Result<Option<MailLink>, SessionError> {
    let Some(stamp) = chain_stamp(row, 2)? else {
        return Ok(None);
    };
    Ok(Some(MailLink {
        recipient: LinkRecipient::Agent(agent_id(row, 0)?),
        sender_route: row.get(1)?,
        message_id: message_id.to_owned(),
        stamp,
        created_ms: from_i64(row.get(4)?, TIME_FIELD)?,
    }))
}

fn outcome_row(row: &Row<'_>) -> Result<MailOutcome, SessionError> {
    Ok(MailOutcome {
        id: row.get(0)?,
        agent: agent_id(row, 1)?,
        sender_route: row.get(2)?,
        message_id: row.get(3)?,
        kind: parse_column(row, 4, OUTCOME_FIELD)?,
        reason: row.get(5)?,
        delivery: row.get(6)?,
        created_ms: from_i64(row.get(7)?, TIME_FIELD)?,
        finished_ms: from_i64(row.get(8)?, TIME_FIELD)?,
        attempts: row.get(9)?,
        chain: chain_stamp(row, 10)?,
    })
}

fn inbox_row(row: &Row<'_>) -> Result<InboxEntry, SessionError> {
    let optional_ms = |index| -> Result<Option<u64>, SessionError> {
        row.get::<_, Option<i64>>(index)?
            .map(|ms| from_i64(ms, TIME_FIELD))
            .transpose()
    };
    Ok(InboxEntry {
        id: row.get(0)?,
        kind: parse_column(row, 1, INBOX_KIND_FIELD)?,
        agent: agent_id(row, 2)?,
        sender_route: row.get(3)?,
        message_id: row.get(4)?,
        delivery: row.get(5)?,
        created_ms: from_i64(row.get(6)?, TIME_FIELD)?,
        expires_ms: optional_ms(7)?,
        finished_ms: optional_ms(8)?,
        attempts: row.get(9)?,
        reason: row.get(10)?,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use rusqlite::params;
    use serde_json::Value;
    use tempfile::{TempDir, tempdir};
    use test_case::test_case;

    use super::{
        Admission, AdmissionStatus, AgentPin, InboxCursor, InboxKind, InboxQuery, MAX_DEAD_LETTERS,
        MailQueue, NewMail, OutcomeKind, Settlement,
    };
    use crate::StateDir;
    use crate::agents::{AgentError, AgentRegistry};
    use crate::chains::{ChainStamp, Chains, LinkRecipient};
    use crate::id::AgentId;
    use crate::mail_events::{EventKind, MailEvents};

    const ALIAS: &str = "ci-watcher";
    const OTHER_ALIAS: &str = "release-watcher";
    const GENERATED_ALIAS: &str = "brave-otter";
    const NODE: &str = "laptop";
    const HUB: &str = "hub";
    const ROUTE: &str = "sender-route";
    const DELIVERY: &str = r#"{"text":"The build failed"}"#;
    const TOKEN: &str = "settle-token";
    const OTHER_TOKEN: &str = "stale-token";
    const PROBLEM: &str = "recipient busy";
    const REASON: &str = "poison delivery";
    const REFUSED: &str = "refused by trigger";
    const NOW: u64 = 1_800_000_000_000;
    const EXPIRES: u64 = NOW + 1_000;
    const PAGE: usize = 2;
    const MESSAGE: &str = "message";
    const CHAIN: &str = "chain";
    const HOP: u32 = 2;

    fn fixture() -> (TempDir, StateDir, MailQueue) {
        let temp = tempdir().unwrap();
        let state = StateDir::from_path(temp.path().to_owned());
        let queue = MailQueue::open(&state).unwrap();
        (temp, state, queue)
    }

    fn pin(queue: &mut MailQueue, alias: &str, generated: bool) -> AgentId {
        let agent = AgentId::generate();
        queue
            .insert_pin(&AgentPin {
                agent,
                alias: alias.into(),
                node: NODE.into(),
                origin_hub: HUB.into(),
                generated,
                created_ms: NOW,
                seen_ms: NOW,
            })
            .unwrap();
        agent
    }

    fn enqueue(queue: &mut MailQueue, agent: AgentId, message: &str) -> i64 {
        queue
            .enqueue(&NewMail {
                agent,
                sender_route: ROUTE.into(),
                message_id: message.into(),
                delivery: DELIVERY.into(),
                created_ms: NOW,
                expires_ms: EXPIRES,
                chain: None,
            })
            .unwrap()
    }

    fn admission(token: &str) -> Admission {
        Admission {
            status: AdmissionStatus::Held,
            token: token.into(),
            admitted_ms: NOW,
        }
    }

    fn query(
        kinds: &[InboxKind],
        agent: Option<AgentId>,
        before: Option<InboxCursor>,
    ) -> InboxQuery {
        InboxQuery {
            kinds: kinds.to_vec(),
            agent,
            before,
            limit: PAGE,
        }
    }

    #[test]
    fn settlement_needs_the_admitted_agent_and_token() {
        let (_temp, _state, mut queue) = fixture();
        let agent = pin(&mut queue, ALIAS, false);
        let stranger = pin(&mut queue, OTHER_ALIAS, false);
        let row = enqueue(&mut queue, agent, "message");
        assert_eq!(
            queue.settle(row, &agent, TOKEN, NOW).unwrap(),
            Settlement::NotAdmitted
        );
        assert!(queue.mark_admitted(row, &admission(OTHER_TOKEN)).unwrap());
        assert!(queue.mark_admitted(row, &admission(TOKEN)).unwrap());
        assert_eq!(
            queue.settle(row, &agent, OTHER_TOKEN, NOW).unwrap(),
            Settlement::Mismatch
        );
        assert_eq!(
            queue.settle(row, &stranger, TOKEN, NOW).unwrap(),
            Settlement::Mismatch
        );
        assert_eq!(
            queue.queued(&agent).unwrap()[0].admission,
            Some(admission(TOKEN))
        );
        assert_eq!(
            queue.settle(row, &agent, TOKEN, NOW).unwrap(),
            Settlement::Settled
        );
        assert!(queue.queued(&agent).unwrap().is_empty());
        let outcome = queue.outcome(row).unwrap().unwrap();
        assert_eq!(
            (outcome.kind, outcome.delivery),
            (OutcomeKind::Settled, None)
        );
        assert_eq!(
            queue.settle(row, &agent, TOKEN, NOW).unwrap(),
            Settlement::AlreadySettled
        );
        assert_eq!(
            queue.settle(row, &stranger, TOKEN, NOW).unwrap(),
            Settlement::Unknown
        );
    }

    #[test]
    fn a_failed_settlement_keeps_the_queued_payload() {
        let (_temp, _state, mut queue) = fixture();
        let agent = pin(&mut queue, ALIAS, false);
        let row = enqueue(&mut queue, agent, "message");
        queue.mark_admitted(row, &admission(TOKEN)).unwrap();
        queue
            .database
            .connection()
            .execute_batch(&format!(
                "CREATE TRIGGER refuse_outcomes BEFORE INSERT ON mail_outcomes
                 BEGIN SELECT RAISE(ABORT, '{REFUSED}'); END;"
            ))
            .unwrap();
        let error = queue.settle(row, &agent, TOKEN, NOW).unwrap_err();
        assert!(error.to_string().contains(REFUSED), "{error}");
        let kept = queue.queued(&agent).unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(
            (kept[0].id, kept[0].mail.delivery.as_str()),
            (row, DELIVERY)
        );
        assert!(queue.outcome(row).unwrap().is_none());
    }

    fn events(state: &StateDir) -> Vec<(EventKind, Value)> {
        MailEvents::open(state)
            .unwrap()
            .after(0, usize::MAX)
            .unwrap()
            .into_iter()
            .map(|logged| {
                (
                    logged.event.kind,
                    serde_json::from_str(&logged.event.body).unwrap(),
                )
            })
            .collect()
    }

    #[test_case(AdmissionStatus::Held, 1; "held")]
    #[test_case(AdmissionStatus::Queued, 0; "queued")]
    fn holding_a_row_appends_one_held_event(status: AdmissionStatus, held: usize) {
        let (_temp, state, mut queue) = fixture();
        let agent = pin(&mut queue, ALIAS, false);
        let row = enqueue(&mut queue, agent, MESSAGE);
        let admitted = Admission {
            status,
            ..admission(TOKEN)
        };
        assert!(queue.note_problem(row, REASON).unwrap());

        assert!(queue.mark_admitted(row, &admitted).unwrap());
        assert!(queue.mark_admitted(row, &admitted).unwrap());

        let events = events(&state);
        assert_eq!(events.len(), held);
        if let Some((kind, body)) = events.first() {
            assert_eq!(*kind, EventKind::Held);
            assert_eq!(body["row"], row);
            assert_eq!(body["message_id"], MESSAGE);
            assert_eq!(body["reason"], Value::Null, "the queue's reason is over");
        }
    }

    #[test]
    fn a_problem_is_news_only_when_its_reason_changes() {
        let (_temp, _state, mut queue) = fixture();
        let agent = pin(&mut queue, ALIAS, false);
        let row = enqueue(&mut queue, agent, MESSAGE);
        assert!(queue.note_problem(row, REASON).unwrap());
        assert!(!queue.note_problem(row, REASON).unwrap());
        assert!(queue.note_problem(row, REFUSED).unwrap());
        queue.mark_admitted(row, &admission(TOKEN)).unwrap();
        assert!(!queue.note_problem(row, REASON).unwrap(), "it is admitted");
    }

    #[test_case(OutcomeKind::Expired; "expired")]
    #[test_case(OutcomeKind::DeadLettered; "dead_lettered")]
    #[test_case(OutcomeKind::Rejected; "rejected")]
    fn giving_up_on_a_row_appends_an_undelivered_event(kind: OutcomeKind) {
        let (_temp, state, mut queue) = fixture();
        let agent = pin(&mut queue, ALIAS, false);
        let row = enqueue(&mut queue, agent, MESSAGE);

        match kind {
            OutcomeKind::Expired => assert_eq!(queue.expire(EXPIRES).unwrap(), 1),
            OutcomeKind::DeadLettered => assert!(queue.dead_letter(row, REASON, NOW).unwrap()),
            _ => assert!(queue.reject(row, REASON, NOW).unwrap()),
        }

        let events = events(&state);
        if kind == OutcomeKind::Rejected {
            assert!(events.is_empty());
            return;
        }
        let [(event, body)] = events.as_slice() else {
            panic!("expected one event, got {events:?}");
        };
        assert_eq!(*event, EventKind::Undelivered);
        assert_eq!(
            (&body["row"], &body["status"]),
            (&row.into(), &kind.as_str().into())
        );
    }

    #[test_case(OutcomeKind::Expired; "expired")]
    #[test_case(OutcomeKind::DeadLettered; "dead_lettered")]
    #[test_case(OutcomeKind::Rejected; "rejected")]
    fn terminal_records_keep_payloads_only_for_the_inbox(kind: OutcomeKind) {
        let (_temp, _state, mut queue) = fixture();
        let agent = pin(&mut queue, ALIAS, false);
        let row = enqueue(&mut queue, agent, "message");
        queue.attempted(row).unwrap();
        match kind {
            OutcomeKind::Expired => assert_eq!(queue.expire(EXPIRES).unwrap(), 1),
            OutcomeKind::DeadLettered => assert!(queue.dead_letter(row, REASON, NOW).unwrap()),
            _ => assert!(queue.reject(row, REASON, NOW).unwrap()),
        }
        assert_eq!(queue.counts(&agent).unwrap().total, 0);
        let outcome = queue.outcome_of(&agent, ROUTE, "message").unwrap().unwrap();
        assert_eq!((outcome.id, outcome.kind, outcome.attempts), (row, kind, 1));
        let listed = queue.inbox(&query(&[], None, None)).unwrap().entries;
        assert_eq!(outcome.delivery.is_some(), kind != OutcomeKind::Rejected);
        assert_eq!(listed.len(), usize::from(kind != OutcomeKind::Rejected));
        if kind == OutcomeKind::Rejected {
            return;
        }
        assert!(queue.requeue(row, EXPIRES + EXPIRES).unwrap());
        let requeued = queue.queued(&agent).unwrap();
        assert_eq!((requeued[0].id, requeued[0].attempts), (row, 1));
        assert!(queue.dead_letter(row, REASON, NOW).unwrap());
        assert!(queue.dismiss(row).unwrap());
        assert!(
            queue
                .inbox(&query(&[], None, None))
                .unwrap()
                .entries
                .is_empty()
        );
    }

    #[test]
    fn dead_letters_past_the_cap_drop_the_oldest() {
        let (_temp, _state, mut queue) = fixture();
        let agent = pin(&mut queue, ALIAS, false);
        let cap = i64::try_from(MAX_DEAD_LETTERS).unwrap();
        queue
            .database
            .connection()
            .execute(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1)
                 INSERT INTO mail_outcomes (id, agent_id, sender_route, message_id, outcome,
                     reason, delivery, created_ms, finished_ms, attempts)
                 SELECT i, ?2, ?3, CAST(i AS TEXT), 'dead_lettered', ?4, ?5, ?6, ?6, 0 FROM n",
                params![cap, agent.to_string(), ROUTE, REASON, DELIVERY, NOW as i64],
            )
            .unwrap();
        queue
            .database
            .connection()
            .execute(
                "INSERT INTO sqlite_sequence (name, seq) VALUES ('mail_queue', ?1)",
                [cap],
            )
            .unwrap();
        let row = enqueue(&mut queue, agent, "message");
        assert!(queue.dead_letter(row, REASON, NOW).unwrap());
        assert!(queue.outcome(1).unwrap().is_none());
        assert!(queue.outcome(2).unwrap().is_some());
        assert!(queue.outcome(row).unwrap().is_some());
        let kept: i64 = queue
            .database
            .connection()
            .query_row("SELECT count(*) FROM mail_outcomes", [], |row| row.get(0))
            .unwrap();
        assert_eq!(kept, cap);
    }

    #[test]
    fn inbox_pages_stay_stable_while_entries_change_kind() {
        let (_temp, _state, mut queue) = fixture();
        let agent = pin(&mut queue, ALIAS, false);
        let other = pin(&mut queue, OTHER_ALIAS, false);
        let held = enqueue(&mut queue, agent, "held");
        queue.mark_admitted(held, &admission(TOKEN)).unwrap();
        let problem = enqueue(&mut queue, other, "problem");
        queue.note_problem(problem, PROBLEM).unwrap();
        enqueue(&mut queue, agent, "quiet");
        let dead = enqueue(&mut queue, other, "dead");
        queue.dead_letter(dead, REASON, NOW).unwrap();
        let later_held = enqueue(&mut queue, agent, "later-held");
        queue.mark_admitted(later_held, &admission(TOKEN)).unwrap();

        let first = queue.inbox(&query(&[], None, None)).unwrap();
        assert_eq!(
            first
                .entries
                .iter()
                .map(|entry| (entry.id, entry.kind))
                .collect::<Vec<_>>(),
            [
                (later_held, InboxKind::Held),
                (dead, InboxKind::DeadLettered)
            ]
        );
        queue.dead_letter(held, REASON, NOW).unwrap();
        let second = queue.inbox(&query(&[], None, first.next)).unwrap();
        assert_eq!(
            second
                .entries
                .iter()
                .map(|entry| (entry.id, entry.kind))
                .collect::<Vec<_>>(),
            [
                (problem, InboxKind::QueueProblem),
                (held, InboxKind::DeadLettered)
            ]
        );
        assert_eq!(second.next, None);
        let seen: HashSet<_> = first
            .entries
            .iter()
            .chain(&second.entries)
            .map(|entry| entry.id)
            .collect();
        assert_eq!(seen.len(), first.entries.len() + second.entries.len());

        let mine = queue
            .inbox(&query(
                &[InboxKind::Held, InboxKind::DeadLettered],
                Some(agent),
                None,
            ))
            .unwrap();
        assert_eq!(
            mine.entries
                .iter()
                .map(|entry| entry.id)
                .collect::<Vec<_>>(),
            [later_held, held]
        );
        queue.mark_admitted(problem, &admission(TOKEN)).unwrap();
        assert!(
            queue
                .inbox(&query(&[InboxKind::QueueProblem], None, None))
                .unwrap()
                .entries
                .is_empty()
        );
    }

    #[test]
    fn pruning_keeps_tombstones_and_the_agents_they_name() {
        let (_temp, state, mut queue) = fixture();
        let retired = pin(&mut queue, ALIAS, true);
        let stale = pin(&mut queue, GENERATED_ALIAS, true);
        let named = pin(&mut queue, OTHER_ALIAS, false);
        AgentRegistry::open(&state)
            .unwrap()
            .retire_alias(ALIAS, NOW)
            .unwrap();
        assert_eq!(queue.prune(NOW + 1).unwrap(), 1);
        assert!(queue.pin(GENERATED_ALIAS).unwrap().is_none());
        assert!(queue.pin(ALIAS).unwrap().is_none());
        assert_eq!(queue.pin(OTHER_ALIAS).unwrap().unwrap().agent, named);
        let registry = AgentRegistry::open(&state).unwrap();
        assert!(registry.agent(&stale).unwrap().is_none());
        assert!(registry.agent(&retired).unwrap().is_some());
        assert!(matches!(
            queue.insert_pin(&AgentPin {
                agent: AgentId::generate(),
                alias: ALIAS.into(),
                node: NODE.into(),
                origin_hub: HUB.into(),
                generated: true,
                created_ms: NOW,
                seen_ms: NOW,
            }),
            Err(AgentError::AliasRetired(_))
        ));
    }

    #[test]
    fn one_message_fans_out_to_one_row_per_agent_with_its_chain() {
        let (_temp, state, mut queue) = fixture();
        let first = pin(&mut queue, ALIAS, false);
        let second = pin(&mut queue, OTHER_ALIAS, false);
        let stamped = |agent| NewMail {
            agent,
            sender_route: ROUTE.into(),
            message_id: MESSAGE.into(),
            delivery: DELIVERY.into(),
            created_ms: NOW,
            expires_ms: EXPIRES,
            chain: Some(ChainStamp {
                chain_id: CHAIN.into(),
                hop: HOP,
            }),
        };
        let first_row = queue.enqueue(&stamped(first)).unwrap();
        let second_row = queue.enqueue(&stamped(second)).unwrap();
        assert_ne!(first_row, second_row);
        assert_eq!(queue.enqueue(&stamped(first)).unwrap(), first_row);
        let chains = Chains::open(&state).unwrap();
        for agent in [first, second] {
            let link = chains
                .linked(&LinkRecipient::Agent(agent), ROUTE, MESSAGE)
                .unwrap()
                .unwrap();
            assert_eq!(Some(link.stamp), stamped(agent).chain);
        }
        assert_eq!(
            queue.queued_id(&second, ROUTE, MESSAGE).unwrap(),
            Some(second_row)
        );
        assert!(queue.dead_letter(first_row, REASON, NOW).unwrap());
        assert_eq!(
            queue
                .outcome_of(&first, ROUTE, MESSAGE)
                .unwrap()
                .unwrap()
                .chain,
            stamped(first).chain
        );
        assert!(queue.outcome_of(&second, ROUTE, MESSAGE).unwrap().is_none());
        assert!(queue.requeue(first_row, EXPIRES).unwrap());
        assert_eq!(queue.queued(&first).unwrap()[0].mail, stamped(first));
    }
}
