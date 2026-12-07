//! Causality and spend for agent mail on the hub: what the hub forwarded or
//! queued to whom under which chain, each chain's running cost, and every
//! agent's daily spend. A spend report is keyed by the turn that incurred
//! it, so a report repeated after a reconnect is charged once.

use std::fmt;
use std::str::FromStr;

use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::StateDir;
use crate::agents::agent_id;
use crate::columns::{UnknownVariant, parse_column, text_enum};
use crate::id::AgentId;
use crate::sessions::{SessionDatabase, SessionError, from_i64, to_i64};

/// Schema 58.
pub(crate) const TABLES: &str = r#"
CREATE TABLE mail_links (
    recipient_kind TEXT NOT NULL CHECK (recipient_kind IN ('agent', 'session')),
    recipient      TEXT NOT NULL,
    sender_route   TEXT NOT NULL,
    message_id     TEXT NOT NULL,
    chain_id       TEXT NOT NULL,
    hop            INTEGER NOT NULL CHECK (hop >= 0),
    created_ms     INTEGER NOT NULL,
    PRIMARY KEY (recipient_kind, recipient, sender_route, message_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX mail_links_created ON mail_links(created_ms);
CREATE INDEX mail_links_message ON mail_links(sender_route, message_id);
CREATE TABLE chains (
    chain_id     TEXT PRIMARY KEY,
    root_ms      INTEGER NOT NULL,
    spent_micros INTEGER NOT NULL CHECK (spent_micros >= 0),
    turns        INTEGER NOT NULL CHECK (turns >= 0),
    stopped      TEXT,
    root_token   TEXT
) STRICT, WITHOUT ROWID;
CREATE INDEX chains_root ON chains(root_ms);
CREATE TABLE agent_spend (
    agent_id TEXT NOT NULL,
    day      INTEGER NOT NULL,
    micros   INTEGER NOT NULL CHECK (micros >= 0),
    turns    INTEGER NOT NULL CHECK (turns >= 0),
    PRIMARY KEY (agent_id, day)
) STRICT, WITHOUT ROWID;
CREATE INDEX agent_spend_day ON agent_spend(day);
CREATE TABLE token_spend (
    token_id TEXT NOT NULL,
    day      INTEGER NOT NULL,
    micros   INTEGER NOT NULL CHECK (micros >= 0),
    turns    INTEGER NOT NULL CHECK (turns >= 0),
    PRIMARY KEY (token_id, day)
) STRICT, WITHOUT ROWID;
CREATE INDEX token_spend_day ON token_spend(day);
CREATE TABLE spend_reports (
    turn_key    TEXT PRIMARY KEY,
    agent_id    TEXT,
    chain_id    TEXT,
    micros      INTEGER NOT NULL CHECK (micros >= 0),
    turns       INTEGER NOT NULL CHECK (turns >= 0),
    reported_ms INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
CREATE INDEX spend_reports_reported ON spend_reports(reported_ms);
"#;

pub const MAX_CHAIN_ID_BYTES: usize = 128;
pub const MAX_TURN_KEY_BYTES: usize = 256;
/// What follows the node that reported a turn in the hub's key for it:
/// `<node>/<turn>`.
pub const TURN_KEY_NODE_SEPARATOR: char = '/';
pub const MAX_STOP_REASON_BYTES: usize = 1024;
/// How long a link answers which chain a message belongs to. Longer than
/// the hub keeps queued mail, so a late reply still finds its cause.
pub const LINK_RETENTION_MS: u64 = 30 * DAY_MS;
pub const MAX_LINKS: usize = 200_000;
pub const CHAIN_RETENTION_MS: u64 = 30 * DAY_MS;
pub const MAX_CHAINS: usize = 100_000;
/// Days of per-agent spend kept, today included.
pub const SPEND_DAYS_KEPT: u64 = 35;
/// How long a turn key dedupes its report: as long as a receiver retries.
pub const REPORT_RETENTION_MS: u64 = 8 * DAY_MS;
pub const MAX_SPEND_REPORTS: usize = 100_000;
pub const DAY_MS: u64 = 24 * 60 * 60 * 1000;
pub const MICROS_PER_USD: f64 = 1_000_000.0;
const PAUSED_KEY: &str = "mail.paused";

const TIME_FIELD: &str = "chain time";
const COUNT_FIELD: &str = "chain count";
const SPEND_FIELD: &str = "chain spend";
const HOP_FIELD: &str = "mail_links.hop";
const KIND_FIELD: &str = "mail_links.recipient_kind";
const EMPTY_CHAIN_ID: &str = "chain id is empty";
const LONG_CHAIN_ID: &str = "chain id is too long";
const EMPTY_TURN_KEY: &str = "turn key is empty";
const LONG_TURN_KEY: &str = "turn key is too long";
const LONG_STOP_REASON: &str = "stop reason is too long";

text_enum! {
    RecipientKind as "mail link recipient kind" {
        Agent = "agent",
        Session = "session",
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ChainError {
    #[error(transparent)]
    Session(#[from] SessionError),
    #[error("invalid chain record: {0}")]
    Invalid(&'static str),
}

impl From<rusqlite::Error> for ChainError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Session(error.into())
    }
}

/// Where a message sits in a chain of agent turns: the chain it belongs to
/// and how many forwards separate it from the chain's root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChainStamp {
    pub chain_id: String,
    pub hop: u32,
}

/// Who received a message: a hub agent, or a live session that is none.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkRecipient {
    Agent(AgentId),
    Session(String),
}

impl LinkRecipient {
    fn kind(&self) -> RecipientKind {
        match self {
            Self::Agent(_) => RecipientKind::Agent,
            Self::Session(_) => RecipientKind::Session,
        }
    }

    fn key(&self) -> String {
        match self {
            Self::Agent(agent) => agent.to_string(),
            Self::Session(session) => session.clone(),
        }
    }
}

/// A message the hub forwarded or queued to `recipient`, with the chain
/// position it stamped on it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailLink {
    pub recipient: LinkRecipient,
    pub sender_route: String,
    pub message_id: String,
    pub stamp: ChainStamp,
    pub created_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chain {
    pub chain_id: String,
    pub root_ms: u64,
    pub spent_micros: u64,
    pub turns: u64,
    /// Why the chain was stopped; a stopped chain wakes no one.
    pub stopped: Option<String>,
    /// The ingress token whose message started the chain, which its spend
    /// is charged to as well.
    pub root_token: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Spend {
    pub micros: u64,
    pub turns: u64,
}

/// What one turn cost, charged to the agent that took it, its chain, and
/// the ingress token that started the chain. A session that runs as no
/// agent charges its chain alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpendReport {
    pub turn_key: String,
    pub agent: Option<AgentId>,
    pub chain_id: Option<String>,
    pub spend: Spend,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Charge {
    Charged,
    /// The turn key was reported before; nothing was charged again.
    Duplicate,
}

/// Synchronous operations; callers must keep database work off async executors.
pub struct Chains {
    database: SessionDatabase,
}

impl Chains {
    pub fn open(state: &StateDir) -> Result<Self, SessionError> {
        Ok(Self {
            database: SessionDatabase::open_state(state)?,
        })
    }

    /// Records `link` unless the recipient already has one for the same
    /// message, answering the link that holds. The first stamp wins.
    pub fn link(&mut self, link: &MailLink) -> Result<MailLink, ChainError> {
        let transaction = self
            .database
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let held = link_on(&transaction, link)?;
        transaction.commit()?;
        Ok(held)
    }

    /// The chain position `recipient` received the message under.
    pub fn linked(
        &self,
        recipient: &LinkRecipient,
        sender_route: &str,
        message_id: &str,
    ) -> Result<Option<MailLink>, ChainError> {
        linked_on(
            self.database.connection(),
            recipient,
            sender_route,
            message_id,
        )
    }

    /// Whether the hub gave the message to any recipient it still links.
    pub fn delivered(&self, sender_route: &str, message_id: &str) -> Result<bool, ChainError> {
        Ok(self.database.connection().query_row(
            "SELECT EXISTS (SELECT 1 FROM mail_links WHERE sender_route = ?1 AND message_id = ?2)",
            params![sender_route, message_id],
            |row| row.get(0),
        )?)
    }

    pub fn chain(&self, chain_id: &str) -> Result<Option<Chain>, ChainError> {
        Ok(self
            .database
            .connection()
            .query_row(
                "SELECT chain_id, root_ms, spent_micros, turns, stopped, root_token FROM chains
                 WHERE chain_id = ?1",
                [chain_id],
                |row| Ok(chain_row(row)),
            )
            .optional()?
            .transpose()?)
    }

    /// Stops a chain, keeping the first reason. Answers whether it was running.
    pub fn stop(&self, chain_id: &str, reason: &str) -> Result<bool, ChainError> {
        if reason.len() > MAX_STOP_REASON_BYTES {
            return Err(ChainError::Invalid(LONG_STOP_REASON));
        }
        Ok(self.database.connection().execute(
            "UPDATE chains SET stopped = ?2 WHERE chain_id = ?1 AND stopped IS NULL",
            params![chain_id, reason],
        )? > 0)
    }

    /// Records that a message posted with the ingress token `token` started
    /// `chain_id`, so the chain's spend is charged to the token too. The
    /// first token holds.
    pub fn root_token(&self, chain_id: &str, token: &str, now_ms: u64) -> Result<(), ChainError> {
        validate_chain_id(chain_id)?;
        self.database.connection().execute(
            "INSERT INTO chains (chain_id, root_ms, spent_micros, turns, root_token)
             VALUES (?1, ?2, 0, 0, ?3)
             ON CONFLICT (chain_id) DO UPDATE SET
                 root_token = COALESCE(chains.root_token, excluded.root_token)",
            params![chain_id, to_i64(now_ms, TIME_FIELD)?, token],
        )?;
        Ok(())
    }

    /// Charges `report` to its agent's day and its chain, once per turn key.
    pub fn report(&mut self, report: &SpendReport, now_ms: u64) -> Result<Charge, ChainError> {
        validate_turn_key(&report.turn_key)?;
        if let Some(chain_id) = &report.chain_id {
            validate_chain_id(chain_id)?;
        }
        let now = to_i64(now_ms, TIME_FIELD)?;
        let micros = to_i64(report.spend.micros, SPEND_FIELD)?;
        let turns = to_i64(report.spend.turns, SPEND_FIELD)?;
        let transaction = self
            .database
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let inserted = transaction.execute(
            "INSERT INTO spend_reports (turn_key, agent_id, chain_id, micros, turns, reported_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT (turn_key) DO NOTHING",
            params![
                report.turn_key,
                report.agent.map(|agent| agent.to_string()),
                report.chain_id,
                micros,
                turns,
                now
            ],
        )?;
        if inserted == 0 {
            return Ok(Charge::Duplicate);
        }
        let day = to_i64(day_of(now_ms), TIME_FIELD)?;
        if let Some(agent) = report.agent {
            transaction.execute(
                "INSERT INTO agent_spend (agent_id, day, micros, turns) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (agent_id, day)
                 DO UPDATE SET micros = micros + excluded.micros, turns = turns + excluded.turns",
                params![agent.to_string(), day, micros, turns],
            )?;
        }
        if let Some(chain_id) = &report.chain_id {
            transaction.execute(
                "INSERT INTO chains (chain_id, root_ms, spent_micros, turns)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (chain_id) DO UPDATE SET spent_micros = spent_micros + excluded.spent_micros,
                     turns = turns + excluded.turns",
                params![chain_id, now, micros, turns],
            )?;
            transaction.execute(
                "INSERT INTO token_spend (token_id, day, micros, turns)
                 SELECT root_token, ?2, ?3, ?4 FROM chains
                 WHERE chain_id = ?1 AND root_token IS NOT NULL
                 ON CONFLICT (token_id, day)
                 DO UPDATE SET micros = micros + excluded.micros, turns = turns + excluded.turns",
                params![chain_id, day, micros, turns],
            )?;
        }
        transaction.commit()?;
        Ok(Charge::Charged)
    }

    /// What `agent` spent on the UTC day `day` (see [`day_of`]).
    pub fn agent_spend(&self, agent: &AgentId, day: u64) -> Result<Spend, ChainError> {
        self.day_spend(
            "SELECT micros, turns FROM agent_spend WHERE agent_id = ?1 AND day = ?2",
            &agent.to_string(),
            day,
        )
    }

    /// What the chains the ingress token `token` started spent on the UTC
    /// day `day`.
    pub fn token_spend(&self, token: &str, day: u64) -> Result<Spend, ChainError> {
        self.day_spend(
            "SELECT micros, turns FROM token_spend WHERE token_id = ?1 AND day = ?2",
            token,
            day,
        )
    }

    fn day_spend(&self, query: &str, key: &str, day: u64) -> Result<Spend, ChainError> {
        let spend = self
            .database
            .connection()
            .query_row(query, params![key, to_i64(day, TIME_FIELD)?], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
            })
            .optional()?;
        let Some((micros, turns)) = spend else {
            return Ok(Spend::default());
        };
        Ok(Spend {
            micros: from_i64(micros, SPEND_FIELD)?,
            turns: from_i64(turns, SPEND_FIELD)?,
        })
    }

    /// Whether the hub's owner paused mail delivery.
    pub fn paused(&self) -> Result<bool, ChainError> {
        Ok(self
            .database
            .global_state_get(PAUSED_KEY)?
            .unwrap_or_default())
    }

    pub fn set_paused(&self, paused: bool) -> Result<(), ChainError> {
        Ok(self.database.global_state_set(PAUSED_KEY, &paused)?)
    }

    /// Drops links, chains, spend days and reports past retention or their caps.
    pub fn prune(&mut self, now_ms: u64) -> Result<(), ChainError> {
        let before = |retention: u64| to_i64(now_ms.saturating_sub(retention), TIME_FIELD);
        let transaction = self
            .database
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute(
            "DELETE FROM mail_links WHERE created_ms < ?1",
            [before(LINK_RETENTION_MS)?],
        )?;
        cap(&transaction, "mail_links", "created_ms", MAX_LINKS)?;
        transaction.execute(
            "DELETE FROM chains WHERE root_ms < ?1",
            [before(CHAIN_RETENTION_MS)?],
        )?;
        cap(&transaction, "chains", "root_ms", MAX_CHAINS)?;
        transaction.execute(
            "DELETE FROM agent_spend WHERE day <= ?1",
            [to_i64(
                day_of(now_ms).saturating_sub(SPEND_DAYS_KEPT),
                TIME_FIELD,
            )?],
        )?;
        transaction.execute(
            "DELETE FROM token_spend WHERE day <= ?1",
            [to_i64(
                day_of(now_ms).saturating_sub(SPEND_DAYS_KEPT),
                TIME_FIELD,
            )?],
        )?;
        transaction.execute(
            "DELETE FROM spend_reports WHERE reported_ms < ?1",
            [before(REPORT_RETENTION_MS)?],
        )?;
        cap(
            &transaction,
            "spend_reports",
            "reported_ms",
            MAX_SPEND_REPORTS,
        )?;
        transaction.commit()?;
        Ok(())
    }
}

/// The UTC day `ms` falls on, as agent spend keys it.
pub fn day_of(ms: u64) -> u64 {
    ms / DAY_MS
}

/// [`Chains::link`] inside a caller's transaction, so a message is queued
/// and linked together.
pub(crate) fn link_on(connection: &Connection, link: &MailLink) -> Result<MailLink, ChainError> {
    validate_chain_id(&link.stamp.chain_id)?;
    let created = to_i64(link.created_ms, TIME_FIELD)?;
    let linked = connection.execute(
        "INSERT INTO mail_links
         (recipient_kind, recipient, sender_route, message_id, chain_id, hop, created_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT DO NOTHING",
        params![
            link.recipient.kind().as_str(),
            link.recipient.key(),
            link.sender_route,
            link.message_id,
            link.stamp.chain_id,
            link.stamp.hop,
            created
        ],
    )?;
    if linked > 0 {
        connection.execute(
            "INSERT INTO chains (chain_id, root_ms, spent_micros, turns) VALUES (?1, ?2, 0, 0)
             ON CONFLICT (chain_id) DO NOTHING",
            params![link.stamp.chain_id, created],
        )?;
    }
    linked_on(
        connection,
        &link.recipient,
        &link.sender_route,
        &link.message_id,
    )?
    .ok_or(ChainError::Session(SessionError::CorruptDatabaseValue {
        field: KIND_FIELD,
        reason: "a link vanished inside its transaction".into(),
    }))
}

fn linked_on(
    connection: &Connection,
    recipient: &LinkRecipient,
    sender_route: &str,
    message_id: &str,
) -> Result<Option<MailLink>, ChainError> {
    Ok(connection
        .query_row(
            "SELECT recipient_kind, recipient, sender_route, message_id, chain_id, hop, created_ms
             FROM mail_links
             WHERE recipient_kind = ?1 AND recipient = ?2 AND sender_route = ?3
                 AND message_id = ?4",
            params![
                recipient.kind().as_str(),
                recipient.key(),
                sender_route,
                message_id
            ],
            |row| Ok(link_row(row)),
        )
        .optional()?
        .transpose()?)
}

/// Keeps the `kept` newest rows of `table` by `column`. Rows tied with the
/// oldest kept one may go too.
fn cap(connection: &Connection, table: &str, column: &str, kept: usize) -> Result<(), ChainError> {
    connection.execute(
        &format!(
            "DELETE FROM {table} WHERE {column} <= (
                 SELECT {column} FROM {table} ORDER BY {column} DESC LIMIT 1 OFFSET ?1)"
        ),
        [to_i64(kept, COUNT_FIELD)?],
    )?;
    Ok(())
}

fn validate_chain_id(chain_id: &str) -> Result<(), ChainError> {
    if chain_id.is_empty() {
        return Err(ChainError::Invalid(EMPTY_CHAIN_ID));
    }
    if chain_id.len() > MAX_CHAIN_ID_BYTES {
        return Err(ChainError::Invalid(LONG_CHAIN_ID));
    }
    Ok(())
}

fn validate_turn_key(turn_key: &str) -> Result<(), ChainError> {
    if turn_key.is_empty() {
        return Err(ChainError::Invalid(EMPTY_TURN_KEY));
    }
    if turn_key.len() > MAX_TURN_KEY_BYTES {
        return Err(ChainError::Invalid(LONG_TURN_KEY));
    }
    Ok(())
}

/// The stamp in a row's `chain_id` column at `column` and `hop` right after it.
pub(crate) fn chain_stamp(
    row: &Row<'_>,
    column: usize,
) -> Result<Option<ChainStamp>, SessionError> {
    let Some(chain_id) = row.get::<_, Option<String>>(column)? else {
        return Ok(None);
    };
    let hop = row.get::<_, Option<i64>>(column + 1)?.unwrap_or_default();
    Ok(Some(ChainStamp {
        chain_id,
        hop: u32::try_from(hop).map_err(|error| SessionError::CorruptDatabaseValue {
            field: HOP_FIELD,
            reason: error.to_string(),
        })?,
    }))
}

fn link_row(row: &Row<'_>) -> Result<MailLink, SessionError> {
    let recipient = match parse_column(row, 0, KIND_FIELD)? {
        RecipientKind::Agent => LinkRecipient::Agent(agent_id(row, 1)?),
        RecipientKind::Session => LinkRecipient::Session(row.get(1)?),
    };
    Ok(MailLink {
        recipient,
        sender_route: row.get(2)?,
        message_id: row.get(3)?,
        stamp: chain_stamp(row, 4)?.ok_or(SessionError::CorruptDatabaseValue {
            field: HOP_FIELD,
            reason: "a link has no chain".into(),
        })?,
        created_ms: from_i64(row.get(6)?, TIME_FIELD)?,
    })
}

fn chain_row(row: &Row<'_>) -> Result<Chain, SessionError> {
    Ok(Chain {
        chain_id: row.get(0)?,
        root_ms: from_i64(row.get(1)?, TIME_FIELD)?,
        spent_micros: from_i64(row.get(2)?, SPEND_FIELD)?,
        turns: from_i64(row.get(3)?, SPEND_FIELD)?,
        stopped: row.get(4)?,
        root_token: row.get(5)?,
    })
}

#[cfg(test)]
mod tests {
    use tempfile::{TempDir, tempdir};
    use test_case::test_case;

    use super::{
        Chain, ChainStamp, Chains, Charge, DAY_MS, LINK_RETENTION_MS, LinkRecipient, MailLink,
        Spend, SpendReport, day_of,
    };
    use crate::StateDir;
    use crate::id::AgentId;

    const NOW_MS: u64 = 1_800_000_000_000;
    const ROUTE: &str = "route";
    const MESSAGE: &str = "message";
    const OTHER_MESSAGE: &str = "other-message";
    const SESSION: &str = "live-session";
    const FIRST_CHAIN: &str = "chain-first";
    const SECOND_CHAIN: &str = "chain-second";
    const TURN_KEY: &str = "turn-1";
    const OTHER_TURN_KEY: &str = "turn-2";
    const TOKEN: &str = "mtk_brisk-calm-otter";
    const OTHER_TOKEN: &str = "mtk_gentle-bright-falcon";
    const STOP_REASON: &str = "budget";
    const LATER_REASON: &str = "loop";
    const MICROS: u64 = 1_500;

    fn fixture() -> (TempDir, Chains) {
        let temp = tempdir().unwrap();
        let chains = Chains::open(&StateDir::from_path(temp.path().to_owned())).unwrap();
        (temp, chains)
    }

    fn link(recipient: LinkRecipient, chain_id: &str, hop: u32, created_ms: u64) -> MailLink {
        MailLink {
            recipient,
            sender_route: ROUTE.into(),
            message_id: MESSAGE.into(),
            stamp: ChainStamp {
                chain_id: chain_id.into(),
                hop,
            },
            created_ms,
        }
    }

    fn report(agent: AgentId, turn_key: &str) -> SpendReport {
        SpendReport {
            turn_key: turn_key.into(),
            agent: Some(agent),
            chain_id: Some(FIRST_CHAIN.into()),
            spend: Spend {
                micros: MICROS,
                turns: 1,
            },
        }
    }

    #[test_case(LinkRecipient::Agent(AgentId::generate()); "agent")]
    #[test_case(LinkRecipient::Session(SESSION.into()); "session")]
    fn the_first_stamp_on_a_message_holds(recipient: LinkRecipient) {
        let (_temp, mut chains) = fixture();
        let first = link(recipient.clone(), FIRST_CHAIN, 1, NOW_MS);
        chains.link(&first).unwrap();

        let held = chains
            .link(&link(recipient.clone(), SECOND_CHAIN, 3, NOW_MS))
            .unwrap();

        assert_eq!(held, first);
        assert_eq!(
            chains.linked(&recipient, ROUTE, MESSAGE).unwrap(),
            Some(first)
        );
        assert_eq!(chains.chain(SECOND_CHAIN).unwrap(), None);
    }

    #[test_case(MESSAGE, true; "linked")]
    #[test_case(OTHER_MESSAGE, false; "never_linked")]
    fn a_message_reads_as_delivered_once_anyone_received_it(message_id: &str, delivered: bool) {
        let (_temp, mut chains) = fixture();
        chains
            .link(&link(
                LinkRecipient::Session(SESSION.into()),
                FIRST_CHAIN,
                0,
                NOW_MS,
            ))
            .unwrap();

        assert_eq!(chains.delivered(ROUTE, message_id).unwrap(), delivered);
    }

    #[test]
    fn a_repeated_turn_key_is_charged_once() {
        let (_temp, mut chains) = fixture();
        let agent = AgentId::generate();

        let charges = [
            chains.report(&report(agent, TURN_KEY), NOW_MS).unwrap(),
            chains.report(&report(agent, TURN_KEY), NOW_MS).unwrap(),
        ];

        assert_eq!(charges, [Charge::Charged, Charge::Duplicate]);
        let charged = Spend {
            micros: MICROS,
            turns: 1,
        };
        assert_eq!(chains.agent_spend(&agent, day_of(NOW_MS)).unwrap(), charged);
        assert_eq!(
            chains.chain(FIRST_CHAIN).unwrap(),
            Some(Chain {
                chain_id: FIRST_CHAIN.into(),
                root_ms: NOW_MS,
                spent_micros: MICROS,
                turns: 1,
                stopped: None,
                root_token: None,
            })
        );
    }

    #[test_case(true; "rooted_in_a_token")]
    #[test_case(false; "rooted_in_a_session")]
    fn a_chain_charges_the_token_that_started_it(rooted: bool) {
        let (_temp, mut chains) = fixture();
        if rooted {
            chains.root_token(FIRST_CHAIN, TOKEN, NOW_MS).unwrap();
            chains.root_token(FIRST_CHAIN, OTHER_TOKEN, NOW_MS).unwrap();
        }

        chains
            .report(&report(AgentId::generate(), TURN_KEY), NOW_MS)
            .unwrap();
        let mut chainless = report(AgentId::generate(), OTHER_TURN_KEY);
        chainless.chain_id = None;
        chains.report(&chainless, NOW_MS).unwrap();

        let charged = if rooted {
            Spend {
                micros: MICROS,
                turns: 1,
            }
        } else {
            Spend::default()
        };
        assert_eq!(chains.token_spend(TOKEN, day_of(NOW_MS)).unwrap(), charged);
        assert_eq!(
            chains.token_spend(OTHER_TOKEN, day_of(NOW_MS)).unwrap(),
            Spend::default()
        );
    }

    #[test]
    fn a_session_without_an_agent_charges_its_chain_alone() {
        let (_temp, mut chains) = fixture();
        let mut report = report(AgentId::generate(), TURN_KEY);
        report.agent = None;

        assert_eq!(chains.report(&report, NOW_MS).unwrap(), Charge::Charged);

        assert_eq!(
            chains.chain(FIRST_CHAIN).unwrap().unwrap().spent_micros,
            MICROS
        );
    }

    #[test]
    fn the_pause_switch_survives_a_reopen() {
        let temp = tempdir().unwrap();
        let state = StateDir::from_path(temp.path().to_owned());
        let chains = Chains::open(&state).unwrap();
        assert!(!chains.paused().unwrap());

        chains.set_paused(true).unwrap();
        drop(chains);

        assert!(Chains::open(&state).unwrap().paused().unwrap());
    }

    #[test]
    fn a_stopped_chain_keeps_its_first_reason() {
        let (_temp, mut chains) = fixture();
        chains
            .link(&link(
                LinkRecipient::Agent(AgentId::generate()),
                FIRST_CHAIN,
                0,
                NOW_MS,
            ))
            .unwrap();

        let stops = [
            chains.stop(FIRST_CHAIN, STOP_REASON).unwrap(),
            chains.stop(FIRST_CHAIN, LATER_REASON).unwrap(),
        ];

        assert_eq!(stops, [true, false]);
        assert_eq!(
            chains
                .chain(FIRST_CHAIN)
                .unwrap()
                .unwrap()
                .stopped
                .as_deref(),
            Some(STOP_REASON)
        );
    }

    #[test_case(LINK_RETENTION_MS, false; "past_retention")]
    #[test_case(DAY_MS, true; "within_retention")]
    fn pruning_drops_links_and_reports_past_retention(age_ms: u64, kept: bool) {
        let (_temp, mut chains) = fixture();
        let agent = AgentId::generate();
        let recipient = LinkRecipient::Agent(agent);
        chains
            .link(&link(recipient.clone(), FIRST_CHAIN, 0, NOW_MS))
            .unwrap();
        chains.report(&report(agent, TURN_KEY), NOW_MS).unwrap();
        let later = NOW_MS + age_ms + 1;

        chains.prune(later).unwrap();

        assert_eq!(
            chains.linked(&recipient, ROUTE, MESSAGE).unwrap().is_some(),
            kept
        );
        let replay = chains.report(&report(agent, TURN_KEY), later).unwrap();
        assert_eq!(
            replay == Charge::Duplicate,
            kept,
            "a report is deduped exactly while it is kept"
        );
    }
}
