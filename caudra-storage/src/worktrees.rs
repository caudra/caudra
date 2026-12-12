//! Sessions in linked worktrees. Git forgets a worktree once it is removed,
//! leaving nothing on disk that ties its path to the repository, so every
//! linked worktree Caudra sees is recorded while it exists. A session left in
//! one that is gone is then moved back to a checkout that still exists.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::StateDir;
use crate::checkout::{self, CheckoutMember, RepositoryKey};
use crate::id::SessionId;
use crate::sessions::{
    SessionDatabase, SessionError, SessionLease, SessionLocation, SessionRelocation,
};
use crate::state::SCOPE_GLOBAL;

pub(crate) const RECORDED_WORKTREES_KEY: &str = "checkouts.linked";

/// Recorded linked worktrees by root.
type Recorded = BTreeMap<String, RecordedWorktree>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RecordedWorktree {
    repository: RepositoryKey,
    admin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    branch: Option<String>,
    /// The sessions a removal found in it, each kept until it has moved,
    /// so none is missed when its directory, written through a symlink, no
    /// longer leads into the worktree once it is gone.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    leaving: BTreeMap<SessionId, Leaving>,
}

/// A session a removal moves out of a worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Leaving {
    /// Where it worked when the removal found it; once it works anywhere
    /// else, it has moved.
    cwd: String,
    destination: PathBuf,
}

/// The sessions [`remember`] recorded as leaving a worktree.
#[derive(Debug)]
pub struct Remembered(BTreeMap<SessionId, Leaving>);

/// Sessions moved back out of one removed worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovedBack {
    /// The worktree's branch, or its directory name when it had none.
    pub worktree: String,
    pub moved: usize,
    /// Left in place because another Caudra has them open or they cannot be
    /// relocated yet. A later pass tries again.
    pub stranded: usize,
}

impl fmt::Display for MovedBack {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Moved {} back from removed worktree {}",
            session_count(self.moved),
            self.worktree
        )?;
        if self.stranded > 0 {
            write!(formatter, "; {} more could not move yet", self.stranded)?;
        }
        Ok(())
    }
}

/// A checkout a removed worktree's sessions may move to.
struct Target {
    root: PathBuf,
    /// Takes a session in the directory below it that matches the one it left.
    nested: bool,
}

/// A session to move, leased so nothing opens it until it has moved.
#[derive(Debug)]
pub struct LeasedMove {
    pub lease: SessionLease,
    pub destination: PathBuf,
}

/// A checkout of the repository and the sessions working in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckoutSessions {
    pub root: PathBuf,
    pub branch: Option<String>,
    /// A linked worktree rather than the main checkout.
    pub linked: bool,
    pub sessions: Vec<SessionLocation>,
}

/// Records the linked worktrees of the repository `cwd` is in, then moves each
/// session left in a recorded one that has since been removed back to a
/// checkout that still exists: the one git moved it to, else the same
/// directory in the main checkout, else the main checkout itself. A session
/// another Caudra has open stays until a later pass finds it free.
pub fn reconcile(state_dir: &StateDir, cwd: &Path) -> Result<Vec<MovedBack>, SessionError> {
    match checkout::discover(cwd) {
        Some(checkout) => reconcile_repository(state_dir, &checkout.repository),
        None => Ok(Vec::new()),
    }
}

/// Records the linked worktrees of `repository`, as [`reconcile`] does, and
/// the sessions of `moves` as leaving the one at `root` for their
/// destinations, so that once it is gone a later pass moves each one still
/// there, by its ID, however its directory is written. Moves no session.
/// Returns what it recorded, for [`forget_leaving`].
pub fn remember(
    state_dir: &StateDir,
    repository: &RepositoryKey,
    root: &Path,
    moves: &[LeasedMove],
) -> Result<Remembered, SessionError> {
    let members = checkout::members(repository);
    let mut database = SessionDatabase::open_state(state_dir)?;
    record(&mut database, repository, &members)?;
    let mut leaving = BTreeMap::new();
    for planned in moves {
        let id = planned.lease.id();
        if let Some(cwd) = database.local_session_cwd(id)? {
            leaving.insert(
                id,
                Leaving {
                    cwd,
                    destination: planned.destination.clone(),
                },
            );
        }
    }
    database.state_update(
        SCOPE_GLOBAL,
        RECORDED_WORKTREES_KEY,
        |recorded: &mut Recorded| {
            recorded
                .entry(root.to_string_lossy().into_owned())
                .or_insert_with(|| RecordedWorktree {
                    repository: repository.clone(),
                    admin: String::new(),
                    branch: None,
                    leaving: BTreeMap::new(),
                })
                .leaving = leaving.clone();
        },
    )?;
    Ok(Remembered(leaving))
}

/// Forgets `remembered`, the sessions [`remember`] recorded as leaving the
/// worktree at `root`, for a removal that failed and left it in place, so
/// none moves once something else removes it. Sessions another removal
/// recorded there since stay recorded.
pub fn forget_leaving(
    state_dir: &StateDir,
    root: &Path,
    remembered: &Remembered,
) -> Result<(), SessionError> {
    let mut database = SessionDatabase::open_state(state_dir)?;
    let root = root.to_string_lossy();
    // Returned as the error when there is nothing to forget, which leaves the
    // row unwritten.
    database
        .state_try_update(
            SCOPE_GLOBAL,
            RECORDED_WORKTREES_KEY,
            |recorded: &mut Recorded| match recorded.get_mut(root.as_ref()) {
                Some(worktree)
                    if !worktree.leaving.is_empty() && worktree.leaving == remembered.0 =>
                {
                    worktree.leaving.clear();
                    Ok(())
                }
                _ => Err(()),
            },
        )
        .map(|_cleared| ())
}

/// Moves each leased session to its destination while its lease is still
/// held, so nothing opens it on the way, each with the usage recorded for
/// the directory it left. Stops at the first that will not move, leaving
/// every one moved before it moved whole; one deleted since it was leased
/// is skipped.
pub fn move_leased(state_dir: &StateDir, moves: &[LeasedMove]) -> Result<(), SessionError> {
    let mut database = SessionDatabase::open_state(state_dir)?;
    let mut locations: HashMap<SessionId, SessionLocation> = database
        .local_session_locations()?
        .into_iter()
        .map(|location| (location.id, location))
        .collect();
    for planned in moves {
        let id = planned.lease.id();
        planned.lease.validate(state_dir, id)?;
        let Some(location) = locations.remove(&id) else {
            continue;
        };
        database.relocate_sessions(&SessionRelocation {
            sessions: vec![location],
            source_cwd: None,
            destination: planned.destination.to_string_lossy().into_owned(),
            include_project_usage: false,
            keep_plan: true,
        })?;
    }
    Ok(())
}

/// [`reconcile_repository`] for each repository with a recorded worktree
/// that is gone, so the sessions left in one move out without waiting for a
/// change to its repository. Reads only the record while none is gone.
pub fn reconcile_removed(state_dir: &StateDir) -> Result<Vec<MovedBack>, SessionError> {
    reconcile_removed_where(&SessionDatabase::open_state(state_dir)?, state_dir, |_| {
        true
    })
}

/// [`reconcile_removed`] for only the admitted sessions and those a removal
/// recorded as leaving, which that removal was free to move, reading the
/// record through `database`, open on `state_dir`.
pub fn reconcile_removed_where(
    database: &SessionDatabase,
    state_dir: &StateDir,
    admitted: impl Fn(SessionId) -> bool,
) -> Result<Vec<MovedBack>, SessionError> {
    let recorded: Recorded = database
        .state_get(SCOPE_GLOBAL, RECORDED_WORKTREES_KEY)?
        .unwrap_or_default();
    let mut repositories: Vec<RepositoryKey> = Vec::new();
    for (root, worktree) in &recorded {
        if is_gone(Path::new(root)) && !repositories.contains(&worktree.repository) {
            repositories.push(worktree.repository.clone());
        }
    }
    let leaving = |id: SessionId| {
        recorded
            .values()
            .any(|worktree| worktree.leaving.contains_key(&id))
    };
    let mut reports = Vec::new();
    for repository in &repositories {
        reports.extend(reconcile_repository_where(state_dir, repository, |id| {
            admitted(id) || leaving(id)
        })?);
    }
    Ok(reports)
}

/// [`reconcile`] for the repository of the removed worktree session `id` works
/// in, so resuming it opens wherever it now lives. Nothing happens while its
/// directory exists.
pub fn reconcile_session(
    state_dir: &StateDir,
    id: SessionId,
) -> Result<Vec<MovedBack>, SessionError> {
    let database = SessionDatabase::open_state(state_dir)?;
    let Some(cwd) = database.local_session_cwd(id)?.map(PathBuf::from) else {
        return Ok(Vec::new());
    };
    if !is_gone(&cwd) {
        return Ok(Vec::new());
    }
    let recorded: Recorded = database
        .state_get(SCOPE_GLOBAL, RECORDED_WORKTREES_KEY)?
        .unwrap_or_default();
    drop(database);
    let holder = holder(&recorded, &cwd).or_else(|| {
        recorded
            .values()
            .find(|worktree| worktree.leaving.contains_key(&id))
    });
    match holder {
        Some(worktree) => reconcile_repository(state_dir, &worktree.repository),
        None => Ok(Vec::new()),
    }
}

/// The sessions working in each other checkout of the repository `cwd` is in,
/// main checkout first, leaving out checkouts without any.
pub fn sibling_sessions(
    state_dir: &StateDir,
    cwd: &Path,
) -> Result<Vec<CheckoutSessions>, SessionError> {
    let Some(current) = checkout::discover(cwd) else {
        return Ok(Vec::new());
    };
    let members = live_members(&current.repository);
    if members.iter().all(|member| member.root == current.root) {
        return Ok(Vec::new());
    }
    Ok(sessions_by_checkout(state_dir, &members)?
        .into_iter()
        .filter(|listed| listed.root != current.root && !listed.sessions.is_empty())
        .collect())
}

/// Every live checkout of the repository `cwd` is in, main checkout first,
/// with the sessions working in each. Empty outside a repository.
pub fn checkouts(state_dir: &StateDir, cwd: &Path) -> Result<Vec<CheckoutSessions>, SessionError> {
    match checkout::discover(cwd) {
        Some(current) => sessions_by_checkout(state_dir, &live_members(&current.repository)),
        None => Ok(Vec::new()),
    }
}

fn live_members(repository: &RepositoryKey) -> Vec<CheckoutMember> {
    checkout::members(repository)
        .into_iter()
        .filter(|member| !member.prunable)
        .collect()
}

/// A session counts for the innermost checkout holding it, so a worktree
/// nested in the main checkout keeps its own.
fn sessions_by_checkout(
    state_dir: &StateDir,
    members: &[CheckoutMember],
) -> Result<Vec<CheckoutSessions>, SessionError> {
    let database = SessionDatabase::open_state(state_dir)?;
    members
        .iter()
        .map(|member| {
            let sessions = database
                .local_sessions_under(&member.root)?
                .into_iter()
                .filter(|session| innermost(members, Path::new(&session.cwd)) == Some(&member.root))
                .collect();
            Ok(CheckoutSessions {
                root: member.root.clone(),
                branch: member.branch.clone(),
                linked: member.admin.is_some(),
                sessions,
            })
        })
        .collect()
}

/// [`reconcile`] for `repository`, which a bare one needs, having no
/// checkout of its own to find it from.
pub fn reconcile_repository(
    state_dir: &StateDir,
    repository: &RepositoryKey,
) -> Result<Vec<MovedBack>, SessionError> {
    reconcile_repository_where(state_dir, repository, |_| true)
}

/// Reconciles only the admitted sessions, retaining records and project usage
/// while any excluded sessions remain in a removed worktree.
pub fn reconcile_repository_where(
    state_dir: &StateDir,
    repository: &RepositoryKey,
    admitted: impl Fn(SessionId) -> bool,
) -> Result<Vec<MovedBack>, SessionError> {
    let members = checkout::members(repository);
    let mut database = SessionDatabase::open_state(state_dir)?;
    let removed = record(&mut database, repository, &members)?;
    let mut reports = Vec::new();
    let mut settled = Vec::new();
    for (root, worktree) in removed {
        let report = move_back(
            &mut database,
            state_dir,
            Path::new(&root),
            &worktree,
            &members,
            &admitted,
        )?;
        if report.stranded == 0 {
            settled.push((root, worktree));
        }
        if report.moved > 0 {
            tracing::info!(
                worktree = %report.worktree,
                moved = report.moved,
                stranded = report.stranded,
                "moved sessions back out of a removed worktree"
            );
            reports.push(report);
        }
    }
    forget_settled(&mut database, &settled)?;
    Ok(reports)
}

/// Forgets each of `settled`, the worktrees a pass moved every session out
/// of, unless its record changed since the pass read it, as when a removal
/// remembered sessions leaving it meanwhile.
fn forget_settled(
    database: &mut SessionDatabase,
    settled: &[(String, RecordedWorktree)],
) -> Result<(), SessionError> {
    if settled.is_empty() {
        return Ok(());
    }
    database.state_update(
        SCOPE_GLOBAL,
        RECORDED_WORKTREES_KEY,
        |recorded: &mut Recorded| {
            for (root, read) in settled {
                if recorded.get(root) == Some(read) {
                    recorded.remove(root);
                }
            }
        },
    )
}

/// Records each live linked worktree in `members`, forgets the worktrees of
/// repositories that are gone, and returns this repository's recorded
/// worktrees whose root is gone. Writes only when the record changed.
fn record(
    database: &mut SessionDatabase,
    repository: &RepositoryKey,
    members: &[CheckoutMember],
) -> Result<Vec<(String, RecordedWorktree)>, SessionError> {
    let outcome = database.state_try_update(
        SCOPE_GLOBAL,
        RECORDED_WORKTREES_KEY,
        |recorded: &mut Recorded| {
            let before = recorded.clone();
            recorded.retain(|_, worktree| !is_gone(worktree.repository.as_path()));
            for member in members.iter().filter(|member| !member.prunable) {
                if let Some(admin) = &member.admin {
                    let root = member.root.to_string_lossy().into_owned();
                    let leaving = recorded
                        .remove(&root)
                        .map(|worktree| worktree.leaving)
                        .unwrap_or_default();
                    recorded.insert(
                        root,
                        RecordedWorktree {
                            repository: repository.clone(),
                            admin: admin.clone(),
                            branch: member.branch.clone(),
                            leaving,
                        },
                    );
                }
            }
            let removed = recorded
                .iter()
                .filter(|(root, worktree)| {
                    worktree.repository == *repository && is_gone(Path::new(root))
                })
                .map(|(root, worktree)| (root.clone(), worktree.clone()))
                .collect();
            // Returned as the error when nothing changed, which leaves the row
            // unwritten.
            if *recorded == before {
                Err(removed)
            } else {
                Ok(removed)
            }
        },
    )?;
    Ok(outcome.unwrap_or_else(|removed| removed))
}

/// Moves the sessions under `root`, a removed worktree, to the first of its
/// [`targets`] that exists, along with the usage recorded for each directory
/// every session left, once all of them have moved. Each one a removal found
/// there and that still works where it was found, in a directory now gone,
/// moves to the destination the removal chose, wherever its directory is
/// written; one whose directory still exists is not this removal's to move,
/// and one whose directory cannot be read waits for a later pass.
fn move_back(
    database: &mut SessionDatabase,
    state_dir: &StateDir,
    root: &Path,
    worktree: &RecordedWorktree,
    members: &[CheckoutMember],
    admitted: &impl Fn(SessionId) -> bool,
) -> Result<MovedBack, SessionError> {
    let targets = targets(root, worktree, members);
    let found_there = |session: &SessionLocation| {
        worktree
            .leaving
            .get(&session.id)
            .filter(|leaving| leaving.cwd == session.cwd)
    };
    let mut by_cwd: BTreeMap<String, Vec<(SessionLocation, Option<PathBuf>)>> = BTreeMap::new();
    for session in database.local_sessions_under(root)? {
        if found_there(&session).is_none() {
            by_cwd
                .entry(session.cwd.clone())
                .or_default()
                .push((session, None));
        }
    }
    let mut report = MovedBack {
        worktree: worktree.branch.clone().unwrap_or_else(|| label(root)),
        moved: 0,
        stranded: 0,
    };
    if !worktree.leaving.is_empty() {
        for session in database.local_session_locations()? {
            let Some(leaving) = found_there(&session) else {
                continue;
            };
            match gone(Path::new(&session.cwd)) {
                Ok(true) => {
                    let destination = leaving.destination.clone();
                    by_cwd
                        .entry(session.cwd.clone())
                        .or_default()
                        .push((session, Some(destination)));
                }
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(
                        %error,
                        session_id = %session.id,
                        cwd = %session.cwd,
                        "could not tell whether a session left in a removed worktree is gone"
                    );
                    report.stranded += 1;
                }
            }
        }
    }
    for (cwd, sessions) in by_cwd {
        for (session, chosen) in &sessions {
            if !admitted(session.id) {
                report.stranded += 1;
                continue;
            }
            let destination = chosen
                .clone()
                .filter(|destination| destination.is_dir())
                .or_else(|| destination(root, Path::new(&cwd), &targets))
                .or_else(|| destination(root, root, &targets));
            match destination {
                Some(destination) if relocate(database, state_dir, session, &destination) => {
                    report.moved += 1;
                }
                _ => report.stranded += 1,
            }
        }
    }
    Ok(report)
}

/// Whether `session` moved to `destination`. One open in another Caudra, or
/// one that cannot be relocated yet, is left for a later pass.
fn relocate(
    database: &mut SessionDatabase,
    state_dir: &StateDir,
    session: &SessionLocation,
    destination: &Path,
) -> bool {
    let result = SessionLease::acquire(state_dir, session.id).and_then(|_lease| {
        database.relocate_sessions(&SessionRelocation {
            sessions: vec![session.clone()],
            source_cwd: None,
            destination: destination.to_string_lossy().into_owned(),
            include_project_usage: false,
            keep_plan: true,
        })
    });
    match result {
        Ok(result) => result.sessions_moved == 1,
        Err(SessionError::SessionInUse { .. }) => false,
        Err(error) => {
            tracing::warn!(
                %error,
                session_id = %session.id,
                cwd = %session.cwd,
                "could not move a session back out of a removed worktree"
            );
            false
        }
    }
}

/// Where a removed worktree's sessions go, in order: the checkout git moved it
/// to, when it was moved rather than removed, then every live checkout, the
/// main one first. A repository with no main checkout, a bare one, takes
/// them in its own directory rather than in another worktree, and never in a
/// directory inside it, which is git's own.
fn targets(root: &Path, worktree: &RecordedWorktree, members: &[CheckoutMember]) -> Vec<Target> {
    let live = members
        .iter()
        .filter(|member| !member.prunable && member.root != root);
    let moved = live.clone().filter(|member| {
        member.admin.as_deref() == Some(worktree.admin.as_str()) && member.branch == worktree.branch
    });
    let checkout = |member: &CheckoutMember| Target {
        root: member.root.clone(),
        nested: true,
    };
    let mut targets: Vec<Target> = moved.map(checkout).collect();
    if members.iter().any(|member| member.admin.is_none()) {
        targets.extend(live.map(checkout));
    } else {
        targets.push(Target {
            root: worktree.repository.as_path().to_path_buf(),
            nested: false,
        });
    }
    targets
}

/// The first target that exists, entered at the directory `cwd` was in below
/// `root` when the target takes nested sessions and has that directory too.
fn destination(root: &Path, cwd: &Path, targets: &[Target]) -> Option<PathBuf> {
    let relative = cwd.strip_prefix(root).ok()?;
    targets.iter().find_map(|target| {
        let canonical = target.root.canonicalize().ok()?;
        let nested = target
            .nested
            .then(|| canonical.join(relative).canonicalize().ok())
            .flatten()
            .filter(|nested| nested.is_dir() && nested.starts_with(&canonical));
        Some(nested.unwrap_or(canonical))
    })
}

/// The recorded worktree holding `cwd`, the innermost when one is nested in
/// another.
fn holder<'a>(recorded: &'a Recorded, cwd: &Path) -> Option<&'a RecordedWorktree> {
    recorded
        .iter()
        .filter(|(root, _)| cwd.starts_with(root))
        .max_by_key(|(root, _)| root.len())
        .map(|(_, worktree)| worktree)
}

fn innermost<'a>(members: &'a [CheckoutMember], cwd: &Path) -> Option<&'a PathBuf> {
    members
        .iter()
        .map(|member| &member.root)
        .filter(|root| cwd.starts_with(root))
        .max_by_key(|root| root.components().count())
}

/// Gone for certain, as is a symlink to a directory that is gone; one that
/// cannot be read is neither, and counts as still there.
fn is_gone(path: &Path) -> bool {
    matches!(gone(path), Ok(true))
}

/// Whether `path` is gone, or the error that keeps it from telling, such
/// as a directory on the way that cannot be read.
fn gone(path: &Path) -> io::Result<bool> {
    match fs::metadata(path) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error),
    }
}

fn label(root: &Path) -> String {
    root.file_name().map_or_else(
        || root.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

fn session_count(count: usize) -> String {
    match count {
        1 => "1 session".to_owned(),
        count => format!("{count} sessions"),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(unix)]
    use std::fs::Permissions;
    #[cfg(unix)]
    use std::os::unix::fs::{PermissionsExt, symlink};

    use serde_json::Value;
    use test_case::test_case;

    use super::*;
    use crate::checkout::fixture::{
        ADMIN, BRANCH, Links, bare, canonical_tempdir, linked_pair, linked_pair_with_state,
        linked_worktree,
    };
    use crate::projects::GIT_MARKER;
    use crate::sessions::{SESSIONS_DB_FILE, Session, TitleSource};
    use crate::usage_ledger::{LedgerPurpose, TurnUsage, UsageLedger};

    const MODEL: &str = "test-model";
    const PROVIDER: &str = "test-provider";
    const TOKENS: u64 = 1;
    const PERSISTENT_DIR: &str = "persistent";
    const VOLATILE_DIR: &str = "volatile";
    const NESTED: &str = "crates/app";
    const MOVED_DIR: &str = "moved";
    const WORKTREES_DIR: &str = "worktrees";
    const NOT_MOVED: &str = "a session must stay where it is until its worktree is gone";
    const NOT_BACK: &str = "a session left in a removed worktree must move back";
    const USAGE_STAYS: &str =
        "a removed worktree's usage must keep its place, so it still counts as that worktree";
    const BARE_DIR: &str = "app.git";
    const STATE_DIR: &str = "state";
    const OTHER_STATE_DIR: &str = "other-state";
    const OTHER_ADMIN: &str = "signup";
    const OTHER_BRANCH: &str = "feature/signup";
    #[cfg(unix)]
    const ALIAS: &str = "alias";
    #[cfg(unix)]
    const BLOCKED: &str = "blocked";
    #[cfg(unix)]
    const UNREADABLE: u32 = 0o000;
    #[cfg(unix)]
    const READABLE: u32 = 0o755;
    /// A directory every git directory has, and a worktree may have too.
    const HOOKS: &str = "hooks";

    #[derive(Clone, Serialize, Deserialize)]
    struct Message;

    impl TitleSource for Message {
        fn first_user_text(&self) -> Option<&str> {
            None
        }
    }

    type TestSession = Session<Message, Value, Value>;

    fn session_in(state_dir: &StateDir, cwd: &Path) -> SessionId {
        let mut session = TestSession::new(MODEL, &cwd.to_string_lossy());
        session.save(state_dir).unwrap();
        session.id
    }

    fn cwd_of(state_dir: &StateDir, id: SessionId) -> PathBuf {
        SessionDatabase::open_state(state_dir)
            .unwrap()
            .local_session_cwd(id)
            .unwrap()
            .map(PathBuf::from)
            .unwrap()
    }

    /// What `git worktree remove` leaves: neither the checkout nor its admin
    /// directory.
    fn remove_worktree(main: &Path, worktree: &Path) {
        fs::remove_dir_all(worktree).unwrap();
        fs::remove_dir_all(main.join(GIT_MARKER).join(WORKTREES_DIR).join(ADMIN)).unwrap();
    }

    #[test]
    fn a_session_in_a_removed_worktree_moves_back_to_the_main_checkout() {
        let (_temp, state_dir, main, worktree) = linked_pair_with_state();
        let id = session_in(&state_dir, &worktree);
        assert!(reconcile(&state_dir, &main).unwrap().is_empty());
        assert_eq!(cwd_of(&state_dir, id), worktree, "{NOT_MOVED}");
        remove_worktree(&main, &worktree);

        let moved = reconcile(&state_dir, &main).unwrap();

        assert_eq!(
            moved,
            vec![MovedBack {
                worktree: BRANCH.into(),
                moved: 1,
                stranded: 0,
            }]
        );
        assert_eq!(cwd_of(&state_dir, id), main, "{NOT_BACK}");
        assert!(reconcile(&state_dir, &main).unwrap().is_empty());
    }

    #[test_case(true ; "into_the_same_directory_when_main_has_it")]
    #[test_case(false ; "into_the_main_root_when_it_does_not")]
    fn a_nested_session_moves_back(main_has_it: bool) {
        let (_temp, state_dir, main, worktree) = linked_pair_with_state();
        fs::create_dir_all(worktree.join(NESTED)).unwrap();
        if main_has_it {
            fs::create_dir_all(main.join(NESTED)).unwrap();
        }
        let id = session_in(&state_dir, &worktree.join(NESTED));
        reconcile(&state_dir, &worktree).unwrap();
        remove_worktree(&main, &worktree);

        reconcile(&state_dir, &main).unwrap();

        let expected = if main_has_it { main.join(NESTED) } else { main };
        assert_eq!(cwd_of(&state_dir, id), expected, "{NOT_BACK}");
    }

    #[test]
    fn a_worktree_git_moved_takes_its_sessions_along() {
        let (_temp, state_dir, main, worktree) = linked_pair_with_state();
        let id = session_in(&state_dir, &worktree);
        reconcile(&state_dir, &main).unwrap();
        let moved = worktree.with_file_name(MOVED_DIR);
        linked_worktree(
            &main.join(GIT_MARKER),
            ADMIN,
            &moved,
            BRANCH,
            Links::Absolute,
        );
        fs::remove_dir_all(&worktree).unwrap();

        reconcile(&state_dir, &main).unwrap();

        assert_eq!(cwd_of(&state_dir, id), moved);
    }

    #[test]
    fn a_session_open_elsewhere_moves_once_it_is_free() {
        let (_temp, state_dir, main, worktree) = linked_pair_with_state();
        let id = session_in(&state_dir, &worktree);
        reconcile(&state_dir, &main).unwrap();
        remove_worktree(&main, &worktree);
        let lease = SessionLease::acquire(&state_dir, id).unwrap();

        assert!(reconcile(&state_dir, &main).unwrap().is_empty());
        assert_eq!(cwd_of(&state_dir, id), worktree, "{NOT_MOVED}");

        drop(lease);
        assert_eq!(reconcile(&state_dir, &main).unwrap().len(), 1);
        assert_eq!(cwd_of(&state_dir, id), main, "{NOT_BACK}");
    }

    #[test]
    fn remembering_records_a_worktree_and_moves_nothing() {
        let (_temp, state_dir, main, worktree) = linked_pair_with_state();
        let id = session_in(&state_dir, &worktree);
        let repository = checkout::discover(&main).unwrap().repository;
        remember(&state_dir, &repository, &worktree, &[]).unwrap();
        remove_worktree(&main, &worktree);

        remember(&state_dir, &repository, &worktree, &[]).unwrap();

        assert_eq!(cwd_of(&state_dir, id), worktree, "{NOT_MOVED}");
        assert_eq!(reconcile(&state_dir, &main).unwrap().len(), 1);
        assert_eq!(cwd_of(&state_dir, id), main, "{NOT_BACK}");
    }

    /// A session saved through `alias`, a symlink to the worktree, in a
    /// directory the removal deletes along with it: no path under the
    /// worktree's root names it, so only the ID the removal remembered does.
    /// The destination the removal chose, `NESTED` in the main checkout when
    /// it has one, is where the session goes; a change to the repository
    /// before git deletes the worktree keeps what was remembered.
    #[cfg(unix)]
    #[test_case(None, false ; "at_the_alias")]
    #[test_case(Some(NESTED), false ; "in_a_deleted_child")]
    #[test_case(Some(NESTED), true ; "in_a_child_the_main_checkout_has_too")]
    fn a_session_saved_through_an_alias_moves_back_by_its_id(
        child: Option<&str>,
        main_has_it: bool,
    ) {
        let (_temp, state_dir, main, worktree) = linked_pair_with_state();
        let alias = main.with_file_name(ALIAS);
        symlink(&worktree, &alias).unwrap();
        let cwd = child.map_or_else(|| alias.clone(), |child| alias.join(child));
        fs::create_dir_all(&cwd).unwrap();
        let destination = if main_has_it {
            fs::create_dir_all(main.join(NESTED)).unwrap();
            main.join(NESTED)
        } else {
            main.clone()
        };
        let id = session_in(&state_dir, &cwd);
        remember_leaving(&state_dir, &main, &worktree, id, &destination);
        reconcile(&state_dir, &main).unwrap();
        remove_worktree(&main, &worktree);
        assert_eq!(cwd_of(&state_dir, id), cwd, "{NOT_MOVED}");

        assert_eq!(reconcile_removed(&state_dir).unwrap().len(), 1);

        assert_eq!(cwd_of(&state_dir, id), destination, "{NOT_BACK}");
    }

    /// What a removal records before git deletes `worktree`: that session
    /// `id` leaves it for `destination`.
    fn remember_leaving(
        state_dir: &StateDir,
        main: &Path,
        worktree: &Path,
        id: SessionId,
        destination: &Path,
    ) -> Remembered {
        let repository = checkout::discover(main).unwrap().repository;
        remember(
            state_dir,
            &repository,
            worktree,
            &[LeasedMove {
                lease: SessionLease::acquire(state_dir, id).unwrap(),
                destination: destination.to_path_buf(),
            }],
        )
        .unwrap()
    }

    #[cfg(unix)]
    #[test_case(false ; "to_a_directory_still_there")]
    #[test_case(true ; "to_a_directory_gone_since")]
    fn a_remembered_session_that_moved_on_stays_where_it_went(gone_since: bool) {
        let (_temp, state_dir, main, worktree) = linked_pair_with_state();
        let alias = main.with_file_name(ALIAS);
        symlink(&worktree, &alias).unwrap();
        let elsewhere = main.with_file_name(MOVED_DIR);
        fs::create_dir(&elsewhere).unwrap();
        let id = session_in(&state_dir, &alias);
        remember_leaving(&state_dir, &main, &worktree, id, &main);
        remove_worktree(&main, &worktree);
        move_leased(
            &state_dir,
            &[LeasedMove {
                lease: SessionLease::acquire(&state_dir, id).unwrap(),
                destination: elsewhere.clone(),
            }],
        )
        .unwrap();
        if gone_since {
            fs::remove_dir(&elsewhere).unwrap();
        }

        reconcile_removed(&state_dir).unwrap();

        assert_eq!(cwd_of(&state_dir, id), elsewhere);
    }

    #[cfg(unix)]
    #[test]
    fn resuming_a_session_saved_through_an_alias_moves_it_back_first() {
        let (_temp, state_dir, main, worktree) = linked_pair_with_state();
        let alias = main.with_file_name(ALIAS);
        symlink(&worktree, &alias).unwrap();
        let id = session_in(&state_dir, &alias);
        remember_leaving(&state_dir, &main, &worktree, id, &main);
        remove_worktree(&main, &worktree);

        assert_eq!(reconcile_session(&state_dir, id).unwrap().len(), 1);

        assert_eq!(cwd_of(&state_dir, id), main, "{NOT_BACK}");
    }

    /// The record of what a removal left behind outlives every pass that
    /// cannot move one of its sessions yet.
    #[cfg(unix)]
    #[test]
    fn a_remembered_session_still_open_keeps_the_record_until_it_moves() {
        let (_temp, state_dir, main, worktree) = linked_pair_with_state();
        let alias = main.with_file_name(ALIAS);
        symlink(&worktree, &alias).unwrap();
        let id = session_in(&state_dir, &alias);
        remember_leaving(&state_dir, &main, &worktree, id, &main);
        remove_worktree(&main, &worktree);
        let open = SessionLease::acquire(&state_dir, id).unwrap();

        assert!(reconcile_removed(&state_dir).unwrap().is_empty());
        assert!(reconcile_removed(&state_dir).unwrap().is_empty());
        assert_eq!(cwd_of(&state_dir, id), alias, "{NOT_MOVED}");

        drop(open);
        assert_eq!(reconcile_removed(&state_dir).unwrap().len(), 1);
        assert_eq!(cwd_of(&state_dir, id), main, "{NOT_BACK}");
    }

    fn recorded(state_dir: &StateDir) -> Recorded {
        SessionDatabase::open_state(state_dir)
            .unwrap()
            .state_get(SCOPE_GLOBAL, RECORDED_WORKTREES_KEY)
            .unwrap()
            .unwrap_or_default()
    }

    /// `alias` led into the worktree when its removal found the session
    /// there, and leads elsewhere by the time the worktree is gone.
    #[cfg(unix)]
    #[test]
    fn a_remembered_session_whose_directory_still_exists_stays_and_is_forgotten() {
        let (_temp, state_dir, main, worktree) = linked_pair_with_state();
        let alias = main.with_file_name(ALIAS);
        symlink(&worktree, &alias).unwrap();
        let id = session_in(&state_dir, &alias);
        remember_leaving(&state_dir, &main, &worktree, id, &main);
        let elsewhere = main.with_file_name(MOVED_DIR);
        fs::create_dir(&elsewhere).unwrap();
        fs::remove_file(&alias).unwrap();
        symlink(&elsewhere, &alias).unwrap();
        remove_worktree(&main, &worktree);

        assert!(reconcile_removed(&state_dir).unwrap().is_empty());

        assert_eq!(cwd_of(&state_dir, id), alias, "{NOT_MOVED}");
        assert!(recorded(&state_dir).is_empty());
    }

    /// `alias` leads, once the worktree is gone, into `BLOCKED`, a directory
    /// nobody may read, so whether the session's directory is gone cannot be
    /// told until it may again. Root reads it anyway, so the test is skipped
    /// when run as root.
    #[cfg(unix)]
    #[test]
    fn a_remembered_session_whose_directory_cannot_be_read_waits_for_a_later_pass() {
        let (_temp, state_dir, main, worktree) = linked_pair_with_state();
        let alias = main.with_file_name(ALIAS);
        symlink(&worktree, &alias).unwrap();
        let id = session_in(&state_dir, &alias);
        remember_leaving(&state_dir, &main, &worktree, id, &main);
        let blocked = main.with_file_name(BLOCKED);
        fs::create_dir(&blocked).unwrap();
        fs::remove_file(&alias).unwrap();
        symlink(blocked.join(NESTED), &alias).unwrap();
        remove_worktree(&main, &worktree);
        fs::set_permissions(&blocked, Permissions::from_mode(UNREADABLE)).unwrap();
        if fs::metadata(&alias).is_err_and(|error| error.kind() == io::ErrorKind::NotFound) {
            fs::set_permissions(&blocked, Permissions::from_mode(READABLE)).unwrap();
            eprintln!("skipped: running as root, which reads any directory");
            return;
        }

        let first = reconcile_removed(&state_dir).unwrap();

        fs::set_permissions(&blocked, Permissions::from_mode(READABLE)).unwrap();
        assert!(first.is_empty());
        assert_eq!(cwd_of(&state_dir, id), alias, "{NOT_MOVED}");
        assert_eq!(reconcile_removed(&state_dir).unwrap().len(), 1);
        assert_eq!(cwd_of(&state_dir, id), main, "{NOT_BACK}");
    }

    /// A failed removal forgets what it remembered, unless another removal
    /// remembered other sessions leaving the worktree since.
    #[test]
    fn a_failed_removal_forgets_only_what_it_remembered() {
        let (_temp, state_dir, main, worktree) = linked_pair_with_state();
        let root = worktree.to_string_lossy().into_owned();
        let first = session_in(&state_dir, &worktree);
        let second = session_in(&state_dir, &worktree);
        let failed = remember_leaving(&state_dir, &main, &worktree, first, &main);
        let later = remember_leaving(&state_dir, &main, &worktree, second, &main);

        forget_leaving(&state_dir, &worktree, &failed).unwrap();

        let leaving = &recorded(&state_dir)[&root].leaving;
        assert_eq!(leaving.keys().collect::<Vec<_>>(), [&second]);
        forget_leaving(&state_dir, &worktree, &later).unwrap();
        assert!(recorded(&state_dir)[&root].leaving.is_empty());
    }

    /// Two sessions saved through `alias`, one of them open, so only the
    /// other moves at first.
    #[cfg(unix)]
    #[test]
    fn a_remembered_directorys_sessions_move_once_free_and_its_usage_stays() {
        let (_temp, state_dir, main, worktree) = linked_pair_with_state();
        let alias = main.with_file_name(ALIAS);
        symlink(&worktree, &alias).unwrap();
        let moving = session_in(&state_dir, &alias);
        let open = session_in(&state_dir, &alias);
        let ledger = usage_in(&state_dir, &alias);
        let repository = checkout::discover(&main).unwrap().repository;
        let moves = [moving, open].map(|id| LeasedMove {
            lease: SessionLease::acquire(&state_dir, id).unwrap(),
            destination: main.clone(),
        });
        remember(&state_dir, &repository, &worktree, &moves).unwrap();
        drop(moves);
        remove_worktree(&main, &worktree);
        let lease = SessionLease::acquire(&state_dir, open).unwrap();

        reconcile_removed(&state_dir).unwrap();

        assert_eq!(cwd_of(&state_dir, moving), main, "{NOT_BACK}");
        drop(lease);
        reconcile_removed(&state_dir).unwrap();
        assert_eq!(cwd_of(&state_dir, open), main, "{NOT_BACK}");
        assert_eq!(
            usage_cwds(&ledger),
            [alias.to_string_lossy()],
            "{USAGE_STAYS}"
        );
    }

    /// A removal remembers a session leaving the worktree after a pass read
    /// its record and before that pass forgets it.
    #[test]
    fn a_record_rewritten_since_a_pass_read_it_outlives_that_pass() {
        let (_temp, state_dir, main, worktree) = linked_pair_with_state();
        reconcile(&state_dir, &main).unwrap();
        let root = worktree.to_string_lossy().into_owned();
        let read = recorded(&state_dir).remove(&root).unwrap();
        let id = session_in(&state_dir, &worktree);
        remember_leaving(&state_dir, &main, &worktree, id, &main);
        let mut database = SessionDatabase::open_state(&state_dir).unwrap();

        forget_settled(&mut database, &[(root.clone(), read)]).unwrap();

        let rewritten = recorded(&state_dir).remove(&root).unwrap();
        assert!(rewritten.leaving.contains_key(&id));
        forget_settled(&mut database, &[(root.clone(), rewritten)]).unwrap();
        assert!(!recorded(&state_dir).contains_key(&root));
    }

    /// Records a turn's usage in `cwd`, returning the ledger.
    fn usage_in(state_dir: &StateDir, cwd: &Path) -> UsageLedger {
        let ledger = UsageLedger::open(state_dir).unwrap();
        ledger
            .record(&TurnUsage {
                provider: PROVIDER.into(),
                provider_account: String::new(),
                model: MODEL.into(),
                cwd: cwd.to_string_lossy().into_owned(),
                purpose: LedgerPurpose::Chat,
                input: TOKENS,
                output: TOKENS,
                cache_creation: 0,
                cache_read: 0,
                cost: None,
                subscription: false,
            })
            .unwrap();
        ledger
    }

    fn usage_places(ledger: &UsageLedger) -> Vec<(String, String)> {
        let mut places: Vec<(String, String)> = ledger
            .buckets(None)
            .unwrap()
            .into_iter()
            .map(|bucket| (bucket.project, bucket.worktree))
            .collect();
        places.dedup();
        places
    }

    fn usage_cwds(ledger: &UsageLedger) -> Vec<String> {
        let mut cwds: Vec<String> = ledger
            .buckets(None)
            .unwrap()
            .into_iter()
            .map(|bucket| bucket.cwd)
            .collect();
        cwds.dedup();
        cwds
    }

    #[test]
    fn a_leased_session_moves_while_its_lease_is_held() {
        let (_temp, state_dir, main, worktree) = linked_pair_with_state();
        let id = session_in(&state_dir, &worktree);
        let ledger = usage_in(&state_dir, &worktree);
        let lease = SessionLease::acquire(&state_dir, id).unwrap();

        move_leased(
            &state_dir,
            &[LeasedMove {
                lease,
                destination: main.clone(),
            }],
        )
        .unwrap();

        assert_eq!(cwd_of(&state_dir, id), main);
        assert_eq!(
            usage_cwds(&ledger),
            [worktree.to_string_lossy()],
            "{USAGE_STAYS}"
        );
        assert_eq!(
            usage_places(&ledger),
            [(
                main.to_string_lossy().into_owned(),
                worktree.to_string_lossy().into_owned()
            )],
            "{USAGE_STAYS}"
        );
    }

    /// The second session's lease belongs to another state directory, so it
    /// will not move.
    #[test]
    fn a_session_moves_before_one_that_will_not() {
        let (_temp, base) = canonical_tempdir();
        let (main, worktree) = linked_pair(&base);
        let nested = worktree.join(NESTED);
        fs::create_dir_all(&nested).unwrap();
        let state_dir = StateDir::from_path(base.join(STATE_DIR));
        let other_state = StateDir::from_path(base.join(OTHER_STATE_DIR));
        fs::create_dir(other_state.path()).unwrap();
        let moving = session_in(&state_dir, &worktree);
        let stuck = session_in(&state_dir, &nested);
        let ledger = usage_in(&state_dir, &worktree);

        let result = move_leased(
            &state_dir,
            &[
                LeasedMove {
                    lease: SessionLease::acquire(&state_dir, moving).unwrap(),
                    destination: main.clone(),
                },
                LeasedMove {
                    lease: SessionLease::acquire(&other_state, stuck).unwrap(),
                    destination: main.clone(),
                },
            ],
        );

        assert!(result.is_err(), "{result:?}");
        assert_eq!(cwd_of(&state_dir, moving), main);
        assert_eq!(
            usage_cwds(&ledger),
            [worktree.to_string_lossy()],
            "{USAGE_STAYS}"
        );
        assert_eq!(cwd_of(&state_dir, stuck), nested, "{NOT_MOVED}");
    }

    /// Bare `app.git` with worktrees `login` and `signup`, each with a
    /// `hooks` directory as the repository has.
    #[test]
    fn a_bare_repositorys_removed_worktree_moves_its_sessions_to_the_repository_itself() {
        let (_temp, base) = canonical_tempdir();
        let state_dir = StateDir::from_path(base.join(STATE_DIR));
        let repository = base.join(BARE_DIR);
        bare(&repository);
        let worktree = base.join(ADMIN);
        linked_worktree(&repository, ADMIN, &worktree, BRANCH, Links::Absolute);
        let other = base.join(OTHER_ADMIN);
        linked_worktree(
            &repository,
            OTHER_ADMIN,
            &other,
            OTHER_BRANCH,
            Links::Absolute,
        );
        for directory in [&repository, &worktree, &other] {
            fs::create_dir_all(directory.join(HOOKS)).unwrap();
        }
        let at_root = session_in(&state_dir, &worktree);
        let in_hooks = session_in(&state_dir, &worktree.join(HOOKS));
        let key = checkout::bare_repository(&repository).unwrap();
        reconcile_repository(&state_dir, &key).unwrap();
        fs::remove_dir_all(&worktree).unwrap();
        fs::remove_dir_all(repository.join(WORKTREES_DIR).join(ADMIN)).unwrap();

        reconcile_repository(&state_dir, &key).unwrap();

        assert_eq!(cwd_of(&state_dir, at_root), repository, "{NOT_BACK}");
        assert_eq!(cwd_of(&state_dir, in_hooks), repository, "{NOT_BACK}");
    }

    #[test]
    fn sessions_left_in_a_removed_worktree_move_without_a_change_to_its_repository() {
        let (_temp, state_dir, main, worktree) = linked_pair_with_state();
        let id = session_in(&state_dir, &worktree);
        reconcile(&state_dir, &main).unwrap();
        assert!(reconcile_removed(&state_dir).unwrap().is_empty());
        assert_eq!(cwd_of(&state_dir, id), worktree, "{NOT_MOVED}");
        remove_worktree(&main, &worktree);

        assert_eq!(reconcile_removed(&state_dir).unwrap().len(), 1);

        assert_eq!(cwd_of(&state_dir, id), main, "{NOT_BACK}");
        assert!(reconcile_removed(&state_dir).unwrap().is_empty());
    }

    #[test]
    fn an_ephemeral_run_moves_its_sessions_back_in_its_own_database() {
        let (_temp, base) = canonical_tempdir();
        let (main, worktree) = linked_pair(&base);
        let persistent = base.join(PERSISTENT_DIR);
        let state_dir = StateDir::split(base.join(VOLATILE_DIR), persistent.clone());
        let id = session_in(&state_dir, &worktree);
        reconcile(&state_dir, &main).unwrap();
        remove_worktree(&main, &worktree);

        reconcile(&state_dir, &main).unwrap();

        assert_eq!(cwd_of(&state_dir, id), main, "{NOT_BACK}");
        assert!(!persistent.join(SESSIONS_DB_FILE).exists());
    }

    #[test]
    fn a_directory_never_recorded_as_a_worktree_is_left_alone() {
        let (_temp, state_dir, main, worktree) = linked_pair_with_state();
        let id = session_in(&state_dir, &worktree);
        remove_worktree(&main, &worktree);

        assert!(reconcile(&state_dir, &main).unwrap().is_empty());
        assert!(reconcile_session(&state_dir, id).unwrap().is_empty());
        assert_eq!(cwd_of(&state_dir, id), worktree);
    }

    #[test]
    fn resuming_a_session_in_a_removed_worktree_moves_it_back_first() {
        let (_temp, state_dir, main, worktree) = linked_pair_with_state();
        let id = session_in(&state_dir, &worktree);
        reconcile(&state_dir, &worktree).unwrap();
        remove_worktree(&main, &worktree);

        assert_eq!(reconcile_session(&state_dir, id).unwrap().len(), 1);
        assert_eq!(cwd_of(&state_dir, id), main, "{NOT_BACK}");
    }

    #[test]
    fn other_checkouts_list_their_sessions_under_the_innermost_checkout() {
        let (_temp, base) = canonical_tempdir();
        let state_dir = StateDir::from_path(base.join("state"));
        let (main, outer) = linked_pair(&base);
        let nested = main.join(NESTED);
        linked_worktree(
            &main.join(GIT_MARKER),
            MOVED_DIR,
            &nested,
            BRANCH,
            Links::Absolute,
        );
        let in_main = session_in(&state_dir, &main);
        let in_nested = session_in(&state_dir, &nested);
        session_in(&state_dir, &outer);

        let listed: Vec<_> = sibling_sessions(&state_dir, &outer)
            .unwrap()
            .into_iter()
            .map(|checkout| {
                (
                    checkout.root,
                    checkout
                        .sessions
                        .into_iter()
                        .map(|session| session.id)
                        .collect::<Vec<_>>(),
                )
            })
            .collect();

        assert_eq!(
            listed,
            vec![(main, vec![in_main]), (nested, vec![in_nested])]
        );
    }

    #[test]
    fn every_checkout_is_listed_with_its_sessions_main_first() {
        let (_temp, state_dir, main, worktree) = linked_pair_with_state();
        let in_worktree = session_in(&state_dir, &worktree);

        let listed: Vec<_> = checkouts(&state_dir, &worktree)
            .unwrap()
            .into_iter()
            .map(|checkout| {
                (
                    checkout.root,
                    checkout.linked,
                    checkout
                        .sessions
                        .into_iter()
                        .map(|session| session.id)
                        .collect::<Vec<_>>(),
                )
            })
            .collect();

        assert_eq!(
            listed,
            vec![(main, false, vec![]), (worktree, true, vec![in_worktree])]
        );
    }

    #[test_case(1, 0, "Moved 1 session back from removed worktree feature/login" ; "one")]
    #[test_case(2, 1, "Moved 2 sessions back from removed worktree feature/login; 1 more could not move yet" ; "some_stranded")]
    fn the_report_says_what_moved(moved: usize, stranded: usize, expected: &str) {
        let report = MovedBack {
            worktree: BRANCH.into(),
            moved,
            stranded,
        };

        assert_eq!(report.to_string(), expected);
    }
}
