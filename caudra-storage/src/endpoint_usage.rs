//! A named model endpoint's spend, filed in the usage ledger and in each
//! session's per-model usage under `<class>:<name>`, such as
//! `decisions:ninfer`, where a model's spend names its provider, so an
//! endpoint's spend never lands under a provider of the same name.

use std::collections::BTreeMap;

use rusqlite::{Connection, Transaction, params};

use crate::provider_accounts::merge_usage;
use crate::sessions::{SessionDatabase, SessionError};
use crate::usage_merge::{MovedModels, record_moved_models};
use crate::{StateClass, StateDir, StorageError, now_epoch};

/// Between an endpoint's class and its name. No provider slug holds it:
/// `providers.toml` refuses one that does, and Caudra never makes one.
pub const ENDPOINT_SEPARATOR: char = ':';
/// The provider row that nests each endpoint whose spend counts under no
/// provider. No provider slug or endpoint key reads this way.
pub const UNGROUPED: &str = ":endpoints";
const RENAME_OPERATION: &str = "endpoint_usage_rename";
/// How a session's per-model row that moved spend lands on adds that spend
/// up, keeping a known cost where only one side has one.
pub(crate) const MODEL_USAGE_SUMS: &str = "input_tokens = input_tokens + excluded.input_tokens, \
     output_tokens = output_tokens + excluded.output_tokens, \
     cache_creation = cache_creation + excluded.cache_creation, \
     cache_read = cache_read + excluded.cache_read, \
     cost = coalesce(cost + excluded.cost, cost, excluded.cost), \
     subscription_cost = coalesce(subscription_cost + excluded.subscription_cost, \
         subscription_cost, excluded.subscription_cost), \
     no_cost_estimate = max(no_cost_estimate, excluded.no_cost_estimate)";

/// The provider a named endpoint's spend counts under, `None` for one that
/// counts under no provider.
pub type EndpointOwner<'a> = &'a dyn Fn(UsageClass, &str) -> Option<String>;

/// The classes of named model endpoint whose spend is filed by name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum UsageClass {
    Decisions,
    Embeddings,
    Images,
}

impl UsageClass {
    pub(crate) const ALL: [Self; 3] = [Self::Decisions, Self::Embeddings, Self::Images];

    pub(crate) const fn prefix(self) -> &'static str {
        match self {
            Self::Decisions => "decisions",
            Self::Embeddings => "embeddings",
            Self::Images => "images",
        }
    }

    pub(crate) const fn noun(self) -> &'static str {
        match self {
            Self::Decisions => "decision model",
            Self::Embeddings => "embedding model",
            Self::Images => "image model",
        }
    }

    /// The provider the spend of the endpoint `name` is filed under.
    pub fn usage_provider(self, name: &str) -> String {
        format!("{}{ENDPOINT_SEPARATOR}{name}", self.prefix())
    }

    /// The class and name of the endpoint whose spend `provider` files,
    /// `None` for a provider's.
    pub fn of(provider: &str) -> Option<(Self, &str)> {
        let (prefix, name) = provider.split_once(ENDPOINT_SEPARATOR)?;
        Self::ALL
            .into_iter()
            .find(|class| class.prefix() == prefix)
            .map(|class| (class, name))
    }
}

/// How usage views name the endpoint whose spend `provider` files, such as
/// `ninfer (decision model)`, `None` for a provider's.
pub fn endpoint_label(provider: &str) -> Option<String> {
    UsageClass::of(provider).map(|(class, name)| format!("{name} ({})", class.noun()))
}

/// The provider row each endpoint key among `providers` nests under, by key.
pub(crate) fn endpoint_groups<'a>(
    providers: impl IntoIterator<Item = &'a str>,
    owner: EndpointOwner,
) -> BTreeMap<String, String> {
    providers
        .into_iter()
        .filter_map(|provider| {
            let (class, name) = UsageClass::of(provider)?;
            let group = owner(class, name).unwrap_or_else(|| UNGROUPED.to_owned());
            Some((provider.to_owned(), group))
        })
        .collect()
}

/// Every endpoint key the ledger files spend under.
pub(crate) fn ledger_endpoints(connection: &Connection) -> Result<Vec<String>, SessionError> {
    let mut statement = connection.prepare(&format!(
        "SELECT DISTINCT provider FROM usage_ledger WHERE instr(provider, '{ENDPOINT_SEPARATOR}') > 0"
    ))?;
    statement
        .query_and_then([], |row| Ok(row.get(0)?))?
        .collect()
}

/// The endpoint keys the ledger files spend under whose spend `owner`
/// counts under `provider`.
pub(crate) fn endpoints_counted_under(
    connection: &Connection,
    provider: &str,
    owner: EndpointOwner,
) -> Result<Vec<String>, SessionError> {
    let mut endpoints = ledger_endpoints(connection)?;
    endpoints.retain(|endpoint| {
        UsageClass::of(endpoint)
            .and_then(|(class, name)| owner(class, name))
            .is_some_and(|owner| owner == provider)
    });
    Ok(endpoints)
}

/// Moves the spend filed under `class`'s endpoint `from` to `to`, in the
/// ledger and in every session's per-model usage, in one transaction that
/// retries only while another writer holds the database. Spend already under
/// `to` adds up with the spend that moves. A second run moves nothing.
/// Answers how many rows moved.
pub fn rename_endpoint_usage(
    dir: &StateDir,
    class: UsageClass,
    from: &str,
    to: &str,
) -> Result<usize, StorageError> {
    let (from, to) = (class.usage_provider(from), class.usage_provider(to));
    let database = SessionDatabase::open_state(&dir.for_class(StateClass::Persistent))?;
    Ok(
        database.maintenance_transaction(RENAME_OPERATION, |transaction| {
            let moved = merge_usage(transaction, (&from, &to), None, None)?
                + merge_model_usage(transaction, &from, &to, None)?;
            record_moved_models(
                transaction,
                MovedModels {
                    from: from.clone(),
                    into: to.clone(),
                    model: None,
                    at: now_epoch(),
                    sessions: None,
                },
            )?;
            Ok(moved)
        })?,
    )
}

/// Moves each session's spend on `from/<model>` to `to/<model>`, adding it
/// into a row already there. With `model`, only the models that glob
/// matches move.
pub(crate) fn merge_model_usage(
    transaction: &Transaction<'_>,
    from: &str,
    to: &str,
    model: Option<&str>,
) -> Result<usize, SessionError> {
    let (from, to) = (format!("{from}/"), format!("{to}/"));
    let moved = transaction.execute(
        &format!(
            "INSERT INTO model_usage (session_id, model, input_tokens, output_tokens, \
                 cache_creation, cache_read, cost, subscription_cost, no_cost_estimate) \
             SELECT session_id, ?2 || substr(model, length(?1) + 1), input_tokens, \
                 output_tokens, cache_creation, cache_read, cost, subscription_cost, \
                 no_cost_estimate \
             FROM model_usage WHERE substr(model, 1, length(?1)) = ?1 \
                 AND (?3 IS NULL OR substr(model, length(?1) + 1) GLOB ?3) \
             ON CONFLICT(session_id, model) DO UPDATE SET {MODEL_USAGE_SUMS}"
        ),
        params![from, to, model],
    )?;
    transaction.execute(
        "DELETE FROM model_usage WHERE substr(model, 1, length(?1)) = ?1 \
             AND (?2 IS NULL OR substr(model, length(?1) + 1) GLOB ?2)",
        params![from, model],
    )?;
    Ok(moved)
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;
    use serde_json::Value;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::provider_accounts::validate_provider_slug;
    use crate::sessions::{SESSIONS_DB_FILE, Session, StoredTokenUsage};
    use crate::usage_ledger::{LedgerPurpose, TurnUsage, UsageLedger};

    const FROM: &str = "ninfer";
    const TO: &str = "local";
    const OTHER: &str = "openai";
    const MODEL: &str = "decision-1";
    const CWD: &str = "/project";
    const INPUT: u64 = 100;
    const COST: f64 = 0.25;
    const MOVED: &str = "the spend under the old name must move to the new one";
    const MERGED: &str = "spend already under the new name must add up with the spend that moves";
    const KEPT: &str = "spend of other names must stay where it was";

    type TestSession = Session<Value, Value, Value>;
    /// A key with its input tokens and cost.
    type KeySpend = Vec<(String, i64, f64)>;

    fn state_dir() -> (TempDir, StateDir) {
        let temp = TempDir::new().unwrap();
        let dir = StateDir::from_path(temp.path().to_path_buf());
        SessionDatabase::open(&dir).unwrap();
        (temp, dir)
    }

    fn spent() -> StoredTokenUsage {
        StoredTokenUsage {
            input: INPUT,
            cost: Some(COST),
            no_cost_estimate: true,
            ..StoredTokenUsage::default()
        }
    }

    /// One decision call of `provider` in the ledger and in one session.
    fn record(dir: &StateDir, session: &mut TestSession, provider: &str) {
        UsageLedger::open(dir)
            .unwrap()
            .record(&TurnUsage {
                provider: provider.into(),
                provider_account: String::new(),
                model: MODEL.into(),
                cwd: CWD.into(),
                purpose: LedgerPurpose::Decision,
                input: INPUT,
                output: 0,
                cache_creation: 0,
                cache_read: 0,
                cost: Some(COST),
                subscription: false,
            })
            .unwrap();
        session.add_model_usage(
            &format!("{provider}/{MODEL}"),
            LedgerPurpose::Decision,
            spent(),
        );
        SessionDatabase::open(dir)
            .unwrap()
            .save(session, None)
            .unwrap();
    }

    /// The ledger's input and cost by provider, then each session key's.
    fn spend(dir: &StateDir) -> (KeySpend, KeySpend) {
        let connection = Connection::open(dir.path().join(SESSIONS_DB_FILE)).unwrap();
        let read = |sql: &str| {
            connection
                .prepare(sql)
                .unwrap()
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
        };
        (
            read(
                "SELECT provider, sum(input_tokens), sum(cost) FROM usage_ledger \
                 GROUP BY provider ORDER BY provider",
            ),
            read("SELECT model, input_tokens, cost FROM model_usage ORDER BY model"),
        )
    }

    #[test_case(UsageClass::Decisions, "decisions:ninfer" ; "decisions")]
    #[test_case(UsageClass::Embeddings, "embeddings:ninfer" ; "embeddings")]
    #[test_case(UsageClass::Images, "images:ninfer" ; "images")]
    fn an_endpoint_key_reads_back_as_its_class_and_name(class: UsageClass, key: &str) {
        assert_eq!(class.usage_provider(FROM), key);
        assert_eq!(UsageClass::of(key), Some((class, FROM)));
    }

    #[test_case("decisions:ninfer", Some("ninfer (decision model)") ; "decision")]
    #[test_case("images:chatgpt", Some("chatgpt (image model)") ; "image")]
    #[test_case("openai", None ; "provider")]
    #[test_case("other:ninfer", None ; "unknown_class")]
    fn endpoints_are_labelled_by_name_and_class(provider: &str, label: Option<&str>) {
        assert_eq!(endpoint_label(provider).as_deref(), label);
    }

    #[test]
    fn no_valid_provider_slug_reads_as_an_endpoint_key() {
        let key = UsageClass::Decisions.usage_provider(FROM);
        assert!(validate_provider_slug(&key).is_err());
    }

    #[test]
    fn a_rename_moves_the_spend_and_adds_it_to_spend_already_there() {
        let (_temp, dir) = state_dir();
        let mut session = TestSession::new(&format!("{OTHER}/{MODEL}"), CWD);
        for name in [FROM, TO] {
            record(
                &dir,
                &mut session,
                &UsageClass::Decisions.usage_provider(name),
            );
        }
        record(&dir, &mut session, OTHER);
        let to = UsageClass::Decisions.usage_provider(TO);

        let moved = rename_endpoint_usage(&dir, UsageClass::Decisions, FROM, TO).unwrap();

        let doubled = (to.clone(), 2 * INPUT as i64, 2.0 * COST);
        let other = (OTHER.to_owned(), INPUT as i64, COST);
        let (ledger, models) = spend(&dir);
        assert_eq!(moved, 2, "{MOVED}");
        assert_eq!(ledger, [doubled.clone(), other.clone()], "{MERGED}");
        assert_eq!(
            models,
            [
                (format!("{to}/{MODEL}"), doubled.1, doubled.2),
                (format!("{OTHER}/{MODEL}"), other.1, other.2),
            ],
            "{KEPT}"
        );
    }

    #[test]
    fn a_second_rename_moves_nothing() {
        let (_temp, dir) = state_dir();
        let mut session = TestSession::new(&format!("{OTHER}/{MODEL}"), CWD);
        record(
            &dir,
            &mut session,
            &UsageClass::Decisions.usage_provider(FROM),
        );
        rename_endpoint_usage(&dir, UsageClass::Decisions, FROM, TO).unwrap();
        let settled = spend(&dir);

        let moved = rename_endpoint_usage(&dir, UsageClass::Decisions, FROM, TO).unwrap();

        assert_eq!(moved, 0);
        assert_eq!(spend(&dir), settled);
    }
}
