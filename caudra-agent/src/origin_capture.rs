//! Credits the commits and linked worktrees a session's shell commands make to that session. From
//! git 2.54 the commands get a hook through `GIT_CONFIG_*`, which runs beside the repository's own
//! hooks. Older git ignores such a hook, so Caudra reads the worktree's HEAD reflog around each
//! command instead, and the repository's linked worktrees around a command that names
//! `worktree add`. That misses what a command does in other repositories, and worktrees a script
//! adds without those words.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use caudra_storage::StateDir;
use caudra_storage::checkout::{self, CheckoutMember, RepositoryKey};
use caudra_storage::id::SessionId;
use caudra_storage::origin_spool::{OriginSpool, SpoolEvent};

/// Names the session in every local command it runs, which `caudra message send --to-session`
/// takes, and which the commit hook reads.
pub const SESSION_VARIABLE: &str = "CAUDRA_SESSION_ID";
const SPOOL_VARIABLE: &str = "CAUDRA_COMMIT_SPOOL";
const CWD_VARIABLE: &str = "CAUDRA_ORIGIN_CWD";
const CONFIG_COUNT_VARIABLE: &str = "GIT_CONFIG_COUNT";
const CONFIG_KEY_PREFIX: &str = "GIT_CONFIG_KEY_";
const CONFIG_VALUE_PREFIX: &str = "GIT_CONFIG_VALUE_";
const HOOK_COMMAND_KEY: &str = "hook.caudra-origin.command";
const HOOK_EVENT_KEY: &str = "hook.caudra-origin.event";
const HOOK_EVENTS: [&str; 4] = ["post-commit", "post-merge", "post-rewrite", "post-checkout"];
const CONFIG_HOOKS_SINCE: (u32, u32) = (2, 54);
const GIT: &str = "git";
const VERSION_PREFIX: &str = "git version ";
const WORKTREE_WORD: &str = "worktree";
const ADD_WORD: &str = "add";
const HEAD_LOG: &str = "logs/HEAD";
const AMEND: &str = "commit (amend)";
const MERGE_ACTION: &str = "commit (merge)";
const REAL_MERGE: &str = ": Merge made by ";
/// Actions that write one commit, which may copy another: a cherry-pick or a rebase step does.
const WRITE_ACTIONS: &[&str] = &["commit", "commit (initial)", "cherry-pick", "revert"];
const REBASE_WORD: &str = "rebase";
/// The steps of `rebase` and `rebase -i` that write a commit.
const REBASE_COMMIT_STEPS: &[&str] = &[
    "(pick)",
    "(reword)",
    "(edit)",
    "(squash)",
    "(fixup)",
    "(continue)",
];
/// Author email, author time and subject, which a cherry-pick and a rebase keep.
const IDENTITY_FORMAT: &str = "--format=%H%x09%ae%x09%at%x09%s";
const WRITTEN_FORMAT: &str = "--format=%H%x09%ct%x09%ae%x09%at%x09%s";
/// Seconds a commit's time may trail the clock reading taken before its command.
const CLOCK_SLACK_SECONDS: u64 = 1;

/// How commits are caught, decided once per process by the git on `PATH`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Capture {
    Hooks,
    Reflog,
}

fn capture() -> Option<Capture> {
    static CAPTURE: OnceLock<Option<Capture>> = OnceLock::new();
    *CAPTURE.get_or_init(|| {
        let output = Command::new(GIT).arg("version").output().ok()?;
        let capture =
            if git_version(&String::from_utf8_lossy(&output.stdout))? >= CONFIG_HOOKS_SINCE {
                Capture::Hooks
            } else {
                Capture::Reflog
            };
        tracing::debug!(?capture, "origin capture");
        Some(capture)
    })
}

/// `git version 2.45.1.windows.1` and `git version 2.39.3 (Apple Git-145)` read as their major
/// and minor numbers.
fn git_version(output: &str) -> Option<(u32, u32)> {
    let mut numbers = output
        .trim()
        .strip_prefix(VERSION_PREFIX)?
        .split(['.', ' '])
        .map(str::parse);
    Some((numbers.next()?.ok()?, numbers.next()?.ok()?))
}

/// One session's origin capture for its local shell commands.
pub struct OriginCapture {
    spool: OriginSpool,
    session: SessionId,
    /// Where the session works, which the worktrees it adds are credited as added in.
    cwd: PathBuf,
    capture: Capture,
}

impl OriginCapture {
    /// `None` without git, or when the spool cannot be set up, which only costs attribution.
    pub fn new(state: &StateDir, session: SessionId, cwd: PathBuf) -> Option<Self> {
        Self::with_capture(state, session, cwd, capture()?)
    }

    fn with_capture(
        state: &StateDir,
        session: SessionId,
        cwd: PathBuf,
        capture: Capture,
    ) -> Option<Self> {
        let spool = OriginSpool::new(state);
        if let Err(error) = spool.install() {
            tracing::warn!(%error, "origin capture unavailable: cannot set up the spool");
            return None;
        }
        Some(Self {
            spool,
            session,
            cwd,
            capture,
        })
    }

    /// Adds the hook to `overlay` after any `GIT_CONFIG_*` entries it already holds.
    pub fn extend_overlay(&self, overlay: &mut Vec<(String, OsString)>) {
        if self.capture != Capture::Hooks {
            return;
        }
        let Some(first) = config_count(overlay) else {
            tracing::warn!("origin capture skipped: {CONFIG_COUNT_VARIABLE} is not a number");
            return;
        };
        let recorder = shell_quote(&self.spool.recorder().to_string_lossy());
        let hook = (
            HOOK_COMMAND_KEY,
            format!("test -x {recorder} && {recorder}"),
        );
        let events = HOOK_EVENTS.map(|event| (HOOK_EVENT_KEY, event.to_owned()));
        push_git_config(overlay, first, [hook].into_iter().chain(events));
        overlay.push((SESSION_VARIABLE.to_owned(), self.session.to_string().into()));
        overlay.push((
            SPOOL_VARIABLE.to_owned(),
            self.spool.pending().into_os_string(),
        ));
        overlay.push((CWD_VARIABLE.to_owned(), self.cwd.clone().into_os_string()));
    }

    /// Notes where `workdir`'s HEAD reflog ends, and the repository's linked worktrees when
    /// `command` adds one, so [`ReflogWatch::finish`] can read what the command added. `None`
    /// where hooks catch commits or `workdir` is no git worktree.
    pub fn watch(&self, workdir: &Path, command: &str) -> Option<ReflogWatch> {
        if self.capture != Capture::Reflog {
            return None;
        }
        let output = git(workdir, &["rev-parse", "--git-dir", "--git-common-dir"]).ok()?;
        let text = String::from_utf8(output.stdout).ok()?;
        let mut lines = text.lines().map(|line| workdir.join(line));
        let log = lines.next()?.join(HEAD_LOG);
        let repository = lines.next()?.canonicalize().ok()?;
        let start = log.metadata().map_or(0, |metadata| metadata.len());
        let checkouts = adds_worktree(command)
            .then(|| checkout::discover(workdir))
            .flatten()
            .map(|found| {
                let linked = linked_members(&found.repository)
                    .map(|member| member.root)
                    .collect();
                (found.repository, linked)
            });
        Some(ReflogWatch {
            started: unix_seconds(),
            spool: self.spool.clone(),
            session: self.session,
            cwd: self.cwd.clone(),
            workdir: workdir.to_owned(),
            repository,
            log,
            start,
            checkouts,
        })
    }
}

/// Whether `command` names `worktree add`, as `git -C <dir> worktree add <path>` does.
fn adds_worktree(command: &str) -> bool {
    command
        .split_whitespace()
        .skip_while(|word| *word != WORKTREE_WORD)
        .any(|word| word == ADD_WORD)
}

/// Gives the git commands that `overlay` reaches `settings`, as the `GIT_CONFIG_*` entries from
/// the index `first` on.
pub fn push_git_config(
    overlay: &mut Vec<(String, OsString)>,
    first: usize,
    settings: impl IntoIterator<Item = (&'static str, impl Into<OsString>)>,
) {
    let mut count = first;
    for (key, value) in settings {
        overlay.push((format!("{CONFIG_KEY_PREFIX}{count}"), key.into()));
        overlay.push((format!("{CONFIG_VALUE_PREFIX}{count}"), value.into()));
        count += 1;
    }
    overlay.push((CONFIG_COUNT_VARIABLE.to_owned(), count.to_string().into()));
}

/// The index the next `GIT_CONFIG_*` entry takes, `None` when the overlay's count is no number.
fn config_count(overlay: &[(String, OsString)]) -> Option<usize> {
    match overlay
        .iter()
        .rev()
        .find(|(name, _)| name == CONFIG_COUNT_VARIABLE)
    {
        Some((_, value)) => value.to_str()?.trim().parse().ok(),
        None => Some(0),
    }
}

/// The linked worktrees git records for `repository` that still exist.
fn linked_members(repository: &RepositoryKey) -> impl Iterator<Item = CheckoutMember> {
    checkout::members(repository)
        .into_iter()
        .filter(|member| member.admin.is_some() && !member.prunable)
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

fn git(workdir: &Path, args: &[&str]) -> io::Result<Output> {
    let output = Command::new(GIT)
        .arg("-C")
        .arg(workdir)
        .args(args)
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(String::from_utf8_lossy(&output.stderr)));
    }
    Ok(output)
}

/// A worktree's HEAD reflog as it stood before a command.
pub struct ReflogWatch {
    started: u64,
    spool: OriginSpool,
    session: SessionId,
    cwd: PathBuf,
    workdir: PathBuf,
    repository: PathBuf,
    log: PathBuf,
    start: u64,
    /// The repository's linked worktrees before a command that adds one.
    checkouts: Option<(RepositoryKey, HashSet<PathBuf>)>,
}

impl ReflogWatch {
    /// Spools the commits the reflog gained and the linked worktrees the repository gained since
    /// [`OriginCapture::watch`].
    pub fn finish(self) {
        let mut events = self.worktrees_added();
        match self.commits_added() {
            Ok(commits) => events.extend(commits),
            Err(error) => {
                tracing::warn!(%error, workdir = %self.workdir.display(), "origin capture failed");
            }
        }
        if let Err(error) = self.spool.write(&events) {
            tracing::warn!(%error, workdir = %self.workdir.display(), "origin capture failed");
        }
    }

    /// The linked worktrees git added while the command ran, each at the time git wrote it.
    fn worktrees_added(&self) -> Vec<SpoolEvent> {
        let Some((repository, before)) = &self.checkouts else {
            return Vec::new();
        };
        linked_members(repository)
            .filter(|member| !before.contains(&member.root))
            .filter_map(|member| {
                let created = member
                    .added(repository)?
                    .duration_since(UNIX_EPOCH)
                    .ok()?
                    .as_secs();
                (created + CLOCK_SLACK_SECONDS >= self.started).then(|| SpoolEvent::WorktreeAdded {
                    session: self.session,
                    repository: self.repository.clone(),
                    root: member.root,
                    created,
                    added_in: Some(self.cwd.clone()),
                })
            })
            .collect()
    }

    fn commits_added(&self) -> io::Result<Vec<SpoolEvent>> {
        let mut file = File::open(&self.log)?;
        if file.metadata()?.len() <= self.start {
            return Ok(Vec::new());
        }
        file.seek(SeekFrom::Start(self.start))?;
        let mut added = String::new();
        file.read_to_string(&mut added)?;
        let entries: Vec<_> = added.lines().filter_map(ReflogEntry::parse).collect();
        self.events(&entries)
    }

    fn events(&self, entries: &[ReflogEntry]) -> io::Result<Vec<SpoolEvent>> {
        let written: Vec<&str> = entries
            .iter()
            .filter(|entry| entry.kind() == EntryKind::Written)
            .map(|entry| entry.new.as_str())
            .collect();
        let sources = if written.is_empty() {
            HashMap::new()
        } else {
            self.sources(&written)?
        };
        Ok(entries
            .iter()
            .filter_map(|entry| match entry.kind() {
                EntryKind::Merged => Some(self.made(&entry.new)),
                EntryKind::Amended => Some(self.rewritten(&entry.old, &entry.new)),
                EntryKind::Written => match sources.get(&entry.new)? {
                    Source::Copied(old) => Some(self.rewritten(old, &entry.new)),
                    Source::New => Some(self.made(&entry.new)),
                    Source::Kept => None,
                },
                EntryKind::Other => None,
            })
            .collect())
    }

    /// Where each of `written` came from: a commit with its author and subject that the
    /// repository already had, nothing, or the commit itself when a step only moved HEAD to it.
    fn sources(&self, written: &[&str]) -> io::Result<HashMap<String, Source>> {
        let lines = |args: &[&str]| -> io::Result<String> {
            Ok(String::from_utf8_lossy(&git(&self.workdir, args)?.stdout).into_owned())
        };
        let mut show = vec!["show", "-s", WRITTEN_FORMAT];
        show.extend_from_slice(written);
        let shown = lines(&show)?;
        let commits: Vec<(&str, u64, &str)> = shown
            .lines()
            .filter_map(|line| {
                let mut fields = line.splitn(3, '\t');
                let commit = fields.next()?;
                let committed = fields.next()?.parse().ok()?;
                Some((commit, committed, fields.next()?))
            })
            .collect();
        let Some(earliest) = commits
            .iter()
            .filter_map(|(_, _, identity)| identity.split('\t').nth(1)?.parse::<u64>().ok())
            .min()
        else {
            return Ok(HashMap::new());
        };
        let since = format!("--since=@{earliest}");
        let known = lines(&["log", "--all", "--reflog", &since, IDENTITY_FORMAT, "--"])?;
        let mut copies: HashMap<&str, &str> = HashMap::new();
        for line in known.lines() {
            if let Some((commit, identity)) = line.split_once('\t')
                && !written.contains(&commit)
            {
                copies.entry(identity).or_insert(commit);
            }
        }
        Ok(commits
            .into_iter()
            .map(|(commit, committed, identity)| {
                let source = match copies.get(identity) {
                    Some(old) => Source::Copied((*old).to_owned()),
                    None if committed + CLOCK_SLACK_SECONDS >= self.started => Source::New,
                    None => Source::Kept,
                };
                (commit.to_owned(), source)
            })
            .collect())
    }

    fn made(&self, commit: &str) -> SpoolEvent {
        SpoolEvent::Made {
            session: self.session,
            repository: self.repository.clone(),
            commit: commit.to_owned(),
        }
    }

    fn rewritten(&self, old: &str, new: &str) -> SpoolEvent {
        SpoolEvent::Rewritten {
            session: self.session,
            repository: self.repository.clone(),
            old: old.to_owned(),
            new: new.to_owned(),
        }
    }
}

enum Source {
    Copied(String),
    New,
    Kept,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryKind {
    Merged,
    Amended,
    Written,
    Other,
}

/// One line of a reflog: `<old> <new> <identity> <time> <zone>\t<action>: <detail>`.
struct ReflogEntry {
    old: String,
    new: String,
    message: String,
}

impl ReflogEntry {
    fn parse(line: &str) -> Option<Self> {
        let (head, message) = line.split_once('\t')?;
        let mut ids = head.splitn(3, ' ');
        Some(Self {
            old: ids.next()?.to_owned(),
            new: ids.next()?.to_owned(),
            message: message.to_owned(),
        })
    }

    fn kind(&self) -> EntryKind {
        let Some((action, _)) = self.message.split_once(": ") else {
            return EntryKind::Other;
        };
        if action == AMEND {
            EntryKind::Amended
        } else if action == MERGE_ACTION || self.message.contains(REAL_MERGE) {
            EntryKind::Merged
        } else if WRITE_ACTIONS.contains(&action)
            || action.contains(REBASE_WORD)
                && REBASE_COMMIT_STEPS
                    .iter()
                    .any(|step| action.ends_with(step))
        {
            EntryKind::Written
        } else {
            EntryKind::Other
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::process::Command;

    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const MISSING_HOOK: &str = "the overlay must add the hook after the entries it already holds";
    const PICKED_FILE: &str = "picked.txt";
    const WRONG_EVENTS: &str = "the reflog must yield one event per commit the command made";
    const WRONG_WORKTREES: &str = "the capture must credit exactly the worktrees the command added";
    const MAIN_DIR: &str = "main";
    const EARLIER_DIR: &str = "earlier";
    const ADDED_DIR: &str = "added";
    const BY_HAND_DIR: &str = "by-hand";
    const SESSION_CWD: &str = "/session/cwd";
    const UNRELATED_COMMAND: &str = "cargo test";

    #[test_case("git version 2.43.0\n", Some((2, 43)) ; "linux")]
    #[test_case("git version 2.39.3 (Apple Git-145)", Some((2, 39)) ; "apple")]
    #[test_case("git version 2.54.0.windows.1", Some((2, 54)) ; "windows")]
    #[test_case("not git", None ; "garbage")]
    fn git_version_reads_major_and_minor(output: &str, expected: Option<(u32, u32)>) {
        assert_eq!(git_version(output), expected);
    }

    fn capture_in(state: &TempDir, capture: Capture) -> OriginCapture {
        let state = StateDir::from_path(state.path().to_path_buf());
        OriginCapture::with_capture(
            &state,
            SessionId::generate(),
            PathBuf::from(SESSION_CWD),
            capture,
        )
        .unwrap()
    }

    fn value<'a>(overlay: &'a [(String, OsString)], name: &str) -> Option<&'a str> {
        overlay
            .iter()
            .rev()
            .find(|(key, _)| key == name)
            .and_then(|(_, value)| value.to_str())
    }

    #[test]
    fn the_hook_follows_existing_config_entries() {
        let state = TempDir::new().unwrap();
        let capture = capture_in(&state, Capture::Hooks);
        let mut overlay = vec![
            (CONFIG_COUNT_VARIABLE.to_owned(), OsString::from("1")),
            (format!("{CONFIG_KEY_PREFIX}0"), OsString::from("user.name")),
            (format!("{CONFIG_VALUE_PREFIX}0"), OsString::from("Ada")),
        ];

        capture.extend_overlay(&mut overlay);

        assert_eq!(
            value(&overlay, CONFIG_COUNT_VARIABLE),
            Some("6"),
            "{MISSING_HOOK}"
        );
        assert_eq!(value(&overlay, "GIT_CONFIG_KEY_0"), Some("user.name"));
        assert_eq!(value(&overlay, "GIT_CONFIG_KEY_1"), Some(HOOK_COMMAND_KEY));
        assert_eq!(value(&overlay, "GIT_CONFIG_VALUE_5"), Some("post-checkout"));
        assert_eq!(value(&overlay, CWD_VARIABLE), Some(SESSION_CWD));
    }

    #[test_case("git worktree add ../x", true ; "plain")]
    #[test_case("git -C /r worktree add -b b ../x", true ; "with_options")]
    #[test_case("cd /r && git worktree add ../x && cd ../x", true ; "in_a_chain")]
    #[test_case("git worktree list", false ; "list")]
    #[test_case("git add worktree.txt", false ; "add_before_worktree")]
    #[test_case(UNRELATED_COMMAND, false ; "unrelated")]
    fn a_command_adds_a_worktree_when_it_names_worktree_add(command: &str, expected: bool) {
        assert_eq!(adds_worktree(command), expected);
    }

    #[test]
    fn a_reflog_capture_adds_nothing_to_the_environment() {
        let state = TempDir::new().unwrap();
        let mut overlay = Vec::new();

        capture_in(&state, Capture::Reflog).extend_overlay(&mut overlay);

        assert!(overlay.is_empty());
    }

    fn run(workdir: &Path, args: &[&str]) -> String {
        let output = Command::new(GIT)
            .arg("-C")
            .arg(workdir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Ada")
            .env("GIT_AUTHOR_EMAIL", "ada@example.com")
            .env("GIT_COMMITTER_NAME", "Ada")
            .env("GIT_COMMITTER_EMAIL", "ada@example.com")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn head(workdir: &Path) -> String {
        run(workdir, &["rev-parse", "HEAD"])
    }

    #[test]
    fn the_reflog_credits_commits_amends_rebases_and_picks() {
        let state = TempDir::new().unwrap();
        let repo = TempDir::new().unwrap();
        let workdir = repo.path();
        run(workdir, &["init", "-q", "-b", "main"]);
        run(workdir, &["commit", "-q", "--allow-empty", "-m", "base"]);
        run(workdir, &["checkout", "-q", "-b", "topic"]);
        run(workdir, &["commit", "-q", "--allow-empty", "-m", "earlier"]);
        let earlier = head(workdir);
        run(workdir, &["checkout", "-q", "-b", "source", "main"]);
        fs::write(workdir.join(PICKED_FILE), PICKED_FILE).unwrap();
        run(workdir, &["add", PICKED_FILE]);
        run(workdir, &["commit", "-q", "-m", "picked"]);
        let picked = head(workdir);
        run(workdir, &["checkout", "-q", "main"]);
        run(workdir, &["commit", "-q", "--allow-empty", "-m", "onto"]);
        run(workdir, &["checkout", "-q", "topic"]);
        let capture = capture_in(&state, Capture::Reflog);
        let watch = capture.watch(workdir, UNRELATED_COMMAND).unwrap();

        run(workdir, &["commit", "-q", "--allow-empty", "-m", "made"]);
        let made = head(workdir);
        run(
            workdir,
            &["commit", "-q", "--amend", "--allow-empty", "-m", "amended"],
        );
        let amended = head(workdir);
        run(workdir, &["rebase", "-q", "main"]);
        let rebased_earlier = run(workdir, &["rev-parse", "HEAD~1"]);
        let rebased_amended = head(workdir);
        run(workdir, &["cherry-pick", "source"]);
        let copy = head(workdir);
        watch.finish();

        let repository = run(workdir, &["rev-parse", "--git-common-dir"]);
        let repository = workdir.join(repository).canonicalize().unwrap();
        let events: Vec<_> = capture
            .spool
            .waiting()
            .unwrap()
            .into_iter()
            .flat_map(|file| file.events)
            .collect();
        let session = capture.session;
        let made_event = |commit: &str| SpoolEvent::Made {
            session,
            repository: repository.clone(),
            commit: commit.to_owned(),
        };
        let rewritten = |old: &str, new: &str| SpoolEvent::Rewritten {
            session,
            repository: repository.clone(),
            old: old.to_owned(),
            new: new.to_owned(),
        };
        assert_eq!(
            events,
            [
                made_event(&made),
                rewritten(&made, &amended),
                rewritten(&earlier, &rebased_earlier),
                rewritten(&amended, &rebased_amended),
                rewritten(&picked, &copy),
            ],
            "{WRONG_EVENTS}"
        );
    }

    fn worktree_events(capture: &OriginCapture) -> Vec<SpoolEvent> {
        capture
            .spool
            .waiting()
            .unwrap()
            .into_iter()
            .flat_map(|file| file.events)
            .filter(|event| matches!(event, SpoolEvent::WorktreeAdded { .. }))
            .collect()
    }

    fn add_worktree(workdir: &Path, root: &Path) {
        run(workdir, &["worktree", "add", "-q", root.to_str().unwrap()]);
    }

    /// A command that names `worktree add` is credited with the worktrees git added while it
    /// ran, at the time git wrote each, as added where the session works.
    #[test]
    fn the_reflog_capture_credits_only_worktrees_the_command_added() {
        let state = TempDir::new().unwrap();
        let repo = TempDir::new().unwrap();
        let workdir = repo.path().join(MAIN_DIR);
        let added = repo.path().join(ADDED_DIR);
        fs::create_dir(&workdir).unwrap();
        run(&workdir, &["init", "-q", "-b", "main"]);
        run(&workdir, &["commit", "-q", "--allow-empty", "-m", "base"]);
        add_worktree(&workdir, &repo.path().join(EARLIER_DIR));
        let capture = capture_in(&state, Capture::Reflog);
        let command = format!("git worktree add -q {}", added.display());
        let watch = capture.watch(&workdir, &command).unwrap();

        add_worktree(&workdir, &added);
        watch.finish();

        let root = added.canonicalize().unwrap();
        let repository = checkout::discover(&workdir).unwrap().repository;
        let written = checkout::members(&repository)
            .into_iter()
            .find(|member| member.root == root)
            .and_then(|member| member.added(&repository))
            .unwrap()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        assert_eq!(
            worktree_events(&capture),
            [SpoolEvent::WorktreeAdded {
                session: capture.session,
                repository: repository.as_path().to_path_buf(),
                root,
                created: written,
                added_in: Some(PathBuf::from(SESSION_CWD)),
            }],
            "{WRONG_WORKTREES}"
        );
    }

    /// A worktree someone else adds while a session's unrelated command runs is not the
    /// session's.
    #[test]
    fn a_worktree_added_beside_an_unrelated_command_is_not_credited() {
        let state = TempDir::new().unwrap();
        let repo = TempDir::new().unwrap();
        let workdir = repo.path().join(MAIN_DIR);
        fs::create_dir(&workdir).unwrap();
        run(&workdir, &["init", "-q", "-b", "main"]);
        run(&workdir, &["commit", "-q", "--allow-empty", "-m", "base"]);
        let capture = capture_in(&state, Capture::Reflog);
        let watch = capture.watch(&workdir, UNRELATED_COMMAND).unwrap();

        add_worktree(&workdir, &repo.path().join(BY_HAND_DIR));
        watch.finish();

        assert_eq!(worktree_events(&capture), [], "{WRONG_WORKTREES}");
    }

    #[test]
    fn a_directory_outside_git_is_not_watched() {
        let state = TempDir::new().unwrap();
        let plain = TempDir::new().unwrap();

        assert!(
            capture_in(&state, Capture::Reflog)
                .watch(plain.path(), UNRELATED_COMMAND)
                .is_none()
        );
    }
}
