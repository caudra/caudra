//! What a commit mention reads of a repository: the recent log the composer searches and
//! validates against, and what one commit of it says, which is what the model is handed. Nothing
//! here reads a blob: a mention carries a message and a list of paths, never a diff. The git
//! engine runs both, as [`crate::scm::engine::Engine::mention_log`] and
//! [`crate::scm::engine::Engine::mention`].

use gix::Repository;
use gix::bstr::ByteSlice;
use gix::object::tree::diff::{Action, Change as TreeChange};
use serde::{Deserialize, Serialize};

use super::{ID_LENGTH, ScmError, read_error};

/// Paths one commit may list. A merge or a formatting sweep can touch thousands, and a list
/// nobody will read is not worth the turn's budget.
pub const COMMIT_FILES: usize = 100;

/// One commit of the log window, as the popup lists it and the scanner validates against it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitSummary {
    /// The full hash. Abbreviations are resolved against this by prefix, so one index answers
    /// for every length the grammar admits.
    pub id: String,
    pub subject: String,
    pub author: String,
    pub committed_unix_seconds: i64,
}

impl CommitSummary {
    pub fn short(&self) -> &str {
        &self.id[..ID_LENGTH.min(self.id.len())]
    }
}

/// Everything a commit mention puts in front of the model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitDetail {
    pub id: String,
    pub parents: Vec<String>,
    pub author_name: String,
    pub author_email: String,
    pub committed_unix_seconds: i64,
    pub subject: String,
    /// The message past its subject line, already trimmed. Empty when the commit has only a
    /// subject, which is not an error.
    pub body: String,
    pub files: Vec<CommitFile>,
    /// Set when [`COMMIT_FILES`] cut the listing short.
    pub files_truncated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitFile {
    pub path: String,
    pub change: ChangeKind,
}

/// The most recent `limit` commits reachable from `HEAD`. A repository with no commits yet is
/// empty rather than an error: a fresh project is a normal thing to be typing in.
#[expect(
    clippy::disallowed_methods,
    reason = "worker-side: only the git engine's job handler reaches it"
)]
pub(in crate::scm) fn log_of(
    repo: &Repository,
    limit: usize,
) -> Result<Vec<CommitSummary>, ScmError> {
    let Ok(head) = repo.head_id() else {
        return Ok(Vec::new());
    };
    let mut log = Vec::new();
    for info in head.ancestors().all().map_err(read_error)?.take(limit) {
        let info = info.map_err(read_error)?;
        let commit = repo.find_commit(info.id).map_err(read_error)?;
        let signature = commit.author().map_err(read_error)?;
        log.push(CommitSummary {
            id: info.id.to_string(),
            subject: split_message(&commit.message_raw().map_err(read_error)?.to_str_lossy()).0,
            author: signature.name.to_str_lossy().trim().to_owned(),
            committed_unix_seconds: commit.time().map(|time| time.seconds).unwrap_or_default(),
        });
    }
    Ok(log)
}

/// The commit `revision`, a full or abbreviated hash, names, in full.
#[expect(
    clippy::disallowed_methods,
    reason = "worker-side: only the git engine's job handler reaches it"
)]
pub(in crate::scm) fn detail_of(
    repo: &Repository,
    revision: &str,
) -> Result<CommitDetail, ScmError> {
    let unknown = || ScmError::UnknownCommit(revision.to_owned());
    let object = repo.rev_parse_single(revision).map_err(|_| unknown())?;
    let commit = repo.find_commit(object).map_err(|_| unknown())?;
    let signature = commit.author().map_err(read_error)?;
    let message = commit.message_raw().map_err(read_error)?.to_str_lossy();
    let (subject, body) = split_message(&message);
    let (files, files_truncated) = files_of(repo, &commit)?;
    Ok(CommitDetail {
        id: commit.id().to_string(),
        parents: commit
            .parent_ids()
            .map(|id| id.detach().to_string())
            .collect(),
        author_name: signature.name.to_str_lossy().trim().to_owned(),
        author_email: signature.email.to_str_lossy().trim().to_owned(),
        committed_unix_seconds: commit.time().map(|time| time.seconds).unwrap_or_default(),
        subject,
        body,
        files,
        files_truncated,
    })
}

/// Every path a commit changed against its first parent, and how. A root commit is read against
/// the empty tree, so the first commit of a repository lists its files rather than failing.
#[expect(
    clippy::disallowed_methods,
    reason = "worker-side: only the git engine's job handler reaches it"
)]
fn files_of(
    repo: &Repository,
    commit: &gix::Commit<'_>,
) -> Result<(Vec<CommitFile>, bool), ScmError> {
    let tree = commit.tree().map_err(read_error)?;
    let parent = match commit.parent_ids().next() {
        Some(parent) => repo
            .find_commit(parent)
            .map_err(read_error)?
            .tree()
            .map_err(read_error)?,
        None => repo.empty_tree(),
    };
    let mut files = Vec::new();
    let mut truncated = false;
    parent
        .changes()
        .map_err(read_error)?
        .options(|options| {
            options.track_rewrites(None);
        })
        .for_each_to_obtain_tree(&tree, |change| {
            if files.len() >= COMMIT_FILES {
                truncated = true;
                return Ok(Action::Break(()));
            }
            let change_kind = match change {
                TreeChange::Addition { entry_mode, .. } if entry_mode.is_blob() => {
                    ChangeKind::Added
                }
                TreeChange::Deletion { entry_mode, .. } if entry_mode.is_blob() => {
                    ChangeKind::Deleted
                }
                TreeChange::Modification { entry_mode, .. } if entry_mode.is_blob() => {
                    ChangeKind::Modified
                }
                _ => return Ok(Action::Continue(())),
            };
            files.push(CommitFile {
                path: change.location().to_str_lossy().into_owned(),
                change: change_kind,
            });
            Ok(Action::Continue(()))
        })
        .map_err(read_error)?;
    Ok((files, truncated))
}

/// Splits a raw commit message into its subject line and the rest. The first line alone is the
/// subject, which is what git's own abbreviation does, so mentions read the same however the
/// commit was wrapped.
fn split_message(message: &str) -> (String, String) {
    let message = message.trim_end();
    let (subject, body) = message.split_once('\n').unwrap_or((message, ""));
    (subject.trim().to_owned(), body.trim().to_owned())
}
