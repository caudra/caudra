use std::ops::Range;

use rusqlite::{Connection, Row, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::{LedgerPurpose, TurnUsage, UsageLedger};
use crate::id::{CallId, ComputerId, NodeId, RequestId};
use crate::now_epoch;
use crate::sessions::{SessionDatabase, SessionError, from_i64, id_from_row, insert_usage, to_i64};

const MICROS_PER_USD: f64 = 1_000_000.0;
const MAX_LABEL_BYTES: usize = 256;
const TABLE: &str = "inference_attempts";
const FIRST_ATTEMPT: u32 = 1;

pub(crate) const TABLES: &str = r#"
CREATE TABLE inference_attempts (
    host           BLOB NOT NULL,
    computer       BLOB NOT NULL,
    request        BLOB NOT NULL,
    attempt        INTEGER NOT NULL CHECK (attempt > 0),
    guest          BLOB NOT NULL,
    parent         BLOB NOT NULL,
    provider       TEXT NOT NULL,
    account        TEXT NOT NULL,
    model          TEXT NOT NULL,
    effort         TEXT,
    purpose        TEXT NOT NULL,
    subscription   INTEGER NOT NULL,
    ephemeral      INTEGER NOT NULL,
    started_at     INTEGER NOT NULL,
    max_tokens     INTEGER NOT NULL CHECK (max_tokens > 0),
    max_micros     INTEGER NOT NULL CHECK (max_micros > 0),
    state          TEXT NOT NULL DEFAULT 'reserved'
        CHECK (state IN ('reserved', 'unresolved', 'settled', 'retryable')),
    input          INTEGER,
    cache_read     INTEGER,
    cache_creation INTEGER,
    output         INTEGER,
    reasoning      INTEGER,
    duration_ms    INTEGER,
    cost_micros    INTEGER,
    tokens         INTEGER AS (input + cache_read + cache_creation + output),
    CHECK ((state IN ('settled', 'retryable')) = (cost_micros IS NOT NULL)),
    CHECK ((cost_micros IS NULL) = (tokens IS NULL)),
    PRIMARY KEY (host, computer, request, attempt)
) STRICT;
CREATE INDEX inference_period ON inference_attempts (host, computer, started_at);
CREATE INDEX inference_parent ON inference_attempts (host, computer, parent, started_at);
CREATE INDEX inference_active ON inference_attempts (host, computer, parent) WHERE state = 'reserved';
CREATE INDEX inference_unknown ON inference_attempts (state) WHERE state = 'unresolved';
"#;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Machine {
    pub host: NodeId,
    pub computer: ComputerId,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attempt {
    pub machine: Machine,
    pub request: RequestId,
    pub number: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Amounts {
    pub tokens: u64,
    pub cost_micros: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reservation {
    pub id: Attempt,
    pub guest: NodeId,
    pub parent: CallId,
    pub provider: String,
    pub account: String,
    pub model: String,
    pub effort: Option<String>,
    pub purpose: LedgerPurpose,
    pub subscription: bool,
    pub maximum: Amounts,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Quota {
    pub maximum: Amounts,
    pub attempts: u32,
    pub concurrent: u32,
}

#[derive(Debug, Clone)]
pub struct Limits {
    pub period: Range<u64>,
    pub computer: Quota,
    pub parent: Quota,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Usage {
    pub input: u32,
    pub cache_read: u32,
    pub cache_creation: u32,
    pub output: u32,
    pub reasoning: u32,
    pub duration_ms: u32,
    pub cost_micros: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Unresolved,
    Known { usage: Usage, retryable: bool },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Receipt {
    pub reservation: Reservation,
    pub started_at: u64,
    pub ephemeral: bool,
    pub outcome: Option<Outcome>,
}

#[must_use]
#[derive(Debug, PartialEq, Eq)]
pub enum Admission {
    Dispatch,
    Existing,
}

#[derive(Debug, Error)]
pub enum InferenceError {
    #[error("invalid inference reservation or billing period")]
    Invalid,
    #[error("no reservation exists for this attempt")]
    Missing,
    #[error("the attempt already has a different reservation or outcome")]
    Conflict,
    #[error("the previous attempt did not authorize a retry")]
    RetryDenied,
    #[error("too many inference requests are running")]
    Concurrency,
    #[error("no inference requests remain in this period")]
    Requests,
    #[error("this request would exceed the inference token quota")]
    Tokens,
    #[error("this request would exceed the inference spending limit")]
    Spend,
    #[error(transparent)]
    Storage(#[from] SessionError),
}

impl From<rusqlite::Error> for InferenceError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Storage(error.into())
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct ComputerUsage {
    #[serde(flatten)]
    pub machine: Machine,
    pub attempts: u64,
    pub active: u64,
    pub unresolved: u64,
    pub settled: Amounts,
    /// The part of the settled cost that a subscription covered.
    pub subscription_micros: u64,
    /// The most that attempts without a known cost may have spent.
    pub held: Amounts,
}

impl UsageLedger {
    pub fn reserve_inference(
        &mut self,
        reservation: &Reservation,
        limits: &Limits,
    ) -> Result<Admission, InferenceError> {
        let tx = self
            .database
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let id = &reservation.id;
        if let Some(existing) = receipt(&tx, id)? {
            return if existing.reservation == *reservation {
                Ok(Admission::Existing)
            } else {
                Err(InferenceError::Conflict)
            };
        }
        let now = now_epoch();
        let valid_label = |label: &str| {
            !label.trim().is_empty()
                && label.len() <= MAX_LABEL_BYTES
                && !label.contains(char::is_control)
        };
        if id.number < FIRST_ATTEMPT
            || !limits.period.contains(&now)
            || reservation.maximum.tokens == 0
            || reservation.maximum.cost_micros == 0
            || !valid_label(&reservation.provider)
            || !valid_label(&reservation.account)
            || !valid_label(&reservation.model)
            || !reservation.effort.as_deref().is_none_or(valid_label)
        {
            return Err(InferenceError::Invalid);
        }
        if id.number > FIRST_ATTEMPT {
            let previous = Attempt {
                number: id.number - 1,
                ..id.clone()
            };
            let Some(Receipt {
                reservation: prior,
                outcome:
                    Some(Outcome::Known {
                        retryable: true, ..
                    }),
                ..
            }) = receipt(&tx, &previous)?
            else {
                return Err(InferenceError::RetryDenied);
            };
            if prior.parent != reservation.parent
                || prior.guest != reservation.guest
                || prior.purpose != reservation.purpose
            {
                return Err(InferenceError::RetryDenied);
            }
        }
        limits
            .computer
            .check(&tx, reservation, &limits.period, None)?;
        limits.parent.check(
            &tx,
            reservation,
            &(0..limits.period.end),
            Some(reservation.parent),
        )?;
        tx.execute(
            "INSERT INTO inference_attempts (host, computer, request, attempt, guest, parent,
                 provider, account, model, effort, purpose, subscription, ephemeral, started_at,
                 max_tokens, max_micros)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
            params![
                id.machine.host.as_bytes().as_slice(),
                id.machine.computer.as_bytes().as_slice(),
                id.request.as_bytes().as_slice(),
                id.number,
                reservation.guest.as_bytes().as_slice(),
                reservation.parent.as_bytes().as_slice(),
                reservation.provider,
                reservation.account,
                reservation.model,
                reservation.effort,
                reservation.purpose.storage_name(),
                reservation.subscription,
                self.ephemeral || reservation.purpose == LedgerPurpose::Incognito,
                to_i64(now, TABLE)?,
                to_i64(reservation.maximum.tokens, TABLE)?,
                to_i64(reservation.maximum.cost_micros, TABLE)?
            ],
        )?;
        tx.commit()?;
        Ok(Admission::Dispatch)
    }

    pub fn inference_receipt(&self, id: &Attempt) -> Result<Option<Receipt>, SessionError> {
        receipt(self.database.connection(), id)
    }

    pub fn settle_inference(
        &mut self,
        id: &Attempt,
        outcome: &Outcome,
    ) -> Result<(), InferenceError> {
        let tx = self
            .database
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let prior = receipt(&tx, id)?.ok_or(InferenceError::Missing)?;
        if prior.outcome.as_ref() == Some(outcome) {
            return Ok(());
        }
        if matches!(prior.outcome, Some(Outcome::Known { .. })) {
            return Err(InferenceError::Conflict);
        }
        let (state, usage) = match outcome {
            Outcome::Unresolved => ("unresolved", None),
            Outcome::Known { usage, retryable } => (
                if *retryable { "retryable" } else { "settled" },
                Some(usage),
            ),
        };
        tx.execute(
            "UPDATE inference_attempts SET state = ?5, input = ?6, cache_read = ?7, cache_creation = ?8,
                 output = ?9, reasoning = ?10, duration_ms = ?11, cost_micros = ?12
             WHERE host = ?1 AND computer = ?2 AND request = ?3 AND attempt = ?4",
            params![id.machine.host.as_bytes().as_slice(), id.machine.computer.as_bytes().as_slice(),
                id.request.as_bytes().as_slice(), id.number, state, usage.map(|u| u.input),
                usage.map(|u| u.cache_read), usage.map(|u| u.cache_creation), usage.map(|u| u.output),
                usage.map(|u| u.reasoning), usage.map(|u| u.duration_ms),
                usage.map(|u| to_i64(u.cost_micros, TABLE)).transpose()?],
        )?;
        if let Some(usage) = usage {
            let reservation = prior.reservation;
            let turn = TurnUsage {
                provider: reservation.provider,
                provider_account: reservation.account,
                model: reservation.model,
                purpose: reservation.purpose,
                cwd: String::new(),
                subscription: reservation.subscription,
                input: usage.input.into(),
                output: usage.output.into(),
                cache_creation: usage.cache_creation.into(),
                cache_read: usage.cache_read.into(),
                cost: Some(usage.cost_micros as f64 / MICROS_PER_USD),
            };
            insert_usage(&tx, &turn.entry(prior.started_at, prior.ephemeral))?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn recover_inference(&mut self) -> Result<usize, SessionError> {
        Ok(self.database.connection().execute(
            "UPDATE inference_attempts SET state = 'unresolved' WHERE state = 'reserved'",
            [],
        )?)
    }

    pub fn visit_unresolved_inference(
        &self,
        mut visit: impl FnMut(Receipt),
    ) -> Result<(), SessionError> {
        let mut statement = self
            .database
            .connection()
            .prepare("SELECT * FROM inference_attempts WHERE state = 'unresolved'")?;
        for row in statement.query_and_then([], read_receipt)? {
            visit(row?);
        }
        Ok(())
    }
}

impl SessionDatabase {
    /// What each computer spent on models in `period`.
    pub fn computer_usage(&self, period: Range<u64>) -> Result<Vec<ComputerUsage>, SessionError> {
        let mut statement = self.connection().prepare(
            "SELECT host, computer, count(*), sum(state = 'reserved'), sum(state = 'unresolved'),
                    sum(coalesce(tokens, 0)), sum(coalesce(cost_micros, 0)),
                    sum(CASE WHEN subscription THEN coalesce(cost_micros, 0) ELSE 0 END),
                    sum(CASE WHEN tokens IS NULL THEN max_tokens ELSE 0 END),
                    sum(CASE WHEN cost_micros IS NULL THEN max_micros ELSE 0 END)
             FROM inference_attempts WHERE started_at >= ?1 AND started_at < ?2
             GROUP BY host, computer ORDER BY host, computer",
        )?;
        statement
            .query_and_then(
                [to_i64(period.start, TABLE)?, to_i64(period.end, TABLE)?],
                |row| {
                    let amount = |i: usize| from_i64(row.get(i)?, TABLE);
                    Ok(ComputerUsage {
                        machine: machine(row)?,
                        attempts: amount(2)?,
                        active: amount(3)?,
                        unresolved: amount(4)?,
                        settled: Amounts {
                            tokens: amount(5)?,
                            cost_micros: amount(6)?,
                        },
                        subscription_micros: amount(7)?,
                        held: Amounts {
                            tokens: amount(8)?,
                            cost_micros: amount(9)?,
                        },
                    })
                },
            )?
            .collect()
    }
}

impl Quota {
    fn check(
        &self,
        db: &Connection,
        reservation: &Reservation,
        period: &Range<u64>,
        parent: Option<CallId>,
    ) -> Result<(), InferenceError> {
        let machine = &reservation.id.machine;
        let (active, attempts, tokens, micros): (u32, u32, i64, i64) = db.query_row(
            "SELECT (SELECT count(*) FROM inference_attempts WHERE host = ?1 AND computer = ?2
                        AND (?3 IS NULL OR parent = ?3) AND state = 'reserved'),
                    count(*), coalesce(sum(coalesce(tokens, max_tokens)), 0),
                    coalesce(sum(coalesce(cost_micros, max_micros)), 0)
             FROM inference_attempts WHERE host = ?1 AND computer = ?2 AND (?3 IS NULL OR parent = ?3)
                AND started_at >= ?4 AND started_at < ?5",
            params![machine.host.as_bytes().as_slice(), machine.computer.as_bytes().as_slice(),
                parent.as_ref().map(|id| id.as_bytes().as_slice()), to_i64(period.start, TABLE)?, to_i64(period.end, TABLE)?],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
        if active >= self.concurrent {
            return Err(InferenceError::Concurrency);
        }
        if attempts >= self.attempts {
            return Err(InferenceError::Requests);
        }
        let remaining = |limit: u64, used| -> Result<u64, InferenceError> {
            if limit > i64::MAX as u64 {
                return Err(InferenceError::Invalid);
            }
            Ok(limit.saturating_sub(from_i64(used, TABLE)?))
        };
        if reservation.maximum.tokens > remaining(self.maximum.tokens, tokens)? {
            return Err(InferenceError::Tokens);
        }
        if reservation.maximum.cost_micros > remaining(self.maximum.cost_micros, micros)? {
            return Err(InferenceError::Spend);
        }
        Ok(())
    }
}

fn receipt(db: &Connection, id: &Attempt) -> Result<Option<Receipt>, SessionError> {
    let mut statement = db.prepare_cached(
        "SELECT * FROM inference_attempts WHERE host = ?1 AND computer = ?2 AND request = ?3 AND attempt = ?4",
    )?;
    statement
        .query_and_then(
            params![
                id.machine.host.as_bytes().as_slice(),
                id.machine.computer.as_bytes().as_slice(),
                id.request.as_bytes().as_slice(),
                id.number
            ],
            read_receipt,
        )?
        .next()
        .transpose()
}

fn machine(row: &Row<'_>) -> Result<Machine, SessionError> {
    Ok(Machine {
        host: id_from_row(row, 0)?,
        computer: id_from_row(row, 1)?,
    })
}

fn read_receipt(row: &Row<'_>) -> Result<Receipt, SessionError> {
    let state: String = row.get("state")?;
    let outcome = match state.as_str() {
        "reserved" => None,
        "unresolved" => Some(Outcome::Unresolved),
        "settled" | "retryable" => Some(Outcome::Known {
            usage: Usage {
                input: row.get("input")?,
                cache_read: row.get("cache_read")?,
                cache_creation: row.get("cache_creation")?,
                output: row.get("output")?,
                reasoning: row.get("reasoning")?,
                duration_ms: row.get("duration_ms")?,
                cost_micros: from_i64(row.get("cost_micros")?, TABLE)?,
            },
            retryable: state == "retryable",
        }),
        _ => {
            return Err(SessionError::CorruptDatabaseValue {
                field: "inference_attempts.state",
                reason: state,
            });
        }
    };
    let purpose: String = row.get("purpose")?;
    Ok(Receipt {
        reservation: Reservation {
            id: Attempt {
                machine: machine(row)?,
                request: id_from_row(row, 2)?,
                number: row.get("attempt")?,
            },
            guest: id_from_row(row, 4)?,
            parent: id_from_row(row, 5)?,
            provider: row.get("provider")?,
            account: row.get("account")?,
            model: row.get("model")?,
            effort: row.get("effort")?,
            purpose: LedgerPurpose::from_storage_name(&purpose).ok_or(
                SessionError::CorruptDatabaseValue {
                    field: "inference_attempts.purpose",
                    reason: purpose,
                },
            )?,
            subscription: row.get("subscription")?,
            maximum: Amounts {
                tokens: from_i64(row.get("max_tokens")?, TABLE)?,
                cost_micros: from_i64(row.get("max_micros")?, TABLE)?,
            },
        },
        started_at: from_i64(row.get("started_at")?, TABLE)?,
        ephemeral: row.get("ephemeral")?,
        outcome,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Barrier;
    use std::thread;

    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        Admission, Amounts, Attempt, ComputerUsage, InferenceError, Limits, Machine, Outcome,
        Quota, Reservation, Usage,
    };
    use crate::StateDir;
    use crate::id::{CallId, ComputerId, NodeId, RequestId};
    use crate::provider_accounts::rename_provider_account_history;
    use crate::provider_rename::rename_provider_history;
    use crate::usage_ledger::{LedgerPurpose, UsageLedger, bucket_for};

    const PERIOD_END: u64 = i64::MAX as u64;
    const COST: u64 = 125_000;
    const TOKENS: u64 = 30;
    const MAXIMUM: Amounts = Amounts {
        tokens: 100,
        cost_micros: 500_000,
    };

    fn setup() -> (TempDir, StateDir, UsageLedger) {
        let temp = TempDir::new().unwrap();
        let state = StateDir::from_path(temp.path().to_owned());
        let ledger = UsageLedger::open(&state).unwrap();
        (temp, state, ledger)
    }

    fn reservation() -> Reservation {
        Reservation {
            id: Attempt {
                machine: Machine {
                    host: NodeId::generate(),
                    computer: ComputerId::generate(),
                },
                request: RequestId::generate(),
                number: 1,
            },
            guest: NodeId::generate(),
            parent: CallId::generate(),
            provider: "test".into(),
            account: "work".into(),
            model: "test-model".into(),
            effort: Some("high".into()),
            purpose: LedgerPurpose::Compaction,
            subscription: false,
            maximum: MAXIMUM,
        }
    }

    fn limits() -> Limits {
        let quota = Quota {
            maximum: Amounts {
                tokens: 200,
                cost_micros: 1_000_000,
            },
            attempts: 2,
            concurrent: 2,
        };
        Limits {
            period: 0..PERIOD_END,
            computer: quota.clone(),
            parent: quota,
        }
    }

    fn known(retryable: bool) -> Outcome {
        Outcome::Known {
            usage: Usage {
                input: 10,
                output: 5,
                cache_creation: 3,
                cache_read: 12,
                reasoning: 2,
                duration_ms: 500,
                cost_micros: COST,
            },
            retryable,
        }
    }

    fn reserve(ledger: &mut UsageLedger, request: &Reservation) {
        assert_eq!(
            ledger.reserve_inference(request, &limits()).unwrap(),
            Admission::Dispatch
        );
    }

    #[test]
    fn invalid_bounds_and_overflows_never_authorize_dispatch() {
        let (_temp, _state, mut ledger) = setup();
        let mut request = reservation();
        let mut policy = limits();
        policy.period = 0..1;
        assert!(matches!(
            ledger.reserve_inference(&request, &policy),
            Err(InferenceError::Invalid)
        ));
        policy = limits();
        policy.computer.maximum.cost_micros = u64::MAX;
        assert!(matches!(
            ledger.reserve_inference(&request, &policy),
            Err(InferenceError::Invalid)
        ));
        request.maximum.tokens = 0;
        assert!(matches!(
            ledger.reserve_inference(&request, &limits()),
            Err(InferenceError::Invalid)
        ));
        request.maximum = MAXIMUM;
        request.maximum.cost_micros = 0;
        assert!(matches!(
            ledger.reserve_inference(&request, &limits()),
            Err(InferenceError::Invalid)
        ));
        assert!(ledger.inference_receipt(&request.id).unwrap().is_none());
    }

    #[test]
    fn provider_overage_counts_in_full_and_stops_further_spending() {
        let (_temp, _state, mut ledger) = setup();
        let mut request = reservation();
        request.maximum.cost_micros = COST - 1;
        reserve(&mut ledger, &request);
        ledger.settle_inference(&request.id, &known(false)).unwrap();
        let mut policy = limits();
        policy.computer.maximum.cost_micros = COST - 1;
        request.id.request = RequestId::generate();
        request.maximum.cost_micros = 1;
        assert!(matches!(
            ledger.reserve_inference(&request, &policy),
            Err(InferenceError::Spend)
        ));
        assert_eq!(
            ledger.database.computer_usage(policy.period).unwrap()[0]
                .settled
                .cost_micros,
            COST
        );
    }

    #[test]
    fn late_settlement_follows_a_provider_and_account_rename() {
        let (_temp, state, mut ledger) = setup();
        let request = reservation();
        reserve(&mut ledger, &request);
        let provider = "renamed";
        let account = "team";
        rename_provider_history(&state, &request.provider, provider).unwrap();
        rename_provider_account_history(&state, provider, &request.account, account, &|_, _| None)
            .unwrap();
        ledger.settle_inference(&request.id, &known(false)).unwrap();
        let buckets = ledger.buckets(None).unwrap();
        assert_eq!(buckets[0].provider, provider);
        assert_eq!(buckets[0].provider_account, account);
    }

    #[test]
    fn replay_after_reopen_cannot_dispatch_or_roll_up_twice() {
        let (_temp, state, mut ledger) = setup();
        let request = reservation();
        reserve(&mut ledger, &request);
        let mut changed = request.clone();
        changed.guest = NodeId::generate();
        assert!(matches!(
            ledger.reserve_inference(&changed, &limits()),
            Err(InferenceError::Conflict)
        ));
        ledger.settle_inference(&request.id, &known(false)).unwrap();
        drop(ledger);

        let mut ledger = UsageLedger::open(&state).unwrap();
        assert_eq!(
            ledger.reserve_inference(&request, &limits()).unwrap(),
            Admission::Existing
        );
        ledger.settle_inference(&request.id, &known(false)).unwrap();
        assert!(matches!(
            ledger.settle_inference(&request.id, &known(true)),
            Err(InferenceError::Conflict)
        ));
        let receipt = ledger.inference_receipt(&request.id).unwrap().unwrap();
        assert_eq!(receipt.reservation, request);
        assert_eq!(receipt.outcome, Some(known(false)));
        let buckets = ledger.buckets(None).unwrap();
        assert_eq!(buckets.len(), 1);
        let bucket = &buckets[0];
        assert_eq!(bucket.bucket_start, bucket_for(receipt.started_at));
        assert_eq!(bucket.priced_turns, 1);
        assert_eq!(bucket.cost, 0.125);
        assert_eq!(bucket.tokens(), TOKENS);
        assert_eq!(bucket.purpose, request.purpose.storage_name());
        assert_eq!(
            ledger
                .database
                .computer_usage(receipt.started_at..receipt.started_at + 1)
                .unwrap(),
            [ComputerUsage {
                machine: request.id.machine,
                attempts: 1,
                active: 0,
                unresolved: 0,
                settled: Amounts {
                    tokens: TOKENS,
                    cost_micros: COST
                },
                subscription_micros: 0,
                held: Amounts::default(),
            }]
        );
        assert!(
            ledger
                .database
                .computer_usage(0..receipt.started_at)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn reservation_and_rollup_survive_a_failed_ledger_write_atomically() {
        let (_temp, _state, mut ledger) = setup();
        let request = reservation();
        reserve(&mut ledger, &request);
        ledger.database.connection().execute_batch(
            "CREATE TEMP TRIGGER fail_usage AFTER INSERT ON usage_ledger BEGIN SELECT RAISE(FAIL, 'full'); END;",
        ).unwrap();
        assert!(ledger.settle_inference(&request.id, &known(false)).is_err());
        assert!(ledger.buckets(None).unwrap().is_empty());
        assert_eq!(
            ledger
                .inference_receipt(&request.id)
                .unwrap()
                .unwrap()
                .outcome,
            None
        );
        ledger
            .database
            .connection()
            .execute_batch("DROP TRIGGER fail_usage")
            .unwrap();
        ledger.settle_inference(&request.id, &known(false)).unwrap();
        assert_eq!(ledger.lifetime().unwrap().turns(), 1);
    }

    #[test_case(true; "crash")]
    #[test_case(false; "provider_timeout")]
    fn ambiguous_dispatch_holds_budget_until_reconciled(crash: bool) {
        let (_temp, state, mut ledger) = setup();
        let mut request = reservation();
        reserve(&mut ledger, &request);
        if !crash {
            ledger
                .settle_inference(&request.id, &Outcome::Unresolved)
                .unwrap();
        }
        drop(ledger);
        let mut ledger = UsageLedger::open(&state).unwrap();
        assert_eq!(ledger.recover_inference().unwrap(), usize::from(crash));
        assert_eq!(ledger.recover_inference().unwrap(), 0);
        let mut pending = Vec::new();
        ledger
            .visit_unresolved_inference(|r| pending.push(r))
            .unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].reservation, request);
        assert_eq!(pending[0].outcome, Some(Outcome::Unresolved));
        assert!(ledger.buckets(None).unwrap().is_empty());
        assert_eq!(
            ledger.reserve_inference(&request, &limits()).unwrap(),
            Admission::Existing
        );
        let id = request.id.clone();
        request.id.number = 2;
        assert!(matches!(
            ledger.reserve_inference(&request, &limits()),
            Err(InferenceError::RetryDenied)
        ));
        let mut limits = limits();
        limits.computer.concurrent = 1;
        limits.computer.maximum.cost_micros = MAXIMUM.cost_micros + COST;
        request.id.number = 1;
        request.id.request = RequestId::generate();
        assert!(matches!(
            ledger.reserve_inference(&request, &limits),
            Err(InferenceError::Spend)
        ));
        let totals = ledger
            .database
            .computer_usage(limits.period.clone())
            .unwrap();
        assert_eq!(totals[0].held, MAXIMUM);
        assert_eq!((totals[0].active, totals[0].unresolved), (0, 1));
        ledger.settle_inference(&id, &known(false)).unwrap();
        assert_eq!(
            ledger.reserve_inference(&request, &limits).unwrap(),
            Admission::Dispatch
        );
        assert_eq!(
            ledger.database.computer_usage(limits.period).unwrap()[0].unresolved,
            0
        );
    }

    #[test]
    fn retries_require_the_immediate_predecessor_and_the_same_parent() {
        let (_temp, _state, mut ledger) = setup();
        let first = reservation();
        reserve(&mut ledger, &first);
        let mut next = first.clone();
        next.id.number = 2;
        assert!(matches!(
            ledger.reserve_inference(&next, &limits()),
            Err(InferenceError::RetryDenied)
        ));
        ledger.settle_inference(&first.id, &known(true)).unwrap();
        next.id.number = 3;
        assert!(matches!(
            ledger.reserve_inference(&next, &limits()),
            Err(InferenceError::RetryDenied)
        ));
        next.id.number = 2;
        next.parent = CallId::generate();
        assert!(matches!(
            ledger.reserve_inference(&next, &limits()),
            Err(InferenceError::RetryDenied)
        ));
        next.parent = first.parent;
        let mut limits = limits();
        limits.parent.attempts = 1;
        assert!(matches!(
            ledger.reserve_inference(&next, &limits),
            Err(InferenceError::Requests)
        ));
        reserve(&mut ledger, &next);
        ledger.settle_inference(&next.id, &known(false)).unwrap();
        assert_eq!(ledger.lifetime().unwrap().total_tokens(), 2 * TOKENS);
        next.id.number = 3;
        assert!(matches!(
            ledger.reserve_inference(&next, &limits),
            Err(InferenceError::RetryDenied)
        ));
    }

    #[test_case(true; "host")]
    #[test_case(false; "computer")]
    fn same_logical_id_on_another_machine_is_independent(other_host: bool) {
        let (_temp, _state, mut ledger) = setup();
        let mut first = reservation();
        let mut limits = limits();
        limits.computer.attempts = 1;
        reserve(&mut ledger, &first);
        if other_host {
            first.id.machine.host = NodeId::generate();
        } else {
            first.id.machine.computer = ComputerId::generate();
        }
        assert_eq!(
            ledger.reserve_inference(&first, &limits).unwrap(),
            Admission::Dispatch
        );
        assert_eq!(
            ledger.database.computer_usage(limits.period).unwrap().len(),
            2
        );
    }

    #[test_case(true; "same_attempt")]
    #[test_case(false; "different_parents_compete_for_money")]
    fn simultaneous_writers_authorize_one_dispatch(replay: bool) {
        let (_temp, state, mut first) = setup();
        let mut second = UsageLedger::open(&state).unwrap();
        let request = reservation();
        let mut other = request.clone();
        if !replay {
            other.id.request = RequestId::generate();
            other.parent = CallId::generate();
        }
        let mut limits = limits();
        limits.computer.maximum.cost_micros = MAXIMUM.cost_micros;
        let barrier = Barrier::new(2);
        let run = |ledger: &mut UsageLedger, reservation: &Reservation| {
            barrier.wait();
            match ledger.reserve_inference(reservation, &limits) {
                Ok(Admission::Dispatch) => true,
                Ok(Admission::Existing) if replay => false,
                Err(InferenceError::Spend) if !replay => false,
                result => panic!("unexpected admission: {result:?}"),
            }
        };
        thread::scope(|scope| {
            let writer = scope.spawn(|| run(&mut first, &request));
            let dispatched = run(&mut second, &other);
            assert_ne!(writer.join().unwrap(), dispatched);
        });
        assert_eq!(
            first.database.computer_usage(limits.period).unwrap()[0].attempts,
            1
        );
    }

    #[test]
    fn limits_count_descendants_including_cache_but_not_reasoning_twice() {
        let (_temp, _state, mut ledger) = setup();
        let mut request = reservation();
        reserve(&mut ledger, &request);
        let first = request.id.clone();
        request.id.request = RequestId::generate();
        request.purpose = LedgerPurpose::Title;
        let mut limits = limits();
        limits.parent.concurrent = 1;
        assert!(matches!(
            ledger.reserve_inference(&request, &limits),
            Err(InferenceError::Concurrency)
        ));
        ledger.settle_inference(&first, &known(false)).unwrap();
        limits.parent.maximum.tokens = MAXIMUM.tokens + TOKENS - 1;
        assert!(matches!(
            ledger.reserve_inference(&request, &limits),
            Err(InferenceError::Tokens)
        ));
        limits.parent.maximum.tokens += 1;
        assert_eq!(
            ledger.reserve_inference(&request, &limits).unwrap(),
            Admission::Dispatch
        );
    }

    #[test]
    fn period_rollover_does_not_reset_concurrency_or_move_a_late_charge() {
        let (_temp, _state, mut ledger) = setup();
        let mut request = reservation();
        reserve(&mut ledger, &request);
        ledger
            .database
            .connection()
            .execute("UPDATE inference_attempts SET started_at = 0", [])
            .unwrap();
        let previous = request.id.clone();
        request.id.request = RequestId::generate();
        let mut limits = limits();
        limits.period.start = 1;
        limits.computer.concurrent = 1;
        limits.computer.attempts = 1;
        assert!(matches!(
            ledger.reserve_inference(&request, &limits),
            Err(InferenceError::Concurrency)
        ));
        ledger.settle_inference(&previous, &known(false)).unwrap();
        assert_eq!(
            ledger.reserve_inference(&request, &limits).unwrap(),
            Admission::Dispatch
        );
        assert_eq!(
            ledger.database.computer_usage(0..1).unwrap()[0]
                .settled
                .cost_micros,
            COST
        );
        assert_eq!(ledger.buckets(None).unwrap()[0].bucket_start, 0);
        assert_eq!(
            ledger.database.computer_usage(limits.period).unwrap()[0].held,
            MAXIMUM
        );
    }

    #[test]
    fn a_turn_past_midnight_keeps_what_it_spent() {
        let (_temp, _state, mut ledger) = setup();
        let mut request = reservation();
        reserve(&mut ledger, &request);
        ledger.settle_inference(&request.id, &known(false)).unwrap();
        ledger
            .database
            .connection()
            .execute("UPDATE inference_attempts SET started_at = 0", [])
            .unwrap();
        request.id.request = RequestId::generate();
        let mut limits = limits();
        limits.period.start = 1;
        limits.parent.attempts = 1;
        assert!(matches!(
            ledger.reserve_inference(&request, &limits),
            Err(InferenceError::Requests)
        ));
        request.parent = CallId::generate();
        assert_eq!(
            ledger.reserve_inference(&request, &limits).unwrap(),
            Admission::Dispatch
        );
    }

    #[test_case(true; "ephemeral_process")]
    #[test_case(false; "persistent_hub")]
    fn private_accounting_has_no_session_or_place_and_keeps_the_billing_class(ephemeral: bool) {
        let (_temp, state, mut persistent) = setup();
        let split = StateDir::split(state.path().join("private"), state.path().to_owned());
        let mut ledger = UsageLedger::open(if ephemeral { &split } else { &state }).unwrap();
        let mut request = reservation();
        request.purpose = LedgerPurpose::Incognito;
        request.subscription = true;
        reserve(&mut ledger, &request);
        drop(ledger);
        persistent
            .settle_inference(&request.id, &known(false))
            .unwrap();
        let totals = persistent.database.computer_usage(limits().period).unwrap();
        assert_eq!(totals[0].subscription_micros, COST);
        let buckets = persistent.buckets(None).unwrap();
        let bucket = &buckets[0];
        assert!(bucket.ephemeral && bucket.subscription);
        assert!(bucket.cwd.is_empty() && bucket.project.is_empty() && bucket.worktree.is_empty());
        assert_eq!(bucket.purpose, LedgerPurpose::Incognito.storage_name());
        let sessions: i64 = persistent
            .database
            .connection()
            .query_row("SELECT count(*) FROM sessions", [], |row| row.get(0))
            .unwrap();
        assert_eq!(sessions, 0);
    }
}
