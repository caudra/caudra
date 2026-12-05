//! The versions of one file the history `HEAD` reaches: each commit that wrote the file new bytes,
//! newest first, with the SHA-256 of those bytes.

use std::collections::HashMap;

use gix::revision::walk::Sorting;
use gix::traverse::commit::simple::CommitTimeOrder;
use gix::{ObjectId, Repository};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{
    Commit, HISTORY_WALK_LIMIT, ScmError, blob_limit, blob_within, commit_of, entry_id, read_error,
};
use crate::fs::digest::hex;

/// A commit that wrote the file, and the SHA-256 of what it wrote, `None` when the file is past
/// the size limit a revision read takes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRevision {
    pub commit: Commit,
    pub sha256: Option<String>,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileLog {
    pub revisions: Vec<FileRevision>,
    /// Where the next page starts, `None` once the walk, which stops at [`HISTORY_WALK_LIMIT`]
    /// commits, found no more.
    pub next: Option<usize>,
}

/// One page of the commits `HEAD` reaches in `repo`, newest first, that left `relative` with
/// other bytes than their first parent did. A commit that deleted it is left out: it has no
/// version to read. The git engine runs it, as [`crate::scm::engine::Engine::file_log`].
#[expect(
    clippy::disallowed_methods,
    reason = "worker-side: only the git engine's job handler reaches it"
)]
pub(in crate::scm) fn file_log_in(
    repo: &Repository,
    relative: &str,
    offset: usize,
    limit: usize,
) -> Result<FileLog, ScmError> {
    let Ok(head) = repo.head_id() else {
        return Ok(FileLog::default());
    };
    let walk = head
        .ancestors()
        .sorting(Sorting::ByCommitTime(CommitTimeOrder::NewestFirst))
        .all()
        .map_err(read_error)?;
    let mut hashes: HashMap<ObjectId, Option<String>> = HashMap::new();
    let mut log = FileLog::default();
    let mut skipped = 0;
    for info in walk.take(HISTORY_WALK_LIMIT) {
        let info = info.map_err(read_error)?;
        let commit = repo.find_commit(info.id).map_err(read_error)?;
        let Some(blob) = entry_id(&mut commit.tree().map_err(read_error)?, relative)? else {
            continue;
        };
        let parent = match commit
            .parent_ids()
            .next()
            .filter(|parent| repo.has_object(parent))
        {
            Some(parent) => entry_id(
                &mut repo
                    .find_commit(parent)
                    .map_err(read_error)?
                    .tree()
                    .map_err(read_error)?,
                relative,
            )?,
            None => None,
        };
        if parent == Some(blob) {
            continue;
        }
        if skipped < offset {
            skipped += 1;
            continue;
        }
        if log.revisions.len() == limit {
            log.next = Some(offset + limit);
            break;
        }
        let sha256 = match hashes.get(&blob) {
            Some(hash) => hash.clone(),
            None => {
                let hash = match blob_within(repo, blob, blob_limit(relative)) {
                    Ok(bytes) => Some(hex(&Sha256::digest(bytes))),
                    Err(ScmError::TooLarge) => None,
                    Err(error) => return Err(error),
                };
                hashes.insert(blob, hash.clone());
                hash
            }
        };
        log.revisions.push(FileRevision {
            commit: commit_of(repo, info.id)?,
            sha256,
        });
    }
    Ok(log)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::ops::Range;
    use std::path::Path;
    use std::process::Command;

    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::scm::engine::Engine;

    const FILE: &str = "graphs/team.cgraph";
    const OTHER: &str = "notes.txt";
    const DAYS: [&str; 5] = [
        "2026-01-01T00:00:00Z",
        "2026-01-02T00:00:00Z",
        "2026-01-03T00:00:00Z",
        "2026-01-04T00:00:00Z",
        "2026-01-05T00:00:00Z",
    ];

    /// Runs git in `dir` with commits dated `date`.
    fn git(dir: &Path, args: &[&str], date: &str) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", dir.join("no-global-config"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Caudra Test")
            .env("GIT_AUTHOR_EMAIL", "test@caudra.invalid")
            .env("GIT_COMMITTER_NAME", "Caudra Test")
            .env("GIT_COMMITTER_EMAIL", "test@caudra.invalid")
            .env("GIT_AUTHOR_DATE", date)
            .env("GIT_COMMITTER_DATE", date)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    /// Commits `content` at `path`, or its deletion, dated `date`, and answers the commit's id.
    fn commit(dir: &Path, path: &str, content: Option<&[u8]>, date: &str) -> String {
        match content {
            Some(content) => {
                let file = dir.join(path);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(&file, content).unwrap();
                git(dir, &["add", path], date);
            }
            None => {
                git(dir, &["rm", "-q", path], date);
            }
        }
        git(dir, &["commit", "-q", "-m", path], date);
        git(dir, &["rev-parse", "HEAD"], date)
    }

    /// The page of [`FILE`]'s history from `offset`, as the git engine walks it.
    fn log_of(dir: &Path, offset: usize, limit: usize) -> FileLog {
        let engine = Engine::current();
        let repository = engine.locate(dir, &|| false).unwrap();
        engine
            .file_log(&repository, FILE, offset, limit, &|| false)
            .unwrap()
    }

    fn sha256(bytes: &[u8]) -> Option<String> {
        Some(hex(&Sha256::digest(bytes)))
    }

    /// A history that writes [`FILE`] twice, touches only [`OTHER`] between, deletes it, and
    /// writes the first bytes back.
    fn history() -> (TempDir, Vec<String>) {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        git(dir, &["init", "-q", "-b", "main"], DAYS[0]);
        let first = commit(dir, FILE, Some(b"one"), DAYS[0]);
        commit(dir, OTHER, Some(b"x"), DAYS[1]);
        let second = commit(dir, FILE, Some(b"two"), DAYS[2]);
        commit(dir, FILE, None, DAYS[3]);
        let restored = commit(dir, FILE, Some(b"one"), DAYS[4]);
        (tmp, vec![restored, second, first])
    }

    #[test]
    fn only_commits_that_wrote_new_bytes_are_listed_newest_first() {
        let (tmp, expected) = history();

        let log = log_of(tmp.path(), 0, 10);

        let ids: Vec<&str> = log.revisions.iter().map(|r| r.commit.id.as_str()).collect();
        assert_eq!(ids, expected);
        let hashes: Vec<Option<String>> = log.revisions.into_iter().map(|r| r.sha256).collect();
        assert_eq!(hashes, [sha256(b"one"), sha256(b"two"), sha256(b"one")]);
        assert_eq!(log.next, None);
    }

    #[test_case(0, 2, 0..2, Some(2) ; "first_page")]
    #[test_case(2, 2, 2..3, None ; "last_page")]
    fn pages_continue_where_the_last_stopped(
        offset: usize,
        limit: usize,
        shown: Range<usize>,
        next: Option<usize>,
    ) {
        let (tmp, expected) = history();

        let log = log_of(tmp.path(), offset, limit);

        let ids: Vec<String> = log.revisions.into_iter().map(|r| r.commit.id).collect();
        assert_eq!(ids, expected[shown]);
        assert_eq!(log.next, next);
    }
}
