//! What a hub's operator reads and decides of its registry: every project
//! with its evidence and the folders bound to it, on this machine and on
//! each node, and decisions about one folder by its local id, which is all
//! the hub knows of a node's folder.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use caudra_files::scm::fingerprint::Fingerprint;
use caudra_storage::StateDir;
use caudra_storage::auth::now_millis;
use caudra_storage::id::{SessionId, SpaceId};
use caudra_storage::project_identity::ProjectId;
use caudra_storage::project_registry::{
    Binding, BindingState, DecidedBy, Decision, EvidenceKind, LOCAL_NODE, NodeBinding, ProjectEdit,
    ProjectKind, ProjectRecord, ProjectRegistry, ProjectRegistryError,
};
use caudra_storage::sessions::SessionDatabase;
use caudra_storage::spaces::{Access, GENERAL, HUB_ACTOR, HubTree, ItemKind, SpaceError};

use super::matching::evidence;
use super::sync::merge_candidates;
use super::{
    BoundFolder, BoundFolders, Folder, ProjectsError, bound, keeper_home, open, project_kind,
    refused, sweep_registry,
};
use crate::secrets::scope::hand_over_leftovers;

/// Sessions under the space of each and the folder it worked in, by its local
/// id and its place, which for a worktree are those of its repository.
pub(crate) type SessionsByFolder = BTreeMap<(String, PathBuf, SpaceId), Vec<SessionId>>;

pub struct ProjectOverview {
    pub record: ProjectRecord,
    /// The ids merged into it.
    pub aliases: Vec<ProjectId>,
    pub evidence: EvidenceSummary,
    /// The projects its evidence binds or suggests, which it may merge into.
    pub merge_candidates: Vec<ProjectId>,
}

/// A project's evidence from every node, each value once.
#[derive(Default)]
pub struct EvidenceSummary {
    pub remotes: BTreeSet<String>,
    pub roots: usize,
    pub names: BTreeSet<String>,
    pub packages: BTreeSet<String>,
}

/// A folder of this machine, `node` `None`, or of a node.
pub struct FolderOverview {
    pub node: Option<String>,
    pub local_id: String,
    /// Its path on this machine, its name on a node.
    pub path: String,
    pub decision: Decision,
}

pub struct Overview {
    pub projects: Vec<ProjectOverview>,
    pub folders: Vec<FolderOverview>,
}

/// Every project and every folder the registry knows, after a sweep of the
/// folders of this machine that are gone.
pub fn overview(state: &StateDir) -> Result<Overview, ProjectsError> {
    let database = open(state)?;
    let registry = database.project_registry();
    sweep_registry(&registry, now_millis())?;
    registry.atomically(|registry| {
        let mut aliases = BTreeMap::<ProjectId, Vec<ProjectId>>::new();
        for (alias, project) in registry.aliases()? {
            aliases.entry(project).or_default().push(alias);
        }
        let projects = registry
            .list()?
            .into_iter()
            .map(|record| {
                Ok(ProjectOverview {
                    aliases: aliases.remove(&record.id).unwrap_or_default(),
                    evidence: summary(registry, record.id)?,
                    merge_candidates: merge_candidates(registry, &record)?,
                    record,
                })
            })
            .collect::<Result<_, ProjectRegistryError>>()?;
        let own = registry
            .bindings()?
            .into_iter()
            .map(|binding| FolderOverview {
                node: None,
                local_id: binding.local_id,
                path: binding.root,
                decision: binding.decision,
            });
        let nodes = registry
            .node_bindings(None)?
            .into_iter()
            .map(|binding| FolderOverview {
                node: Some(binding.node),
                local_id: binding.local_id,
                path: binding.display_path,
                decision: binding.decision,
            });
        Ok(Overview {
            projects,
            folders: own.chain(nodes).collect(),
        })
    })
}

fn summary(
    registry: &ProjectRegistry<'_>,
    project: ProjectId,
) -> Result<EvidenceSummary, ProjectRegistryError> {
    let mut summary = EvidenceSummary::default();
    let mut roots = BTreeSet::new();
    for record in registry.evidence(project)? {
        let value = record.evidence.value;
        match record.evidence.kind {
            EvidenceKind::Remote => summary.remotes.insert(value),
            EvidenceKind::Root => roots.insert(value),
            EvidenceKind::Name => summary.names.insert(value),
            EvidenceKind::Package => summary.packages.insert(value),
        };
    }
    summary.roots = roots.len();
    Ok(summary)
}

/// Renames or describes the project if it is still at `revision`.
pub fn edit(
    state: &StateDir,
    project: ProjectId,
    edit: ProjectEdit<'_>,
    revision: u64,
) -> Result<ProjectRecord, ProjectsError> {
    Ok(open(state)?
        .project_registry()
        .update(project, edit, revision)?)
}

/// Deletes the project if it is still at `revision`. Its folders become
/// refused.
pub fn delete(state: &StateDir, project: ProjectId, revision: u64) -> Result<(), ProjectsError> {
    open(state)?.project_registry().atomically(|registry| {
        let record = existing(registry, project)?;
        if record.revision != revision {
            return Err(ProjectRegistryError::Conflict {
                project: record.id,
                expected: revision,
                found: record.revision,
            }
            .into());
        }
        registry.delete(record.id)?;
        Ok(())
    })
}

/// Moves `project` to `space`, with the sessions of its former space that
/// worked in its folders on this machine, and returns how many moved. Those of
/// a space it was only shared with stay there. A folder that was matched to the
/// project counts as confirmed from then on, so nothing asks about it again.
/// One that holds a folder of a third space, which that would open, is
/// confirmed only where a folder around it that the user bound would keep it
/// open to another space. `General` is no such space, because every project
/// folder is open to it. Blocks on storage and on git.
pub fn move_to_space(
    state: &StateDir,
    project: ProjectId,
    space: SpaceId,
    actor: &str,
) -> Result<usize, ProjectsError> {
    move_in(&open(state)?, project, space, actor)
}

/// [`move_to_space`] in a database that is open already.
pub fn move_in(
    database: &SessionDatabase,
    project: ProjectId,
    space: SpaceId,
    actor: &str,
) -> Result<usize, ProjectsError> {
    let sessions = sessions_by_folder(database)?;
    Ok(move_with(database, &sessions, &[project], space, actor)?)
}

/// [`move_to_space`] for several projects, and for a caller that asked git for
/// the `sessions` of every folder before its own transaction. All of them are
/// in `space` before anything looks at a folder, so their order does not
/// matter.
pub(crate) fn move_with(
    database: &SessionDatabase,
    sessions: &SessionsByFolder,
    projects: &[ProjectId],
    space: SpaceId,
    actor: &str,
) -> Result<usize, ProjectRegistryError> {
    let registry = database.project_registry();
    database.spaces().atomically(|spaces| {
        let before = spaces.tree()?;
        let mut moved = Vec::new();
        for project in projects {
            let project = existing(&registry, *project)?.id;
            let item = project.to_string();
            spaces.set_home(ItemKind::Project, &item, space, actor)?;
            moved.push((project, before.home(ItemKind::Project, &item)));
        }
        let mut along = 0;
        for (project, former) in moved {
            along += bring_along(database, sessions, project, former, space, actor)?;
        }
        Ok(along)
    })
}

/// Puts the tree that `hub` sent in place of this machine's own, and then runs
/// `with` in the same transaction, so that a project it takes from the hub is
/// in its space from the start. A project that changes its space takes its
/// sessions along, as in [`move_to_space`]. The secrets of a space that is gone
/// follow once all of that is committed. A tree that is refused is refused
/// before anything looks at the sessions. Blocks on storage and on git.
pub fn install_tree<T, E>(
    database: &SessionDatabase,
    config: Option<&Path>,
    hub: &str,
    sent: &HubTree,
    with: impl FnOnce(&ProjectRegistry<'_>) -> Result<T, E>,
) -> Result<T, E>
where
    E: From<SpaceError> + From<ProjectRegistryError>,
{
    let spaces = database.spaces();
    let own = spaces.replaceable(hub, sent)?;
    let moves = sent.tree.items().any(|held| {
        held.kind == ItemKind::Project
            && held.access == Access::Home
            && own.home(held.kind, &held.item) != held.space
    });
    let sessions = if moves {
        sessions_by_folder(database)?
    } else {
        SessionsByFolder::new()
    };
    let value = spaces.atomically(|spaces| {
        for (project, space) in spaces.install(hub, sent)? {
            let former = own.home(ItemKind::Project, &project.to_string());
            bring_along(database, &sessions, project, former, space, HUB_ACTOR)?;
        }
        with(&database.project_registry())
    })?;
    if let Some(config) = config {
        hand_over_leftovers(database, config);
    }
    Ok(value)
}

/// Moves what worked on `project` in its `former` space to its new `space`,
/// `sessions` being those of every folder.
fn bring_along(
    database: &SessionDatabase,
    sessions: &SessionsByFolder,
    project: ProjectId,
    former: SpaceId,
    space: SpaceId,
    actor: &str,
) -> Result<usize, ProjectRegistryError> {
    let registry = database.project_registry();
    let spaces = database.spaces();
    let tree = spaces.tree()?;
    let folders = BoundFolders::read(&registry)?;
    let of_another = |folder: &BoundFolder| {
        let home = keeper_home(&tree, Some(folder.project));
        ![GENERAL, space].contains(&home)
    };
    let elsewhere: Vec<_> = folders
        .iter()
        .filter(|folder| of_another(folder))
        .flat_map(BoundFolder::places)
        .collect();
    let confirmed = Some(DecidedBy::Operator);
    for folder in registry.bindings()? {
        let decided = folder.decision.decided_by;
        if folder.decision.project != Some(project) || decided == confirmed {
            continue;
        }
        let root = Path::new(&folder.root);
        let holds_others = elsewhere.iter().any(|place| place.starts_with(root));
        let around = folders.bound_by_user(root);
        if !holds_others || around.is_some_and(|around| of_another(&around)) {
            spaces.decide_folder(folder.local_id, project, decided, confirmed, actor)?;
        }
    }
    let along = working_on(database, sessions, project, Some(former))?;
    Ok(spaces.move_sessions(&along, space, actor)?)
}

/// Those of `sessions` whose folder belongs to `project`, in `space` where one
/// is given.
pub(crate) fn working_on(
    database: &SessionDatabase,
    sessions: &SessionsByFolder,
    project: ProjectId,
    space: Option<SpaceId>,
) -> Result<Vec<SessionId>, ProjectRegistryError> {
    let folders = BoundFolders::read(&database.project_registry())?;
    Ok(sessions
        .iter()
        .filter(|((local_id, place, held_by), _)| {
            space.is_none_or(|space| space == *held_by)
                && folders.keeper(local_id, Some(place)) == Some(project)
        })
        .flat_map(|(_, sessions)| sessions)
        .copied()
        .collect())
}

fn sessions_by_folder(
    database: &SessionDatabase,
) -> Result<SessionsByFolder, ProjectRegistryError> {
    by_folder(database, |_| true)
}

/// The sessions of this machine that are `wanted`. Blocks on storage and on
/// git.
pub(crate) fn by_folder(
    database: &SessionDatabase,
    wanted: impl Fn(SessionId) -> bool,
) -> Result<SessionsByFolder, ProjectRegistryError> {
    let places = database.recorded_places()?;
    let mut folders = HashMap::<String, (String, PathBuf)>::new();
    let mut sessions = SessionsByFolder::new();
    for session in database.local_session_locations()? {
        if !wanted(session.id) {
            continue;
        }
        let Some(space) = database.spaces().session_space(session.id)? else {
            continue;
        };
        let (local_id, place) = folders.entry(session.cwd).or_insert_with_key(|cwd| {
            let folder = Path::new(cwd);
            let folder = match places.get(cwd) {
                Some(place) if !folder.is_dir() => Path::new(&place.project),
                _ => folder,
            };
            let folder = Folder::of(folder);
            (folder.local_id, folder.state_root)
        });
        sessions
            .entry((local_id.clone(), place.clone(), space))
            .or_default()
            .push(session.id);
    }
    Ok(sessions)
}

/// Binds this machine's folder `local_id` to `project` as the operator
/// decided, and records the folder's evidence for it.
pub fn bind_folder(
    state: &StateDir,
    local_id: &str,
    project: ProjectId,
) -> Result<(), ProjectsError> {
    open(state)?.project_registry().atomically(|registry| {
        let binding = own_folder(registry, local_id)?;
        Ok(confirm(registry, &binding, project)?)
    })
}

fn confirm(
    registry: &ProjectRegistry<'_>,
    folder: &Binding,
    project: ProjectId,
) -> Result<(), ProjectRegistryError> {
    let now = now_millis();
    let project = existing(registry, project)?.id;
    if let Some(fingerprint) = fingerprint_of(folder) {
        registry.record_evidence(project, LOCAL_NODE, &evidence(&fingerprint), now)?;
    }
    registry.set_state(&folder.local_id, &bound(project, DecidedBy::Operator), now)?;
    Ok(())
}

/// Refuses every project for this machine's folder `local_id`, so no
/// evidence binds it again.
pub fn unbind_folder(state: &StateDir, local_id: &str) -> Result<(), ProjectsError> {
    match open(state)?
        .project_registry()
        .set_state(local_id, &refused(), now_millis())?
    {
        true => Ok(()),
        false => Err(ProjectsError::UnknownFolder(local_id.to_owned())),
    }
}

/// Stores whether this machine's folder `local_id` `belongs` to `project`, as
/// the user answered when asked about a match Caudra made by itself. `false`,
/// and nothing changes, when that match no longer stands.
pub fn answer_folder(
    state: &StateDir,
    local_id: &str,
    project: ProjectId,
    belongs: bool,
) -> Result<bool, ProjectsError> {
    open(state)?.project_registry().atomically(|registry| {
        let binding = own_folder(registry, local_id)?;
        if !is_guess(registry, &binding.decision, project)? {
            return Ok(false);
        }
        if belongs {
            confirm(registry, &binding, project)?;
        } else {
            registry.set_state(local_id, &refused(), now_millis())?;
        }
        Ok(true)
    })
}

/// Binds this machine's folder `local_id` to a new project of its own, in the
/// space that had the folder. The project takes no evidence, so it draws no
/// other folder and suggests no merge back.
pub fn split_folder(state: &StateDir, local_id: &str) -> Result<ProjectRecord, ProjectsError> {
    let now = now_millis();
    open(state)?.project_registry().atomically(|registry| {
        let binding = own_folder(registry, local_id)?;
        let kind = fingerprint_of(&binding).map_or(ProjectKind::Folder, |fingerprint| {
            project_kind(&fingerprint)
        });
        let place = Path::new(&binding.root);
        let keeper = BoundFolders::read(registry)?.keeper(local_id, Some(place));
        let created = create_for(registry, &binding.root, kind, keeper)?;
        registry.set_state(local_id, &bound(created.id, DecidedBy::Operator), now)?;
        Ok(created)
    })
}

/// Node `node`'s folder `local_id`, as it last reported it.
pub fn node_folder(
    state: &StateDir,
    node: &str,
    local_id: &str,
) -> Result<NodeBinding, ProjectsError> {
    reported(&open(state)?.project_registry(), node, local_id)
}

/// Whether node `node` last reported its folder `local_id` as matched to
/// `project` by Caudra alone.
pub fn node_folder_guessed(
    state: &StateDir,
    node: &str,
    local_id: &str,
    project: ProjectId,
) -> Result<bool, ProjectsError> {
    let database = open(state)?;
    let registry = database.project_registry();
    let decision = reported(&registry, node, local_id)?.decision;
    Ok(is_guess(&registry, &decision, project)?)
}

/// Whether `decision` matches a folder to `project` and Caudra took it alone.
fn is_guess(
    registry: &ProjectRegistry<'_>,
    decision: &Decision,
    project: ProjectId,
) -> Result<bool, ProjectRegistryError> {
    let guessed = matches!(decision.state, BindingState::Bound | BindingState::Stale)
        && decision.decided_by != Some(DecidedBy::Operator);
    match decision.project {
        Some(matched) if guessed => {
            Ok(registry.canonical(matched)? == registry.canonical(project)?)
        }
        _ => Ok(false),
    }
}

/// A new project for node `node`'s folder `local_id`, of the kind and in the
/// space of the project it is bound to, for the operator to bind it to.
pub fn project_for_node_folder(
    state: &StateDir,
    node: &str,
    local_id: &str,
) -> Result<ProjectRecord, ProjectsError> {
    open(state)?.project_registry().atomically(|registry| {
        let folder = reported(registry, node, local_id)?;
        let (kind, keeper) = match folder.decision.project {
            Some(project) => {
                let keeper = existing(registry, project)?;
                (keeper.kind, Some(keeper.id))
            }
            None => (ProjectKind::Folder, None),
        };
        Ok(create_for(registry, &folder.display_path, kind, keeper)?)
    })
}

/// A new project named after the folder at `path`, in the space of the project
/// that kept it, else in General.
fn create_for(
    registry: &ProjectRegistry<'_>,
    path: &str,
    kind: ProjectKind,
    keeper: Option<ProjectId>,
) -> Result<ProjectRecord, ProjectRegistryError> {
    let created = registry.create(&folder_name(path), kind, LOCAL_NODE, false)?;
    if let Some(keeper) = keeper {
        registry.place(created.id, registry.home(keeper)?)?;
    }
    Ok(created)
}

/// Shows the operator's decision about node `node`'s folder `local_id` at
/// once, until the node reports the folder again.
pub fn settle_node_folder(
    state: &StateDir,
    node: &str,
    local_id: &str,
    project: Option<ProjectId>,
) -> Result<(), ProjectsError> {
    let decision = match project {
        Some(project) => bound(project, DecidedBy::Operator),
        None => refused(),
    };
    open(state)?.project_registry().atomically(|registry| {
        let folder = reported(registry, node, local_id)?;
        registry.upsert_node_binding(&NodeBinding {
            decision,
            updated_ms: now_millis(),
            ..folder
        })?;
        Ok(())
    })
}

fn existing(
    registry: &ProjectRegistry<'_>,
    project: ProjectId,
) -> Result<ProjectRecord, ProjectRegistryError> {
    registry
        .get(project)?
        .ok_or(ProjectRegistryError::NotFound(project))
}

fn own_folder(registry: &ProjectRegistry<'_>, local_id: &str) -> Result<Binding, ProjectsError> {
    registry
        .binding(local_id)?
        .ok_or_else(|| ProjectsError::UnknownFolder(local_id.to_owned()))
}

fn reported(
    registry: &ProjectRegistry<'_>,
    node: &str,
    local_id: &str,
) -> Result<NodeBinding, ProjectsError> {
    registry
        .node_bindings(Some(node))?
        .into_iter()
        .find(|folder| folder.local_id == local_id)
        .ok_or_else(|| ProjectsError::UnknownFolder(local_id.to_owned()))
}

fn fingerprint_of(binding: &Binding) -> Option<Fingerprint> {
    serde_json::from_str(&binding.fingerprint).ok()
}

/// The last component of `path`, or all of it when it has none.
fn folder_name(path: &str) -> String {
    Path::new(path).file_name().map_or_else(
        || path.to_owned(),
        |name| name.to_string_lossy().into_owned(),
    )
}
