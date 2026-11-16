//! Commits waiting to be credited to the session that made them. A git hook that Caudra adds to
//! its shell commands, or Caudra itself reading a worktree's reflog, leaves one file per event in
//! the spool, and whoever next reads commit origins moves them into the sessions database.
//!
//! A file is written under a name starting with a dot and renamed when complete, so a reader never
//! sees half of one. Each line is one event, its fields separated by tabs:
//! `made <session> <repository> <commit>` or `rewritten <session> <repository> <new> <old>`.

use std::fs;
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use tempfile::Builder;

use crate::StateDir;
use crate::id::{OperationId, SessionId};

const DIRECTORY: &str = "commit-origins";
const RECORDER: &str = "record";
const PENDING: &str = "pending";
const PARTIAL_PREFIX: &str = ".";
const FIELD_SEPARATOR: &str = "\t";
const MADE: &str = "made";
const REWRITTEN: &str = "rewritten";
const OBJECT_ID_LENGTHS: [usize; 2] = [40, 64];
const PRIVATE_DIRECTORY_MODE: u32 = 0o700;
const RECORDER_MODE: u32 = 0o700;

/// Run by git after a commit, a merge, or a rewrite. It reads the session and the spool from the
/// environment and exits 0 whatever happens, so it never changes how a git command ends. A new
/// commit with the author, author time and subject of one a branch already reaches is a copy,
/// such as a cherry-pick, and is spooled as a rewrite of it.
const RECORDER_SCRIPT: &str = r#"#!/bin/sh
pending=${CAUDRA_COMMIT_SPOOL-}
session=${CAUDRA_SESSION_ID-}
[ -n "$pending" ] && [ -n "$session" ] && [ -d "$pending" ] || exit 0
repository=$(git rev-parse --path-format=absolute --git-common-dir 2>/dev/null) || exit 0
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
partial=$(mktemp "$pending/.XXXXXXXX" 2>/dev/null) || exit 0
case ${1-} in
amend|rebase)
  while read -r old new _; do
    printf 'rewritten\t%s\t%s\t%s\t%s\n' "$session" "$repository" "$new" "$old"
  done
  ;;
*)
  if [ -n "${copied-}" ]; then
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
}

impl SpoolEvent {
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
        }
    }

    fn parse(line: &str) -> Option<Self> {
        let fields: Vec<&str> = line.split(FIELD_SEPARATOR).collect();
        let (kind, session, repository, commits) = match fields.as_slice() {
            [kind, session, repository, commits @ ..] => (*kind, session, repository, commits),
            _ => return None,
        };
        let session = session.parse().ok()?;
        let repository = PathBuf::from(repository);
        if !repository.is_absolute() || !commits.iter().all(|commit| is_object_id(commit)) {
            return None;
        }
        match (kind, commits) {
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

/// The state directory's commit spool and the recorder that fills it.
#[derive(Debug, Clone)]
pub struct CommitSpool {
    root: PathBuf,
}

impl CommitSpool {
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
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
    const REWRITTEN: &str = "89abcdef0123456789abcdef0123456789abcdef";
    const REPOSITORY: &str = "/project/.git";
    const ROUND_TRIP: &str = "events must read back as they were written";
    const PRIVATE: &str = "the spool must be private to its user";

    fn spool() -> (TempDir, CommitSpool) {
        let temp = TempDir::new().unwrap();
        let spool = CommitSpool::new(&StateDir::from_path(temp.path().to_path_buf()));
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
        CommitSpool::remove(&waiting).unwrap();

        assert!(spool.waiting().unwrap().is_empty());
    }

    #[test_case("made\tnot-an-id\t/project/.git\t0123456789abcdef0123456789abcdef01234567" ; "bad_session")]
    #[test_case("made\tSESSION\trelative/.git\t0123456789abcdef0123456789abcdef01234567" ; "relative_repository")]
    #[test_case("made\tSESSION\t/project/.git\tHEAD" ; "not_an_object_id")]
    #[test_case("rewritten\tSESSION\t/project/.git\t0123456789abcdef0123456789abcdef01234567" ; "rewrite_without_old")]
    #[test_case("moved\tSESSION\t/project/.git\t0123456789abcdef0123456789abcdef01234567" ; "unknown_kind")]
    fn a_malformed_line_is_skipped(line: &str) {
        let line = line.replace("SESSION", &SessionId::generate().to_string());

        assert_eq!(SpoolEvent::parse(&line), None);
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
