//! Binds this machine's folders to projects that hold across machines.
//!
//! A folder is keyed by its path-keyed local id, so a linked worktree shares
//! its main checkout's binding. The first lookup of a folder matches its
//! fingerprint against the registry and stores the verdict; later lookups
//! read the binding and take the fingerprint again only once a day. Lookups
//! block on the database and on git, so callers keep them off async
//! executors.

mod holders;
mod manage;
mod marker;
pub mod matching;
pub mod operator;
mod resolve;
pub mod sync;

use std::collections::{BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use caudra_config::ProjectsConfig;
use caudra_config::limits::Refusal;
use caudra_config::projects::AUTO_BIND_DEFAULT;
use caudra_config::spaces::SpaceContext;
use caudra_files::fs::confined;
use caudra_files::scm::fingerprint::{Fingerprint, FingerprintKind, fingerprint};
use caudra_storage::auth::now_millis;
use caudra_storage::checkout::{self, Checkout};
use caudra_storage::id::SpaceId;
use caudra_storage::paths::canonicalize_clean;
use caudra_storage::project_identity::{ProjectId, ProjectMatch, ProjectResolver, Subpath};
use caudra_storage::project_registry::{
    Binding, BindingState, DecidedBy, Decision, LOCAL_NODE, ProjectKind, ProjectRegistry,
    ProjectRegistryError,
};
use caudra_storage::projects::{
    self as stored, AdoptReport, local_project_id, project_id, project_root, state_root,
};
use caudra_storage::sessions::{SessionDatabase, SessionError};
use caudra_storage::spaces::Access;
use caudra_storage::{StateClass, StateDir};
use thiserror::Error;
use tracing::warn;

pub(crate) use holders::{BoundFolder, current_access, held_access, holding, keeper_home};
pub use holders::{BoundFolders, kept_access};
pub use manage::{
    FolderStatus, ListedProject, NamedProject, ProjectList, ProjectStatus, bind_named, list,
    lookup, merge, rename, show,
};
pub use marker::{MARKER_PATH, write_marker};

#[cfg(debug_assertions)]
use crate::engine::run_in_process;
use matching::evidence;
use resolve::Resolver;

const SUBPATH_SEPARATOR: &str = "/";
const HOUR_MS: u64 = 60 * 60 * 1000;
/// How long lookups go without recording that the folder was seen.
const TOUCH_AFTER_MS: u64 = HOUR_MS;
/// How old a folder's fingerprint gets before a lookup takes it again.
const RECHECK_AFTER_MS: u64 = 24 * HOUR_MS;
/// How long an absent folder of General is kept before it is forgotten.
const PRUNE_AFTER_MS: u64 = 90 * 24 * HOUR_MS;
/// The issuer of a project first known from a checkout's marker.
const MARKER_ISSUER: &str = "marker";
/// The revision of a project taken under an id issued elsewhere.
const ADOPTED_REVISION: u64 = 1;
pub(crate) const GIT_MARKER: &str = ".git";
#[cfg(debug_assertions)]
pub const CLIENT_SPACE: &str = "Client";
const UNKNOWN_NAME: &str = "no project named";
const AMBIGUOUS_NAME: &str = "more than one project is named";
const CHOOSE_ID: &str = "choose an id";
const NOT_BOUND: &str = "this folder has no bound project; use `caudra project bind` first";
const NO_STATUS: &str = "the resolved folder no longer has a registry entry; try again";
const UNKNOWN_FOLDER: &str = "no folder is known by local id";
const READ_AGAIN: &str = "read the projects again";

/// Each state directory's kept resolver, by its persistent path.
static RESOLVERS: LazyLock<Mutex<HashMap<PathBuf, Arc<Resolver>>>> = LazyLock::new(Mutex::default);

#[derive(Debug, Error)]
pub enum ProjectsError {
    #[error(transparent)]
    Registry(#[from] ProjectRegistryError),
    #[error(transparent)]
    Storage(#[from] SessionError),
    #[error(transparent)]
    Space(#[from] Refusal),
    #[error("the folder's fingerprint could not be encoded: {0}")]
    Fingerprint(#[from] serde_json::Error),
    #[error("{MARKER_PATH}: {0}")]
    Marker(#[from] confined::Error),
    #[error("{MARKER_PATH} is not UTF-8")]
    MarkerEncoding,
    #[error("{MARKER_PATH} must hold only `id = \"prj_…\"`: {0}")]
    MarkerSyntax(#[from] toml::de::Error),
    #[error("{MARKER_PATH} already names project {0}; force replaces it")]
    MarkerTaken(ProjectId),
    #[error("{UNKNOWN_NAME} {0:?}; see `caudra project list`")]
    UnknownName(String),
    #[error("{AMBIGUOUS_NAME} {name:?}; {CHOOSE_ID}: {ids}")]
    AmbiguousName { name: String, ids: String },
    #[error("{NOT_BOUND}")]
    NotBound,
    #[error("{NO_STATUS}")]
    NoStatus,
    #[error("{UNKNOWN_FOLDER} {0:?}; {READ_AGAIN}")]
    UnknownFolder(String),
}

/// The resolver sessions ask which project a folder belongs to, binding
/// as `config` says from now on. See [`shared`].
pub fn resolver(state: &StateDir, config: &ProjectsConfig) -> Arc<dyn ProjectResolver> {
    let resolver = kept(state);
    resolver.set_auto_bind(config.auto_bind);
    resolver
}

/// This process's resolver for `state`, made once and kept, so every lookup
/// reuses its database connection. It binds as the config [`resolver`] or
/// [`resolve_session`] last passed says, and by default before either.
pub fn shared(state: &StateDir) -> Arc<dyn ProjectResolver> {
    kept(state)
}

/// `cwd`'s project as [`shared`] answers it, or why it cannot be told, for a
/// caller that must not take the one for the other. Blocks.
pub(crate) fn find(
    state: &StateDir,
    cwd: &Path,
    space: SpaceId,
) -> Result<Option<ProjectMatch>, ProjectsError> {
    kept(state).find(&Folder::of(cwd), space, now_millis())
}

/// Resolves the folder a session of `space` starts in, so the registry knows
/// it even when nothing else asks, binding as `config` says. Blocks.
pub fn resolve_session(
    state: &StateDir,
    config: &ProjectsConfig,
    cwd: &Path,
    space: SpaceId,
) -> Option<ProjectMatch> {
    resolver(state, config).project_for(cwd, space)
}

/// The kept resolver for `state`, made on first use after a sweep of the
/// folders that are gone.
fn kept(state: &StateDir) -> Arc<Resolver> {
    let mut resolvers = RESOLVERS.lock().unwrap_or_else(PoisonError::into_inner);
    let resolver = resolvers
        .entry(state.persistent_path().to_path_buf())
        .or_insert_with(|| {
            let resolver = Resolver::new(state.clone(), AUTO_BIND_DEFAULT);
            if let Err(error) =
                resolver.with_registry(|registry| sweep_registry(registry, now_millis()))
            {
                warn!(%error, "cannot sweep the project bindings of folders that are gone");
            }
            Arc::new(resolver)
        });
    Arc::clone(resolver)
}

/// Marks absent the folders whose checkout is gone, and forgets those absent
/// for 90 days while no project belongs to another space.
pub fn sweep(state: &StateDir, now: u64) -> Result<(), ProjectsError> {
    sweep_registry(&open(state)?.project_registry(), now)
}

/// Binds `cwd`'s folder to `project` as `by` decided, and records the
/// folder's evidence for the project.
pub fn bind(
    state: &StateDir,
    cwd: &Path,
    project: ProjectId,
    by: DecidedBy,
) -> Result<ProjectMatch, ProjectsError> {
    bind_with_marker(state, cwd, project, by, None)
}

/// Makes the space [`CLIENT_SPACE`] with a project of that name, which `folder` is bound to, for
/// tests: no session of another space may work in `folder` then.
#[cfg(debug_assertions)]
pub fn client_space(state: &StateDir, folder: &Path) -> SpaceId {
    run_in_process();
    let database = open(state).unwrap();
    let space = database.spaces().made(CLIENT_SPACE);
    let registry = database.project_registry();
    let project = registry
        .create(CLIENT_SPACE, ProjectKind::Folder, LOCAL_NODE, false)
        .unwrap()
        .id;
    registry.place(project, space).unwrap();
    bind(state, folder, project, DecidedBy::Operator).unwrap();
    space
}

fn bind_with_marker(
    state: &StateDir,
    cwd: &Path,
    project: ProjectId,
    by: DecidedBy,
    force_marker: Option<bool>,
) -> Result<ProjectMatch, ProjectsError> {
    let database = open(state)?;
    let folder = Folder::of(cwd);
    let fingerprint = fingerprint(&folder.tree);
    let now = now_millis();
    database.project_registry().atomically(|registry| {
        let project = registry
            .get(project)?
            .ok_or(ProjectRegistryError::NotFound(project))?
            .id;
        registry.record_evidence(project, LOCAL_NODE, &evidence(&fingerprint), now)?;
        settle(registry, &folder, bound(project, by), &fingerprint, now)?;
        if let Some(force) = force_marker {
            write_marker(&folder.tree, project, force)?;
        }
        Ok(folder.matched(project, Some(by)))
    })
}

/// Refuses every project for `cwd`'s folder, as the operator decided, so no
/// evidence binds it again.
pub fn unbind(state: &StateDir, cwd: &Path) -> Result<(), ProjectsError> {
    let database = open(state)?;
    let folder = Folder::of(cwd);
    settle(
        &database.project_registry(),
        &folder,
        refused(),
        &fingerprint(&folder.tree),
        now_millis(),
    )
}

/// `cwd`'s folder as it stands with its project, without deciding anything.
pub fn status(state: &StateDir, cwd: &Path) -> Result<Option<Binding>, ProjectsError> {
    Ok(open(state)?
        .project_registry()
        .binding(&Folder::of(cwd).local_id)?)
}

/// Every folder of this machine that Caudra knows, without deciding anything.
pub(crate) fn bound_folders(state: &StateDir) -> Result<BoundFolders, ProjectsError> {
    kept(state).with_registry(|registry| Ok(BoundFolders::read(registry)?))
}

/// What a session of `space` at `cwd` may do with what follows the project of
/// its folder, such as the browser profile there. Blocks.
pub fn folder_access(
    state: &StateDir,
    cwd: &Path,
    space: &SpaceContext,
) -> Result<Option<Access>, ProjectsError> {
    current_access(space, || {
        Ok(bound_folders(state)?.keeper_at(cwd, &local_project_id(cwd)))
    })
}

/// Where the sessions of this machine work or once spent something, by the id
/// their notes are kept under and by the one they were kept under before a
/// repository was made around the folder.
pub(crate) fn session_folders(state: &StateDir) -> Result<HashMap<String, PathBuf>, ProjectsError> {
    let database = open(state)?;
    let sessions = database.local_session_locations()?.into_iter();
    let folders: BTreeSet<_> = sessions
        .map(|session| session.cwd)
        .chain(database.recorded_places()?.into_keys())
        .collect();
    let places = |folder: String| {
        let folder = Path::new(&folder);
        let place = canonicalize_clean(folder);
        [
            (local_project_id(folder), state_root(&place)),
            (project_id(folder), place),
        ]
    };
    Ok(folders.into_iter().flat_map(places).collect())
}

/// Imports the notes and plans the linked checkout at `cwd` kept before it
/// shared those of its repository, once. Those of another space stay where they
/// are: an agent can write the files that link a folder to its own repository.
/// Blocks.
pub fn adopt_checkout_state(state: &StateDir, cwd: &Path) -> Result<AdoptReport, ProjectsError> {
    let Some(linked) = checkout::discover(cwd).filter(Checkout::is_linked) else {
        return Ok(AdoptReport::default());
    };
    let database = open(state)?;
    let read = || BoundFolders::read(&database.project_registry());
    let (folders, tree) = BoundFolders::with_spaces(&database.spaces(), read)?;
    if tree.is_divided() {
        let home = |local_id: &str, place: &Path| {
            keeper_home(&tree, folders.keeper(local_id, Some(place)))
        };
        let own = home(&project_id(&project_root(cwd)), &linked.root);
        if own != home(&local_project_id(cwd), &linked.main_root) {
            return Ok(AdoptReport::default());
        }
    }
    Ok(stored::adopt_checkout_state(state, cwd).map_err(SessionError::from)?)
}

fn open(state: &StateDir) -> Result<SessionDatabase, SessionError> {
    SessionDatabase::open_state(&state.for_class(StateClass::Persistent))
}

fn sweep_registry(registry: &ProjectRegistry<'_>, now: u64) -> Result<(), ProjectsError> {
    for binding in registry.bindings()? {
        if binding.decision.state != BindingState::Absent
            && matches!(Path::new(&binding.root).try_exists(), Ok(false))
        {
            registry.mark_absent(&binding.local_id, now)?;
        }
    }
    registry.prune_absent_before(now.saturating_sub(PRUNE_AFTER_MS))?;
    Ok(())
}

/// Stores `decision` for the folder, keeping the rest of its binding.
fn settle(
    registry: &ProjectRegistry<'_>,
    folder: &Folder,
    decision: Decision,
    fingerprint: &Fingerprint,
    now: u64,
) -> Result<(), ProjectsError> {
    if !registry.set_state(&folder.local_id, &decision, now)? {
        registry.upsert_binding(&folder.binding(decision, fingerprint, now)?)?;
    }
    Ok(())
}

fn bound(project: ProjectId, by: DecidedBy) -> Decision {
    Decision {
        state: BindingState::Bound,
        project: Some(project),
        decided_by: Some(by),
        candidates: Vec::new(),
    }
}

/// Every project refused for a folder, as the operator decided.
fn refused() -> Decision {
    Decision {
        state: BindingState::Refused,
        project: None,
        decided_by: Some(DecidedBy::Operator),
        candidates: Vec::new(),
    }
}

fn project_kind(fingerprint: &Fingerprint) -> ProjectKind {
    match fingerprint.kind {
        FingerprintKind::Git => ProjectKind::Git,
        FingerprintKind::Folder => ProjectKind::Folder,
    }
}

/// A working directory as binding sees it.
pub(crate) struct Folder {
    /// The checkout the directory is in, which the fingerprint and the
    /// marker come from.
    pub(crate) tree: PathBuf,
    /// Where the checkout's state lives: a linked worktree's main checkout.
    pub(crate) state_root: PathBuf,
    pub(crate) local_id: String,
    subpath: Subpath,
}

/// Binding key and effective checkout-relative folder, using the session resolver's
/// canonicalization without refreshing bindings or writing from a read snapshot.
pub fn binding_location(cwd: &Path) -> (String, Subpath) {
    let folder = Folder::of(cwd);
    (folder.local_id, folder.subpath)
}

impl Folder {
    /// `cwd` with its path made canonical, so every spelling of a folder
    /// lands on one binding. A directory without a repository above it
    /// belongs to the nearest marked directory it is in, if any.
    pub(crate) fn of(cwd: &Path) -> Self {
        let cwd = canonicalize_clean(cwd);
        let root = project_root(&cwd);
        let plain = root == cwd && !cwd.join(GIT_MARKER).exists();
        let (base, tree) = match plain.then(|| marked_ancestor(&cwd)).flatten() {
            Some(marked) => (marked, marked.to_path_buf()),
            None => (cwd.as_path(), root),
        };
        Self {
            subpath: subpath(&cwd, &tree),
            state_root: state_root(base),
            local_id: local_project_id(base),
            tree,
        }
    }

    fn binding(
        &self,
        decision: Decision,
        fingerprint: &Fingerprint,
        now: u64,
    ) -> Result<Binding, ProjectsError> {
        Ok(Binding {
            local_id: self.local_id.clone(),
            bound_ms: (decision.state == BindingState::Bound).then_some(now),
            decision,
            fingerprint: serde_json::to_string(fingerprint)?,
            root: self.state_root.to_string_lossy().into_owned(),
            fingerprinted_ms: now,
            last_seen_ms: now,
        })
    }

    /// Only an operator's binding is confirmed: a marker ships with any clone.
    fn matched(&self, project: ProjectId, decided_by: Option<DecidedBy>) -> ProjectMatch {
        ProjectMatch {
            project,
            subpath: self.subpath.clone(),
            confirmed: decided_by == Some(DecidedBy::Operator),
        }
    }
}

/// The nearest of `dir` and its ancestors holding a project marker.
fn marked_ancestor(dir: &Path) -> Option<&Path> {
    dir.ancestors()
        .find(|ancestor| ancestor.join(MARKER_PATH).is_file())
}

/// `cwd` below `tree`, or the root when it is not plainly below it.
fn subpath(cwd: &Path, tree: &Path) -> Subpath {
    let Ok(relative) = cwd.strip_prefix(tree) else {
        return Subpath::root();
    };
    let names: Option<Vec<&str>> = relative
        .components()
        .map(|component| match component {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect();
    names
        .and_then(|names| names.join(SUBPATH_SEPARATOR).parse().ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::fs;
    use std::process::Command;
    use std::sync::Barrier;
    use std::thread;

    use caudra_config::config_file::CONFIG_FILE;
    use caudra_storage::board::NewCard;
    use caudra_storage::id::SessionId;
    use caudra_storage::project_registry::{EvidenceKind, NodeBinding, ProjectRecord};
    use caudra_storage::projects::project_document_dirs;
    use caudra_storage::secrets::{
        list_remembered_secrets, load_remembered_secret, save_remembered_secret,
    };
    use caudra_storage::sessions::{LedgerEntry, SESSIONS_DB_FILE, StoredTokenUsage};
    use caudra_storage::spaces::{GENERAL, HubTree, ItemKind, SpaceError, scoped};
    use caudra_storage::state::hold_alone;
    use caudra_storage::usage_ledger::LedgerPurpose;
    use event_listener::Listener;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::sync::{HubProjects, NodeProjects, ProjectsFrame, SpacesReport, changed};
    use super::*;
    use crate::StoredSession;
    use crate::code::board::repository_key;
    use crate::memory::collections::tests::shown_in;
    use crate::spaces::check_folder;
    use crate::spaces::owner::{self, Edit};
    use crate::spaces::tests::space;

    const ACTOR: &str = "test";
    const HUB: &str = "node_hub";
    const MACHINE: &str = "node_machine";
    const MODEL: &str = "test/model";
    const REMOTE_URL: &str = "https://github.com/owner/repo.git";
    const RENAMED_URL: &str = "https://github.com/owner/renamed.git";
    const STATE: &str = "state";
    const FIRST: &str = "first";
    const SECOND: &str = "second";
    const THIRD: &str = "third";
    const WORKTREE: &str = "worktree";
    const REMOVED: &str = "removed";
    const PLAIN: &str = "plain";
    const NESTED: &str = "services/billing";
    const NESTED_SUBPATH: &str = "services/billing/";
    const SOURCE: &str = "src";
    const SOURCE_SUBPATH: &str = "src/";
    const NAME: &str = "repo";
    const NOTES: &str = "notes";
    const OWNER: &str = "owner";
    const NOTE: &str = "note.md";
    const SECRET: &str = "GH_TOKEN";
    const HEIRS_SECRET: &str = "HCLOUD_TOKEN";
    const VALUE: &str = "secret-canary-4711";
    const HEIRS_VALUE: &str = "secret-canary-0815";
    const START: u64 = 1_000_000;
    const SAME_PROJECT: &str = "both checkouts must bind to one project";
    const ONE_PROJECT: &str = "concurrent first lookups must create exactly one project";
    const STAYS_REFUSED: &str = "a folder the operator refused must stay refused";
    const UNCONFIRMED: &str = "only an operator's binding is confirmed";
    const KEPT: &str = "a state directory must keep one resolver per process";
    const FILLED: &str = "a session start must put its folder in the registry";
    const KEPT_AFTER_VANISHING: &str =
        "a folder must stay absent for the whole window after it vanished";
    #[cfg(unix)]
    const ONE_BINDING: &str = "a folder reached through a symlink must share its binding";
    const MARKED_ABOVE: &str = "a subfolder must belong to the marked plain folder above it";
    #[cfg(unix)]
    const LINK: &str = "link";

    struct Fixture {
        _temp: TempDir,
        base: PathBuf,
        state: StateDir,
    }

    impl Fixture {
        fn new() -> Self {
            crate::engine::run_in_process();
            let temp = TempDir::new().unwrap();
            let base = temp.path().canonicalize().unwrap();
            Self {
                state: StateDir::from_path(base.join(STATE)),
                base,
                _temp: temp,
            }
        }

        fn resolver(&self, auto_bind: bool) -> Resolver {
            Resolver::new(self.state.clone(), auto_bind)
        }

        fn folder(&self, name: &str) -> PathBuf {
            let path = self.base.join(name);
            fs::create_dir_all(&path).unwrap();
            path
        }

        /// A repository with a remote and no commit.
        fn unborn(&self, name: &str) -> PathBuf {
            let root = self.folder(name);
            git(&root, &["init", "-q"]);
            git(&root, &["remote", "add", "origin", REMOTE_URL]);
            root
        }

        fn repository(&self, name: &str) -> PathBuf {
            let root = self.unborn(name);
            git(&root, &["commit", "-q", "--allow-empty", "-m", "init"]);
            root
        }

        /// A clone at another path whose origin is the same hosted remote.
        fn clone_of(&self, source: &Path, name: &str) -> PathBuf {
            git(&self.base, &["clone", "-q", source.to_str().unwrap(), name]);
            let root = self.base.join(name);
            git(&root, &["remote", "set-url", "origin", REMOTE_URL]);
            root
        }

        fn binding(&self, cwd: &Path) -> Binding {
            status(&self.state, cwd).unwrap().unwrap()
        }

        fn worktree_of(&self, main: &Path, name: &str) -> PathBuf {
            let worktree = self.base.join(name);
            let path = worktree.to_str().unwrap();
            git(main, &["worktree", "add", "-q", "--detach", path]);
            worktree
        }

        /// A session of General in `cwd` that spent nothing, so no place is recorded for it.
        fn unused_session_in(&self, cwd: &Path) -> SessionId {
            let mut session = StoredSession::new(MODEL, cwd.to_str().unwrap());
            session.set_space(Some(GENERAL));
            open(&self.state).unwrap().save(&session, None).unwrap();
            session.id
        }

        /// A session of General that worked in `cwd` and spent something.
        fn session_in(&self, cwd: &Path) -> SessionId {
            let session = self.unused_session_in(cwd);
            open(&self.state)
                .unwrap()
                .record_usage(&LedgerEntry {
                    bucket_start: 0,
                    provider: MODEL,
                    provider_account: "",
                    model: MODEL,
                    cwd: cwd.to_str().unwrap(),
                    purpose: LedgerPurpose::Chat,
                    ephemeral: false,
                    subscription: false,
                    usage: StoredTokenUsage {
                        input: 1,
                        ..StoredTokenUsage::default()
                    },
                    cost: None,
                })
                .unwrap();
            session
        }

        fn hub_state(&self) -> StateDir {
            StateDir::from_path(self.base.join(HUB))
        }

        fn space_of(&self, session: SessionId) -> Option<SpaceId> {
            let database = open(&self.state).unwrap();
            database.spaces().session_space(session).unwrap()
        }

        fn home_of(&self, project: ProjectId) -> SpaceId {
            let database = open(&self.state).unwrap();
            database.project_registry().home(project).unwrap()
        }

        fn projects(&self) -> Vec<ProjectRecord> {
            open(&self.state)
                .unwrap()
                .project_registry()
                .list()
                .unwrap()
        }

        /// How many root commits and remotes `project` is known by.
        fn known_by(&self, project: ProjectId) -> [usize; 2] {
            let database = open(&self.state).unwrap();
            let known = database.project_registry().evidence(project).unwrap();
            [EvidenceKind::Root, EvidenceKind::Remote].map(|kind| {
                known
                    .iter()
                    .filter(|record| record.evidence.kind == kind)
                    .count()
            })
        }

        fn create_project(&self) -> ProjectId {
            open(&self.state)
                .unwrap()
                .project_registry()
                .create(NAME, ProjectKind::Git, LOCAL_NODE, false)
                .unwrap()
                .id
        }
    }

    /// Moves `project` to `space` as the user does.
    fn move_to_space(state: &StateDir, project: ProjectId, space: SpaceId) {
        move_together(state, &[project], space);
    }

    fn move_together(state: &StateDir, projects: &[ProjectId], space: SpaceId) {
        let expected = open(state).unwrap().spaces().revision().unwrap();
        let config = state.path().with_file_name(CONFIG_FILE);
        let items = projects.iter();
        let edit = Edit::Hold {
            space,
            items: items
                .map(|id| (ItemKind::Project, id.to_string()))
                .collect(),
            access: Some(Access::Home),
        };
        owner::edit(state, &config, expected, edit, ACTOR, true).unwrap();
    }

    #[test_case(true ; "id")]
    #[test_case(false ; "unique name")]
    fn project_lookup(by_id: bool) {
        let fixture = Fixture::new();
        let id = fixture.create_project();
        let selector = if by_id {
            id.to_string()
        } else {
            NAME.to_owned()
        };
        assert_eq!(lookup(&fixture.state, &selector).unwrap().id, id);
    }

    #[test]
    fn project_lookup_errors_identify_the_choices() {
        let fixture = Fixture::new();
        assert!(
            matches!(lookup(&fixture.state, NAME), Err(ProjectsError::UnknownName(name)) if name == NAME)
        );
        let choices = [fixture.create_project(), fixture.create_project()];
        let error = lookup(&fixture.state, NAME).unwrap_err().to_string();
        assert!(error.contains(AMBIGUOUS_NAME));
        assert!(choices.iter().all(|id| error.contains(&id.to_string())));
    }

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args(["-c", "user.name=test", "-c", "user.email=test@example.test"])
            .args(args)
            .current_dir(dir)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    fn rebind(fixture: &Fixture, folder: &Path) {
        let other = fixture.create_project();
        bind(&fixture.state, folder, other, DecidedBy::Auto).unwrap();
    }

    fn confirm(fixture: &Fixture, folder: &Path) {
        let project = fixture.binding(folder).decision.project.unwrap();
        bind(&fixture.state, folder, project, DecidedBy::Operator).unwrap();
    }

    fn refuse(fixture: &Fixture, folder: &Path) {
        unbind(&fixture.state, folder).unwrap();
    }

    fn change_state(fixture: &Fixture, folder: &Path, state: BindingState) {
        let Binding {
            local_id, decision, ..
        } = fixture.binding(folder);
        let database = open(&fixture.state).unwrap();
        let registry = database.project_registry();
        let decision = Decision { state, ..decision };
        registry.set_state(&local_id, &decision, START).unwrap();
    }

    fn merge_away(fixture: &Fixture, folder: &Path) {
        let project = fixture.binding(folder).decision.project.unwrap();
        merge(&fixture.state, project, fixture.create_project()).unwrap();
    }

    /// Stores that [`MACHINE`] reported the `folder` in its root, which is its id
    /// too.
    fn report(fixture: &Fixture, folder: &str, decision: Decision) {
        let folder = NodeBinding {
            node: MACHINE.to_owned(),
            local_id: folder.to_owned(),
            decision,
            display_path: format!("/{folder}"),
            updated_ms: START,
        };
        let database = open(&fixture.state).unwrap();
        let registry = database.project_registry();
        registry.upsert_node_binding(&folder).unwrap();
    }

    #[test_case(|_, _| (), true ; "that_still_stands")]
    #[test_case(|fixture, folder| change_state(fixture, folder, BindingState::Stale), true ; "whose_files_say_otherwise")]
    #[test_case(merge_away, true ; "whose_project_merged_into_another")]
    #[test_case(rebind, false ; "replaced_by_another")]
    #[test_case(confirm, false ; "the_user_confirmed")]
    #[test_case(refuse, false ; "the_user_refused")]
    fn an_answer_settles_only_the_match_it_is_about(meanwhile: fn(&Fixture, &Path), stands: bool) {
        for belongs in [true, false] {
            let fixture = Fixture::new();
            let folder = fixture.folder(FIRST);
            let guess = fixture.create_project();
            bind(&fixture.state, &folder, guess, DecidedBy::Auto).unwrap();
            meanwhile(&fixture, &folder);
            let Binding {
                local_id, decision, ..
            } = fixture.binding(&folder);
            report(&fixture, PLAIN, decision.clone());

            let settled = operator::answer_folder(&fixture.state, &local_id, guess, belongs);
            let on_a_node = operator::node_folder_guessed(&fixture.state, MACHINE, PLAIN, guess);

            let expected = match (stands, belongs) {
                (true, true) => bound(decision.project.unwrap(), DecidedBy::Operator),
                (true, false) => refused(),
                (false, _) => decision,
            };
            assert_eq!([settled.unwrap(), on_a_node.unwrap()], [stands; 2]);
            assert_eq!(fixture.binding(&folder).decision, expected);
        }
    }

    /// The folder of a bare repository has another id than its checkouts.
    #[test_case("repo.git" ; "beside_them")]
    #[test_case("repo/.bare" ; "around_them")]
    fn an_answer_reaches_the_checkouts_of_a_bare_repository(bare: &str) {
        let fixture = Fixture::new();
        let source = fixture.repository(FIRST);
        let clone = ["clone", "-q", "--bare", source.to_str().unwrap(), bare];
        git(&fixture.base, &clone);
        let checkout = fixture.worktree_of(&fixture.base.join(bare), WORKTREE);
        let guess = fixture.create_project();
        bind(&fixture.state, &checkout, guess, DecidedBy::Auto).unwrap();

        let local_id = local_project_id(&checkout);
        let settled = operator::answer_folder(&fixture.state, &local_id, guess, true).unwrap();

        assert!(settled);
        assert!(fixture.binding(&checkout).decision.decided_by == Some(DecidedBy::Operator));
    }

    #[test]
    fn a_folder_is_generals_until_a_session_binds_it() {
        let fixture = Fixture::new();
        let folder = fixture.repository(FIRST);
        let other = space(&fixture.state, NAME);
        let spaces =
            [GENERAL, other].map(|space| SpaceContext::enter(&fixture.state, None, space).unwrap());
        let access = || {
            let of = |space| folder_access(&fixture.state, &folder, space).unwrap();
            spaces.each_ref().map(of)
        };
        assert_eq!(access(), [Some(Access::Home), None]);

        resolve_session(&fixture.state, &ProjectsConfig::default(), &folder, other).unwrap();

        assert_eq!(access(), [None, Some(Access::Home)]);
    }

    #[test_case(true, true ; "auto_bind_binds")]
    #[test_case(false, false ; "auto_bind_off_only_suggests")]
    fn a_session_start_resolves_its_folder_for_every_later_lookup(auto_bind: bool, binds: bool) {
        let fixture = Fixture::new();
        let first = fixture.repository(FIRST);
        let second = fixture.clone_of(&first, SECOND);
        let created = resolve_session(&fixture.state, &ProjectsConfig::default(), &first, GENERAL);
        let config = ProjectsConfig { auto_bind };

        let joined = resolve_session(&fixture.state, &config, &second, GENERAL);

        let [project] = fixture.projects().try_into().expect(FILLED);
        assert_eq!(
            created.map(|found| found.project),
            Some(project.id),
            "{FILLED}"
        );
        assert_eq!(joined.is_some(), binds);
        let memory = crate::memory::visibility::session_resolver(&fixture.state);
        assert!(Arc::ptr_eq(&memory, &shared(&fixture.state)), "{KEPT}");
        assert_eq!(
            memory
                .project_for(&first, GENERAL)
                .map(|found| found.project),
            Some(project.id)
        );
    }

    #[test]
    fn a_new_repository_creates_a_project_that_a_second_clone_joins() {
        let fixture = Fixture::new();
        let first = fixture.repository(FIRST);
        let second = fixture.clone_of(&first, SECOND);
        let resolver = fixture.resolver(true);

        let one = resolver.project_at(&first, GENERAL, START).unwrap();
        let two = resolver.project_at(&second, GENERAL, START).unwrap();

        assert_eq!(one.project, two.project, "{SAME_PROJECT}");
        assert!(!one.confirmed && !two.confirmed, "{UNCONFIRMED}");
        assert_eq!(fixture.projects().len(), 1);
        for root in [&first, &second] {
            let decision = fixture.binding(root).decision;
            assert_eq!(
                (decision.state, decision.decided_by),
                (BindingState::Bound, Some(DecidedBy::Auto))
            );
        }
    }

    #[test]
    fn a_linked_worktree_shares_its_main_binding_with_its_own_subpath() {
        let fixture = Fixture::new();
        let main = fixture.repository(FIRST);
        let worktree = fixture.worktree_of(&main, WORKTREE);
        let nested = worktree.join(SOURCE);
        fs::create_dir_all(&nested).unwrap();
        let resolver = fixture.resolver(true);

        let from_main = resolver.project_at(&main, GENERAL, START).unwrap();
        let from_worktree = resolver.project_at(&nested, GENERAL, START).unwrap();

        assert_eq!(local_project_id(&nested), local_project_id(&main));
        assert_eq!(from_worktree.project, from_main.project, "{SAME_PROJECT}");
        assert_eq!(from_worktree.subpath.as_str(), SOURCE_SUBPATH);
        assert_eq!(fixture.projects().len(), 1);
    }

    #[test]
    fn a_project_moves_with_the_sessions_of_its_space_in_all_its_folders() {
        let fixture = Fixture::new();
        let main = fixture.repository(FIRST);
        let worktree = fixture.worktree_of(&main, WORKTREE);
        let removed = fixture.worktree_of(&main, REMOVED);
        let plain = fixture.folder(PLAIN);
        let resolver = shared(&fixture.state);
        let found = resolver.project_for(&main, GENERAL).unwrap();
        assert!(!found.confirmed, "{UNCONFIRMED}");
        let moving = [&main, &worktree, &removed].map(|cwd| fixture.session_in(cwd));
        let staying = fixture.session_in(&plain);
        let guest = fixture.session_in(&main);
        git(&main, &["worktree", "remove", removed.to_str().unwrap()]);

        let database = open(&fixture.state).unwrap();
        let [space, elsewhere] = [NAME, SECOND].map(|name| space(&fixture.state, name));
        let guests = [guest];
        let spaces = database.spaces();
        assert_eq!(spaces.move_sessions(&guests, elsewhere, ACTOR).unwrap(), 1);
        move_to_space(&fixture.state, found.project, space);

        assert_eq!(moving.map(|id| fixture.space_of(id)), [Some(space); 3]);
        assert_eq!(fixture.space_of(staying), Some(GENERAL));
        assert_eq!(fixture.space_of(guest), Some(elsewhere));
        assert!(resolver.project_for(&main, GENERAL).unwrap().confirmed);
        let tree = spaces.tree().unwrap();
        assert_eq!(
            tree.home(ItemKind::Project, &found.project.to_string()),
            space
        );
    }

    #[test_case(DecidedBy::Operator ; "the_user_bound")]
    #[test_case(DecidedBy::Auto ; "the_move_confirms")]
    fn a_project_moves_with_the_sessions_of_the_folders_inside_one(by: DecidedBy) {
        let fixture = Fixture::new();
        let folder = fixture.folder(PLAIN);
        let session = fixture.session_in(&fixture.folder(&format!("{PLAIN}/{SOURCE}")));
        let project = fixture.create_project();
        bind(&fixture.state, &folder, project, by).unwrap();
        let space = space(&fixture.state, NAME);

        move_to_space(&fixture.state, project, space);

        assert_eq!(fixture.space_of(session), Some(space));
    }

    #[test]
    fn a_folder_the_user_bound_below_a_marker_keeps_its_sessions() {
        let fixture = Fixture::new();
        let outer = fixture.folder(PLAIN);
        let inner = fixture.folder(&format!("{PLAIN}/{SOURCE}"));
        let [inside, around] = [(); 2].map(|()| fixture.create_project());
        bind(&fixture.state, &inner, inside, DecidedBy::Operator).unwrap();
        write_marker(&outer, around, false).unwrap();
        let marked = shared(&fixture.state).project_for(&outer, GENERAL);
        assert_eq!(marked.unwrap().project, around);
        let sessions = [&inner, &outer].map(|cwd| fixture.unused_session_in(cwd));
        let [first, second] = [NAME, SECOND].map(|name| space(&fixture.state, name));
        let homes = || sessions.map(|session| fixture.space_of(session).unwrap());

        move_to_space(&fixture.state, around, first);
        assert_eq!(homes(), [GENERAL, first]);

        move_to_space(&fixture.state, inside, second);
        assert_eq!(homes(), [second, first]);
    }

    /// A session of General, the project it worked on and the one that has its
    /// folder since, both in General.
    type WorkedOn = (SessionId, [ProjectId; 2]);

    /// The session worked in a repository inside `outer`, which `lose` ends.
    fn in_a_lost_repository(fixture: &Fixture, outer: &Path, lose: fn(&Path)) -> WorkedOn {
        let name = outer.join(SECOND);
        let inner = fixture.repository(name.to_str().unwrap());
        let projects = [inner.as_path(), outer].map(|folder| matched(fixture, folder, GENERAL));
        let session = fixture.session_in(&inner);
        lose(&inner);
        (session, projects)
    }

    fn remove(repository: &Path) {
        fs::remove_dir_all(repository).unwrap();
    }

    fn in_a_folder_that_became_a_repository(fixture: &Fixture) -> WorkedOn {
        let worked_on = matched(fixture, &fixture.repository(FIRST), GENERAL);
        let name = format!("{FIRST}/{SECOND}");
        let session = fixture.session_in(&fixture.folder(&name));
        let since = matched(fixture, &fixture.repository(&name), GENERAL);
        (session, [worked_on, since])
    }

    /// An agent can write that marker.
    fn in_a_lost_repository_below_a_marker(fixture: &Fixture) -> WorkedOn {
        let outer = fixture.folder(PLAIN);
        let worked = in_a_lost_repository(fixture, &outer, remove);
        write_marker(&outer, worked.1[1], false).unwrap();
        worked
    }

    /// The user moves only the project that has the folder of the session since.
    #[test_case(|fixture| in_a_lost_repository(fixture, &fixture.repository(FIRST), remove) ; "in_a_repository_that_is_gone")]
    #[test_case(|fixture| in_a_lost_repository(fixture, &fixture.repository(FIRST), |inner| remove(&inner.join(GIT_MARKER))) ; "in_a_folder_that_is_no_repository_anymore")]
    #[test_case(in_a_lost_repository_below_a_marker ; "in_a_repository_that_is_gone_below_a_marker")]
    #[test_case(in_a_folder_that_became_a_repository ; "in_a_folder_that_became_a_repository")]
    fn a_session_stays_with_the_project_it_worked_on(worked: fn(&Fixture) -> WorkedOn) {
        let fixture = Fixture::new();
        let (session, [worked_on, since]) = worked(&fixture);
        let space = space(&fixture.state, NAME);

        move_to_space(&fixture.state, since, space);

        assert_eq!(fixture.home_of(worked_on), GENERAL);
        assert_eq!(fixture.space_of(session), Some(GENERAL));
    }

    #[test]
    fn a_session_goes_with_the_project_it_worked_on_when_both_move() {
        let fixture = Fixture::new();
        let (session, projects) = in_a_folder_that_became_a_repository(&fixture);
        let space = space(&fixture.state, NAME);

        move_together(&fixture.state, &[projects[1], projects[0]], space);

        assert_eq!(fixture.space_of(session), Some(space));
    }

    #[test_case(Fixture::folder ; "a_folder")]
    #[test_case(|fixture, name| fixture.worktree_of(&fixture.repository(FIRST), name) ; "a_linked_checkout")]
    fn a_move_confirms_no_folder_that_holds_one_of_another_space(
        place: fn(&Fixture, &str) -> PathBuf,
    ) {
        let fixture = Fixture::new();
        let outer = fixture.folder(&format!("{PLAIN}/{SOURCE}"));
        let inner = place(&fixture, &format!("{PLAIN}/{SOURCE}/{SECOND}"));
        let [ours, theirs] = [&outer, &inner].map(|folder| {
            let project = fixture.create_project();
            bind(&fixture.state, folder, project, DecidedBy::Marker).unwrap();
            project
        });
        let [space, elsewhere] = [NAME, SECOND].map(|name| space(&fixture.state, name));
        let decider_after = |moves: &[(ProjectId, SpaceId)]| {
            for (project, space) in moves {
                move_to_space(&fixture.state, *project, *space);
            }
            fixture.binding(&outer).decision.decided_by
        };

        let apart = decider_after(&[(theirs, elsewhere), (ours, space)]);
        let generals = fixture.create_project();
        bind(
            &fixture.state,
            &fixture.folder(PLAIN),
            generals,
            DecidedBy::Operator,
        )
        .unwrap();
        let inside_generals = decider_after(&[(ours, GENERAL), (ours, space)]);
        let together = decider_after(&[(theirs, space), (ours, space)]);

        assert_eq!([apart, inside_generals], [Some(DecidedBy::Marker); 2]);
        assert_eq!(together, Some(DecidedBy::Operator));
    }

    /// Binds `folder` to a new project of `space`, as Caudra matches one.
    fn matched(fixture: &Fixture, folder: &Path, space: SpaceId) -> ProjectId {
        let project = fixture.create_project();
        let database = open(&fixture.state).unwrap();
        database.project_registry().place(project, space).unwrap();
        bind(&fixture.state, folder, project, DecidedBy::Auto).unwrap();
        project
    }

    #[test_case(BindingState::Bound, false ; "that_holds_no_other")]
    #[test_case(BindingState::Bound, true ; "that_holds_one_of_that_space")]
    #[test_case(BindingState::Stale, false ; "whose_files_say_otherwise")]
    #[test_case(BindingState::Absent, false ; "that_was_gone")]
    fn a_move_closes_a_matched_folder_to_the_space_around_it(state: BindingState, holds: bool) {
        let fixture = Fixture::new();
        let folder = fixture.folder(PLAIN).join(SOURCE);
        let inside = folder.join(NESTED);
        fs::create_dir_all(&inside).unwrap();
        let owner = bind_around(&fixture, &folder);
        let project = matched(&fixture, &folder, owner);
        if holds {
            matched(&fixture, &inside, owner);
        }
        change_state(&fixture, &folder, state);
        let space = space(&fixture.state, NAME);

        move_to_space(&fixture.state, project, space);

        let decision = fixture.binding(&folder).decision;
        assert_eq!(
            (decision.state, decision.decided_by),
            (state, Some(DecidedBy::Operator))
        );
        let open_to = |folder: &Path| {
            [owner, space].map(|space| {
                let space = SpaceContext::enter(&fixture.state, None, space).unwrap();
                check_folder(&space, folder).is_ok()
            })
        };
        assert_eq!(open_to(&folder), [false, true]);
        assert_eq!(open_to(&inside), [holds, true]);
    }

    #[test_case(bind_apart ; "through_its_own_project")]
    #[test_case(|fixture, folder| { refuse(fixture, folder); bind_around(fixture, folder) } ; "through_the_folder_around_it")]
    #[test_case(|fixture, folder| { matched(fixture, folder, GENERAL); work_in(fixture, folder); GENERAL } ; "through_a_match_in_general_whoever_worked_there")]
    #[test_case(work_in ; "through_the_last_session_there")]
    #[test_case(work_in_a_repository ; "through_the_last_session_in_a_folder_of_the_repository")]
    #[test_case(|fixture, folder| { work_in(fixture, folder); bind_around(fixture, folder) } ; "through_the_folder_around_it_whoever_worked_there")]
    #[test_case(|fixture, folder| { work_in(fixture, folder); keep_a_note(fixture, folder) } ; "through_a_note_whoever_worked_there")]
    #[test_case(|fixture, folder| { work_in(fixture, folder); keep_a_card(fixture, folder) } ; "through_a_card_whoever_worked_there")]
    fn a_folder_split_off_stays_in_the_space_that_had_it(own: fn(&Fixture, &Path) -> SpaceId) {
        let fixture = Fixture::new();
        let folder = fixture.folder(&format!("{PLAIN}/{SOURCE}"));
        let had_it = own(&fixture, &folder);

        let split = operator::split_folder(&fixture.state, &local_project_id(&folder)).unwrap();

        assert_eq!(fixture.home_of(split.id), had_it);
    }

    #[test_case(PLAIN, DecidedBy::Auto, true ; "through_its_own_project")]
    #[test_case(&format!("{PLAIN}/{SOURCE}"), DecidedBy::Operator, true ; "through_the_folder_around_it")]
    #[test_case(&format!("{PLAIN}/{SOURCE}"), DecidedBy::Auto, false ; "with_only_a_match_around_it")]
    fn a_folder_split_off_on_a_linked_machine_stays_in_the_space_that_had_it(
        folder: &str,
        decided_by: DecidedBy,
        had_it: bool,
    ) {
        let fixture = Fixture::new();
        let (project, space) = (fixture.create_project(), space(&fixture.state, NAME));
        let database = open(&fixture.state).unwrap();
        database.project_registry().place(project, space).unwrap();
        report(&fixture, folder, refused());
        report(&fixture, PLAIN, bound(project, decided_by));

        let split = operator::project_for_node_folder(&fixture.state, MACHINE, folder).unwrap();

        assert_eq!(fixture.home_of(split.id) == space, had_it);
    }

    /// A session of another space makes a project while the folders are read.
    #[test]
    fn the_spaces_know_every_project_a_folder_is_bound_to() {
        let fixture = Fixture::new();
        let folder = fixture.repository(FIRST);
        let other = space(&fixture.state, NAME);
        let database = open(&fixture.state).unwrap();
        let read = || {
            resolve_session(&fixture.state, &ProjectsConfig::default(), &folder, other);
            BoundFolders::read(&database.project_registry())
        };

        let (folders, tree) = BoundFolders::with_spaces(&database.spaces(), read).unwrap();

        let keeper = folders.keeper(&local_project_id(&folder), None);
        assert_eq!(keeper_home(&tree, keeper), other);
    }

    #[test]
    fn nobody_reads_the_folders_while_general_is_alone() {
        let fixture = Fixture::new();
        let database = open(&fixture.state).unwrap();
        BoundFolders::with_spaces(&database.spaces(), || unreachable!()).unwrap();
    }

    /// The hub answered for the project before it sent any spaces, as it does
    /// for a machine on a version without them. A project deleted there before
    /// is in the history of the spaces, which nobody used yet.
    #[test]
    fn the_work_on_a_project_follows_it_on_a_linked_machine() {
        let fixture = Fixture::new();
        let main = fixture.repository(FIRST);
        let worktree = fixture.worktree_of(&main, WORKTREE);
        let resolver = shared(&fixture.state);
        let project = resolver.project_for(&main, GENERAL).unwrap().project;
        let deleted = fixture.create_project();
        let machine = open(&fixture.state).unwrap();
        assert!(machine.project_registry().delete(deleted).unwrap());
        let moving = [&main, &worktree].map(|cwd| fixture.session_in(cwd));
        shown_in(&fixture.state, NOTES, GENERAL, &[project]);
        let home_of_notes = || {
            let tree = open(&fixture.state).unwrap().spaces().tree().unwrap();
            tree.home(ItemKind::Memory, NOTES)
        };
        let hub_state = fixture.hub_state();
        let hub = HubProjects::open(&hub_state).unwrap();
        let node = NodeProjects::open(&fixture.state, HUB.to_owned(), None).unwrap();
        let offered = node.offer(&BTreeSet::new(), false).unwrap();
        let answers = hub
            .offer(MACHINE, &offered, &BTreeMap::new(), START)
            .unwrap();
        node.take(&answers[0], None, START).unwrap();
        let install = || {
            let (ProjectsFrame::Spaces(tree), _) = hub.spaces(MACHINE, START).unwrap() else {
                panic!("a hub sends its spaces first");
            };
            node.install(Some(&tree), &[], &SpacesReport::default())
                .unwrap();
        };
        let move_on_the_hub = |name| {
            let space = space(&hub_state, name);
            move_to_space(&hub_state, project, space);
            install();
            space
        };

        let space = move_on_the_hub(NAME);
        assert_eq!(moving.map(|id| fixture.space_of(id)), [Some(space); 2]);
        assert_eq!(home_of_notes(), space);
        assert!(resolver.project_for(&main, GENERAL).unwrap().confirmed);

        let guest = fixture.session_in(&main);
        install();
        assert_eq!(fixture.space_of(guest), Some(GENERAL));

        let elsewhere = move_on_the_hub(SECOND);
        assert_eq!(moving.map(|id| fixture.space_of(id)), [Some(elsewhere); 2]);
        assert_eq!(home_of_notes(), elsewhere);
        assert_eq!(fixture.space_of(guest), Some(GENERAL));
    }

    fn sent_by(hub: &SessionDatabase) -> HubTree {
        hub.spaces().tree_for(MACHINE).unwrap()
    }

    /// What another process reads while the answer of a hub is being applied.
    #[test]
    fn nobody_sees_a_project_of_the_hub_outside_its_space() {
        let fixture = Fixture::new();
        let local = fixture.create_project();
        let hub_state = fixture.hub_state();
        let hub = open(&hub_state).unwrap();
        let theirs = hub
            .project_registry()
            .create(NAME, ProjectKind::Git, LOCAL_NODE, false)
            .unwrap();
        let space = space(&hub_state, NAME);
        move_to_space(&hub_state, theirs.id, space);
        let machine = open(&fixture.state).unwrap();
        let reader = open(&fixture.state).unwrap();
        let seen = || {
            let project = reader.project_registry().canonical(local).unwrap();
            let tree = reader.spaces().tree().unwrap();
            (project, tree.home(ItemKind::Project, &project.to_string()))
        };

        operator::install_tree(&machine, None, HUB, &sent_by(&hub), |registry| {
            registry.take(&theirs)?;
            registry.add_alias(local, theirs.id)?;
            assert_eq!(seen(), (local, GENERAL));
            Ok::<_, ProjectRegistryError>(())
        })
        .unwrap();
        assert_eq!(seen(), (theirs.id, space));
    }

    #[test]
    fn a_refused_tree_reads_no_sessions() {
        let fixture = Fixture::new();
        let hub_state = fixture.hub_state();
        let hub = open(&hub_state).unwrap();
        let project = hub
            .project_registry()
            .create(NAME, ProjectKind::Git, LOCAL_NODE, false)
            .unwrap();
        let theirs = space(&hub_state, NAME);
        move_to_space(&hub_state, project.id, theirs);
        space(&fixture.state, NAME);
        fixture.session_in(&fixture.folder(PLAIN));
        let damage = hold_alone(&fixture.state).unwrap();
        damage
            .execute("UPDATE sessions SET space_id = ?1", [NAME])
            .unwrap();
        damage.execute_batch("COMMIT").unwrap();
        drop(damage);

        let machine = open(&fixture.state).unwrap();
        let nothing = |_: &ProjectRegistry<'_>| Ok::<_, ProjectRegistryError>(());
        let refused = operator::install_tree(&machine, None, HUB, &sent_by(&hub), nothing);
        assert!(matches!(
            refused,
            Err(ProjectRegistryError::Space(SpaceError::OwnSpaces))
        ));
    }

    #[test]
    fn the_secrets_of_a_space_the_hub_deleted_go_to_its_heir() {
        let fixture = Fixture::new();
        let hub_state = fixture.hub_state();
        let hub = open(&hub_state).unwrap();
        let machine = open(&fixture.state).unwrap();
        let config = fixture.base.join(CONFIG_FILE);
        let install = || {
            let nothing = |_: &ProjectRegistry<'_>| Ok::<_, ProjectRegistryError>(());
            operator::install_tree(&machine, Some(&config), HUB, &sent_by(&hub), nothing).unwrap();
        };
        let [deleted, heir] = [NAME, SECOND].map(|name| space(&hub_state, name));
        install();
        for (space, name, value) in [
            (deleted, SECRET, VALUE),
            (deleted, HEIRS_SECRET, VALUE),
            (heir, HEIRS_SECRET, HEIRS_VALUE),
        ] {
            save_remembered_secret(&fixture.state, &scoped(space, name), value).unwrap();
        }

        hub.spaces().delete(deleted, heir, ACTOR).unwrap();
        install();

        let value = |name| load_remembered_secret(&fixture.state, &scoped(heir, name)).unwrap();
        assert_eq!(value(SECRET).as_deref(), Some(VALUE));
        assert_eq!(value(HEIRS_SECRET).as_deref(), Some(HEIRS_VALUE));
        let left = list_remembered_secrets(&fixture.state, deleted).unwrap();
        assert_eq!(left, BTreeSet::new());
    }

    #[test_case("", "" ; "root")]
    #[test_case(NESTED, NESTED_SUBPATH ; "nested")]
    fn a_folder_resolves_with_its_place_in_the_checkout(below: &str, expected: &str) {
        let fixture = Fixture::new();
        let root = fixture.repository(FIRST);
        let cwd = root.join(below);
        fs::create_dir_all(&cwd).unwrap();

        let found = fixture
            .resolver(true)
            .project_at(&cwd, GENERAL, START)
            .unwrap();

        assert_eq!(found.subpath.as_str(), expected);
    }

    #[test]
    fn contradicting_roots_make_the_binding_stale_but_it_is_still_served() {
        let fixture = Fixture::new();
        let root = fixture.repository(FIRST);
        let resolver = fixture.resolver(true);
        let project = resolver.project_at(&root, GENERAL, START).unwrap().project;
        git(&root, &["checkout", "-q", "--orphan", "rewritten"]);
        git(&root, &["commit", "-q", "--allow-empty", "-m", "rewritten"]);

        let soon = resolver.project_at(&root, GENERAL, START + TOUCH_AFTER_MS);
        let state_soon = fixture.binding(&root).decision.state;
        let later = resolver.project_at(&root, GENERAL, START + RECHECK_AFTER_MS);

        assert_eq!(soon.map(|found| found.project), Some(project));
        assert_eq!(state_soon, BindingState::Bound);
        assert_eq!(later.map(|found| found.project), Some(project));
        assert_eq!(fixture.binding(&root).decision.state, BindingState::Stale);
    }

    #[test]
    fn with_auto_bind_off_a_sole_match_is_only_suggested() {
        let fixture = Fixture::new();
        let first = fixture.repository(FIRST);
        let second = fixture.clone_of(&first, SECOND);
        let project = fixture
            .resolver(true)
            .project_at(&first, GENERAL, START)
            .unwrap()
            .project;

        let found = fixture.resolver(false).project_at(&second, GENERAL, START);

        let decision = fixture.binding(&second).decision;
        assert_eq!(found, None);
        assert_eq!(
            (decision.state, decision.candidates),
            (BindingState::Suggested, vec![project])
        );
    }

    #[test]
    fn only_a_new_decision_about_a_folder_is_told() {
        let fixture = Fixture::new();
        let first = fixture.repository(FIRST);
        let second = fixture.clone_of(&first, SECOND);
        fixture.resolver(true).project_at(&first, GENERAL, START);
        let mut now = START;

        let told = [false, false, true, true].map(|auto_bind| {
            let changed = changed();
            now += RECHECK_AFTER_MS;
            fixture
                .resolver(auto_bind)
                .project_at(&second, GENERAL, now);
            changed.discard()
        });

        assert_eq!(told, [true, false, true, false]);
    }

    #[test]
    fn a_plain_folder_stays_pending() {
        let fixture = Fixture::new();
        let plain = fixture.folder(PLAIN);

        assert_eq!(
            fixture.resolver(true).project_at(&plain, GENERAL, START),
            None
        );
        assert_eq!(
            fixture.binding(&plain).decision.state,
            BindingState::Pending
        );
        assert!(fixture.projects().is_empty());
    }

    #[test]
    fn a_plain_folder_gets_a_project_as_soon_as_it_is_a_repository() {
        let fixture = Fixture::new();
        let plain = fixture.folder(PLAIN);
        let resolver = fixture.resolver(true);
        let project = || resolver.project_at(&plain, GENERAL, START);
        assert_eq!(project(), None);

        git(&plain, &["init", "-q"]);

        assert!(project().is_some());
    }

    #[test_case(false ; "matched_with_none")]
    #[test_case(true ; "named_by_a_marker")]
    fn a_project_made_for_a_folder_belongs_to_the_space_that_asks(marked: bool) {
        let fixture = Fixture::new();
        let root = fixture.repository(FIRST);
        if marked {
            write_marker(&root, ProjectId::generate(), false).unwrap();
        }
        let space = space(&fixture.state, NAME);
        let resolver = shared(&fixture.state);

        let made = resolver.project_for(&root, space).unwrap();
        let later = resolver.project_for(&root, GENERAL).unwrap();

        assert_eq!(later, made);
        assert_eq!(fixture.home_of(made.project), space);
    }

    /// Keeps a note for `folder`, which makes it General's.
    fn keep_a_note(fixture: &Fixture, folder: &Path) -> SpaceId {
        let [_, notes] = project_document_dirs(&fixture.state, folder);
        fs::create_dir_all(&notes).unwrap();
        fs::write(notes.join(NOTE), NOTE).unwrap();
        GENERAL
    }

    /// Keeps a card for `folder`, which makes it General's.
    fn keep_a_card(fixture: &Fixture, folder: &Path) -> SpaceId {
        let card = NewCard {
            title: NAME.to_owned(),
            ..NewCard::default()
        };
        let board = repository_key(folder).unwrap();
        open(&fixture.state)
            .unwrap()
            .create_card(&board, card)
            .unwrap();
        GENERAL
    }

    /// Has a session of one space work in `folder` and then one of the space it returns.
    fn work_in(fixture: &Fixture, folder: &Path) -> SpaceId {
        let [first, last] = [SECOND, NAME].map(|name| space(&fixture.state, name));
        let database = open(&fixture.state).unwrap();
        for space in [first, last] {
            resolve_session(&fixture.state, &ProjectsConfig::default(), folder, space);
            let session = fixture.unused_session_in(folder);
            let spaces = database.spaces();
            spaces.move_sessions(&[session], space, ACTOR).unwrap();
        }
        last
    }

    /// [`work_in`] a folder of the repository that it makes of `folder`, which the user keeps
    /// out of every project.
    fn work_in_a_repository(fixture: &Fixture, folder: &Path) -> SpaceId {
        let nested = folder.join(NESTED);
        fs::create_dir_all(&nested).unwrap();
        git(folder, &["init", "-q"]);
        refuse(fixture, folder);
        work_in(fixture, &nested)
    }

    /// Binds `folder` to a project of the space it returns, as the user.
    fn bind_apart(fixture: &Fixture, folder: &Path) -> SpaceId {
        let project = fixture.create_project();
        let owner = space(&fixture.state, OWNER);
        bind(&fixture.state, folder, project, DecidedBy::Operator).unwrap();
        move_to_space(&fixture.state, project, owner);
        owner
    }

    /// [`bind_apart`] for the folder that `folder` is in.
    fn bind_around(fixture: &Fixture, folder: &Path) -> SpaceId {
        bind_apart(fixture, folder.parent().unwrap())
    }

    #[test_case(keep_a_note, false ; "notes_kept_and_no_match")]
    #[test_case(keep_a_note, true ; "notes_kept_and_a_marker_nobody_knows")]
    #[test_case(keep_a_card, false ; "cards_kept_and_no_match")]
    #[test_case(keep_a_card, true ; "cards_kept_and_a_marker_nobody_knows")]
    #[test_case(bind_around, false ; "inside_a_bound_folder_and_no_match")]
    #[test_case(bind_around, true ; "inside_a_bound_folder_and_a_marker_nobody_knows")]
    fn a_project_made_for_a_folder_belongs_to_the_owner_it_has(
        own: fn(&Fixture, &Path) -> SpaceId,
        marked: bool,
    ) {
        let fixture = Fixture::new();
        let owner = own(&fixture, &fixture.folder(FIRST));
        let root = fixture.repository(FIRST);
        if marked {
            write_marker(&root, ProjectId::generate(), false).unwrap();
        }
        let space = space(&fixture.state, NAME);
        let resolver = shared(&fixture.state);

        let made = resolver.project_for(&root, space).unwrap();

        assert_eq!(fixture.home_of(made.project), owner);
        let clone = fixture.clone_of(&root, SECOND);
        let found = resolver.project_for(&clone, GENERAL).unwrap();
        assert_eq!(found.project == made.project, !marked);
    }

    #[test_case(keep_a_card, false ; "cards_kept_and_its_remote")]
    #[test_case(keep_a_card, true ; "cards_kept_and_its_marker")]
    #[test_case(bind_around, false ; "inside_a_bound_folder_and_its_remote")]
    #[test_case(bind_around, true ; "inside_a_bound_folder_and_its_marker")]
    fn a_project_of_another_space_is_only_suggested_for_a_folder_with_an_owner(
        own: fn(&Fixture, &Path) -> SpaceId,
        marked: bool,
    ) {
        let asking: [fn(SpaceId, SpaceId) -> SpaceId; 3] =
            [|space, _| space, |_, owner| owner, |_, _| GENERAL];
        for asking in asking {
            let fixture = Fixture::new();
            let first = fixture.repository(FIRST);
            let space = space(&fixture.state, NAME);
            let resolver = shared(&fixture.state);
            let theirs = resolver.project_for(&first, space).unwrap().project;
            let second = fixture.folder(SECOND);
            match marked {
                true => write_marker(&second, theirs, false).unwrap(),
                false => drop(fixture.clone_of(&first, SECOND)),
            }
            let owner = own(&fixture, &second);

            let found = resolver.project_for(&second, asking(space, owner));

            let decision = fixture.binding(&second).decision;
            assert_eq!(found, None);
            assert_eq!(
                (decision.state, decision.candidates),
                (BindingState::Suggested, vec![theirs])
            );
            bind(&fixture.state, &second, theirs, DecidedBy::Operator).unwrap();
            assert!(resolver.project_for(&second, space).unwrap().confirmed);
        }
    }

    #[test_case(false ; "a_repository_of_nobody")]
    #[test_case(true ; "one_general_keeps_notes_for")]
    fn a_checkout_linked_into_a_folder_brings_along_only_what_is_nobodys(kept: bool) {
        let fixture = Fixture::new();
        let main = fixture.repository(FIRST);
        let worktree = fixture.worktree_of(&main, &format!("{PLAIN}/{WORKTREE}"));
        let mut owner = bind_around(&fixture, &worktree);
        if kept {
            owner = keep_a_note(&fixture, &main);
        }

        let made = shared(&fixture.state).project_for(&worktree, GENERAL);

        assert_eq!(fixture.home_of(made.unwrap().project), owner);
    }

    #[test_case(|_, _| GENERAL, 1 ; "of_nobody")]
    #[test_case(bind_apart, 0 ; "of_another_space")]
    #[test_case(bind_around, 0 ; "inside_a_folder_of_another_space")]
    fn a_checkout_takes_its_notes_only_to_a_repository_of_the_same_space(
        own: fn(&Fixture, &Path) -> SpaceId,
        copied: usize,
    ) {
        let fixture = Fixture::new();
        space(&fixture.state, NAME);
        keep_a_note(&fixture, &fixture.folder(WORKTREE));
        let main = fixture.repository(&format!("{PLAIN}/{FIRST}"));
        let worktree = fixture.worktree_of(&main, WORKTREE);
        own(&fixture, &main);

        let adopted = adopt_checkout_state(&fixture.state, &worktree).unwrap();

        assert_eq!(adopted.copied, copied);
    }

    /// The remote is all that the project has, as when an agent of its space
    /// set it in an empty repository.
    #[test_case(false, false, [[0, 1], [0, 1]] ; "guessed_from_another_space")]
    #[test_case(true, false, [[1, 1], [1, 2]] ; "guessed_from_its_own_space")]
    #[test_case(false, true, [[1, 1], [1, 2]] ; "confirmed_by_the_user")]
    fn a_project_learns_from_a_folder_of_its_space_or_by_the_users_yes(
        own: bool,
        confirmed: bool,
        learned: [[usize; 2]; 2],
    ) {
        let fixture = Fixture::new();
        let theirs = space(&fixture.state, NAME);
        let resolver = fixture.resolver(true);
        let made = resolver.project_at(&fixture.unborn(FIRST), theirs, START);
        let project = made.unwrap().project;
        let folder = fixture.repository(SECOND);
        let opened_in = if own { theirs } else { GENERAL };

        let found = resolver.project_at(&folder, opened_in, START).unwrap();
        assert_eq!(found.project, project, "{SAME_PROJECT}");
        if confirmed {
            bind(&fixture.state, &folder, project, DecidedBy::Operator).unwrap();
        }
        let at_first = fixture.known_by(project);
        git(&folder, &["remote", "set-url", "origin", RENAMED_URL]);
        resolver.project_at(&folder, opened_in, START + RECHECK_AFTER_MS);

        assert_eq!([at_first, fixture.known_by(project)], learned);
    }

    /// The user opened a clone on the hub too, in General, where it looks like
    /// the project of another space that has its remote.
    #[test]
    fn a_guess_on_the_hub_takes_no_project_of_a_machine() {
        let fixture = Fixture::new();
        let hub_state = fixture.hub_state();
        let theirs = space(&hub_state, NAME);
        let on_the_hub = Resolver::new(hub_state.clone(), true);
        let made = on_the_hub.project_at(&fixture.unborn(FIRST), theirs, START);
        let clone = fixture.repository(SECOND);
        let guessed = on_the_hub.project_at(&clone, GENERAL, START);
        assert_eq!(guessed, made, "{SAME_PROJECT}");
        let on_the_machine = fixture.clone_of(&clone, THIRD);
        let resolver = fixture.resolver(true);
        let own = resolver
            .project_at(&on_the_machine, GENERAL, START)
            .unwrap();

        let hub = HubProjects::open(&hub_state).unwrap();
        let node = NodeProjects::open(&fixture.state, HUB.to_owned(), None).unwrap();
        let offered = node.offer(&BTreeSet::new(), false).unwrap();
        hub.offer(MACHINE, &offered, &BTreeMap::new(), START)
            .unwrap();

        let database = open(&hub_state).unwrap();
        let registry = database.project_registry();
        assert_eq!(registry.canonical(own.project).unwrap(), own.project);
        assert_eq!(registry.home(own.project).unwrap(), GENERAL);
    }

    #[test_case(true, BindingState::Bound ; "auto_bind_binds")]
    #[test_case(false, BindingState::Suggested ; "auto_bind_off_suggests")]
    fn a_marker_adopts_the_project_it_names(auto_bind: bool, expected: BindingState) {
        let fixture = Fixture::new();
        let plain = fixture.folder(PLAIN);
        let project = ProjectId::generate();
        write_marker(&plain, project, false).unwrap();

        let found = fixture
            .resolver(auto_bind)
            .project_at(&plain, GENERAL, START);

        let decision = fixture.binding(&plain).decision;
        assert_eq!(decision.state, expected);
        assert_eq!(decision.decided_by, Some(DecidedBy::Marker));
        assert_eq!(
            found,
            auto_bind.then(|| ProjectMatch {
                project,
                subpath: Subpath::root(),
                confirmed: false,
            }),
            "{UNCONFIRMED}"
        );
        let [adopted] = fixture.projects().try_into().unwrap();
        assert_eq!(
            (adopted.id, adopted.issued_by.as_str()),
            (project, MARKER_ISSUER)
        );
    }

    #[test]
    fn a_marker_naming_another_project_is_replaced_only_by_force() {
        let fixture = Fixture::new();
        let plain = fixture.folder(PLAIN);
        let first = ProjectId::generate();
        let second = ProjectId::generate();
        write_marker(&plain, first, false).unwrap();

        let refused = write_marker(&plain, second, false);
        write_marker(&plain, first, false).unwrap();
        write_marker(&plain, second, true).unwrap();

        assert!(matches!(refused, Err(ProjectsError::MarkerTaken(found)) if found == first));
        assert_eq!(marker::read(&plain), Some(second));
    }

    #[test]
    fn an_operator_binding_is_confirmed_and_an_unbound_folder_stays_refused() {
        let fixture = Fixture::new();
        let plain = fixture.folder(PLAIN);
        let project = fixture.create_project();
        let resolver = fixture.resolver(true);
        assert_eq!(resolver.project_at(&plain, GENERAL, START), None);

        let bound = bind(&fixture.state, &plain, project, DecidedBy::Operator).unwrap();
        let resolved = resolver.project_at(&plain, GENERAL, START);
        unbind(&fixture.state, &plain).unwrap();
        let refused = resolver.project_at(&plain, GENERAL, START + RECHECK_AFTER_MS);
        open(&fixture.state)
            .unwrap()
            .project_registry()
            .mark_absent(&local_project_id(&plain), START)
            .unwrap();
        let back = resolver.project_at(&plain, GENERAL, START + 2 * RECHECK_AFTER_MS);

        assert!(bound.confirmed);
        assert_eq!(resolved, Some(bound));
        assert_eq!((refused, back), (None, None), "{STAYS_REFUSED}");
        assert_eq!(
            fixture.binding(&plain).decision.state,
            BindingState::Refused
        );
    }

    #[test]
    fn a_registry_nobody_can_read_is_not_taken_for_a_folder_without_a_project() {
        let fixture = Fixture::new();
        let plain = fixture.folder(PLAIN);
        fs::create_dir_all(fixture.state.persistent_path().join(SESSIONS_DB_FILE)).unwrap();

        assert!(find(&fixture.state, &plain, GENERAL).is_err());
        assert_eq!(shared(&fixture.state).project_for(&plain, GENERAL), None);
    }

    #[test]
    fn a_folder_that_comes_back_is_bound_to_its_project_again() {
        let fixture = Fixture::new();
        let root = fixture.repository(FIRST);
        let resolver = fixture.resolver(true);
        let project = resolver.project_at(&root, GENERAL, START).unwrap().project;
        open(&fixture.state)
            .unwrap()
            .project_registry()
            .mark_absent(&local_project_id(&root), START)
            .unwrap();

        let back = resolver.project_at(&root, GENERAL, START + TOUCH_AFTER_MS);

        assert_eq!(back.map(|found| found.project), Some(project));
        assert_eq!(fixture.binding(&root).decision.state, BindingState::Bound);
    }

    #[test]
    fn a_sweep_marks_gone_folders_absent_then_forgets_them() {
        let fixture = Fixture::new();
        let root = fixture.repository(FIRST);
        fixture
            .resolver(true)
            .project_at(&root, GENERAL, START)
            .unwrap();
        fs::remove_dir_all(&root).unwrap();

        sweep(&fixture.state, START).unwrap();
        let absent = fixture.binding(&root).decision.state;
        sweep(&fixture.state, START + PRUNE_AFTER_MS + 1).unwrap();

        assert_eq!(absent, BindingState::Absent);
        assert_eq!(status(&fixture.state, &root).unwrap(), None);
    }

    #[test]
    fn a_folder_long_unseen_is_kept_for_the_whole_window_after_it_vanishes() {
        let fixture = Fixture::new();
        let root = fixture.repository(FIRST);
        fixture
            .resolver(true)
            .project_at(&root, GENERAL, START)
            .unwrap();
        fs::remove_dir_all(&root).unwrap();
        let vanished = START + PRUNE_AFTER_MS + 1;

        sweep(&fixture.state, vanished).unwrap();
        let kept = status(&fixture.state, &root).unwrap();
        sweep(&fixture.state, vanished + PRUNE_AFTER_MS + 1).unwrap();

        assert_eq!(
            kept.map(|binding| binding.decision.state),
            Some(BindingState::Absent),
            "{KEPT_AFTER_VANISHING}"
        );
        assert_eq!(status(&fixture.state, &root).unwrap(), None);
    }

    #[cfg(unix)]
    #[test]
    fn every_spelling_of_a_folder_lands_on_one_binding() {
        let fixture = Fixture::new();
        let plain = fixture.folder(PLAIN);
        let link = fixture.base.join(LINK);
        std::os::unix::fs::symlink(&plain, &link).unwrap();
        let project = fixture.create_project();

        let bound = bind(&fixture.state, &link, project, DecidedBy::Operator).unwrap();
        let through_real = fixture.resolver(true).project_at(&plain, GENERAL, START);

        assert_eq!(through_real, Some(bound), "{ONE_BINDING}");
        assert_eq!(fixture.binding(&link), fixture.binding(&plain));
    }

    #[test]
    fn a_subfolder_of_a_marked_plain_folder_belongs_to_its_project() {
        let fixture = Fixture::new();
        let plain = fixture.folder(PLAIN);
        let nested = plain.join(NESTED);
        fs::create_dir_all(&nested).unwrap();
        let project = ProjectId::generate();
        write_marker(&plain, project, false).unwrap();

        let found = fixture.resolver(true).project_at(&nested, GENERAL, START);

        assert_eq!(
            found.map(|found| (found.project, found.subpath.as_str().to_owned())),
            Some((project, NESTED_SUBPATH.to_owned())),
            "{MARKED_ABOVE}"
        );
        assert_eq!(fixture.binding(&nested), fixture.binding(&plain));
    }

    #[test]
    fn same_project_follows_a_merge() {
        let fixture = Fixture::new();
        let kept = fixture.create_project();
        let merged = fixture.create_project();
        let other = fixture.create_project();
        open(&fixture.state)
            .unwrap()
            .project_registry()
            .merge(merged, kept)
            .unwrap();
        let resolver = fixture.resolver(true);

        assert!(resolver.same_project(&merged, &kept));
        assert!(!resolver.same_project(&merged, &other));
    }

    #[test]
    fn concurrent_first_lookups_create_one_project() {
        let fixture = Fixture::new();
        let root = fixture.repository(FIRST);
        open(&fixture.state).unwrap();
        let barrier = Barrier::new(2);

        let found: Vec<Option<ProjectMatch>> = thread::scope(|scope| {
            let lookups: Vec<_> = (0..2)
                .map(|_| {
                    scope.spawn(|| {
                        let resolver = fixture.resolver(true);
                        barrier.wait();
                        resolver.project_at(&root, GENERAL, START)
                    })
                })
                .collect();
            lookups
                .into_iter()
                .map(|lookup| lookup.join().unwrap())
                .collect()
        });

        let [project] = fixture.projects().try_into().expect(ONE_PROJECT);
        assert!(
            found
                .iter()
                .all(|found| found.as_ref().map(|found| found.project) == Some(project.id)),
            "{ONE_PROJECT}"
        );
    }

    #[test]
    fn the_public_resolver_answers_through_the_trait() {
        let fixture = Fixture::new();
        let root = fixture.repository(FIRST);

        let resolver = resolver(&fixture.state, &ProjectsConfig::default());

        assert!(resolver.project_for(&root, GENERAL).is_some());
    }
}
