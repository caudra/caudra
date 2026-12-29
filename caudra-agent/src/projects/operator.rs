//! What a hub's operator reads and decides of its registry: every project
//! with its evidence and the folders bound to it, on this machine and on
//! each node, and decisions about one folder by its local id, which is all
//! the hub knows of a node's folder.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use caudra_files::scm::fingerprint::Fingerprint;
use caudra_storage::StateDir;
use caudra_storage::auth::now_millis;
use caudra_storage::id::{SessionId, SpaceId};
use caudra_storage::paths::canonicalize_clean;
use caudra_storage::project_identity::ProjectId;
use caudra_storage::project_registry::{
    Binding, BindingState, DecidedBy, Decision, EvidenceKind, LOCAL_NODE, NodeBinding, ProjectEdit,
    ProjectKind, ProjectRecord, ProjectRegistry, ProjectRegistryError,
};
use caudra_storage::sessions::SessionDatabase;
use caudra_storage::spaces::{GENERAL, HUB_ACTOR, HubTree, ItemKind, SpaceError, SpaceTree};

use super::matching::evidence;
use super::resolve::owner;
use super::sync::merge_candidates;
use super::{
    BoundFolder, BoundFolders, Folder, ProjectsError, bound, keeper_home, open, project_kind,
    refused, sweep_registry,
};
use crate::secrets::scope::hand_over_leftovers;

/// Where sessions work, by their directory as it is stored.
pub(crate) type SessionsByFolder = HashMap<String, Workplace>;

pub(crate) struct Workplace {
    /// Canonical, and for a folder that is gone that of its repository.
    cwd: PathBuf,
    /// The binding of the repository or folder this is in, and its checkout.
    local_id: String,
    tree: PathBuf,
    /// The sessions here, each with its space.
    sessions: Vec<(SpaceId, SessionId)>,
}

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

/// Moves `projects` to `space`, each with those of the `sessions` of its former
/// space that worked in its folders, and with the memory collections as in
/// `Spaces::follow_project`. Sessions of a space it was only shared with stay
/// there. A folder that was matched to one of them counts as confirmed from then
/// on, so nothing asks about it again. One that holds a folder of another space,
/// which that would open, is confirmed only where a folder around it that the
/// user bound would keep it open to another space. `General` is no such space,
/// because every project folder is open to it. All `projects` are in `space`
/// before anything looks at a folder or a collection, so none of them counts as
/// another space's.
pub(crate) fn move_to_space(
    database: &SessionDatabase,
    sessions: &SessionsByFolder,
    projects: &[ProjectId],
    space: SpaceId,
    actor: &str,
) -> Result<(), ProjectRegistryError> {
    let registry = database.project_registry();
    database.spaces().atomically(|spaces| {
        let before = spaces.tree()?;
        let folders = BoundFolders::read(&registry)?;
        let mut moved = Vec::new();
        for project in projects {
            let project = existing(&registry, *project)?.id;
            spaces.set_home(ItemKind::Project, &project.to_string(), space, actor)?;
            moved.push(project);
        }
        for project in moved {
            bring_along(database, sessions, project, &before, &folders, actor)?;
        }
        Ok(())
    })
}

/// Puts the tree that `hub` sent in place of this machine's own, and then runs
/// `with` in the same transaction, so that a project it takes from the hub is
/// in its space from the start. A project that the user moved on `hub` takes its
/// sessions and memory collections along, as in [`move_to_space`]. The secrets
/// of a space that is gone follow once all of that is committed. A tree that is
/// refused is refused before anything looks at the sessions. Blocks on storage
/// and on git.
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
    let registry = database.project_registry();
    let merged: BTreeMap<_, _> = registry.aliases()?.into_iter().collect();
    let moves = |project: &ProjectId| !merged.contains_key(project) && sent.moves(*project, &own);
    let sessions = if sent.moved.keys().any(moves) {
        by_folder(database, |_| true)?
    } else {
        SessionsByFolder::new()
    };
    let value = spaces.atomically(|spaces| {
        let folders = BoundFolders::read(&registry)?;
        for project in spaces.install(hub, sent)? {
            bring_along(database, &sessions, project, &own, &folders, HUB_ACTOR)?;
        }
        with(&registry)
    })?;
    if let Some(config) = config {
        hand_over_leftovers(database, config);
    }
    Ok(value)
}

/// Moves what worked on `project` in the space it had `before` to the one where
/// it is by now, `sessions` being those of every folder. `folders` are as they
/// were before the move. It confirms some of them, and a session that worked on
/// another project in one of those stays with that.
fn bring_along(
    database: &SessionDatabase,
    sessions: &SessionsByFolder,
    project: ProjectId,
    before: &SpaceTree,
    folders: &BoundFolders,
    actor: &str,
) -> Result<(), ProjectRegistryError> {
    let registry = database.project_registry();
    let spaces = database.spaces();
    let tree = spaces.tree()?;
    let item = project.to_string();
    let [former, space] = [before, &tree].map(|tree| tree.home(ItemKind::Project, &item));
    let known = BoundFolders::read(&registry)?;
    let of_another = |folder: &BoundFolder| {
        let home = keeper_home(&tree, Some(folder.project));
        ![GENERAL, space].contains(&home)
    };
    let elsewhere: Vec<_> = known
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
        let around = known.bound_by_user(root);
        if !holds_others || around.is_some_and(|around| of_another(&around)) {
            spaces.decide_folder(folder.local_id, project, decided, confirmed, actor)?;
        }
    }
    let known = BoundFolders::read(&registry)?;
    let along = working_on(&[folders, &known], sessions, project, Some(former));
    spaces.follow_project(project, along, before, actor)?;
    Ok(())
}

/// Those of `sessions` that worked on `project`, in `space` where one is given.
/// The first of `folders` that knows what a session worked on decides.
pub(crate) fn working_on(
    folders: &[&BoundFolders],
    sessions: &SessionsByFolder,
    project: ProjectId,
    space: Option<SpaceId>,
) -> Vec<SessionId> {
    let worked_on = |place: &Workplace| {
        folders
            .iter()
            .find_map(|folders| folders.worked_on(&place.local_id, &place.tree, &place.cwd))
    };
    sessions
        .values()
        .filter(|place| worked_on(place) == Some(project))
        .flat_map(|place| &place.sessions)
        .filter(|(held_by, _)| space.is_none_or(|space| space == *held_by))
        .map(|(_, session)| *session)
        .collect()
}

/// The sessions of this machine that are `wanted`. A directory that was in
/// another repository when a session there last spent something still counts as
/// a part of that one, also once either is gone. Blocks on storage and on git.
pub(crate) fn by_folder(
    database: &SessionDatabase,
    wanted: impl Fn(SessionId) -> bool,
) -> Result<SessionsByFolder, ProjectRegistryError> {
    let places = database.recorded_places()?;
    let bindings = database.project_registry().bindings()?.into_iter();
    let bound: HashMap<_, _> = bindings
        .map(|binding| (binding.root, binding.local_id))
        .collect();
    let mut sessions = SessionsByFolder::new();
    for session in database.local_session_locations()? {
        if !wanted(session.id) {
            continue;
        }
        let Some(space) = database.spaces().session_space(session.id)? else {
            continue;
        };
        let place = sessions.entry(session.cwd).or_insert_with_key(|cwd| {
            let recorded = places.get(cwd);
            let folder = Path::new(cwd);
            let folder = match recorded {
                Some(place) if !folder.is_dir() => Path::new(&place.project),
                _ => folder,
            };
            let cwd = canonicalize_clean(folder);
            let known = recorded.and_then(|place| Some((bound.get(&place.project)?, place)));
            let (local_id, tree) = match known {
                Some((local_id, place)) => (local_id.clone(), PathBuf::from(&place.worktree)),
                None => {
                    let folder = Folder::of(&cwd);
                    (folder.local_id, folder.tree)
                }
            };
            Workplace {
                cwd,
                local_id,
                tree,
                sessions: Vec::new(),
            }
        });
        place.sessions.push((space, session.id));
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
/// space that had the folder, else in that of the session which worked there
/// last. The project takes no evidence, so it draws no other folder and
/// suggests no merge back.
pub fn split_folder(state: &StateDir, local_id: &str) -> Result<ProjectRecord, ProjectsError> {
    let now = now_millis();
    let database = open(state)?;
    let worked_in = last_worked_in(&database, local_id)?;
    database.project_registry().atomically(|registry| {
        let binding = own_folder(registry, local_id)?;
        let kind = fingerprint_of(&binding).map_or(ProjectKind::Folder, |fingerprint| {
            project_kind(&fingerprint)
        });
        let place = Path::new(&binding.root);
        let keeper = BoundFolders::read(registry)?.keeper(local_id, Some(place));
        let created = create_for(registry, &binding.root, kind, keeper)?;
        if let Some(space) = worked_in
            && keeper.is_none()
            && owner(&database, state, &Folder::of(place))?.is_none()
        {
            registry.place(created.id, space)?;
        }
        registry.set_state(local_id, &bound(created.id, DecidedBy::Operator), now)?;
        Ok(created)
    })
}

/// The space of the session that worked in the folder `local_id` last.
fn last_worked_in(
    database: &SessionDatabase,
    local_id: &str,
) -> Result<Option<SpaceId>, ProjectsError> {
    let sessions = database.local_session_locations()?;
    let last = sessions
        .iter()
        .find(|session| Folder::of(Path::new(&session.cwd)).local_id == local_id);
    Ok(match last {
        Some(session) => database
            .spaces()
            .session_space(session.id)
            .map_err(ProjectRegistryError::from)?,
        None => None,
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

/// A new project for node `node`'s folder `local_id`, of the kind of the project
/// it is bound to and in the space that had the folder, for the operator to bind
/// it to.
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
            None => (
                ProjectKind::Folder,
                node_keeper(registry, node, &folder.display_path)?,
            ),
        };
        Ok(create_for(registry, &folder.display_path, kind, keeper)?)
    })
}

/// The project that has what is at `path` on the machine of node `node`, as far
/// as the node told of its folders: that of the nearest one around `path`, else
/// that of the nearest one that the user bound.
pub fn node_keeper(
    registry: &ProjectRegistry<'_>,
    node: &str,
    path: &str,
) -> Result<Option<ProjectId>, ProjectRegistryError> {
    let mut around = registry.node_bindings(Some(node))?;
    around.retain(|folder| below(path, &folder.display_path));
    around.sort_by_key(|folder| Reverse(folder.display_path.len()));
    let mut decisions = around.into_iter().map(|folder| folder.decision);
    let nearest = decisions.next().and_then(|decision| decision.project);
    Ok(nearest.or_else(|| {
        decisions
            .filter(|decision| decision.decided_by == Some(DecidedBy::Operator))
            .find_map(|decision| decision.project)
    }))
}

/// Whether `path` is `root` or a folder in it. Both belong to another machine,
/// which may run another OS. The selected node resolves symlinks and enforces
/// roots again before serving the request.
pub fn below(path: &str, root: &str) -> bool {
    let windows = root.starts_with("\\\\") || root.as_bytes().get(1) == Some(&b':');
    let (Some(path), Some(root)) = (components(path, windows), components(root, windows)) else {
        return false;
    };
    let same = |(part, of_root): (&&str, &&str)| match windows {
        true => part.eq_ignore_ascii_case(of_root),
        false => part == of_root,
    };
    path.len() >= root.len() && path.iter().zip(&root).all(same)
}

fn components(path: &str, windows: bool) -> Option<Vec<&str>> {
    let separator = |ch| ch == '/' || (windows && ch == '\\');
    let drive = windows && path.as_bytes().get(1) == Some(&b':');
    if !path.starts_with(separator) && !(drive && path[2..].starts_with(separator)) {
        return None;
    }
    let prefix = if windows && path.starts_with("\\\\") {
        2
    } else {
        usize::from(drive)
    };
    let mut parts = Vec::new();
    for part in path.split(separator) {
        match part {
            "" | "." => {}
            ".." => {
                if parts.len() > prefix {
                    parts.pop();
                }
            }
            _ => parts.push(part),
        }
    }
    Some(parts)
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

pub(super) fn fingerprint_of(binding: &Binding) -> Option<Fingerprint> {
    serde_json::from_str(&binding.fingerprint).ok()
}

/// The last component of `path`, or all of it when it has none.
fn folder_name(path: &str) -> String {
    Path::new(path).file_name().map_or_else(
        || path.to_owned(),
        |name| name.to_string_lossy().into_owned(),
    )
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::below;

    const ROOT: &str = "/work/project";

    #[test_case("/work/project", ROOT, true; "root")]
    #[test_case("/work/project/child", ROOT, true; "descendant")]
    #[test_case("/work/project-other", ROOT, false; "shared_prefix")]
    #[test_case("/work/project/../other", ROOT, false; "parent_components")]
    #[test_case("/work/project/./child", ROOT, true; "current_components")]
    #[test_case("/work/project/child/..", ROOT, true; "parent_inside")]
    #[test_case("/work/project", "/", true; "filesystem_root")]
    #[test_case(r"C:\work\project\child", r"C:\work\project", true; "windows_descendant")]
    #[test_case(r"C:\work\project-other", r"C:\work\project", false; "windows_prefix")]
    #[test_case(r"C:\work\project\..\other", r"C:\work\project", false; "windows_traversal")]
    #[test_case(r"C:\work\project\child\..", r"C:\work\project", true; "windows_parent_inside")]
    #[test_case(r"c:\Work\project\child", r"C:\work\project", true; "windows_ignores_case")]
    #[test_case("/Work/project", ROOT, false; "case_counts_elsewhere")]
    fn remote_paths_are_matched_without_probing_the_hub_filesystem(
        path: &str,
        root: &str,
        admitted: bool,
    ) {
        assert_eq!(below(path, root), admitted);
    }
}
