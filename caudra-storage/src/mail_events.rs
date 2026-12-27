//! The hub's append-only log of mail events and the durable cursors that
//! subscribe-only ingress tokens read it through. An event is appended in
//! the transaction that makes the change it reports, so the log never
//! shows a change that did not commit. A cursor moves only on an ack that
//! names its current generation; taking a subscription over raises the
//! generation, which fences the stream that held it before.

use std::fmt::{self, Display};
use std::str::FromStr;

use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::StateDir;
use crate::agents::agent_id;
use crate::columns::{UnknownVariant, parse_column, text_enum};
use crate::id::{AgentId, CommissionId, MailTokenId, SpaceId, SubscriptionId};
use crate::mail_ingress::{ScopeKind, TokenScopes};
use crate::sessions::{SessionDatabase, SessionError, deserialize_json, from_i64, to_i64};
use crate::spaces::{self, GENERAL, ItemKind, SpaceTree, split_scoped};

/// Schema 58.
pub(crate) const TABLES: &str = r#"
CREATE TABLE mail_events (
    seq           INTEGER PRIMARY KEY AUTOINCREMENT,
    kind          TEXT NOT NULL,
    topic         TEXT,
    agent_id      TEXT,
    commission_id TEXT,
    chain_id      TEXT,
    body          TEXT NOT NULL,
    created_ms    INTEGER NOT NULL
) STRICT;
CREATE INDEX mail_events_created ON mail_events(created_ms);
CREATE TABLE mail_subscriptions (
    subscription_id TEXT PRIMARY KEY,
    token_id        TEXT NOT NULL REFERENCES mail_tokens(token_id) ON DELETE CASCADE,
    filter          TEXT NOT NULL,
    acked_seq       INTEGER NOT NULL CHECK (acked_seq >= 0),
    generation      INTEGER NOT NULL CHECK (generation >= 1),
    created_ms      INTEGER NOT NULL,
    last_seen_ms    INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
CREATE INDEX mail_subscriptions_token ON mail_subscriptions(token_id);
"#;

pub const MAX_EVENT_BODY_BYTES: usize = 40 * 1024;
/// The start of a topic message's text an event carries.
pub const MAX_EVENT_TEXT_BYTES: usize = 8 * 1024;
pub const MAX_FILTER_BYTES: usize = 4 * 1024;
pub const MAX_SUBSCRIPTIONS_PER_TOKEN: usize = 4;
pub const MAX_EVENT_PAGE: usize = 256;
/// Events kept at most, acknowledged or not.
pub const MAX_EVENTS: usize = 100_000;
/// How long an event every subscription acknowledged is kept.
pub const EVENT_RETENTION_MS: u64 = 7 * 24 * 60 * 60 * 1000;

/// Where the body of an event names an agent besides the one it is filed under.
const PARTY_FIELDS: [&str; 2] = ["requester", "author"];

const EVENT_COLUMNS: &str = "seq, kind, topic, agent_id, commission_id, chain_id, body, created_ms";
const SUBSCRIPTION_COLUMNS: &str =
    "subscription_id, token_id, filter, acked_seq, generation, created_ms, last_seen_ms";
const TIME_FIELD: &str = "mail event time";
const SEQ_FIELD: &str = "mail_events.seq";
const KIND_FIELD: &str = "mail_events.kind";
const COUNT_FIELD: &str = "mail event count";
const GENERATION_FIELD: &str = "mail_subscriptions.generation";
const SCOPES_FIELD: &str = "mail_tokens.scopes";
const ID_FIELD: &str = "mail event id";
const BODY_KIND: &str = "mail event body bytes";
const LONG_FILTER: &str = "subscription filter is too large";

// `commission`: a commission changed, its whole record in the body.
// `commission_note`: an assignee reported on a commission, or guidance
// reached it. `topic`: a message was published on a topic. `held`: mail
// waits for the owner's review. `undelivered`: the hub gave up on mail.
text_enum! {
    EventKind as "mail event kind" {
        Commission = "commission",
        CommissionNote = "commission_note",
        Topic = "topic",
        Held = "held",
        Undelivered = "undelivered",
    }
}

#[derive(Debug, thiserror::Error)]
pub enum MailEventError {
    #[error(transparent)]
    Session(#[from] SessionError),
    #[error("invalid mail event: {0}")]
    Invalid(&'static str),
    #[error("the token is revoked, unknown, or may not subscribe")]
    NotSubscribeToken,
    #[error("a token holds at most {MAX_SUBSCRIPTIONS_PER_TOKEN} subscriptions")]
    TooManySubscriptions,
    #[error("no such subscription for this token")]
    UnknownSubscription,
    #[error("subscription generation {current} is current; the stream was taken over")]
    StaleGeneration { current: u64 },
    #[error("cannot acknowledge event {seq}: the newest event is {last}")]
    AckBeyondLog { seq: u64, last: u64 },
}

impl From<rusqlite::Error> for MailEventError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Session(error.into())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewMailEvent {
    pub kind: EventKind,
    pub topic: Option<String>,
    pub agent: Option<AgentId>,
    pub commission: Option<CommissionId>,
    pub chain_id: Option<String>,
    /// JSON the stream sends as it is, at most [`MAX_EVENT_BODY_BYTES`].
    pub body: String,
    pub created_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailEvent {
    pub seq: u64,
    pub event: NewMailEvent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subscription {
    pub id: SubscriptionId,
    pub token: MailTokenId,
    /// What the stream selects, as its owner wrote it.
    pub filter: String,
    /// The newest event the subscriber acknowledged; the stream resumes after it.
    pub acked_seq: u64,
    pub generation: u64,
    pub created_ms: u64,
    pub last_seen_ms: u64,
}

/// Where a live subscription stands: the stream holding `generation` reads
/// from after `acked_seq`, and the log holds nothing below `floor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    pub generation: u64,
    pub acked_seq: u64,
    pub floor: u64,
}

impl Position {
    /// Whether retention dropped events after `seq`, which a stream that
    /// read up to it reports as `cursor_expired`.
    pub fn expired_after(&self, seq: u64) -> bool {
        self.floor > seq + 1
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pruned {
    pub removed: usize,
    /// The lowest sequence number still held, or the next one when none is.
    pub floor: u64,
}

/// Synchronous operations; callers must keep database work off async executors.
pub struct MailEvents {
    database: SessionDatabase,
}

impl MailEvents {
    pub fn open(state: &StateDir) -> Result<Self, SessionError> {
        Ok(Self {
            database: SessionDatabase::open_state(state)?,
        })
    }

    pub fn append(&self, event: &NewMailEvent) -> Result<u64, SessionError> {
        append(self.database.connection(), event)
    }

    /// Up to `limit` events after `after`, oldest first.
    pub fn after(&self, after: u64, limit: usize) -> Result<Vec<MailEvent>, MailEventError> {
        let mut statement = self.database.connection().prepare_cached(&format!(
            "SELECT {EVENT_COLUMNS} FROM mail_events WHERE seq > ?1 ORDER BY seq LIMIT ?2"
        ))?;
        let mut rows = statement.query(params![
            to_i64(after, SEQ_FIELD)?,
            to_i64(limit.clamp(1, MAX_EVENT_PAGE), COUNT_FIELD)?
        ])?;
        let mut events = Vec::new();
        while let Some(row) = rows.next()? {
            events.push(event_row(row)?);
        }
        Ok(events)
    }

    /// The last sequence examined and the events `space` may read, without
    /// what they say about senders and agents it cannot know of.
    pub fn after_in(
        &self,
        space: SpaceId,
        after: u64,
        limit: usize,
    ) -> Result<(Option<u64>, Vec<MailEvent>), MailEventError> {
        let events = self.after(after, limit)?;
        let last = events.last().map(|event| event.seq);
        let db = self.database.connection();
        let tree = spaces::tree(db)?;
        if !tree.is_divided() {
            return Ok((last, events));
        }
        let mut shown = Vec::new();
        for mut logged in events {
            let event = &mut logged.event;
            let Ok(mut body) = serde_json::from_str::<Map<String, Value>>(&event.body) else {
                continue;
            };
            if let Some(topic) = &mut event.topic {
                if tree.access(space, ItemKind::Topic, topic).is_none() {
                    continue;
                }
                *topic = split_scoped(topic).1.to_owned();
                if sent_from(db, &body)? != Some(space) {
                    body.remove("sender");
                }
            } else if let Some(assignee) = event.agent {
                if works_in(db, &tree, &assignee.to_string())?.0 != Some(space) {
                    continue;
                }
                hide_parties(db, &tree, space, &mut body)?;
            } else {
                continue;
            }
            event.body = Value::Object(body).to_string();
            shown.push(logged);
        }
        Ok((last, shown))
    }

    /// Drops the subscriptions of revoked tokens, then the events past
    /// retention that every subscription acknowledged, and the oldest past
    /// [`MAX_EVENTS`] whether acknowledged or not, answering the retained floor. A subscription the cap passed resumes
    /// to `cursor_expired`.
    pub fn prune(&mut self, now_ms: u64) -> Result<Pruned, MailEventError> {
        self.prune_to(now_ms, MAX_EVENTS)
    }

    /// [`Self::prune`] under a cap of `max_events`.
    pub fn prune_to(&mut self, now_ms: u64, max_events: usize) -> Result<Pruned, MailEventError> {
        let transaction = self.immediate()?;
        transaction.execute(
            "DELETE FROM mail_subscriptions WHERE token_id IN (
                 SELECT token_id FROM mail_tokens WHERE revoked_ms IS NOT NULL)",
            [],
        )?;
        let mut removed = transaction.execute(
            "DELETE FROM mail_events WHERE created_ms < ?1
                 AND seq <= coalesce((SELECT min(acked_seq) FROM mail_subscriptions), seq)",
            [to_i64(
                now_ms.saturating_sub(EVENT_RETENTION_MS),
                TIME_FIELD,
            )?],
        )?;
        removed += transaction.execute(
            "DELETE FROM mail_events WHERE seq <= (
                 SELECT seq FROM mail_events ORDER BY seq DESC LIMIT 1 OFFSET ?1)",
            [to_i64(max_events, COUNT_FIELD)?],
        )?;
        let floor = floor(&transaction)?;
        transaction.commit()?;
        Ok(Pruned { removed, floor })
    }

    /// Opens a subscription for `token` that starts after the newest event.
    pub fn subscribe(
        &mut self,
        token: &MailTokenId,
        filter: &str,
        now_ms: u64,
    ) -> Result<Subscription, MailEventError> {
        if filter.len() > MAX_FILTER_BYTES {
            return Err(MailEventError::Invalid(LONG_FILTER));
        }
        let transaction = self.immediate()?;
        let scopes = transaction
            .query_row(
                "SELECT scopes FROM mail_tokens WHERE token_id = ?1 AND revoked_ms IS NULL",
                [token.to_string()],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        let may_subscribe = scopes
            .map(|scopes| deserialize_json::<TokenScopes>(&scopes, SCOPES_FIELD))
            .transpose()?
            .is_some_and(|scopes| scopes.kind == ScopeKind::Subscribe);
        if !may_subscribe {
            return Err(MailEventError::NotSubscribeToken);
        }
        let held: i64 = transaction.query_row(
            "SELECT count(*) FROM mail_subscriptions WHERE token_id = ?1",
            [token.to_string()],
            |row| row.get(0),
        )?;
        if held >= to_i64(MAX_SUBSCRIPTIONS_PER_TOKEN, COUNT_FIELD)? {
            return Err(MailEventError::TooManySubscriptions);
        }
        let subscription = Subscription {
            id: SubscriptionId::generate(),
            token: *token,
            filter: filter.to_owned(),
            acked_seq: last_seq(&transaction)?,
            generation: 1,
            created_ms: now_ms,
            last_seen_ms: now_ms,
        };
        transaction.execute(
            &format!(
                "INSERT INTO mail_subscriptions ({SUBSCRIPTION_COLUMNS})
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)"
            ),
            params![
                subscription.id.to_string(),
                token.to_string(),
                filter,
                to_i64(subscription.acked_seq, SEQ_FIELD)?,
                to_i64(subscription.generation, GENERATION_FIELD)?,
                to_i64(now_ms, TIME_FIELD)?,
            ],
        )?;
        transaction.commit()?;
        Ok(subscription)
    }

    /// Hands the subscription to a new stream under the next generation,
    /// fencing every stream that held an older one, with the space its token
    /// is for in that generation.
    pub fn take_over(
        &mut self,
        id: &SubscriptionId,
        token: &MailTokenId,
        now_ms: u64,
    ) -> Result<(Subscription, SpaceId), MailEventError> {
        let mut statement = self.database.connection().prepare_cached(&format!(
            "UPDATE mail_subscriptions SET generation = generation + 1, last_seen_ms = ?3
             WHERE subscription_id = ?1 AND token_id = ?2 RETURNING {SUBSCRIPTION_COLUMNS},
             (SELECT coalesce(scopes ->> '$.space', ?4) FROM mail_tokens WHERE token_id = ?2)"
        ))?;
        let mut rows = statement.query(params![
            id.to_string(),
            token.to_string(),
            to_i64(now_ms, TIME_FIELD)?,
            GENERAL.to_string()
        ])?;
        let row = rows.next()?.ok_or(MailEventError::UnknownSubscription)?;
        Ok((subscription_row(row)?, parsed(row, 7)?))
    }

    /// Moves the cursor up to `seq` for the stream holding `generation`,
    /// answering where it stands. An ack at or behind it changes nothing.
    pub fn ack(
        &mut self,
        id: &SubscriptionId,
        token: &MailTokenId,
        generation: u64,
        seq: u64,
        now_ms: u64,
    ) -> Result<u64, MailEventError> {
        let transaction = self.immediate()?;
        let current = subscription_on(&transaction, id, token)?;
        if current.generation != generation {
            return Err(MailEventError::StaleGeneration {
                current: current.generation,
            });
        }
        let last = last_seq(&transaction)?;
        if seq > last {
            return Err(MailEventError::AckBeyondLog { seq, last });
        }
        let acked = current.acked_seq.max(seq);
        transaction.execute(
            "UPDATE mail_subscriptions SET acked_seq = ?2, last_seen_ms = ?3
             WHERE subscription_id = ?1",
            params![
                id.to_string(),
                to_i64(acked, SEQ_FIELD)?,
                to_i64(now_ms, TIME_FIELD)?
            ],
        )?;
        transaction.commit()?;
        Ok(acked)
    }

    /// Where `id` stands, or `None` once it or its token is gone.
    pub fn position(
        &mut self,
        id: &SubscriptionId,
        token: &MailTokenId,
    ) -> Result<Option<Position>, MailEventError> {
        let transaction = self
            .database
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Deferred)?;
        let held = transaction
            .query_row(
                "SELECT s.generation, s.acked_seq FROM mail_subscriptions s
                 JOIN mail_tokens t ON t.token_id = s.token_id
                 WHERE s.subscription_id = ?1 AND s.token_id = ?2 AND t.revoked_ms IS NULL",
                params![id.to_string(), token.to_string()],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )
            .optional()?;
        let Some((generation, acked_seq)) = held else {
            return Ok(None);
        };
        let position = Position {
            generation: from_i64(generation, GENERATION_FIELD)?,
            acked_seq: from_i64(acked_seq, SEQ_FIELD)?,
            floor: floor(&transaction)?,
        };
        transaction.commit()?;
        Ok(Some(position))
    }

    pub fn subscriptions(&self, token: &MailTokenId) -> Result<Vec<Subscription>, MailEventError> {
        let mut statement = self.database.connection().prepare_cached(&format!(
            "SELECT {SUBSCRIPTION_COLUMNS} FROM mail_subscriptions
             WHERE token_id = ?1 ORDER BY created_ms, subscription_id"
        ))?;
        let mut rows = statement.query([token.to_string()])?;
        let mut subscriptions = Vec::new();
        while let Some(row) = rows.next()? {
            subscriptions.push(subscription_row(row)?);
        }
        Ok(subscriptions)
    }

    pub fn unsubscribe(
        &self,
        id: &SubscriptionId,
        token: &MailTokenId,
    ) -> Result<bool, MailEventError> {
        Ok(self.database.connection().execute(
            "DELETE FROM mail_subscriptions WHERE subscription_id = ?1 AND token_id = ?2",
            params![id.to_string(), token.to_string()],
        )? > 0)
    }

    fn immediate(&mut self) -> Result<Transaction<'_>, MailEventError> {
        Ok(self
            .database
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?)
    }
}

/// Appends `event` on `connection`, inside whatever transaction the caller
/// holds, answering its sequence number.
pub(crate) fn append(connection: &Connection, event: &NewMailEvent) -> Result<u64, SessionError> {
    if event.body.len() > MAX_EVENT_BODY_BYTES {
        return Err(SessionError::LimitExceeded {
            kind: BODY_KIND,
            actual: event.body.len(),
            maximum: MAX_EVENT_BODY_BYTES,
        });
    }
    let seq: i64 = connection.query_row(
        &format!(
            "INSERT INTO mail_events ({EVENT_COLUMNS})
             VALUES (NULL, ?1, ?2, ?3, ?4, ?5, ?6, ?7) RETURNING seq"
        ),
        params![
            event.kind.as_str(),
            event.topic,
            event.agent.map(|agent| agent.to_string()),
            event.commission.map(|commission| commission.to_string()),
            event.chain_id,
            event.body,
            to_i64(event.created_ms, TIME_FIELD)?,
        ],
        |row| row.get(0),
    )?;
    from_i64(seq, SEQ_FIELD)
}

/// The space the topic message an event reports was sent from, unless
/// retention dropped it.
fn sent_from(
    connection: &Connection,
    body: &Map<String, Value>,
) -> Result<Option<SpaceId>, SessionError> {
    connection
        .prepare_cached("SELECT coalesce(space_id, ?2) FROM messages WHERE seq = ?1")?
        .query_row(
            params![
                body.get("message").and_then(Value::as_i64),
                GENERAL.to_string()
            ],
            |row| Ok(parsed(row, 0)),
        )
        .optional()?
        .transpose()
}

/// The space `agent` works in, and whether it is persistent, so that another
/// space may share it. A name of an agent that is no longer known has none.
fn works_in(
    connection: &Connection,
    tree: &SpaceTree,
    agent: &str,
) -> Result<(Option<SpaceId>, bool), SessionError> {
    let known = connection
        .prepare_cached(
            "SELECT persistent, alias FROM agents LEFT JOIN agent_aliases USING(agent_id)
             WHERE agent_id = ?1 ORDER BY generation DESC LIMIT 1",
        )?
        .query_row([agent], |row| {
            Ok((row.get::<_, bool>(0)?, row.get::<_, Option<String>>(1)?))
        })
        .optional()?;
    Ok(match known {
        Some((true, _)) => (Some(tree.home(ItemKind::Agent, agent)), true),
        Some((false, alias)) => (alias.map(|alias| split_scoped(&alias).0), false),
        None => (None, false),
    })
}

/// Drops from the `body` of an event about a commission the agents `space`
/// cannot know of, and where a request from another space came from.
fn hide_parties(
    connection: &Connection,
    tree: &SpaceTree,
    space: SpaceId,
    body: &mut Map<String, Value>,
) -> Result<(), SessionError> {
    for field in PARTY_FIELDS {
        let Some(agent) = body.get(field).and_then(Value::as_str) else {
            continue;
        };
        let (home, persistent) = works_in(connection, tree, agent)?;
        if home == Some(space) {
            continue;
        }
        let shared = persistent && tree.access(space, ItemKind::Agent, agent).is_some();
        if !shared {
            body.remove(field);
        }
        body.remove("requester_route");
    }
    Ok(())
}

/// The newest sequence number ever handed out, kept by AUTOINCREMENT even
/// once its event is pruned.
fn last_seq(connection: &Connection) -> Result<u64, MailEventError> {
    let last: i64 = connection.query_row(
        "SELECT coalesce((SELECT seq FROM sqlite_sequence WHERE name = 'mail_events'), 0)",
        [],
        |row| row.get(0),
    )?;
    Ok(from_i64(last, SEQ_FIELD)?)
}

fn floor(connection: &Connection) -> Result<u64, MailEventError> {
    let lowest: Option<i64> =
        connection.query_row("SELECT min(seq) FROM mail_events", [], |row| row.get(0))?;
    match lowest {
        Some(lowest) => Ok(from_i64(lowest, SEQ_FIELD)?),
        None => Ok(last_seq(connection)? + 1),
    }
}

fn subscription_on(
    connection: &Connection,
    id: &SubscriptionId,
    token: &MailTokenId,
) -> Result<Subscription, MailEventError> {
    connection
        .query_row(
            &format!(
                "SELECT {SUBSCRIPTION_COLUMNS} FROM mail_subscriptions
                 WHERE subscription_id = ?1 AND token_id = ?2"
            ),
            params![id.to_string(), token.to_string()],
            |row| Ok(subscription_row(row)),
        )
        .optional()?
        .transpose()?
        .ok_or(MailEventError::UnknownSubscription)
}

fn parsed<T: FromStr>(row: &Row<'_>, column: usize) -> Result<T, SessionError>
where
    T::Err: Display,
{
    row.get::<_, String>(column)?
        .parse()
        .map_err(|error: T::Err| SessionError::CorruptDatabaseValue {
            field: ID_FIELD,
            reason: error.to_string(),
        })
}

fn event_row(row: &Row<'_>) -> Result<MailEvent, SessionError> {
    let agent = row
        .get::<_, Option<String>>(3)?
        .map(|_| agent_id(row, 3))
        .transpose()?;
    let commission = row
        .get::<_, Option<String>>(4)?
        .map(|_| parsed(row, 4))
        .transpose()?;
    Ok(MailEvent {
        seq: from_i64(row.get(0)?, SEQ_FIELD)?,
        event: NewMailEvent {
            kind: parse_column(row, 1, KIND_FIELD)?,
            topic: row.get(2)?,
            agent,
            commission,
            chain_id: row.get(5)?,
            body: row.get(6)?,
            created_ms: from_i64(row.get(7)?, TIME_FIELD)?,
        },
    })
}

fn subscription_row(row: &Row<'_>) -> Result<Subscription, SessionError> {
    Ok(Subscription {
        id: parsed(row, 0)?,
        token: parsed(row, 1)?,
        filter: row.get(2)?,
        acked_seq: from_i64(row.get(3)?, SEQ_FIELD)?,
        generation: from_i64(row.get(4)?, GENERATION_FIELD)?,
        created_ms: from_i64(row.get(5)?, TIME_FIELD)?,
        last_seen_ms: from_i64(row.get(6)?, TIME_FIELD)?,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Barrier};
    use std::thread;

    use tempfile::{TempDir, tempdir};
    use test_case::test_case;

    use super::{
        EVENT_RETENTION_MS, EventKind, MAX_SUBSCRIPTIONS_PER_TOKEN, MailEventError, MailEvents,
        NewMailEvent,
    };
    use crate::StateDir;
    use crate::id::{MailTokenId, SpaceId};
    use crate::mail_ingress::{
        IngressTokens, NewIngressToken, ScopeKind, SecretHash, TokenLimits, TokenPolicy,
        TokenScopes,
    };
    use crate::sessions::SessionDatabase;
    use crate::spaces::GENERAL;

    const NOW_MS: u64 = 1_800_000_000_000;
    const BODY: &str = r#"{"state":"accepted"}"#;
    const FILTER: &str = r#"{"kinds":["commission"]}"#;
    const LABEL: &str = "dashboard";
    const APPENDERS: usize = 2;
    const EVENTS_EACH: usize = 20;

    fn fixture(kind: ScopeKind) -> (TempDir, StateDir, MailEvents, MailTokenId) {
        let temp = tempdir().unwrap();
        let state = StateDir::from_path(temp.path().to_owned());
        let token = token(&state, None, kind);
        let events = MailEvents::open(&state).unwrap();
        (temp, state, events, token)
    }

    fn token(state: &StateDir, space: Option<SpaceId>, kind: ScopeKind) -> MailTokenId {
        let new = NewIngressToken {
            signed: false,
            label: LABEL.into(),
            scopes: TokenScopes {
                space,
                kind,
                ..TokenScopes::default()
            },
            policy: TokenPolicy::Hold,
            limits: TokenLimits {
                rate_per_minute: 1,
                daily_messages: 1,
                daily_bytes: 1,
                daily_micros: None,
            },
        };
        let secret = SecretHash::of(&format!("{space:?}"));
        let tokens = IngressTokens::open(state).unwrap();
        tokens.create(&new, &secret, NOW_MS).unwrap().id
    }

    fn event(created_ms: u64) -> NewMailEvent {
        NewMailEvent {
            kind: EventKind::Commission,
            topic: None,
            agent: None,
            commission: None,
            chain_id: None,
            body: BODY.into(),
            created_ms,
        }
    }

    #[test]
    fn appends_on_separate_connections_take_increasing_seqs_in_commit_order() {
        let (_temp, state, events, _) = fixture(ScopeKind::Subscribe);
        let barrier = Arc::new(Barrier::new(APPENDERS));

        let appended: Vec<Vec<u64>> = (0..APPENDERS)
            .map(|_| {
                let state = state.clone();
                let barrier = Arc::clone(&barrier);
                thread::spawn(move || {
                    let events = MailEvents::open(&state).unwrap();
                    barrier.wait();
                    (0..EVENTS_EACH)
                        .map(|_| events.append(&event(NOW_MS)).unwrap())
                        .collect()
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();

        let logged: Vec<u64> = events
            .after(0, usize::MAX)
            .unwrap()
            .into_iter()
            .map(|logged| logged.seq)
            .collect();
        assert_eq!(
            logged,
            (1..=(APPENDERS * EVENTS_EACH) as u64).collect::<Vec<_>>()
        );
        for seqs in appended {
            assert!(
                seqs.is_sorted(),
                "one connection's appends kept their order"
            );
        }
    }

    #[test_case(ScopeKind::Send; "send_token")]
    #[test_case(ScopeKind::Subscribe; "subscribe_token")]
    fn only_subscribe_tokens_subscribe_and_at_most_four_times(kind: ScopeKind) {
        let (_temp, _state, mut events, token) = fixture(kind);
        if kind == ScopeKind::Send {
            assert!(matches!(
                events.subscribe(&token, FILTER, NOW_MS),
                Err(MailEventError::NotSubscribeToken)
            ));
            return;
        }
        for _ in 0..MAX_SUBSCRIPTIONS_PER_TOKEN {
            events.subscribe(&token, FILTER, NOW_MS).unwrap();
        }

        assert!(matches!(
            events.subscribe(&token, FILTER, NOW_MS),
            Err(MailEventError::TooManySubscriptions)
        ));
        assert_eq!(
            events.subscriptions(&token).unwrap().len(),
            MAX_SUBSCRIPTIONS_PER_TOKEN
        );
    }

    #[test]
    fn acks_only_move_the_cursor_forward_within_the_log() {
        let (_temp, _state, mut events, token) = fixture(ScopeKind::Subscribe);
        events.append(&event(NOW_MS)).unwrap();
        let subscription = events.subscribe(&token, FILTER, NOW_MS).unwrap();
        let (id, generation) = (subscription.id, subscription.generation);
        let second = events.append(&event(NOW_MS)).unwrap();
        let third = events.append(&event(NOW_MS)).unwrap();

        assert_eq!(subscription.acked_seq, second - 1);
        assert_eq!(
            events.ack(&id, &token, generation, third, NOW_MS).unwrap(),
            third
        );
        assert_eq!(
            events.ack(&id, &token, generation, second, NOW_MS).unwrap(),
            third
        );
        assert!(matches!(
            events.ack(&id, &token, generation, third + 1, NOW_MS),
            Err(MailEventError::AckBeyondLog { .. })
        ));
        let position = events.position(&id, &token).unwrap().unwrap();
        assert_eq!(position.acked_seq, third);
        assert!(!position.expired_after(position.acked_seq));
    }

    #[test]
    fn a_revoked_token_holds_no_position() {
        let (_temp, state, mut events, token) = fixture(ScopeKind::Subscribe);
        let subscription = events.subscribe(&token, FILTER, NOW_MS).unwrap();

        IngressTokens::open(&state)
            .unwrap()
            .revoke(&token, NOW_MS)
            .unwrap();

        assert_eq!(events.position(&subscription.id, &token).unwrap(), None);
    }

    #[test]
    fn a_revoked_tokens_subscription_holds_no_event_past_retention() {
        let (_temp, state, mut events, token) = fixture(ScopeKind::Subscribe);
        events.subscribe(&token, FILTER, NOW_MS).unwrap();
        events.append(&event(NOW_MS)).unwrap();
        IngressTokens::open(&state)
            .unwrap()
            .revoke(&token, NOW_MS)
            .unwrap();

        let pruned = events.prune(NOW_MS + EVENT_RETENTION_MS + 1).unwrap();

        assert_eq!(pruned.removed, 1);
        assert!(events.subscriptions(&token).unwrap().is_empty());
    }

    #[test]
    fn a_takeover_fences_the_stream_that_held_the_subscription() {
        let (_temp, _state, mut events, token) = fixture(ScopeKind::Subscribe);
        let subscription = events.subscribe(&token, FILTER, NOW_MS).unwrap();
        let seq = events.append(&event(NOW_MS)).unwrap();

        let (taken, _) = events.take_over(&subscription.id, &token, NOW_MS).unwrap();

        assert_eq!(taken.generation, subscription.generation + 1);
        assert!(matches!(
            events.ack(&subscription.id, &token, subscription.generation, seq, NOW_MS),
            Err(MailEventError::StaleGeneration { current }) if current == taken.generation
        ));
        assert_eq!(
            events
                .ack(&subscription.id, &token, taken.generation, seq, NOW_MS)
                .unwrap(),
            seq
        );
    }

    #[test]
    fn a_takeover_names_the_space_its_token_is_for_by_then() {
        let (_temp, state, mut events, general) = fixture(ScopeKind::Subscribe);
        let database = SessionDatabase::open_state(&state).unwrap();
        let spaces = database.spaces();
        let [doomed, heir] = ["Doomed", "Heir"].map(|name| spaces.made(name));
        let private = token(&state, Some(doomed), ScopeKind::Subscribe);
        let mut space_of = |token| {
            let subscription = events.subscribe(token, FILTER, NOW_MS).unwrap();
            let taken = events.take_over(&subscription.id, token, NOW_MS);
            taken.unwrap().1
        };
        assert_eq!(space_of(&general), GENERAL);
        assert_eq!(space_of(&private), doomed);

        spaces.delete(doomed, heir, LABEL).unwrap();

        assert_eq!(space_of(&private), heir);
    }

    #[test_case(false, 0; "unacked_events_kept")]
    #[test_case(true, 2; "acked_events_pruned")]
    fn retention_prunes_only_what_every_subscription_acknowledged(acked: bool, removed: usize) {
        let (_temp, _state, mut events, token) = fixture(ScopeKind::Subscribe);
        let subscription = events.subscribe(&token, FILTER, NOW_MS).unwrap();
        let first = events.append(&event(NOW_MS)).unwrap();
        let second = events.append(&event(NOW_MS)).unwrap();
        if acked {
            events
                .ack(
                    &subscription.id,
                    &token,
                    subscription.generation,
                    second,
                    NOW_MS,
                )
                .unwrap();
        }
        let later = NOW_MS + EVENT_RETENTION_MS + 1;

        let pruned = events.prune(later).unwrap();

        assert_eq!(pruned.removed, removed);
        assert_eq!(pruned.floor, if acked { second + 1 } else { first });
        let position = events.position(&subscription.id, &token).unwrap().unwrap();
        assert!(!position.expired_after(position.acked_seq));
        let next = events.append(&event(later)).unwrap();
        assert_eq!(next, second + 1, "pruning never hands a seq out again");
    }

    #[test]
    fn the_cap_prunes_past_an_unacknowledged_cursor() {
        let (_temp, _state, mut events, token) = fixture(ScopeKind::Subscribe);
        let subscription = events.subscribe(&token, FILTER, NOW_MS).unwrap();
        events.append(&event(NOW_MS)).unwrap();
        let second = events.append(&event(NOW_MS)).unwrap();

        let pruned = events.prune_to(NOW_MS, 1).unwrap();

        assert_eq!((pruned.removed, pruned.floor), (1, second));
        let position = events.position(&subscription.id, &token).unwrap().unwrap();
        assert!(position.expired_after(position.acked_seq));
    }
}
