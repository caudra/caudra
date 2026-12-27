//! The git commands behind `/worktree`: run directly rather than through a
//! shell, never prompting, and bounded in time. Nothing here deletes a branch
//! or touches `safe.directory`.

use std::env;
use std::ffi::OsStr;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use thiserror::Error;

use crate::bounded_process::{self, Finished, ProcessError, ProcessGroups};

const GIT: &str = "git";
const TERMINAL_PROMPT_VAR: &str = "GIT_TERMINAL_PROMPT";
const PROMPT_DISABLED: &str = "0";
const NO_LAZY_FETCH_VAR: &str = "GIT_NO_LAZY_FETCH";
const LAZY_FETCH_DISABLED: &str = "1";
const NO_FILE_MONITOR: [&str; 2] = ["-c", "core.fsmonitor=false"];
/// Git's messages untranslated, so the refusals below read the same in every
/// locale, while every other category stays as the user has it.
const MESSAGES_VAR: &str = "LC_MESSAGES";
const UNTRANSLATED: &str = "C";
/// Picks the language of messages ahead of `LC_MESSAGES`.
const LANGUAGE_VAR: &str = "LANGUAGE";
/// Overrides every category, `LC_MESSAGES` included.
const ALL_VAR: &str = "LC_ALL";
/// The categories `LC_ALL` overrides other than `LC_MESSAGES`: POSIX's, then
/// glibc's own.
const OVERRIDDEN_CATEGORIES: [&str; 11] = [
    "LC_CTYPE",
    "LC_COLLATE",
    "LC_NUMERIC",
    "LC_TIME",
    "LC_MONETARY",
    "LC_PAPER",
    "LC_NAME",
    "LC_ADDRESS",
    "LC_TELEPHONE",
    "LC_MEASUREMENT",
    "LC_IDENTIFICATION",
];
const HEAD: &str = "HEAD";
/// How `check-ref-format --branch` refuses a name, rather than failing to
/// read the repository. Both exit 128, so only the message tells them apart.
const NOT_A_BRANCH_NAME: Diagnostic = Diagnostic::new(
    "fatal: '",
    Between::Anything,
    "' is not a valid branch name",
);
/// How `worktree add` and `worktree remove` refuse what the repository
/// already holds: a branch another worktree has checked out, as git words it
/// now and as older versions did, a path or branch that exists, a worktree
/// locked without a reason or with one, a changed worktree, or the main one.
/// Every failure of theirs exits non-zero alike, so only a line in the form
/// git dies with tells a refusal apart, not one of its words in what a hook
/// printed or in a path.
const WORKTREE_REFUSALS: [Diagnostic; 8] = [
    Diagnostic::new(
        "fatal: '",
        Between::Holding("' is already used by worktree at '"),
        "'",
    ),
    Diagnostic::new(
        "fatal: '",
        Between::Holding("' is already checked out at '"),
        "'",
    ),
    Diagnostic::new("fatal: '", Between::Anything, "' already exists"),
    Diagnostic::new(
        "fatal: a branch named '",
        Between::Anything,
        "' already exists",
    ),
    Diagnostic::new(
        "fatal: cannot remove a locked working tree;",
        Between::Nothing,
        "",
    ),
    Diagnostic::new(
        "fatal: cannot remove a locked working tree, lock reason: ",
        Between::Anything,
        "",
    ),
    Diagnostic::new(
        "fatal: '",
        Between::Anything,
        "' contains modified or untracked files, use --force to delete it",
    ),
    Diagnostic::new("fatal: '", Between::Anything, "' is a main working tree"),
];
/// A query reads a little of the repository.
pub const QUERY_TIMEOUT: Duration = Duration::from_secs(30);
/// Adding, removing or stashing writes or reads a whole tree, and runs hooks.
pub const TREE_TIMEOUT: Duration = Duration::from_secs(600);
const STASH_REF: &str = "refs/stash";
const BRANCH_REF_PREFIX: &str = "refs/heads/";
/// How `show-ref --verify --quiet` and `rev-parse --quiet --verify` say a ref
/// does not exist.
const MISSING_EXIT_CODE: i32 = 1;
const OPTION_PREFIX: char = '-';
const HOLDS_CONTROL: &str = "holds a control character";
const STATUS_SEPARATOR: char = '\0';
/// `XY ` before each path in `status --porcelain`.
const STATUS_CODE_WIDTH: usize = 3;
/// Status codes followed by a second path, the one the file came from.
const MOVED_CODES: [char; 2] = ['R', 'C'];
/// Every change, whatever the repository's config hides: each untracked
/// file rather than its directory, and changes inside submodules.
const STATUS_ARGS: [&str; 5] = [
    "--no-optional-locks",
    "status",
    "--porcelain",
    "--untracked-files=all",
    "--ignore-submodules=none",
];
const NUL_SEPARATED: &str = "-z";
const GREP: &str = "grep";
/// Whole fixed words in tracked text files, each hit as path, line number
/// and text separated by NUL, whatever the repository's config shows.
const GREP_WORDS_ARGS: [&str; 9] = [
    GREP,
    "--no-color",
    "--no-column",
    "--full-name",
    "-I",
    "-n",
    NUL_SEPARATED,
    "-w",
    "-F",
];
const GREP_PATTERN: &str = "-e";
/// Each branch `for-each-ref` lists and the ref it tracks, separated by NUL.
/// A pattern names every branch below it too.
const UPSTREAM_FORMAT: &str = "--format=%(refname)%00%(upstream)";
const UPSTREAM_SEPARATOR: char = '\0';
/// Stands on a line of its own before the tail of what git printed on
/// stderr, when some before it was cut.
const CUT_OFF: &str = "[cut off]";

#[derive(Debug, Error)]
pub enum GitError {
    #[error("git {command}: {source}")]
    Run {
        command: &'static str,
        #[source]
        source: ProcessError,
    },
    #[error("git {command} failed: {stderr}")]
    Failed {
        command: &'static str,
        stderr: String,
    },
    #[error("git {command} printed output that is not UTF-8")]
    Output { command: &'static str },
    #[error("git {command} printed more output than is kept")]
    CutOff { command: &'static str },
    #[error("a branch name cannot start with '-': {0}")]
    OptionLikeBranch(String),
    #[error("{0} names no commit")]
    NotACommit(String),
    #[error("git refuses the branch name: {0}")]
    InvalidBranch(String),
    #[error("git {command} refused: {stderr}")]
    Refused {
        command: &'static str,
        stderr: String,
    },
    #[error("stash {0} is no longer in the stash list")]
    StashMissing(String),
    #[error("git {command} printed {output:?} rather than a count")]
    Count {
        command: &'static str,
        output: String,
    },
}

impl GitError {
    /// Whether git refused a revision or a branch name it was given, rather
    /// than failing to read the repository or to run.
    pub fn is_bad_input(&self) -> bool {
        match self {
            Self::OptionLikeBranch(_) | Self::InvalidBranch(_) => true,
            Self::NotACommit(revision) => revision != HEAD,
            _ => false,
        }
    }

    /// Whether what git refused conflicts with what the repository holds: a
    /// `HEAD` with no commit yet, or a worktree refusal.
    pub fn is_conflict(&self) -> bool {
        match self {
            Self::Refused { .. } => true,
            Self::NotACommit(revision) => revision == HEAD,
            _ => false,
        }
    }

    /// Whether git never started because its process groups were stopped.
    pub fn is_stopped(&self) -> bool {
        matches!(
            self,
            Self::Run {
                source: ProcessError::Stopped,
                ..
            }
        )
    }

    /// Whether git never started because too many commands its process
    /// groups ran were still starting, running or left behind.
    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            Self::Run {
                source: ProcessError::Busy,
                ..
            }
        )
    }
}

/// How long the git commands a thread runs may take together, for tests that
/// check a budget covers them.
#[cfg(debug_assertions)]
pub mod recording {
    use std::cell::Cell;
    use std::time::Duration;

    thread_local! {
        static LONGEST: Cell<Option<Duration>> = const { Cell::new(None) };
    }

    /// Adds up the timeout of every git command this thread runs until it is
    /// dropped.
    #[must_use]
    pub struct Recording(());

    impl Recording {
        pub fn start() -> Self {
            LONGEST.set(Some(Duration::ZERO));
            Self(())
        }

        /// The longest the commands run so far may have taken together.
        pub fn longest(&self) -> Duration {
            LONGEST.get().unwrap_or_default()
        }
    }

    impl Drop for Recording {
        fn drop(&mut self) {
            LONGEST.set(None);
        }
    }

    pub(super) fn ran(timeout: Duration) {
        LONGEST.set(LONGEST.get().map(|longest| longest + timeout));
    }
}

/// Git, run in one directory.
#[derive(Debug, Clone, Copy)]
pub struct Git<'a> {
    dir: &'a Path,
    /// Runs each command in a process group of its own, tracked there.
    apart: Option<&'a ProcessGroups>,
    /// Never fetches an object a partial clone lacks from its promisor
    /// remote, nor asks the program the repository names for changed files.
    offline: bool,
}

impl<'a> Git<'a> {
    pub fn new(dir: &'a Path) -> Self {
        Self::apart(dir, None)
    }

    /// Git in `dir`, each command run as [`bounded_process::run_apart`]
    /// runs it, tracked in `groups`.
    pub fn apart(dir: &'a Path, groups: Option<&'a ProcessGroups>) -> Self {
        Self {
            dir,
            apart: groups,
            offline: false,
        }
    }

    /// Git in `dir` that reads only what the repository holds locally: an
    /// object a partial clone lacks reads as missing instead of being fetched,
    /// and no program of the repository's `core.fsmonitor` starts.
    pub fn offline(dir: &'a Path) -> Self {
        Self {
            offline: true,
            ..Self::new(dir)
        }
    }

    /// Git in `dir`, run as this one is.
    pub fn at<'b>(&self, dir: &'b Path) -> Git<'b>
    where
        'a: 'b,
    {
        Git {
            dir,
            apart: self.apart,
            offline: self.offline,
        }
    }

    /// Whether the checkout has changes another checkout would not see:
    /// staged, unstaged or untracked. Ignored files do not count.
    pub fn is_dirty(&self) -> Result<bool, GitError> {
        let status = self.output("status", &STATUS_ARGS, QUERY_TIMEOUT)?;
        Ok(!status.is_empty())
    }

    /// The paths [`Self::is_dirty`] counts, as git prints them relative to
    /// the checkout root, a renamed or copied file by its new name.
    pub fn changed_files(&self) -> Result<Vec<String>, GitError> {
        let mut args = STATUS_ARGS.to_vec();
        args.push(NUL_SEPARATED);
        let status = self.output("status", &args, QUERY_TIMEOUT)?;
        let mut entries = status.split(STATUS_SEPARATOR);
        let mut changed = Vec::new();
        while let Some(entry) = entries.next() {
            let Some((code, path)) = entry.split_at_checked(STATUS_CODE_WIDTH) else {
                continue;
            };
            if code.contains(MOVED_CODES) {
                entries.next();
            }
            changed.push(path.to_owned());
        }
        Ok(changed)
    }

    pub fn head(&self) -> Result<String, GitError> {
        self.commit(HEAD)
    }

    /// The commit `revision` names. `--quiet` makes git exit 1 for a
    /// revision that names none, and only a repository it cannot read fails
    /// otherwise.
    pub fn commit(&self, revision: &str) -> Result<String, GitError> {
        self.probe(
            "rev-parse",
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                &format!("{revision}^{{commit}}"),
            ],
        )?
        .ok_or_else(|| GitError::NotACommit(revision.to_owned()))
    }

    /// `name` as git stores it, refused when it cannot name a branch.
    pub fn branch_name(&self, name: &str) -> Result<String, GitError> {
        if name.starts_with(OPTION_PREFIX) {
            return Err(GitError::OptionLikeBranch(name.to_owned()));
        }
        // Git refuses these too, but its refusal then spans lines. It takes
        // the controls outside ASCII.
        if name.bytes().any(|byte| byte.is_ascii_control()) {
            return Err(GitError::InvalidBranch(format!("{name:?} {HOLDS_CONTROL}")));
        }
        self.output(
            "check-ref-format",
            &["check-ref-format", "--branch", name],
            QUERY_TIMEOUT,
        )
        .map_err(invalid_branch)
    }

    /// Each line of a tracked text file that holds one of `words` as a whole
    /// word, as its path, a NUL, its line number, a NUL and its text, in path
    /// order. Empty when no file holds any.
    pub fn grep_words(&self, words: &[&str]) -> Result<String, GitError> {
        let mut args = GREP_WORDS_ARGS.to_vec();
        for word in words {
            args.extend([GREP_PATTERN, word]);
        }
        let finished = self.run(GREP, &args, QUERY_TIMEOUT)?;
        match finished.status.code() {
            Some(0) => Ok(String::from_utf8_lossy(&finished.stdout).into_owned()),
            Some(MISSING_EXIT_CODE) => Ok(String::new()),
            _ => Err(failure(GREP, &finished)),
        }
    }

    pub fn has_branch(&self, name: &str) -> Result<bool, GitError> {
        let reference = format!("{BRANCH_REF_PREFIX}{name}");
        Ok(self
            .probe("show-ref", &["show-ref", "--verify", "--quiet", &reference])?
            .is_some())
    }

    /// The remote-tracking branch `branch` tracks, as a full ref, or `None`
    /// when it tracks none or does not exist.
    pub fn upstream_of(&self, branch: &str) -> Result<Option<String>, GitError> {
        let reference = format!("{BRANCH_REF_PREFIX}{branch}");
        let listed = self.output(
            "for-each-ref",
            &[
                "for-each-ref",
                UPSTREAM_FORMAT,
                "--end-of-options",
                &reference,
            ],
            QUERY_TIMEOUT,
        )?;
        Ok(listed
            .lines()
            .filter_map(|line| line.split_once(UPSTREAM_SEPARATOR))
            .find(|(name, _)| *name == reference)
            .map(|(_, upstream)| upstream)
            .filter(|upstream| !upstream.is_empty())
            .map(str::to_owned))
    }

    /// Adds a checkout at `path` on `branch`, starting the branch at `base`
    /// when it does not exist yet.
    pub fn add_worktree(&self, path: &Path, branch: &str, base: &str) -> Result<(), GitError> {
        if self.has_branch(branch)? {
            self.worktree_add(&[path.as_os_str(), branch.as_ref()])
        } else {
            self.add_worktree_on_new_branch(path, branch, base)
        }
    }

    pub fn add_worktree_on_new_branch(
        &self,
        path: &Path,
        branch: &str,
        base: &str,
    ) -> Result<(), GitError> {
        self.worktree_add(&[
            "-b".as_ref(),
            branch.as_ref(),
            path.as_os_str(),
            base.as_ref(),
        ])
    }

    fn worktree_add(&self, args: &[&OsStr]) -> Result<(), GitError> {
        let mut command: Vec<&OsStr> = vec!["worktree".as_ref(), "add".as_ref()];
        command.extend_from_slice(args);
        self.output("worktree add", &command, TREE_TIMEOUT)
            .map(drop)
            .map_err(refusal)
    }

    /// Removes the checkout at `path`, keeping its branch. `force` discards
    /// its uncommitted changes.
    pub fn remove_worktree(&self, path: &Path, force: bool) -> Result<(), GitError> {
        let mut args: Vec<&OsStr> = vec!["worktree".as_ref(), "remove".as_ref()];
        if force {
            args.push("--force".as_ref());
        }
        args.push(path.as_os_str());
        self.output("worktree remove", &args, TREE_TIMEOUT)
            .map(drop)
            .map_err(refusal)
    }

    /// Stashes every change, untracked files included, and returns the stash
    /// commit, or `None` when there was nothing to stash. Every checkout of
    /// the repository shares the stash.
    pub fn stash_push(&self, message: &str) -> Result<Option<String>, GitError> {
        let before = self.stash_top()?;
        self.output(
            "stash push",
            &["stash", "push", "--include-untracked", "--message", message],
            TREE_TIMEOUT,
        )?;
        Ok(self
            .stash_top()?
            .filter(|after| before.as_ref() != Some(after)))
    }

    pub fn stash_apply(&self, stash: &str) -> Result<(), GitError> {
        self.output("stash apply", &["stash", "apply", stash], TREE_TIMEOUT)
            .map(drop)
    }

    /// Drops `stash` from the stash list, wherever it sits in it by now.
    pub fn stash_drop(&self, stash: &str) -> Result<(), GitError> {
        let list = self.output(
            "stash list",
            &["stash", "list", "--format=%H"],
            QUERY_TIMEOUT,
        )?;
        let index = list
            .lines()
            .position(|line| line == stash)
            .ok_or_else(|| GitError::StashMissing(stash.to_owned()))?;
        self.output(
            "stash drop",
            &["stash", "drop", &format!("stash@{{{index}}}")],
            QUERY_TIMEOUT,
        )
        .map(drop)
    }

    /// Whether the commit `ancestor` is `descendant` or one it was built on.
    pub fn is_ancestor(&self, ancestor: &str, descendant: &str) -> Result<bool, GitError> {
        Ok(self
            .probe(
                "merge-base",
                &[
                    "merge-base",
                    "--is-ancestor",
                    "--end-of-options",
                    ancestor,
                    descendant,
                ],
            )?
            .is_some())
    }

    /// How many commits `to` has that `from` does not.
    pub fn commits_between(&self, from: &str, to: &str) -> Result<usize, GitError> {
        let output = self.output(
            "rev-list",
            &["rev-list", "--count", &format!("{from}..{to}")],
            QUERY_TIMEOUT,
        )?;
        output.parse().map_err(|_| GitError::Count {
            command: "rev-list",
            output,
        })
    }

    /// Moves the checked-out branch forward to `commit`, refusing anything
    /// but a fast-forward.
    pub fn fast_forward(&self, commit: &str) -> Result<(), GitError> {
        self.output(
            "merge",
            &["merge", "--ff-only", "--quiet", commit],
            TREE_TIMEOUT,
        )
        .map(drop)
    }

    /// Has the checked-out branch track `upstream`, a remote-tracking branch.
    pub fn set_upstream(&self, upstream: &str) -> Result<(), GitError> {
        self.output(
            "branch",
            &["branch", &format!("--set-upstream-to={upstream}")],
            QUERY_TIMEOUT,
        )
        .map(drop)
    }

    /// Stdout of a read-only command, decoded lossily: what a model reads of the repository,
    /// where output past what a command run apart keeps is cut rather than refused.
    pub fn read(&self, command: &'static str, args: &[&str]) -> Result<String, GitError> {
        let finished = self.run(command, args, QUERY_TIMEOUT)?;
        if !finished.status.success() {
            return Err(failure(command, &finished));
        }
        Ok(String::from_utf8_lossy(&finished.stdout)
            .trim_end()
            .to_owned())
    }

    fn stash_top(&self) -> Result<Option<String>, GitError> {
        self.probe(
            "rev-parse",
            &["rev-parse", "--quiet", "--verify", STASH_REF],
        )
    }

    /// Stdout of a command that has to succeed, without its final newline.
    fn output<S: AsRef<OsStr>>(
        &self,
        command: &'static str,
        args: &[S],
        timeout: Duration,
    ) -> Result<String, GitError> {
        let finished = self.run(command, args, timeout)?;
        if !finished.status.success() {
            return Err(failure(command, &finished));
        }
        text(command, finished)
    }

    /// Stdout of a check that exits 1 to say no.
    fn probe<S: AsRef<OsStr>>(
        &self,
        command: &'static str,
        args: &[S],
    ) -> Result<Option<String>, GitError> {
        let finished = self.run(command, args, QUERY_TIMEOUT)?;
        match finished.status.code() {
            Some(0) => text(command, finished).map(Some),
            Some(MISSING_EXIT_CODE) => Ok(None),
            _ => Err(failure(command, &finished)),
        }
    }

    fn run<S: AsRef<OsStr>>(
        &self,
        command: &'static str,
        args: &[S],
        timeout: Duration,
    ) -> Result<Finished, GitError> {
        #[cfg(debug_assertions)]
        recording::ran(timeout);
        let mut git = Command::new(GIT);
        git.arg("-C")
            .arg(self.dir)
            .env(TERMINAL_PROMPT_VAR, PROMPT_DISABLED);
        if self.offline {
            git.args(NO_FILE_MONITOR)
                .env(NO_LAZY_FETCH_VAR, LAZY_FETCH_DISABLED);
        }
        git.args(args);
        untranslated(&mut git);
        match self.apart {
            Some(groups) => bounded_process::run_apart(git, timeout, groups),
            None => bounded_process::run(&mut git, timeout),
        }
        .map_err(|source| GitError::Run { command, source })
    }
}

/// Pins only the messages to C, for git and for the hooks and filters it
/// starts. A set `LC_ALL` would override that, so its value goes to each
/// other category it covered instead.
fn untranslated(git: &mut Command) {
    git.env(MESSAGES_VAR, UNTRANSLATED).env_remove(LANGUAGE_VAR);
    if let Some(all) = env::var_os(ALL_VAR).filter(|all| !all.is_empty()) {
        git.env_remove(ALL_VAR);
        for category in OVERRIDDEN_CATEGORIES {
            git.env(category, &all);
        }
    }
}

/// A command that failed, with the tail of what it printed on stderr, where
/// the line git dies with is, and a line of its own before it when more than
/// whitespace was cut.
fn failure(command: &'static str, finished: &Finished) -> GitError {
    let tail = &finished.stderr_tail;
    let cut_before = finished.stderr_truncated || said_bytes(&finished.stderr) > said_bytes(tail);
    let said = String::from_utf8_lossy(tail.trim_ascii());
    let stderr = if cut_before {
        format!("{CUT_OFF}\n{said}")
    } else {
        said.into_owned()
    };
    GitError::Failed { command, stderr }
}

/// The bytes of `output` that are not whitespace.
fn said_bytes(output: &[u8]) -> usize {
    output
        .iter()
        .filter(|byte| !byte.is_ascii_whitespace())
        .count()
}

/// A `check-ref-format --branch` that failed because of the name.
fn invalid_branch(error: GitError) -> GitError {
    match error {
        GitError::Failed { stderr, .. } if NOT_A_BRANCH_NAME.is_in(&stderr) => {
            GitError::InvalidBranch(stderr)
        }
        error => error,
    }
}

/// A worktree command that failed because of what the repository holds.
fn refusal(error: GitError) -> GitError {
    match error {
        GitError::Failed { command, stderr }
            if WORKTREE_REFUSALS
                .iter()
                .any(|refusal| refusal.is_in(&stderr)) =>
        {
            GitError::Refused { command, stderr }
        }
        error => error,
    }
}

/// A line git dies with: `opens`, then what [`Between`] allows, then
/// `closes`, ending the line.
struct Diagnostic {
    opens: &'static str,
    between: Between,
    closes: &'static str,
}

/// What a [`Diagnostic`] takes between its opening and its close.
enum Between {
    Anything,
    Holding(&'static str),
    Nothing,
}

impl Diagnostic {
    const fn new(opens: &'static str, between: Between, closes: &'static str) -> Self {
        Self {
            opens,
            between,
            closes,
        }
    }

    /// Whether a line of `stderr` is this one, after any whitespace before
    /// it, such as a return or a space a hook left on the line git ends.
    fn is_in(&self, stderr: &str) -> bool {
        stderr.lines().any(|line| {
            line.trim_ascii_start()
                .strip_prefix(self.opens)
                .and_then(|rest| rest.strip_suffix(self.closes))
                .is_some_and(|between| match self.between {
                    Between::Anything => true,
                    Between::Holding(held) => between.contains(held),
                    Between::Nothing => between.is_empty(),
                })
        })
    }
}

/// The output of a command whose output is read, which must be whole.
/// Output a process the command left running held open still is: the
/// command wrote all its own before it exited.
fn text(command: &'static str, finished: Finished) -> Result<String, GitError> {
    if finished.stdout_truncated {
        return Err(GitError::CutOff { command });
    }
    String::from_utf8(finished.stdout)
        .map(|text| text.trim_end().to_owned())
        .map_err(|_| GitError::Output { command })
}

/// A repository with one commit, in a temporary directory.
#[cfg(test)]
pub(crate) mod fixture {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use tempfile::TempDir;

    use super::{GIT, Git};

    pub(crate) const TRACKED: &str = "tracked.txt";
    pub(crate) const UNTRACKED: &str = "notes.txt";
    pub(crate) const ORIGINAL: &str = "original\n";
    pub(crate) const EDITED: &str = "edited\n";

    pub(crate) struct Repository {
        temp: TempDir,
        pub(crate) root: PathBuf,
    }

    impl Repository {
        pub(crate) fn new() -> Self {
            let temp = TempDir::new().unwrap();
            let root = temp.path().canonicalize().unwrap().join("main");
            fs::create_dir(&root).unwrap();
            git(&root, &["init", "--quiet", "--initial-branch=main"]);
            git(&root, &["config", "user.email", "caudra@example.com"]);
            git(&root, &["config", "user.name", "Caudra"]);
            git(&root, &["config", "commit.gpgsign", "false"]);
            fs::write(root.join(TRACKED), ORIGINAL).unwrap();
            git(&root, &["add", TRACKED]);
            git(&root, &["commit", "--quiet", "--message", "initial"]);
            Self { temp, root }
        }

        pub(crate) fn git(&self) -> Git<'_> {
            Git::new(&self.root)
        }

        /// A path beside the repository, inside the same temporary directory.
        pub(crate) fn sibling(&self, name: &str) -> PathBuf {
            self.temp.path().canonicalize().unwrap().join(name)
        }

        pub(crate) fn edit(&self, root: &Path) {
            fs::write(root.join(TRACKED), EDITED).unwrap();
            fs::write(root.join(UNTRACKED), EDITED).unwrap();
        }
    }

    pub(crate) fn git(dir: &Path, args: &[&str]) {
        let status = Command::new(GIT)
            .arg("-C")
            .arg(dir)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    pub(crate) fn stashes(dir: &Path) -> usize {
        let output = Command::new(GIT)
            .arg("-C")
            .arg(dir)
            .args(["stash", "list"])
            .output()
            .unwrap();
        String::from_utf8(output.stdout).unwrap().lines().count()
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::collections::HashMap;
    #[cfg(unix)]
    use std::env;
    use std::fs;
    #[cfg(unix)]
    use std::fs::Permissions;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Command, ExitStatus};
    #[cfg(unix)]
    use std::time::Duration;

    #[cfg(unix)]
    use tempfile::TempDir;
    use test_case::test_case;

    use super::fixture::{EDITED, Repository, TRACKED, UNTRACKED, git};
    #[cfg(unix)]
    use super::{
        ALL_VAR, Between, LANGUAGE_VAR, MESSAGES_VAR, OVERRIDDEN_CATEGORIES, UNTRANSLATED,
        WORKTREE_REFUSALS, bounded_process,
    };
    use super::{
        CUT_OFF, Finished, GIT, Git, GitError, HOLDS_CONTROL, failure, invalid_branch, refusal,
        text,
    };
    use crate::bounded_process::{OUTPUT_LIMIT, STDERR_TAIL, stderr_tail_of};

    const BRANCH: &str = "feature/login";
    const STATUS: &str = "status";
    const PARTIAL: &[u8] = b"partial";
    const ALREADY_EXISTS: &str = "fatal: '/work/app.worktrees/login' already exists";
    const BRANCH_EXISTS: &str = "fatal: a branch named 'b' already exists";
    const STASH_MESSAGE: &str = "caudra: carry";
    const RENAMED: &str = "renamed.txt";
    const ODD_NAME: &str = " notes ü.txt";
    const MAIN_BRANCH: &str = "main";
    const SOURCE: &str = "source.txt";
    const SOURCE_LINES: &str = "one\ntwo\nthree\nfour\n";
    const COPIED: &str = "copied.txt";
    const CONFLICTED: &str = "both.txt";
    const OURS: &str = "ours\n";
    const THEIRS: &str = "theirs\n";
    const NEWLINE_NAME: &str = "two\nlines.txt";
    const SUBMODULE: &str = "vendor";
    const ALLOW_FILE_SUBMODULES: &str = "protocol.file.allow=always";
    const GIT_DIR: &str = ".git";
    const CONFIG_FILE: &str = "config";
    const BROKEN_CONFIG: &str = "[[[\n";
    const UNBORN: &str = "unborn";
    const TAKEN: &str = "login";
    const ELSEWHERE: &str = "elsewhere";
    const OTHER_BRANCH: &str = "feature/signup";
    const ORIGIN: &str = "origin";
    const UPSTREAM_REF: &str = "refs/remotes/origin/main";
    /// A pattern `for-each-ref` takes as naming [`BRANCH`] too.
    const BRANCH_PARENT: &str = "feature";
    #[cfg(unix)]
    const HOOKS_DIR: &str = "hooks";
    /// Set in the repository, so a hooks path in the user's config does not
    /// take the hook's place.
    #[cfg(unix)]
    const HOOKS_PATH_KEY: &str = "core.hooksPath";
    #[cfg(unix)]
    const POST_CHECKOUT: &str = "post-checkout";
    #[cfg(unix)]
    const LOCALE_CHILD_VAR: &str = "CAUDRA_TEST_GIT_LOCALE_RECORD";
    #[cfg(unix)]
    const LOCALE_TEST: &str =
        "worktree::git::tests::a_hook_git_starts_keeps_the_locale_but_for_messages";
    /// Any value: the hook only reports it, so it need not be installed.
    #[cfg(unix)]
    const USER_LOCALE: &str = "caudra_TEST.UTF-8";
    #[cfg(unix)]
    const RECORDED_ENV: &str = "hook.env";
    /// Far past the one test the child runs, so a git that hangs fails it.
    #[cfg(unix)]
    const LOCALE_CHILD_WITHIN: Duration = Duration::from_secs(120);
    /// What a hook prints before it fails: every word a refusal holds, but
    /// none in a line of git's.
    #[cfg(unix)]
    const HOOK_CHATTER_PREFIX: &str = "hook ";
    #[cfg(unix)]
    const HOOK_CHATTER_LINE: &str = "cache already exists";
    #[cfg(unix)]
    const EXECUTABLE: u32 = 0o755;
    #[cfg(unix)]
    const LS_FILES: &str = "ls-files";
    #[cfg(unix)]
    const MONITOR: &str = "monitor";
    #[cfg(unix)]
    const MONITOR_KEY: &str = "core.fsmonitor";
    #[cfg(unix)]
    const STARTED: &str = "started";

    #[test]
    fn a_fresh_commit_is_clean_and_an_edit_is_dirty() {
        let repository = Repository::new();
        assert!(!repository.git().is_dirty().unwrap());

        fs::write(repository.root.join(UNTRACKED), EDITED).unwrap();

        assert!(repository.git().is_dirty().unwrap());
    }

    #[test]
    fn changed_files_name_a_rename_once_and_keep_odd_names_whole() {
        let repository = Repository::new();
        git(&repository.root, &["mv", TRACKED, RENAMED]);
        fs::write(repository.root.join(ODD_NAME), EDITED).unwrap();

        let mut changed = repository.git().changed_files().unwrap();

        changed.sort();
        assert_eq!(changed, [ODD_NAME, RENAMED]);
    }

    /// A copy, a conflict left by a merge, and an untracked file whose name
    /// holds a newline, in a repository whose config hides untracked files.
    #[test]
    fn changed_files_name_copies_conflicts_and_hidden_untracked_files_whole() {
        let repository = Repository::new();
        let root = &repository.root;
        fs::write(root.join(SOURCE), SOURCE_LINES).unwrap();
        fs::write(root.join(CONFLICTED), EDITED).unwrap();
        git(root, &["add", SOURCE, CONFLICTED]);
        git(root, &["commit", "--quiet", "--message", "sources"]);
        git(root, &["checkout", "--quiet", "-b", BRANCH]);
        fs::write(root.join(CONFLICTED), THEIRS).unwrap();
        git(root, &["commit", "--quiet", "--all", "--message", "theirs"]);
        git(root, &["checkout", "--quiet", MAIN_BRANCH]);
        fs::write(root.join(CONFLICTED), OURS).unwrap();
        git(root, &["commit", "--quiet", "--all", "--message", "ours"]);
        let merged = Command::new(GIT)
            .arg("-C")
            .arg(root)
            .args(["merge", "--quiet", BRANCH])
            .output()
            .unwrap();
        assert!(!merged.status.success(), "the merge must leave a conflict");
        fs::copy(root.join(SOURCE), root.join(COPIED)).unwrap();
        fs::write(root.join(SOURCE), format!("{SOURCE_LINES}{EDITED}")).unwrap();
        git(root, &["add", SOURCE, COPIED]);
        fs::write(root.join(NEWLINE_NAME), EDITED).unwrap();
        git(root, &["config", "status.renames", "copies"]);
        git(root, &["config", "status.showUntrackedFiles", "no"]);

        let mut changed = repository.git().changed_files().unwrap();

        changed.sort();
        assert_eq!(changed, [CONFLICTED, COPIED, SOURCE, NEWLINE_NAME]);
    }

    #[test]
    fn changed_files_name_a_changed_submodule_though_the_config_hides_its_changes() {
        let repository = Repository::new();
        let library = Repository::new();
        let root = &repository.root;
        git(
            root,
            &[
                "-c",
                ALLOW_FILE_SUBMODULES,
                "submodule",
                "add",
                "--quiet",
                &library.root.to_string_lossy(),
                SUBMODULE,
            ],
        );
        git(root, &["commit", "--quiet", "--message", "submodule"]);
        fs::write(root.join(SUBMODULE).join(TRACKED), EDITED).unwrap();
        git(root, &["config", "diff.ignoreSubmodules", "all"]);

        assert_eq!(repository.git().changed_files().unwrap(), [SUBMODULE]);
    }

    #[test]
    fn an_untracked_file_counts_though_the_config_hides_untracked_files() {
        let repository = Repository::new();
        git(
            &repository.root,
            &["config", "status.showUntrackedFiles", "no"],
        );
        fs::write(repository.root.join(UNTRACKED), EDITED).unwrap();

        assert!(repository.git().is_dirty().unwrap());
    }

    #[test_case(BRANCH, true ; "nested_name")]
    #[test_case("-delete", false ; "option_like_name")]
    #[test_case("two words", false ; "space")]
    #[test_case("ends.lock", false ; "lock_suffix")]
    #[test_case("feature/a\u{80}b", true ; "control_outside_ascii")]
    fn branch_names_are_checked_by_git(name: &str, valid: bool) {
        let repository = Repository::new();

        match repository.git().branch_name(name) {
            Ok(_) => assert!(valid),
            Err(error) => assert!(!valid && error.is_bad_input(), "{error}"),
        }
    }

    /// Git refuses these too, but only a newline splits its refusal, so the
    /// refusal must be the one made before git runs.
    #[test_case("two\nwords" ; "newline")]
    #[test_case("tab\there" ; "tab")]
    #[test_case("del\u{7f}ete" ; "delete")]
    fn a_branch_name_with_a_control_character_is_refused_before_git(name: &str) {
        let repository = Repository::new();

        let error = repository.git().branch_name(name).unwrap_err();

        assert!(
            matches!(&error, GitError::InvalidBranch(why) if why.ends_with(HOLDS_CONTROL)),
            "{error}"
        );
    }

    #[test_case("no-such-revision" ; "unknown")]
    #[test_case("HEAD^{tree}" ; "a_tree")]
    fn a_revision_that_names_no_commit_is_bad_input(revision: &str) {
        let repository = Repository::new();

        let error = repository.git().commit(revision).unwrap_err();

        assert!(
            matches!(&error, GitError::NotACommit(named) if named == revision),
            "{error}"
        );
        assert!(error.is_bad_input());
    }

    #[test_case(|git| git.head().map(drop) ; "revision")]
    #[test_case(|git| git.branch_name(BRANCH).map(drop) ; "branch_name")]
    fn a_repository_git_cannot_read_is_neither_bad_input_nor_a_conflict(
        query: fn(Git<'_>) -> Result<(), GitError>,
    ) {
        let repository = Repository::new();
        fs::write(
            repository.root.join(GIT_DIR).join(CONFIG_FILE),
            BROKEN_CONFIG,
        )
        .unwrap();

        let error = query(repository.git()).unwrap_err();

        assert!(matches!(error, GitError::Failed { .. }), "{error}");
        assert!(!error.is_bad_input() && !error.is_conflict(), "{error}");
    }

    #[test]
    fn a_head_with_no_commit_yet_is_a_conflict() {
        let repository = Repository::new();
        let unborn = repository.sibling(UNBORN);
        fs::create_dir(&unborn).unwrap();
        git(&unborn, &["init", "--quiet"]);

        let error = Git::new(&unborn).head().unwrap_err();

        assert!(error.is_conflict() && !error.is_bad_input(), "{error}");
    }

    #[test_case(MAIN_BRANCH, ELSEWHERE ; "branch_checked_out_elsewhere")]
    #[test_case(BRANCH, TAKEN ; "path_taken")]
    fn a_worktree_the_repository_already_holds_is_refused(branch: &str, path: &str) {
        let repository = Repository::new();
        let head = repository.git().head().unwrap();
        let taken = repository.sibling(TAKEN);
        repository
            .git()
            .add_worktree(&taken, OTHER_BRANCH, &head)
            .unwrap();

        let error = repository
            .git()
            .add_worktree(&repository.sibling(path), branch, &head)
            .unwrap_err();

        assert!(matches!(error, GitError::Refused { .. }), "{error}");
        assert!(error.is_conflict(), "{error}");
    }

    /// A hook that fails makes `worktree add` fail without refusing anything
    /// the repository holds, though what it printed holds every word of a
    /// refusal.
    #[cfg(unix)]
    #[test]
    fn a_worktree_git_fails_to_add_is_not_a_conflict() {
        let repository = Repository::new();
        let head = repository.git().head().unwrap();
        let chatter: String = WORKTREE_REFUSALS
            .iter()
            .map(|refusal| {
                let between = match refusal.between {
                    Between::Anything => BRANCH,
                    Between::Holding(held) => held,
                    Between::Nothing => "",
                };
                format!(
                    "{HOOK_CHATTER_PREFIX}{}{between}{}\n",
                    refusal.opens, refusal.closes
                )
            })
            .collect();
        post_checkout(
            &repository,
            &format!(
                "#!/bin/sh\ncat >&2 <<'CHATTER'\n{chatter}{HOOK_CHATTER_LINE}\nCHATTER\nexit 1\n"
            ),
        );

        let error = repository
            .git()
            .add_worktree(&repository.sibling(TAKEN), BRANCH, &head)
            .unwrap_err();

        assert!(matches!(error, GitError::Failed { .. }), "{error}");
        assert!(!error.is_conflict() && !error.is_bad_input(), "{error}");
    }

    #[test_case("Preparing worktree (new branch 'login')\nfatal: '../login' already exists", true ; "a_path_git_finds")]
    #[test_case("fatal: a branch named 'login' already exists", true ; "a_branch_git_finds")]
    #[test_case("fatal: 'main' is already used by worktree at '/work/main'", true ; "a_branch_in_use")]
    #[test_case("fatal: cannot remove a locked working tree, lock reason: why\nuse 'remove -f -f' to override or unlock first", true ; "a_lock")]
    #[test_case("fatal: cannot remove a locked working tree;\nuse 'remove -f -f' to override or unlock first", true ; "a_lock_without_a_reason")]
    #[test_case("fatal: cannot remove a locked working treehouse cache", false ; "a_longer_word")]
    #[test_case("fatal: cannot remove a locked working tree: busy", false ; "another_ending")]
    #[test_case("fatal: cannot remove a locked working tree; or so a hook says", false ; "words_after_the_lock")]
    #[test_case("fatal: could not create leading directories of '/work/x' already exists/login'", false ; "a_path_holding_the_words")]
    #[test_case("warning: '../login' already exists", false ; "a_warning")]
    #[test_case("fatal: 'login' could not be checked out at '/work/login'", false ; "another_message_quoting_the_same")]
    #[test_case("fatal: '../login' already exists, a hook says", false ; "words_after_them")]
    fn only_a_line_git_dies_with_refuses_a_worktree(stderr: &str, refused: bool) {
        let error = refusal(GitError::Failed {
            command: "worktree add",
            stderr: stderr.to_owned(),
        });

        assert_eq!(
            matches!(error, GitError::Refused { .. }),
            refused,
            "{error}"
        );
    }

    #[test_case("fatal: 'two words' is not a valid branch name", true ; "the_name")]
    #[test_case("fatal: bad config line 1 in file /work/x' is not a valid branch name", false ; "a_path_holding_the_words")]
    #[test_case("hook fatal: 'two words' is not a valid branch name", false ; "words_before_them")]
    fn only_a_line_git_dies_with_refuses_a_branch_name(stderr: &str, refused: bool) {
        let error = invalid_branch(GitError::Failed {
            command: "check-ref-format",
            stderr: stderr.to_owned(),
        });

        assert_eq!(
            matches!(error, GitError::InvalidBranch(_)),
            refused,
            "{error}"
        );
    }

    /// Installs `script` as the repository's `post-checkout` hook.
    #[cfg(unix)]
    fn post_checkout(repository: &Repository, script: &str) {
        let hooks = repository.root.join(GIT_DIR).join(HOOKS_DIR);
        fs::create_dir_all(&hooks).unwrap();
        git(
            &repository.root,
            &["config", HOOKS_PATH_KEY, &hooks.to_string_lossy()],
        );
        let hook = hooks.join(POST_CHECKOUT);
        fs::write(&hook, script).unwrap();
        fs::set_permissions(&hook, Permissions::from_mode(EXECUTABLE)).unwrap();
    }

    /// The repository names the program, so whoever may write its files would
    /// choose what an unprompted read starts.
    #[cfg(unix)]
    #[test_case(false => true ; "a_plain_one")]
    #[test_case(true => false ; "an_offline_one")]
    fn a_read_starts_the_file_monitor_of_the_repository(offline: bool) -> bool {
        let repository = Repository::new();
        let root = &repository.root;
        let started = repository.sibling(STARTED);
        let monitor = repository.sibling(MONITOR);
        fs::write(
            &monitor,
            format!("#!/bin/sh\n: > '{}'\n", started.display()),
        )
        .unwrap();
        fs::set_permissions(&monitor, Permissions::from_mode(EXECUTABLE)).unwrap();
        git(root, &["config", MONITOR_KEY, &monitor.to_string_lossy()]);
        let reader = if offline {
            Git::offline(root)
        } else {
            repository.git()
        };

        reader.read(LS_FILES, &[LS_FILES]).unwrap();

        started.exists()
    }

    /// A hook git starts, here under a user's `LC_ALL` and `LANGUAGE`, sees
    /// only its messages in C and every other category as the user set it.
    /// The copy of this test that `LOCALE_CHILD_VAR` names runs with them
    /// set, since a test cannot change its own environment, and its hook
    /// writes what it sees to the file that variable holds.
    #[cfg(unix)]
    #[test]
    fn a_hook_git_starts_keeps_the_locale_but_for_messages() {
        if env::var_os(LOCALE_CHILD_VAR).is_some() {
            let repository = Repository::new();
            let head = repository.git().head().unwrap();
            post_checkout(
                &repository,
                &format!("#!/bin/sh\nenv > \"${LOCALE_CHILD_VAR}\"\n"),
            );
            repository
                .git()
                .add_worktree(&repository.sibling(TAKEN), BRANCH, &head)
                .unwrap();
            return;
        }
        let temp = TempDir::new().unwrap();
        let recorded = temp.path().join(RECORDED_ENV);
        let child = bounded_process::run(
            Command::new(env::current_exe().unwrap())
                .args(["--exact", LOCALE_TEST, "--nocapture"])
                .env(LOCALE_CHILD_VAR, &recorded)
                .env(ALL_VAR, USER_LOCALE)
                .env(LANGUAGE_VAR, USER_LOCALE),
            LOCALE_CHILD_WITHIN,
        )
        .unwrap();
        assert!(
            child.status.success(),
            "{}",
            String::from_utf8_lossy(&child.stdout)
        );

        let seen: HashMap<String, String> = fs::read_to_string(&recorded)
            .unwrap()
            .lines()
            .filter_map(|line| line.split_once('='))
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect();

        assert_eq!(
            seen.get(MESSAGES_VAR).map(String::as_str),
            Some(UNTRANSLATED)
        );
        for category in OVERRIDDEN_CATEGORIES {
            assert_eq!(
                seen.get(category).map(String::as_str),
                Some(USER_LOCALE),
                "{category}"
            );
        }
        assert!(!seen.contains_key(ALL_VAR), "{seen:?}");
        assert!(!seen.contains_key(LANGUAGE_VAR), "{seen:?}");
    }

    #[test]
    fn a_worktree_starts_a_new_branch_at_the_base_and_keeps_it_when_removed() {
        let repository = Repository::new();
        let head = repository.git().head().unwrap();
        let path = repository.sibling("login");

        repository.git().add_worktree(&path, BRANCH, &head).unwrap();

        assert_eq!(Git::new(&path).head().unwrap(), head);
        repository.git().remove_worktree(&path, false).unwrap();
        assert!(!path.exists());
        assert!(repository.git().has_branch(BRANCH).unwrap());
    }

    #[test]
    fn an_existing_branch_is_checked_out_rather_than_recreated() {
        let repository = Repository::new();
        let head = repository.git().head().unwrap();
        git(&repository.root, &["branch", BRANCH]);
        git(
            &repository.root,
            &["commit", "--quiet", "--allow-empty", "--message", "later"],
        );
        let path = repository.sibling("login");

        repository
            .git()
            .add_worktree(&path, BRANCH, &repository.git().head().unwrap())
            .unwrap();

        assert_eq!(Git::new(&path).head().unwrap(), head);
    }

    #[test]
    fn a_new_branch_worktree_refuses_a_branch_that_exists() {
        let repository = Repository::new();
        git(&repository.root, &["branch", BRANCH]);
        let path = repository.sibling(TAKEN);

        let error = repository
            .git()
            .add_worktree_on_new_branch(&path, BRANCH, &repository.git().head().unwrap())
            .unwrap_err();

        assert!(matches!(error, GitError::Refused { .. }), "{error}");
        assert!(error.is_conflict(), "{error}");
        assert!(!path.exists());
    }

    #[test]
    fn a_branch_names_only_the_upstream_it_tracks_itself() {
        let repository = Repository::new();
        let root = &repository.root;
        git(root, &["remote", "add", ORIGIN, ELSEWHERE]);
        git(root, &["update-ref", UPSTREAM_REF, MAIN_BRANCH]);
        git(root, &["branch", OTHER_BRANCH]);
        git(root, &["branch", BRANCH]);
        git(root, &["branch", "--set-upstream-to", UPSTREAM_REF, BRANCH]);
        let git = repository.git();

        assert_eq!(
            git.upstream_of(BRANCH).unwrap().as_deref(),
            Some(UPSTREAM_REF)
        );
        assert_eq!(git.upstream_of(OTHER_BRANCH).unwrap(), None);
        assert_eq!(git.upstream_of(BRANCH_PARENT).unwrap(), None);
        assert_eq!(git.upstream_of(UNBORN).unwrap(), None);
    }

    #[test]
    fn a_dirty_worktree_is_removed_only_by_force() {
        let repository = Repository::new();
        let head = repository.git().head().unwrap();
        let path = repository.sibling("login");
        repository.git().add_worktree(&path, BRANCH, &head).unwrap();
        fs::write(path.join(UNTRACKED), EDITED).unwrap();

        assert!(matches!(
            repository.git().remove_worktree(&path, false),
            Err(GitError::Refused { .. })
        ));
        repository.git().remove_worktree(&path, true).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn stashed_changes_carry_into_another_checkout_and_leave_the_list() {
        let repository = Repository::new();
        let head = repository.git().head().unwrap();
        let path = repository.sibling("login");
        repository.git().add_worktree(&path, BRANCH, &head).unwrap();
        repository.edit(&repository.root);

        let stash = repository.git().stash_push(STASH_MESSAGE).unwrap().unwrap();
        Git::new(&path).stash_apply(&stash).unwrap();
        repository.git().stash_drop(&stash).unwrap();

        assert!(!repository.git().is_dirty().unwrap());
        assert_eq!(fs::read_to_string(path.join(TRACKED)).unwrap(), EDITED);
        assert_eq!(fs::read_to_string(path.join(UNTRACKED)).unwrap(), EDITED);
        assert!(matches!(
            repository.git().stash_drop(&stash),
            Err(GitError::StashMissing(_))
        ));
    }

    #[test]
    fn a_branch_ahead_fast_forwards_and_a_diverged_one_does_not() {
        let repository = Repository::new();
        let base = repository.git().head().unwrap();
        let path = repository.sibling("login");
        repository.git().add_worktree(&path, BRANCH, &base).unwrap();
        git(
            &path,
            &["commit", "--quiet", "--allow-empty", "--message", "ahead"],
        );
        let ahead = Git::new(&path).head().unwrap();

        assert!(repository.git().is_ancestor(&base, &ahead).unwrap());
        assert!(!repository.git().is_ancestor(&ahead, &base).unwrap());
        assert_eq!(repository.git().commits_between(&base, &ahead).unwrap(), 1);
        repository.git().fast_forward(&ahead).unwrap();
        assert_eq!(repository.git().head().unwrap(), ahead);

        git(
            &repository.root,
            &["commit", "--quiet", "--allow-empty", "--message", "main"],
        );
        git(
            &path,
            &["commit", "--quiet", "--allow-empty", "--message", "branch"],
        );
        let main = repository.git().head().unwrap();

        assert!(matches!(
            repository
                .git()
                .fast_forward(&Git::new(&path).head().unwrap()),
            Err(GitError::Failed { .. })
        ));
        assert_eq!(repository.git().head().unwrap(), main);
    }

    #[test]
    fn a_clean_checkout_has_nothing_to_stash() {
        let repository = Repository::new();

        assert_eq!(repository.git().stash_push(STASH_MESSAGE).unwrap(), None);
    }

    /// Output that was cut off is not read as if whole, and an error that
    /// shows what git said marks it as cut off.
    #[test]
    fn output_cut_off_is_not_read_and_its_error_says_so() {
        let finished = Finished {
            status: ExitStatus::default(),
            stdout: PARTIAL.to_vec(),
            stderr: PARTIAL.to_vec(),
            stdout_truncated: true,
            stderr_truncated: true,
            stderr_tail: PARTIAL.to_vec(),
            output_held_open: false,
        };

        let failed = failure(STATUS, &finished);
        let read = text(STATUS, finished);

        assert!(matches!(read, Err(GitError::CutOff { .. })), "{read:?}");
        assert!(
            matches!(&failed, GitError::Failed { stderr, .. } if stderr.starts_with(CUT_OFF)),
            "{failed}"
        );
    }

    /// Output a process git left running held open once git exited is read
    /// as git's whole output.
    #[test]
    fn output_held_open_past_the_exit_is_read_whole() {
        let finished = Finished {
            status: ExitStatus::default(),
            stdout: PARTIAL.to_vec(),
            stderr: Vec::new(),
            stdout_truncated: false,
            stderr_truncated: false,
            stderr_tail: Vec::new(),
            output_held_open: true,
        };

        assert_eq!(text(STATUS, finished).unwrap().as_bytes(), PARTIAL);
    }

    /// A failure keeps the tail of what git printed, where it says why, with
    /// a line of its own before it where some was cut, so the refusal is
    /// still told, even once git printed past the output limit.
    #[test_case(STDERR_TAIL ; "chatter_before_it_cut")]
    #[test_case(OUTPUT_LIMIT ; "past_the_output_limit")]
    fn a_refusal_cut_short_is_still_a_refusal(chatter: usize) {
        let mut printed = vec![b'x'; chatter];
        printed.push(b'\n');
        printed.extend_from_slice(ALREADY_EXISTS.as_bytes());
        let finished = Finished {
            status: ExitStatus::default(),
            stdout: Vec::new(),
            stderr: printed[..printed.len().min(OUTPUT_LIMIT)].to_vec(),
            stdout_truncated: false,
            stderr_truncated: printed.len() > OUTPUT_LIMIT,
            stderr_tail: printed[printed.len() - STDERR_TAIL..].to_vec(),
            output_held_open: false,
        };

        let refused = refusal(failure(STATUS, &finished));

        let GitError::Refused { stderr, .. } = &refused else {
            panic!("{refused:?}");
        };
        assert_eq!(stderr.lines().next(), Some(CUT_OFF), "{stderr}");
        assert_eq!(stderr.lines().last(), Some(ALREADY_EXISTS), "{stderr}");
        assert!(stderr.len() <= CUT_OFF.len() + 1 + STDERR_TAIL);
    }

    /// A refusal git says once chatter has filled the tail, the line break
    /// that ends the chatter written on its own, is still a conflict.
    #[test]
    fn a_refusal_after_a_line_break_written_alone_is_still_a_conflict() {
        let chatter = vec![b'x'; STDERR_TAIL];
        let said = format!("{ALREADY_EXISTS}\n");
        let reads: [&[u8]; 3] = [&chatter, b"\n", said.as_bytes()];
        let finished = Finished {
            status: ExitStatus::default(),
            stdout: Vec::new(),
            stderr: reads.concat(),
            stdout_truncated: false,
            stderr_truncated: false,
            stderr_tail: stderr_tail_of(&reads),
            output_held_open: false,
        };

        let refused = refusal(failure(STATUS, &finished));

        assert!(refused.is_conflict(), "{refused:?}");
    }

    /// A refusal that whitespace written before it, on the same line, sets
    /// apart from where the line starts is still a conflict.
    #[test_case(&[b"x\n", b"\n\r"] ; "after_a_return")]
    #[test_case(&[b"x\n", b" "] ; "after_a_space")]
    fn a_refusal_with_whitespace_before_it_is_still_a_conflict(before: &[&[u8]]) {
        let said = format!("{BRANCH_EXISTS}\n");
        let reads = [before, &[said.as_bytes()]].concat();
        let finished = Finished {
            status: ExitStatus::default(),
            stdout: Vec::new(),
            stderr: reads.concat(),
            stdout_truncated: false,
            stderr_truncated: false,
            stderr_tail: stderr_tail_of(&reads),
            output_held_open: false,
        };

        let refused = refusal(failure(STATUS, &finished));

        assert!(refused.is_conflict(), "{refused:?}");
    }
}
