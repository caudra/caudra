//! Where usage happened, beyond the directory a session ran in: the checkout
//! holding it (its worktree) and the repository's main checkout (its
//! project). A linked worktree and every subdirectory fold into one project,
//! so usage is not split by where in a repository a session started.
//!
//! Writers resolve a place per row, so a resolved directory is remembered for
//! [`REMEMBER_FOR`], after which a path git reassigned (a worktree removed and
//! added again for another repository) resolves anew. A directory that does
//! not exist is never remembered: it may be created, as a worktree, the moment
//! after.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use rusqlite::{Connection, params};
use serde::Serialize;

use crate::checkout::{self, RepositoryKey};
use crate::sessions::SessionError;
use crate::state::SCOPE_GLOBAL;
use crate::worktrees::RECORDED_WORKTREES_KEY;

/// Distinct directories a process resolves before it starts over. A session
/// runs in one, so this only bounds a long-lived server's memory.
const MAX_REMEMBERED: usize = 256;
const REMEMBER_FOR: Duration = Duration::from_secs(60);
const LEDGER_CWDS: &str = "SELECT cwd FROM usage_ledger UNION SELECT cwd FROM tool_ledger \
     UNION SELECT cwd FROM cache_warm_episodes";
const ORIGIN_ROOTS: &str = "SELECT repository, root FROM worktree_origins";
const RECORDED_ROOTS: &str = "SELECT entry.key, json_extract(entry.value, '$.repository') \
     FROM state JOIN json_each(state.value) AS entry WHERE state.scope = ?1 AND state.key = ?2";
const PLACES_TABLE: &str = "CREATE TEMP TABLE usage_places (\
     cwd TEXT PRIMARY KEY, project TEXT NOT NULL, worktree TEXT NOT NULL) WITHOUT ROWID";
const INSERT_PLACE: &str = "INSERT INTO temp.usage_places VALUES (?1, ?2, ?3)";
const FILL_PLACES: [&str; 3] = [
    "UPDATE usage_ledger SET project = place.project, worktree = place.worktree \
     FROM temp.usage_places AS place WHERE place.cwd = usage_ledger.cwd",
    "UPDATE tool_ledger SET project = place.project, worktree = place.worktree \
     FROM temp.usage_places AS place WHERE place.cwd = tool_ledger.cwd",
    "UPDATE cache_warm_episodes SET project = place.project, worktree = place.worktree \
     FROM temp.usage_places AS place WHERE place.cwd = cache_warm_episodes.cwd",
];
const DROP_PLACES: &str = "DROP TABLE temp.usage_places";

type Remembered = HashMap<String, (Instant, Arc<Place>)>;

static REMEMBERED: LazyLock<Mutex<Remembered>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// Outside any checkout, both are the directory itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Place {
    /// The main checkout's root, or the repository directory when it is bare.
    pub project: String,
    /// The root of the checkout holding the directory: the main checkout's or
    /// a linked worktree's. Equal to `project` in the main checkout.
    pub worktree: String,
}

impl Place {
    fn unresolved(cwd: &str) -> Self {
        Self {
            project: cwd.to_owned(),
            worktree: cwd.to_owned(),
        }
    }

    fn of(project: &Path, worktree: &Path) -> Self {
        Self {
            project: project.to_string_lossy().into_owned(),
            worktree: worktree.to_string_lossy().into_owned(),
        }
    }
}

/// The place of `cwd`, read from git's files on first sight and remembered
/// for a while after, so a writer pays for no I/O on most rows.
pub fn place(cwd: &str) -> Arc<Place> {
    place_at(cwd, Instant::now())
}

fn place_at(cwd: &str, now: Instant) -> Arc<Place> {
    if let Some((at, known)) = remembered().get(cwd)
        && now.saturating_duration_since(*at) < REMEMBER_FOR
    {
        return Arc::clone(known);
    }
    if !Path::new(cwd).is_dir() {
        return Arc::new(Place::unresolved(cwd));
    }
    let found = Arc::new(resolve(cwd));
    let mut places = remembered();
    if places.len() >= MAX_REMEMBERED {
        places.clear();
    }
    places.insert(cwd.to_owned(), (now, Arc::clone(&found)));
    found
}

/// [`place`] without remembering, for a read that places many directories
/// once and would otherwise push out the ones writers keep using.
pub fn resolve(cwd: &str) -> Place {
    checkout::discover(Path::new(cwd)).map_or_else(
        || Place::unresolved(cwd),
        |checkout| Place::of(&checkout.main_root, &checkout.root),
    )
}

fn remembered() -> MutexGuard<'static, Remembered> {
    REMEMBERED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Places every directory the ledgers recorded before they kept places. A
/// directory still inside a checkout is placed from git's files. Any other
/// goes under the deepest known root it sits in, after resolving the symbolic
/// links of the part that still exists: a worktree a session added, one Caudra
/// recorded, one the admin entries of those repositories still list (git keeps
/// a removed worktree's until it is pruned), or a repository's main checkout.
/// Anything else, and a directory whose deepest root two repositories claim,
/// is its own project.
pub(crate) fn backfill(connection: &Connection) -> Result<(), SessionError> {
    let cwds = connection
        .prepare(LEDGER_CWDS)?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    let mut repositories = HashSet::new();
    let mut roots = Vec::new();
    let mut places = HashMap::new();
    for cwd in &cwds {
        if let Some(checkout) = checkout::discover(Path::new(cwd)) {
            places.insert(cwd, Place::of(&checkout.main_root, &checkout.root));
            repositories.insert(checkout.repository);
        }
    }
    for (repository, root) in recorded_roots(connection)? {
        let repository = RepositoryKey::recorded(PathBuf::from(repository));
        roots.push((PathBuf::from(root), repository.main_root()));
        repositories.insert(repository);
    }
    for repository in &repositories {
        let project = repository.main_root();
        roots.extend(
            checkout::members(repository)
                .into_iter()
                .map(|member| (member.root, project.clone())),
        );
        roots.push((project.clone(), project));
    }
    let roots = claimed(roots);
    connection.execute(PLACES_TABLE, [])?;
    {
        let mut insert = connection.prepare(INSERT_PLACE)?;
        for cwd in &cwds {
            let place = places.remove(cwd).unwrap_or_else(|| {
                let path = existing_resolved(Path::new(cwd));
                match roots.iter().find(|(root, _)| path.starts_with(root)) {
                    Some((root, Some(project))) => Place::of(project, root),
                    _ => Place::unresolved(cwd),
                }
            });
            insert.execute(params![cwd, place.project, place.worktree])?;
        }
    }
    for fill in FILL_PLACES {
        connection.execute(fill, [])?;
    }
    connection.execute(DROP_PLACES, [])?;
    Ok(())
}

/// Each root with the project that claims it, deepest first. A root that two
/// projects claim has none: no source proves which one it belonged to.
fn claimed(roots: Vec<(PathBuf, PathBuf)>) -> Vec<(PathBuf, Option<PathBuf>)> {
    let mut claims: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();
    for (root, project) in roots {
        claims
            .entry(root)
            .and_modify(|claim| {
                if claim.as_ref() != Some(&project) {
                    *claim = None;
                }
            })
            .or_insert(Some(project));
    }
    let mut claims = Vec::from_iter(claims);
    claims.sort_by_key(|(root, _)| Reverse(root.components().count()));
    claims
}

/// `path` with its deepest existing ancestor canonicalized, so a removed
/// directory reached through a symbolic link is matched where it really was.
fn existing_resolved(path: &Path) -> PathBuf {
    path.ancestors()
        .find_map(|ancestor| {
            let canonical = ancestor.canonicalize().ok()?;
            Some(canonical.join(path.strip_prefix(ancestor).ok()?))
        })
        .unwrap_or_else(|| path.to_path_buf())
}

/// `(repository, root)` of every linked worktree a session added or Caudra
/// recorded.
fn recorded_roots(connection: &Connection) -> Result<Vec<(String, String)>, SessionError> {
    let mut found = connection
        .prepare(ORIGIN_ROOTS)?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    let mut statement = connection.prepare(RECORDED_ROOTS)?;
    let recorded = statement.query_map(params![SCOPE_GLOBAL, RECORDED_WORKTREES_KEY], |row| {
        Ok((row.get::<_, Option<String>>(1)?, row.get::<_, String>(0)?))
    })?;
    for row in recorded {
        if let (Some(repository), root) = row? {
            found.push((repository, root));
        }
    }
    Ok(found)
}

#[cfg(test)]
pub(crate) fn is_remembered(cwd: &str) -> bool {
    remembered().contains_key(cwd)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::Instant;

    use rusqlite::params;
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{Place, REMEMBER_FOR, backfill, is_remembered, place, place_at};
    use crate::StateDir;
    use crate::checkout::fixture::{
        BRANCH, Links, canonical_tempdir, linked_pair, linked_worktree, main_checkout,
    };
    use crate::projects::GIT_MARKER;
    use crate::sessions::{Session, SessionDatabase};
    use crate::state::SCOPE_GLOBAL;
    use crate::worktrees::RECORDED_WORKTREES_KEY;

    const MODEL: &str = "test/model";
    const NESTED: &str = "src/app";
    const PLAIN_DIR: &str = "plain";
    const MISSING_DIR: &str = "missing";
    const GONE_REPO: &str = "gone-repo";
    const ADDED_WORKTREE: &str = "added";
    const RECORDED_WORKTREE: &str = "recorded";
    const PRUNABLE_ADMIN: &str = "pruned";
    const UNRESOLVED_CWD: &str = "/nowhere/caudra-usage-place";
    const STATE_DIR: &str = "state";
    const OTHER_REPO: &str = "other-repo";
    const LINK_DIR: &str = "link";
    const LATER_REPO: &str = "later";
    const MISSING_NOT_REMEMBERED: &str =
        "a directory that does not exist yet must be resolved again once it does";

    /// Where a test directory sits, relative to [`linked_pair`]'s base.
    #[derive(Debug, Clone, Copy)]
    enum Spot {
        Main,
        MainNested,
        Worktree,
        WorktreeNested,
        Plain,
    }

    #[test_case(Spot::Main, Spot::Main, Spot::Main ; "main_checkout")]
    #[test_case(Spot::MainNested, Spot::Main, Spot::Main ; "main_subdirectory")]
    #[test_case(Spot::Worktree, Spot::Main, Spot::Worktree ; "linked_worktree")]
    #[test_case(Spot::WorktreeNested, Spot::Main, Spot::Worktree ; "worktree_subdirectory")]
    #[test_case(Spot::Plain, Spot::Plain, Spot::Plain ; "outside_git")]
    fn a_directory_is_placed_by_its_checkout(cwd: Spot, project: Spot, worktree: Spot) {
        let (_temp, base) = canonical_tempdir();
        let (main, linked) = linked_pair(&base);
        let at = |spot| match spot {
            Spot::Main => main.clone(),
            Spot::MainNested => main.join(NESTED),
            Spot::Worktree => linked.clone(),
            Spot::WorktreeNested => linked.join(NESTED),
            Spot::Plain => base.join(PLAIN_DIR),
        };
        let cwd = at(cwd);
        fs::create_dir_all(&cwd).unwrap();
        let cwd = text(&cwd);

        assert_eq!(*place(&cwd), Place::of(&at(project), &at(worktree)));
        assert!(is_remembered(&cwd));
    }

    #[test]
    fn a_remembered_place_is_resolved_again_once_it_expires() {
        let (_temp, base) = canonical_tempdir();
        let root = base.join(LATER_REPO);
        let cwd = root.join(NESTED);
        fs::create_dir_all(&cwd).unwrap();
        let cwd = text(&cwd);
        let now = Instant::now();
        assert_eq!(*place_at(&cwd, now), Place::unresolved(&cwd));

        main_checkout(&root);

        assert_eq!(*place_at(&cwd, now), Place::unresolved(&cwd));
        assert_eq!(*place_at(&cwd, now + REMEMBER_FOR), Place::of(&root, &root));
    }

    #[test]
    fn a_missing_directory_is_its_own_place_and_not_remembered() {
        let (_temp, base) = canonical_tempdir();
        let cwd = text(&base.join(MISSING_DIR));

        assert_eq!(*place(&cwd), Place::unresolved(&cwd));
        assert!(!is_remembered(&cwd), "{MISSING_NOT_REMEMBERED}");
    }

    /// Which source alone knows where a directory was.
    #[derive(Debug, Clone, Copy)]
    enum Known {
        Live,
        AddedBySession,
        RecordedByCaudra,
        AdminEntry,
        GoneMainCheckout,
        ThroughLink,
        ContestedRoot,
        Nothing,
    }

    #[test_case(Known::Live ; "live_checkout")]
    #[test_case(Known::AddedBySession ; "worktree_origin")]
    #[test_case(Known::RecordedByCaudra ; "recorded_worktree")]
    #[test_case(Known::AdminEntry ; "prunable_admin_entry")]
    #[test_case(Known::GoneMainCheckout ; "gone_main_checkout")]
    #[test_case(Known::ThroughLink ; "removed_directory_behind_a_symlink")]
    #[test_case(Known::ContestedRoot ; "root_two_repositories_claim")]
    #[test_case(Known::Nothing ; "unresolved")]
    fn backfill_places_a_directory_from_what_still_knows_it(known: Known) {
        let (_temp, base) = canonical_tempdir();
        let (main, linked) = linked_pair(&base);
        let gone_repo = base.join(GONE_REPO);
        let added = base.join(ADDED_WORKTREE);
        let recorded = base.join(RECORDED_WORKTREE);
        let pruned = base.join(PRUNABLE_ADMIN);
        linked_worktree(
            &main.join(GIT_MARKER),
            PRUNABLE_ADMIN,
            &pruned,
            BRANCH,
            Links::Absolute,
        );
        fs::remove_dir_all(&pruned).unwrap();
        let (cwd, project, worktree) = match known {
            Known::Live => (linked.join(NESTED), main.clone(), linked.clone()),
            Known::AddedBySession => (added.join(NESTED), gone_repo.clone(), added.clone()),
            Known::RecordedByCaudra => (recorded.clone(), gone_repo.clone(), recorded.clone()),
            Known::AdminEntry => (pruned.join(NESTED), main.clone(), pruned.clone()),
            Known::GoneMainCheckout => (gone_repo.join(NESTED), gone_repo.clone(), gone_repo),
            Known::ThroughLink => {
                let link = base.join(LINK_DIR);
                link_directory(&base, &link);
                (
                    link.join(PRUNABLE_ADMIN).join(NESTED),
                    main.clone(),
                    pruned.clone(),
                )
            }
            Known::ContestedRoot => {
                let cwd = added.join(NESTED);
                (cwd.clone(), cwd.clone(), cwd)
            }
            Known::Nothing => {
                let cwd = PathBuf::from(UNRESOLVED_CWD);
                (cwd.clone(), cwd.clone(), cwd)
            }
        };
        if matches!(known, Known::Live) {
            fs::create_dir_all(&cwd).unwrap();
        }
        let state = StateDir::from_path(base.join(STATE_DIR));
        let mut session: Session<Value, Value, Value> = Session::new(MODEL, &text(&main));
        session.save(&state).unwrap();
        let database = SessionDatabase::open_state(&state).unwrap();
        let connection = database.connection();
        let gone_common = text(&base.join(GONE_REPO).join(GIT_MARKER));
        connection
            .execute(
                "INSERT INTO worktree_origins (repository, root, session_id, created_at) \
                 VALUES (?1, ?2, ?3, 0)",
                params![gone_common, text(&added), session.id.as_bytes().as_slice()],
            )
            .unwrap();
        if matches!(known, Known::ContestedRoot) {
            connection
                .execute(
                    "INSERT INTO worktree_origins (repository, root, session_id, created_at) \
                     VALUES (?1, ?2, ?3, 0)",
                    params![
                        text(&base.join(OTHER_REPO).join(GIT_MARKER)),
                        text(&added),
                        session.id.as_bytes().as_slice()
                    ],
                )
                .unwrap();
        }
        connection
            .execute(
                "INSERT INTO state (scope, key, value, updated_at) VALUES (?1, ?2, ?3, 0)",
                params![
                    SCOPE_GLOBAL,
                    RECORDED_WORKTREES_KEY,
                    json!({ text(&recorded): { "repository": gone_common, "admin": "" } })
                        .to_string()
                ],
            )
            .unwrap();
        for seeded in [main.clone(), cwd] {
            connection
                .execute(
                    "INSERT INTO usage_ledger (bucket_start, provider, model, cwd, purpose, \
                     ephemeral, subscription, input_tokens, output_tokens, cache_creation, \
                     cache_read, cost, priced_turns, unpriced_turns) \
                     VALUES (0, 'p', 'm', ?1, 'chat', 0, 0, 1, 1, 0, 0, 0.0, 1, 0)",
                    [text(&seeded)],
                )
                .unwrap();
        }

        backfill(connection).unwrap();

        let placed: Vec<(String, String)> = connection
            .prepare("SELECT project, worktree FROM usage_ledger WHERE cwd <> ?1")
            .unwrap()
            .query_map([text(&main)], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(placed, [(text(&project), text(&worktree))]);
    }

    fn link_directory(target: &Path, link: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(target, link).unwrap();
    }

    fn text(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }
}
