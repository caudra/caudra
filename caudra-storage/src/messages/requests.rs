//! Retry keys: the first attempt of a keyed request reserves its key, and a
//! repeat within a day answers from what that attempt froze and settled
//! instead of sending again. Keys belong to the principal the hub attested,
//! so two principals never share one, and caller keys never meet the keys
//! the hub derives itself.

use std::fmt;
use std::process;
use std::str::FromStr;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use super::{MessageLog, row_u64};
use crate::columns::{UnknownVariant, text_enum};
use crate::sessions::{SessionDatabase, SessionError, from_i64, to_i64};

/// Schema 64: one row per retry key, unsettled while `owner` runs it. A
/// settled row `owner` holds is being sent again.
pub(crate) const TABLE: &str = "
CREATE TABLE mail_requests (
    principal     TEXT NOT NULL,
    namespace     TEXT NOT NULL CHECK (namespace IN ('caller', 'automatic', 'ingress')),
    key           TEXT NOT NULL,
    digest        BLOB NOT NULL,
    created_ms    INTEGER NOT NULL,
    expires_ms    INTEGER NOT NULL,
    owner         TEXT,
    claimed_ms    INTEGER NOT NULL,
    charged_bytes INTEGER NOT NULL DEFAULT 0 CHECK (charged_bytes >= 0),
    sender_route  TEXT,
    message_id    TEXT,
    envelope      TEXT,
    result        TEXT,
    PRIMARY KEY (principal, namespace, key),
    CHECK (owner IS NOT NULL OR result IS NOT NULL),
    CHECK ((envelope IS NULL) = (sender_route IS NULL)),
    CHECK ((envelope IS NULL) = (message_id IS NULL))
) STRICT, WITHOUT ROWID;
CREATE INDEX mail_requests_created ON mail_requests(principal, created_ms);
CREATE INDEX mail_requests_expiry ON mail_requests(expires_ms);
";

/// How long a key answers a repeat, from its first admission.
pub const REQUEST_RETENTION_MS: u64 = 24 * 60 * 60 * 1000;
/// How long an attempt may hold a key unsettled, or send a settled one
/// again, before a repeat takes it over: twice the hub's forward timeout.
pub const STALE_ATTEMPT_MS: u64 = 20 * 1000;
/// Unexpired keys held at most. Past it a new key is refused; no unexpired
/// key is ever evicted to make room.
pub const MAX_MAIL_REQUESTS: u64 = 100_000;
/// Unexpired keys one principal holds at most, so no one sender fills the
/// table for every other.
pub const MAX_PRINCIPAL_REQUESTS: u64 = 10_000;
pub const MAX_REQUEST_KEY_BYTES: usize = 128;
pub const INVALID_REQUEST_KEY: &str =
    "A retry key is 1 to 128 bytes of text, not only whitespace, with no control characters";
/// A principal of a session the hub attested: `session:<node>:<session>`.
pub const SESSION_PRINCIPAL: &str = "session:";
/// A principal of a script on a machine the transport attested:
/// `script:<node>:<label>`.
pub const SCRIPT_PRINCIPAL: &str = "script:";
/// What follows the node a session or script principal names.
pub const PRINCIPAL_NODE_SEPARATOR: char = ':';
const TIME_FIELD: &str = "mail_requests time";
const BYTES_FIELD: &str = "mail_requests.charged_bytes";
const COUNT_FIELD: &str = "mail_requests count";
const KEY_FILTER: &str = "principal = ?1 AND namespace = ?2 AND key = ?3";

text_enum! {
    RequestNamespace as "mail request namespace" {
        Caller = "caller",
        Automatic = "automatic",
        Ingress = "ingress",
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RequestKey {
    /// Who the hub attested sent the request, such as `token:<mtk_…>`.
    pub principal: String,
    pub namespace: RequestNamespace,
    pub key: String,
}

/// Refuses a retry key that is empty, longer than
/// [`MAX_REQUEST_KEY_BYTES`], only whitespace, or holds a control character.
pub fn check_request_key(key: &str) -> Result<(), &'static str> {
    if key.is_empty()
        || key.len() > MAX_REQUEST_KEY_BYTES
        || key.trim().is_empty()
        || key.chars().any(char::is_control)
    {
        return Err(INVALID_REQUEST_KEY);
    }
    Ok(())
}

/// The attempt asking for a key, and which hub run makes it.
#[derive(Debug, Clone, Copy)]
pub struct Attempt<'a> {
    pub run: &'a str,
    pub now_ms: u64,
}

/// What a first attempt froze before it dispatched: the message identity
/// and the hub's own record of where it went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestEnvelope {
    pub sender_route: String,
    pub message_id: String,
    pub body: String,
}

/// What the first attempt of a keyed request freezes as it records the
/// message, before it dispatches.
#[derive(Debug, Clone, Copy)]
pub struct Freeze<'a> {
    pub key: &'a RequestKey,
    pub run: &'a str,
    pub envelope: &'a RequestEnvelope,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reserved {
    /// The key is new and now belongs to this attempt.
    Fresh,
    /// The first attempt settled with `result`.
    Replay {
        result: String,
        envelope: Option<RequestEnvelope>,
    },
    /// The key was used for another request.
    Conflict,
    /// The first attempt is still running.
    InFlight,
    /// The first attempt died unsettled, and this attempt took the key over
    /// with whatever it froze.
    Abandoned { envelope: Option<RequestEnvelope> },
}

#[derive(Debug, thiserror::Error)]
pub enum RequestError {
    #[error(transparent)]
    Session(#[from] SessionError),
    #[error("{MAX_MAIL_REQUESTS} retry keys are held already")]
    Full,
    #[error("{MAX_PRINCIPAL_REQUESTS} retry keys of this sender are held already")]
    SenderFull,
    #[error("another attempt took this retry key over")]
    Taken,
}

impl From<rusqlite::Error> for RequestError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Session(error.into())
    }
}

/// This process's hub run, by process id and start time. A reservation
/// another run left unsettled died with that run.
pub fn process_run() -> &'static str {
    static RUN: OnceLock<String> = OnceLock::new();
    RUN.get_or_init(|| {
        let started = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        format!("{}:{started}", process::id())
    })
}

/// Retry keys, on the history's own connection so a reservation commits with
/// the writes it guards.
pub struct MailRequests<'a> {
    database: &'a mut SessionDatabase,
}

impl MessageLog {
    pub fn requests(&mut self) -> MailRequests<'_> {
        MailRequests {
            database: &mut self.database,
        }
    }
}

impl MailRequests<'_> {
    pub fn reserve(
        &mut self,
        key: &RequestKey,
        digest: &[u8],
        attempt: &Attempt<'_>,
    ) -> Result<Reserved, RequestError> {
        let transaction = self
            .database
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let reserved = match existing(&transaction, key, digest, attempt)? {
            Some(reserved) => reserved,
            None => {
                insert(&transaction, key, digest, attempt, 0)?;
                Reserved::Fresh
            }
        };
        transaction.commit()?;
        Ok(reserved)
    }

    /// Lets `attempt` send a settled request again, unless another attempt
    /// of its run does so already; answers whether it may.
    pub fn claim_resend(
        &self,
        key: &RequestKey,
        attempt: &Attempt<'_>,
    ) -> Result<bool, RequestError> {
        Ok(self.database.connection().execute(
            &format!(
                "UPDATE mail_requests SET owner = ?4, claimed_ms = ?5
                 WHERE {KEY_FILTER} AND result IS NOT NULL
                     AND (owner IS NULL OR owner != ?4 OR claimed_ms <= ?6)"
            ),
            params![
                key.principal,
                key.namespace.as_str(),
                key.key,
                attempt.run,
                to_i64(attempt.now_ms, TIME_FIELD)?,
                to_i64(attempt.now_ms.saturating_sub(STALE_ATTEMPT_MS), TIME_FIELD)?
            ],
        )? > 0)
    }

    /// What the request settled with so far, if anything.
    pub fn result(&self, key: &RequestKey) -> Result<Option<String>, RequestError> {
        Ok(self
            .database
            .connection()
            .query_row(
                &format!("SELECT result FROM mail_requests WHERE {KEY_FILTER}"),
                params![key.principal, key.namespace.as_str(), key.key],
                |row| row.get(0),
            )
            .optional()?
            .flatten())
    }

    /// Stores the receipt a repeat answers with, ending whatever attempt
    /// held the key; answers whether the key is still held.
    pub fn settle(&self, key: &RequestKey, result: &str) -> Result<bool, RequestError> {
        Ok(settle(self.database.connection(), key, result)?)
    }

    /// Frees an unsettled key whose attempt sent nothing, so a repeat runs
    /// afresh.
    pub fn abandon(&self, key: &RequestKey) -> Result<bool, RequestError> {
        Ok(abandon(self.database.connection(), key)?.is_some())
    }

    pub fn prune(&self, now_ms: u64) -> Result<usize, RequestError> {
        Ok(prune(self.database.connection(), now_ms)?)
    }

    /// Holds `count` settled caller keys of `principal`, created at `now_ms`.
    #[cfg(debug_assertions)]
    pub fn seed(&self, principal: &str, count: u64, now_ms: u64) -> Result<(), RequestError> {
        self.database.connection().execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1)
             INSERT INTO mail_requests (principal, namespace, key, digest, created_ms,
                 expires_ms, owner, claimed_ms, result)
             SELECT ?2, 'caller', 'seeded-' || i, x'00', ?3, ?4, NULL, ?3, '{}' FROM n",
            params![
                to_i64(count, COUNT_FIELD)?,
                principal,
                to_i64(now_ms, TIME_FIELD)?,
                to_i64(now_ms.saturating_add(REQUEST_RETENTION_MS), TIME_FIELD)?
            ],
        )?;
        Ok(())
    }
}

/// The answer for `key` when an unexpired reservation holds it, taking an
/// abandoned one over for `attempt`.
pub(crate) fn existing(
    connection: &Connection,
    key: &RequestKey,
    digest: &[u8],
    attempt: &Attempt<'_>,
) -> Result<Option<Reserved>, SessionError> {
    let Some(stored) = lookup(connection, key, attempt.now_ms)? else {
        return Ok(None);
    };
    let reserved = stored.judge(digest, attempt);
    if matches!(reserved, Reserved::Abandoned { .. }) {
        connection.execute(
            &format!("UPDATE mail_requests SET owner = ?4, claimed_ms = ?5 WHERE {KEY_FILTER}"),
            params![
                key.principal,
                key.namespace.as_str(),
                key.key,
                attempt.run,
                to_i64(attempt.now_ms, TIME_FIELD)?
            ],
        )?;
    }
    Ok(Some(reserved))
}

/// Reserves a key no unexpired reservation holds, replacing an expired one.
pub(crate) fn insert(
    connection: &Connection,
    key: &RequestKey,
    digest: &[u8],
    attempt: &Attempt<'_>,
    charged_bytes: u64,
) -> Result<(), RequestError> {
    let now = to_i64(attempt.now_ms, TIME_FIELD)?;
    let unexpired = attempt.now_ms.saturating_sub(REQUEST_RETENTION_MS);
    if count_since(connection, &key.principal, None, unexpired)? >= MAX_PRINCIPAL_REQUESTS {
        return Err(RequestError::SenderFull);
    }
    let held: i64 = connection.query_row(
        "SELECT COUNT(*) FROM mail_requests WHERE expires_ms > ?1",
        [now],
        |row| row.get(0),
    )?;
    if from_i64(held, COUNT_FIELD)? >= MAX_MAIL_REQUESTS {
        return Err(RequestError::Full);
    }
    connection.execute(
        "INSERT OR REPLACE INTO mail_requests (principal, namespace, key, digest, created_ms,
             expires_ms, owner, claimed_ms, charged_bytes)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?5, ?8)",
        params![
            key.principal,
            key.namespace.as_str(),
            key.key,
            digest,
            now,
            to_i64(
                attempt.now_ms.saturating_add(REQUEST_RETENTION_MS),
                TIME_FIELD
            )?,
            attempt.run,
            to_i64(charged_bytes, BYTES_FIELD)?
        ],
    )?;
    Ok(())
}

/// Freezes what `run`'s attempt resolved, before it dispatches. The first
/// envelope stays; answers whether this one was recorded.
pub(crate) fn freeze(
    connection: &Connection,
    key: &RequestKey,
    run: &str,
    envelope: &RequestEnvelope,
) -> Result<bool, SessionError> {
    Ok(connection.execute(
        &format!(
            "UPDATE mail_requests SET sender_route = ?5, message_id = ?6, envelope = ?7
             WHERE {KEY_FILTER} AND owner = ?4 AND result IS NULL AND envelope IS NULL"
        ),
        params![
            key.principal,
            key.namespace.as_str(),
            key.key,
            run,
            envelope.sender_route,
            envelope.message_id,
            envelope.body
        ],
    )? > 0)
}

pub(crate) fn settle(
    connection: &Connection,
    key: &RequestKey,
    result: &str,
) -> Result<bool, SessionError> {
    Ok(connection.execute(
        &format!("UPDATE mail_requests SET result = ?4, owner = NULL WHERE {KEY_FILTER}"),
        params![key.principal, key.namespace.as_str(), key.key, result],
    )? > 0)
}

/// Deletes an unsettled reservation, answering what it charged and when it
/// was first admitted.
pub(crate) fn abandon(
    connection: &Connection,
    key: &RequestKey,
) -> Result<Option<(u64, u64)>, SessionError> {
    let freed = connection
        .query_row(
            &format!(
                "DELETE FROM mail_requests WHERE {KEY_FILTER} AND result IS NULL
                 RETURNING charged_bytes, created_ms"
            ),
            params![key.principal, key.namespace.as_str(), key.key],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )
        .optional()?;
    freed
        .map(|(bytes, created)| {
            Ok((
                from_i64(bytes, BYTES_FIELD)?,
                from_i64(created, TIME_FIELD)?,
            ))
        })
        .transpose()
}

/// How many keys `principal` reserved since `since_ms`, in `namespace`
/// or in any, replays excluded.
pub(crate) fn count_since(
    connection: &Connection,
    principal: &str,
    namespace: Option<RequestNamespace>,
    since_ms: u64,
) -> Result<u64, SessionError> {
    let count: i64 = connection.query_row(
        "SELECT COUNT(*) FROM mail_requests
         WHERE principal = ?1 AND created_ms > ?2 AND (?3 IS NULL OR namespace = ?3)",
        params![
            principal,
            to_i64(since_ms, TIME_FIELD)?,
            namespace.map(RequestNamespace::as_str)
        ],
        |row| row.get(0),
    )?;
    from_i64(count, COUNT_FIELD)
}

pub(crate) fn prune(connection: &Connection, now_ms: u64) -> Result<usize, SessionError> {
    Ok(connection.execute(
        "DELETE FROM mail_requests WHERE expires_ms <= ?1",
        [to_i64(now_ms, TIME_FIELD)?],
    )?)
}

struct StoredRequest {
    digest: Vec<u8>,
    owner: Option<String>,
    claimed_ms: u64,
    envelope: Option<RequestEnvelope>,
    result: Option<String>,
}

impl StoredRequest {
    fn judge(self, digest: &[u8], attempt: &Attempt<'_>) -> Reserved {
        if self.digest != digest {
            return Reserved::Conflict;
        }
        let envelope = self.envelope;
        match self.result {
            Some(result) => Reserved::Replay { result, envelope },
            None if self.owner.as_deref() == Some(attempt.run)
                && attempt.now_ms.saturating_sub(self.claimed_ms) < STALE_ATTEMPT_MS =>
            {
                Reserved::InFlight
            }
            None => Reserved::Abandoned { envelope },
        }
    }
}

fn lookup(
    connection: &Connection,
    key: &RequestKey,
    now_ms: u64,
) -> Result<Option<StoredRequest>, SessionError> {
    Ok(connection
        .query_row(
            &format!(
                "SELECT digest, owner, claimed_ms, sender_route, message_id, envelope, result
                 FROM mail_requests WHERE {KEY_FILTER} AND expires_ms > ?4"
            ),
            params![
                key.principal,
                key.namespace.as_str(),
                key.key,
                to_i64(now_ms, TIME_FIELD)?
            ],
            stored_request,
        )
        .optional()?)
}

fn stored_request(row: &Row<'_>) -> rusqlite::Result<StoredRequest> {
    let envelope = match (row.get(3)?, row.get(4)?, row.get(5)?) {
        (Some(sender_route), Some(message_id), Some(body)) => Some(RequestEnvelope {
            sender_route,
            message_id,
            body,
        }),
        _ => None,
    };
    Ok(StoredRequest {
        digest: row.get(0)?,
        owner: row.get(1)?,
        claimed_ms: row_u64(row, 2)?,
        envelope,
        result: row.get(6)?,
    })
}

#[cfg(test)]
mod tests {
    use std::thread;

    use tempfile::{TempDir, tempdir};
    use test_case::test_case;

    use super::{
        Attempt, Freeze, INVALID_REQUEST_KEY, MAX_MAIL_REQUESTS, MAX_PRINCIPAL_REQUESTS,
        MAX_REQUEST_KEY_BYTES, REQUEST_RETENTION_MS, RequestEnvelope, RequestError, RequestKey,
        RequestNamespace, Reserved, STALE_ATTEMPT_MS, check_request_key, freeze,
    };
    use crate::StateDir;
    use crate::messages::{
        MessageAudience, MessageLog, MessageLogError, MessageRef, MessageSender, MessageThread,
        NewMessage, Retention,
    };

    const NOW_MS: u64 = 10_000_000_000;
    const RUN: &str = "run-current";
    const EARLIER_RUN: &str = "run-earlier";
    const PRINCIPAL: &str = "session:ses_brisk-calm-otter";
    const OTHER_PRINCIPAL: &str = "token:mtk_quiet-amber-heron";
    const KEY: &str = "deploy-42";
    const DIGEST: &[u8] = &[1; 32];
    const OTHER_DIGEST: &[u8] = &[2; 32];
    const RESULT: &str = r#"{"message_id":"m-1"}"#;
    const SENDER_ROUTE: &str = "host:session:generation";
    const MESSAGE_ID: &str = "m-1";
    const ENVELOPE: &str = r#"{"to":"@ci-watcher"}"#;
    const RESERVERS: usize = 8;
    const FULL_MESSAGE: &str = "a full table refuses a new key";
    const KEPT_MESSAGE: &str = "a full table keeps every unexpired key";
    const TEXT: &str = "deploy finished";
    const TOPIC: &str = "deploy.finished";
    const UNRECORDED: &str = "a record that fails must leave no envelope behind";

    fn fixture() -> (TempDir, StateDir, MessageLog) {
        let root = tempdir().unwrap();
        let state = StateDir::from_path(root.path().to_path_buf());
        let log = MessageLog::open(&state, &retention(), NOW_MS).unwrap();
        (root, state, log)
    }

    fn retention() -> Retention {
        Retention {
            days: 30,
            max_messages: 50_000,
        }
    }

    fn key(principal: &str, namespace: RequestNamespace) -> RequestKey {
        RequestKey {
            principal: principal.into(),
            namespace,
            key: KEY.into(),
        }
    }

    fn caller_key() -> RequestKey {
        key(PRINCIPAL, RequestNamespace::Caller)
    }

    #[test_case(KEY.to_owned(), true; "plain")]
    #[test_case("ünïcode ключ".to_owned(), true; "unicode")]
    #[test_case("k".repeat(MAX_REQUEST_KEY_BYTES), true; "at_the_limit")]
    #[test_case("é".repeat(MAX_REQUEST_KEY_BYTES / 2 + 1), false; "over_the_limit_in_bytes")]
    #[test_case(String::new(), false; "empty")]
    #[test_case(" \t ".to_owned(), false; "blank")]
    #[test_case("deploy\n42".to_owned(), false; "control_character")]
    fn a_retry_key_is_bounded_nonblank_text(key: String, valid: bool) {
        let expected = if valid {
            Ok(())
        } else {
            Err(INVALID_REQUEST_KEY)
        };
        assert_eq!(check_request_key(&key), expected);
    }

    fn attempt(run: &str, now_ms: u64) -> Attempt<'_> {
        Attempt { run, now_ms }
    }

    fn record_envelope(log: &MessageLog, run: &str) -> bool {
        freeze(log.database.connection(), &caller_key(), run, &envelope()).unwrap()
    }

    fn message() -> NewMessage {
        NewMessage {
            message_id: MESSAGE_ID.into(),
            audience: MessageAudience::Direct,
            sender: MessageSender {
                route: SENDER_ROUTE.into(),
                session: PRINCIPAL.into(),
                name: PRINCIPAL.into(),
                handle: None,
                cwd: None,
                mode: String::new(),
                permission: String::new(),
                external: false,
                hook: None,
                node: None,
                token: None,
                node_label: None,
                hold: false,
                space: None,
            },
            text: TEXT.into(),
            reply_to: None,
            created_ms: NOW_MS,
            thread: None,
        }
    }

    fn envelope() -> RequestEnvelope {
        RequestEnvelope {
            sender_route: SENDER_ROUTE.into(),
            message_id: MESSAGE_ID.into(),
            body: ENVELOPE.into(),
        }
    }

    fn reserve(log: &mut MessageLog, digest: &[u8], attempt: &Attempt<'_>) -> Reserved {
        log.requests()
            .reserve(&caller_key(), digest, attempt)
            .unwrap()
    }

    #[test]
    fn a_repeat_with_the_same_digest_replays_the_settled_result() {
        let (_root, _state, mut log) = fixture();
        let first = attempt(RUN, NOW_MS);
        assert_eq!(reserve(&mut log, DIGEST, &first), Reserved::Fresh);
        assert!(record_envelope(&log, RUN));
        assert!(log.requests().settle(&caller_key(), RESULT).unwrap());
        assert!(!record_envelope(&log, RUN));
        assert_eq!(
            reserve(&mut log, DIGEST, &attempt(EARLIER_RUN, NOW_MS + 1)),
            Reserved::Replay {
                result: RESULT.into(),
                envelope: Some(envelope()),
            }
        );
    }

    #[test]
    fn a_repeat_with_another_digest_is_a_conflict() {
        let (_root, _state, mut log) = fixture();
        let first = attempt(RUN, NOW_MS);
        assert_eq!(reserve(&mut log, DIGEST, &first), Reserved::Fresh);
        assert_eq!(reserve(&mut log, OTHER_DIGEST, &first), Reserved::Conflict);
        log.requests().settle(&caller_key(), RESULT).unwrap();
        assert_eq!(reserve(&mut log, OTHER_DIGEST, &first), Reserved::Conflict);
    }

    #[test]
    fn an_unsettled_reservation_answers_in_flight() {
        let (_root, _state, mut log) = fixture();
        assert_eq!(
            reserve(&mut log, DIGEST, &attempt(RUN, NOW_MS)),
            Reserved::Fresh
        );
        assert_eq!(
            reserve(
                &mut log,
                DIGEST,
                &attempt(RUN, NOW_MS + STALE_ATTEMPT_MS - 1)
            ),
            Reserved::InFlight
        );
    }

    #[test_case(EARLIER_RUN, 0; "another_run")]
    #[test_case(RUN, STALE_ATTEMPT_MS; "a_silent_attempt_of_this_run")]
    fn a_reservation_left_by_an_earlier_hub_run_is_abandoned(left_by: &str, later_ms: u64) {
        let (_root, _state, mut log) = fixture();
        assert_eq!(
            reserve(&mut log, DIGEST, &attempt(left_by, NOW_MS)),
            Reserved::Fresh
        );
        record_envelope(&log, left_by);
        let retry = attempt(RUN, NOW_MS + later_ms);
        assert_eq!(
            reserve(&mut log, DIGEST, &retry),
            Reserved::Abandoned {
                envelope: Some(envelope())
            }
        );
        assert_eq!(reserve(&mut log, DIGEST, &retry), Reserved::InFlight);
        assert!(log.requests().abandon(&caller_key()).unwrap());
        assert_eq!(reserve(&mut log, DIGEST, &retry), Reserved::Fresh);
    }

    #[test_case(key(OTHER_PRINCIPAL, RequestNamespace::Caller); "principal")]
    #[test_case(key(PRINCIPAL, RequestNamespace::Automatic); "namespace")]
    fn keys_of_different_principals_never_collide(other: RequestKey) {
        let (_root, _state, mut log) = fixture();
        let now = attempt(RUN, NOW_MS);
        assert_eq!(reserve(&mut log, DIGEST, &now), Reserved::Fresh);
        log.requests().settle(&caller_key(), RESULT).unwrap();
        assert_eq!(
            log.requests().reserve(&other, OTHER_DIGEST, &now).unwrap(),
            Reserved::Fresh
        );
        assert_eq!(reserve(&mut log, OTHER_DIGEST, &now), Reserved::Conflict);
    }

    #[test]
    fn concurrent_reservations_leave_one_fresh() {
        let (_root, state, _log) = fixture();
        let fresh = thread::scope(|scope| {
            let reservers: Vec<_> = (0..RESERVERS)
                .map(|_| {
                    let state = &state;
                    scope.spawn(move || {
                        let mut log = MessageLog::open(state, &retention(), NOW_MS).unwrap();
                        reserve(&mut log, DIGEST, &attempt(RUN, NOW_MS))
                    })
                })
                .collect();
            reservers
                .into_iter()
                .map(|reserver| reserver.join().unwrap())
                .filter(|reserved| *reserved == Reserved::Fresh)
                .count()
        });
        assert_eq!(fresh, 1);
    }

    #[test]
    fn expired_keys_are_pruned_and_reusable() {
        let (_root, _state, mut log) = fixture();
        assert_eq!(
            reserve(&mut log, DIGEST, &attempt(RUN, NOW_MS)),
            Reserved::Fresh
        );
        log.requests().settle(&caller_key(), RESULT).unwrap();
        let expiry = NOW_MS + REQUEST_RETENTION_MS;
        assert_eq!(log.requests().prune(expiry - 1).unwrap(), 0);
        assert_eq!(
            reserve(&mut log, OTHER_DIGEST, &attempt(RUN, expiry)),
            Reserved::Fresh
        );
        assert_eq!(
            log.requests().prune(expiry + REQUEST_RETENTION_MS).unwrap(),
            1
        );
        assert_eq!(
            reserve(
                &mut log,
                DIGEST,
                &attempt(RUN, expiry + REQUEST_RETENTION_MS)
            ),
            Reserved::Fresh
        );
    }

    fn seed(log: &mut MessageLog, principal: &str) {
        log.requests()
            .seed(principal, MAX_PRINCIPAL_REQUESTS, NOW_MS)
            .unwrap();
    }

    #[test]
    fn a_full_table_refuses_new_keys_and_evicts_none() {
        let (_root, _state, mut log) = fixture();
        let principals = MAX_MAIL_REQUESTS / MAX_PRINCIPAL_REQUESTS;
        for index in 0..principals {
            seed(&mut log, &format!("{OTHER_PRINCIPAL}-{index}"));
        }
        assert!(
            matches!(
                log.requests()
                    .reserve(&caller_key(), DIGEST, &attempt(RUN, NOW_MS)),
                Err(RequestError::Full)
            ),
            "{FULL_MESSAGE}"
        );
        assert_eq!(log.requests().prune(NOW_MS).unwrap(), 0, "{KEPT_MESSAGE}");
    }

    #[test]
    fn a_sender_at_its_share_is_refused_while_others_reserve() {
        let (_root, _state, mut log) = fixture();
        seed(&mut log, PRINCIPAL);
        let now = attempt(RUN, NOW_MS);
        assert!(matches!(
            log.requests().reserve(&caller_key(), DIGEST, &now),
            Err(RequestError::SenderFull)
        ));
        assert_eq!(
            log.requests()
                .reserve(
                    &key(OTHER_PRINCIPAL, RequestNamespace::Caller),
                    DIGEST,
                    &now
                )
                .unwrap(),
            Reserved::Fresh
        );
        let expired = attempt(RUN, NOW_MS + REQUEST_RETENTION_MS);
        assert_eq!(reserve(&mut log, DIGEST, &expired), Reserved::Fresh);
    }

    #[test]
    fn one_attempt_at_a_time_sends_a_settled_request_again() {
        let (_root, _state, mut log) = fixture();
        let first = attempt(RUN, NOW_MS);
        reserve(&mut log, DIGEST, &first);
        log.requests().settle(&caller_key(), RESULT).unwrap();
        let claim = |log: &mut MessageLog, attempt: &Attempt<'_>| {
            log.requests().claim_resend(&caller_key(), attempt).unwrap()
        };
        assert!(claim(&mut log, &first));
        assert!(!claim(&mut log, &first));
        assert!(claim(&mut log, &attempt(EARLIER_RUN, NOW_MS)));
        assert!(claim(
            &mut log,
            &attempt(EARLIER_RUN, NOW_MS + STALE_ATTEMPT_MS)
        ));
        log.requests().settle(&caller_key(), RESULT).unwrap();
        assert!(claim(&mut log, &first));
        assert_eq!(
            log.requests().result(&caller_key()).unwrap().as_deref(),
            Some(RESULT)
        );
    }

    #[test]
    fn a_failed_record_freezes_nothing() {
        let (_root, _state, mut log) = fixture();
        reserve(&mut log, DIGEST, &attempt(RUN, NOW_MS));
        let freeze = Freeze {
            key: &caller_key(),
            run: RUN,
            envelope: &envelope(),
        };
        let unknown_root = MessageRef {
            seq: i64::MAX,
            sender_route: SENDER_ROUTE.into(),
            message_id: MESSAGE_ID.into(),
        };
        let thread_reply = NewMessage {
            audience: MessageAudience::Topic(TEXT.into()),
            thread: Some(MessageThread {
                root: unknown_root.clone(),
                parent: unknown_root,
            }),
            ..message()
        };
        assert!(matches!(
            log.record_fan_out(&thread_reply, None, &[], usize::MAX, 0, Some(freeze)),
            Err(MessageLogError::UnknownThread)
        ));
        log.save_topic(TOPIC, "", true, 0, NOW_MS).unwrap();
        let archived = NewMessage {
            audience: MessageAudience::Topic(TOPIC.into()),
            ..message()
        };
        assert!(matches!(
            log.record_fan_out(&archived, None, &[], usize::MAX, 0, Some(freeze)),
            Err(MessageLogError::TopicArchived)
        ));
        assert_eq!(
            reserve(&mut log, DIGEST, &attempt(EARLIER_RUN, NOW_MS)),
            Reserved::Abandoned { envelope: None },
            "{UNRECORDED}"
        );
        assert!(matches!(
            log.record_fan_out(&message(), None, &[], usize::MAX, 0, Some(freeze)),
            Err(MessageLogError::Request(RequestError::Taken))
        ));
        let taken_over = Freeze {
            run: EARLIER_RUN,
            ..freeze
        };
        log.record_fan_out(&message(), None, &[], usize::MAX, 0, Some(taken_over))
            .unwrap();
        assert!(log.recorded(SENDER_ROUTE, MESSAGE_ID).unwrap().is_some());
    }
}
