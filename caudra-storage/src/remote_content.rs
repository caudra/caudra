//! Files whose previews may load remote content without asking again.

use crate::sessions::{SessionDatabase, SessionError};

pub(crate) const TABLE: &str = "
CREATE TABLE remote_content_trust (
    path TEXT PRIMARY KEY,
    created_at INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
";
const REMEMBERS: &str = "SELECT EXISTS(SELECT 1 FROM remote_content_trust WHERE path = ?1)";
const REMEMBER: &str = "INSERT INTO remote_content_trust(path, created_at) VALUES (?1, unixepoch()) ON CONFLICT DO NOTHING";
const FORGET: &str = "DELETE FROM remote_content_trust WHERE path = ?1";

pub fn remembers(database: &SessionDatabase, path: &str) -> Result<bool, SessionError> {
    Ok(database
        .connection()
        .query_row(REMEMBERS, [path], |row| row.get(0))?)
}

pub fn remember(database: &SessionDatabase, path: &str) -> Result<(), SessionError> {
    database.connection().execute(REMEMBER, [path])?;
    Ok(())
}

pub fn forget(database: &SessionDatabase, path: &str) -> Result<(), SessionError> {
    database.connection().execute(FORGET, [path])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{forget, remember, remembers};
    use crate::{
        StateDir,
        sessions::{APPS_DOWNGRADE, SessionDatabase, USAGE_PLACE_DOWNGRADE},
    };

    const PAGE: &str = "/tree/page.html";
    const PREVIOUS: i64 = 67;

    #[test_case(true; "migrated")]
    #[test_case(false; "fresh")]
    fn remote_content_trust_survives_reopen(migrate: bool) {
        let temp = TempDir::new().unwrap();
        let state = StateDir::from_path(temp.path().to_owned());
        let db = SessionDatabase::open_state(&state).unwrap();
        if migrate {
            db.connection().execute_batch(APPS_DOWNGRADE).unwrap();
            db.connection()
                .execute_batch(USAGE_PLACE_DOWNGRADE)
                .unwrap();
            db.connection()
                .execute("DROP TABLE remote_content_trust", [])
                .unwrap();
            db.connection()
                .pragma_update(None, "user_version", PREVIOUS)
                .unwrap();
        }
        drop(db);
        let db = SessionDatabase::open_state(&state).unwrap();
        assert!(!remembers(&db, PAGE).unwrap());
        remember(&db, PAGE).unwrap();
        remember(&db, PAGE).unwrap();
        drop(db);
        let db = SessionDatabase::open_state(&state).unwrap();
        assert!(remembers(&db, PAGE).unwrap());
        forget(&db, PAGE).unwrap();
        assert!(!remembers(&db, PAGE).unwrap());
    }
}
