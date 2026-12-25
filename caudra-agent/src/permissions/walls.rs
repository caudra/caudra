//! Keeps the file tools of an agent out of what its space does not see. A
//! project folder is open to the spaces that may use the project. Among
//! Caudra's own files, notes follow their project or collection, each space
//! has its own scratch directory, and only General sees the rest. Everything
//! else is open to every space. A shell runs as the user, so it passes these
//! walls.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use caudra_config::limits::Refusal;
use caudra_config::spaces::{SpaceContext, SpaceView};
use caudra_storage::hub_managed::{SKILLS_DIR, hub_managed_dir};
use caudra_storage::id::SpaceId;
use caudra_storage::memory_collections::GLOBAL_DIR;
use caudra_storage::paths::{
    config_dir_path, home, incremental_canonicalize, logs_dir_path, scratch_root_path,
};
use caudra_storage::permission_state::{BROWSE_DIRECT, BROWSE_RECURSION_ATTRIBUTE};
use caudra_storage::project_identity::ProjectId;
use caudra_storage::projects::{PROJECTS_DIR, local_project_id, project_document_dirs};
use caudra_storage::secrets::REMEMBERED_SECRETS_DIR;
use caudra_storage::spaces::{Access, GENERAL, ItemKind};
use caudra_storage::{SKILL_REFERENCES_DIR, ephemeral_root_of, ephemeral_roots_below};
use caudra_typst::templates::TEMPLATES_SUBDIR;
use thiserror::Error;

use super::structured::is_filesystem_read_kind;
use super::{
    PermissionManager, PermissionPolicyError, PermissionResource, PermissionResourceAccess,
    PermissionResourceKind, normalize_scope_path,
};
use crate::projects::{
    BoundFolder, GIT_MARKER, MARKER_PATH, ProjectsError, bound_folders, checkouts_around,
};
use crate::tools::native::skill::SKILLS_SUBDIR;
use crate::tools::resolve_path;

/// A folder that holds a path, and what the agent may do in it.
type Holder = (PathBuf, Option<Access>);

/// A project folder that holds a path.
struct ProjectHolder {
    root: PathBuf,
    access: Option<Access>,
    /// Whether the user bound the folder, so that it is open whole.
    confirmed: bool,
}

#[derive(Debug, Error)]
enum WallError {
    #[error("{} is not open to the agents of this space", .0.display())]
    Closed(PathBuf),
    #[error("the agents of this space may only read {}", .0.display())]
    ReadOnly(PathBuf),
    #[error(
        "{} holds a folder that is not open to the agents of this space; search a narrower one",
        .0.display()
    )]
    HoldsClosed(PathBuf),
    #[error(
        "{} holds a folder that is not open to the agents of this space, so they may not make it \
         a repository or a project",
        .0.display()
    )]
    Claims(PathBuf),
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error("the projects of this machine could not be read: {0}")]
    Projects(#[from] ProjectsError),
    #[error("Caudra's own directories could not be found: {0}")]
    Directories(#[from] io::Error),
}

impl PermissionManager {
    /// Refuses resources that name a path closed to the session's space.
    pub(crate) fn check_walls(
        &self,
        resources: &[PermissionResource],
    ) -> Result<(), PermissionPolicyError> {
        let paths: Vec<_> = resources
            .iter()
            .filter(|resource| is_filesystem_read_kind(&resource.kind))
            .collect();
        let Some(space) = self.space().filter(|_| !paths.is_empty()) else {
            return Ok(());
        };
        let cwd = self.project().cwd.clone();
        let check = || {
            let Some(walls) = Walls::around(&space, &cwd)? else {
                return Ok(());
            };
            paths
                .into_iter()
                .try_for_each(|resource| walls.check(resource, &cwd))
        };
        check().map_err(|error: WallError| PermissionPolicyError(error.to_string()))
    }
}

/// The walls around one agent, as they stand now.
struct Walls {
    view: Arc<SpaceView>,
    /// The folders of this machine that are bound to a project.
    folders: Vec<BoundFolder>,
    /// Holds the agent's plans while its folder has no project.
    plans: Option<PathBuf>,
    home: Option<PathBuf>,
    /// Holds a directory of notes for every folder, named by its id.
    notes: PathBuf,
    /// Holds a directory for every memory collection, named like it.
    collections: PathBuf,
    /// Hold a directory for every space but General, named by its id.
    per_space: [PathBuf; 2],
    /// Everything Caudra keeps for itself.
    caudras: [PathBuf; 4],
    /// The part of that which every agent may read: skills and what they tell
    /// it to read, and the user's templates for documents.
    readable: [PathBuf; 4],
}

impl Walls {
    /// The walls around an agent of `space` that works in `cwd`. `None` while
    /// no other space holds anything.
    fn around(space: &SpaceContext, cwd: &Path) -> Result<Option<Self>, WallError> {
        let view = space.current()?;
        let Some(state) = space.state_dir().filter(|_| view.tree().is_divided()) else {
            return Ok(None);
        };
        let folders = bound_folders(state)?;
        let own = local_project_id(cwd);
        let bound = folders.iter().any(|folder| folder.local_id == own);
        let [plans, _] = project_document_dirs(state, cwd);
        let state = resolved(state.persistent_path());
        let config = resolved(&config_dir_path()?);
        let scratch = resolved(&scratch_root_path()?);
        Ok(Some(Self {
            view,
            folders,
            plans: (!bound).then(|| resolved(&plans)),
            home: home().map(|home| resolved(&home)),
            notes: state.join(PROJECTS_DIR),
            collections: state.join(GLOBAL_DIR),
            per_space: [state.join(REMEMBERED_SECRETS_DIR), scratch.clone()],
            readable: [
                config.join(SKILLS_SUBDIR),
                hub_managed_dir(&state).join(SKILLS_DIR),
                state.join(SKILL_REFERENCES_DIR),
                config.join(TEMPLATES_SUBDIR),
            ],
            caudras: [state, config, resolved(&logs_dir_path()?), scratch],
        }))
    }

    /// Tools follow either reading of a path, so both places have to be open.
    fn check(&self, resource: &PermissionResource, cwd: &Path) -> Result<(), WallError> {
        let [by_text, on_disk] = places(&resource.value, cwd);
        self.check_path(resource, &by_text)?;
        match on_disk == by_text {
            true => Ok(()),
            false => self.check_path(resource, &on_disk),
        }
    }

    fn check_path(&self, resource: &PermissionResource, path: &Path) -> Result<(), WallError> {
        let reading = matches!(
            resource.access,
            Some(
                PermissionResourceAccess::Read
                    | PermissionResourceAccess::List
                    | PermissionResourceAccess::Search
            )
        );
        match self.access(path) {
            None => return Err(WallError::Closed(path.to_path_buf())),
            Some(Access::Read) if !reading => {
                return Err(WallError::ReadOnly(path.to_path_buf()));
            }
            Some(_) => {}
        }
        let alone = resource.kind == PermissionResourceKind::File
            || resource
                .attributes
                .get(BROWSE_RECURSION_ATTRIBUTE)
                .is_some_and(|recursion| recursion == BROWSE_DIRECT);
        if !alone && self.holds_closed(path, reading) {
            return Err(WallError::HoldsClosed(path.to_path_buf()));
        }
        match claimed_by(path) {
            Some(folder) if !reading && !self.closed_projects(folder, reading).is_empty() => {
                Err(WallError::Claims(folder.to_path_buf()))
            }
            _ => Ok(()),
        }
    }

    /// What the agent may do with `path`. The nearest project folder decides,
    /// and a confirmed one further out opens everything in it too.
    fn access(&self, path: &Path) -> Option<Access> {
        let caudras = self.caudras_holder(path);
        let mut projects = self.projects(path);
        if let Some((above, _)) = &caudras {
            projects.retain(|holder| holder.root.starts_with(above));
        }
        let Some((nearest, outer)) = projects.split_last() else {
            return caudras.map_or(Some(Access::Use), |(_, access)| access);
        };
        outer
            .iter()
            .filter(|holder| holder.confirmed && holder.root != nearest.root)
            .chain([nearest])
            .filter_map(|holder| holder.access)
            .min()
    }

    /// The nearest holder of `path` among the folders Caudra keeps for itself.
    fn caudras_holder(&self, path: &Path) -> Option<Holder> {
        let own = |space: SpaceId| (space == self.view.space()).then_some(Access::Home);
        let holds = |root: &&PathBuf| path.starts_with(root);
        let ephemeral = ephemeral_root_of(path);
        let caudras = self.caudras.iter().chain(&ephemeral).filter(holds);
        let readable = self.readable.iter().filter(holds);
        let plans = self.plans.iter().filter(holds);
        let notes = entry(&self.notes, path).map(|(root, id)| (root, self.notes_access(&id)));
        let collections = entry(&self.collections, path)
            .map(|(root, name)| (root, self.view.access(ItemKind::Memory, &name)));
        let per_space = self
            .per_space
            .iter()
            .filter_map(|shelf| entry(shelf, path))
            .map(|(root, name)| (root, own(name.parse().unwrap_or(GENERAL))));
        caudras
            .map(|root| (root.clone(), own(GENERAL)))
            .chain(readable.map(|root| (root.clone(), own(GENERAL).or(Some(Access::Read)))))
            .chain(plans.map(|root| (root.clone(), Some(Access::Home))))
            .chain(per_space)
            .chain(notes)
            .chain(collections)
            .max_by_key(|(root, _)| root.components().count())
    }

    /// The project folders `path` is in, the nearest last. A checkout on disk
    /// comes after an older binding of its place, and is never confirmed: an
    /// agent can write the records that link one to its own repository. In
    /// General all are open, and one that holds the user's home does not claim
    /// everything in it.
    fn projects(&self, path: &Path) -> Vec<ProjectHolder> {
        if self.view.space() == GENERAL {
            return Vec::new();
        }
        let checkouts = checkouts_around(path)
            .filter_map(|(root, id)| Some((root, self.folder(&id)?.project, false)));
        let mut holders: Vec<_> = self
            .folders
            .iter()
            .filter(|folder| path.starts_with(&folder.root))
            .map(|folder| (folder.root.clone(), folder.project, folder.confirmed))
            .chain(checkouts)
            .filter(|(root, ..)| {
                self.home
                    .as_ref()
                    .is_none_or(|home| !home.starts_with(root))
            })
            .map(|(root, project, confirmed)| ProjectHolder {
                root,
                access: self.project_access(project),
                confirmed,
            })
            .collect();
        holders.sort_by_key(|holder| holder.root.components().count());
        holders
    }

    fn folder(&self, local_id: &str) -> Option<&BoundFolder> {
        self.folders
            .iter()
            .find(|folder| folder.local_id == local_id)
    }

    fn project_access(&self, project: ProjectId) -> Option<Access> {
        self.view.access(ItemKind::Project, &project.to_string())
    }

    /// What is kept for a folder without a project is General's.
    fn notes_access(&self, local_id: &str) -> Option<Access> {
        match self.folder(local_id) {
            Some(folder) => self.project_access(folder.project),
            None => (self.view.space() == GENERAL).then_some(Access::Home),
        }
    }

    /// Whether something below `path` is closed to the agent.
    fn holds_closed(&self, path: &Path, reading: bool) -> bool {
        let entries = self
            .per_space
            .iter()
            .chain([&self.notes, &self.collections])
            .filter(|shelf| shelf.starts_with(path))
            .flat_map(|shelf| fs::read_dir(shelf).into_iter().flatten().flatten())
            .map(|entry| entry.path());
        self.caudras
            .iter()
            .cloned()
            .chain(entries)
            .chain(ephemeral_roots_below(path))
            .filter(|root| self.is_closed_below(path, root, reading))
            .chain(self.closed_projects(path, reading))
            .any(|root| root.exists())
    }

    /// The project folders below `path` that are closed to the agent, also
    /// those that are absent now.
    fn closed_projects(&self, path: &Path, reading: bool) -> Vec<PathBuf> {
        let open_whole = self.view.space() == GENERAL
            || self
                .projects(path)
                .iter()
                .any(|holder| holder.confirmed && lets(holder.access, reading));
        self.folders
            .iter()
            .filter(|folder| !open_whole && !lets(self.project_access(folder.project), reading))
            .flat_map(BoundFolder::places)
            .filter(|root| self.is_closed_below(path, root, reading))
            .collect()
    }

    fn is_closed_below(&self, path: &Path, root: &Path, reading: bool) -> bool {
        root != path && root.starts_with(path) && !lets(self.access(root), reading)
    }
}

fn lets(access: Option<Access>, reading: bool) -> bool {
    match access {
        Some(Access::Home | Access::Use) => true,
        Some(Access::Read) => reading,
        None => false,
    }
}

/// The outermost folder that a file at `path` makes a repository or a project,
/// which folders in it then belong to: the one whose `.git` or marker it is in.
fn claimed_by(path: &Path) -> Option<&Path> {
    let claims = |folder: &&Path| {
        path.strip_prefix(folder).is_ok_and(|entry| {
            let entry = PathBuf::from(entry.as_os_str().to_ascii_lowercase());
            entry.starts_with(GIT_MARKER) || entry.starts_with(MARKER_PATH)
        })
    };
    path.ancestors().filter(claims).last()
}

/// Where `named` leads by its text and where on disk, which differ when a `..`
/// follows a link.
pub(super) fn places(named: &str, cwd: &Path) -> [PathBuf; 2] {
    let on_disk = resolve_path(named, cwd).unwrap_or_else(|_| named.to_owned());
    [normalize_scope_path(named, cwd), on_disk].map(|place| resolved(Path::new(&place)))
}

/// `path` with its links followed as far as it exists.
fn resolved(path: &Path) -> PathBuf {
    incremental_canonicalize(path).unwrap_or_else(|| path.to_path_buf())
}

/// The entry of `shelf` that `path` is in, with its name.
fn entry(shelf: &Path, path: &Path) -> Option<(PathBuf, String)> {
    let name = path.strip_prefix(shelf).ok()?.components().next()?;
    Some((
        shelf.join(name),
        name.as_os_str().to_string_lossy().into_owned(),
    ))
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use caudra_config::PermissionsConfig;
    use caudra_storage::StateDir;
    use caudra_storage::project_registry::{
        Binding, BindingState, DecidedBy, Decision, LOCAL_NODE, ProjectKind,
    };
    use caudra_storage::sessions::SessionDatabase;
    use caudra_storage::spaces::limits::Limits;
    use caudra_storage::spaces::{ALL_SPACES, NewSpace};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::permissions::enforce::EvaluationContext;
    use crate::permissions::filesystem_permission_resource;
    use crate::permissions::tests::{mgr_with, project_read_request};
    use crate::projects;
    use crate::tools::native::plan::PlanAccess;

    const ACTOR: &str = "test";
    const NOTE: &str = "notes.md";
    const COLLECTION: &str = "recipes";
    const REMOTE: &str = "https://example.test/ours.git";

    /// Three spaces that look at the same files: `caudra` holds the project
    /// in `ours`, and `client` the one in `theirs`, which has a linked
    /// checkout, and which is also bound to a folder inside `ours`. In `work`,
    /// which is nobody's, `client` holds the plain folder `client/api`.
    struct Fixture {
        _directory: TempDir,
        state: StateDir,
        caudra: SpaceId,
        client: SpaceId,
        ours: ProjectId,
        theirs: ProjectId,
        base: PathBuf,
        config: PathBuf,
        scratch: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            crate::engine::run_in_process();
            let directory = TempDir::new().unwrap();
            let base = directory.path().canonicalize().unwrap();
            let state = StateDir::from_path(base.join("state"));
            let database = SessionDatabase::open_state(&state).unwrap();
            let [caudra, client] = ["Caudra", "Client"].map(|name| {
                let space = NewSpace {
                    name: name.into(),
                    parent: ALL_SPACES,
                    limits: Limits::default(),
                    default_mode: None,
                };
                database.spaces().create(space, ACTOR).unwrap().id
            });
            let project = |name: &str, space: SpaceId, folders: &[&str]| {
                let id = database
                    .project_registry()
                    .create(name, ProjectKind::Git, LOCAL_NODE, false)
                    .unwrap()
                    .id;
                for folder in folders {
                    let folder = base.join(folder);
                    fs::create_dir_all(&folder).unwrap();
                    git(&folder, &["init", "-q"]);
                    projects::bind(&state, &folder, id, DecidedBy::Operator).unwrap();
                }
                let item = id.to_string();
                let spaces = database.spaces();
                spaces
                    .set_home(ItemKind::Project, &item, space, ACTOR)
                    .unwrap();
                id
            };
            let ours = project("ours", caudra, &["ours"]);
            let theirs = project("theirs", client, &["theirs", "ours/inner"]);
            let api = project("api", client, &[]);
            let theirs_root = base.join("theirs");
            let identity = ["-c", "user.name=T", "-c", "user.email=t@example.test"];
            let commit = ["commit", "-q", "--allow-empty", "-m", "init"];
            git(&theirs_root, &[identity.as_slice(), &commit].concat());
            git(
                &theirs_root,
                &["worktree", "add", "-q", "--detach", "../linked/theirs"],
            );
            for plain in ["plain", "work/notes", "work/client/api"] {
                fs::create_dir_all(base.join(plain)).unwrap();
            }
            projects::bind(
                &state,
                &base.join("work/client/api"),
                api,
                DecidedBy::Operator,
            )
            .unwrap();
            for unknown in ["ours/vendor", "linked/theirs/vendor"] {
                let folder = base.join(unknown);
                fs::create_dir_all(&folder).unwrap();
                git(&folder, &["init", "-q"]);
            }
            database
                .spaces()
                .set_home(ItemKind::Memory, COLLECTION, client, ACTOR)
                .unwrap();
            for notes in ["ours", "theirs", "plain"] {
                fs::create_dir_all(state.path().join(notes_of(&base.join(notes)))).unwrap();
            }
            Self {
                _directory: directory,
                state,
                caudra,
                client,
                ours,
                theirs,
                base,
                config: resolved(&config_dir_path().unwrap()),
                scratch: resolved(&scratch_root_path().unwrap()),
            }
        }

        fn walls(&self, space: SpaceId) -> Walls {
            self.walls_in("ours", space)
        }

        fn walls_in(&self, folder: &str, space: SpaceId) -> Walls {
            let context = SpaceContext::enter(&self.state, None, space).unwrap();
            Walls::around(&context, &self.base.join(folder))
                .unwrap()
                .unwrap()
        }

        fn share_theirs(&self, access: Option<Access>) {
            SessionDatabase::open_state(&self.state)
                .unwrap()
                .spaces()
                .share(
                    ItemKind::Project,
                    &self.theirs.to_string(),
                    self.caudra,
                    access,
                    ACTOR,
                )
                .unwrap();
        }
    }

    fn git(directory: &Path, args: &[&str]) {
        let output = Command::new("git")
            .arg("-C")
            .arg(directory)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn notes_of(folder: &Path) -> PathBuf {
        Path::new(PROJECTS_DIR).join(local_project_id(folder))
    }

    fn resource(
        kind: PermissionResourceKind,
        path: &Path,
        access: PermissionResourceAccess,
    ) -> PermissionResource {
        filesystem_permission_resource(kind, path, access, Path::new("/"))
    }

    fn read(walls: &Walls, path: &Path) -> Result<(), WallError> {
        let file = resource(
            PermissionResourceKind::File,
            path,
            PermissionResourceAccess::Read,
        );
        walls.check(&file, Path::new("/"))
    }

    fn write(walls: &Walls, path: &Path) -> Result<(), WallError> {
        let file = resource(
            PermissionResourceKind::File,
            path,
            PermissionResourceAccess::Write,
        );
        walls.check(&file, Path::new("/"))
    }

    fn search(walls: &Walls, path: &Path) -> Result<(), WallError> {
        let folder = resource(
            PermissionResourceKind::Directory,
            path,
            PermissionResourceAccess::Search,
        );
        walls.check(&folder, Path::new("/"))
    }

    /// What `[Caudra, Client, General]` may open.
    #[test_case(|all: &Fixture| all.base.join("ours") => [true, false, true]; "its_project")]
    #[test_case(|all: &Fixture| all.base.join("ours/new/file.rs") => [true, false, true]; "a_file_to_be_made_in_it")]
    #[test_case(|all: &Fixture| all.base.join("ours/vendor") => [true, false, true]; "a_repository_in_it_nobody_knows")]
    #[test_case(|all: &Fixture| all.base.join("ours/inner") => [true, true, true]; "a_project_both_hold")]
    #[test_case(|all: &Fixture| all.base.join("theirs") => [false, true, true]; "anothers_project")]
    #[test_case(|all: &Fixture| all.base.join("linked/theirs") => [false, true, true]; "a_linked_checkout_of_it")]
    #[test_case(|all: &Fixture| all.base.join("linked/theirs/vendor") => [false, true, true]; "a_repository_in_that_nobody_knows")]
    #[test_case(|all: &Fixture| all.base.join("plain") => [true, true, true]; "a_folder_without_a_project")]
    #[test_case(|all: &Fixture| all.state.path().join(notes_of(&all.base.join("ours"))) => [true, false, false]; "its_notes")]
    #[test_case(|all: &Fixture| all.state.path().join(notes_of(&all.base.join("plain"))) => [false, false, true]; "notes_without_a_project")]
    #[test_case(|all: &Fixture| all.state.path().join(GLOBAL_DIR).join(COLLECTION) => [false, true, false]; "a_collection")]
    #[test_case(|all: &Fixture| all.state.path().join(REMEMBERED_SECRETS_DIR) => [false, false, true]; "generals_secrets")]
    #[test_case(|all: &Fixture| all.state.path().join(REMEMBERED_SECRETS_DIR).join(all.client.to_string()) => [false, true, false]; "a_spaces_secrets")]
    #[test_case(|all: &Fixture| all.state.path().to_path_buf() => [false, false, true]; "the_state_directory")]
    #[test_case(|all: &Fixture| all.config.clone() => [false, false, true]; "the_configuration")]
    #[test_case(|all: &Fixture| all.scratch.join(all.caudra.to_string()) => [true, false, false]; "its_scratch")]
    #[test_case(|all: &Fixture| all.scratch.join("api-quiet-river") => [false, false, true]; "generals_scratch")]
    fn a_path_opens_to_the_spaces_that_see_its_holder(path: fn(&Fixture) -> PathBuf) -> [bool; 3] {
        let fixture = Fixture::new();
        let path = path(&fixture).join(NOTE);
        [fixture.caudra, fixture.client, GENERAL]
            .map(|space| read(&fixture.walls(space), &path).is_ok())
    }

    fn mark(all: &Fixture, project: ProjectId) {
        projects::write_marker(&all.base.join("work"), project, false).unwrap();
    }

    fn give_the_remote_of_ours(all: &Fixture) {
        let [ours, work] = ["ours", "work"].map(|folder| all.base.join(folder));
        git(&work, &["init", "-q"]);
        for repository in [&ours, &work] {
            git(repository, &["remote", "add", "origin", REMOTE]);
        }
        projects::bind(&all.state, &ours, all.ours, DecidedBy::Operator).unwrap();
    }

    /// Links `work` to the repository in `ours` with files alone.
    fn link_to_ours(all: &Fixture) {
        let marker = all.base.join("work/.git");
        let records = all.base.join("ours/.git/worktrees/work");
        fs::create_dir_all(&records).unwrap();
        fs::write(records.join("commondir"), "../..").unwrap();
        fs::write(records.join("gitdir"), marker.to_str().unwrap()).unwrap();
        fs::write(marker, format!("gitdir: {}", records.display())).unwrap();
    }

    #[test_case(|all| mark(all, ProjectId::generate()); "a_marker_with_an_unknown_id")]
    #[test_case(|all| mark(all, all.ours); "a_marker_with_the_id_of_its_project")]
    #[test_case(give_the_remote_of_ours; "a_repository_with_the_remote_of_its_project")]
    #[test_case(link_to_ours; "a_linked_checkout_of_its_repository")]
    fn an_agent_that_claims_a_folder_does_not_open_what_others_hold_in_it(claim: fn(&Fixture)) {
        let fixture = Fixture::new();
        let [work, notes, api] =
            ["work", "work/notes", "work/client/api"].map(|folder| fixture.base.join(folder));
        claim(&fixture);
        projects::find(&fixture.state, &notes, fixture.caudra)
            .unwrap()
            .unwrap();
        let caudra = fixture.walls_in("work/notes", fixture.caudra);
        write(&caudra, &work.join(NOTE)).unwrap();
        search(&caudra, &notes).unwrap();
        assert!(matches!(
            read(&caudra, &api.join(NOTE)),
            Err(WallError::Closed(_))
        ));
        assert!(matches!(
            search(&caudra, &work),
            Err(WallError::HoldsClosed(_))
        ));
        let client = fixture.walls_in("work/client/api", fixture.client);
        write(&client, &api.join(NOTE)).unwrap();
        assert!(matches!(
            read(&client, &work.join(NOTE)),
            Err(WallError::Closed(_))
        ));
    }

    #[test_case("work/.git", false; "a_link_to_a_repository")]
    #[test_case("work/.git/HEAD", false; "a_repository")]
    #[test_case("work/client/.GIT/config", false; "a_repository_in_other_letters")]
    #[test_case("work/.caudra/project.toml", false; "a_marker")]
    #[test_case("work/.caudra/caudra.toml", true; "a_configuration")]
    #[test_case("work/.gitignore", true; "what_git_ignores")]
    #[test_case("work/notes/.git/HEAD", true; "a_repository_beside_it")]
    fn an_agent_claims_no_folder_above_one_that_is_closed(file: &str, open: bool) {
        let fixture = Fixture::new();
        let file = fixture.base.join(file);
        fs::remove_dir_all(fixture.base.join("work/client/api")).unwrap();
        let written = write(&fixture.walls(fixture.caudra), &file);
        assert!(written.is_ok() == open && !matches!(written, Err(WallError::Closed(_))));
        read(&fixture.walls(fixture.caudra), &file).unwrap();
        write(&fixture.walls(GENERAL), &file).unwrap();
    }

    #[test]
    fn a_checkout_on_disk_wins_over_an_older_binding_of_its_place() {
        let fixture = Fixture::new();
        let [theirs, place] = ["theirs", "plain"].map(|folder| fixture.base.join(folder));
        projects::bind(&fixture.state, &place, fixture.ours, DecidedBy::Operator).unwrap();
        read(&fixture.walls(fixture.caudra), &place.join(NOTE)).unwrap();
        git(&theirs, &["worktree", "add", "-q", "--detach", "../plain"]);
        assert!(matches!(
            read(&fixture.walls(fixture.caudra), &place.join(NOTE)),
            Err(WallError::Closed(_))
        ));
    }

    #[test]
    fn a_folder_without_a_project_opens_its_plans_but_not_its_notes() {
        let fixture = Fixture::new();
        let [plans, notes] = project_document_dirs(&fixture.state, &fixture.base.join("plain"));
        fs::create_dir_all(&notes).unwrap();
        let caudra = fixture.walls_in("plain", fixture.caudra);
        write(&caudra, &plans.join(NOTE)).unwrap();
        let kept = notes.parent().unwrap();
        for closed in [kept, &notes, &kept.join("graphs")] {
            assert!(matches!(
                read(&caudra, &closed.join(NOTE)),
                Err(WallError::Closed(_))
            ));
        }
        read(&fixture.walls_in("plain", GENERAL), &notes.join(NOTE)).unwrap();
    }

    #[test_case(SKILLS_SUBDIR, "review/SKILL.md"; "skills")]
    #[test_case(TEMPLATES_SUBDIR, "letter/main.typ"; "document_templates")]
    fn a_space_may_read_what_the_user_set_up_and_only_general_changes_it(folder: &str, file: &str) {
        let fixture = Fixture::new();
        let file = fixture.config.join(folder).join(file);
        let caudra = fixture.walls(fixture.caudra);
        read(&caudra, &file).unwrap();
        assert!(matches!(write(&caudra, &file), Err(WallError::ReadOnly(_))));
        write(&fixture.walls(GENERAL), &file).unwrap();
    }

    #[cfg(unix)]
    #[test_case("ours", "theirs"; "where_the_link_leads")]
    #[test_case("theirs", "ours"; "where_the_text_leads")]
    fn a_path_behind_a_link_must_be_open(from: &str, to: &str) {
        let fixture = Fixture::new();
        let folder = fixture.base.join(to).join("folder");
        fs::create_dir(&folder).unwrap();
        let link = fixture.base.join(from).join("link");
        std::os::unix::fs::symlink(folder, &link).unwrap();
        assert!(matches!(
            read(&fixture.walls(fixture.caudra), &link.join("..").join(NOTE)),
            Err(WallError::Closed(_))
        ));
    }

    #[test]
    fn a_share_opens_a_folder_as_far_as_it_goes() {
        let fixture = Fixture::new();
        let file = fixture.base.join("linked/theirs").join(NOTE);
        fixture.share_theirs(Some(Access::Read));
        let caudra = fixture.walls(fixture.caudra);
        read(&caudra, &file).unwrap();
        assert!(matches!(write(&caudra, &file), Err(WallError::ReadOnly(_))));
        fixture.share_theirs(Some(Access::Use));
        write(&fixture.walls(fixture.caudra), &file).unwrap();
    }

    #[test_case("ours", true; "its_own_project")]
    #[test_case("plain", true; "a_folder_that_holds_nothing")]
    #[test_case("linked", false; "a_folder_with_a_linked_checkout")]
    #[test_case("", false; "a_folder_above_everything")]
    fn a_search_stays_out_of_what_holds_something_closed(folder: &str, open: bool) {
        let fixture = Fixture::new();
        let caudra = fixture.walls(fixture.caudra);
        let folder = fixture.base.join(folder);
        assert_eq!(search(&caudra, &folder).is_ok(), open);
        let mut listing = resource(
            PermissionResourceKind::Directory,
            &folder,
            PermissionResourceAccess::List,
        );
        listing
            .attributes
            .insert(BROWSE_RECURSION_ATTRIBUTE.into(), BROWSE_DIRECT.into());
        caudra.check(&listing, Path::new("/")).unwrap();
    }

    #[test]
    fn a_project_in_the_home_folder_claims_nothing_else_there() {
        let fixture = Fixture::new();
        let home = resolved(&home().unwrap());
        SessionDatabase::open_state(&fixture.state)
            .unwrap()
            .project_registry()
            .upsert_binding(&Binding {
                local_id: local_project_id(&home),
                decision: Decision {
                    state: BindingState::Bound,
                    project: Some(fixture.theirs),
                    decided_by: Some(DecidedBy::Auto),
                    candidates: Vec::new(),
                },
                fingerprint: "{}".into(),
                root: home.to_string_lossy().into_owned(),
                fingerprinted_ms: 0,
                bound_ms: None,
                last_seen_ms: 0,
            })
            .unwrap();
        read(&fixture.walls(fixture.caudra), &home.join("no-such-file")).unwrap();
    }

    #[test]
    fn yolo_passes_no_wall_but_to_the_sessions_own_plan() {
        let fixture = Fixture::new();
        let cwd = fixture.base.join("ours");
        let config = PermissionsConfig {
            yolo: true,
            ..PermissionsConfig::default()
        };
        let manager = mgr_with(config, cwd.clone());
        let policy = |path: &Path, exact_plan| {
            let request = project_read_request(&cwd, path.to_str().unwrap());
            let context = EvaluationContext {
                revision: *manager.context_revision.read().unwrap(),
                plan_scoped: false,
                builtin_allows: true,
                force_prompt: false,
                forced: false,
                exact_plan,
            };
            manager.current_policy(&request, &context)
        };
        let closed = fixture.base.join("theirs").join(NOTE);
        assert!(policy(&closed, None).unwrap().automatic);
        manager.enter(&SpaceContext::enter(&fixture.state, None, fixture.caudra).unwrap());
        assert!(policy(&cwd.join(NOTE), None).unwrap().automatic);
        assert_eq!(
            policy(&closed, None).err().unwrap().to_string(),
            WallError::Closed(closed.clone()).to_string()
        );
        assert!(policy(&closed, Some(PlanAccess::Read)).is_ok());

        fixture.share_theirs(Some(Access::Read));
        assert!(policy(&closed, None).unwrap().automatic);
        fixture.share_theirs(None);
        assert!(policy(&closed, None).is_err());
    }

    #[test]
    fn nothing_is_closed_while_general_is_alone() {
        let directory = TempDir::new().unwrap();
        let state = StateDir::from_path(directory.path().join("state"));
        let context = SpaceContext::enter(&state, None, GENERAL).unwrap();
        assert!(Walls::around(&context, directory.path()).unwrap().is_none());
    }
}
