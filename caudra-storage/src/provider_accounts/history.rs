//! What the persistent state database recorded under a provider account's
//! name: its quota health, the spend ledger, the switches sessions made, and
//! cache warming episodes. A rename moves all of it in one transaction, so a
//! failed rename leaves every row where it was.

use rusqlite::{Transaction, params};

use crate::endpoint_usage::{EndpointOwner, endpoints_counted_under};
use crate::provider_rename::RENAME_ACTOR;
use crate::sessions::{SessionDatabase, SessionError};
use crate::spaces::limits::{ACCOUNT_SEPARATOR, PROVIDER_ACCOUNTS};
use crate::spaces::rewrite_limits;
use crate::{StateClass, StateDir, StorageError};

const RENAME_OPERATION: &str = "provider_account_rename";
/// How a ledger row that moved spend lands on adds that spend up.
pub(crate) const LEDGER_SUMS: &str = "input_tokens = input_tokens + excluded.input_tokens, \
     output_tokens = output_tokens + excluded.output_tokens, \
     cache_creation = cache_creation + excluded.cache_creation, \
     cache_read = cache_read + excluded.cache_read, \
     cost = cost + excluded.cost, \
     priced_turns = priced_turns + excluded.priced_turns, \
     unpriced_turns = unpriced_turns + excluded.unpriced_turns";

/// How many rows of each kind followed a rename.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HistoryMoved {
    pub health: usize,
    pub usage_buckets: usize,
    pub switches: usize,
    pub cache_warm_episodes: usize,
    pub limits: usize,
}

/// Moves every row recorded under `provider`'s `from` to `to`, and under
/// `from` of each endpoint whose spend `owner` counts under `provider`, in a
/// transaction whose wait for another writer has a deadline. A leftover
/// health row under `to` belonged to a provider account since removed, so
/// it gives way, and spend already under `to` adds up with the spend that
/// moves into its buckets. A session's switch summary stays as it was shown.
pub fn rename_provider_account_history(
    dir: &StateDir,
    provider: &str,
    from: &str,
    to: &str,
    owner: EndpointOwner,
) -> Result<HistoryMoved, StorageError> {
    let database = SessionDatabase::open_state(&dir.for_class(StateClass::Persistent))?;
    Ok(
        database.maintenance_transaction(RENAME_OPERATION, |transaction| {
            let mut providers = endpoints_counted_under(transaction, provider, owner)?;
            providers.push(provider.to_owned());
            let moved = move_rows(transaction, &providers, from, to)?;
            let limits = rewrite_limits(transaction, RENAME_ACTOR, |limits| {
                limits.rename_provider_account(provider, from, to)
            })?;
            Ok(HistoryMoved { limits, ..moved })
        })?,
    )
}

fn move_rows(
    transaction: &Transaction<'_>,
    providers: &[String],
    from: &str,
    to: &str,
) -> Result<HistoryMoved, SessionError> {
    let keys = serde_json::to_string(providers).map_err(StorageError::from)?;
    let health = transaction.execute(
        "UPDATE OR REPLACE provider_account_health SET provider_account = ?3 \
         WHERE provider IN (SELECT value FROM json_each(?1)) AND provider_account = ?2",
        params![keys, from, to],
    )?;
    let mut usage_buckets = 0;
    for provider in providers {
        usage_buckets += merge_usage(transaction, (provider, provider), Some((from, to)), None)?;
    }
    transaction.execute(
        "UPDATE inference_attempts SET account = ?3 \
         WHERE provider IN (SELECT value FROM json_each(?1)) AND account = ?2",
        params![keys, from, to],
    )?;
    transaction.execute(
        &format!(
            "UPDATE OR REPLACE session_uses \
             SET item = substr(item, 1, length(item) - length(?2)) || ?3 \
             WHERE kind = ?4 AND item IN \
                 (SELECT value || '{ACCOUNT_SEPARATOR}' || ?2 FROM json_each(?1))"
        ),
        params![keys, from, to, PROVIDER_ACCOUNTS],
    )?;
    let switched_from = transaction.execute(
        "UPDATE provider_account_switches SET from_provider_account = ?3 \
         WHERE provider IN (SELECT value FROM json_each(?1)) AND from_provider_account = ?2",
        params![keys, from, to],
    )?;
    let switched_to = transaction.execute(
        "UPDATE provider_account_switches SET to_provider_account = ?3 \
         WHERE provider IN (SELECT value FROM json_each(?1)) AND to_provider_account = ?2",
        params![keys, from, to],
    )?;
    let cache_warm_episodes = transaction.execute(
        "UPDATE cache_warm_episodes SET provider_account = ?3 \
         WHERE provider IN (SELECT value FROM json_each(?1)) AND provider_account = ?2",
        params![keys, from, to],
    )?;
    Ok(HistoryMoved {
        health,
        usage_buckets,
        switches: switched_from + switched_to,
        cache_warm_episodes,
        ..HistoryMoved::default()
    })
}

/// Moves the spend recorded under `provider.0`, and only under the
/// provider account `account.0` when given, to `provider.1` and `account.1`,
/// adding it into buckets already there. With `model`, only the spend on
/// models that glob matches moves. Answers how many buckets moved.
pub(crate) fn merge_usage(
    transaction: &Transaction<'_>,
    provider: (&str, &str),
    account: Option<(&str, &str)>,
    model: Option<&str>,
) -> Result<usize, SessionError> {
    let (from_account, to_account) = account.unzip();
    let moved = transaction.execute(
        &format!(
            "INSERT INTO usage_ledger (bucket_start, provider, provider_account, model, cwd, \
                 purpose, ephemeral, subscription, input_tokens, output_tokens, cache_creation, \
                 cache_read, cost, priced_turns, unpriced_turns, project, worktree) \
             SELECT bucket_start, ?2, coalesce(?4, provider_account), model, cwd, purpose, \
                 ephemeral, subscription, input_tokens, output_tokens, cache_creation, cache_read, \
                 cost, priced_turns, unpriced_turns, project, worktree \
             FROM usage_ledger WHERE provider = ?1 AND (?3 IS NULL OR provider_account = ?3) \
                 AND (?5 IS NULL OR model GLOB ?5) \
             ON CONFLICT(bucket_start, provider, provider_account, model, cwd, purpose, \
                 ephemeral, subscription) \
             DO UPDATE SET {LEDGER_SUMS}"
        ),
        params![provider.0, provider.1, from_account, to_account, model],
    )?;
    transaction.execute(
        "DELETE FROM usage_ledger WHERE provider = ?1 AND (?2 IS NULL OR provider_account = ?2) \
             AND (?3 IS NULL OR model GLOB ?3)",
        params![provider.0, from_account, model],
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
    use crate::cache_warming::{CacheWarmEpisode, CacheWarmLedger, EpisodeKind, EpisodeOutcome};
    use crate::endpoint_usage::UsageClass;
    use crate::provider_account_switches::StoredProviderAccountSwitch;
    use crate::provider_accounts::{
        StoredProviderAccountHealth, load_provider_account_health, save_provider_account_health,
    };
    use crate::sessions::{SESSIONS_DB_FILE, Session};
    use crate::spaces::GENERAL;
    use crate::spaces::limits::{ItemSet, Limits};
    use crate::usage_ledger::{LedgerPurpose, TurnUsage, UsageLedger};

    const ANTHROPIC: &str = "anthropic";
    const OPENAI: &str = "openai";
    const PERSONAL: &str = "personal";
    const WORK: &str = "work";
    const TEAM: &str = "team";
    const MODEL: &str = "claude";
    const CWD: &str = "/project";
    const MODE: &str = "auto";
    const STOP_REASON: &str = "next_request";
    const SUMMARY: &str = "anthropic:personal hit its 5h limit; switched to anthropic:work";
    const OBSERVED_AT: u64 = 1_767_225_600_000;
    const INPUT: u64 = 100;
    const COST: f64 = 0.5;
    const MOVED: &str = "every row under the old name must move to the new one";
    const KEPT: &str = "rows of other names and other providers must stay where they were";
    const MERGED: &str = "spend already under the new name must add up with the spend that moves";
    /// An endpoint whose spend counts under [`ANTHROPIC`].
    const LINKED: &str = "images:chatgpt";
    /// An endpoint whose spend counts under [`OPENAI`].
    const UNLINKED: &str = "decisions:remote";

    type TestSession = Session<Value, Value, Value>;

    fn state() -> (TempDir, StateDir) {
        let temp = TempDir::new().unwrap();
        let dir = StateDir::from_path(temp.path().to_path_buf());
        (temp, dir)
    }

    fn owner(class: UsageClass, name: &str) -> Option<String> {
        match class.usage_provider(name).as_str() {
            LINKED => Some(ANTHROPIC.to_owned()),
            UNLINKED => Some(OPENAI.to_owned()),
            _ => None,
        }
    }

    fn connection(dir: &StateDir) -> Connection {
        Connection::open(dir.path().join(SESSIONS_DB_FILE)).unwrap()
    }

    fn health(provider: &str, provider_account: &str) -> StoredProviderAccountHealth {
        StoredProviderAccountHealth {
            provider: provider.into(),
            provider_account: provider_account.into(),
            windows: Vec::new(),
            blocked_until: None,
            blocked_reason: None,
            observed_at: OBSERVED_AT,
        }
    }

    fn spend(provider: &str, provider_account: &str) -> TurnUsage {
        TurnUsage {
            provider: provider.into(),
            provider_account: provider_account.into(),
            model: MODEL.into(),
            cwd: CWD.into(),
            purpose: LedgerPurpose::Chat,
            input: INPUT,
            output: 0,
            cache_creation: 0,
            cache_read: 0,
            cost: Some(COST),
            subscription: false,
        }
    }

    fn episode(provider: &str, provider_account: &str) -> CacheWarmEpisode {
        CacheWarmEpisode {
            session_id: String::new(),
            agent: String::new(),
            kind: EpisodeKind::Real,
            mode: MODE.into(),
            provider: provider.into(),
            provider_account: provider_account.into(),
            model: MODEL.into(),
            cwd: CWD.into(),
            started_at: OBSERVED_AT,
            ended_at: OBSERVED_AT,
            gap_ms: None,
            boundary: None,
            prompt_tokens: 0,
            warms: 1,
            input_tokens: 0,
            cache_read: 0,
            cache_creation: 0,
            warm_cost: 0.0,
            subscription: false,
            outcome: EpisodeOutcome::Unused,
            next_cache_read: None,
            saved_tokens: 0,
            saved_cost: 0.0,
            stop_reason: STOP_REASON.into(),
        }
    }

    fn switch(provider: &str, from: &str, to: &str) -> StoredProviderAccountSwitch {
        StoredProviderAccountSwitch {
            seq: 0,
            at_ms: OBSERVED_AT,
            history_len: 0,
            provider: provider.into(),
            from_provider_account: from.into(),
            to_provider_account: to.into(),
            summary: SUMMARY.into(),
        }
    }

    /// Writes one row of every kind for each `(provider, name)`.
    fn record(dir: &StateDir, accounts: &[(&str, &str)]) {
        let mut database = SessionDatabase::open(dir).unwrap();
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        let ledger = UsageLedger::open(dir).unwrap();
        let episodes = CacheWarmLedger::open(dir).unwrap();
        for (provider, name) in accounts {
            save_provider_account_health(dir, &health(provider, name)).unwrap();
            ledger.record(&spend(provider, name)).unwrap();
            episodes.record_episode(&episode(provider, name)).unwrap();
            database
                .insert_provider_account_switches(session.id, &[switch(provider, name, name)])
                .unwrap();
        }
    }

    /// `(provider, name, count)` of each table's rows, sorted, with a switch
    /// counted once for each end that names the provider account.
    fn names(dir: &StateDir) -> Vec<(String, String, String, i64)> {
        let connection = connection(dir);
        let query = "SELECT 'health', provider, provider_account, 1 FROM provider_account_health \
             UNION ALL SELECT 'usage', provider, provider_account, input_tokens FROM usage_ledger \
             UNION ALL SELECT 'episode', provider, provider_account, 1 FROM cache_warm_episodes \
             UNION ALL SELECT 'switch_from', provider, from_provider_account, 1 FROM provider_account_switches \
             UNION ALL SELECT 'switch_to', provider, to_provider_account, 1 FROM provider_account_switches \
             ORDER BY 1, 2, 3";
        let mut statement = connection.prepare(query).unwrap();
        statement
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn rows_of(
        rows: &[(String, String, String, i64)],
        provider: &str,
        name: &str,
    ) -> Vec<(String, i64)> {
        rows.iter()
            .filter(|(_, row_provider, row_name, _)| row_provider == provider && row_name == name)
            .map(|(table, _, _, count)| (table.clone(), *count))
            .collect()
    }

    #[test]
    fn every_row_follows_the_rename() {
        let (_temp, dir) = state();
        record(
            &dir,
            &[
                (ANTHROPIC, PERSONAL),
                (ANTHROPIC, WORK),
                (OPENAI, PERSONAL),
                (LINKED, PERSONAL),
                (UNLINKED, PERSONAL),
            ],
        );
        let before = names(&dir);

        let moved =
            rename_provider_account_history(&dir, ANTHROPIC, PERSONAL, TEAM, &owner).unwrap();

        let after = names(&dir);
        assert_eq!(
            moved,
            HistoryMoved {
                health: 2,
                usage_buckets: 2,
                switches: 4,
                cache_warm_episodes: 2,
                limits: 0,
            }
        );
        for provider in [ANTHROPIC, LINKED] {
            assert!(rows_of(&after, provider, PERSONAL).is_empty(), "{MOVED}");
            assert_eq!(
                rows_of(&after, provider, TEAM),
                rows_of(&before, provider, PERSONAL),
                "{MOVED}"
            );
        }
        for (provider, name) in [(ANTHROPIC, WORK), (OPENAI, PERSONAL), (UNLINKED, PERSONAL)] {
            assert_eq!(
                rows_of(&after, provider, name),
                rows_of(&before, provider, name),
                "{KEPT}"
            );
        }
    }

    #[test]
    fn limits_follow_the_rename() {
        let (_temp, dir) = state();
        let blocking = |name: &str| Limits {
            provider_accounts: Some(ItemSet::Except([format!("{ANTHROPIC}:{name}")].into())),
            ..Limits::default()
        };
        let database = SessionDatabase::open(&dir).unwrap();
        let spaces = database.spaces();
        spaces
            .update(GENERAL, None, RENAME_ACTOR, |general| {
                general.limits = blocking(PERSONAL);
            })
            .unwrap();

        let moved =
            rename_provider_account_history(&dir, ANTHROPIC, PERSONAL, TEAM, &owner).unwrap();

        let general = spaces.tree().unwrap().get(GENERAL).unwrap().limits.clone();
        assert_eq!((general, moved.limits), (blocking(TEAM), 1));
    }

    #[test]
    fn leftovers_under_the_new_name_give_way_or_add_up() {
        let (_temp, dir) = state();
        record(&dir, &[(ANTHROPIC, PERSONAL), (ANTHROPIC, TEAM)]);

        rename_provider_account_history(&dir, ANTHROPIC, PERSONAL, TEAM, &owner).unwrap();

        let usage: Vec<i64> = rows_of(&names(&dir), ANTHROPIC, TEAM)
            .into_iter()
            .filter(|(table, _)| table == "usage")
            .map(|(_, count)| count)
            .collect();
        assert_eq!(usage, [2 * i64::try_from(INPUT).unwrap()], "{MERGED}");
        assert_eq!(load_provider_account_health(&dir).unwrap().len(), 1);
    }

    #[test_case(PERSONAL ; "a_name_with_rows")]
    #[test_case(WORK ; "a_name_without_rows")]
    fn a_second_run_moves_nothing(from: &str) {
        let (_temp, dir) = state();
        record(&dir, &[(ANTHROPIC, PERSONAL)]);
        rename_provider_account_history(&dir, ANTHROPIC, PERSONAL, TEAM, &owner).unwrap();
        let settled = names(&dir);

        let moved = rename_provider_account_history(&dir, ANTHROPIC, from, TEAM, &owner).unwrap();

        assert_eq!(moved, HistoryMoved::default());
        assert_eq!(names(&dir), settled);
    }
}
