//! Reading commits out of the project's repository, in the git engine.
//!
//! Two questions are asked of a repository and no more: what the recent log
//! holds, which is the window the composer searches and validates against, and
//! what one commit of it says, which is what the model is handed. Both walk the
//! repository's objects, so the engine reads them under a walk's limits.

use std::path::{Path, PathBuf};

use caudra_files::scm::engine::Engine;
use caudra_files::scm::repo::ScmError;

pub use caudra_files::scm::repo::{COMMIT_FILES, CommitDetail, CommitFile, CommitSummary};

/// How far back a commit mention can reach. One number governs the local read,
/// the window a remote workspace is asked for, and the search send-time
/// resolution runs, so the popup can only ever offer a commit that resolves.
pub const LOG_WINDOW: usize = 200;
/// Digits of an abbreviated hash, matching what the workbench displays.
pub const ID_LENGTH: usize = 7;
/// Characters of a full hash. A run this long is not plausible prose, which is
/// what lets one resolve before any log has been read.
pub const FULL_ID_LENGTH: usize = 40;

#[derive(Debug, thiserror::Error)]
pub enum CommitError {
    #[error("{0} is not inside a git repository")]
    NotARepository(PathBuf),
    #[error("no commit matches {0}")]
    Unknown(String),
    #[error("the repository could not be read: {0}")]
    Read(String),
}

impl From<ScmError> for CommitError {
    fn from(error: ScmError) -> Self {
        match error {
            ScmError::NotARepository(path) => Self::NotARepository(path),
            ScmError::UnknownCommit(revision) => Self::Unknown(revision),
            error => Self::Read(error.to_string()),
        }
    }
}

/// The most recent `limit` commits reachable from `HEAD` of the repository
/// holding `root`.
///
/// A repository with no commits yet is empty rather than an error: a fresh
/// project is a normal thing to be typing in.
pub fn log(root: &Path, limit: usize) -> Result<Vec<CommitSummary>, CommitError> {
    Ok(Engine::current().mention_log(root, limit, &never)?)
}

/// One commit in full, by full or abbreviated hash.
pub fn show(root: &Path, id: &str) -> Result<CommitDetail, CommitError> {
    Ok(Engine::current().mention(root, id, &never)?)
}

fn never() -> bool {
    false
}

/// The abbreviation the composer inserts for a full hash.
pub fn abbreviate(id: &str) -> String {
    id.get(..ID_LENGTH).unwrap_or(id).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use caudra_workspace::ScmChangeKind;
    use gix::ObjectId;
    use gix::actor::SignatureRef;
    use gix::bstr::BString;
    use test_case::test_case;

    const AUTHOR: &str = "Ada Lovelace";
    const EMAIL: &str = "ada@example.com";
    const AUTHOR_TIME: &str = "1700000000 +0000";
    const COMMITTER_TIME: &str = "1700003600 +0530";
    const COMMITTED_UNIX_SECONDS: i64 = 1_700_003_600;
    const SUBJECT: &str = "Fix login crash on empty session";
    const BODY: &str = "Sessions restored from disk could carry an empty\ntoken list.";
    const EXPECT_FILES: &str = "the commit lists the paths it touched";

    struct Fixture {
        _dir: tempfile::TempDir,
        root: PathBuf,
    }

    fn short(id: ObjectId) -> String {
        id.to_hex_with_len(ID_LENGTH).to_string()
    }

    /// A repository built through `gix` rather than the `git` binary, so the
    /// tests do not depend on what is installed.
    fn fixture() -> Fixture {
        crate::engine::run_in_process();
        let dir = tempfile::tempdir().expect("a temporary directory");
        gix::init(dir.path()).expect("a repository");
        Fixture {
            root: dir.path().to_path_buf(),
            _dir: dir,
        }
    }

    /// The repository at `path`, to write commits in.
    #[expect(
        clippy::disallowed_methods,
        reason = "a test fixture opens the repository to write what the test reads"
    )]
    fn opened(path: &Path) -> gix::Repository {
        gix::open(path).expect("a repository")
    }

    fn write_blob(repo: &gix::Repository, content: &str) -> ObjectId {
        repo.write_blob(content.as_bytes()).expect("a blob").into()
    }

    fn write_tree(repo: &gix::Repository, entries: &[(&str, ObjectId)]) -> ObjectId {
        let mut tree = gix::objs::Tree::empty();
        for (name, id) in entries {
            tree.entries.push(gix::objs::tree::Entry {
                mode: gix::objs::tree::EntryKind::Blob.into(),
                filename: BString::from(*name),
                oid: *id,
            });
        }
        tree.entries.sort();
        repo.write_object(&tree).expect("a tree").detach()
    }

    fn commit(
        repo: &gix::Repository,
        message: &str,
        tree: ObjectId,
        parents: Vec<ObjectId>,
    ) -> ObjectId {
        let author = SignatureRef {
            name: AUTHOR.into(),
            email: EMAIL.into(),
            time: AUTHOR_TIME,
        };
        let committer = SignatureRef {
            time: COMMITTER_TIME,
            ..author
        };
        repo.commit_as(committer, author, "HEAD", message, tree, parents)
            .expect("a commit")
            .detach()
    }

    /// One commit adding `first.txt`, then one modifying it and adding
    /// `second.txt`, so both sides of the listing have something to say.
    fn two_commits(fixture: &Fixture) -> (ObjectId, ObjectId) {
        let repo = opened(&fixture.root);
        let blob = write_blob(&repo, "one\n");
        let root_tree = write_tree(&repo, &[("first.txt", blob)]);
        let root = commit(&repo, "initial\n", root_tree, Vec::new());

        let changed = write_blob(&repo, "two\n");
        let added = write_blob(&repo, "new\n");
        let tree = write_tree(&repo, &[("first.txt", changed), ("second.txt", added)]);
        let tip = commit(&repo, &format!("{SUBJECT}\n\n{BODY}\n"), tree, vec![root]);
        (root, tip)
    }

    #[test]
    fn a_repository_with_no_commits_logs_nothing() {
        let fixture = fixture();
        assert!(log(&fixture.root, LOG_WINDOW).expect("a log").is_empty());
    }

    #[test]
    fn a_path_outside_a_repository_is_named_as_such() {
        crate::engine::run_in_process();
        let dir = tempfile::tempdir().expect("a temporary directory");
        assert!(matches!(
            log(dir.path(), LOG_WINDOW),
            Err(CommitError::NotARepository(_))
        ));
    }

    #[test]
    fn the_log_reads_newest_first() {
        let fixture = fixture();
        let (root, tip) = two_commits(&fixture);
        let log = log(&fixture.root, LOG_WINDOW).expect("a log");
        assert_eq!(
            log.iter()
                .map(|entry| entry.id.as_str())
                .collect::<Vec<_>>(),
            [tip.to_string(), root.to_string()]
        );
        assert_eq!(log[0].subject, SUBJECT);
        assert_eq!(log[0].author, AUTHOR);
        assert_eq!(log[0].committed_unix_seconds, COMMITTED_UNIX_SECONDS);
    }

    #[test]
    fn a_multi_line_message_keeps_its_body() {
        let fixture = fixture();
        let (_, tip) = two_commits(&fixture);
        let detail = show(&fixture.root, &short(tip)).expect("a commit");
        assert_eq!(detail.subject, SUBJECT);
        assert_eq!(detail.body, BODY);
        assert_eq!(detail.committed_unix_seconds, COMMITTED_UNIX_SECONDS);
    }

    #[test]
    fn a_commit_lists_what_it_changed_against_its_parent() {
        let fixture = fixture();
        let (_, tip) = two_commits(&fixture);
        let detail = show(&fixture.root, &short(tip)).expect("a commit");
        assert_eq!(
            detail
                .files
                .iter()
                .map(|file| (file.path.as_str(), file.change))
                .collect::<Vec<_>>(),
            [
                ("first.txt", ScmChangeKind::Modified),
                ("second.txt", ScmChangeKind::Added),
            ],
            "{EXPECT_FILES}"
        );
        assert!(!detail.files_truncated);
    }

    #[test_case(0 ; "an empty commit")]
    #[test_case(COMMIT_FILES ; "at the limit")]
    fn commits_at_or_below_the_file_limit_are_complete(count: usize) {
        let fixture = fixture();
        let repo = opened(&fixture.root);
        let blob = write_blob(&repo, BODY);
        let names: Vec<_> = (0..count).map(|index| format!("file-{index}")).collect();
        let entries: Vec<_> = names.iter().map(|name| (name.as_str(), blob)).collect();
        let tree = write_tree(&repo, &entries);
        let id = commit(&repo, SUBJECT, tree, Vec::new());
        let detail = show(&fixture.root, &id.to_string()).unwrap();
        assert_eq!(detail.files.len(), count);
        assert!(!detail.files_truncated);
    }

    /// A root commit has no parent to read against, and must still list what it
    /// introduced rather than failing.
    #[test]
    fn a_root_commit_lists_its_files_against_the_empty_tree() {
        let fixture = fixture();
        let (root, _) = two_commits(&fixture);
        let detail = show(&fixture.root, &short(root)).expect("a commit");
        assert_eq!(
            detail
                .files
                .iter()
                .map(|file| (file.path.as_str(), file.change))
                .collect::<Vec<_>>(),
            [("first.txt", ScmChangeKind::Added)],
            "{EXPECT_FILES}"
        );
        assert!(detail.parents.is_empty());
    }

    #[test]
    fn an_abbreviated_hash_resolves_to_the_same_commit_as_the_full_one() {
        let fixture = fixture();
        let (_, tip) = two_commits(&fixture);
        let full = show(&fixture.root, &tip.to_string()).expect("a commit");
        let abbreviated = show(&fixture.root, &short(tip)).expect("a commit");
        assert_eq!(full, abbreviated);
    }

    #[test]
    fn a_hash_no_commit_carries_is_named_as_unknown() {
        let fixture = fixture();
        two_commits(&fixture);
        assert!(matches!(
            show(&fixture.root, "0000000"),
            Err(CommitError::Unknown(_))
        ));
    }

    #[test]
    fn a_subject_only_commit_has_an_empty_body() {
        let fixture = fixture();
        let (root, _) = two_commits(&fixture);
        assert!(
            show(&fixture.root, &short(root))
                .expect("a commit")
                .body
                .is_empty()
        );
    }
}
