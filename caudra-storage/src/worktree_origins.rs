//! Which session added each linked worktree. A repository is keyed as in
//! [`commit_origins`](crate::commit_origins), and a worktree by the canonical
//! path of its root. Rows belong to the session that added the worktree and go
//! with it through the schema's cascade. A worktree added again at the same
//! root takes the session that added it last.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, params};

use crate::id::SessionId;
use crate::sessions::{SessionDatabase, SessionError, from_i64, id_from_row, to_i64};

const CREATED_AT_FIELD: &str = "worktree_origins.created_at";
const UPSERT: &str = "INSERT INTO worktree_origins \
     (repository, root, session_id, created_at, added_in) \
     SELECT ?1, ?2, ?3, ?4, ?5 WHERE EXISTS (SELECT 1 FROM sessions WHERE id = ?3) \
     ON CONFLICT DO UPDATE SET session_id = excluded.session_id, created_at = excluded.created_at, \
     added_in = excluded.added_in";
const LOOKUP: &str = "SELECT origin.root, origin.session_id, origin.created_at, session.title, \
     session.cwd, COALESCE(origin.added_in, session.cwd) \
     FROM worktree_origins AS origin JOIN sessions AS session ON session.id = origin.session_id \
     WHERE origin.repository = ?1";

pub(crate) const TABLE: &str = r#"
CREATE TABLE worktree_origins (
    repository TEXT NOT NULL,
    root       TEXT NOT NULL,
    session_id BLOB NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    created_at INTEGER NOT NULL,
    added_in   TEXT,
    PRIMARY KEY (repository, root)
) STRICT, WITHOUT ROWID;
CREATE INDEX worktree_origins_session ON worktree_origins(session_id);
"#;

/// The session that added a linked worktree, as the session list knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeOrigin {
    pub session: SessionId,
    pub title: String,
    pub cwd: String,
    /// Where the session worked when it added the worktree, or where it works now when the
    /// recorder could not tell.
    pub added_in: String,
    /// When the session added it, in Unix seconds.
    pub created_at: u64,
}

impl SessionDatabase {
    /// The origins of the linked worktrees of `repository` a session added,
    /// keyed by root.
    pub fn worktree_origins(
        &self,
        repository: &Path,
    ) -> Result<HashMap<PathBuf, WorktreeOrigin>, SessionError> {
        let mut statement = self.connection().prepare_cached(LOOKUP)?;
        let mut rows = statement.query(params![repository.to_string_lossy()])?;
        let mut origins = HashMap::new();
        while let Some(row) = rows.next()? {
            let root: String = row.get(0)?;
            origins.insert(
                PathBuf::from(root),
                WorktreeOrigin {
                    session: id_from_row(row, 1)?,
                    created_at: from_i64(row.get(2)?, CREATED_AT_FIELD)?,
                    title: row.get(3)?,
                    cwd: row.get(4)?,
                    added_in: row.get(5)?,
                },
            );
        }
        Ok(origins)
    }
}

/// Records that `session` added the worktree at `root` at `created_at`, working in `added_in`. A
/// session no longer stored records nothing.
pub(crate) fn record(
    connection: &Connection,
    repository: &str,
    root: &Path,
    session: SessionId,
    created_at: u64,
    added_in: Option<&Path>,
) -> Result<(), SessionError> {
    connection.prepare_cached(UPSERT)?.execute(params![
        repository,
        root.to_string_lossy(),
        session.as_bytes().as_slice(),
        to_i64(created_at, CREATED_AT_FIELD)?,
        added_in.map(Path::to_string_lossy),
    ])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::Value;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::StateDir;
    use crate::origin_spool::{OriginSpool, SpoolEvent};
    use crate::sessions::Session;

    const MODEL: &str = "test/model";
    const CWD: &str = "/project";
    const OTHER_CWD: &str = "/other";
    #[cfg(not(windows))]
    const ADDED_IN: &str = "/project/app";
    #[cfg(windows)]
    const ADDED_IN: &str = r"C:\project\app";
    const CREATED: u64 = 1_795_188_198;
    const LATER: u64 = CREATED + 60;
    const INGESTED: &str = "a spooled worktree must name the session that added it";
    const LATEST_WINS: &str = "a worktree added again must name the session that added it last";
    const DROPPED: &str = "a worktree of a session no longer stored must be dropped";
    const CASCADE: &str = "a worktree's origin must go with its session";
    const ADDED_IN_KEPT: &str = "a worktree must name where its session worked when it added it";

    type TestSession = Session<Value, Value, Value>;

    struct Fixture {
        _state: TempDir,
        repository: TempDir,
        worktree: TempDir,
        database: SessionDatabase,
        spool: OriginSpool,
    }

    impl Fixture {
        fn new() -> Self {
            let state = TempDir::new().unwrap();
            let dir = StateDir::from_path(state.path().to_path_buf());
            Self {
                database: SessionDatabase::open(&dir).unwrap(),
                spool: OriginSpool::new(&dir),
                _state: state,
                repository: TempDir::new().unwrap(),
                worktree: TempDir::new().unwrap(),
            }
        }

        fn session(&mut self, cwd: &str) -> SessionId {
            let session = TestSession::new(MODEL, cwd);
            self.database.save(&session, None).unwrap();
            session.id
        }

        fn ingest(&self, session: SessionId, created: u64) {
            self.ingest_from(session, created, None);
        }

        fn ingest_from(&self, session: SessionId, created: u64, added_in: Option<&str>) {
            self.spool
                .write(&[SpoolEvent::WorktreeAdded {
                    session,
                    repository: self.repository.path().to_path_buf(),
                    root: self.worktree.path().to_path_buf(),
                    created,
                    added_in: added_in.map(PathBuf::from),
                }])
                .unwrap();
            self.database.ingest_origin_spool(&self.spool).unwrap();
        }

        fn origin(&self) -> Option<WorktreeOrigin> {
            let repository = fs::canonicalize(self.repository.path()).unwrap();
            let root = fs::canonicalize(self.worktree.path()).unwrap();
            self.database
                .worktree_origins(&repository)
                .unwrap()
                .remove(&root)
        }
    }

    #[test]
    fn an_ingested_worktree_names_its_session() {
        let mut fixture = Fixture::new();
        let maker = fixture.session(CWD);

        fixture.ingest(maker, CREATED);

        let origin = fixture.origin().expect(INGESTED);
        assert_eq!(
            (origin.session, origin.cwd.as_str(), origin.created_at),
            (maker, CWD, CREATED),
            "{INGESTED}"
        );
    }

    #[test_case(Some(ADDED_IN), ADDED_IN ; "recorded")]
    #[test_case(None, CWD ; "unknown_falls_back_to_the_session")]
    fn a_worktree_names_where_its_session_added_it(added_in: Option<&str>, expected: &str) {
        let mut fixture = Fixture::new();
        let maker = fixture.session(CWD);

        fixture.ingest_from(maker, CREATED, added_in);

        let origin = fixture.origin().expect(INGESTED);
        assert_eq!(
            (origin.cwd.as_str(), origin.added_in.as_str()),
            (CWD, expected),
            "{ADDED_IN_KEPT}"
        );
    }

    #[test]
    fn the_latest_creator_wins() {
        let mut fixture = Fixture::new();
        let first = fixture.session(CWD);
        let second = fixture.session(OTHER_CWD);
        fixture.ingest(first, CREATED);

        fixture.ingest(second, LATER);

        let origin = fixture.origin().expect(LATEST_WINS);
        assert_eq!(
            (origin.session, origin.created_at),
            (second, LATER),
            "{LATEST_WINS}"
        );
    }

    #[test]
    fn a_worktree_of_an_unknown_session_is_dropped() {
        let fixture = Fixture::new();

        fixture.ingest(SessionId::generate(), CREATED);

        assert_eq!(fixture.origin(), None, "{DROPPED}");
    }

    #[test]
    fn deleting_a_session_removes_its_worktree_origins() {
        let mut fixture = Fixture::new();
        let maker = fixture.session(CWD);
        fixture.ingest(maker, CREATED);

        fixture.database.delete(maker, None).unwrap();

        assert_eq!(fixture.origin(), None, "{CASCADE}");
    }
}
