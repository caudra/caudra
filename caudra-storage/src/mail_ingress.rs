//! Hub ingress tokens: who may post mail from outside every session, what
//! they may reach, and how much they may send. Only the SHA-256 of a token's
//! secret is stored. Each request is charged once, inside one immediate
//! transaction, and its request id, a retry key of the token's, answers a
//! replay with the result the first attempt stored.

use std::fmt;
use std::str::FromStr;

use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::columns::{UnknownVariant, parse_column, text_enum};
use crate::id::MailTokenId;
use crate::messages::requests::{self, Attempt, RequestError, RequestKey, RequestNamespace};
use crate::messages::{REQUEST_RETENTION_MS, Reserved, process_run};
use crate::sessions::{SessionDatabase, SessionError, deserialize_json, from_i64, to_i64};
use crate::{StateDir, StorageError};

/// Schema 58: the ingress tokens, with what the chains each starts may spend
/// a day and their daily usage.
pub(crate) const TABLES: &str = r#"
CREATE TABLE mail_tokens (
    token_id        TEXT PRIMARY KEY,
    label           TEXT NOT NULL,
    secret_hash     BLOB NOT NULL UNIQUE,
    scopes          TEXT NOT NULL,
    policy          TEXT NOT NULL CHECK (policy IN ('accept', 'hold')),
    rate_per_minute INTEGER NOT NULL CHECK (rate_per_minute >= 1),
    daily_messages  INTEGER NOT NULL CHECK (daily_messages >= 1),
    daily_bytes     INTEGER NOT NULL CHECK (daily_bytes >= 1),
    created_ms      INTEGER NOT NULL,
    revoked_ms      INTEGER,
    last_used_ms    INTEGER,
    signed          INTEGER NOT NULL DEFAULT 0 CHECK (signed IN (0, 1)),
    daily_micros    INTEGER CHECK (daily_micros >= 0)
);
CREATE TABLE mail_token_usage (
    token_id TEXT NOT NULL REFERENCES mail_tokens(token_id) ON DELETE CASCADE,
    day      INTEGER NOT NULL,
    messages INTEGER NOT NULL,
    bytes    INTEGER NOT NULL,
    PRIMARY KEY (token_id, day)
);
"#;

/// Schema 58's request ids, which schema 64 moved to `mail_requests`.
macro_rules! idempotency_table_v58 {
    () => {
        r#"
CREATE TABLE mail_idempotency (
    token_id    TEXT NOT NULL REFERENCES mail_tokens(token_id) ON DELETE CASCADE,
    request_id  TEXT NOT NULL,
    body_sha256 BLOB NOT NULL,
    bytes       INTEGER NOT NULL,
    result      TEXT,
    created_ms  INTEGER NOT NULL,
    PRIMARY KEY (token_id, request_id)
);
CREATE INDEX mail_idempotency_created ON mail_idempotency(token_id, created_ms);
"#
    };
}
#[cfg(test)]
pub(crate) use idempotency_table_v58;

pub(crate) const IDEMPOTENCY_TABLE_V58: &str = idempotency_table_v58!();
pub const SECRET_HASH_BYTES: usize = 32;
/// How long a request id answers a replay with its first result.
pub const IDEMPOTENCY_RETENTION_MS: u64 = REQUEST_RETENTION_MS;
pub const TIMESTAMP_WINDOW_MS: u64 = 5 * 60 * 1000;
/// How long a request of this process may run unsettled before a retry
/// takes it over.
const ATTEMPT_STALE_MS: u64 = 2 * 60 * 1000;
const TOKEN_PRINCIPAL: &str = "token:";
const MINUTE_MS: u64 = 60 * 1000;
const DAY_MS: u64 = 24 * 60 * 60 * 1000;
const SCOPES_FIELD: &str = "mail_tokens.scopes";
const POLICY_FIELD: &str = "mail_tokens.policy";
const TOKEN_ID_FIELD: &str = "mail_tokens.token_id";
const LIMIT_FIELD: &str = "mail_tokens limit";
const TIME_FIELD: &str = "mail_tokens time";
const USAGE_FIELD: &str = "mail_token_usage";
const BYTES_FIELD: &str = "mail_requests.charged_bytes";
const TOKEN_COLUMNS: &str = "token_id, label, scopes, policy, rate_per_minute, daily_messages, \
     daily_bytes, created_ms, revoked_ms, last_used_ms, signed, daily_micros";

// `accept` delivers under the recipient's inbound policy alone; `hold` holds
// every message for review, whatever that policy.
text_enum! {
    TokenPolicy as "mail token policy" {
        Accept = "accept",
        Hold = "hold",
    }
}

/// What a token is for. A `subscribe` token only reads the hub's mail
/// events and can never send.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeKind {
    #[default]
    Send,
    Subscribe,
}

impl ScopeKind {
    fn is_send(&self) -> bool {
        *self == Self::Send
    }
}

/// What a token may reach: `@alias` names and topic patterns.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenScopes {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub topics: Vec<String>,
    #[serde(default, skip_serializing_if = "ScopeKind::is_send")]
    pub kind: ScopeKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TokenLimits {
    pub rate_per_minute: u32,
    pub daily_messages: u32,
    pub daily_bytes: u64,
    /// What the chains of agent turns the token's messages start may spend
    /// a UTC day, in millionths of a US dollar at list price.
    pub daily_micros: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewIngressToken {
    pub signed: bool,
    pub label: String,
    pub scopes: TokenScopes,
    pub policy: TokenPolicy,
    pub limits: TokenLimits,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IngressToken {
    pub signed: bool,
    pub id: MailTokenId,
    pub label: String,
    pub scopes: TokenScopes,
    pub policy: TokenPolicy,
    pub limits: TokenLimits,
    pub created_ms: u64,
    pub revoked_ms: Option<u64>,
    pub last_used_ms: Option<u64>,
}

/// The SHA-256 of a token's secret. It prints redacted, so neither the
/// secret nor its hash reaches a log.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretHash([u8; SECRET_HASH_BYTES]);

impl SecretHash {
    pub fn of(secret: &str) -> Self {
        Self(Sha256::digest(secret.as_bytes()).into())
    }
}

impl fmt::Debug for SecretHash {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SecretHash(..)")
    }
}

/// One request a token makes, as its idempotency record keys it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IngressRequest {
    pub token: MailTokenId,
    pub request_id: String,
    pub body_sha256: [u8; SECRET_HASH_BYTES],
    /// Charged against the daily byte budget.
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reservation {
    Stale,
    /// Charged to the token, or taken over from a run that died before it
    /// settled; settle it with the result, or release it.
    Charged,
    /// An earlier attempt settled with this result; nothing was charged.
    Replay(String),
    /// An earlier attempt is still running.
    InFlight,
    /// The request id was used for another body.
    Mismatch,
    /// The token is revoked or unknown.
    Revoked,
    /// The token may only subscribe to mail events.
    SubscribeOnly,
    RateLimited,
    DailyMessages,
    DailyBytes,
    /// The hub holds as many request ids as it may.
    Full,
}

impl IngressRequest {
    fn key(&self) -> RequestKey {
        token_key(&self.token, &self.request_id)
    }
}

/// Synchronous operations; callers must keep database work off async executors.
pub struct IngressTokens {
    database: SessionDatabase,
}

impl IngressTokens {
    pub fn open(state: &StateDir) -> Result<Self, SessionError> {
        Ok(Self {
            database: SessionDatabase::open_state(state)?,
        })
    }

    pub fn create(
        &self,
        token: &NewIngressToken,
        secret: &SecretHash,
        now_ms: u64,
    ) -> Result<IngressToken, SessionError> {
        let id = MailTokenId::generate();
        self.database.connection().execute(
            "INSERT INTO mail_tokens (token_id, label, secret_hash, scopes, policy,
                 rate_per_minute, daily_messages, daily_bytes, created_ms, signed, daily_micros)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                id.to_string(),
                token.label,
                secret.0.as_slice(),
                serde_json::to_string(&token.scopes).map_err(StorageError::from)?,
                token.policy.as_str(),
                token.limits.rate_per_minute,
                token.limits.daily_messages,
                to_i64(token.limits.daily_bytes, LIMIT_FIELD)?,
                to_i64(now_ms, TIME_FIELD)?,
                token.signed,
                token
                    .limits
                    .daily_micros
                    .map(|micros| to_i64(micros, LIMIT_FIELD))
                    .transpose()?,
            ],
        )?;
        Ok(IngressToken {
            signed: token.signed,
            id,
            label: token.label.clone(),
            scopes: token.scopes.clone(),
            policy: token.policy,
            limits: token.limits,
            created_ms: now_ms,
            revoked_ms: None,
            last_used_ms: None,
        })
    }

    pub fn update(
        &self,
        id: &MailTokenId,
        change: &NewIngressToken,
    ) -> Result<Option<IngressToken>, SessionError> {
        let mut statement = self.database.connection().prepare_cached(&format!(
            "UPDATE mail_tokens SET label = ?2, scopes = ?3, policy = ?4,
                 rate_per_minute = ?5, daily_messages = ?6, daily_bytes = ?7, signed = ?8,
                 daily_micros = ?9
             WHERE token_id = ?1 AND revoked_ms IS NULL RETURNING {TOKEN_COLUMNS}"
        ))?;
        let mut rows = statement.query(params![
            id.to_string(),
            change.label,
            serde_json::to_string(&change.scopes).map_err(StorageError::from)?,
            change.policy.as_str(),
            change.limits.rate_per_minute,
            change.limits.daily_messages,
            to_i64(change.limits.daily_bytes, LIMIT_FIELD)?,
            change.signed,
            change
                .limits
                .daily_micros
                .map(|micros| to_i64(micros, LIMIT_FIELD))
                .transpose()?,
        ])?;
        rows.next()?.map(token).transpose()
    }

    /// What the chains `token` starts may spend a day, in micro-USD; `None`
    /// for no limit or an unknown token.
    pub fn daily_micros(&self, token: &MailTokenId) -> Result<Option<u64>, SessionError> {
        self.database
            .connection()
            .query_row(
                "SELECT daily_micros FROM mail_tokens WHERE token_id = ?1",
                [token.to_string()],
                |row| row.get::<_, Option<i64>>(0),
            )
            .optional()?
            .flatten()
            .map(|micros| from_i64(micros, LIMIT_FIELD))
            .transpose()
    }

    /// Every token, revoked ones included, oldest first.
    pub fn list(&self) -> Result<Vec<IngressToken>, SessionError> {
        let mut statement = self.database.connection().prepare_cached(&format!(
            "SELECT {TOKEN_COLUMNS} FROM mail_tokens ORDER BY created_ms, token_id"
        ))?;
        let mut rows = statement.query([])?;
        let mut tokens = Vec::new();
        while let Some(row) = rows.next()? {
            tokens.push(token(row)?);
        }
        Ok(tokens)
    }

    /// The live token whose secret hashes to `secret`.
    pub fn lookup(&self, secret: &SecretHash) -> Result<Option<IngressToken>, SessionError> {
        let mut statement = self.database.connection().prepare_cached(&format!(
            "SELECT {TOKEN_COLUMNS} FROM mail_tokens
             WHERE secret_hash = ?1 AND revoked_ms IS NULL"
        ))?;
        let mut rows = statement.query([secret.0.as_slice()])?;
        rows.next()?.map(token).transpose()
    }

    /// Revokes `token`, answering whether it was live.
    pub fn revoke(&self, token: &MailTokenId, now_ms: u64) -> Result<bool, SessionError> {
        Ok(self.database.connection().execute(
            "UPDATE mail_tokens SET revoked_ms = ?2 WHERE token_id = ?1 AND revoked_ms IS NULL",
            params![token.to_string(), to_i64(now_ms, TIME_FIELD)?],
        )? > 0)
    }

    /// Charges `request` to its token unless a limit refuses it or an
    /// earlier attempt of it answers instead.
    pub fn reserve(
        &mut self,
        request: &IngressRequest,
        now_ms: u64,
    ) -> Result<Reservation, SessionError> {
        self.reserve_fresh(request, now_ms, now_ms)
    }

    /// What an earlier attempt of `request` answers, if one still does.
    pub fn replay(
        &self,
        request: &IngressRequest,
        now_ms: u64,
    ) -> Result<Option<Reservation>, SessionError> {
        let connection = self.database.connection();
        if !live(connection, &request.token)? {
            return Ok(None);
        }
        Ok(requests::peek(
            connection,
            &request.key(),
            &request.body_sha256,
            &attempt(now_ms),
        )?
        .map(earlier))
    }

    /// Replays precede freshness checks, inside the same budget transaction.
    pub fn reserve_fresh(
        &mut self,
        request: &IngressRequest,
        now_ms: u64,
        timestamp_ms: u64,
    ) -> Result<Reservation, SessionError> {
        let token = request.token.to_string();
        let transaction = self
            .database
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let limits = transaction
            .query_row(
                "SELECT rate_per_minute, daily_messages, daily_bytes, scopes FROM mail_tokens
                 WHERE token_id = ?1 AND revoked_ms IS NULL",
                [&token],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()?;
        let Some((rate_per_minute, daily_messages, daily_bytes, scopes)) = limits else {
            return Ok(Reservation::Revoked);
        };
        if deserialize_json::<TokenScopes>(&scopes, SCOPES_FIELD)?.kind == ScopeKind::Subscribe {
            return Ok(Reservation::SubscribeOnly);
        }
        let now = to_i64(now_ms, TIME_FIELD)?;
        let key = request.key();
        let attempt = attempt(now_ms);
        if let Some(reserved) =
            requests::existing(&transaction, &key, &request.body_sha256, &attempt)?
        {
            let reservation = earlier(reserved);
            if reservation == Reservation::Charged {
                transaction.commit()?;
            }
            return Ok(reservation);
        }
        if now_ms.abs_diff(timestamp_ms) > TIMESTAMP_WINDOW_MS {
            return Ok(Reservation::Stale);
        }
        let last_minute = requests::count_since(
            &transaction,
            &key.principal,
            now_ms.saturating_sub(MINUTE_MS),
        )?;
        if to_i64(last_minute, LIMIT_FIELD)? >= rate_per_minute {
            return Ok(Reservation::RateLimited);
        }
        let day = to_i64(now_ms / DAY_MS, USAGE_FIELD)?;
        let (messages, bytes): (i64, i64) = transaction
            .query_row(
                "SELECT messages, bytes FROM mail_token_usage WHERE token_id = ?1 AND day = ?2",
                params![token, day],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .unwrap_or_default();
        let charged = to_i64(request.bytes, BYTES_FIELD)?;
        if messages >= daily_messages {
            return Ok(Reservation::DailyMessages);
        }
        if bytes.saturating_add(charged) > daily_bytes {
            return Ok(Reservation::DailyBytes);
        }
        match requests::insert(
            &transaction,
            &key,
            &request.body_sha256,
            &attempt,
            request.bytes,
        ) {
            Ok(()) => {}
            Err(RequestError::Full) => return Ok(Reservation::Full),
            Err(RequestError::Session(error)) => return Err(error),
        }
        transaction.execute(
            "DELETE FROM mail_token_usage WHERE token_id = ?1 AND day < ?2",
            params![token, day],
        )?;
        transaction.execute(
            "INSERT INTO mail_token_usage (token_id, day, messages, bytes) VALUES (?1, ?2, 1, ?3)
             ON CONFLICT (token_id, day)
             DO UPDATE SET messages = messages + 1, bytes = bytes + excluded.bytes",
            params![token, day, charged],
        )?;
        transaction.execute(
            "UPDATE mail_tokens SET last_used_ms = ?2 WHERE token_id = ?1",
            params![token, now],
        )?;
        transaction.commit()?;
        Ok(Reservation::Charged)
    }

    /// Stores what a charged request came to, which a replay answers with.
    pub fn settle(
        &self,
        token: &MailTokenId,
        request_id: &str,
        result: &str,
    ) -> Result<(), SessionError> {
        requests::settle(
            self.database.connection(),
            &token_key(token, request_id),
            result,
        )?;
        Ok(())
    }

    /// Refunds a charged request that never settled, so it may be retried.
    pub fn release(&mut self, token: &MailTokenId, request_id: &str) -> Result<(), SessionError> {
        let transaction = self
            .database
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let charged = requests::abandon(&transaction, &token_key(token, request_id))?;
        if let Some((bytes, created_ms)) = charged {
            transaction.execute(
                "UPDATE mail_token_usage SET messages = max(messages - 1, 0),
                     bytes = max(bytes - ?3, 0)
                 WHERE token_id = ?1 AND day = ?2",
                params![
                    token.to_string(),
                    to_i64(created_ms / DAY_MS, USAGE_FIELD)?,
                    to_i64(bytes, BYTES_FIELD)?
                ],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// Drops every expired request id and the usage of days before today,
    /// which a charge does only for its own token.
    pub fn prune(&self, now_ms: u64) -> Result<usize, SessionError> {
        let connection = self.database.connection();
        let replays = requests::prune(connection, now_ms)?;
        let days = connection.execute(
            "DELETE FROM mail_token_usage WHERE day < ?1",
            [to_i64(now_ms / DAY_MS, USAGE_FIELD)?],
        )?;
        Ok(replays + days)
    }
}

/// The retry key a token's request id is.
pub fn token_key(token: &MailTokenId, request_id: &str) -> RequestKey {
    RequestKey {
        principal: format!("{TOKEN_PRINCIPAL}{token}"),
        namespace: RequestNamespace::Caller,
        key: request_id.to_owned(),
    }
}

fn attempt(now_ms: u64) -> Attempt<'static> {
    Attempt {
        run: process_run(),
        stale_after_ms: ATTEMPT_STALE_MS,
        now_ms,
    }
}

/// What an earlier attempt's reservation answers. One a dead run abandoned
/// is this attempt's now, and its charge stands.
fn earlier(reserved: Reserved) -> Reservation {
    match reserved {
        Reserved::Replay { result, .. } => Reservation::Replay(result),
        Reserved::Conflict => Reservation::Mismatch,
        Reserved::InFlight => Reservation::InFlight,
        Reserved::Fresh | Reserved::Abandoned { .. } => Reservation::Charged,
    }
}

fn live(connection: &Connection, token: &MailTokenId) -> Result<bool, SessionError> {
    Ok(connection.query_row(
        "SELECT EXISTS (SELECT 1 FROM mail_tokens WHERE token_id = ?1 AND revoked_ms IS NULL)",
        [token.to_string()],
        |row| row.get(0),
    )?)
}

fn token(row: &Row<'_>) -> Result<IngressToken, SessionError> {
    let id: String = row.get(0)?;
    let optional_ms = |index| -> Result<Option<u64>, SessionError> {
        row.get::<_, Option<i64>>(index)?
            .map(|ms| from_i64(ms, TIME_FIELD))
            .transpose()
    };
    Ok(IngressToken {
        signed: row.get(10)?,
        id: MailTokenId::from_str(&id).map_err(|error| SessionError::CorruptDatabaseValue {
            field: TOKEN_ID_FIELD,
            reason: error.to_string(),
        })?,
        label: row.get(1)?,
        scopes: deserialize_json(&row.get::<_, String>(2)?, SCOPES_FIELD)?,
        policy: parse_column(row, 3, POLICY_FIELD)?,
        limits: TokenLimits {
            rate_per_minute: row.get(4)?,
            daily_messages: row.get(5)?,
            daily_bytes: from_i64(row.get(6)?, LIMIT_FIELD)?,
            daily_micros: row
                .get::<_, Option<i64>>(11)?
                .map(|micros| from_i64(micros, LIMIT_FIELD))
                .transpose()?,
        },
        created_ms: from_i64(row.get(7)?, TIME_FIELD)?,
        revoked_ms: optional_ms(8)?,
        last_used_ms: optional_ms(9)?,
    })
}

#[cfg(test)]
mod tests {
    use std::thread;

    use tempfile::{TempDir, tempdir};
    use test_case::test_case;

    use super::{
        IDEMPOTENCY_RETENTION_MS, IngressRequest, IngressTokens, NewIngressToken, Reservation,
        ScopeKind, SecretHash, TIMESTAMP_WINDOW_MS, TokenLimits, TokenPolicy, TokenScopes,
    };
    use crate::StateDir;
    use crate::id::MailTokenId;

    const SECRET: &str = "mtk-secret-for-tests";
    const OTHER_SECRET: &str = "another-secret";
    const LABEL: &str = "home-assistant";
    const ALIAS: &str = "ci-watcher";
    const TOPIC: &str = "ci.*";
    const REQUEST: &str = "request-1";
    const EARLIER_RUN: &str = "an-earlier-run";
    const RESULT: &str = r#"{"status":"held"}"#;
    const NOW: u64 = 1_800_000_000_000;
    const BODY_BYTES: u64 = 100;
    const DAILY_MESSAGES: u32 = 5;
    const RESERVERS: usize = 4;
    const ROUNDS: usize = 5;

    fn limits() -> TokenLimits {
        TokenLimits {
            rate_per_minute: 1_000,
            daily_messages: DAILY_MESSAGES,
            daily_bytes: BODY_BYTES * u64::from(DAILY_MESSAGES) * 2,
            daily_micros: None,
        }
    }

    fn fixture(limits: TokenLimits) -> (TempDir, StateDir, IngressTokens, MailTokenId) {
        let temp = tempdir().unwrap();
        let state = StateDir::from_path(temp.path().to_owned());
        let tokens = IngressTokens::open(&state).unwrap();
        let token = tokens
            .create(
                &NewIngressToken {
                    signed: false,
                    label: LABEL.into(),
                    scopes: TokenScopes {
                        aliases: vec![ALIAS.into()],
                        topics: vec![TOPIC.into()],
                        kind: ScopeKind::Send,
                    },
                    policy: TokenPolicy::Hold,
                    limits,
                },
                &SecretHash::of(SECRET),
                NOW,
            )
            .unwrap();
        (temp, state, tokens, token.id)
    }

    fn request(token: MailTokenId, request_id: &str, body: u8) -> IngressRequest {
        IngressRequest {
            token,
            request_id: request_id.into(),
            body_sha256: [body; 32],
            bytes: BODY_BYTES,
        }
    }

    #[test_case(false; "live")]
    #[test_case(true; "revoked")]
    fn token_updates_preserve_identity_and_persist_signing(revoked: bool) {
        let (_temp, state, tokens, id) = fixture(limits());
        if revoked {
            tokens.revoke(&id, NOW).unwrap();
        }
        let change = NewIngressToken {
            signed: true,
            label: OTHER_SECRET.into(),
            scopes: TokenScopes::default(),
            policy: TokenPolicy::Accept,
            limits: limits(),
        };
        let updated = tokens.update(&id, &change).unwrap();
        assert_eq!(updated.is_some(), !revoked);
        let reopened = IngressTokens::open(&state).unwrap();
        let stored = &reopened.list().unwrap()[0];
        assert_eq!(stored.signed, !revoked);
        assert_eq!(stored.id, id);
        if !revoked {
            assert_eq!(stored.label, change.label);
            assert_eq!(reopened.lookup(&SecretHash::of(SECRET)).unwrap(), updated);
        }
    }

    #[test_case(ScopeKind::Send, Reservation::Charged; "send")]
    #[test_case(ScopeKind::Subscribe, Reservation::SubscribeOnly; "subscribe")]
    fn a_subscribe_token_cannot_send(kind: ScopeKind, expected: Reservation) {
        let (_temp, state, mut tokens, id) = fixture(limits());
        let scopes = TokenScopes {
            aliases: vec![ALIAS.into()],
            topics: vec![TOPIC.into()],
            kind,
        };
        let change = NewIngressToken {
            signed: false,
            label: LABEL.into(),
            scopes: scopes.clone(),
            policy: TokenPolicy::Hold,
            limits: limits(),
        };
        tokens.update(&id, &change).unwrap();
        assert_eq!(
            IngressTokens::open(&state).unwrap().list().unwrap()[0].scopes,
            scopes
        );
        assert_eq!(
            tokens.reserve(&request(id, REQUEST, 1), NOW).unwrap(),
            expected
        );
    }

    #[test_case(false; "past")]
    #[test_case(true; "future")]
    fn freshness_does_not_reject_a_settled_replay(future: bool) {
        let (_temp, _state, mut tokens, id) = fixture(limits());
        let first = request(id, REQUEST, 1);
        let stale = if future {
            NOW + TIMESTAMP_WINDOW_MS * 2
        } else {
            NOW - TIMESTAMP_WINDOW_MS * 2
        };
        assert_eq!(
            tokens.reserve_fresh(&first, NOW, stale).unwrap(),
            Reservation::Stale
        );
        assert_eq!(
            tokens.reserve_fresh(&first, NOW, NOW).unwrap(),
            Reservation::Charged
        );
        tokens.settle(&id, REQUEST, RESULT).unwrap();
        assert_eq!(
            tokens.replay(&first, NOW).unwrap(),
            Some(Reservation::Replay(RESULT.into()))
        );
        assert_eq!(
            tokens.reserve_fresh(&first, NOW, stale).unwrap(),
            Reservation::Replay(RESULT.into())
        );
        assert_eq!(
            tokens
                .reserve_fresh(&request(id, REQUEST, 2), NOW, stale)
                .unwrap(),
            Reservation::Mismatch
        );
    }

    #[test]
    fn a_token_is_found_by_its_secret_until_revoked() {
        let (_temp, _state, tokens, id) = fixture(limits());
        let found = tokens.lookup(&SecretHash::of(SECRET)).unwrap().unwrap();
        assert_eq!(found.id, id);
        assert_eq!(found.scopes.aliases, [ALIAS]);
        assert_eq!(found.policy, TokenPolicy::Hold);
        assert_eq!(tokens.lookup(&SecretHash::of(OTHER_SECRET)).unwrap(), None);
        assert!(tokens.revoke(&id, NOW).unwrap());
        assert!(!tokens.revoke(&id, NOW).unwrap());
        assert_eq!(tokens.lookup(&SecretHash::of(SECRET)).unwrap(), None);
        assert_eq!(tokens.list().unwrap()[0].revoked_ms, Some(NOW));
    }

    #[test]
    fn a_revoked_token_is_refused() {
        let (_temp, _state, mut tokens, id) = fixture(limits());
        tokens.revoke(&id, NOW).unwrap();
        assert_eq!(
            tokens.reserve(&request(id, REQUEST, 1), NOW).unwrap(),
            Reservation::Revoked
        );
    }

    #[test]
    fn a_replay_answers_the_stored_result_without_charging_again() {
        let (_temp, _state, mut tokens, id) = fixture(limits());
        let first = request(id, REQUEST, 1);
        assert_eq!(tokens.reserve(&first, NOW).unwrap(), Reservation::Charged);
        assert_eq!(tokens.reserve(&first, NOW).unwrap(), Reservation::InFlight);
        tokens.settle(&id, REQUEST, RESULT).unwrap();
        for _ in 0..ROUNDS {
            assert_eq!(
                tokens.reserve(&first, NOW).unwrap(),
                Reservation::Replay(RESULT.into())
            );
        }
        assert_eq!(
            tokens.reserve(&request(id, REQUEST, 2), NOW).unwrap(),
            Reservation::Mismatch
        );
        let charged = (1..DAILY_MESSAGES)
            .map(|index| tokens.reserve(&request(id, &index.to_string(), 1), NOW))
            .filter(|reserved| *reserved.as_ref().unwrap() == Reservation::Charged)
            .count();
        assert_eq!(charged, DAILY_MESSAGES as usize - 1);
        assert_eq!(
            tokens.reserve(&request(id, "over", 1), NOW).unwrap(),
            Reservation::DailyMessages
        );
    }

    #[test]
    fn a_released_request_is_refunded_and_may_run_again() {
        let (_temp, _state, mut tokens, id) = fixture(TokenLimits {
            daily_messages: 1,
            ..limits()
        });
        let first = request(id, REQUEST, 1);
        assert_eq!(tokens.reserve(&first, NOW).unwrap(), Reservation::Charged);
        tokens.release(&id, REQUEST).unwrap();
        assert_eq!(tokens.reserve(&first, NOW).unwrap(), Reservation::Charged);
    }

    #[test]
    fn a_request_an_earlier_run_left_unsettled_is_taken_over_without_charging_again() {
        let (_temp, _state, mut tokens, id) = fixture(TokenLimits {
            daily_messages: 1,
            ..limits()
        });
        let first = request(id, REQUEST, 1);
        assert_eq!(tokens.reserve(&first, NOW).unwrap(), Reservation::Charged);
        tokens
            .database
            .connection()
            .execute("UPDATE mail_requests SET owner = ?1", [EARLIER_RUN])
            .unwrap();
        assert_eq!(tokens.replay(&first, NOW).unwrap(), None);
        assert_eq!(tokens.reserve(&first, NOW).unwrap(), Reservation::Charged);
        assert_eq!(tokens.reserve(&first, NOW).unwrap(), Reservation::InFlight);
    }

    #[test_case(TokenLimits { rate_per_minute: 1, ..limits() }, Reservation::RateLimited; "rate")]
    #[test_case(TokenLimits { daily_bytes: BODY_BYTES, ..limits() }, Reservation::DailyBytes; "bytes")]
    #[test_case(TokenLimits { daily_messages: 1, ..limits() }, Reservation::DailyMessages; "messages")]
    fn a_second_request_past_a_limit_is_refused(limits: TokenLimits, refusal: Reservation) {
        let (_temp, _state, mut tokens, id) = fixture(limits);
        assert_eq!(
            tokens.reserve(&request(id, REQUEST, 1), NOW).unwrap(),
            Reservation::Charged
        );
        assert_eq!(
            tokens.reserve(&request(id, "second", 1), NOW).unwrap(),
            refusal
        );
    }

    #[test]
    fn the_rate_and_idempotency_windows_move_on() {
        let (_temp, _state, mut tokens, id) = fixture(TokenLimits {
            rate_per_minute: 1,
            ..limits()
        });
        let first = request(id, REQUEST, 1);
        assert_eq!(tokens.reserve(&first, NOW).unwrap(), Reservation::Charged);
        tokens.settle(&id, REQUEST, RESULT).unwrap();
        let later = NOW + IDEMPOTENCY_RETENTION_MS;
        assert_eq!(tokens.reserve(&first, later).unwrap(), Reservation::Charged);
    }

    #[test_case(0, 0; "fresh_records_stay")]
    #[test_case(IDEMPOTENCY_RETENTION_MS, 2; "a_day_later_the_record_and_its_usage_go")]
    fn pruning_drops_idempotency_and_usage_of_tokens_that_stopped_sending(
        age_ms: u64,
        removed: usize,
    ) {
        let (_temp, _state, mut tokens, id) = fixture(limits());
        let first = request(id, REQUEST, 1);
        assert_eq!(tokens.reserve(&first, NOW).unwrap(), Reservation::Charged);
        tokens.settle(&id, REQUEST, RESULT).unwrap();

        assert_eq!(tokens.prune(NOW + age_ms).unwrap(), removed);
    }

    #[test]
    fn concurrent_reservations_never_exceed_the_daily_budget() {
        let (_temp, state, _tokens, id) = fixture(limits());
        let charged: usize = thread::scope(|scope| {
            let reservers: Vec<_> = (0..RESERVERS)
                .map(|reserver| {
                    let state = &state;
                    scope.spawn(move || {
                        let mut tokens = IngressTokens::open(state).unwrap();
                        (0..ROUNDS)
                            .filter(|round| {
                                let request_id = format!("{reserver}-{round}");
                                tokens.reserve(&request(id, &request_id, 1), NOW).unwrap()
                                    == Reservation::Charged
                            })
                            .count()
                    })
                })
                .collect();
            reservers
                .into_iter()
                .map(|reserver| reserver.join().unwrap())
                .sum()
        });
        assert_eq!(charged, DAILY_MESSAGES as usize);
    }
}
