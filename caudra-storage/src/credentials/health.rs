//! What each credential's provider last said about its quota, kept in the
//! persistent state database so every Caudra process routes on the same
//! picture. Rows name no session: they outlive transcripts and go with the
//! credential they describe.

use rusqlite::{Connection, Row, params};
use serde::{Deserialize, Serialize};

use crate::sessions::{SessionDatabase, SessionError, deserialize_json, from_i64, to_i64};
use crate::{StateClass, StateDir, StorageError};

const WINDOWS_FIELD: &str = "credential_health.windows";
const BLOCKED_UNTIL_FIELD: &str = "credential_health.blocked_until";
const OBSERVED_AT_FIELD: &str = "credential_health.observed_at";

pub(crate) const TABLE: &str = r#"
CREATE TABLE credential_health (
    provider       TEXT NOT NULL,
    credential     TEXT NOT NULL,
    windows        TEXT NOT NULL CHECK(json_valid(windows)),
    blocked_until  INTEGER,
    blocked_reason TEXT,
    observed_at    INTEGER NOT NULL,
    PRIMARY KEY(provider, credential)
) STRICT, WITHOUT ROWID;
"#;
/// What schema 31 created, while credentials were still accounts. Frozen so
/// replaying history rebuilds the shape of the day.
pub(crate) const TABLE_V31: &str = r#"
CREATE TABLE account_health (
    provider       TEXT NOT NULL,
    account        TEXT NOT NULL,
    windows        TEXT NOT NULL CHECK(json_valid(windows)),
    blocked_until  INTEGER,
    blocked_reason TEXT,
    observed_at    INTEGER NOT NULL,
    PRIMARY KEY(provider, account)
) STRICT, WITHOUT ROWID;
"#;

/// One quota window as the provider reported it. `kind` and `scope` are the
/// provider crate's window names, kept as text so a new window needs no
/// migration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredQuotaWindow {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    pub used_percent: f32,
    /// Unix milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub length_secs: Option<u64>,
    /// What reported the window, absent on rows written before it was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StoredCredentialHealth {
    pub provider: String,
    pub credential: String,
    pub windows: Vec<StoredQuotaWindow>,
    /// Unix milliseconds until which the credential must not be routed to.
    pub blocked_until: Option<u64>,
    pub blocked_reason: Option<String>,
    /// Unix milliseconds of the response this was read from.
    pub observed_at: u64,
}

fn with_database<T>(
    dir: &StateDir,
    operation: impl FnOnce(&Connection) -> Result<T, SessionError>,
) -> Result<T, StorageError> {
    let database = SessionDatabase::open_state(&dir.for_class(StateClass::Persistent))?;
    Ok(operation(database.connection())?)
}

/// Every credential's health, by provider then credential.
pub fn load_credential_health(dir: &StateDir) -> Result<Vec<StoredCredentialHealth>, StorageError> {
    with_database(dir, |connection| {
        let mut statement = connection.prepare(
            "SELECT provider, credential, windows, blocked_until, blocked_reason, observed_at \
             FROM credential_health ORDER BY provider, credential",
        )?;
        let mut rows = statement.query([])?;
        let mut health = Vec::new();
        while let Some(row) = rows.next()? {
            health.push(read_health(row)?);
        }
        Ok(health)
    })
}

/// Replaces the credential's row, since each observation supersedes the last.
pub fn save_credential_health(
    dir: &StateDir,
    health: &StoredCredentialHealth,
) -> Result<(), StorageError> {
    let windows = serde_json::to_string(&health.windows)?;
    with_database(dir, |connection| {
        connection.execute(
            "INSERT OR REPLACE INTO credential_health \
                 (provider, credential, windows, blocked_until, blocked_reason, observed_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                health.provider,
                health.credential,
                windows,
                health
                    .blocked_until
                    .map(|until| to_i64(until, BLOCKED_UNTIL_FIELD))
                    .transpose()?,
                health.blocked_reason,
                to_i64(health.observed_at, OBSERVED_AT_FIELD)?,
            ],
        )?;
        Ok(())
    })
}

pub fn delete_credential_health(
    dir: &StateDir,
    provider: &str,
    credential: &str,
) -> Result<bool, StorageError> {
    with_database(dir, |connection| {
        Ok(connection.execute(
            "DELETE FROM credential_health WHERE provider = ?1 AND credential = ?2",
            params![provider, credential],
        )? > 0)
    })
}

/// Follows a credential rename. A leftover row under the new name belonged to
/// a credential since removed, so it gives way.
pub fn rename_credential_health(
    dir: &StateDir,
    provider: &str,
    from: &str,
    to: &str,
) -> Result<(), StorageError> {
    with_database(dir, |connection| {
        connection.execute(
            "UPDATE OR REPLACE credential_health SET credential = ?3 \
             WHERE provider = ?1 AND credential = ?2",
            params![provider, from, to],
        )?;
        Ok(())
    })
}

fn read_health(row: &Row<'_>) -> Result<StoredCredentialHealth, SessionError> {
    Ok(StoredCredentialHealth {
        provider: row.get(0)?,
        credential: row.get(1)?,
        windows: deserialize_json(&row.get::<_, String>(2)?, WINDOWS_FIELD)?,
        blocked_until: row
            .get::<_, Option<i64>>(3)?
            .map(|until| from_i64(until, BLOCKED_UNTIL_FIELD))
            .transpose()?,
        blocked_reason: row.get(4)?,
        observed_at: from_i64(row.get(5)?, OBSERVED_AT_FIELD)?,
    })
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    const ANTHROPIC: &str = "anthropic";
    const OPENAI: &str = "openai";
    const PERSONAL: &str = "personal";
    const WORK: &str = "work";
    const TEAM: &str = "team";
    const FIVE_HOUR: &str = "five_hour";
    const WEEKLY: &str = "weekly";
    const OPUS_SCOPE: &str = "opus";
    const SOURCE: &str = "response";
    const OBSERVED_AT: u64 = 1_767_225_600_000;
    const RESETS_AT: u64 = OBSERVED_AT + 3_600_000;
    const FIVE_HOURS_SECS: u64 = 5 * 60 * 60;
    const BLOCKED_REASON: &str = "rate limited";
    const ROUND_TRIPS: &str = "health must load back exactly as saved";
    const UPSERTS: &str = "a newer observation must replace the credential's row";
    const RENAME_FOLLOWS: &str = "health must follow its credential to the new name";
    const DELETE_ONE: &str = "deleting must remove only that credential's row";

    fn state() -> (TempDir, StateDir) {
        let temp = TempDir::new().unwrap();
        let dir = StateDir::from_path(temp.path().to_path_buf());
        (temp, dir)
    }

    fn health(provider: &str, credential: &str, used_percent: f32) -> StoredCredentialHealth {
        StoredCredentialHealth {
            provider: provider.into(),
            credential: credential.into(),
            windows: vec![
                StoredQuotaWindow {
                    kind: FIVE_HOUR.into(),
                    scope: None,
                    used_percent,
                    resets_at: Some(RESETS_AT),
                    length_secs: Some(FIVE_HOURS_SECS),
                    source: Some(SOURCE.into()),
                },
                StoredQuotaWindow {
                    kind: WEEKLY.into(),
                    scope: Some(OPUS_SCOPE.into()),
                    used_percent,
                    resets_at: None,
                    length_secs: None,
                    source: None,
                },
            ],
            blocked_until: Some(RESETS_AT),
            blocked_reason: Some(BLOCKED_REASON.into()),
            observed_at: OBSERVED_AT,
        }
    }

    #[test]
    fn health_round_trips_sorted_by_provider_then_credential() {
        let (_temp, dir) = state();
        let rows = [
            health(OPENAI, PERSONAL, 10.0),
            health(ANTHROPIC, WORK, 20.0),
            StoredCredentialHealth {
                windows: Vec::new(),
                blocked_until: None,
                blocked_reason: None,
                ..health(ANTHROPIC, PERSONAL, 0.0)
            },
        ];
        for row in &rows {
            save_credential_health(&dir, row).unwrap();
        }

        assert_eq!(
            load_credential_health(&dir).unwrap(),
            [rows[2].clone(), rows[1].clone(), rows[0].clone()],
            "{ROUND_TRIPS}"
        );
    }

    #[test]
    fn saving_again_replaces_the_row() {
        let (_temp, dir) = state();
        save_credential_health(&dir, &health(ANTHROPIC, PERSONAL, 10.0)).unwrap();
        let newer = health(ANTHROPIC, PERSONAL, 90.0);

        save_credential_health(&dir, &newer).unwrap();

        assert_eq!(load_credential_health(&dir).unwrap(), [newer], "{UPSERTS}");
    }

    #[test]
    fn rename_moves_the_row_over_a_leftover() {
        let (_temp, dir) = state();
        save_credential_health(&dir, &health(ANTHROPIC, PERSONAL, 10.0)).unwrap();
        save_credential_health(&dir, &health(ANTHROPIC, TEAM, 99.0)).unwrap();

        rename_credential_health(&dir, ANTHROPIC, PERSONAL, TEAM).unwrap();

        assert_eq!(
            load_credential_health(&dir).unwrap(),
            [health(ANTHROPIC, TEAM, 10.0)],
            "{RENAME_FOLLOWS}"
        );
    }

    #[test]
    fn delete_removes_one_row() {
        let (_temp, dir) = state();
        save_credential_health(&dir, &health(ANTHROPIC, PERSONAL, 10.0)).unwrap();
        save_credential_health(&dir, &health(ANTHROPIC, WORK, 10.0)).unwrap();

        assert!(delete_credential_health(&dir, ANTHROPIC, PERSONAL).unwrap());
        assert!(!delete_credential_health(&dir, ANTHROPIC, PERSONAL).unwrap());

        assert_eq!(
            load_credential_health(&dir).unwrap(),
            [health(ANTHROPIC, WORK, 10.0)],
            "{DELETE_ONE}"
        );
    }
}
