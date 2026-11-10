//! Repository operations that run the git CLI: commit, the remote ones, and
//! those that move `HEAD`, refs or the stash. Each checks its request and
//! the repository first, then hands git to a [`Runner`], which bounds how
//! long it runs and how much of its output is kept.

use std::num::NonZeroU32;
use std::process::{Command, ExitStatus};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::debug;

use crate::fs::tree::GitMark;
use crate::scm::repo::{
    Commit, RefTarget, Refs, Repo, ScmError, valid_branch_name, valid_tag_name,
};

/// How long one git command may run.
pub const GIT_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_MESSAGE: usize = 64 * 1024;
const MIN_ID: usize = 4;
const MAX_ID: usize = 64;
const DEFAULT_REMOTE: &str = "origin";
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
pub const NOT_SHALLOW: &str = "The history is complete; there is no older history to fetch";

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
            | Self::DeepenExclusive => Refusal::Invalid,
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
            | Self::StashChanged => Refusal::Conflict,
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

#[derive(Deserialize)]
pub struct PullRequest {
    pub remote: Option<String>,
    #[serde(default)]
    pub rebase: bool,
}

#[derive(Deserialize)]
pub struct SwitchRequest {
    pub branch: String,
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
    let changes = repo.status()?;
    if changes
        .iter()
        .any(|change| change.mark == GitMark::Conflicted)
    {
        return Err(OpsError::Unresolved);
    }
    if request.amend {
        if repo.head_commit()?.is_none() {
            return Err(OpsError::NothingToAmend);
        }
    } else if !changes
        .iter()
        .any(|change| change.staged || (request.all && change.mark != GitMark::Untracked))
        && !repo.merging()?
    {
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
    let commit = repo.head_commit()?.ok_or(OpsError::NothingToUndo)?;
    if commit.parents.is_empty() {
        return Err(OpsError::RootCommit);
    }
    let pushed = repo
        .upstream()?
        .is_some_and(|upstream| upstream.tip.is_some() && upstream.ahead == 0);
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
    let mut command = args(&["fetch", "--prune"]);
    match (request.deepen, request.unshallow) {
        (Some(_), true) => return Err(OpsError::DeepenExclusive),
        (None, false) => {}
        _ if !repo.shallow()? => return Err(OpsError::NotShallow),
        (Some(depth), false) => command.push(format!("--deepen={depth}")),
        (None, true) => command.push("--unshallow".to_owned()),
    }
    if let Some(remote) = request.remote {
        command.push(remote_for(repo, Some(&remote))?);
    }
    git(repo, runner, &command)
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
    if request.remote.is_some() || repo.upstream()?.is_none() {
        command.extend([remote_for(repo, request.remote.as_deref())?, branch]);
    }
    git(repo, runner, &command)
}

/// Switches to a branch. A remote branch switches to the local branch of its
/// name, or to a new one tracking it.
pub fn switch(
    repo: &Repo,
    runner: &dyn Runner,
    request: SwitchRequest,
) -> Result<GitOutput, OpsError> {
    let refs = repo.refs()?;
    let named = |targets: &[RefTarget]| targets.iter().any(|target| target.name == request.branch);
    let command = if named(&refs.branches) {
        args(&["switch", &request.branch])
    } else if named(&refs.remotes) {
        match local_branch_of(repo, &refs, &request.branch)? {
            Some(local) => args(&["switch", &local]),
            None => args(&["switch", "--track", &request.branch]),
        }
    } else {
        return Err(OpsError::NoSuchBranch(request.branch));
    };
    git(repo, runner, &command)
}

/// The local branch that `git switch --track` would create for the remote
/// branch `remote`, when one of that name already exists.
fn local_branch_of(repo: &Repo, refs: &Refs, remote: &str) -> Result<Option<String>, OpsError> {
    Ok(repo
        .remote_names()?
        .iter()
        .find_map(|name| remote.strip_prefix(name.as_str())?.strip_prefix('/'))
        .filter(|local| refs.branches.iter().any(|branch| branch.name == *local))
        .map(str::to_owned))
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
    let refs = repo.refs()?;
    if refs
        .branches
        .iter()
        .any(|branch| branch.name == request.name)
    {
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
fn start_point(repo: &Repo, refs: &Refs, from: String) -> Result<String, OpsError> {
    let named = [&refs.branches, &refs.remotes, &refs.tags]
        .into_iter()
        .flatten()
        .find(|target| target.name == from);
    if let Some(target) = named {
        return Ok(target.target.clone());
    }
    if checked_id(&from).is_err() {
        return Err(ScmError::UnknownRef(from).into());
    }
    Ok(repo.commit(&from)?.id)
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
    let refs = repo.refs()?;
    if !refs
        .branches
        .iter()
        .any(|branch| branch.name == request.name)
    {
        return Err(OpsError::NoSuchBranch(request.name));
    }
    if refs.current.as_deref() == Some(&request.name) {
        return Err(OpsError::CurrentBranch);
    }
    if !request.force && !repo.branch_merged(&request.name)? {
        return Err(OpsError::Unmerged(request.name));
    }
    let flag = if request.force { "-D" } else { "-d" };
    git(repo, runner, &args(&["branch", flag, &request.name]))
}

pub fn delete_tag(
    repo: &Repo,
    runner: &dyn Runner,
    request: DeleteTagRequest,
) -> Result<GitOutput, OpsError> {
    if !valid_tag_name(&request.name) {
        return Err(OpsError::InvalidTag);
    }
    if !repo.refs()?.tags.iter().any(|tag| tag.name == request.name) {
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
    let id = repo.commit(&request.id)?.id;
    git(repo, runner, &args(&["switch", "--detach", &id]))
}

/// Tags a commit, annotated when the request has a message.
pub fn tag(repo: &Repo, runner: &dyn Runner, request: TagRequest) -> Result<GitOutput, OpsError> {
    if !valid_tag_name(&request.name) {
        return Err(OpsError::InvalidTag);
    }
    checked_id(&request.id)?;
    let message = checked_message(request.message, OpsError::TagMessageTooLong)?;
    if repo.refs()?.tags.iter().any(|tag| tag.name == request.name) {
        return Err(OpsError::TagExists(request.name));
    }
    let target = repo.commit(&request.id)?.id;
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
    let id = repo.commit(&request.id)?.id;
    git(repo, runner, &args(&["cherry-pick", &id]))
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

    const FILE: &str = "tracked.txt";
    const FIRST: &str = "first";
    const SECOND: &str = "second";
    const ORIGIN: &str = "origin";
    const UPSTREAM: &str = "upstream";
    const FORK: &str = "fork";
    const REMOTE_URL: &str = "https://example.invalid/repo.git";
    const RAN_GIT: &str = "the operation must not run git";
    const UNTRACKED: &str = "untracked.txt";
    const BRANCH: &str = "topic";
    const TAG: &str = "v1";
    const REMOTE_BRANCH: &str = "origin/topic";
    const MAIN: &str = "main";
    const MERGED: &str = "merged";
    const ORIGIN_MAIN: &str = "origin/main";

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
    #[test_case(|repo, git| switch(repo, git, SwitchRequest { branch: "gone".to_owned() }), Refusal::Missing ; "unknown_branch")]
    #[test_case(|repo, git| stash(repo, git, StashRequest { message: None, staged_only: true, include_untracked: true }), Refusal::Invalid ; "stash_exclusive")]
    #[test_case(|repo, git| stash_entry(repo, git, StashEntryRequest { index: 0, id: None }, StashAction::Pop), Refusal::Missing ; "no_stash")]
    #[test_case(|repo, git| undo_commit(repo, git).map(|undone| undone.output), Refusal::Conflict ; "root_commit")]
    #[test_case(|repo, git| push(repo, git, PushRequest { remote: None, set_upstream: true, force: false }), Refusal::Conflict ; "no_remote")]
    #[test_case(|repo, git| fetch(repo, git, FetchRequest { deepen: NonZeroU32::new(1), unshallow: true, ..FetchRequest::default() }), Refusal::Invalid ; "deepen_exclusive")]
    #[test_case(|repo, git| fetch(repo, git, FetchRequest { unshallow: true, ..FetchRequest::default() }), Refusal::Conflict ; "unshallow_complete")]
    #[test_case(|repo, git| fetch(repo, git, FetchRequest { deepen: NonZeroU32::new(1), ..FetchRequest::default() }), Refusal::Conflict ; "deepen_complete")]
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
        };
        switch(&repo, &runner, request).unwrap();

        assert_eq!(runner.ran.borrow()[0].args, expected);
        assert_eq!(repo.current_branch().unwrap().as_deref(), Some(MAIN));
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
}
