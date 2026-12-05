//! Repository operations that run the git CLI: commit, the remote ones, and
//! those that move `HEAD`, refs or the stash. Each checks its request and
//! the repository first, then hands git to a [`Runner`], which bounds how
//! long it runs and how much of its output is kept.

use std::env;
use std::iter;
use std::num::NonZeroU32;
use std::process::{Command, ExitStatus};
use std::slice;
use std::time::Duration;

use gix::bstr::ByteSlice;
use gix::url::Scheme;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::debug;

use crate::scm::engine::{Checked, Engine, Pending};
use crate::scm::repo::{
    Commit, ID_LENGTH, NamedRefs, Operation, RefKind, Repo, ScmError, Upstream,
    configured_globally, split_remote_branch, valid_branch_name, valid_tag_name,
};

/// How long one git command may run.
pub const GIT_TIMEOUT: Duration = Duration::from_secs(120);
const HEAD: &str = "HEAD";
const MAX_MESSAGE: usize = 64 * 1024;
const MIN_ID: usize = 4;
const MAX_ID: usize = 64;
const DEFAULT_REMOTE: &str = "origin";
const BRANCH_REFS: &str = "refs/heads/";
const REMOTE_REFS: &str = "refs/remotes/";
/// Where a code host keeps each change request's head, as a prefix and
/// suffix around its number.
const CHANGE_REQUEST_HEADS: [(&str, &str); 2] =
    [("refs/pull/", "/head"), ("refs/merge-requests/", "/head")];
const MAX_CHANGE_REQUEST_DIGITS: usize = 20;
/// Where a change request's head may go: a branch of its own, `pr/<n>-<slug>`.
const CHANGE_REQUEST_BRANCHES: &str = "pr/";
const REFSPEC_SEPARATOR: char = ':';
const SSH_COMMAND_VAR: &str = "GIT_SSH_COMMAND";
/// Each names the ssh git starts, `GIT_SSH_COMMAND` ahead of `GIT_SSH`.
const SSH_COMMAND_VARS: [&str; 2] = [SSH_COMMAND_VAR, "GIT_SSH"];
const SSH_COMMAND_KEY: &str = "core.sshCommand";
const BATCH_SSH: &str = "ssh -o BatchMode=yes";
const MAX_SUBJECT_CHARS: usize = 200;
const MAX_REMOTE_NAME: usize = 64;
const REMOTE_NAME_PUNCTUATION: &[u8] = b"._-";
const MAX_URL: usize = 2048;
const MAX_MERGE_NAME: usize = 256;
/// What `git merge` exits with when it stopped on conflicts.
const MERGE_STOPPED: i32 = 1;
/// Variables that would point git at another repository than the one asked.
const FOREIGN_REPOSITORY: [&str; 4] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
];
pub const MESSAGE_REQUIRED: &str = "Provide a nonempty commit message of at most 64 KiB";
pub const TAG_MESSAGE_TOO_LONG: &str = "Keep the tag message to at most 64 KiB";
pub const STASH_MESSAGE_TOO_LONG: &str = "Keep the stash message to at most 64 KiB";
pub const INVALID_ID: &str = "Provide a commit id of 4 to 64 hexadecimal characters";
pub const INVALID_BRANCH: &str = "That is not a valid branch name";
pub const INVALID_TAG: &str = "That is not a valid tag name";
pub const NOTHING_STAGED: &str =
    "Nothing staged to commit; stage changes first, or amend the last commit";
pub const NOTHING_TRACKED: &str = "No tracked file has changes to commit";
pub const UNRESOLVED: &str = "Resolve every conflict and stage the result before committing";
pub const NOTHING_TO_AMEND: &str = "There is no commit to amend yet";
pub const NOTHING_TO_UNDO: &str = "There is no commit to undo yet";
pub const ROOT_COMMIT: &str = "The first commit has no parent to go back to";
pub const DETACHED: &str = "HEAD is detached; switch to a branch first";
pub const NO_REMOTE: &str = "This repository has no remote; add one first";
pub const NO_SUCH_REMOTE: &str = "No remote is named";
pub const CHOOSE_REMOTE: &str = "Choose a remote among";
pub const NO_SUCH_BRANCH: &str = "No branch or remote branch is named";
pub const BRANCH_EXISTS: &str = "A branch already has the name";
pub const TAG_EXISTS: &str = "A tag already has the name";
pub const NO_SUCH_TAG: &str = "No tag is named";
pub const CURRENT_BRANCH: &str =
    "The checked-out branch cannot be deleted; switch to another branch first";
pub const UNMERGED: &str = "is not fully merged; force the delete to drop its unmerged commits";
pub const NO_SUCH_STASH: &str = "The stash has no entry at index";
pub const STASH_CHANGED: &str = "The stash changed since it was listed; reload it and try again";
pub const STASH_EXCLUSIVE: &str =
    "Stash either the staged changes or everything including untracked files, not both";
pub const DEEPEN_EXCLUSIVE: &str = "Fetch either some more history or all of it, not both";
pub const FETCH_ALL_EXCLUSIVE: &str =
    "Fetch either every remote or one remote or refspec, not both";
pub const NOT_SHALLOW: &str = "The history is complete; there is no older history to fetch";
pub const INVALID_REFSPEC: &str = "That refspec cannot be fetched";
pub const UNCOMMITTED_BEFORE: &str = "Commit or stash your changes before you check out";
pub const UNCOMMITTED_AFTER: &str = "here";
pub const INVALID_REMOTE: &str = "That is not a valid remote name";
pub const UNMIRRORED: &str = "mirrors no branch of its remote, so it cannot be deleted there";
pub const INVALID_URL: &str = "That repository address cannot be used";
pub const REMOTE_TAKEN: &str = "points to another repository already";
pub const NOTHING_TO_PUSH: &str = "The repository has no commit yet, so nothing was pushed";
pub const STALE_HEAD: &str = "HEAD moved since this merge was prepared; refresh and try again";
pub const IN_PROGRESS: &str = "in progress; finish or abort it first";
pub const NOTHING_IN_PROGRESS: &str = "No merge, cherry-pick, revert or rebase is in progress";
pub const OTHER_IN_PROGRESS: &str = "is in progress instead; refresh and try again";
pub const FULL_HEAD_REQUIRED: &str = "Name the commit HEAD was at by its full id";
pub const INVALID_MERGE_NAME: &str =
    "Name what is merged without control characters, and in at most";
pub const MERGE_CONFLICTS: &str =
    "The merge stopped on conflicts; resolve them in Merge Changes, then commit";

#[derive(Debug, Error)]
pub enum OpsError {
    #[error("{MESSAGE_REQUIRED}")]
    MessageRequired,
    #[error("{TAG_MESSAGE_TOO_LONG}")]
    TagMessageTooLong,
    #[error("{STASH_MESSAGE_TOO_LONG}")]
    StashMessageTooLong,
    #[error("{INVALID_ID}")]
    InvalidId,
    #[error("{INVALID_BRANCH}")]
    InvalidBranch,
    #[error("{INVALID_TAG}")]
    InvalidTag,
    #[error("{STASH_EXCLUSIVE}")]
    StashExclusive,
    #[error("{DEEPEN_EXCLUSIVE}")]
    DeepenExclusive,
    #[error("{FETCH_ALL_EXCLUSIVE}")]
    FetchAllExclusive,
    #[error("{NOT_SHALLOW}")]
    NotShallow,
    #[error("{NO_SUCH_REMOTE} {0}")]
    NoSuchRemote(String),
    #[error("{NO_SUCH_BRANCH} {0}")]
    NoSuchBranch(String),
    #[error("{NO_SUCH_STASH} {0}")]
    NoSuchStash(usize),
    #[error("{NO_SUCH_TAG} {0}")]
    NoSuchTag(String),
    #[error("{CURRENT_BRANCH}")]
    CurrentBranch,
    #[error("{0} {UNMERGED}")]
    Unmerged(String),
    #[error("{UNRESOLVED}")]
    Unresolved,
    #[error("{NOTHING_TO_AMEND}")]
    NothingToAmend,
    #[error("{NOTHING_STAGED}")]
    NothingStaged,
    #[error("{NOTHING_TRACKED}")]
    NothingTracked,
    #[error("{NOTHING_TO_UNDO}")]
    NothingToUndo,
    #[error("{ROOT_COMMIT}")]
    RootCommit,
    #[error("{DETACHED}")]
    Detached,
    #[error("{NO_REMOTE}")]
    NoRemote,
    #[error("{CHOOSE_REMOTE} {}", .0.join(", "))]
    ChooseRemote(Vec<String>),
    #[error("{BRANCH_EXISTS} {0}")]
    BranchExists(String),
    #[error("{TAG_EXISTS} {0}")]
    TagExists(String),
    #[error("{STASH_CHANGED}")]
    StashChanged,
    #[error("{INVALID_REFSPEC}")]
    InvalidRefspec,
    /// Tracked files have changes that a check-out of what the subject names
    /// would carry along or refuse.
    #[error("{UNCOMMITTED_BEFORE} {0} {UNCOMMITTED_AFTER}")]
    Uncommitted(String),
    #[error("{INVALID_REMOTE}")]
    InvalidRemote,
    #[error("{0} {UNMIRRORED}")]
    Unmirrored(String),
    #[error("{INVALID_URL}")]
    InvalidUrl,
    #[error("The remote \"{0}\" {REMOTE_TAKEN}")]
    RemoteTaken(String),
    #[error("{STALE_HEAD}")]
    StaleHead,
    #[error("A {} is {IN_PROGRESS}", .0.command())]
    InProgress(Operation),
    #[error("{NOTHING_IN_PROGRESS}")]
    NothingInProgress,
    #[error("A {} {OTHER_IN_PROGRESS}", .0.command())]
    OtherInProgress(Operation),
    #[error("{FULL_HEAD_REQUIRED}")]
    PartialHead,
    #[error("{INVALID_MERGE_NAME} {MAX_MERGE_NAME} bytes")]
    InvalidMergeName,
    /// The merge stopped with conflicted paths left in the index.
    #[error("{MERGE_CONFLICTS}")]
    MergeConflicts,
    /// The runner could not run git to the end.
    #[error("{0}")]
    Run(String),
    /// Git ran and failed. `stderr` is the end of what it wrote there, which is
    /// where it says why.
    #[error("{status}\n{stdout}\n{stderr}")]
    Failed {
        status: ExitStatus,
        stdout: String,
        stderr: String,
    },
    #[error(transparent)]
    Scm(#[from] ScmError),
}

/// What kind of refusal an [`OpsError`] is, for a caller that answers each
/// kind its own way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The request itself is malformed.
    Invalid,
    /// It names a remote, branch or stash entry that does not exist.
    Missing,
    /// The repository is not in a state the operation can run in.
    Conflict,
    /// Git or the repository failed.
    Failed,
}

impl OpsError {
    pub fn refusal(&self) -> Refusal {
        match self {
            Self::MessageRequired
            | Self::TagMessageTooLong
            | Self::StashMessageTooLong
            | Self::InvalidId
            | Self::InvalidBranch
            | Self::InvalidTag
            | Self::StashExclusive
            | Self::DeepenExclusive
            | Self::FetchAllExclusive
            | Self::InvalidRefspec
            | Self::InvalidRemote
            | Self::Unmirrored(_)
            | Self::InvalidUrl
            | Self::InvalidMergeName
            | Self::PartialHead => Refusal::Invalid,
            Self::NoSuchRemote(_)
            | Self::NoSuchBranch(_)
            | Self::NoSuchStash(_)
            | Self::NoSuchTag(_)
            | Self::Scm(ScmError::UnknownRef(_) | ScmError::UnknownCommit(_)) => Refusal::Missing,
            Self::Unresolved
            | Self::NothingToAmend
            | Self::NothingStaged
            | Self::NothingTracked
            | Self::NothingToUndo
            | Self::RootCommit
            | Self::Detached
            | Self::NoRemote
            | Self::ChooseRemote(_)
            | Self::BranchExists(_)
            | Self::TagExists(_)
            | Self::CurrentBranch
            | Self::Unmerged(_)
            | Self::NotShallow
            | Self::StashChanged
            | Self::Uncommitted(_)
            | Self::RemoteTaken(_)
            | Self::StaleHead
            | Self::InProgress(_)
            | Self::NothingInProgress
            | Self::OtherInProgress(_)
            | Self::MergeConflicts => Refusal::Conflict,
            Self::Run(_) | Self::Failed { .. } | Self::Scm(_) => Refusal::Failed,
        }
    }
}

/// What a [`Runner`] kept of one git command.
pub struct Ran {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// The end of standard error, kept even past where `stderr` stopped.
    pub stderr_tail: Vec<u8>,
    /// Whether any output was dropped.
    pub truncated: bool,
}

/// Runs a git command these operations prepared: stdin closed, stopped at
/// `timeout`, its output bounded.
pub trait Runner {
    fn run(&self, command: Command, timeout: Duration) -> Result<Ran, String>;
}

/// What a git command wrote, as text.
#[derive(Debug, Serialize)]
pub struct GitOutput {
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
}

#[derive(Serialize)]
pub struct Undone {
    #[serde(flatten)]
    pub output: GitOutput,
    /// The commit taken back, whose message a new commit can start from.
    pub commit: Commit,
    /// Whether the upstream already had the commit, so undoing it rewrites
    /// published history.
    pub pushed: bool,
}

#[derive(Deserialize)]
pub struct CommitRequest {
    pub message: String,
    /// Replaces the last commit. An empty message keeps its message.
    #[serde(default)]
    pub amend: bool,
    /// Stages every tracked file's changes first, as `git commit -a` does.
    /// Untracked files stay out.
    #[serde(default)]
    pub all: bool,
}

#[derive(Default, Deserialize)]
pub struct FetchRequest {
    pub remote: Option<String>,
    /// Fetches this many more commits behind a shallow clone's edge.
    pub deepen: Option<NonZeroU32>,
    /// Fetches all the history a shallow clone is missing.
    #[serde(default)]
    pub unshallow: bool,
    /// Fetches only this: a change request's head or a branch, into a local
    /// or remote-tracking branch, never forced.
    #[serde(default)]
    pub refspec: Option<String>,
    /// Fetches every remote, which no `remote` or `refspec` can narrow.
    #[serde(default)]
    pub all: bool,
}

#[derive(Deserialize)]
pub struct PushRequest {
    pub remote: Option<String>,
    /// Pushes the branch to its own name on the remote and tracks it, which
    /// is how a branch with no upstream, or whose upstream is gone, is
    /// published.
    #[serde(default)]
    pub set_upstream: bool,
    #[serde(default)]
    pub force: bool,
}

/// Where to publish a repository with no remote there yet: the addresses of
/// one a code host just made, and the name of the remote to give it.
#[derive(Deserialize)]
pub struct PublishRequest {
    pub https_url: String,
    pub ssh_url: Option<String>,
    pub remote: String,
}

#[derive(Debug, Serialize)]
pub struct Published {
    pub remote: String,
    /// Whether the branch reached the remote. When it did not, `output` says
    /// why, and the remote stays added.
    pub pushed: bool,
    pub output: String,
}

#[derive(Deserialize)]
pub struct PullRequest {
    pub remote: Option<String>,
    #[serde(default)]
    pub rebase: bool,
}

#[derive(Deserialize)]
pub struct SwitchRequest {
    pub branch: String,
    /// What the switch checks out, such as `pull request #12`, when it must
    /// refuse while tracked files have uncommitted changes.
    #[serde(default)]
    pub refuse_dirty: Option<String>,
    /// For a remote branch whose local branch exists, first moves that local
    /// branch up to it, which git refuses unless it only moves forward.
    #[serde(default)]
    pub fast_forward: bool,
}

#[derive(Deserialize)]
pub struct BranchRequest {
    pub name: String,
    /// A branch, remote branch or tag by short name, or a commit id.
    pub from: Option<String>,
}

#[derive(Deserialize)]
pub struct DeleteBranchRequest {
    pub name: String,
    /// Deletes it even when its commits are in no upstream or `HEAD`.
    #[serde(default)]
    pub force: bool,
}

#[derive(Deserialize)]
pub struct DeleteTagRequest {
    pub name: String,
}

#[derive(Deserialize)]
pub struct DeleteRemoteBranchRequest {
    /// The remote branch by short name, such as `origin/topic`.
    pub name: String,
}

#[derive(Deserialize)]
pub struct RevisionRequest {
    pub id: String,
}

#[derive(Deserialize)]
pub struct TagRequest {
    pub name: String,
    pub id: String,
    pub message: Option<String>,
}

#[derive(Deserialize)]
pub struct StashRequest {
    pub message: Option<String>,
    #[serde(default)]
    pub staged_only: bool,
    #[serde(default)]
    pub include_untracked: bool,
}

#[derive(Deserialize)]
pub struct StashEntryRequest {
    pub index: usize,
    /// The stash commit the entry was listed with. When it no longer sits at
    /// `index`, the stash changed since and nothing is done.
    pub id: Option<String>,
}

/// How a merge records what it brings in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeStrategy {
    /// Fast-forwards when it can, else makes a merge commit.
    #[default]
    Merge,
    NoFastForward,
    FastForwardOnly,
    /// Stages the changes as one and commits nothing.
    Squash,
}

impl MergeStrategy {
    const fn flag(self) -> Option<&'static str> {
        match self {
            Self::Merge => None,
            Self::NoFastForward => Some("--no-ff"),
            Self::FastForwardOnly => Some("--ff-only"),
            Self::Squash => Some("--squash"),
        }
    }
}

#[derive(Deserialize)]
pub struct MergeRequest {
    /// The commit to merge into the checked-out branch.
    pub revision: String,
    /// What the commit goes by, such as a branch name, for the merge message.
    pub name: Option<String>,
    /// The branch checked out, and the full id of the commit `HEAD` was at,
    /// when the merge was asked for. When either moved since, nothing is done.
    pub expected_branch: String,
    pub expected_head: String,
    #[serde(default)]
    pub strategy: MergeStrategy,
}

#[derive(Deserialize)]
pub struct AbortRequest {
    /// The operation the abort was asked for. When another is under way,
    /// nothing is done.
    pub expected: Operation,
}

#[derive(Clone, Copy)]
pub enum StashAction {
    Apply,
    Pop,
    Drop,
}

impl StashAction {
    const fn verb(self) -> &'static str {
        match self {
            Self::Apply => "apply",
            Self::Pop => "pop",
            Self::Drop => "drop",
        }
    }
}

/// Refuses anything but a commit id, so no option or revision expression
/// reaches git.
pub fn checked_id(id: &str) -> Result<(), OpsError> {
    if (MIN_ID..=MAX_ID).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(OpsError::InvalidId)
    }
}

fn checked_message(
    message: Option<String>,
    too_long: OpsError,
) -> Result<Option<String>, OpsError> {
    match message {
        Some(message) if message.len() > MAX_MESSAGE => Err(too_long),
        Some(message) if message.trim().is_empty() => Ok(None),
        message => Ok(message),
    }
}

fn args(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_owned()).collect()
}

/// Has the git `command` runs start ssh that fails rather than asks for a
/// password or a passphrase, or to trust a host key, unless the user chose
/// the ssh git starts: in the environment, in `repo`'s config, or else in
/// their own. Config that cannot be read counts as no choice.
pub fn batch_ssh(command: &mut Command, repo: Option<&Repo>) {
    let in_environment = SSH_COMMAND_VARS
        .iter()
        .any(|var| env::var_os(var).is_some_and(|value| !value.is_empty()));
    let configured = match repo {
        Some(repo) => repo.configured(SSH_COMMAND_KEY).unwrap_or(false),
        None => configured_globally(SSH_COMMAND_KEY),
    };
    if !in_environment && !configured {
        command.env(SSH_COMMAND_VAR, BATCH_SSH);
    }
}

/// Runs git with `args` in the repository's worktree, never prompting and
/// never reaching another repository through the environment.
fn git(repo: &Repo, runner: &dyn Runner, args: &[String]) -> Result<GitOutput, OpsError> {
    let mut command = Command::new("git");
    command
        .current_dir(repo.workdir())
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0");
    for key in FOREIGN_REPOSITORY {
        command.env_remove(key);
    }
    let ran = runner.run(command, GIT_TIMEOUT).map_err(OpsError::Run)?;
    let output = GitOutput {
        stdout: String::from_utf8_lossy(&ran.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&ran.stderr).into_owned(),
        truncated: ran.truncated,
    };
    debug!(
        root = %repo.workdir().display(),
        subcommand = args.first().map(String::as_str).unwrap_or_default(),
        status = %ran.status,
        truncated = output.truncated,
        "git ran"
    );
    if !ran.status.success() {
        return Err(OpsError::Failed {
            status: ran.status,
            stdout: output.stdout,
            stderr: String::from_utf8_lossy(&ran.stderr_tail).into_owned(),
        });
    }
    Ok(output)
}

fn current_branch(repo: &Repo) -> Result<String, OpsError> {
    repo.current_branch()?.ok_or(OpsError::Detached)
}

/// The remote `asked` names, or else the only one, or else `origin`.
fn remote_for(repo: &Repo, asked: Option<&str>) -> Result<String, OpsError> {
    let remotes = repo.remote_names()?;
    if let Some(asked) = asked {
        return remotes
            .into_iter()
            .find(|remote| remote == asked)
            .ok_or_else(|| OpsError::NoSuchRemote(asked.to_owned()));
    }
    match remotes.as_slice() {
        [] => Err(OpsError::NoRemote),
        [only] => Ok(only.clone()),
        _ if remotes.iter().any(|remote| remote == DEFAULT_REMOTE) => Ok(DEFAULT_REMOTE.to_owned()),
        _ => Err(OpsError::ChooseRemote(remotes)),
    }
}

/// Commits what is staged, with every tracked change too when the request
/// asks for all, or amends the last commit. A merge commits with nothing
/// staged, but never over an unresolved conflict.
pub fn commit(
    repo: &Repo,
    runner: &dyn Runner,
    request: CommitRequest,
) -> Result<GitOutput, OpsError> {
    let keeps_message = request.amend && request.message.is_empty();
    if request.message.len() > MAX_MESSAGE || (!keeps_message && request.message.trim().is_empty())
    {
        return Err(OpsError::MessageRequired);
    }
    let pending = pending(repo)?;
    if pending.conflicted {
        return Err(OpsError::Unresolved);
    }
    if request.amend {
        if repo.head_id()?.is_none() {
            return Err(OpsError::NothingToAmend);
        }
    } else if !(pending.staged || (request.all && pending.tracked)) && !repo.merging()? {
        return Err(if request.all {
            OpsError::NothingTracked
        } else {
            OpsError::NothingStaged
        });
    }
    let mut command = args(&["commit"]);
    if request.all {
        command.push("-a".to_owned());
    }
    if request.amend {
        command.push("--amend".to_owned());
    }
    if keeps_message {
        command.push("--no-edit".to_owned());
    } else {
        command.extend(["-m".to_owned(), request.message]);
    }
    git(repo, runner, &command)
}

/// Takes the last commit back, keeping its changes staged.
pub fn undo_commit(repo: &Repo, runner: &dyn Runner) -> Result<Undone, OpsError> {
    if repo.head_id()?.is_none() {
        return Err(OpsError::NothingToUndo);
    }
    let commit = Engine::current()
        .commit(&Checked::worktree(repo)?, HEAD, &|| false)?
        .commit;
    if commit.parents.is_empty() {
        return Err(OpsError::RootCommit);
    }
    let pushed =
        upstream(repo)?.is_some_and(|upstream| upstream.tip.is_some() && upstream.ahead == 0);
    let output = git(repo, runner, &args(&["reset", "--soft", "HEAD~1"]))?;
    Ok(Undone {
        output,
        commit,
        pushed,
    })
}

pub fn fetch(
    repo: &Repo,
    runner: &dyn Runner,
    request: FetchRequest,
) -> Result<GitOutput, OpsError> {
    if request.all && (request.remote.is_some() || request.refspec.is_some()) {
        return Err(OpsError::FetchAllExclusive);
    }
    let fetched = match &request.refspec {
        Some(refspec) => {
            let remote = remote_for(repo, request.remote.as_deref());
            if !fetchable(refspec, remote.as_deref().ok()) {
                return Err(OpsError::InvalidRefspec);
            }
            Some([remote?, refspec.clone()])
        }
        None => None,
    };
    let mut command = args(&["fetch"]);
    if fetched.is_none() {
        command.push("--prune".to_owned());
    }
    if request.all {
        command.push("--all".to_owned());
    }
    match (request.deepen, request.unshallow) {
        (Some(_), true) => return Err(OpsError::DeepenExclusive),
        (None, false) => {}
        _ if !repo.shallow()? => return Err(OpsError::NotShallow),
        (Some(depth), false) => command.push(format!("--deepen={depth}")),
        (None, true) => command.push("--unshallow".to_owned()),
    }
    match (fetched, request.remote) {
        (Some(fetched), _) => command.extend(fetched),
        (None, Some(remote)) => command.push(remote_for(repo, Some(&remote))?),
        (None, None) => {}
    }
    git(repo, runner, &command)
}

/// Whether `refspec`, fetched from `remote`, is one a check-out needs and
/// nothing more, unforced and with nothing git could read as an option, a
/// pattern or a range: a change request's head into a `pr/` branch, or a
/// branch into its own remote-tracking branch of `remote`.
fn fetchable(refspec: &str, remote: Option<&str>) -> bool {
    let Some((source, destination)) = refspec.split_once(REFSPEC_SEPARATOR) else {
        return false;
    };
    let change_request = CHANGE_REQUEST_HEADS.iter().any(|(prefix, suffix)| {
        source
            .strip_prefix(prefix)
            .and_then(|rest| rest.strip_suffix(suffix))
            .is_some_and(|number| {
                (1..=MAX_CHANGE_REQUEST_DIGITS).contains(&number.len())
                    && number.bytes().all(|byte| byte.is_ascii_digit())
            })
    });
    if change_request {
        return destination.strip_prefix(BRANCH_REFS).is_some_and(|branch| {
            branch.starts_with(CHANGE_REQUEST_BRANCHES) && valid_branch_name(branch)
        });
    }
    let Some(branch) = source.strip_prefix(BRANCH_REFS) else {
        return false;
    };
    remote.is_some_and(|remote| {
        valid_branch_name(branch) && destination == format!("{REMOTE_REFS}{remote}/{branch}")
    })
}

pub fn push(repo: &Repo, runner: &dyn Runner, request: PushRequest) -> Result<GitOutput, OpsError> {
    let branch = current_branch(repo)?;
    let mut command = args(&["push"]);
    if request.force {
        command.push("--force-with-lease".to_owned());
    }
    if request.set_upstream || request.remote.is_some() {
        let remote = remote_for(repo, request.remote.as_deref())?;
        if request.set_upstream {
            command.push("--set-upstream".to_owned());
        }
        command.extend([remote, branch]);
    }
    git(repo, runner, &command)
}

/// Adds the remote `request` names, unless it already points at one of the
/// addresses, and pushes the checked-out branch there, tracking it. SSH goes
/// first when `prefer_ssh` and the request has an SSH address, then HTTPS,
/// the remote moved to each in turn. A push git refuses is no error: the
/// remote stays, and the reply says what git said.
pub fn publish(
    repo: &Repo,
    runner: &dyn Runner,
    request: PublishRequest,
    prefer_ssh: bool,
) -> Result<Published, OpsError> {
    if !valid_remote_name(&request.remote) {
        return Err(OpsError::InvalidRemote);
    }
    if !is_https_url(&request.https_url)
        || request
            .ssh_url
            .as_deref()
            .is_some_and(|url| !is_ssh_url(url))
    {
        return Err(OpsError::InvalidUrl);
    }
    let branch = current_branch(repo)?;
    let urls: Vec<String> = match request.ssh_url {
        Some(ssh) if prefer_ssh => vec![ssh, request.https_url],
        _ => vec![request.https_url],
    };
    let mut pointed = repo.remote_url(&request.remote)?;
    if pointed.as_ref().is_some_and(|url| !urls.contains(url)) {
        return Err(OpsError::RemoteTaken(request.remote));
    }
    let empty = repo.head_id()?.is_none();
    let mut failures = Vec::new();
    for url in urls {
        let verb = match &pointed {
            Some(current) if *current == url => None,
            Some(_) => Some("set-url"),
            None => Some("add"),
        };
        if let Some(verb) = verb {
            git(
                repo,
                runner,
                &args(&["remote", verb, &request.remote, &url]),
            )?;
            pointed = Some(url.clone());
        }
        if empty {
            return Ok(Published {
                remote: request.remote,
                pushed: false,
                output: NOTHING_TO_PUSH.to_owned(),
            });
        }
        let push = args(&["push", "--set-upstream", &request.remote, &branch]);
        match git(repo, runner, &push) {
            Ok(output) => {
                return Ok(Published {
                    remote: request.remote,
                    pushed: true,
                    output: format!("{}{}", output.stdout, output.stderr)
                        .trim()
                        .to_owned(),
                });
            }
            Err(OpsError::Failed { stderr: said, .. } | OpsError::Run(said)) => {
                failures.push(format!("{url}: {}", said.trim()));
            }
            Err(error) => return Err(error),
        }
    }
    Ok(Published {
        remote: request.remote,
        pushed: false,
        output: failures.join("\n\n"),
    })
}

/// Whether `name` can name a new remote without git reading it as an option.
fn valid_remote_name(name: &str) -> bool {
    (1..=MAX_REMOTE_NAME).contains(&name.len())
        && !name.starts_with(['-', '.'])
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || REMOTE_NAME_PUNCTUATION.contains(&byte))
        && valid_branch_name(name)
}

/// Whether `url` is an HTTPS address of a repository git can be handed.
pub fn is_https_url(url: &str) -> bool {
    plain_url(url) && parsed_scheme(url) == Some(Scheme::Https)
}

/// Whether `url` is an SSH address of a repository, `ssh://` or `user@host:path`.
pub fn is_ssh_url(url: &str) -> bool {
    plain_url(url) && parsed_scheme(url) == Some(Scheme::Ssh)
}

fn plain_url(url: &str) -> bool {
    url.len() <= MAX_URL
        && !url.starts_with('-')
        && !url
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
}

fn parsed_scheme(url: &str) -> Option<Scheme> {
    gix::url::parse(url.as_bytes().as_bstr())
        .ok()
        .map(|parsed| parsed.scheme)
}

/// Pulls into the checked-out branch, fast-forward only unless it rebases.
/// A branch with no upstream pulls its own name from the remote.
pub fn pull(repo: &Repo, runner: &dyn Runner, request: PullRequest) -> Result<GitOutput, OpsError> {
    let branch = current_branch(repo)?;
    let mut command = args(&[
        "pull",
        if request.rebase {
            "--rebase"
        } else {
            "--ff-only"
        },
    ]);
    if request.remote.is_some() || upstream(repo)?.is_none() {
        command.extend([remote_for(repo, request.remote.as_deref())?, branch]);
    }
    git(repo, runner, &command)
}

/// Switches to a branch. A remote branch switches to the local branch of its
/// name, moved up to it first when the request asks, or to a new one
/// tracking it. Refuses a branch, or a local branch for a remote one, that git
/// would read as an option, such as `-` for the branch checked out before.
pub fn switch(
    repo: &Repo,
    runner: &dyn Runner,
    request: SwitchRequest,
) -> Result<GitOutput, OpsError> {
    if !valid_branch_name(&request.branch) {
        return Err(OpsError::InvalidBranch);
    }
    if let Some(subject) = &request.refuse_dirty
        && pending(repo)?.tracked
    {
        return Err(OpsError::Uncommitted(
            subject
                .chars()
                .filter(|character| !character.is_control())
                .take(MAX_SUBJECT_CHARS)
                .collect(),
        ));
    }
    let tracking = tracking_name(repo, &request.branch)?;
    let names: Vec<String> = iter::once(request.branch.clone())
        .chain(tracking.clone())
        .collect();
    let refs = refs(repo, &names)?;
    if refs.has(RefKind::Branch, &request.branch) {
        return git(repo, runner, &args(&["switch", &request.branch]));
    }
    if !refs.has(RefKind::Remote, &request.branch) {
        return Err(OpsError::NoSuchBranch(request.branch));
    }
    if tracking
        .as_deref()
        .is_some_and(|local| !valid_branch_name(local))
    {
        return Err(OpsError::InvalidBranch);
    }
    let Some(local) = tracking.filter(|local| refs.has(RefKind::Branch, local)) else {
        return git(repo, runner, &args(&["switch", "--track", &request.branch]));
    };
    if !request.fast_forward {
        return git(repo, runner, &args(&["switch", &local]));
    }
    let remote_ref = format!("{REMOTE_REFS}{}", request.branch);
    if refs.current.as_deref() == Some(&local) {
        return git(repo, runner, &args(&["merge", "--ff-only", &remote_ref]));
    }
    let moved = git(
        repo,
        runner,
        &args(&[
            "fetch",
            "--no-write-fetch-head",
            ".",
            &format!("{remote_ref}:{BRANCH_REFS}{local}"),
        ]),
    )?;
    let switched = git(repo, runner, &args(&["switch", &local]))?;
    Ok(GitOutput {
        stdout: moved.stdout + &switched.stdout,
        stderr: moved.stderr + &switched.stderr,
        truncated: moved.truncated || switched.truncated,
    })
}

/// The local branch that `git switch --track` would create for `branch`,
/// when it names a remote branch.
fn tracking_name(repo: &Repo, branch: &str) -> Result<Option<String>, OpsError> {
    let remotes = repo.remote_names()?;
    Ok(
        split_remote_branch(branch, remotes.iter().map(String::as_str))
            .map(|(_, local)| local.to_owned()),
    )
}

/// Creates a branch at `from`, or at `HEAD`, and switches to it. It starts at
/// the commit `from` names and tracks nothing, whatever kind of ref that is.
pub fn branch(
    repo: &Repo,
    runner: &dyn Runner,
    request: BranchRequest,
) -> Result<GitOutput, OpsError> {
    if !valid_branch_name(&request.name) {
        return Err(OpsError::InvalidBranch);
    }
    let names: Vec<String> = iter::once(request.name.clone())
        .chain(request.from.clone())
        .collect();
    let refs = refs(repo, &names)?;
    if refs.has(RefKind::Branch, &request.name) {
        return Err(OpsError::BranchExists(request.name));
    }
    let mut command = args(&["switch", "-c", &request.name]);
    if let Some(from) = request.from {
        command.push(start_point(repo, &refs, from)?);
    }
    git(repo, runner, &command)
}

/// The commit a branch, remote branch or tag named `from` points at, or the
/// commit `from` is the id of.
fn start_point(repo: &Repo, refs: &NamedRefs, from: String) -> Result<String, OpsError> {
    if let Some(commit) = refs.commit(&from) {
        return Ok(commit.to_owned());
    }
    if checked_id(&from).is_err() {
        return Err(ScmError::UnknownRef(from).into());
    }
    Ok(commit_id(repo, &from)?)
}

/// Deletes a local branch other than the checked-out one, refusing one whose
/// commits would be lost unless the request forces it.
pub fn delete_branch(
    repo: &Repo,
    runner: &dyn Runner,
    request: DeleteBranchRequest,
) -> Result<GitOutput, OpsError> {
    if !valid_branch_name(&request.name) {
        return Err(OpsError::InvalidBranch);
    }
    let refs = refs(repo, slice::from_ref(&request.name))?;
    if !refs.has(RefKind::Branch, &request.name) {
        return Err(OpsError::NoSuchBranch(request.name));
    }
    if refs.current.as_deref() == Some(&request.name) {
        return Err(OpsError::CurrentBranch);
    }
    if !request.force
        && !Engine::current().merged(&Checked::worktree(repo)?, &request.name, &|| false)?
    {
        return Err(OpsError::Unmerged(request.name));
    }
    let flag = if request.force { "-D" } else { "-d" };
    git(repo, runner, &args(&["branch", flag, &request.name]))
}

/// Deletes a branch on its remote, and with it the remote-tracking branch.
pub fn delete_remote_branch(
    repo: &Repo,
    runner: &dyn Runner,
    request: DeleteRemoteBranchRequest,
) -> Result<GitOutput, OpsError> {
    if !refs(repo, slice::from_ref(&request.name))?.has(RefKind::Remote, &request.name) {
        return Err(OpsError::NoSuchBranch(request.name));
    }
    let remotes = repo.remote_names()?;
    let Some((remote, _)) = split_remote_branch(&request.name, remotes.iter().map(String::as_str))
    else {
        return Err(OpsError::NoSuchRemote(request.name));
    };
    if !valid_remote_name(remote) {
        return Err(OpsError::InvalidRemote);
    }
    let Some(branch) = repo.mirrored_branch(remote, &request.name)? else {
        return Err(OpsError::Unmirrored(request.name));
    };
    if !valid_branch_name(&branch) {
        return Err(OpsError::InvalidBranch);
    }
    git(
        repo,
        runner,
        &args(&[
            "push",
            "--delete",
            "--",
            remote,
            &format!("{BRANCH_REFS}{branch}"),
        ]),
    )
}

pub fn delete_tag(
    repo: &Repo,
    runner: &dyn Runner,
    request: DeleteTagRequest,
) -> Result<GitOutput, OpsError> {
    if !valid_tag_name(&request.name) {
        return Err(OpsError::InvalidTag);
    }
    if !refs(repo, slice::from_ref(&request.name))?.has(RefKind::Tag, &request.name) {
        return Err(OpsError::NoSuchTag(request.name));
    }
    git(repo, runner, &args(&["tag", "-d", &request.name]))
}

pub fn checkout_detached(
    repo: &Repo,
    runner: &dyn Runner,
    request: RevisionRequest,
) -> Result<GitOutput, OpsError> {
    checked_id(&request.id)?;
    let id = commit_id(repo, &request.id)?;
    git(repo, runner, &args(&["switch", "--detach", &id]))
}

/// Tags a commit, annotated when the request has a message.
pub fn tag(repo: &Repo, runner: &dyn Runner, request: TagRequest) -> Result<GitOutput, OpsError> {
    if !valid_tag_name(&request.name) {
        return Err(OpsError::InvalidTag);
    }
    checked_id(&request.id)?;
    let message = checked_message(request.message, OpsError::TagMessageTooLong)?;
    if refs(repo, slice::from_ref(&request.name))?.has(RefKind::Tag, &request.name) {
        return Err(OpsError::TagExists(request.name));
    }
    let target = commit_id(repo, &request.id)?;
    let mut command = args(&["tag"]);
    if let Some(message) = message {
        command.extend(["-m".to_owned(), message]);
    }
    command.extend([request.name, target]);
    git(repo, runner, &command)
}

pub fn cherry_pick(
    repo: &Repo,
    runner: &dyn Runner,
    request: RevisionRequest,
) -> Result<GitOutput, OpsError> {
    checked_id(&request.id)?;
    let id = commit_id(repo, &request.id)?;
    git(repo, runner, &args(&["cherry-pick", &id]))
}

/// Merges a commit into the checked-out branch, unless `HEAD` moved since
/// the request was made or another operation is under way. A merge that
/// stops on conflicts leaves them in the index to resolve.
pub fn merge(
    repo: &Repo,
    runner: &dyn Runner,
    request: MergeRequest,
) -> Result<GitOutput, OpsError> {
    checked_id(&request.revision)?;
    checked_id(&request.expected_head)?;
    let name = merge_name(request.name)?;
    if let Some(operation) = repo.operation()? {
        return Err(OpsError::InProgress(operation));
    }
    let current = current_branch(repo)?;
    let head = repo.head_id()?;
    if head
        .as_ref()
        .is_some_and(|head| head.len() != request.expected_head.len())
    {
        return Err(OpsError::PartialHead);
    }
    if current != request.expected_branch
        || head != Some(request.expected_head.to_ascii_lowercase())
    {
        return Err(OpsError::StaleHead);
    }
    let revision = commit_id(repo, &request.revision)?;
    let merged = name.unwrap_or_else(|| revision[..ID_LENGTH].to_owned());
    let mut command = args(&["merge", "--no-edit"]);
    command.extend(request.strategy.flag().map(str::to_owned));
    command.extend([
        "-m".to_owned(),
        format!("Merge {merged} into {current}"),
        "--".to_owned(),
        revision,
    ]);
    match git(repo, runner, &command) {
        Err(OpsError::Failed { status, .. })
            if status.code() == Some(MERGE_STOPPED) && conflicted(repo)? =>
        {
            Err(OpsError::MergeConflicts)
        }
        result => result,
    }
}

fn merge_name(name: Option<String>) -> Result<Option<String>, OpsError> {
    match name {
        Some(name) if name.len() > MAX_MERGE_NAME || name.chars().any(char::is_control) => {
            Err(OpsError::InvalidMergeName)
        }
        Some(name) if name.trim().is_empty() => Ok(None),
        name => Ok(name),
    }
}

fn conflicted(repo: &Repo) -> Result<bool, OpsError> {
    Ok(pending(repo)?.conflicted)
}

/// What the whole status of `repo` holds, read in the git engine.
fn pending(repo: &Repo) -> Result<Pending, ScmError> {
    Engine::current().pending(&Checked::worktree(repo)?, &|| false)
}

/// The branches, remote branches and tags of `repo` named one of `names`, read in the git
/// engine.
fn refs(repo: &Repo, names: &[String]) -> Result<NamedRefs, ScmError> {
    Engine::current().refs_named(
        &Checked::worktree(repo)?,
        names,
        repo.object_hash()?,
        &|| false,
    )
}

/// The branch the checked-out branch of `repo` tracks, read in the git engine.
pub fn upstream(repo: &Repo) -> Result<Option<Upstream>, ScmError> {
    Engine::current().upstream(&Checked::worktree(repo)?, &|| false)
}

/// The full id of the commit `id` names, read in the git engine.
fn commit_id(repo: &Repo, id: &str) -> Result<String, ScmError> {
    let [resolved] = Engine::current().resolve(&Checked::worktree(repo)?, [id], &|| false)?;
    Ok(resolved.id)
}

/// Aborts the merge, cherry-pick, revert or rebase under way, which puts
/// back the branch and files it started from, unless another one than the
/// request expects is under way.
pub fn abort(
    repo: &Repo,
    runner: &dyn Runner,
    request: AbortRequest,
) -> Result<GitOutput, OpsError> {
    let operation = repo.operation()?.ok_or(OpsError::NothingInProgress)?;
    if operation != request.expected {
        return Err(OpsError::OtherInProgress(operation));
    }
    git(repo, runner, &args(&[operation.command(), "--abort"]))
}

pub fn stash(
    repo: &Repo,
    runner: &dyn Runner,
    request: StashRequest,
) -> Result<GitOutput, OpsError> {
    if request.staged_only && request.include_untracked {
        return Err(OpsError::StashExclusive);
    }
    let message = checked_message(request.message, OpsError::StashMessageTooLong)?;
    let mut command = args(&["stash", "push"]);
    if request.staged_only {
        command.push("--staged".to_owned());
    }
    if request.include_untracked {
        command.push("--include-untracked".to_owned());
    }
    if let Some(message) = message {
        command.extend(["-m".to_owned(), message]);
    }
    git(repo, runner, &command)
}

/// Applies, pops or drops the stash entry the request names, unless the stash
/// changed since it was listed.
pub fn stash_entry(
    repo: &Repo,
    runner: &dyn Runner,
    request: StashEntryRequest,
    action: StashAction,
) -> Result<GitOutput, OpsError> {
    let stashes = repo.stashes()?;
    let stash = stashes
        .get(request.index)
        .ok_or(OpsError::NoSuchStash(request.index))?;
    if request.id.is_some_and(|id| id != stash.id) {
        return Err(OpsError::StashChanged);
    }
    git(
        repo,
        runner,
        &[
            "stash".to_owned(),
            action.verb().to_owned(),
            format!("stash@{{{}}}", request.index),
        ],
    )
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::ffi::OsString;
    use std::fs;
    use std::path::{Path, PathBuf};

    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::scm::engine::MAX_STATUS_CHANGES;

    const FILE: &str = "tracked.txt";
    const FIRST: &str = "first";
    const SECOND: &str = "second";
    const ORIGIN: &str = "origin";
    const UPSTREAM: &str = "upstream";
    const FORK: &str = "fork";
    const CHOSEN_SSH: &str = "ssh -i chosen_key";
    const REMOTE_URL: &str = "https://example.invalid/repo.git";
    const RAN_GIT: &str = "the operation must not run git";
    const UNTRACKED: &str = "untracked.txt";
    const BRANCH: &str = "topic";
    const TAG: &str = "v1";
    const REMOTE_BRANCH: &str = "origin/topic";
    /// A branch git takes for the branch checked out before.
    const OPTION_BRANCH: &str = "-";
    const REMOTE_OPTION_BRANCH: &str = "origin/-";
    const MAIN: &str = "main";
    const MERGED: &str = "merged";
    const ORIGIN_MAIN: &str = "origin/main";
    const ZEROS: &str = "0000000000000000000000000000000000000000";
    const OTHER_FILE: &str = "other.txt";

    /// Runs git as asked, without bounds, and keeps what it was asked to run.
    #[derive(Default)]
    struct Recording {
        ran: RefCell<Vec<Asked>>,
    }

    struct Asked {
        args: Vec<OsString>,
        envs: Vec<(OsString, Option<OsString>)>,
        directory: Option<PathBuf>,
        timeout: Duration,
    }

    impl Runner for Recording {
        fn run(&self, mut command: Command, timeout: Duration) -> Result<Ran, String> {
            self.ran.borrow_mut().push(Asked {
                args: command.get_args().map(ToOwned::to_owned).collect(),
                envs: command
                    .get_envs()
                    .map(|(key, value)| (key.to_owned(), value.map(ToOwned::to_owned)))
                    .collect(),
                directory: command.get_current_dir().map(Path::to_path_buf),
                timeout,
            });
            let output = command.output().map_err(|error| error.to_string())?;
            Ok(Ran {
                status: output.status,
                stderr_tail: output.stderr.clone(),
                stdout: output.stdout,
                stderr: output.stderr,
                truncated: false,
            })
        }
    }

    fn run_git(root: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .current_dir(root)
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    /// A repository whose one commit added [`FILE`].
    fn repository() -> (TempDir, Repo) {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        run_git(root, &["init", "-q", "-b", "main"]);
        for (key, value) in [
            ("user.name", "Ada"),
            ("user.email", "ada@example.invalid"),
            ("commit.gpgsign", "false"),
        ] {
            run_git(root, &["config", key, value]);
        }
        fs::write(root.join(FILE), FIRST).unwrap();
        run_git(root, &["add", FILE]);
        run_git(root, &["commit", "-q", "-m", FIRST]);
        let repo = Repo::discover(root).unwrap();
        (tmp, repo)
    }

    fn message(text: &str) -> CommitRequest {
        CommitRequest {
            message: text.to_owned(),
            amend: false,
            all: false,
        }
    }

    fn tracked(text: &str) -> CommitRequest {
        CommitRequest {
            all: true,
            ..message(text)
        }
    }

    fn delete(name: &str, force: bool) -> DeleteBranchRequest {
        DeleteBranchRequest {
            name: name.to_owned(),
            force,
        }
    }

    fn merging(revision: &str, expected_head: &str, name: Option<&str>) -> MergeRequest {
        MergeRequest {
            revision: revision.to_owned(),
            name: name.map(str::to_owned),
            expected_branch: MAIN.to_owned(),
            expected_head: expected_head.to_owned(),
            strategy: MergeStrategy::Merge,
        }
    }

    fn aborting(expected: Operation) -> AbortRequest {
        AbortRequest { expected }
    }

    /// Runs git where it is meant to stop, such as on a conflict.
    fn run_git_stopping(root: &Path, args: &[&str]) {
        let output = Command::new("git")
            .current_dir(root)
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .unwrap();
        assert!(!output.status.success(), "git {args:?} went through");
    }

    /// Where `main` went after `topic` left it.
    #[derive(Clone, Copy)]
    enum Main {
        Behind,
        Diverged,
        Conflicting,
    }

    /// A repository whose `topic` changed [`FILE`] after the first commit,
    /// with `main` checked out, and the tip of `topic`.
    fn topic(main: Main) -> (TempDir, Repo, String) {
        let (tmp, repo) = repository();
        let root = tmp.path();
        run_git(root, &["switch", "-qc", BRANCH]);
        fs::write(root.join(FILE), SECOND).unwrap();
        run_git(root, &["commit", "-qam", SECOND]);
        let tip = run_git(root, &["rev-parse", "HEAD"]);
        run_git(root, &["switch", "-q", MAIN]);
        let changed = match main {
            Main::Behind => return (tmp, repo, tip),
            Main::Diverged => OTHER_FILE,
            Main::Conflicting => FILE,
        };
        fs::write(root.join(changed), TAG).unwrap();
        run_git(root, &["add", changed]);
        run_git(root, &["commit", "-qm", TAG]);
        (tmp, repo, tip)
    }

    fn merge_topic(
        repo: &Repo,
        runner: &dyn Runner,
        tip: &str,
        strategy: MergeStrategy,
    ) -> Result<GitOutput, OpsError> {
        let head = run_git(repo.workdir(), &["rev-parse", "HEAD"]);
        let request = MergeRequest {
            strategy,
            ..merging(tip, &head, Some(BRANCH))
        };
        merge(repo, runner, request)
    }

    /// What a merge did to the checked-out branch.
    #[derive(Debug, PartialEq, Eq)]
    enum Merged {
        FastForwarded,
        MergeCommit,
        Staged,
        Refused,
    }

    fn branch_from(from: &str) -> BranchRequest {
        BranchRequest {
            name: BRANCH.to_owned(),
            from: Some(from.to_owned()),
        }
    }

    #[test]
    fn git_runs_in_the_worktree_never_prompts_and_ignores_a_foreign_repository() {
        let (tmp, repo) = repository();
        fs::write(tmp.path().join(FILE), SECOND).unwrap();
        run_git(tmp.path(), &["add", FILE]);
        let runner = Recording::default();

        commit(&repo, &runner, message(SECOND)).unwrap();

        let ran = runner.ran.borrow();
        let [asked] = ran.as_slice() else {
            panic!("one git command, not {}", ran.len())
        };
        assert_eq!(asked.args, ["commit", "-m", SECOND]);
        assert_eq!(asked.directory.as_deref(), Some(repo.workdir()));
        assert_eq!(asked.timeout, GIT_TIMEOUT);
        assert!(
            asked
                .envs
                .contains(&("GIT_TERMINAL_PROMPT".into(), Some("0".into())))
        );
        for key in FOREIGN_REPOSITORY {
            assert!(
                asked.envs.contains(&(key.into(), None)),
                "{key} is not cleared"
            );
        }
        assert_eq!(run_git(tmp.path(), &["log", "-1", "--format=%s"]), SECOND);
    }

    #[test_case(|repo, git| commit(repo, git, message(" \n")), Refusal::Invalid ; "blank_message")]
    #[test_case(|repo, git| commit(repo, git, message(SECOND)), Refusal::Conflict ; "nothing_staged")]
    #[test_case(|repo, git| branch(repo, git, BranchRequest { name: "-D".to_owned(), from: None }), Refusal::Invalid ; "branch_option")]
    #[test_case(|repo, git| branch(repo, git, BranchRequest { name: "main".to_owned(), from: None }), Refusal::Conflict ; "branch_exists")]
    #[test_case(|repo, git| branch(repo, git, branch_from("--orphan")), Refusal::Missing ; "branch_from_option")]
    #[test_case(|repo, git| branch(repo, git, branch_from(&"f".repeat(MAX_ID))), Refusal::Missing ; "branch_from_unknown_id")]
    #[test_case(|repo, git| commit(repo, git, tracked(SECOND)), Refusal::Conflict ; "nothing_tracked")]
    #[test_case(|repo, git| delete_branch(repo, git, delete(MAIN, true)), Refusal::Conflict ; "delete_current_branch")]
    #[test_case(|repo, git| delete_branch(repo, git, delete(BRANCH, true)), Refusal::Missing ; "delete_unknown_branch")]
    #[test_case(|repo, git| delete_tag(repo, git, DeleteTagRequest { name: TAG.to_owned() }), Refusal::Missing ; "delete_unknown_tag")]
    #[test_case(|repo, git| tag(repo, git, TagRequest { name: "v1".to_owned(), id: "HEAD".to_owned(), message: None }), Refusal::Invalid ; "tag_symbolic_id")]
    #[test_case(|repo, git| cherry_pick(repo, git, RevisionRequest { id: "-n".to_owned() }), Refusal::Invalid ; "id_option")]
    #[test_case(|repo, git| switch(repo, git, SwitchRequest { branch: "gone".to_owned(), refuse_dirty: None, fast_forward: false }), Refusal::Missing ; "unknown_branch")]
    #[test_case(|repo, git| delete_remote_branch(repo, git, DeleteRemoteBranchRequest { name: REMOTE_BRANCH.to_owned() }), Refusal::Missing ; "delete_unknown_remote_branch")]
    #[test_case(|repo, git| fetch(repo, git, FetchRequest { all: true, remote: Some(ORIGIN.to_owned()), ..FetchRequest::default() }), Refusal::Invalid ; "fetch_all_and_one")]
    #[test_case(|repo, git| stash(repo, git, StashRequest { message: None, staged_only: true, include_untracked: true }), Refusal::Invalid ; "stash_exclusive")]
    #[test_case(|repo, git| stash_entry(repo, git, StashEntryRequest { index: 0, id: None }, StashAction::Pop), Refusal::Missing ; "no_stash")]
    #[test_case(|repo, git| undo_commit(repo, git).map(|undone| undone.output), Refusal::Conflict ; "root_commit")]
    #[test_case(|repo, git| push(repo, git, PushRequest { remote: None, set_upstream: true, force: false }), Refusal::Conflict ; "no_remote")]
    #[test_case(|repo, git| fetch(repo, git, FetchRequest { deepen: NonZeroU32::new(1), unshallow: true, ..FetchRequest::default() }), Refusal::Invalid ; "deepen_exclusive")]
    #[test_case(|repo, git| fetch(repo, git, FetchRequest { unshallow: true, ..FetchRequest::default() }), Refusal::Conflict ; "unshallow_complete")]
    #[test_case(|repo, git| fetch(repo, git, FetchRequest { deepen: NonZeroU32::new(1), ..FetchRequest::default() }), Refusal::Conflict ; "deepen_complete")]
    #[test_case(|repo, git| merge(repo, git, merging("-n", ZEROS, None)), Refusal::Invalid ; "merge_option")]
    #[test_case(|repo, git| merge(repo, git, merging(ZEROS, "HEAD", None)), Refusal::Invalid ; "merge_symbolic_head")]
    #[test_case(|repo, git| merge(repo, git, merging(ZEROS, ZEROS, Some("a\nb"))), Refusal::Invalid ; "merge_name_control")]
    #[test_case(|repo, git| merge(repo, git, merging(ZEROS, ZEROS, Some(&"a".repeat(MAX_MERGE_NAME + 1)))), Refusal::Invalid ; "merge_name_long")]
    #[test_case(|repo, git| merge(repo, git, merging(ZEROS, ZEROS, None)), Refusal::Conflict ; "merge_stale_head")]
    #[test_case(|repo, git| merge(repo, git, merging(ZEROS, &ZEROS[..MIN_ID], None)), Refusal::Invalid ; "merge_partial_head")]
    #[test_case(|repo, git| abort(repo, git, aborting(Operation::Merge)), Refusal::Conflict ; "abort_nothing_in_progress")]
    fn refusals_never_run_git(
        operation: fn(&Repo, &dyn Runner) -> Result<GitOutput, OpsError>,
        refusal: Refusal,
    ) {
        let (_tmp, repo) = repository();
        let runner = Recording::default();

        let error = operation(&repo, &runner).unwrap_err();

        assert_eq!(error.refusal(), refusal, "{error}");
        assert!(runner.ran.borrow().is_empty(), "{RAN_GIT}");
    }

    /// `git switch -` goes back to the branch checked out before, whatever branch `-` names.
    #[test_case(OPTION_BRANCH ; "a_local_branch")]
    #[test_case(REMOTE_OPTION_BRANCH ; "a_remote_branch_whose_local_branch_reads_as_one")]
    fn a_switch_to_a_branch_git_reads_as_an_option_never_runs_git(branch: &str) {
        let (tmp, repo) = repository();
        let head = run_git(tmp.path(), &["rev-parse", "HEAD"]);
        run_git(tmp.path(), &["remote", "add", ORIGIN, REMOTE_URL]);
        for name in [
            format!("{BRANCH_REFS}{OPTION_BRANCH}"),
            format!("{REMOTE_REFS}{REMOTE_OPTION_BRANCH}"),
        ] {
            run_git(tmp.path(), &["update-ref", &name, &head]);
        }
        let runner = Recording::default();
        let request = SwitchRequest {
            branch: branch.to_owned(),
            refuse_dirty: None,
            fast_forward: false,
        };

        let refused = switch(&repo, &runner, request);

        assert!(
            matches!(refused, Err(OpsError::InvalidBranch)),
            "{refused:?}"
        );
        assert!(runner.ran.borrow().is_empty(), "{RAN_GIT}");
    }

    /// A tag at a blob is a tag of that name, though it names no commit to start a branch at.
    #[test]
    fn a_tag_at_a_blob_is_there_to_delete_but_no_start_point() {
        let (tmp, repo) = repository();
        let blob = run_git(tmp.path(), &["hash-object", "-w", FILE]);
        run_git(tmp.path(), &["tag", TAG, &blob]);
        let runner = Recording::default();
        let tagging = TagRequest {
            name: TAG.to_owned(),
            id: ZEROS.to_owned(),
            message: None,
        };

        let retagged = tag(&repo, &runner, tagging);
        let branched = branch(&repo, &runner, branch_from(TAG));

        assert!(
            matches!(&retagged, Err(OpsError::TagExists(name)) if name == TAG),
            "{retagged:?}"
        );
        assert!(
            matches!(&branched, Err(OpsError::Scm(ScmError::UnknownRef(name))) if name == TAG),
            "{branched:?}"
        );
        assert!(runner.ran.borrow().is_empty(), "{RAN_GIT}");
        let deleting = DeleteTagRequest {
            name: TAG.to_owned(),
        };
        delete_tag(&repo, &runner, deleting).unwrap();
        assert_eq!(run_git(tmp.path(), &["tag", "--list"]), "");
    }

    #[test_case(&[], None, Err(Refusal::Conflict) ; "no_remote")]
    #[test_case(&[FORK], None, Ok(FORK) ; "the_only_one")]
    #[test_case(&[FORK, ORIGIN], None, Ok(ORIGIN) ; "origin_among_several")]
    #[test_case(&[FORK, UPSTREAM], None, Err(Refusal::Conflict) ; "ambiguous")]
    #[test_case(&[FORK, UPSTREAM], Some(UPSTREAM), Ok(UPSTREAM) ; "the_one_asked")]
    #[test_case(&[FORK], Some(UPSTREAM), Err(Refusal::Missing) ; "an_unknown_one_asked")]
    fn a_remote_is_the_one_asked_the_only_one_or_origin(
        remotes: &[&str],
        asked: Option<&str>,
        expected: Result<&str, Refusal>,
    ) {
        let (tmp, repo) = repository();
        for remote in remotes {
            run_git(tmp.path(), &["remote", "add", remote, REMOTE_URL]);
        }

        let chosen = remote_for(&repo, asked);

        assert_eq!(chosen.as_deref().map_err(OpsError::refusal), expected,);
    }

    #[test]
    fn undoing_before_the_first_commit_finds_nothing_to_undo() {
        let tmp = TempDir::new().unwrap();
        run_git(tmp.path(), &["init", "-q", "-b", "main"]);
        let repo = Repo::discover(tmp.path()).unwrap();
        let git = Recording::default();

        let undone = undo_commit(&repo, &git);

        assert!(matches!(undone, Err(OpsError::NothingToUndo)));
        assert!(git.ran.borrow().is_empty());
    }

    /// Untracked files past [`MAX_STATUS_CHANGES`], each listed before [`FILE`].
    fn crowd(root: &Path) {
        for index in 0..=MAX_STATUS_CHANGES {
            fs::write(root.join(format!("a{index:05}")), FIRST).unwrap();
        }
    }

    #[test]
    fn a_tracked_change_past_the_status_cap_is_committed() {
        let (tmp, repo) = repository();
        crowd(tmp.path());
        fs::write(tmp.path().join(FILE), SECOND).unwrap();

        commit(&repo, &Recording::default(), tracked(SECOND)).unwrap();

        assert_eq!(run_git(tmp.path(), &["log", "-1", "--format=%s"]), SECOND);
    }

    #[test]
    fn a_conflict_past_the_status_cap_refuses_a_commit() {
        let (tmp, repo) = repository();
        crowd(tmp.path());
        repo.record_conflict(FILE, [Some(FIRST), Some(SECOND), Some(TAG)])
            .unwrap();

        let error = commit(&repo, &Recording::default(), tracked(SECOND)).unwrap_err();

        assert!(matches!(error, OpsError::Unresolved), "{error}");
    }

    #[test]
    fn committing_tracked_changes_leaves_untracked_files_out() {
        let (tmp, repo) = repository();
        fs::write(tmp.path().join(FILE), SECOND).unwrap();
        fs::write(tmp.path().join(UNTRACKED), SECOND).unwrap();
        let runner = Recording::default();

        commit(&repo, &runner, tracked(SECOND)).unwrap();

        assert_eq!(runner.ran.borrow()[0].args, ["commit", "-a", "-m", SECOND]);
        assert_eq!(run_git(tmp.path(), &["log", "-1", "--format=%s"]), SECOND);
        assert_eq!(
            run_git(tmp.path(), &["status", "--porcelain"]),
            format!("?? {UNTRACKED}")
        );
    }

    #[test_case(TAG ; "tag")]
    #[test_case(REMOTE_BRANCH ; "remote_branch")]
    fn a_branch_starts_at_the_commit_a_ref_names_and_tracks_nothing(from: &str) {
        let (tmp, repo) = repository();
        let first = run_git(tmp.path(), &["rev-parse", "HEAD"]);
        run_git(tmp.path(), &["tag", TAG]);
        run_git(
            tmp.path(),
            &[
                "update-ref",
                &format!("refs/remotes/{REMOTE_BRANCH}"),
                &first,
            ],
        );
        fs::write(tmp.path().join(FILE), SECOND).unwrap();
        run_git(tmp.path(), &["commit", "-qam", SECOND]);

        branch(&repo, &Recording::default(), branch_from(from)).unwrap();

        assert_eq!(repo.current_branch().unwrap().as_deref(), Some(BRANCH));
        assert_eq!(run_git(tmp.path(), &["rev-parse", "HEAD"]), first);
        assert_eq!(repo.upstream().unwrap(), None);
    }

    #[test_case(true, &["switch", MAIN] ; "to_the_local_branch_of_its_name")]
    #[test_case(false, &["switch", "--track", ORIGIN_MAIN] ; "to_a_new_branch_tracking_it")]
    fn switching_to_a_remote_branch_goes(local: bool, expected: &[&str]) {
        let (tmp, repo) = repository();
        let first = run_git(tmp.path(), &["rev-parse", "HEAD"]);
        run_git(tmp.path(), &["remote", "add", ORIGIN, REMOTE_URL]);
        run_git(
            tmp.path(),
            &["update-ref", &format!("refs/remotes/{ORIGIN_MAIN}"), &first],
        );
        run_git(tmp.path(), &["switch", "-qc", BRANCH]);
        if !local {
            run_git(tmp.path(), &["branch", "-D", MAIN]);
        }
        let runner = Recording::default();

        let request = SwitchRequest {
            branch: ORIGIN_MAIN.to_owned(),
            refuse_dirty: None,
            fast_forward: false,
        };
        switch(&repo, &runner, request).unwrap();

        assert_eq!(runner.ran.borrow()[0].args, expected);
        assert_eq!(repo.current_branch().unwrap().as_deref(), Some(MAIN));
    }

    /// A clone of a repository whose `main` gained a commit after the clone
    /// took it, so the clone's `main` is one behind `origin/main`, and whose
    /// `topic` the clone has only as `origin/topic`.
    fn behind_origin() -> (TempDir, TempDir, Repo) {
        let (origin, _) = repository();
        run_git(origin.path(), &["branch", BRANCH]);
        let tmp = TempDir::new().unwrap();
        let url = format!("file://{}", origin.path().display());
        run_git(tmp.path(), &["clone", "-q", &url, ORIGIN]);
        let clone = tmp.path().join(ORIGIN);
        for (key, value) in [("user.name", "Ada"), ("user.email", "ada@example.invalid")] {
            run_git(&clone, &["config", key, value]);
        }
        fs::write(origin.path().join(FILE), SECOND).unwrap();
        run_git(origin.path(), &["commit", "-qam", SECOND]);
        run_git(&clone, &["fetch", "-q"]);
        run_git(&clone, &["switch", "-qc", MERGED]);
        let repo = Repo::discover(&clone).unwrap();
        (origin, tmp, repo)
    }

    fn fast_forward_to(branch: &str) -> SwitchRequest {
        SwitchRequest {
            branch: branch.to_owned(),
            refuse_dirty: None,
            fast_forward: true,
        }
    }

    #[test]
    fn a_fast_forward_switch_moves_the_local_branch_up_to_the_remote_one() {
        let (_origin, _tmp, repo) = behind_origin();
        let runner = Recording::default();
        let fetch_head = repo.workdir().join(".git").join("FETCH_HEAD");
        let fetched = fs::read(&fetch_head).ok();

        switch(&repo, &runner, fast_forward_to(ORIGIN_MAIN)).unwrap();

        let ran: Vec<_> = runner
            .ran
            .borrow()
            .iter()
            .map(|asked| asked.args.clone())
            .collect();
        assert_eq!(
            ran,
            [
                vec![
                    "fetch",
                    "--no-write-fetch-head",
                    ".",
                    "refs/remotes/origin/main:refs/heads/main"
                ],
                vec!["switch", MAIN]
            ]
        );
        assert_eq!(repo.current_branch().unwrap().as_deref(), Some(MAIN));
        assert_eq!(
            run_git(repo.workdir(), &["log", "-1", "--format=%s"]),
            SECOND
        );
        assert_eq!(fs::read(&fetch_head).ok(), fetched);
    }

    #[test]
    fn a_fast_forward_switch_to_the_checked_out_branchs_upstream_merges_it() {
        let (_origin, _tmp, repo) = behind_origin();
        run_git(repo.workdir(), &["switch", "-q", MAIN]);
        let runner = Recording::default();

        switch(&repo, &runner, fast_forward_to(ORIGIN_MAIN)).unwrap();

        assert_eq!(
            runner.ran.borrow()[0].args,
            ["merge", "--ff-only", "refs/remotes/origin/main"]
        );
        assert_eq!(
            run_git(repo.workdir(), &["log", "-1", "--format=%s"]),
            SECOND
        );
    }

    #[test]
    fn a_fast_forward_switch_refuses_a_local_branch_that_diverged() {
        let (_origin, _tmp, repo) = behind_origin();
        run_git(repo.workdir(), &["switch", "-q", MAIN]);
        fs::write(repo.workdir().join(FILE), TAG).unwrap();
        run_git(repo.workdir(), &["commit", "-qam", TAG]);
        run_git(repo.workdir(), &["switch", "-q", MERGED]);

        let error = switch(&repo, &Recording::default(), fast_forward_to(ORIGIN_MAIN)).unwrap_err();

        assert_eq!(error.refusal(), Refusal::Failed, "{error}");
        assert_eq!(repo.current_branch().unwrap().as_deref(), Some(MERGED));
        assert_eq!(
            run_git(repo.workdir(), &["log", "-1", "--format=%s", MAIN]),
            TAG
        );
    }

    #[test]
    fn deleting_a_remote_branch_deletes_it_on_the_remote_and_here() {
        let (origin, _tmp, repo) = behind_origin();
        let runner = Recording::default();

        let request = DeleteRemoteBranchRequest {
            name: REMOTE_BRANCH.to_owned(),
        };
        delete_remote_branch(&repo, &runner, request).unwrap();

        assert_eq!(
            runner.ran.borrow()[0].args,
            ["push", "--delete", "--", ORIGIN, "refs/heads/topic"]
        );
        assert_eq!(
            run_git(origin.path(), &["branch", "--format=%(refname:short)"]),
            MAIN
        );
        assert!(
            !repo
                .refs()
                .unwrap()
                .remotes
                .iter()
                .any(|remote| remote.name == REMOTE_BRANCH)
        );
    }

    #[test]
    fn deleting_a_remote_branch_deletes_the_branch_its_fetch_refspec_mirrors() {
        let (origin, _tmp, repo) = behind_origin();
        let fetch = "remote.origin.fetch";
        run_git(
            repo.workdir(),
            &["config", fetch, "+refs/heads/*:refs/remotes/origin/team/*"],
        );
        run_git(repo.workdir(), &["fetch", "-q", ORIGIN]);
        let runner = Recording::default();

        let request = DeleteRemoteBranchRequest {
            name: "origin/team/topic".to_owned(),
        };
        delete_remote_branch(&repo, &runner, request).unwrap();

        assert_eq!(
            runner.ran.borrow()[0].args,
            ["push", "--delete", "--", ORIGIN, "refs/heads/topic"]
        );
        assert_eq!(
            run_git(origin.path(), &["branch", "--format=%(refname:short)"]),
            MAIN
        );
    }

    #[test]
    fn a_remote_branch_that_mirrors_no_branch_is_not_deleted() {
        let (_origin, _tmp, repo) = behind_origin();
        let mirror = "origin/pr/1";
        run_git(
            repo.workdir(),
            &[
                "config",
                "remote.origin.fetch",
                "+refs/pull/*/head:refs/remotes/origin/pr/*",
            ],
        );
        run_git(
            repo.workdir(),
            &["update-ref", &format!("refs/remotes/{mirror}"), "HEAD"],
        );
        let runner = Recording::default();

        let request = DeleteRemoteBranchRequest {
            name: mirror.to_owned(),
        };
        let error = delete_remote_branch(&repo, &runner, request).unwrap_err();

        assert_eq!(error.to_string(), format!("{mirror} {UNMIRRORED}"));
        assert!(runner.ran.borrow().is_empty());
    }

    #[test]
    fn fetching_every_remote_prunes_them_all() {
        let (_origin, _tmp, repo) = behind_origin();
        let runner = Recording::default();

        let request = FetchRequest {
            all: true,
            ..FetchRequest::default()
        };
        fetch(&repo, &runner, request).unwrap();

        assert_eq!(runner.ran.borrow()[0].args, ["fetch", "--prune", "--all"]);
    }

    #[test]
    fn a_branch_with_commits_nothing_else_has_is_deleted_only_by_force() {
        let (tmp, repo) = repository();
        run_git(tmp.path(), &["branch", MERGED]);
        run_git(tmp.path(), &["switch", "-qc", BRANCH]);
        fs::write(tmp.path().join(FILE), SECOND).unwrap();
        run_git(tmp.path(), &["commit", "-qam", SECOND]);
        run_git(tmp.path(), &["switch", "-q", MAIN]);
        let runner = Recording::default();

        let error = delete_branch(&repo, &runner, delete(BRANCH, false)).unwrap_err();
        assert!(matches!(error, OpsError::Unmerged(_)), "{error}");
        delete_branch(&repo, &runner, delete(MERGED, false)).unwrap();
        delete_branch(&repo, &runner, delete(BRANCH, true)).unwrap();

        let ran: Vec<_> = runner
            .ran
            .borrow()
            .iter()
            .map(|asked| asked.args.clone())
            .collect();
        assert_eq!(ran, [["branch", "-d", MERGED], ["branch", "-D", BRANCH]]);
        assert_eq!(
            run_git(tmp.path(), &["branch", "--format=%(refname:short)"]),
            MAIN
        );
    }

    #[test_case(FetchRequest { deepen: NonZeroU32::new(1), ..FetchRequest::default() }, "--deepen=1", 3, true ; "deepen")]
    #[test_case(FetchRequest { unshallow: true, ..FetchRequest::default() }, "--unshallow", 4, false ; "unshallow")]
    fn fetching_more_history_moves_a_shallow_clones_edge(
        request: FetchRequest,
        flag: &str,
        commits: usize,
        shallow: bool,
    ) {
        let (origin, _) = repository();
        for summary in [SECOND, BRANCH, TAG] {
            fs::write(origin.path().join(FILE), summary).unwrap();
            run_git(origin.path(), &["commit", "-qam", summary]);
        }
        let tmp = TempDir::new().unwrap();
        let url = format!("file://{}", origin.path().display());
        run_git(tmp.path(), &["clone", "-q", "--depth", "2", &url, ORIGIN]);
        let clone = tmp.path().join(ORIGIN);
        let repo = Repo::discover(&clone).unwrap();
        let runner = Recording::default();

        fetch(&repo, &runner, request).unwrap();

        assert_eq!(runner.ran.borrow()[0].args, ["fetch", "--prune", flag]);
        assert_eq!(
            run_git(&clone, &["rev-list", "--count", "HEAD"]),
            commits.to_string()
        );
        assert_eq!(repo.shallow().unwrap(), shallow);
    }

    #[test]
    fn undoing_a_commit_keeps_its_changes_staged_and_returns_it() {
        let (tmp, repo) = repository();
        fs::write(tmp.path().join(FILE), SECOND).unwrap();
        run_git(tmp.path(), &["commit", "-qam", SECOND]);

        let undone = undo_commit(&repo, &Recording::default()).unwrap();

        assert_eq!(undone.commit.summary, SECOND);
        assert!(!undone.pushed);
        assert_eq!(run_git(tmp.path(), &["log", "-1", "--format=%s"]), FIRST);
        assert_eq!(
            run_git(tmp.path(), &["diff", "--cached", "--name-only"]),
            FILE
        );
    }

    #[test]
    fn a_stash_entry_that_moved_since_it_was_listed_is_left_alone() {
        let (tmp, repo) = repository();
        fs::write(tmp.path().join(FILE), SECOND).unwrap();
        run_git(tmp.path(), &["stash", "push", "-q"]);
        let runner = Recording::default();

        let error = stash_entry(
            &repo,
            &runner,
            StashEntryRequest {
                index: 0,
                id: Some("0".repeat(40)),
            },
            StashAction::Drop,
        )
        .unwrap_err();

        assert!(matches!(error, OpsError::StashChanged), "{error}");
        assert!(runner.ran.borrow().is_empty(), "{RAN_GIT}");
        assert_eq!(repo.stashes().unwrap().len(), 1);
    }

    #[test_case("refs/pull/12/head:refs/heads/pr/12-fix-retry", true ; "pull_request_into_a_branch")]
    #[test_case("refs/merge-requests/7/head:refs/heads/pr/7", true ; "merge_request_into_a_branch")]
    #[test_case("refs/heads/topic:refs/remotes/origin/topic", true ; "branch_into_its_tracking_branch")]
    #[test_case("refs/heads/topic:refs/heads/topic", false ; "branch_into_a_branch")]
    #[test_case("refs/heads/topic:refs/remotes/origin/other", false ; "branch_into_another_tracking_branch")]
    #[test_case("refs/pull/12/head:refs/remotes/origin/pr-12", false ; "pull_request_into_a_tracking_branch")]
    #[test_case("refs/pull/12/head:refs/heads/main", false ; "pull_request_over_a_branch_outside_pr")]
    #[test_case("refs/pull/12/head:refs/heads/pr/", false ; "pull_request_into_no_name")]
    #[test_case("+refs/pull/12/head:refs/heads/pr/12", false ; "forced")]
    #[test_case("--upload-pack=touch:refs/heads/x", false ; "option")]
    #[test_case("-refs/heads/topic:refs/heads/topic", false ; "leading_dash")]
    #[test_case("refs/pull/12/head", false ; "no_destination")]
    #[test_case("refs/pull/12/head:refs/heads/pr/a..b", false ; "range_in_the_branch")]
    #[test_case("refs/pull/12/head:refs/heads/pr/a b", false ; "whitespace")]
    #[test_case("refs/pull/12/head:refs/heads/pr/a\tb", false ; "control_character")]
    #[test_case("refs/pull/x/head:refs/heads/pr/x", false ; "number_not_digits")]
    #[test_case("refs/pull//head:refs/heads/pr/x", false ; "number_missing")]
    #[test_case("refs/pull/12/merge:refs/heads/pr/x", false ; "merge_ref")]
    #[test_case("refs/heads/*:refs/remotes/origin/*", false ; "pattern")]
    #[test_case("refs/tags/v1:refs/heads/pr/v1", false ; "tag_source")]
    #[test_case("refs/heads/topic:refs/tags/topic", false ; "tag_destination")]
    #[test_case("refs/heads/topic:refs/remotes/fork/topic", false ; "another_remote")]
    #[test_case("refs/heads/-D:refs/remotes/origin/-D", false ; "option_like_branch")]
    #[test_case("refs/heads/topic:refs/remotes/origin/topic:x", false ; "two_separators")]
    #[test_case("refs/pull/12/head:refs/heads/pr/x.lock", false ; "lock_suffix")]
    fn only_a_change_request_head_or_a_branch_is_fetchable(refspec: &str, fetchable_one: bool) {
        assert_eq!(fetchable(refspec, Some(ORIGIN)), fetchable_one);
    }

    #[test_case("refs/heads/topic:refs/remotes/origin/topic", false ; "branch")]
    #[test_case("refs/pull/12/head:refs/heads/pr/12", true ; "change_request")]
    fn without_a_remote_only_a_change_request_head_is_fetchable(
        refspec: &str,
        fetchable_one: bool,
    ) {
        assert_eq!(fetchable(refspec, None), fetchable_one);
    }

    #[test_case(None, "+refs/pull/1/head:refs/heads/pr/1" ; "forced")]
    #[test_case(Some(FORK), "refs/heads/topic:refs/remotes/origin/topic" ; "another_remotes_tracking_branch")]
    fn a_refused_refspec_never_runs_git(remote: Option<&str>, refspec: &str) {
        let (tmp, repo) = repository();
        run_git(tmp.path(), &["remote", "add", ORIGIN, REMOTE_URL]);
        run_git(tmp.path(), &["remote", "add", FORK, REMOTE_URL]);
        let runner = Recording::default();
        let request = FetchRequest {
            remote: remote.map(str::to_owned),
            refspec: Some(refspec.to_owned()),
            ..FetchRequest::default()
        };

        let error = fetch(&repo, &runner, request).unwrap_err();

        assert_eq!(error.to_string(), INVALID_REFSPEC);
        assert_eq!(error.refusal(), Refusal::Invalid);
        assert!(runner.ran.borrow().is_empty(), "{RAN_GIT}");
    }

    #[test]
    fn a_change_requests_head_is_fetched_into_a_branch_of_its_own() {
        let (origin, _) = repository();
        let head = run_git(origin.path(), &["rev-parse", "HEAD"]);
        run_git(origin.path(), &["update-ref", "refs/pull/3/head", &head]);
        let (tmp, repo) = repository();
        let url = format!("file://{}", origin.path().display());
        run_git(tmp.path(), &["remote", "add", ORIGIN, &url]);
        let runner = Recording::default();
        let refspec = "refs/pull/3/head:refs/heads/pr/3";
        let request = FetchRequest {
            refspec: Some(refspec.to_owned()),
            ..FetchRequest::default()
        };

        fetch(&repo, &runner, request).unwrap();

        assert_eq!(runner.ran.borrow()[0].args, ["fetch", ORIGIN, refspec]);
        assert_eq!(run_git(tmp.path(), &["rev-parse", "pr/3"]), head);
    }

    #[test]
    fn ssh_the_repository_chose_is_left_alone() {
        let (tmp, repo) = repository();
        run_git(tmp.path(), &["config", SSH_COMMAND_KEY, CHOSEN_SSH]);
        let mut command = Command::new("git");

        batch_ssh(&mut command, Some(&repo));

        assert!(command.get_envs().all(|(name, _)| name != SSH_COMMAND_VAR));
    }

    fn published_to(https_url: &str, ssh_url: Option<&str>, remote: &str) -> PublishRequest {
        PublishRequest {
            https_url: https_url.to_owned(),
            ssh_url: ssh_url.map(str::to_owned),
            remote: remote.to_owned(),
        }
    }

    /// Has git reach [`REMOTE_URL`] at `local` instead, which only a test may
    /// name.
    fn redirect(root: &Path, local: &str) {
        run_git(
            root,
            &["config", &format!("url.{local}.insteadOf"), REMOTE_URL],
        );
    }

    #[test_case("https://example.invalid/o/r.git", true, false ; "https")]
    #[test_case("git@example.invalid:o/r.git", false, true ; "scp_like_ssh")]
    #[test_case("ssh://git@example.invalid/o/r.git", false, true ; "ssh")]
    #[test_case("-uhttps://example.invalid/o/r.git", false, false ; "option")]
    #[test_case("https://example.invalid/o r.git", false, false ; "whitespace")]
    #[test_case("file:///tmp/r.git", false, false ; "file")]
    #[test_case("ext::sh -c touch", false, false ; "transport_helper")]
    fn only_https_or_ssh_addresses_are_used(url: &str, https: bool, ssh: bool) {
        assert_eq!((is_https_url(url), is_ssh_url(url)), (https, ssh));
    }

    #[test_case("file:///tmp/r.git", None, ORIGIN, INVALID_URL ; "file_address")]
    #[test_case(REMOTE_URL, Some("--upload-pack=x"), ORIGIN, INVALID_URL ; "option_like_ssh_address")]
    #[test_case("ext::sh", None, ORIGIN, INVALID_URL ; "transport_helper")]
    #[test_case(REMOTE_URL, None, "-f", INVALID_REMOTE ; "option_like_remote")]
    fn a_publish_git_cannot_take_safely_never_runs_git(
        https_url: &str,
        ssh_url: Option<&str>,
        remote: &str,
        refusal: &str,
    ) {
        let (tmp, repo) = repository();
        let runner = Recording::default();

        let error = publish(
            &repo,
            &runner,
            published_to(https_url, ssh_url, remote),
            true,
        )
        .unwrap_err();

        assert_eq!(error.to_string(), refusal);
        assert!(runner.ran.borrow().is_empty(), "{RAN_GIT}");
        assert_eq!(run_git(tmp.path(), &["remote"]), "");
    }

    #[test]
    fn a_remote_that_points_elsewhere_is_never_moved() {
        let (tmp, repo) = repository();
        run_git(
            tmp.path(),
            &["remote", "add", ORIGIN, "https://example.invalid/a.git"],
        );
        let runner = Recording::default();

        let error = publish(
            &repo,
            &runner,
            published_to(REMOTE_URL, None, ORIGIN),
            false,
        )
        .unwrap_err();

        assert!(matches!(error, OpsError::RemoteTaken(_)), "{error}");
        assert_eq!(error.refusal(), Refusal::Conflict);
        assert!(runner.ran.borrow().is_empty(), "{RAN_GIT}");
    }

    #[test]
    fn publishing_adds_the_remote_and_pushes_the_branch_tracking_it() {
        let (tmp, repo) = repository();
        let remote = TempDir::new().unwrap();
        run_git(remote.path(), &["init", "-q", "--bare"]);
        redirect(tmp.path(), &format!("file://{}", remote.path().display()));

        let published = publish(
            &repo,
            &Recording::default(),
            published_to(REMOTE_URL, None, ORIGIN),
            false,
        )
        .unwrap();

        assert!(published.pushed, "{}", published.output);
        assert_eq!(
            repo.remote_url(ORIGIN).unwrap().as_deref(),
            Some(REMOTE_URL)
        );
        assert_eq!(
            run_git(remote.path(), &["rev-parse", MAIN]),
            run_git(tmp.path(), &["rev-parse", "HEAD"])
        );
        assert_eq!(repo.upstream().unwrap().unwrap().name, ORIGIN_MAIN);
    }

    #[test]
    fn a_push_that_fails_keeps_the_remote_and_says_what_git_said() {
        let (tmp, repo) = repository();
        redirect(
            tmp.path(),
            &format!("file://{}", tmp.path().join("missing.git").display()),
        );

        let published = publish(
            &repo,
            &Recording::default(),
            published_to(REMOTE_URL, None, ORIGIN),
            false,
        )
        .unwrap();

        assert!(!published.pushed);
        assert!(
            published.output.starts_with(REMOTE_URL),
            "{}",
            published.output
        );
        assert_eq!(
            repo.remote_url(ORIGIN).unwrap().as_deref(),
            Some(REMOTE_URL)
        );
    }

    #[test]
    fn publishing_a_repository_with_no_commit_adds_the_remote_and_pushes_nothing() {
        let tmp = TempDir::new().unwrap();
        run_git(tmp.path(), &["init", "-q", "-b", MAIN]);
        let repo = Repo::discover(tmp.path()).unwrap();
        let runner = Recording::default();

        let published = publish(
            &repo,
            &runner,
            published_to(REMOTE_URL, None, ORIGIN),
            false,
        )
        .unwrap();

        assert!(!published.pushed);
        assert_eq!(published.output, NOTHING_TO_PUSH);
        assert_eq!(
            repo.remote_url(ORIGIN).unwrap().as_deref(),
            Some(REMOTE_URL)
        );
        assert_eq!(runner.ran.borrow().len(), 1);
    }

    #[test_case(SECOND, None, true ; "modified_file_refuses")]
    #[test_case(FIRST, Some(UNTRACKED), false ; "untracked_file_goes_ahead")]
    fn checking_out_a_change_request_here_refuses_uncommitted_changes(
        tracked_text: &str,
        untracked: Option<&str>,
        refused: bool,
    ) {
        const SUBJECT: &str = "pull request #12";
        let (tmp, repo) = repository();
        run_git(tmp.path(), &["branch", BRANCH]);
        fs::write(tmp.path().join(FILE), tracked_text).unwrap();
        if let Some(untracked) = untracked {
            fs::write(tmp.path().join(untracked), SECOND).unwrap();
        }
        let runner = Recording::default();
        let request = SwitchRequest {
            branch: BRANCH.to_owned(),
            refuse_dirty: Some(SUBJECT.to_owned()),
            fast_forward: false,
        };

        let switched = switch(&repo, &runner, request);

        match switched {
            Err(error) => {
                assert!(refused, "{error}");
                assert_eq!(
                    error.to_string(),
                    format!("{UNCOMMITTED_BEFORE} {SUBJECT} {UNCOMMITTED_AFTER}")
                );
                assert_eq!(error.refusal(), Refusal::Conflict);
                assert!(runner.ran.borrow().is_empty(), "{RAN_GIT}");
            }
            Ok(_) => {
                assert!(!refused);
                assert_eq!(repo.current_branch().unwrap().as_deref(), Some(BRANCH));
            }
        }
    }

    #[test_case(Main::Behind, MergeStrategy::Merge, Merged::FastForwarded ; "merge_fast_forwards")]
    #[test_case(Main::Behind, MergeStrategy::NoFastForward, Merged::MergeCommit ; "no_fast_forward_commits_a_fast_forward")]
    #[test_case(Main::Behind, MergeStrategy::FastForwardOnly, Merged::FastForwarded ; "fast_forward_only")]
    #[test_case(Main::Behind, MergeStrategy::Squash, Merged::Staged ; "squash_of_a_fast_forward")]
    #[test_case(Main::Diverged, MergeStrategy::Merge, Merged::MergeCommit ; "merge_of_diverged")]
    #[test_case(Main::Diverged, MergeStrategy::NoFastForward, Merged::MergeCommit ; "no_fast_forward_of_diverged")]
    #[test_case(Main::Diverged, MergeStrategy::FastForwardOnly, Merged::Refused ; "fast_forward_only_of_diverged")]
    #[test_case(Main::Diverged, MergeStrategy::Squash, Merged::Staged ; "squash_of_diverged")]
    fn each_merge_strategy_records_the_merge_its_own_way(
        main: Main,
        strategy: MergeStrategy,
        expected: Merged,
    ) {
        let (tmp, repo, tip) = topic(main);
        let root = tmp.path();
        let before = run_git(root, &["rev-parse", "HEAD"]);
        let runner = Recording::default();

        let merged = merge_topic(&repo, &runner, &tip, strategy);

        let mut command = vec!["merge", "--no-edit"];
        command.extend(strategy.flag());
        command.extend(["-m", "Merge topic into main", "--", &tip]);
        assert_eq!(runner.ran.borrow()[0].args, command);
        let head = run_git(root, &["rev-parse", "HEAD"]);
        let outcome = match merged {
            Err(error) => {
                assert_eq!(error.refusal(), Refusal::Failed, "{error}");
                assert_eq!(head, before);
                Merged::Refused
            }
            Ok(_) if head == tip => Merged::FastForwarded,
            Ok(_) if head == before => {
                assert_eq!(run_git(root, &["diff", "--cached", "--name-only"]), FILE);
                Merged::Staged
            }
            Ok(_) => {
                assert_eq!(
                    run_git(root, &["log", "-1", "--format=%P%n%s"]),
                    format!("{before} {tip}\nMerge topic into main")
                );
                Merged::MergeCommit
            }
        };
        assert_eq!(outcome, expected);
        assert_eq!(repo.operation().unwrap(), None);
    }

    #[test_case(MergeStrategy::Merge, Some(Operation::Merge) ; "merge")]
    #[test_case(MergeStrategy::Squash, None ; "squash")]
    fn a_merge_that_stops_on_conflicts_leaves_them_in_the_index(
        strategy: MergeStrategy,
        operation: Option<Operation>,
    ) {
        let (tmp, repo, tip) = topic(Main::Conflicting);

        let error = merge_topic(&repo, &Recording::default(), &tip, strategy).unwrap_err();

        assert!(matches!(error, OpsError::MergeConflicts), "{error}");
        assert_eq!(error.refusal(), Refusal::Conflict);
        assert_eq!(repo.operation().unwrap(), operation);
        assert_eq!(
            run_git(tmp.path(), &["diff", "--name-only", "--diff-filter=U"]),
            FILE
        );
    }

    #[test]
    fn a_merge_waits_for_the_operation_under_way() {
        let (tmp, repo, tip) = topic(Main::Conflicting);
        run_git_stopping(tmp.path(), &["merge", BRANCH]);
        let runner = Recording::default();

        let error = merge_topic(&repo, &runner, &tip, MergeStrategy::Merge).unwrap_err();

        assert!(
            matches!(error, OpsError::InProgress(Operation::Merge)),
            "{error}"
        );
        assert_eq!(error.to_string(), format!("A merge is {IN_PROGRESS}"));
        assert!(runner.ran.borrow().is_empty(), "{RAN_GIT}");
    }

    #[test]
    fn a_detached_head_takes_no_merge() {
        let (tmp, repo, tip) = topic(Main::Diverged);
        run_git(tmp.path(), &["switch", "-q", "--detach"]);
        let runner = Recording::default();

        let error = merge_topic(&repo, &runner, &tip, MergeStrategy::Merge).unwrap_err();

        assert!(matches!(error, OpsError::Detached), "{error}");
        assert!(runner.ran.borrow().is_empty(), "{RAN_GIT}");
    }

    #[test_case((); "other_branch_at_the_same_commit")]
    fn a_merge_into_another_branch_than_confirmed_is_refused(_: ()) {
        let (tmp, repo, tip) = topic(Main::Diverged);
        run_git(tmp.path(), &["switch", "-qc", MERGED]);
        let runner = Recording::default();

        let error = merge_topic(&repo, &runner, &tip, MergeStrategy::Merge).unwrap_err();

        assert!(matches!(error, OpsError::StaleHead), "{error}");
        assert!(runner.ran.borrow().is_empty(), "{RAN_GIT}");
    }

    #[test_case(Operation::CherryPick ; "cherry_pick_while_merging")]
    fn an_abort_of_another_operation_than_under_way_is_refused(expected: Operation) {
        let (tmp, repo, _) = topic(Main::Conflicting);
        run_git_stopping(tmp.path(), &["merge", BRANCH]);
        let runner = Recording::default();

        let error = abort(&repo, &runner, aborting(expected)).unwrap_err();

        assert!(
            matches!(error, OpsError::OtherInProgress(Operation::Merge)),
            "{error}"
        );
        assert_eq!(error.refusal(), Refusal::Conflict);
        assert!(runner.ran.borrow().is_empty(), "{RAN_GIT}");
        assert_eq!(repo.operation().unwrap(), Some(Operation::Merge));
    }

    #[test_case(Operation::Merge, &["merge", BRANCH] ; "merge")]
    #[test_case(Operation::CherryPick, &["cherry-pick", BRANCH] ; "cherry_pick")]
    #[test_case(Operation::Revert, &["revert", "--no-edit", "HEAD~1"] ; "revert")]
    #[test_case(Operation::Rebase, &["rebase", BRANCH] ; "rebase")]
    fn aborting_puts_back_what_the_operation_started_from(operation: Operation, stopping: &[&str]) {
        let (tmp, repo, _) = topic(Main::Conflicting);
        let root = tmp.path();
        let before = run_git(root, &["rev-parse", "HEAD"]);
        run_git_stopping(root, stopping);
        assert_eq!(repo.operation().unwrap(), Some(operation));
        let runner = Recording::default();

        abort(&repo, &runner, aborting(operation)).unwrap();

        assert_eq!(
            runner.ran.borrow()[0].args,
            [operation.command(), "--abort"]
        );
        assert_eq!(repo.operation().unwrap(), None);
        assert_eq!(repo.current_branch().unwrap().as_deref(), Some(MAIN));
        assert_eq!(run_git(root, &["rev-parse", "HEAD"]), before);
        assert_eq!(run_git(root, &["status", "--porcelain"]), "");
    }
}
