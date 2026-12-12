//! Commits and linked worktrees waiting to be credited to the session that made them. A git hook
//! that Caudra adds to its shell commands, or Caudra itself reading a worktree's reflog and
//! checkouts, leaves one file per event in the spool, and whoever next reads commit or worktree
//! origins moves them into the sessions database.
//!
//! A file is written under a name starting with a dot and renamed when complete, so a reader never
//! sees half of one. Each line is one event, its fields separated by tabs:
//! `made <session> <repository> <commit>`, `rewritten <session> <repository> <new> <old>`, or
//! `worktree <session> <repository> <root> <unix seconds> [<directory the session worked in>]`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use rusqlite::{Transaction, TransactionBehavior};
use tempfile::Builder;

use crate::id::{OperationId, SessionId};
use crate::sessions::{SessionDatabase, SessionError};
use crate::{StateDir, StorageError, commit_origins, worktree_origins};

const DIRECTORY: &str = "commit-origins";
const RECORDER: &str = "record";
const PENDING: &str = "pending";
const PARTIAL_PREFIX: &str = ".";
const FIELD_SEPARATOR: &str = "\t";
const MADE: &str = "made";
const REWRITTEN: &str = "rewritten";
const WORKTREE: &str = "worktree";
const OBJECT_ID_LENGTHS: [usize; 2] = [40, 64];
const PRIVATE_DIRECTORY_MODE: u32 = 0o700;
const RECORDER_MODE: u32 = 0o700;

/// Run by git after a commit, a merge, a rewrite, or a checkout. It reads the session and the spool
/// from the environment and exits 0 whatever happens, so it never changes how a git command ends.
/// A new commit with the author, author time and subject of one a branch already reaches is a
/// copy, such as a cherry-pick, and is spooled as a rewrite of it. Only a checkout passes three
/// arguments, and one from no commit into a git directory of its own is `git worktree add`
/// filling a new linked worktree, which is spooled with its root and, when the environment names
/// it, the directory the session worked in. A clone or a submodule's checkout has no git directory
/// apart from the common one.
const RECORDER_SCRIPT: &str = r#"#!/bin/sh
pending=${CAUDRA_COMMIT_SPOOL-}
session=${CAUDRA_SESSION_ID-}
[ -n "$pending" ] && [ -n "$session" ] && [ -d "$pending" ] || exit 0
if [ $# -eq 3 ]; then
  [ "$3" = 1 ] || exit 0
  case $1 in ''|*[!0]*) exit 0 ;; esac
fi
repository=$(git rev-parse --path-format=absolute --git-common-dir 2>/dev/null) || exit 0
copied=
if [ $# -eq 3 ]; then
  own=$(git rev-parse --path-format=absolute --git-dir 2>/dev/null) || exit 0
  [ "$own" != "$repository" ] || exit 0
  root=$(git rev-parse --show-toplevel 2>/dev/null) || exit 0
  created=$(date +%s)
  added_in=${CAUDRA_ORIGIN_CWD-}
else
  head=$(git rev-parse -q --verify HEAD 2>/dev/null) || exit 0
  case ${1-} in
  0|1)
    git rev-parse -q --verify 'HEAD^2' >/dev/null 2>&1 || exit 0
    case $(git log -g -1 --format=%gs 2>/dev/null) in *': Fast-forward') exit 0 ;; esac
    ;;
  '')
    identity=$(git log -1 --format='%ae%x09%at%x09%s' HEAD 2>/dev/null) || exit 0
    authored=$(git log -1 --format=%at HEAD 2>/dev/null) || exit 0
    copied=$(git log --all --since="@$authored" --format='%H%x09%ae%x09%at%x09%s' 2>/dev/null |
      IDENTITY=$identity HEAD_ID=$head awk -F '\t' \
        '$1 != ENVIRON["HEAD_ID"] && substr($0, length($1) + 2) == ENVIRON["IDENTITY"] { print $1; exit }')
    ;;
  esac
fi
partial=$(mktemp "$pending/.XXXXXXXX" 2>/dev/null) || exit 0
case $#:${1-} in
3:*)
  if [ -n "$added_in" ]; then
    printf 'worktree\t%s\t%s\t%s\t%s\t%s\n' "$session" "$repository" "$root" "$created" "$added_in"
  else
    printf 'worktree\t%s\t%s\t%s\t%s\n' "$session" "$repository" "$root" "$created"
  fi
  ;;
1:amend|1:rebase)
  while read -r old new _; do
    printf 'rewritten\t%s\t%s\t%s\t%s\n' "$session" "$repository" "$new" "$old"
  done
  ;;
*)
  if [ -n "$copied" ]; then
    printf 'rewritten\t%s\t%s\t%s\t%s\n' "$session" "$repository" "$head" "$copied"
  else
    printf 'made\t%s\t%s\t%s\n' "$session" "$repository" "$head"
  fi
  ;;
esac >"$partial" 2>/dev/null && mv "$partial" "$pending/${partial##*/.}" 2>/dev/null
rm -f "$partial" 2>/dev/null
exit 0
"#;

/// One event a spool file holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpoolEvent {
    /// `session` made `commit`: a new commit, a revert, or a merge commit.
    Made {
        session: SessionId,
        repository: PathBuf,
        commit: String,
    },
    /// `session` replaced `old` with `new` by amending or rebasing, or copied it by cherry-picking.
    Rewritten {
        session: SessionId,
        repository: PathBuf,
        old: String,
        new: String,
    },
    /// `session` added the linked worktree at `root`, at `created` in Unix seconds, while it
    /// worked in `added_in` when the recorder knew where.
    WorktreeAdded {
        session: SessionId,
        repository: PathBuf,
        root: PathBuf,
        created: u64,
        added_in: Option<PathBuf>,
    },
}

impl SpoolEvent {
    pub fn repository(&self) -> &Path {
        match self {
            Self::Made { repository, .. }
            | Self::Rewritten { repository, .. }
            | Self::WorktreeAdded { repository, .. } => repository,
        }
    }

    fn line(&self) -> String {
        match self {
            Self::Made {
                session,
                repository,
                commit,
            } => [
                MADE,
                &session.to_string(),
                &repository.to_string_lossy(),
                commit,
            ]
            .join(FIELD_SEPARATOR),
            Self::Rewritten {
                session,
                repository,
                old,
                new,
            } => [
                REWRITTEN,
                &session.to_string(),
                &repository.to_string_lossy(),
                new,
                old,
            ]
            .join(FIELD_SEPARATOR),
            Self::WorktreeAdded {
                session,
                repository,
                root,
                created,
                added_in,
            } => [
                WORKTREE,
                &session.to_string(),
                &repository.to_string_lossy(),
                &root.to_string_lossy(),
                &created.to_string(),
            ]
            .into_iter()
            .chain(added_in.as_deref().map(Path::to_string_lossy).as_deref())
            .collect::<Vec<_>>()
            .join(FIELD_SEPARATOR),
        }
    }

    fn parse(line: &str) -> Option<Self> {
        let fields: Vec<&str> = line.split(FIELD_SEPARATOR).collect();
        let (kind, session, repository, rest) = match fields.as_slice() {
            [kind, session, repository, rest @ ..] => (*kind, session, repository, rest),
            _ => return None,
        };
        let session = session.parse().ok()?;
        let repository = PathBuf::from(repository);
        if !repository.is_absolute() {
            return None;
        }
        if kind == WORKTREE {
            let (root, created, added_in) = match rest {
                [root, created] => (root, created, None),
                [root, created, added_in] => (root, created, Some(PathBuf::from(added_in))),
                _ => return None,
            };
            let root = PathBuf::from(root);
            let absolute = root.is_absolute() && added_in.as_deref().is_none_or(Path::is_absolute);
            return absolute.then_some(Self::WorktreeAdded {
                session,
                repository,
                root,
                created: created.parse().ok()?,
                added_in,
            });
        }
        if !rest.iter().all(|commit| is_object_id(commit)) {
            return None;
        }
        match (kind, rest) {
            (MADE, [commit]) => Some(Self::Made {
                session,
                repository,
                commit: commit.to_ascii_lowercase(),
            }),
            (REWRITTEN, [new, old]) => Some(Self::Rewritten {
                session,
                repository,
                old: old.to_ascii_lowercase(),
                new: new.to_ascii_lowercase(),
            }),
            _ => None,
        }
    }
}

fn is_object_id(text: &str) -> bool {
    OBJECT_ID_LENGTHS.contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// A complete spool file and the events it holds.
#[derive(Debug)]
pub struct SpoolFile {
    pub path: PathBuf,
    pub events: Vec<SpoolEvent>,
}

/// The state directory's origin spool and the recorder that fills it.
#[derive(Debug, Clone)]
pub struct OriginSpool {
    root: PathBuf,
}

impl OriginSpool {
    pub fn new(state: &StateDir) -> Self {
        Self {
            root: state.path().join(DIRECTORY),
        }
    }

    pub fn recorder(&self) -> PathBuf {
        self.root.join(RECORDER)
    }

    /// Where complete events wait. Hooks find it through the environment.
    pub fn pending(&self) -> PathBuf {
        self.root.join(PENDING)
    }

    /// Creates the spool, private to this user, and writes the recorder unless it is current.
    pub fn install(&self) -> io::Result<()> {
        for directory in [&self.root, &self.pending()] {
            fs::create_dir_all(directory)?;
            restrict(directory, PRIVATE_DIRECTORY_MODE)?;
        }
        let recorder = self.recorder();
        if fs::read(&recorder).is_ok_and(|current| current == RECORDER_SCRIPT.as_bytes()) {
            return Ok(());
        }
        let mut partial = Builder::new()
            .prefix(PARTIAL_PREFIX)
            .tempfile_in(&self.root)?;
        partial.write_all(RECORDER_SCRIPT.as_bytes())?;
        restrict(partial.path(), RECORDER_MODE)?;
        partial.persist(&recorder).map_err(|error| error.error)?;
        Ok(())
    }

    /// Leaves `events` for the next reader as one file.
    pub fn write(&self, events: &[SpoolEvent]) -> io::Result<()> {
        if events.is_empty() {
            return Ok(());
        }
        let pending = self.pending();
        fs::create_dir_all(&pending)?;
        restrict(&pending, PRIVATE_DIRECTORY_MODE)?;
        let mut partial = Builder::new()
            .prefix(PARTIAL_PREFIX)
            .tempfile_in(&pending)?;
        for event in events {
            writeln!(partial, "{}", event.line())?;
        }
        partial
            .persist(pending.join(OperationId::generate().to_string()))
            .map_err(|error| error.error)?;
        Ok(())
    }

    /// Every complete file waiting, oldest first. Lines no recorder writes are skipped.
    pub fn waiting(&self) -> io::Result<Vec<SpoolFile>> {
        let entries = match fs::read_dir(self.pending()) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let mut files = Vec::new();
        for entry in entries {
            let entry = entry?;
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with(PARTIAL_PREFIX)
            {
                continue;
            }
            let path = entry.path();
            let modified = entry.metadata()?.modified()?;
            let text = match fs::read_to_string(&path) {
                Ok(text) => text,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            let events = text.lines().filter_map(SpoolEvent::parse).collect();
            files.push((modified, SpoolFile { path, events }));
        }
        files.sort_by_key(|(modified, _)| *modified);
        Ok(files.into_iter().map(|(_, file)| file).collect())
    }

    /// Whether `path`, an entry of [`Self::pending`] a watch heard of, is a complete file that
    /// credits a linked worktree. A file ingestion removed, a partial one, and one holding only
    /// commits do not.
    pub fn worktree_arrived(&self, path: &Path) -> bool {
        path.parent() == Some(self.pending().as_path())
            && path
                .file_name()
                .is_some_and(|name| !name.to_string_lossy().starts_with(PARTIAL_PREFIX))
            && fs::read_to_string(path).is_ok_and(|text| {
                text.lines().any(|line| {
                    matches!(
                        SpoolEvent::parse(line),
                        Some(SpoolEvent::WorktreeAdded { .. })
                    )
                })
            })
    }

    /// Removes files once their events are stored. One another reader removed first is gone
    /// already.
    pub fn remove(files: &[SpoolFile]) -> io::Result<()> {
        for file in files {
            match fs::remove_file(&file.path) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        Ok(())
    }
}

impl SessionDatabase {
    /// Stores every event waiting in `spool` in one transaction, every commit made before any
    /// rewrite, then removes the files it read. Commits go to
    /// [`commit_origins`](crate::commit_origins) and linked worktrees to
    /// [`worktree_origins`](crate::worktree_origins). An event whose repository is gone or whose
    /// session is no longer stored is dropped.
    pub fn ingest_origin_spool(&self, spool: &OriginSpool) -> Result<(), SessionError> {
        let files = spool.waiting().map_err(StorageError::from)?;
        if files.is_empty() {
            return Ok(());
        }
        let events: Vec<&SpoolEvent> = files.iter().flat_map(|file| &file.events).collect();
        let keys = repository_keys(&events);
        let key = |repository: &Path| keys.get(repository).map(String::as_str);
        let recorded_at = commit_origins::recorded_now()?;
        let transaction =
            Transaction::new_unchecked(self.connection(), TransactionBehavior::Immediate)?;
        for event in &events {
            let Some(repository) = key(event.repository()) else {
                continue;
            };
            match event {
                SpoolEvent::Made {
                    session, commit, ..
                } => {
                    commit_origins::insert(&transaction, repository, commit, *session, recorded_at)?
                }
                SpoolEvent::WorktreeAdded {
                    session,
                    root,
                    created,
                    added_in,
                    ..
                } => {
                    let root = fs::canonicalize(root).unwrap_or_else(|_| root.clone());
                    worktree_origins::record(
                        &transaction,
                        repository,
                        &root,
                        *session,
                        *created,
                        added_in.as_deref(),
                    )?;
                }
                SpoolEvent::Rewritten { .. } => {}
            }
        }
        commit_origins::carry(
            &transaction,
            events.iter().filter_map(|event| match event {
                SpoolEvent::Rewritten {
                    repository,
                    old,
                    new,
                    ..
                } => Some((key(repository)?, old.as_str(), new.as_str())),
                SpoolEvent::Made { .. } | SpoolEvent::WorktreeAdded { .. } => None,
            }),
            recorded_at,
        )?;
        transaction.commit()?;
        OriginSpool::remove(&files).map_err(StorageError::from)?;
        Ok(())
    }
}

/// The canonical key of each repository `events` name that still exists.
fn repository_keys<'a>(events: &[&'a SpoolEvent]) -> HashMap<&'a Path, String> {
    events
        .iter()
        .map(|event| event.repository())
        .collect::<HashSet<_>>()
        .into_iter()
        .filter_map(|repository| {
            let canonical = fs::canonicalize(repository).ok()?;
            Some((repository, canonical.to_string_lossy().into_owned()))
        })
        .collect()
}

#[cfg(unix)]
fn restrict(path: &Path, mode: u32) -> io::Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn restrict(_path: &Path, _mode: u32) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::process::Command;
    #[cfg(unix)]
    use std::time::{SystemTime, UNIX_EPOCH};

    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
    const REWRITTEN: &str = "89abcdef0123456789abcdef0123456789abcdef";
    #[cfg(not(windows))]
    const REPOSITORY: &str = "/project/.git";
    #[cfg(windows)]
    const REPOSITORY: &str = r"C:\project\.git";
    #[cfg(not(windows))]
    const WORKTREE_ROOT: &str = "/project.worktrees/login";
    #[cfg(windows)]
    const WORKTREE_ROOT: &str = r"C:\project.worktrees\login";
    const CREATED: u64 = 1_795_188_198;
    #[cfg(not(windows))]
    const ADDED_IN: &str = "/project/app";
    #[cfg(windows)]
    const ADDED_IN: &str = r"C:\project\app";
    const ROUND_TRIP: &str = "events must read back as they were written";
    #[cfg(unix)]
    const PRIVATE: &str = "the spool must be private to its user";
    #[cfg(unix)]
    const RECORDED_WORKTREE: &str = "a new linked worktree must be spooled with its root";
    #[cfg(unix)]
    const NOT_A_NEW_WORKTREE: &str = "a checkout that adds no linked worktree must spool nothing";
    const ONE_ARRIVAL: &str =
        "only the complete file that credits a worktree must tell a watch to relist";
    #[cfg(unix)]
    const ZERO_ID: &str = "0000000000000000000000000000000000000000";

    fn spool() -> (TempDir, OriginSpool) {
        let temp = TempDir::new().unwrap();
        let spool = OriginSpool::new(&StateDir::from_path(temp.path().to_path_buf()));
        (temp, spool)
    }

    #[test]
    fn written_events_wait_until_removed() {
        let (_temp, spool) = spool();
        let session = SessionId::generate();
        let events = vec![
            SpoolEvent::Made {
                session,
                repository: PathBuf::from(REPOSITORY),
                commit: COMMIT.to_owned(),
            },
            SpoolEvent::Rewritten {
                session,
                repository: PathBuf::from(REPOSITORY),
                old: COMMIT.to_owned(),
                new: REWRITTEN.to_owned(),
            },
            SpoolEvent::WorktreeAdded {
                session,
                repository: PathBuf::from(REPOSITORY),
                root: PathBuf::from(WORKTREE_ROOT),
                created: CREATED,
                added_in: Some(PathBuf::from(ADDED_IN)),
            },
            SpoolEvent::WorktreeAdded {
                session,
                repository: PathBuf::from(REPOSITORY),
                root: PathBuf::from(WORKTREE_ROOT),
                created: CREATED,
                added_in: None,
            },
        ];

        spool.write(&events).unwrap();
        let waiting = spool.waiting().unwrap();
        assert_eq!(
            waiting
                .iter()
                .flat_map(|file| file.events.clone())
                .collect::<Vec<_>>(),
            events,
            "{ROUND_TRIP}"
        );
        OriginSpool::remove(&waiting).unwrap();

        assert!(spool.waiting().unwrap().is_empty());
    }

    #[test_case("made\tnot-an-id\tREPOSITORY\t0123456789abcdef0123456789abcdef01234567" ; "bad_session")]
    #[test_case("made\tSESSION\trelative/.git\t0123456789abcdef0123456789abcdef01234567" ; "relative_repository")]
    #[test_case("made\tSESSION\tREPOSITORY\tHEAD" ; "not_an_object_id")]
    #[test_case("rewritten\tSESSION\tREPOSITORY\t0123456789abcdef0123456789abcdef01234567" ; "rewrite_without_old")]
    #[test_case("moved\tSESSION\tREPOSITORY\t0123456789abcdef0123456789abcdef01234567" ; "unknown_kind")]
    #[test_case("worktree\tSESSION\tREPOSITORY\trelative/login\t1795188198" ; "relative_worktree_root")]
    #[test_case("worktree\tSESSION\tREPOSITORY\tROOT\tsoon" ; "worktree_time_not_a_number")]
    #[test_case("worktree\tSESSION\tREPOSITORY\tROOT" ; "worktree_without_time")]
    #[test_case("worktree\tSESSION\tREPOSITORY\tROOT\t1795188198\trelative/app" ; "relative_added_in")]
    fn a_malformed_line_is_skipped(line: &str) {
        let line = line
            .replace("SESSION", &SessionId::generate().to_string())
            .replace("REPOSITORY", REPOSITORY)
            .replace("ROOT", WORKTREE_ROOT);

        assert_eq!(SpoolEvent::parse(&line), None);
    }

    #[cfg(unix)]
    fn git(workdir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(workdir)
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Ada")
            .env("GIT_AUTHOR_EMAIL", "ada@example.com")
            .env("GIT_COMMITTER_NAME", "Ada")
            .env("GIT_COMMITTER_EMAIL", "ada@example.com")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    /// Runs the recorder as git runs a `post-checkout` hook in `workdir`, for a session working
    /// in `added_in` when the environment names it.
    #[cfg(unix)]
    fn checkout_hook(
        spool: &OriginSpool,
        session: SessionId,
        workdir: &Path,
        args: [&str; 3],
        added_in: Option<&str>,
    ) {
        let mut command = Command::new(spool.recorder());
        command
            .args(args)
            .current_dir(workdir)
            .env("CAUDRA_COMMIT_SPOOL", spool.pending())
            .env("CAUDRA_SESSION_ID", session.to_string())
            .env_remove("CAUDRA_ORIGIN_CWD")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE");
        if let Some(added_in) = added_in {
            command.env("CAUDRA_ORIGIN_CWD", added_in);
        }
        assert!(command.status().unwrap().success());
    }

    #[cfg(unix)]
    #[test_case(true, ZERO_ID, "1", Some(ADDED_IN), true ; "worktree_add")]
    #[test_case(true, ZERO_ID, "1", None, true ; "worktree_add_without_session_directory")]
    #[test_case(false, ZERO_ID, "1", Some(ADDED_IN), false ; "clone_into_main_checkout")]
    #[test_case(true, "HEAD", "1", Some(ADDED_IN), false ; "branch_checkout_in_linked_worktree")]
    #[test_case(true, ZERO_ID, "0", Some(ADDED_IN), false ; "file_checkout")]
    fn the_recorder_spools_only_new_linked_worktrees(
        linked: bool,
        old: &str,
        flag: &str,
        session_directory: Option<&str>,
        recorded: bool,
    ) {
        let (_temp, spool) = spool();
        spool.install().unwrap();
        let repo = TempDir::new().unwrap();
        let main = repo.path().join("main");
        let tree = repo.path().join("tree");
        fs::create_dir(&main).unwrap();
        git(&main, &["init", "-q", "-b", "main"]);
        git(&main, &["commit", "-q", "--allow-empty", "-m", "base"]);
        git(&main, &["worktree", "add", "-q", tree.to_str().unwrap()]);
        let workdir = if linked { &tree } else { &main };
        let head = git(workdir, &["rev-parse", "HEAD"]);
        let old = if old == "HEAD" { head.as_str() } else { old };
        let session = SessionId::generate();
        let before = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();

        checkout_hook(
            &spool,
            session,
            workdir,
            [old, &head, flag],
            session_directory,
        );

        let events: Vec<SpoolEvent> = spool
            .waiting()
            .unwrap()
            .into_iter()
            .flat_map(|file| file.events)
            .collect();
        if !recorded {
            assert!(events.is_empty(), "{NOT_A_NEW_WORKTREE}");
            return;
        }
        let [
            SpoolEvent::WorktreeAdded {
                session: spooled,
                repository,
                root,
                created,
                added_in,
            },
        ] = events.as_slice()
        else {
            panic!("{RECORDED_WORKTREE}: {events:?}");
        };
        assert_eq!(*spooled, session, "{RECORDED_WORKTREE}");
        assert_eq!(
            repository.canonicalize().unwrap(),
            main.join(".git").canonicalize().unwrap(),
            "{RECORDED_WORKTREE}"
        );
        assert_eq!(
            root.canonicalize().unwrap(),
            tree.canonicalize().unwrap(),
            "{RECORDED_WORKTREE}"
        );
        assert!(*created >= before, "{RECORDED_WORKTREE}");
        assert_eq!(
            added_in.as_deref(),
            session_directory.map(Path::new),
            "{RECORDED_WORKTREE}"
        );
    }

    #[test]
    fn only_a_complete_file_crediting_a_worktree_arrives() {
        let (_temp, spool) = spool();
        let session = SessionId::generate();
        let made = SpoolEvent::Made {
            session,
            repository: PathBuf::from(REPOSITORY),
            commit: COMMIT.to_owned(),
        };
        let added = SpoolEvent::WorktreeAdded {
            session,
            repository: PathBuf::from(REPOSITORY),
            root: PathBuf::from(WORKTREE_ROOT),
            created: CREATED,
            added_in: None,
        };
        spool.write(std::slice::from_ref(&made)).unwrap();
        spool.write(&[made, added.clone()]).unwrap();
        fs::write(spool.pending().join(".partial"), added.line()).unwrap();
        let entries: Vec<PathBuf> = fs::read_dir(spool.pending())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();

        let arrived = entries
            .iter()
            .filter(|path| spool.worktree_arrived(path))
            .count();

        assert_eq!(arrived, 1, "{ONE_ARRIVAL}");
        assert!(!spool.worktree_arrived(&spool.pending().join("removed")));
    }

    #[test]
    fn partial_files_are_not_read() {
        let (_temp, spool) = spool();
        spool.install().unwrap();
        fs::write(
            spool.pending().join(".partial"),
            format!("made\t{}\t{REPOSITORY}\t{COMMIT}\n", SessionId::generate()),
        )
        .unwrap();

        assert!(spool.waiting().unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn the_recorder_is_private_and_current() {
        let (_temp, spool) = spool();
        spool.install().unwrap();
        fs::write(spool.recorder(), "stale").unwrap();

        spool.install().unwrap();

        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            fs::read_to_string(spool.recorder()).unwrap(),
            RECORDER_SCRIPT
        );
        assert_eq!(mode(&spool.recorder()), RECORDER_MODE, "{PRIVATE}");
        assert_eq!(mode(&spool.pending()), PRIVATE_DIRECTORY_MODE, "{PRIVATE}");
    }
}
