//! Which session made each git commit. A repository is keyed by the canonical
//! absolute path of its git common directory, so the linked worktrees of one
//! repository share their rows, and a commit by its full lowercase hex object
//! id. Rows belong to the session that made the commit and go with it through
//! the schema's cascade. A rewritten commit keeps the session that made the
//! commit it replaced, so an amend or a rebase never takes credit from it.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use serde_json::Value;

use crate::StorageError;
use crate::auth::now_millis;
use crate::commit_spool::{CommitSpool, SpoolEvent};
use crate::id::SessionId;
use crate::sessions::{SessionDatabase, SessionError, id_from_row, to_i64};

const RECORDED_AT_FIELD: &str = "commit_origins.recorded_at";
const INSERT: &str = "INSERT INTO commit_origins (repository, commit_id, session_id, recorded_at) \
     SELECT ?1, ?2, ?3, ?4 WHERE EXISTS (SELECT 1 FROM sessions WHERE id = ?3) \
     ON CONFLICT DO NOTHING";
const CARRY: &str = "INSERT INTO commit_origins (repository, commit_id, session_id, recorded_at) \
     SELECT repository, ?3, session_id, ?4 FROM commit_origins \
     WHERE repository = ?1 AND commit_id = ?2 \
     ON CONFLICT DO UPDATE SET session_id = excluded.session_id, recorded_at = excluded.recorded_at";
const FORGET: &str = "DELETE FROM commit_origins WHERE repository = ?1 AND commit_id = ?2";
const LOOKUP: &str = "SELECT origin.commit_id, origin.session_id, session.title, session.cwd \
     FROM commit_origins AS origin JOIN sessions AS session ON session.id = origin.session_id \
     WHERE origin.repository = ?1 AND origin.commit_id IN (SELECT value FROM json_each(?2))";

pub(crate) const TABLE: &str = r#"
CREATE TABLE commit_origins (
    repository  TEXT NOT NULL,
    commit_id   TEXT NOT NULL,
    session_id  BLOB NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    recorded_at INTEGER NOT NULL,
    PRIMARY KEY (repository, commit_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX commit_origins_session ON commit_origins(session_id);
"#;

/// The session that made a commit, as the session list knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitOrigin {
    pub session: SessionId,
    pub title: String,
    pub cwd: String,
}

impl SessionDatabase {
    /// Records that `session` made `commit`. A commit keeps the session that
    /// first recorded it, and a session no longer stored records nothing.
    pub fn record_commit_origin(
        &self,
        repository: &Path,
        commit: &str,
        session: SessionId,
    ) -> Result<(), SessionError> {
        insert(
            self.connection(),
            &repository.to_string_lossy(),
            commit,
            session,
            recorded_now()?,
        )
    }

    /// Gives each `(old, new)` pair's new commit the session that made the old
    /// one, in order, so a chain of rewrites carries the first origin along.
    /// See [`carry`] for squashes and commits nothing made.
    pub fn carry_commit_origins(
        &self,
        repository: &Path,
        rewrites: &[(&str, &str)],
    ) -> Result<(), SessionError> {
        let repository = repository.to_string_lossy();
        let transaction =
            Transaction::new_unchecked(self.connection(), TransactionBehavior::Immediate)?;
        carry(
            &transaction,
            rewrites.iter().map(|(old, new)| (&*repository, *old, *new)),
            recorded_now()?,
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// Stores every event waiting in `spool` in one transaction, every commit
    /// made before any rewrite, then removes the files it read. An event
    /// whose repository is gone or whose session is no longer stored is
    /// dropped.
    pub fn ingest_commit_spool(&self, spool: &CommitSpool) -> Result<(), SessionError> {
        let files = spool.waiting().map_err(StorageError::from)?;
        if files.is_empty() {
            return Ok(());
        }
        let events: Vec<&SpoolEvent> = files.iter().flat_map(|file| &file.events).collect();
        let keys = repository_keys(&events);
        let key = |repository: &Path| keys.get(repository).map(String::as_str);
        let recorded_at = recorded_now()?;
        let transaction =
            Transaction::new_unchecked(self.connection(), TransactionBehavior::Immediate)?;
        for event in &events {
            if let SpoolEvent::Made {
                session,
                repository,
                commit,
            } = event
                && let Some(repository) = key(repository)
            {
                insert(&transaction, repository, commit, *session, recorded_at)?;
            }
        }
        carry(
            &transaction,
            events.iter().filter_map(|event| match event {
                SpoolEvent::Rewritten {
                    repository,
                    old,
                    new,
                    ..
                } => Some((key(repository)?, old.as_str(), new.as_str())),
                SpoolEvent::Made { .. } => None,
            }),
            recorded_at,
        )?;
        transaction.commit()?;
        CommitSpool::remove(&files).map_err(StorageError::from)?;
        Ok(())
    }

    /// The origins of those of `commits` a session made, keyed by commit id.
    pub fn commit_origins(
        &self,
        repository: &Path,
        commits: &[&str],
    ) -> Result<HashMap<String, CommitOrigin>, SessionError> {
        if commits.is_empty() {
            return Ok(HashMap::new());
        }
        let mut statement = self.connection().prepare_cached(LOOKUP)?;
        let mut rows = statement.query(params![
            repository.to_string_lossy(),
            Value::from(commits).to_string()
        ])?;
        let mut origins = HashMap::new();
        while let Some(row) = rows.next()? {
            origins.insert(
                row.get(0)?,
                CommitOrigin {
                    session: id_from_row(row, 1)?,
                    title: row.get(2)?,
                    cwd: row.get(3)?,
                },
            );
        }
        Ok(origins)
    }
}

fn recorded_now() -> Result<i64, SessionError> {
    to_i64(now_millis(), RECORDED_AT_FIELD)
}

fn insert(
    connection: &Connection,
    repository: &str,
    commit: &str,
    session: SessionId,
    recorded_at: i64,
) -> Result<(), SessionError> {
    connection.prepare_cached(INSERT)?.execute(params![
        repository,
        commit,
        session.as_bytes().as_slice(),
        recorded_at,
    ])?;
    Ok(())
}

/// Gives each `(repository, old, new)` rewrite's new commit the session that
/// made the old one, replacing the session the new commit was recorded for.
/// Several old commits squashed into one new commit give it the first origin
/// among them, and a new commit none of whose old commits has one keeps none.
fn carry<'a>(
    connection: &Connection,
    rewrites: impl IntoIterator<Item = (&'a str, &'a str, &'a str)>,
    recorded_at: i64,
) -> Result<(), SessionError> {
    let mut carry = connection.prepare_cached(CARRY)?;
    let mut forget = connection.prepare_cached(FORGET)?;
    let mut carried = HashSet::new();
    for (repository, old, new) in rewrites {
        if carried.contains(&(repository, new)) {
            continue;
        }
        if carry.execute(params![repository, old, new, recorded_at])? > 0 {
            carried.insert((repository, new));
        } else {
            forget.execute(params![repository, new])?;
        }
    }
    Ok(())
}

/// The canonical key of each repository `events` name that still exists.
fn repository_keys<'a>(events: &[&'a SpoolEvent]) -> HashMap<&'a Path, String> {
    events
        .iter()
        .map(|event| match event {
            SpoolEvent::Made { repository, .. } | SpoolEvent::Rewritten { repository, .. } => {
                repository.as_path()
            }
        })
        .collect::<HashSet<_>>()
        .into_iter()
        .filter_map(|repository| {
            let canonical = fs::canonicalize(repository).ok()?;
            Some((repository, canonical.to_string_lossy().into_owned()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::StateDir;
    use crate::sessions::Session;

    const MODEL: &str = "test/model";
    const CWD: &str = "/project";
    const OTHER_CWD: &str = "/other";
    const REPOSITORY: &str = "/project/.git";
    const OTHER_REPOSITORY: &str = "/other/.git";
    const MISSING_REPOSITORY: &str = "/no/such/repository/.git";
    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
    const REWRITTEN: &str = "89abcdef0123456789abcdef0123456789abcdef";
    const REWRITTEN_AGAIN: &str = "456789abcdef0123456789abcdef0123456789ab";
    const UNKNOWN: &str = "fedcba9876543210fedcba9876543210fedcba98";
    const FIRST_WINS: &str = "a commit must keep the session that first recorded it";
    const CARRIED: &str = "a rewritten commit must take the session of the commit it replaced";
    const NOT_CARRIED: &str = "a rewritten commit nothing made must keep no origin";
    const CASCADE: &str = "a commit's origin must go with its session";
    const NO_MATCH: &str = "a lookup must find only the commits recorded for its repository";
    const REWRITE_KEEPS_ROWS: &str = "saving a session must keep its commit origins";
    const INGESTED: &str = "every spooled commit must name its original maker";
    const DROPPED: &str = "an event of a missing session or repository must be dropped";
    const SPOOL_EMPTIED: &str = "ingested spool files must be removed";

    type TestSession = Session<Value, Value, Value>;

    fn open() -> (TempDir, SessionDatabase) {
        let temp = TempDir::new().unwrap();
        let database =
            SessionDatabase::open(&StateDir::from_path(temp.path().to_path_buf())).unwrap();
        (temp, database)
    }

    fn session(database: &mut SessionDatabase, cwd: &str) -> TestSession {
        let session = TestSession::new(MODEL, cwd);
        database.save(&session, None).unwrap();
        session
    }

    fn origin_in(database: &SessionDatabase, repository: &Path, commit: &str) -> Option<SessionId> {
        database
            .commit_origins(repository, &[commit])
            .unwrap()
            .remove(commit)
            .map(|origin| origin.session)
    }

    fn origin_of(database: &SessionDatabase, commit: &str) -> Option<SessionId> {
        origin_in(database, Path::new(REPOSITORY), commit)
    }

    fn record(database: &SessionDatabase, commit: &str, session: SessionId) {
        database
            .record_commit_origin(Path::new(REPOSITORY), commit, session)
            .unwrap();
    }

    fn spool(temp: &TempDir) -> CommitSpool {
        CommitSpool::new(&StateDir::from_path(temp.path().to_path_buf()))
    }

    fn made(session: SessionId, repository: &Path, commit: &str) -> SpoolEvent {
        SpoolEvent::Made {
            session,
            repository: repository.to_path_buf(),
            commit: commit.to_owned(),
        }
    }

    fn rewritten(session: SessionId, repository: &Path, old: &str, new: &str) -> SpoolEvent {
        SpoolEvent::Rewritten {
            session,
            repository: repository.to_path_buf(),
            old: old.to_owned(),
            new: new.to_owned(),
        }
    }

    #[test]
    fn a_recorded_commit_names_its_session() {
        let (_temp, mut database) = open();
        let maker = session(&mut database, CWD);

        record(&database, COMMIT, maker.id);

        assert_eq!(
            database
                .commit_origins(Path::new(REPOSITORY), &[COMMIT, UNKNOWN])
                .unwrap(),
            HashMap::from([(
                COMMIT.to_owned(),
                CommitOrigin {
                    session: maker.id,
                    title: maker.title.clone(),
                    cwd: CWD.to_owned(),
                },
            )])
        );
    }

    #[test]
    fn the_first_recorder_wins() {
        let (_temp, mut database) = open();
        let first = session(&mut database, CWD);
        let second = session(&mut database, OTHER_CWD);

        record(&database, COMMIT, first.id);
        record(&database, COMMIT, second.id);

        assert_eq!(origin_of(&database, COMMIT), Some(first.id), "{FIRST_WINS}");
    }

    #[test_case(true ; "the_replaced_commit_has_an_origin")]
    #[test_case(false ; "nothing_made_the_replaced_commit")]
    fn a_rewrite_gives_the_new_commit_the_origin_of_the_old(recorded: bool) {
        let (_temp, mut database) = open();
        let maker = session(&mut database, CWD);
        let rewriter = session(&mut database, OTHER_CWD);
        if recorded {
            record(&database, COMMIT, maker.id);
        }
        record(&database, REWRITTEN, rewriter.id);

        database
            .carry_commit_origins(Path::new(REPOSITORY), &[(COMMIT, REWRITTEN)])
            .unwrap();

        let (expected, reason) = if recorded {
            (Some(maker.id), CARRIED)
        } else {
            (None, NOT_CARRIED)
        };
        assert_eq!(origin_of(&database, REWRITTEN), expected, "{reason}");
    }

    #[test]
    fn a_chain_of_rewrites_carries_the_first_origin() {
        let (_temp, mut database) = open();
        let maker = session(&mut database, CWD);
        record(&database, COMMIT, maker.id);

        database
            .carry_commit_origins(
                Path::new(REPOSITORY),
                &[(COMMIT, REWRITTEN), (REWRITTEN, REWRITTEN_AGAIN)],
            )
            .unwrap();

        assert_eq!(
            origin_of(&database, REWRITTEN_AGAIN),
            Some(maker.id),
            "{CARRIED}"
        );
    }

    #[test_case(&[(UNKNOWN, REWRITTEN_AGAIN), (COMMIT, REWRITTEN_AGAIN), (REWRITTEN, REWRITTEN_AGAIN)] ; "after_an_unknown_commit")]
    #[test_case(&[(COMMIT, REWRITTEN_AGAIN), (REWRITTEN, REWRITTEN_AGAIN)] ; "first_in_order")]
    fn a_squash_takes_the_first_origin_among_its_commits(rewrites: &[(&str, &str)]) {
        let (_temp, mut database) = open();
        let first = session(&mut database, CWD);
        let second = session(&mut database, OTHER_CWD);
        record(&database, COMMIT, first.id);
        record(&database, REWRITTEN, second.id);

        database
            .carry_commit_origins(Path::new(REPOSITORY), rewrites)
            .unwrap();

        assert_eq!(
            origin_of(&database, REWRITTEN_AGAIN),
            Some(first.id),
            "{CARRIED}"
        );
    }

    #[test]
    fn deleting_a_session_removes_its_origins() {
        let (_temp, mut database) = open();
        let maker = session(&mut database, CWD);
        record(&database, COMMIT, maker.id);

        database.delete(maker.id, None).unwrap();

        assert_eq!(origin_of(&database, COMMIT), None, "{CASCADE}");
    }

    #[test]
    fn a_rewritten_session_keeps_its_origins() {
        let (_temp, mut database) = open();
        let mut maker = session(&mut database, CWD);
        record(&database, COMMIT, maker.id);
        maker.push_message(json!({"role": "user", "content": []}));

        database.save(&maker, None).unwrap();

        assert_eq!(
            origin_of(&database, COMMIT),
            Some(maker.id),
            "{REWRITE_KEEPS_ROWS}"
        );
    }

    #[test_case(REPOSITORY, UNKNOWN ; "an_unknown_commit")]
    #[test_case(OTHER_REPOSITORY, COMMIT ; "another_repository")]
    fn a_lookup_finds_nothing_for(repository: &str, commit: &str) {
        let (_temp, mut database) = open();
        let maker = session(&mut database, CWD);
        record(&database, COMMIT, maker.id);

        assert!(
            database
                .commit_origins(Path::new(repository), &[commit])
                .unwrap()
                .is_empty(),
            "{NO_MATCH}"
        );
    }

    #[test]
    fn ingesting_the_spool_credits_original_makers_and_empties_it() {
        let (temp, mut database) = open();
        let repository = TempDir::new().unwrap();
        let key = fs::canonicalize(repository.path()).unwrap();
        let maker = session(&mut database, CWD);
        let rewriter = session(&mut database, OTHER_CWD);
        let spool = spool(&temp);
        spool
            .write(&[made(maker.id, repository.path(), COMMIT)])
            .unwrap();
        spool
            .write(&[
                made(rewriter.id, repository.path(), REWRITTEN),
                rewritten(rewriter.id, repository.path(), COMMIT, REWRITTEN),
                rewritten(rewriter.id, repository.path(), REWRITTEN, REWRITTEN_AGAIN),
            ])
            .unwrap();

        database.ingest_commit_spool(&spool).unwrap();

        for commit in [COMMIT, REWRITTEN, REWRITTEN_AGAIN] {
            assert_eq!(
                origin_in(&database, &key, commit),
                Some(maker.id),
                "{INGESTED}"
            );
        }
        assert!(spool.waiting().unwrap().is_empty(), "{SPOOL_EMPTIED}");
    }

    #[test_case(false, true ; "missing_session")]
    #[test_case(true, false ; "missing_repository")]
    fn ingesting_the_spool_drops_events_of_a(session_stored: bool, repository_exists: bool) {
        let (temp, mut database) = open();
        let repository = TempDir::new().unwrap();
        let key = fs::canonicalize(repository.path()).unwrap();
        let maker = if session_stored {
            session(&mut database, CWD).id
        } else {
            SessionId::generate()
        };
        let named = if repository_exists {
            repository.path().to_path_buf()
        } else {
            PathBuf::from(MISSING_REPOSITORY)
        };
        let spool = spool(&temp);
        spool.write(&[made(maker, &named, COMMIT)]).unwrap();

        database.ingest_commit_spool(&spool).unwrap();

        assert_eq!(origin_in(&database, &key, COMMIT), None, "{DROPPED}");
        assert!(spool.waiting().unwrap().is_empty(), "{SPOOL_EMPTIED}");
    }
}
