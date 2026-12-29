//! Keeps the file tools of an agent out of what its space does not see. A
//! project folder is open to the spaces that may use the project. Among
//! Caudra's own files, notes follow their project or collection, each space
//! has its own scratch directory, only General sees the configuration, and no
//! space sees the rest, which holds something of every space. Everything else
//! is open to every space. A shell runs as the user, so it passes these walls,
//! but where only commands that read may run, those open no more than the file
//! tools do. There, and where the shell is blocked, no tool changes a file that
//! names or is a program which such a command or Caudra itself then starts. A
//! limit can also keep every tool from changing files outside the projects of
//! the space.

use std::cell::{LazyCell, OnceCell};
use std::collections::HashMap;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::iter;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use caudra_config::files::CONFIG_FILES;
use caudra_config::limits::{LimitPart, Refusal};
use caudra_config::spaces::{SpaceContext, SpaceView};
use caudra_storage::hub_managed::{SKILLS_DIR, hub_managed_dir};
use caudra_storage::id::SpaceId;
use caudra_storage::log::file_path;
use caudra_storage::memory_collections::GLOBAL_DIR;
use caudra_storage::paths::{
    cache_dir_path, config_dir_path, data_dir_path, home, incremental_canonicalize, logs_dir_path,
    scratch_root_path,
};
use caudra_storage::permission_state::{BROWSE_DIRECT, BROWSE_RECURSION_ATTRIBUTE};
use caudra_storage::project_identity::ProjectId;
use caudra_storage::projects::{PROJECTS_DIR, local_project_id, project_document_dirs, state_root};
use caudra_storage::secrets::REMEMBERED_SECRETS_DIR;
use caudra_storage::spaces::{Access, GENERAL, ItemKind};
use caudra_storage::{SKILL_REFERENCES_DIR, StateDir, ephemeral_root_of, ephemeral_roots_below};
use caudra_typst::packages::PackageDirs;
use caudra_typst::templates::TEMPLATES_SUBDIR;
use thiserror::Error;

use super::repository::{global_settings, may_be_bare};
use super::structured::is_filesystem_read_kind;
use super::{
    PermissionManager, PermissionPolicyError, PermissionResource, PermissionResourceAccess,
    PermissionResourceKind, normalize_scope_path,
};
use crate::agent::INSTRUCTION_FILES;
use crate::apps::shell_env;
use crate::decisions::PERMISSION_QUESTION_FILE;
use crate::library::LibraryRoots;
use crate::projects::{
    BoundFolder, BoundFolders, Folder, GIT_MARKER, MARKER_PATH, ProjectsError, bound_folders,
    held_access, holding, kept_access, session_folders,
};
use crate::scratch::PREVIEWS_DIRECTORY;
use crate::tools::{SHELL_TOOL_NAME, resolve_path};
use crate::worktree::WORKTREES_DIR;

/// Where Linux shows its processes, each in a folder named by its number.
const PROCESSES: &str = "/proc";
/// The folder there of the process that looks.
const OWN_PROCESS: &str = "/proc/self";
/// How many links Linux follows in one path.
const MAX_LINKS: usize = 40;
const PATH_VARIABLE: &str = "PATH";
const KEEPS_GIT: &str =
    "No tool changes files in .git, because git runs programs that are named there.";
const KEEPS_GIT_DIRECTORIES: &str =
    "No tool changes files in a git directory, because git runs programs that are named there.";
const KEEPS_COMMANDS: &str =
    "No tool changes files in a folder of PATH, because commands run programs from there.";
const KEEPS_SETTINGS: &str =
    "No tool changes Caudra's settings, because Caudra runs programs that are named there.";
const KEEPS_GIT_SETTINGS: &str =
    "No tool changes git's global settings, because git runs programs that are named there.";
/// What is in the configuration directory besides [`CONFIG_FILES`].
const OTHER_CONFIGURATION: [&str; 6] = [
    INSTRUCTION_FILES[0],
    PERMISSION_QUESTION_FILE,
    "lua",
    "plugin.toml",
    "providers",
    "themes",
];

/// A folder that holds a path, and what the agent may do in it.
type Holder = (PathBuf, Option<Access>);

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
        "{} is or holds a folder of another space, so the agents of this space may not change \
         what makes it a repository or a project",
        .0.display()
    )]
    Claims(PathBuf),
    #[error("{0}. {1}")]
    StartsPrograms(Box<Refusal>, &'static str),
    #[error("{refusal}. {} is in none of them{}", .path.display(), way_out(.unbound.as_deref()))]
    OutsideProjects {
        refusal: Box<Refusal>,
        path: PathBuf,
        /// The folder the agent works in, if `path` is outside only because
        /// that is no project.
        unbound: Option<PathBuf>,
    },
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error("the projects of this machine could not be read: {0}")]
    Projects(#[from] ProjectsError),
    #[error("Caudra's own directories could not be found: {0}")]
    Directories(#[from] io::Error),
}

fn way_out(unbound: Option<&Path>) -> String {
    match unbound {
        Some(folder) => format!(
            ". The user can make {} a project on the Projects page.",
            folder.display()
        ),
        None => ", so write in a project or in your scratch directory.".to_owned(),
    }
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
            let Some(walls) = Walls::around(&space, &self.project_cwd())? else {
                return Ok(());
            };
            paths
                .into_iter()
                .try_for_each(|resource| walls.check(resource, &cwd))
        };
        check().map_err(|error| told(&space, &error))
    }

    /// Whether Caudra keeps what `resources` name beside its notes, as it does the plan of a
    /// session. A plan in a folder of the user is no more open than what else is there.
    pub(super) fn is_kept_beside_notes(&self, resources: &[PermissionResource]) -> bool {
        let space = self.space();
        let Some(state) = space.as_ref().and_then(SpaceContext::state_dir) else {
            return true;
        };
        let notes = resolved(state.persistent_path()).join(PROJECTS_DIR);
        let cwd = self.project().cwd.clone();
        resources
            .iter()
            .flat_map(|resource| places(&resource.value, &cwd))
            .all(|place| place.starts_with(&notes))
    }
}

/// What an agent of `space` is told of `error`. A refusal of the space is noted
/// there, so the chat can show how to lift it.
fn told(space: &SpaceContext, error: &WallError) -> PermissionPolicyError {
    if let WallError::StartsPrograms(refusal, _) | WallError::OutsideProjects { refusal, .. } =
        error
    {
        space.refuse(Refusal::clone(refusal));
    }
    PermissionPolicyError(error.to_string())
}

/// Refuses a session that an agent of `space` starts in the canonical `cwd`
/// where a limit keeps changes in the projects of the space, unless `cwd` is in
/// one. The repository that the session would make a project has to be in one
/// too.
pub(crate) fn check_picked_folder(
    space: &SpaceContext,
    cwd: &Path,
) -> Result<(), PermissionPolicyError> {
    let check = || {
        let Some(walls) = Walls::around(space, cwd)? else {
            return Ok(());
        };
        walls.check_in_projects(cwd)?;
        let folder = Folder::of(cwd);
        match walls.folders.project_of(&folder.local_id) {
            Some(_) => Ok(()),
            None => walls.check_in_projects(&folder.state_root),
        }
    };
    check().map_err(|error| told(space, &error))
}

/// Refuses a session of `space` in the canonical `cwd` unless its agents may
/// change what is in every place its `folder` stands for. A new project there
/// would open them all.
pub(crate) fn check_new_folder(
    space: &SpaceContext,
    cwd: &Path,
    folder: &Folder,
) -> Result<(), PermissionPolicyError> {
    [cwd, &folder.tree, &folder.state_root]
        .into_iter()
        .try_for_each(changeable(space, cwd))
}

/// Tells which files and directories the agents of `space` that work in `cwd`
/// may read, for what Caudra gives them from the folders around `cwd` without
/// a tool call. Refuses them all while that cannot be told.
pub(crate) fn readable(
    space: &SpaceContext,
    cwd: &Path,
) -> impl Fn(&Path) -> Result<(), PermissionPolicyError> {
    open_to(space, cwd, |walls, path| walls.check_access(path, true))
}

/// [`readable`] for what Caudra changes there itself.
pub(crate) fn changeable(
    space: &SpaceContext,
    cwd: &Path,
) -> impl Fn(&Path) -> Result<(), PermissionPolicyError> {
    open_to(space, cwd, |walls, path| walls.check_access(path, false))
}

/// [`changeable`] for what Caudra writes there in the words of an agent, which
/// a limit can keep in the projects of the space.
pub(crate) fn changeable_by_agents(
    space: &SpaceContext,
    cwd: &Path,
) -> impl Fn(&Path) -> Result<(), PermissionPolicyError> {
    open_to(space, cwd, |walls, path| {
        walls.check_access(path, false)?;
        walls.check_in_projects(path)
    })
}

fn open_to(
    space: &SpaceContext,
    cwd: &Path,
    check: impl Fn(&Walls, &Path) -> Result<(), WallError>,
) -> impl Fn(&Path) -> Result<(), PermissionPolicyError> {
    let walls = LazyCell::new(|| {
        Walls::around(space, cwd).inspect_err(|error| {
            tracing::warn!(%error, cwd = %cwd.display(), "could not tell what is open to a space");
        })
    });
    let refusal = |error: &WallError| PermissionPolicyError(error.to_string());
    move |path| match walls.as_ref().map_err(refusal)? {
        Some(walls) => check(walls, &resolved(path)).map_err(|error| refusal(&error)),
        None => Ok(()),
    }
}

/// The walls around one agent, as they stand now.
struct Walls {
    view: Arc<SpaceView>,
    state: StateDir,
    cwd: PathBuf,
    folders: BoundFolders,
    /// Where this machine's sessions work, read once a folder is asked for that
    /// `folders` does not know. `None` when that failed.
    worked_in: OnceCell<Option<HashMap<String, PathBuf>>>,
    /// The id of the folder the agent works in, which its notes and plans are
    /// kept under, and the project that has them.
    own: (String, Option<ProjectId>),
    /// Holds a directory of notes for every folder, named by its id.
    notes: PathBuf,
    /// Holds a directory for every memory collection, named like it.
    collections: PathBuf,
    /// Hold a directory for every space but General, named by its id.
    per_space: [PathBuf; 2],
    /// The other folders Caudra keeps for itself, and those plans while no
    /// project has them.
    caudras: Vec<Holder>,
    /// The folders whose content Caudra offers to the agents of every space.
    offered: Vec<PathBuf>,
    directories: Directories,
}

/// The directories Caudra keeps for itself. Some are the same one on Windows.
struct Directories {
    config: PathBuf,
    state: PathBuf,
    data: PathBuf,
    cache: PathBuf,
    logs: PathBuf,
    scratch: PathBuf,
}

impl Directories {
    fn library(&self) -> LibraryRoots {
        LibraryRoots {
            config: Some(self.config.clone()),
            home: home(),
            hub: None,
        }
    }

    /// What Caudra reads its settings from, and where each that is a link leads.
    fn configuration(&self) -> impl Iterator<Item = PathBuf> {
        CONFIG_FILES
            .iter()
            .map(|file| file.name)
            .chain(OTHER_CONFIGURATION)
            .map(|name| self.config.join(name))
            .chain(self.library().profile_dir())
            .flat_map(|entry| {
                let target = entry.is_symlink().then(|| resolved(&entry));
                iter::once(entry).chain(target)
            })
    }

    /// Whether Caudra may read a setting from `path`. Where one directory holds
    /// more than the settings, only what is named counts.
    fn holds_settings(&self, path: &Path) -> bool {
        (self.config != self.state && path.starts_with(&self.config))
            || self.configuration().any(|entry| path.starts_with(entry))
    }

    /// The directories, and what is in them for more agents than the rest,
    /// each with what an agent may do there, which `general` tells of what is
    /// General's. Of two that are the same, the later one counts.
    fn holders(&self, general: Option<Access>) -> Vec<Holder> {
        let files = self.configuration().chain([file_path(&self.logs, 0)]);
        let worktrees = (self.data.join(WORKTREES_DIR), Some(Access::Use));
        [&self.config, &self.logs, &self.scratch]
            .map(|root| (root.clone(), general))
            .into_iter()
            .chain([&self.state, &self.data, &self.cache].map(|root| (root.clone(), None)))
            .chain(files.map(|file| (file, general)))
            .chain([worktrees])
            .collect()
    }

    fn offered(&self) -> Vec<PathBuf> {
        let library = self.library();
        library
            .skill_dirs()
            .into_iter()
            .chain(library.command_dirs())
            .chain([
                hub_managed_dir(&self.state).join(SKILLS_DIR),
                self.state.join(SKILL_REFERENCES_DIR),
                self.config.join(TEMPLATES_SUBDIR),
                PackageDirs::standard(&self.cache).cache,
            ])
            .map(|folder| resolved(&folder))
            .collect()
    }
}

impl Walls {
    /// The walls around an agent of `space` that works in the canonical `cwd`.
    /// `None` while no other space holds anything and nothing limits the agent,
    /// which could lift its limits with what Caudra keeps for itself.
    fn around(space: &SpaceContext, cwd: &Path) -> Result<Option<Self>, WallError> {
        let view = space.current()?;
        let needed = view.tree().is_divided() || !view.limits().is_empty();
        let Some(state) = space.state_dir().filter(|_| needed) else {
            return Ok(None);
        };
        let folders = bound_folders(state)?;
        // Read last: a project that another space makes in between counts as General's.
        let view = space.current()?;
        let own = local_project_id(cwd);
        let keeper = folders.keeper(&own, Some(&state_root(cwd)));
        let [plans, _] = project_document_dirs(state, cwd);
        let state_dir = state.clone();
        let state = resolved(state.persistent_path());
        let scratch = resolved(&scratch_root_path()?);
        let general = (view.space() == GENERAL).then_some(Access::Home);
        let directories = Directories {
            config: resolved(&config_dir_path()?),
            state: state.clone(),
            data: resolved(&data_dir_path()?),
            cache: resolved(&cache_dir_path()?),
            logs: resolved(&logs_dir_path()?),
            scratch: scratch.clone(),
        };
        let mut caudras = directories.holders(general);
        if keeper.is_none() {
            caudras.push((resolved(&plans), Some(Access::Home)));
        }
        Ok(Some(Self {
            view,
            state: state_dir,
            cwd: cwd.to_path_buf(),
            folders,
            worked_in: OnceCell::new(),
            own: (own, keeper),
            notes: state.join(PROJECTS_DIR),
            collections: state.join(GLOBAL_DIR),
            per_space: [state.join(REMEMBERED_SECRETS_DIR), scratch],
            caudras,
            offered: directories.offered(),
            directories,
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
        self.check_access(path, reading)?;
        if !reading {
            self.check_in_projects(path)?;
            if let Some(refusal) = self.limits_programs()
                && let Some(reason) = self.starts_programs(path)
            {
                return Err(WallError::StartsPrograms(Box::new(refusal), reason));
            }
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
            Some(folder) if !reading && self.takes_over(folder) => {
                Err(WallError::Claims(folder.to_path_buf()))
            }
            _ => Ok(()),
        }
    }

    fn check_access(&self, path: &Path, reading: bool) -> Result<(), WallError> {
        match self.access(path) {
            None => Err(WallError::Closed(path.to_path_buf())),
            Some(Access::Read) if !reading => Err(WallError::ReadOnly(path.to_path_buf())),
            Some(_) => Ok(()),
        }
    }

    /// Refuses a change of `path` where a limit keeps changes in the projects of
    /// the space. What Caudra keeps for the agent is open too: its scratch
    /// directory, notes, plans, graphs and collections.
    fn check_in_projects(&self, path: &Path) -> Result<(), WallError> {
        let Some(by) = self.view.limits().changes_only_in_projects() else {
            return Ok(());
        };
        let caudras = self.caudras_holder(path);
        let mut projects = self.projects_around(path, caudras.as_ref()).peekable();
        let unclaimed = projects.peek().is_none();
        let open = match &caudras {
            Some((root, access)) if unclaimed => {
                let for_agents = [&self.notes, &self.collections, &self.directories.scratch];
                lets(*access, false) && for_agents.iter().any(|shelf| root.starts_with(shelf))
            }
            _ => lets(held_access(&self.view, projects), false),
        };
        if open {
            return Ok(());
        }
        let own = Folder::of(&self.cwd);
        let would_be_open = unclaimed
            && path.starts_with(&own.tree)
            && self.folders.may_claim(&own.tree)
            && self.reaches_into(&own.tree, caudras.as_ref());
        Err(WallError::OutsideProjects {
            refusal: Box::new(Refusal::OutsideProjects { by: by.clone() }),
            path: path.to_path_buf(),
            unbound: would_be_open.then_some(own.state_root),
        })
    }

    /// Why the agent may not have every program started that it likes, `None`
    /// when it may.
    fn limits_programs(&self) -> Option<Refusal> {
        let limits = self.view.limits();
        if let Err(blocked) = limits.check(LimitPart::Tool, SHELL_TOOL_NAME) {
            return Some(blocked.into());
        }
        let by = limits.read_only_commands()?.clone();
        Some(Refusal::NotReadOnly { by })
    }

    /// Why no agent with [such a limit](Self::limits_programs) changes `path`.
    /// A git directory with another name ends where a checkout in it begins.
    fn starts_programs(&self, path: &Path) -> Option<&'static str> {
        let repository = path
            .ancestors()
            .find(|folder| may_be_bare(folder) || folder.join(GIT_MARKER).exists());
        if path
            .iter()
            .any(|part| part.eq_ignore_ascii_case(GIT_MARKER))
        {
            Some(KEEPS_GIT)
        } else if repository.is_some_and(may_be_bare) {
            Some(KEEPS_GIT_DIRECTORIES)
        } else if command_folders().any(|folder| path.parent() == Some(folder.as_path())) {
            Some(KEEPS_COMMANDS)
        } else if self.directories.holds_settings(path) {
            Some(KEEPS_SETTINGS)
        } else if global_settings().any(|place| path.starts_with(resolved(&place))) {
            Some(KEEPS_GIT_SETTINGS)
        } else {
            None
        }
    }

    /// What the agent may do with `path`. The project folders that hold it
    /// decide. What Caudra offers to every space stays readable for all. In
    /// General all project folders are open.
    fn access(&self, path: &Path) -> Option<Access> {
        if shows_a_process(path) {
            return None;
        }
        let caudras = self.caudras_holder(path);
        let mut holders = self
            .projects_around(path, caudras.as_ref())
            .filter(|_| self.view.space() != GENERAL)
            .peekable();
        if holders.peek().is_none() {
            return caudras
                .as_ref()
                .map_or(Some(Access::Use), |(_, access)| *access);
        }
        let offered = caudras
            .as_ref()
            .is_some_and(|(root, _)| self.offered.contains(root));
        held_access(&self.view, holders).or(offered.then_some(Access::Read))
    }

    /// The projects that hold `path`, which `caudras` is the
    /// [nearest holder](Self::caudras_holder) of.
    fn projects_around(
        &self,
        path: &Path,
        caudras: Option<&Holder>,
    ) -> impl Iterator<Item = ProjectId> {
        let around = self.folders.around(path);
        holding(around.take_while(move |folder| self.reaches_into(&folder.root, caudras)))
            .map(|folder| folder.project)
    }

    /// Whether a project at `root` has a say in what is in `caudras`. One above
    /// a folder Caudra keeps for itself has none, unless Caudra offers that one
    /// to every space.
    fn reaches_into(&self, root: &Path, caudras: Option<&Holder>) -> bool {
        caudras.is_none_or(|(above, _)| root.starts_with(above) || self.offered.contains(above))
    }

    /// The nearest holder of `path` among the folders Caudra keeps for itself.
    fn caudras_holder(&self, path: &Path) -> Option<Holder> {
        let own = |space: SpaceId| (space == self.view.space()).then_some(Access::Home);
        let caudras = self
            .caudras
            .iter()
            .filter(|(root, _)| path.starts_with(root));
        let offered = self
            .offered
            .iter()
            .filter(|root| path.starts_with(root))
            .map(|root| (root.clone(), own(GENERAL).or(Some(Access::Read))));
        let ephemeral = ephemeral_root_of(path).map(|root| (root, None));
        let notes = entry(&self.notes, path).map(|(root, id)| (root, self.notes_access(&id)));
        let collections = entry(&self.collections, path)
            .map(|(root, name)| (root, self.view.access(ItemKind::Memory, &name)));
        let per_space = self
            .per_space
            .iter()
            .filter_map(|shelf| entry(shelf, path))
            .map(|(root, name)| {
                // Some file systems take the same name in another case for it.
                let previews = name.to_uppercase() == PREVIEWS_DIRECTORY.to_uppercase();
                let access = own(name.parse().unwrap_or(GENERAL));
                (root, access.filter(|_| !previews))
            });
        caudras
            .cloned()
            .chain(offered)
            .chain(ephemeral)
            .chain(per_space)
            .chain(notes)
            .chain(collections)
            .max_by_key(|(root, _)| root.components().count())
    }

    fn project_access(&self, project: ProjectId) -> Option<Access> {
        self.view.access(ItemKind::Project, &project.to_string())
    }

    /// What the agent may do with what is kept for the folder `local_id`. A
    /// folder below a marked one has no binding, so only the sessions that work
    /// there tell where it is.
    fn notes_access(&self, local_id: &str) -> Option<Access> {
        let (own, keeper) = &self.own;
        let keeper = if local_id == own {
            *keeper
        } else if self.folders.knows(local_id) {
            self.folders.keeper(local_id, None)
        } else {
            let worked_in = self
                .worked_in
                .get_or_init(|| session_folders(&self.state).ok());
            let place = worked_in.as_ref()?.get(local_id);
            self.folders.keeper(local_id, place.map(PathBuf::as_path))
        };
        kept_access(&self.view, keeper)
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
        let general = self.view.space() == GENERAL;
        let projects = self
            .folders
            .iter()
            .filter(|folder| !general && !lets(self.project_access(folder.project), reading))
            .flat_map(BoundFolder::places);
        self.caudras
            .iter()
            .map(|(root, _)| root)
            .chain(&self.offered)
            .cloned()
            .chain(entries)
            .chain(ephemeral_roots_below(path))
            .chain([PathBuf::from(OWN_PROCESS)])
            .chain(projects)
            .filter(|root| root != path && root.starts_with(path))
            .any(|root| !lets(self.access(&root), reading) && root.exists())
    }

    /// Whether the agent would take a folder from another space by making
    /// `folder` a repository or a project: that one or one in it, also while it
    /// is absent.
    fn takes_over(&self, folder: &Path) -> bool {
        self.folders
            .iter()
            .flat_map(BoundFolder::places)
            .filter(|root| root.starts_with(folder))
            .chain([folder.to_path_buf()])
            .any(|root| self.is_anothers(&root))
    }

    /// Whether projects hold `path`, and all of them are of other spaces.
    fn is_anothers(&self, path: &Path) -> bool {
        let mut holders = holding(self.folders.around(path)).peekable();
        holders.peek().is_some()
            && holders.all(|folder| self.project_access(folder.project) != Some(Access::Home))
    }
}

/// The folders where Caudra and the shells it starts find a program by its name.
fn command_folders() -> impl Iterator<Item = PathBuf> {
    let set = shell_env().set.remove(PATH_VARIABLE).map(OsString::from);
    [env::var_os(PATH_VARIABLE), set]
        .into_iter()
        .flatten()
        .flat_map(|path| env::split_paths(&path).collect::<Vec<_>>())
        .map(|folder| resolved(&folder))
}

/// Whether `path` is in what Linux shows of a process, such as the secrets in
/// the environment of a command another space runs.
fn shows_a_process(path: &Path) -> bool {
    path.starts_with(OWN_PROCESS)
        || entry(Path::new(PROCESSES), path)
            .is_some_and(|(_, name)| name.bytes().all(|digit| digit.is_ascii_digit()))
}

/// The folder of the first process that `path` leads through. Behind it lies
/// what that process sees, and `/proc/self` is another one for each that looks.
pub fn entered_process(path: &Path) -> Option<PathBuf> {
    let mut place = PathBuf::new();
    let mut rest = path.to_path_buf();
    for _ in 0..MAX_LINKS {
        let mut steps = rest.components();
        let target = loop {
            match steps.next()? {
                Component::ParentDir => {
                    place.pop();
                }
                step => place.push(step),
            }
            if shows_a_process(&place) {
                return Some(place);
            }
            if let Ok(target) = fs::read_link(&place) {
                break target;
            }
        };
        place.pop();
        rest = target.join(steps.as_path());
    }
    None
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

/// `path` with its links followed as far as it exists, or the folder of the
/// first process it leads through.
fn resolved(path: &Path) -> PathBuf {
    entered_process(path)
        .or_else(|| incremental_canonicalize(path))
        .unwrap_or_else(|| path.to_path_buf())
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
    #[cfg(unix)]
    use std::fs::Permissions;
    #[cfg(unix)]
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::process::Command;

    use caudra_config::PermissionsConfig;
    use caudra_config::limits::LevelOwner;
    #[cfg(unix)]
    use caudra_config::{AppsConfig, decisions::DecisionsConfig, shell_env::ShellEnvConfig};
    use caudra_storage::auth::now_millis;
    use caudra_storage::id::SessionId;
    use caudra_storage::project_registry::{
        Binding, BindingState, DecidedBy, Decision, LOCAL_NODE, ProjectKind,
    };
    use caudra_storage::projects::project_graphs_dir;
    use caudra_storage::serve_record::serve_record_path;
    use caudra_storage::sessions::{LedgerEntry, SessionDatabase, StoredTokenUsage};
    use caudra_storage::spaces::limits::Limits;
    use caudra_storage::usage_ledger::LedgerPurpose;
    #[cfg(unix)]
    use rustix::process::geteuid;
    use tempfile::TempDir;
    use test_case::test_case;

    use self::Change::{Closed, Made, Outside};
    use super::PermissionResourceAccess::{List, Read, Search, Write};
    use super::PermissionResourceKind::{Directory, File};
    use super::*;
    use crate::StoredSession;
    #[cfg(unix)]
    use crate::apps::{self, ModelAccess, ToolLists};
    use crate::permissions::enforce::EvaluationContext;
    use crate::permissions::tests::{mgr_with, project_read_request};
    use crate::permissions::{filesystem_permission_resource, opened_by_git};
    use crate::projects;
    use crate::spaces::tests::{ACTOR, only_in_projects, space};
    use crate::tools::native::plan::PlanAccess;
    use crate::tools::native::skill::SKILLS_SUBDIR;

    const NOTE: &str = "notes.md";
    const COLLECTION: &str = "recipes";
    const REMOTE: &str = "https://example.test/ours.git";
    const MODEL: &str = "test/model";
    const IDENTITY: [&str; 4] = ["-c", "user.name=T", "-c", "user.email=t@example.test"];
    const SECRET: &str = "the fee is 40";
    /// The mode of a folder that nobody may enter.
    #[cfg(unix)]
    const LOCKED: u32 = 0o600;
    /// Print [`SECRET`] from a commit and from a checkout.
    const SHOW: &[&str] = &["show", "HEAD:notes.md"];
    const DIFF: &[&str] = &["diff"];
    const YEAR_MS: u64 = 365 * 24 * 60 * 60 * 1000;

    /// Three spaces that look at the same files: `caudra` holds the project
    /// in `ours`, and `client` the one in `theirs`, which has a linked
    /// checkout, and which the user also bound a folder inside `ours` to. In
    /// `work`, which is nobody's, `client` holds the plain folder `client/api`.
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
            let [caudra, client] = ["Caudra", "Client"].map(|name| database.spaces().made(name));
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
            commit(&theirs_root);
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

        /// The walls around an agent of General for which only commands that
        /// read may run, and around one that has no limit.
        fn limited_and_free(&self) -> [Walls; 2] {
            let space = SpaceContext::enter(&self.state, None, GENERAL).unwrap();
            [only_reading(&space), space]
                .map(|space| Walls::around(&space, &self.base).unwrap().unwrap())
        }

        /// The walls around an agent of `space` in `folder` that changes files
        /// only in the projects of its space.
        fn in_projects(&self, folder: impl AsRef<Path>, space: SpaceId) -> Walls {
            let context = SpaceContext::enter(&self.state, None, space).unwrap();
            Walls::around(&only_in_projects(&context), &self.base.join(folder))
                .unwrap()
                .unwrap()
        }

        /// Whether an agent of `space` may search every folder git opens in
        /// `folder`, and git does no more than that.
        fn git_may_run_in(&self, folder: &Path, space: SpaceId) -> bool {
            let walls = self.walls(space);
            opened_by_git(folder).is_some_and(|(opened, refused)| {
                refused.is_none() && opened.iter().all(|folder| search(&walls, folder).is_ok())
            })
        }

        fn share_theirs(&self, access: Option<Access>) {
            self.share_project(self.caudra, access);
        }

        fn share_project(&self, space: SpaceId, access: Option<Access>) {
            self.share(ItemKind::Project, &self.theirs.to_string(), space, access);
        }

        fn share(&self, kind: ItemKind, item: &str, space: SpaceId, access: Option<Access>) {
            SessionDatabase::open_state(&self.state)
                .unwrap()
                .spaces()
                .share(kind, item, space, access, ACTOR)
                .unwrap();
        }

        /// A linked checkout of `ours` where Caudra makes its worktrees.
        fn worktree_of_ours(&self) -> PathBuf {
            let ours = self.base.join("ours");
            let worktrees = data_dir_path().unwrap().join(WORKTREES_DIR);
            let worktree = worktrees.join(self.base.file_name().unwrap());
            commit(&ours);
            let add = ["worktree", "add", "-q", "--detach"];
            git(&ours, &[&add[..], &[worktree.to_str().unwrap()]].concat());
            worktree
        }

        /// The configuration, once the folder around it is in a project that
        /// General may use.
        fn configuration_in_theirs(&self) -> PathBuf {
            self.share_project(GENERAL, Some(Access::Use));
            let around = self.config.parent().unwrap();
            projects::bind(&self.state, around, self.theirs, DecidedBy::Operator).unwrap();
            self.config.clone()
        }

        /// A linked checkout of `theirs`, which General only reads, in a folder
        /// of `ours`, which it may use.
        fn theirs_in_ours(&self) -> PathBuf {
            self.share_project(GENERAL, Some(Access::Read));
            let ours = self.ours.to_string();
            self.share(ItemKind::Project, &ours, GENERAL, Some(Access::Use));
            let around = self.base.join("linked");
            projects::bind(&self.state, &around, self.ours, DecidedBy::Operator).unwrap();
            around.join("theirs")
        }

        /// The notes of a session that `client` runs in a folder below its plain
        /// one, which has a marker.
        fn work_below_a_marker(&self) -> PathBuf {
            let api = self.base.join("work/client/api");
            let project = projects::status(&self.state, &api).unwrap().unwrap();
            let project = project.decision.project.unwrap();
            projects::write_marker(&api, project, false).unwrap();
            let docs = api.join("docs");
            fs::create_dir(&docs).unwrap();
            let mut session = StoredSession::new(MODEL, docs.to_str().unwrap());
            session.set_space(Some(self.client));
            SessionDatabase::open_state(&self.state)
                .unwrap()
                .save(&session, None)
                .unwrap();
            notes_of(&docs)
        }

        /// The same notes after the folder with the marker became a repository.
        fn work_before_a_repository(&self) -> PathBuf {
            let notes = self.work_below_a_marker();
            git(&self.base.join("work/client/api"), &["init", "-q"]);
            notes
        }
    }

    /// `walls` as they are on Windows, where Caudra keeps its configuration,
    /// state, data and logs in the one directory `root`.
    fn in_one_directory(walls: Walls, root: &Path) -> Walls {
        let directories = Directories {
            config: root.to_path_buf(),
            state: root.to_path_buf(),
            data: root.to_path_buf(),
            cache: root.join("cache"),
            logs: root.to_path_buf(),
            scratch: walls.directories.scratch.clone(),
        };
        let general = (walls.view.space() == GENERAL).then_some(Access::Home);
        Walls {
            caudras: directories.holders(general),
            offered: directories.offered(),
            directories,
            ..walls
        }
    }

    fn commit(repository: &Path) {
        let commit = ["commit", "-q", "--allow-empty", "-m", "change"];
        git(repository, &[IDENTITY.as_slice(), &commit].concat());
    }

    fn commit_a_secret(repository: &Path) {
        fs::write(repository.join(NOTE), SECRET).unwrap();
        git(repository, &["add", NOTE]);
        commit(repository);
    }

    fn git(directory: &Path, args: &[&str]) -> String {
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
        String::from_utf8(output.stdout).unwrap()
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
        let file = resource(File, path, Read);
        walls.check(&file, Path::new("/"))
    }

    fn write(walls: &Walls, path: &Path) -> Result<(), WallError> {
        let file = resource(File, path, Write);
        walls.check(&file, Path::new("/"))
    }

    fn search(walls: &Walls, path: &Path) -> Result<(), WallError> {
        let folder = resource(Directory, path, Search);
        walls.check(&folder, Path::new("/"))
    }

    /// What `[Caudra, Client, General]` may open.
    #[test_case(|all: &Fixture| all.base.join("ours") => [true, false, true]; "its_project")]
    #[test_case(|all: &Fixture| all.base.join("ours/new/file.rs") => [true, false, true]; "a_file_to_be_made_in_it")]
    #[test_case(|all: &Fixture| all.base.join("ours/vendor") => [true, false, true]; "a_repository_in_it_nobody_knows")]
    #[test_case(|all: &Fixture| all.base.join("ours/inner") => [false, true, true]; "anothers_project_in_it")]
    #[test_case(|all: &Fixture| all.base.join("theirs") => [false, true, true]; "anothers_project")]
    #[test_case(|all: &Fixture| all.base.join("linked/theirs") => [false, true, true]; "a_linked_checkout_of_it")]
    #[test_case(|all: &Fixture| all.base.join("linked/theirs/vendor") => [false, true, true]; "a_repository_in_that_nobody_knows")]
    #[test_case(|all: &Fixture| all.base.join("plain") => [true, true, true]; "a_folder_without_a_project")]
    #[test_case(|all: &Fixture| all.state.path().join(notes_of(&all.base.join("ours"))) => [true, false, false]; "its_notes")]
    #[test_case(|all: &Fixture| all.state.path().join(notes_of(&all.base.join("plain"))) => [false, false, true]; "notes_without_a_project")]
    #[test_case(|all: &Fixture| all.state.path().join(all.work_below_a_marker()) => [false, true, false]; "notes_of_a_folder_below_a_marked_one")]
    #[test_case(|all: &Fixture| all.state.path().join(all.work_before_a_repository()) => [false, true, false]; "notes_from_before_a_repository_was_made_around_it")]
    #[test_case(|all: &Fixture| all.state.path().join(GLOBAL_DIR).join(COLLECTION) => [false, true, false]; "a_collection")]
    #[test_case(|all: &Fixture| all.state.path().join(REMEMBERED_SECRETS_DIR) => [false, false, true]; "generals_secrets")]
    #[test_case(|all: &Fixture| all.state.path().join(REMEMBERED_SECRETS_DIR).join(all.client.to_string()) => [false, true, false]; "a_spaces_secrets")]
    #[test_case(|all: &Fixture| all.state.path().to_path_buf() => [false, false, false]; "the_state_directory")]
    #[test_case(|_: &Fixture| data_dir_path().unwrap().join("msb") => [false, false, false]; "the_data_directory")]
    #[test_case(|_: &Fixture| cache_dir_path().unwrap() => [false, false, false]; "the_cache_directory")]
    #[test_case(|_: &Fixture| data_dir_path().unwrap().join(WORKTREES_DIR) => [true, true, true]; "the_worktrees_in_the_data_directory")]
    #[test_case(|all: &Fixture| StateDir::ephemeral_beside(&all.state).unwrap().0.path().to_path_buf() => [false, false, false]; "what_an_ephemeral_run_keeps")]
    #[test_case(|_: &Fixture| logs_dir_path().unwrap() => [false, false, true]; "the_logs")]
    #[test_case(|all: &Fixture| all.config.clone() => [false, false, true]; "the_configuration")]
    #[test_case(|all: &Fixture| all.scratch.join(all.caudra.to_string()) => [true, false, false]; "its_scratch")]
    #[test_case(|all: &Fixture| all.scratch.join("api-quiet-river") => [false, false, true]; "generals_scratch")]
    #[test_case(|all: &Fixture| all.scratch.join(PREVIEWS_DIRECTORY) => [false, false, false]; "the_pages_the_terminal_opens")]
    #[test_case(|all: &Fixture| all.scratch.join(PREVIEWS_DIRECTORY.to_uppercase()) => [false, false, false]; "what_may_be_the_same_folder")]
    fn a_path_opens_to_the_spaces_that_see_its_holder(path: fn(&Fixture) -> PathBuf) -> [bool; 3] {
        let fixture = Fixture::new();
        let path = path(&fixture).join(NOTE);
        [fixture.caudra, fixture.client, GENERAL]
            .map(|space| read(&fixture.walls(space), &path).is_ok())
    }

    #[cfg(target_os = "linux")]
    #[test_case("self/environ" => [false, false]; "its_environment")]
    #[test_case("thread-self/cmdline" => [false, false]; "its_arguments")]
    #[test_case("1/status" => [false, false]; "what_else_is_told_of_it")]
    #[test_case("1" => [false, false]; "its_folder")]
    #[test_case("self/cwd" => [false, false]; "the_folder_it_runs_in")]
    #[test_case("thread-self/cwd" => [false, false]; "that_folder_through_its_thread")]
    #[test_case("net/../cwd" => [false, false]; "that_folder_through_its_network")]
    #[test_case("/dev/fd/../cwd" => [false, false]; "that_folder_through_its_files")]
    #[test_case("cpuinfo" => [true, true]; "nothing_of_a_process")]
    fn no_space_opens_what_a_process_was_given(file: &str) -> [bool; 2] {
        let fixture = Fixture::new();
        let file = Path::new(PROCESSES).join(file);
        [fixture.caudra, GENERAL].map(|space| read(&fixture.walls(space), &file).is_ok())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn no_space_follows_a_link_into_a_process() {
        let fixture = Fixture::new();
        let link = fixture.base.join("ours/link");
        symlink("/proc/self/cwd/../cwd", &link).unwrap();
        let read = read(&fixture.walls(fixture.caudra), &link.join(NOTE));
        assert!(matches!(read, Err(WallError::Closed(place)) if place == Path::new(OWN_PROCESS)));
    }

    #[cfg(target_os = "linux")]
    #[test_case(PROCESSES => [false, false]; "every_process")]
    #[test_case("/proc/sys/kernel" => [true, true]; "a_folder_beside_them")]
    fn no_space_searches_the_processes(folder: &str) -> [bool; 2] {
        let fixture = Fixture::new();
        [fixture.caudra, GENERAL]
            .map(|space| search(&fixture.walls(space), Path::new(folder)).is_ok())
    }

    fn a_git_file(peek: &Path, theirs: &Path) {
        let lead = format!("gitdir: {}", theirs.join(GIT_MARKER).display());
        fs::write(peek.join(GIT_MARKER), lead).unwrap();
    }

    #[cfg(unix)]
    fn a_linked_git_directory(peek: &Path, theirs: &Path) {
        symlink(theirs.join(GIT_MARKER), peek.join(GIT_MARKER)).unwrap();
    }

    fn a_shared_git_directory(peek: &Path, theirs: &Path) {
        git(peek, &["init", "-q"]);
        let lead = theirs.join(GIT_MARKER);
        fs::write(peek.join(".git/commondir"), lead.to_str().unwrap()).unwrap();
    }

    fn borrowed_objects(peek: &Path, theirs: &Path) {
        borrow(peek, theirs.join(".git/objects").to_str().unwrap());
        take_the_commit(peek, theirs);
    }

    fn objects_borrowed_twice(peek: &Path, theirs: &Path) {
        let between = peek.join("between");
        fs::create_dir(&between).unwrap();
        borrow(&between, "../../../../theirs/.git/objects");
        borrow(peek, "../../between/.git/objects");
        take_the_commit(peek, theirs);
    }

    fn borrow(repository: &Path, objects: &str) {
        git(repository, &["init", "-q"]);
        fs::write(repository.join(".git/objects/info/alternates"), objects).unwrap();
    }

    fn take_the_commit(peek: &Path, theirs: &Path) {
        let commit = git(theirs, &["rev-parse", "HEAD"]);
        git(peek, &["update-ref", "HEAD", commit.trim()]);
    }

    fn a_checkout_elsewhere(peek: &Path, theirs: &Path) {
        track_an_empty_note(peek);
        git(peek, &["config", "core.worktree", theirs.to_str().unwrap()]);
    }

    fn one_checkout_elsewhere(peek: &Path, theirs: &Path) {
        track_an_empty_note(peek);
        git(peek, &["config", "extensions.worktreeConfig", "true"]);
        let elsewhere = ["core.worktree", theirs.to_str().unwrap()];
        git(peek, &[&["config", "--worktree"], &elsewhere[..]].concat());
    }

    fn track_an_empty_note(repository: &Path) {
        git(repository, &["init", "-q"]);
        fs::write(repository.join(NOTE), "").unwrap();
        git(repository, &["add", NOTE]);
    }

    /// Whatever leads git from a folder open to all into the repository of
    /// Client, only Client's agents may run git there.
    #[test_case(a_git_file, SHOW; "a_git_file")]
    #[cfg_attr(unix, test_case(a_linked_git_directory, SHOW; "a_linked_git_directory"))]
    #[test_case(a_shared_git_directory, SHOW; "a_shared_git_directory")]
    #[test_case(borrowed_objects, SHOW; "borrowed_objects")]
    #[test_case(objects_borrowed_twice, SHOW; "objects_borrowed_twice")]
    #[test_case(a_checkout_elsewhere, DIFF; "a_checkout_elsewhere")]
    #[test_case(one_checkout_elsewhere, DIFF; "one_checkout_elsewhere")]
    fn git_does_not_read_a_repository_of_another_space(lead: fn(&Path, &Path), words: &[&str]) {
        let fixture = Fixture::new();
        let [peek, theirs] = ["plain", "theirs"].map(|folder| fixture.base.join(folder));
        commit_a_secret(&theirs);
        lead(&peek, &theirs);

        assert!(git(&peek, words).contains(SECRET));
        assert_eq!(
            [fixture.caudra, fixture.client].map(|space| fixture.git_may_run_in(&peek, space)),
            [false, true]
        );
    }

    fn itself(repository: &Path) -> PathBuf {
        repository.to_path_buf()
    }

    fn a_folder_in_it(repository: &Path) -> PathBuf {
        let folder = repository.join("src");
        fs::create_dir(&folder).unwrap();
        folder
    }

    fn a_linked_checkout(repository: &Path) -> PathBuf {
        git(
            repository,
            &["worktree", "add", "-q", "--detach", "../linked"],
        );
        repository.with_file_name("linked")
    }

    fn a_submodule(repository: &Path) -> PathBuf {
        let outer = repository.with_file_name("outer");
        fs::create_dir(&outer).unwrap();
        git(&outer, &["init", "-q"]);
        let allowed = ["-c", "protocol.file.allow=always"];
        let add = [
            "submodule",
            "--quiet",
            "add",
            repository.to_str().unwrap(),
            "inside",
        ];
        git(&outer, &[allowed.as_slice(), &add].concat());
        outer.join("inside")
    }

    #[test_case(itself; "a_checkout")]
    #[test_case(a_folder_in_it; "a_folder_in_it")]
    #[test_case(a_linked_checkout; "a_linked_checkout")]
    #[test_case(a_submodule; "a_submodule")]
    fn git_reads_a_repository_of_its_own_space(folder: fn(&Path) -> PathBuf) {
        let fixture = Fixture::new();
        let repository = fixture.base.join("ours/vendor");
        commit_a_secret(&repository);
        let folder = folder(&repository);

        assert!(git(&folder, SHOW).contains(SECRET));
        assert_eq!(
            [fixture.caudra, fixture.client].map(|space| fixture.git_may_run_in(&folder, space)),
            [true, false]
        );
    }

    fn a_file_for(folder: &Path) {
        fs::remove_dir_all(folder).unwrap();
        fs::write(folder, "").unwrap();
    }

    #[cfg(unix)]
    fn a_locked_folder_for(folder: &Path) {
        fs::remove_dir_all(folder).unwrap();
        fs::create_dir(folder).unwrap();
        fs::set_permissions(folder, Permissions::from_mode(LOCKED)).unwrap();
    }

    #[test_case(|inner| fs::remove_file(inner.join("HEAD")).unwrap(); "without_its_head")]
    #[test_case(|inner| a_file_for(&inner.join("objects")); "with_a_file_for_its_objects")]
    #[cfg_attr(unix, test_case(|inner| a_locked_folder_for(&inner.join("objects")); "with_locked_objects"))]
    #[cfg_attr(unix, test_case(|inner| a_locked_folder_for(&inner.join("refs")); "with_locked_refs"))]
    fn git_does_not_pass_over_a_broken_repository_into_one_of_another_space(damage: fn(&Path)) {
        #[cfg(unix)]
        if geteuid().is_root() {
            eprintln!("skipped: running as root, which enters any folder");
            return;
        }
        let fixture = Fixture::new();
        let [ours, inner] = ["ours", "ours/inner"].map(|folder| fixture.base.join(folder));
        commit_a_secret(&ours);
        assert!(fixture.git_may_run_in(&inner, fixture.client));
        damage(&inner.join(GIT_MARKER));

        assert!(git(&inner, SHOW).contains(SECRET));
        assert!(!fixture.git_may_run_in(&inner, fixture.client));
    }

    #[cfg(unix)]
    #[test_case(itself, "index"; "its_index")]
    #[test_case(itself, "info"; "what_it_is_told")]
    #[test_case(itself, "info/exclude"; "what_it_ignores")]
    #[test_case(itself, "logs"; "its_logs")]
    #[test_case(itself, "logs/HEAD"; "the_log_of_its_head")]
    #[test_case(itself, "objects/pack"; "its_packs")]
    #[test_case(itself, "packed-refs"; "its_packed_refs")]
    #[test_case(itself, "refs"; "its_refs")]
    #[test_case(itself, "shallow"; "where_its_history_starts")]
    #[test_case(itself, "branches"; "its_remotes")]
    #[test_case(itself, "remotes/origin"; "one_of_its_remotes")]
    #[test_case(a_linked_checkout, "packed-refs"; "what_a_linked_checkout_shares")]
    #[test_case(a_linked_checkout, "branches/origin"; "a_remote_that_a_linked_checkout_shares")]
    #[test_case(a_linked_checkout, "worktrees/linked/index"; "what_a_linked_checkout_has_alone")]
    fn git_does_not_follow_a_link_into_a_repository_of_another_space(
        checkout: fn(&Path) -> PathBuf,
        entry: &str,
    ) {
        let fixture = Fixture::new();
        let [peek, theirs] = ["plain/peek", "theirs"].map(|folder| fixture.base.join(folder));
        fs::create_dir(&peek).unwrap();
        git(&peek, &["init", "-q"]);
        commit(&peek);
        let checkout = checkout(&peek);
        let [link, target] =
            [&peek, &theirs].map(|repository| repository.join(GIT_MARKER).join(entry));
        if link.exists() {
            fs::rename(&link, link.with_extension("lost")).unwrap();
        }
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(target, link).unwrap();

        assert_eq!(
            [fixture.caudra, fixture.client].map(|space| fixture.git_may_run_in(&checkout, space)),
            [false, true]
        );
    }

    #[test_case("plain" => true; "a_folder_outside_every_repository")]
    #[test_case("plain/missing" => true; "a_missing_folder")]
    #[test_case("ours/vendor/.git" => false; "a_git_directory")]
    #[test_case("ours/vendor/.git/refs" => false; "a_folder_in_a_git_directory")]
    fn git_runs_only_where_it_surely_finds_a_checkout_or_nothing(folder: &str) -> bool {
        let fixture = Fixture::new();
        fixture.git_may_run_in(&fixture.base.join(folder), fixture.caudra)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn git_does_not_run_where_a_process_tells_its_repository() {
        let fixture = Fixture::new();
        let [peek, ours] = ["plain", "ours"].map(|folder| fixture.base.join(folder));
        let lead = format!(
            "gitdir: {OWN_PROCESS}/root{}",
            ours.join(GIT_MARKER).display()
        );
        fs::write(peek.join(GIT_MARKER), lead).unwrap();
        assert!(!fixture.git_may_run_in(&peek, fixture.caudra));
    }

    #[test_case(None => true; "a_bare_repository")]
    #[test_case(Some("HEAD") => false; "one_without_its_head")]
    #[test_case(Some("objects") => false; "one_without_its_objects")]
    #[test_case(Some("refs") => false; "one_without_its_refs")]
    fn git_does_not_run_where_it_finds_a_repository_without_a_checkout(lost: Option<&str>) -> bool {
        let fixture = Fixture::new();
        let folder = fixture.base.join("plain");
        git(&folder, &["init", "-q", "--bare"]);
        if let Some(part) = lost {
            fs::rename(folder.join(part), folder.join("lost")).unwrap();
        }

        let finds = Command::new("git")
            .arg("-C")
            .arg(&folder)
            .args(["rev-parse", "--git-dir"])
            .output()
            .unwrap()
            .status
            .success();
        assert_eq!(fixture.git_may_run_in(&folder, fixture.caudra), !finds);
        finds
    }

    #[test]
    fn git_does_not_run_where_a_folder_poses_as_a_linked_checkout() {
        let fixture = Fixture::new();
        let [peek, theirs] = ["plain", "theirs"].map(|folder| fixture.base.join(folder));
        commit_a_secret(&theirs);
        fs::write(peek.join("HEAD"), git(&theirs, &["rev-parse", "HEAD"])).unwrap();
        let shared = theirs.join(GIT_MARKER);
        fs::write(peek.join("commondir"), shared.to_str().unwrap()).unwrap();

        assert!(git(&peek, SHOW).contains(SECRET));
        assert!(!fixture.git_may_run_in(&peek, fixture.caudra));
    }

    /// What `[Caudra, Client, a third space]` may open of a folder `inside` one
    /// of theirs that Caudra matched with a project of the third by itself. They
    /// also change it where a limit keeps changes in their projects.
    #[test_case("ours/new" => [true, false, true]; "a_folder_the_user_bound")]
    #[test_case("ours/inner/new" => [false, true, true]; "one_inside_that")]
    #[test_case("plain/new" => [false, false, true]; "a_folder_of_nobody")]
    fn a_folder_nobody_confirmed_opens_to_those_who_hold_the_one_around_it(
        inside: &str,
    ) -> [bool; 3] {
        let fixture = Fixture::new();
        let third = space(&fixture.state, "Third");
        let database = SessionDatabase::open_state(&fixture.state).unwrap();
        let project = database
            .project_registry()
            .create("third", ProjectKind::Folder, LOCAL_NODE, false)
            .unwrap()
            .id;
        database
            .spaces()
            .set_home(ItemKind::Project, &project.to_string(), third, ACTOR)
            .unwrap();
        let folder = fixture.base.join(inside);
        fs::create_dir(&folder).unwrap();
        git(&folder, &["init", "-q"]);
        projects::bind(&fixture.state, &folder, project, DecidedBy::Auto).unwrap();
        [fixture.caudra, fixture.client, third].map(|space| {
            let [free, limited] = [fixture.walls(space), fixture.in_projects("ours", space)]
                .map(|walls| write(&walls, &folder.join(NOTE)).is_ok());
            assert_eq!(limited, free);
            free
        })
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

    /// What `[Caudra, Client, General]` may write while Caudra may use what is
    /// in `theirs`, and the plain folder of Client is absent.
    #[test_case("ours/.git/config" => [false, false, false]; "a_repository_that_holds_a_folder_of_another")]
    #[test_case("theirs/.git/config" => [false, true, false]; "a_repository_open_to_all")]
    #[test_case("theirs/src/.git" => [false, true, false]; "a_link_to_a_repository_in_it")]
    #[test_case("theirs/.caudra/project.toml" => [false, true, false]; "its_marker")]
    #[test_case("theirs/.caudra/caudra.toml" => [true, true, true]; "its_configuration")]
    #[test_case("work/.git" => [false, true, false]; "a_link_to_a_repository_above_one")]
    #[test_case("work/.git/HEAD" => [false, true, false]; "a_repository_above_one")]
    #[test_case("work/client/.GIT/config" => [false, true, false]; "a_repository_in_other_letters")]
    #[test_case("work/.caudra/project.toml" => [false, true, false]; "a_marker_above_one")]
    #[test_case("work/.gitignore" => [true, true, true]; "what_git_ignores")]
    #[test_case("work/notes/.git/HEAD" => [true, true, true]; "a_repository_beside_one")]
    fn only_the_space_of_a_folder_makes_it_a_repository_or_a_project(file: &str) -> [bool; 3] {
        let fixture = Fixture::new();
        fixture.share_theirs(Some(Access::Use));
        fs::remove_dir_all(fixture.base.join("work/client/api")).unwrap();
        let file = fixture.base.join(file);
        read(&fixture.walls(GENERAL), &file).unwrap();
        [fixture.caudra, fixture.client, GENERAL]
            .map(|space| write(&fixture.walls(space), &file).is_ok())
    }

    /// An agent of `space` for which only commands that read may run.
    fn only_reading(space: &SpaceContext) -> SpaceContext {
        let limits = Limits {
            read_only_commands: true,
            ..Limits::default()
        };
        space.with_limits(ACTOR, limits).unwrap()
    }

    /// Why an agent may not change `file` where only commands that read may
    /// run. It may read it there, and change it without the limit.
    fn kept([limited, free]: &[Walls; 2], file: &Path) -> Option<&'static str> {
        read(limited, file).unwrap();
        write(free, file).unwrap();
        match write(limited, file) {
            Ok(()) => None,
            Err(WallError::StartsPrograms(_, reason)) => Some(reason),
            Err(error) => panic!("{error}"),
        }
    }

    /// Repositories in `folder`, which is one itself, whose git directories have
    /// other names, as people name them to put checkouts beside each other.
    fn repositories_under_other_names(folder: &Path) {
        git(folder, &["init", "-q"]);
        commit(folder);
        git(
            folder,
            &["init", "-q", "--separate-git-dir", "store", "apart"],
        );
        for (git_dir, checkout, lead) in [
            ("around/.bare", "around", "gitdir: ./.bare"),
            ("itself", "itself", "gitdir: ."),
        ] {
            git(folder, &["init", "-q", "--bare", git_dir]);
            fs::write(folder.join(checkout).join(GIT_MARKER), lead).unwrap();
        }
        git(folder, &["clone", "-q", "--bare", ".", "release.git"]);
        let inside = ["worktree", "add", "-q", "--detach", "checkout"];
        git(&folder.join("release.git"), &inside);
    }

    #[test_case(".git/config" => Some(KEEPS_GIT); "in_a_repository")]
    #[test_case("new/.git" => Some(KEEPS_GIT); "that_makes_a_repository")]
    #[test_case("new/.GIT/config" => Some(KEEPS_GIT); "in_other_letters")]
    #[cfg_attr(unix, test_case("linked/config" => Some(KEEPS_GIT); "behind_a_link"))]
    #[test_case("store/config" => Some(KEEPS_GIT_DIRECTORIES); "in_a_git_directory_beside_its_checkout")]
    #[test_case("around/.bare/hooks/post-index-change" => Some(KEEPS_GIT_DIRECTORIES); "in_one_inside_its_checkout")]
    #[test_case("itself/config" => Some(KEEPS_GIT_DIRECTORIES); "in_one_that_is_its_checkout")]
    #[test_case("release.git/worktrees/checkout/config.worktree" => Some(KEEPS_GIT_DIRECTORIES); "in_what_a_linked_checkout_has_alone")]
    #[test_case("release.git/checkout/new.md" => None; "in_a_checkout_inside_its_git_directory")]
    #[test_case("around/new.md" => None; "beside_a_git_directory")]
    #[test_case(".gitattributes" => None; "beside_a_repository")]
    #[test_case("names/new.md" => None; "beside_a_file_named_head")]
    fn no_tool_changes_what_git_runs_where_commands_only_read(file: &str) -> Option<&'static str> {
        let fixture = Fixture::new();
        let plain = fixture.base.join("plain");
        repositories_under_other_names(&plain);
        fs::create_dir(plain.join("names")).unwrap();
        fs::write(plain.join("names").join("HEAD"), "").unwrap();
        #[cfg(unix)]
        symlink(plain.join(GIT_MARKER), plain.join("linked")).unwrap();
        kept(&fixture.limited_and_free(), &plain.join(file))
    }

    /// The user has the shells of agents look for programs in `tools`, which is
    /// a link to `bin`.
    #[cfg(unix)]
    #[test_case(|all| all.base.join("work/bin/grep") => Some(KEEPS_COMMANDS); "that_a_shell_of_an_agent_finds")]
    #[test_case(|all| all.base.join("work/bin/notes/grep.md") => None; "in_a_folder_beside_it")]
    #[test_case(|all| all.base.join("work/src/main.rs") => None; "of_a_project_beside_that_folder")]
    #[test_case(|_| env::split_paths(&env::var_os(PATH_VARIABLE).unwrap()).next().unwrap().join("grep") => Some(KEEPS_COMMANDS); "that_caudra_finds")]
    #[test_case(|all| all.config.join("mcp.toml") => Some(KEEPS_SETTINGS); "with_settings_of_caudra")]
    #[test_case(|all| all.config.join("later.toml") => Some(KEEPS_SETTINGS); "beside_those")]
    #[test_case(|_| home().unwrap().join(".gitconfig") => Some(KEEPS_GIT_SETTINGS); "with_settings_of_git")]
    #[test_case(|all| all.config.with_file_name("git").join("attributes") => Some(KEEPS_GIT_SETTINGS); "with_more_of_those")]
    fn no_tool_changes_a_program_or_its_name_where_commands_only_read(
        file: fn(&Fixture) -> PathBuf,
    ) -> Option<&'static str> {
        let fixture = Fixture::new();
        let work = fixture.base.join("work");
        fs::create_dir(work.join("bin")).unwrap();
        symlink("bin", work.join("tools")).unwrap();
        let mut shell_env = ShellEnvConfig::default();
        let tools = work.join("tools").to_str().unwrap().to_owned();
        shell_env.set.insert(PATH_VARIABLE.to_owned(), tools);
        apps::configure(
            AppsConfig::default(),
            shell_env,
            None,
            DecisionsConfig::default(),
            ModelAccess::default(),
            ToolLists::default(),
        );
        kept(&fixture.limited_and_free(), &file(&fixture))
    }

    #[test_case("read_only_commands = true", |refusal| matches!(refusal, Refusal::NotReadOnly { .. }); "where_commands_only_read")]
    #[test_case("tools = { except = [\"shell\"] }", |refusal| matches!(refusal, Refusal::Blocked(_)); "where_none_run")]
    fn a_refused_change_in_a_repository_is_noted_as_one_of_its_space(
        limits: &str,
        expected: fn(&Refusal) -> bool,
    ) {
        let fixture = Fixture::new();
        let theirs = fixture.base.join("theirs");
        let space = SpaceContext::enter(&fixture.state, None, fixture.client).unwrap();
        let space = space
            .with_limits(ACTOR, toml::from_str(limits).unwrap())
            .unwrap();
        let manager = mgr_with(PermissionsConfig::default(), theirs.clone());
        manager.enter(&space);
        let config = resource(File, &theirs.join(".git/config"), Write);
        let refused = manager.check_walls(&[config]).unwrap_err().to_string();
        assert!(
            space.refusal_in(&refused).is_some_and(|it| expected(&it)),
            "{refused}"
        );
    }

    /// How a change ends for an agent with that limit.
    #[derive(Debug, PartialEq)]
    enum Change {
        Made,
        Outside,
        /// The agent may not make it without the limit either.
        Closed,
    }

    fn change(walls: &Walls, file: &Path) -> Change {
        match write(walls, file) {
            Ok(()) => Made,
            Err(WallError::OutsideProjects { .. }) => Outside,
            Err(_) => Closed,
        }
    }

    /// How a change ends for `[Caudra, Client, General]`. What they may read
    /// stays the same.
    #[test_case(|all| all.base.join("ours") => [Made, Closed, Outside]; "its_project")]
    #[test_case(|all| all.base.join("ours/new/folder") => [Made, Closed, Outside]; "a_folder_to_be_made_in_it")]
    #[test_case(|all| all.base.join("ours/vendor") => [Made, Closed, Outside]; "a_repository_in_it_nobody_knows")]
    #[test_case(Fixture::worktree_of_ours => [Made, Closed, Outside]; "a_worktree_of_it_that_caudra_made")]
    #[test_case(|all| all.base.join("ours/inner") => [Closed, Made, Outside]; "anothers_project_in_it")]
    #[test_case(|all| all.base.join("linked/theirs") => [Closed, Made, Outside]; "a_linked_checkout_of_anothers")]
    #[test_case(|all| all.base.join("work/client/api") => [Closed, Made, Outside]; "a_project_without_a_repository")]
    #[test_case(|all| { all.share_theirs(Some(Access::Use)); all.base.join("linked/theirs") } => [Made, Made, Outside]; "a_project_shared_for_use")]
    #[test_case(|all| { all.share_theirs(Some(Access::Read)); all.base.join("linked/theirs") } => [Closed, Made, Outside]; "a_project_shared_for_reading")]
    #[test_case(|all| { all.share_project(GENERAL, Some(Access::Use)); all.base.join("theirs") } => [Closed, Made, Made]; "a_project_shared_with_general")]
    #[test_case(|all| { all.share_project(GENERAL, Some(Access::Read)); all.base.join("theirs") } => [Closed, Made, Outside]; "a_project_general_only_reads")]
    #[test_case(Fixture::theirs_in_ours => [Made, Made, Made]; "a_checkout_of_it_in_a_project_general_may_use")]
    #[test_case(|all| all.base.join("plain") => [Outside, Outside, Outside]; "a_folder_without_a_project")]
    #[test_case(|all| { git(&all.base.join("work"), &["init", "-q"]); all.base.join("work") } => [Outside, Outside, Outside]; "a_repository_without_a_project")]
    #[test_case(|_| home().unwrap() => [Outside, Outside, Outside]; "the_home_folder")]
    #[test_case(|_| "/tmp".into() => [Outside, Outside, Outside]; "the_folder_for_temporary_files")]
    #[test_case(|_| data_dir_path().unwrap().join(WORKTREES_DIR) => [Outside, Outside, Outside]; "a_worktree_of_nothing")]
    #[test_case(|all| all.config.clone() => [Closed, Closed, Outside]; "the_configuration")]
    #[test_case(Fixture::configuration_in_theirs => [Closed, Closed, Outside]; "the_configuration_in_a_project")]
    #[test_case(|_| logs_dir_path().unwrap() => [Closed, Closed, Outside]; "the_logs")]
    #[test_case(|_| LibraryRoots::discover().skill_dirs().remove(0) => [Closed, Closed, Outside]; "the_global_skills")]
    #[test_case(|all| all.state.path().to_path_buf() => [Closed, Closed, Closed]; "the_state_directory")]
    #[test_case(|all| all.state.path().join(REMEMBERED_SECRETS_DIR) => [Closed, Closed, Outside]; "generals_secrets")]
    #[test_case(|all| all.state.path().join(REMEMBERED_SECRETS_DIR).join(all.client.to_string()) => [Closed, Outside, Closed]; "a_spaces_secrets")]
    #[test_case(|all| all.scratch.join(all.caudra.to_string()) => [Made, Closed, Closed]; "its_scratch")]
    #[test_case(|all| all.scratch.join("api-quiet-river") => [Closed, Closed, Made]; "generals_scratch")]
    #[test_case(|all| all.scratch.join(PREVIEWS_DIRECTORY) => [Closed, Closed, Closed]; "the_pages_the_terminal_opens")]
    #[test_case(|all| all.state.path().join(notes_of(&all.base.join("ours"))) => [Made, Closed, Closed]; "its_notes")]
    #[test_case(|all| project_document_dirs(&all.state, &all.base.join("ours"))[0].clone() => [Made, Closed, Closed]; "its_plans")]
    #[test_case(|all| project_graphs_dir(&all.state, &all.base.join("ours")).unwrap() => [Made, Closed, Closed]; "its_private_graphs")]
    #[test_case(|all| all.state.path().join(notes_of(&all.base.join("plain"))) => [Closed, Closed, Made]; "notes_without_a_project")]
    #[test_case(|all| all.state.path().join(GLOBAL_DIR).join(COLLECTION) => [Closed, Made, Closed]; "a_collection")]
    #[test_case(|all| { all.share(ItemKind::Memory, COLLECTION, all.caudra, Some(Access::Use)); all.state.path().join(GLOBAL_DIR).join(COLLECTION) } => [Made, Made, Closed]; "a_collection_shared_for_use")]
    #[test_case(|all| { all.share(ItemKind::Memory, COLLECTION, all.caudra, Some(Access::Read)); all.state.path().join(GLOBAL_DIR).join(COLLECTION) } => [Closed, Made, Closed]; "a_collection_shared_for_reading")]
    fn a_limit_keeps_changes_in_the_projects_of_a_space(
        path: fn(&Fixture) -> PathBuf,
    ) -> [Change; 3] {
        let fixture = Fixture::new();
        let file = path(&fixture).join(NOTE);
        [fixture.caudra, fixture.client, GENERAL].map(|space| {
            let free = fixture.walls(space);
            let limited = fixture.in_projects("ours", space);
            assert_eq!(read(&limited, &file).is_ok(), read(&free, &file).is_ok());
            let change = change(&limited, &file);
            assert_eq!(change == Closed, write(&free, &file).is_err());
            change
        })
    }

    #[test_case(|_, base| base.join("ours") => Made; "its_project")]
    #[test_case(|_, base| base.join("linked") => Made; "a_linked_checkout_of_it")]
    #[test_case(|_, base| base.join("plain") => Outside; "a_folder_without_a_project")]
    #[test_case(|_, _| home().unwrap() => Outside; "the_home_folder")]
    #[test_case(|_, _| config_dir_path().unwrap() => Outside; "the_configuration")]
    #[test_case(|state, _| state.path().join(REMEMBERED_SECRETS_DIR) => Outside; "its_secrets")]
    #[test_case(|state, _| state.path().to_path_buf() => Closed; "the_state_directory")]
    #[test_case(|_, _| scratch_root_path().unwrap().join("api-quiet-river") => Made; "its_scratch")]
    #[test_case(|state, base| state.path().join(notes_of(&base.join("ours"))) => Made; "its_notes")]
    #[test_case(|state, _| state.path().join(GLOBAL_DIR).join(COLLECTION) => Made; "a_collection")]
    fn a_limit_keeps_changes_in_projects_while_general_is_the_only_space(
        path: fn(&StateDir, &Path) -> PathBuf,
    ) -> Change {
        crate::engine::run_in_process();
        let directory = TempDir::new().unwrap();
        let base = directory.path().canonicalize().unwrap();
        let state = StateDir::from_path(base.join("state"));
        let ours = base.join("ours");
        for folder in ["ours", "plain"] {
            fs::create_dir(base.join(folder)).unwrap();
        }
        git(&ours, &["init", "-q"]);
        commit(&ours);
        git(&ours, &["worktree", "add", "-q", "--detach", "../linked"]);
        projects::find(&state, &ours, GENERAL).unwrap().unwrap();
        let general = SpaceContext::enter(&state, None, GENERAL).unwrap();
        let walls = Walls::around(&only_in_projects(&general), &ours);
        change(&walls.unwrap().unwrap(), &path(&state, &base).join(NOTE))
    }

    /// `link` in the folder `from` leads into the folder `to`.
    #[cfg(unix)]
    #[test_case("ours", "plain", "link" => Outside; "out_of_a_project")]
    #[test_case("plain", "ours", "link" => Made; "into_a_project")]
    #[test_case("ours", "plain", "link/.." => Outside; "out_of_a_project_on_disk")]
    #[test_case("plain", "ours", "link/.." => Outside; "out_of_a_project_by_its_text")]
    fn a_change_behind_a_link_is_in_a_project_by_either_reading(
        from: &str,
        to: &str,
        path: &str,
    ) -> Change {
        let fixture = Fixture::new();
        let [from, to] = [from, to].map(|folder| fixture.base.join(folder));
        let target = to.join("folder");
        fs::create_dir(&target).unwrap();
        symlink(target, from.join("link")).unwrap();
        let walls = fixture.in_projects("ours", fixture.caudra);
        change(&walls, &from.join(path).join(NOTE))
    }

    /// The folder that the user can make a project to open `folder` to an agent
    /// of General in `cwd`. The repository in `work` has none, and `apart` is a
    /// linked checkout of it.
    #[test_case("plain", "plain", Some("plain"); "the_one_it_works_in")]
    #[test_case("work/notes", "work", Some("work"); "the_repository_it_works_in")]
    #[test_case("apart", "apart", Some("work"); "the_repository_its_checkout_is_linked_to")]
    #[test_case("plain", "work", None; "not_one_it_does_not_work_in")]
    #[test_case("work", "work/client/api", None; "not_one_around_a_project_of_another_space")]
    #[test_case(home().unwrap(), home().unwrap(), None; "not_the_home_folder")]
    #[test_case(config_dir_path().unwrap().parent().unwrap(), config_dir_path().unwrap(), None; "not_one_around_the_configuration")]
    fn a_change_outside_tells_which_folder_can_become_a_project(
        cwd: impl AsRef<Path>,
        folder: impl AsRef<Path>,
        expected: Option<&str>,
    ) {
        let fixture = Fixture::new();
        let work = fixture.base.join("work");
        git(&work, &["init", "-q"]);
        commit(&work);
        git(&work, &["worktree", "add", "-q", "--detach", "../apart"]);
        let walls = fixture.in_projects(cwd, GENERAL);
        let refused = write(&walls, &fixture.base.join(folder).join(NOTE));
        let Err(WallError::OutsideProjects { unbound, .. }) = refused else {
            panic!("{refused:?}");
        };
        assert_eq!(unbound, expected.map(|folder| fixture.base.join(folder)));
    }

    /// Two repositories with one remote and different histories are not surely
    /// the same project, so Caudra asks the user first.
    #[test]
    fn a_repository_that_only_looks_like_a_project_stays_closed_until_the_user_says_so() {
        let fixture = Fixture::new();
        let work = fixture.base.join("work");
        commit(&fixture.base.join("ours"));
        git(&work, &["init", "-q"]);
        commit_a_secret(&work);
        give_the_remote_of_ours(&fixture);
        let change = || {
            change(
                &fixture.in_projects("work", fixture.caudra),
                &work.join("new.md"),
            )
        };

        assert_eq!(
            projects::find(&fixture.state, &work, fixture.caudra).unwrap(),
            None
        );
        assert_eq!(change(), Outside);
        projects::bind(&fixture.state, &work, fixture.ours, DecidedBy::Operator).unwrap();
        assert_eq!(change(), Made);
    }

    #[test]
    fn a_change_outside_the_projects_is_noted_with_a_way_out() {
        const REFUSED: &str =
            "The task \"test\" lets agents change files only in the projects of their space";
        let fixture = Fixture::new();
        let [ours, plain] = ["ours", "plain"].map(|folder| fixture.base.join(folder));
        let file = plain.join(NOTE);
        let refusal = |cwd: &Path| {
            let space = SpaceContext::enter(&fixture.state, None, fixture.caudra).unwrap();
            let space = only_in_projects(&space);
            let manager = mgr_with(PermissionsConfig::default(), cwd.to_path_buf());
            manager.enter(&space);
            let refused = manager.check_walls(&[resource(File, &file, Write)]);
            let refused = refused.unwrap_err().to_string();
            let by = LevelOwner::Task(ACTOR.to_owned());
            assert_eq!(
                space.refusal_in(&refused),
                Some(Refusal::OutsideProjects { by })
            );
            refused
        };

        let [file, folder] = [&file, &plain].map(|path| path.display());
        assert_eq!(
            [&ours, &plain].map(|cwd| refusal(cwd)),
            [
                format!(
                    "{REFUSED}. {file} is in none of them, so write in a project or in your scratch directory."
                ),
                format!(
                    "{REFUSED}. {file} is in none of them. The user can make {folder} a project on the Projects page."
                ),
            ]
        );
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

    #[cfg(unix)]
    #[test]
    fn a_folder_behind_a_link_has_the_notes_of_the_one_it_leads_to() {
        let fixture = Fixture::new();
        let link = fixture.base.join("link");
        symlink(fixture.base.join("plain"), &link).unwrap();
        let manager = mgr_with(PermissionsConfig::default(), link);
        let [_, notes] = project_document_dirs(&fixture.state, &manager.project_cwd());
        let note = [resource(File, &notes.join(NOTE), Read)];
        let open = |space| {
            manager.enter(&SpaceContext::enter(&fixture.state, None, space).unwrap());
            manager.check_walls(&note).is_ok()
        };

        assert_eq!([fixture.caudra, GENERAL].map(open), [false, true]);
    }

    #[test]
    fn a_folder_below_a_marked_one_keeps_its_notes_with_the_project() {
        const BELOW: &str = "plain/docs";
        let fixture = Fixture::new();
        let folder = fixture.base.join(BELOW);
        fs::create_dir_all(&folder).unwrap();
        projects::write_marker(&fixture.base.join("plain"), fixture.theirs, false).unwrap();
        projects::bind(&fixture.state, &folder, fixture.theirs, DecidedBy::Operator).unwrap();
        let documents = project_document_dirs(&fixture.state, &folder);
        let open = |space| {
            let walls = fixture.walls_in(BELOW, space);
            documents
                .each_ref()
                .map(|directory| write(&walls, &directory.join(NOTE)).is_ok())
        };

        assert_eq!(
            [fixture.client, fixture.caudra, GENERAL].map(open),
            [[true; 2], [false; 2], [false; 2]]
        );
    }

    /// What `[Caudra, General]` may read of the notes of a repository inside
    /// `ours` that has a project in General, once it is gone and a year later.
    #[test]
    fn the_notes_of_a_forgotten_folder_stay_in_general() {
        let fixture = Fixture::new();
        let vendor = fixture.base.join("ours/vendor");
        let note = fixture.state.path().join(notes_of(&vendor)).join(NOTE);
        let mut database = SessionDatabase::open_state(&fixture.state).unwrap();
        let session = StoredSession::new(MODEL, vendor.to_str().unwrap());
        database.save(&session, None).unwrap();
        let project = database
            .project_registry()
            .create("vendor", ProjectKind::Git, LOCAL_NODE, false)
            .unwrap()
            .id;
        projects::bind(&fixture.state, &vendor, project, DecidedBy::Auto).unwrap();
        fs::remove_dir_all(&vendor).unwrap();
        let gone = now_millis();
        let open = |now| {
            projects::sweep(&fixture.state, now).unwrap();
            [fixture.caudra, GENERAL].map(|space| read(&fixture.walls(space), &note).is_ok())
        };

        assert_eq!([gone, gone + YEAR_MS].map(open), [[false, true]; 2]);
    }

    /// What `[Client, General]` may read of the notes of a folder inside a plain
    /// one of Client, once it is gone and a year later. It never had a project.
    #[test]
    fn the_notes_of_a_forgotten_folder_without_a_project_stay_with_the_one_around_it() {
        let fixture = Fixture::new();
        let docs = fixture.base.join("work/client/api/docs");
        fs::create_dir(&docs).unwrap();
        let found = projects::find(&fixture.state, &docs, fixture.client).unwrap();
        let note = fixture.state.path().join(notes_of(&docs)).join(NOTE);
        fs::remove_dir(&docs).unwrap();
        let gone = now_millis();
        let open = |now| {
            projects::sweep(&fixture.state, now).unwrap();
            [fixture.client, GENERAL].map(|space| read(&fixture.walls(space), &note).is_ok())
        };

        assert_eq!(found, None);
        assert_eq!([gone, gone + YEAR_MS].map(open), [[true, false]; 2]);
    }

    fn delete(database: &mut SessionDatabase, session: SessionId) {
        database.delete(session, None).unwrap();
    }

    fn change_directory(database: &mut SessionDatabase, session: SessionId) {
        let (mut session, cursor): (StoredSession, _) = database.load_with_cursor(session).unwrap();
        session.set_cwd("/".to_owned());
        database.save(&session, Some(&cursor)).unwrap();
    }

    /// What `[Client, General]` may read of the notes of a folder below a marked
    /// one of Client, before and after its only session leaves it.
    #[test_case(delete; "deleted")]
    #[test_case(change_directory; "working_elsewhere")]
    fn notes_below_a_marked_folder_stay_in_its_space_without_a_session(
        leave: fn(&mut SessionDatabase, SessionId),
    ) {
        let fixture = Fixture::new();
        let notes = fixture.work_below_a_marker();
        let note = fixture.state.path().join(notes).join(NOTE);
        let mut database = SessionDatabase::open_state(&fixture.state).unwrap();
        let session = database.local_session_locations().unwrap().remove(0);
        database
            .record_usage(&LedgerEntry {
                bucket_start: 0,
                provider: MODEL,
                provider_account: "",
                model: MODEL,
                cwd: &session.cwd,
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
        let open =
            || [fixture.client, GENERAL].map(|space| read(&fixture.walls(space), &note).is_ok());
        let before = open();

        leave(&mut database, session.id);

        assert_eq!([before, open()], [[true, false]; 2]);
    }

    #[test_case(|library| library.skill_dirs(); "skills")]
    #[test_case(|library| library.command_dirs(); "commands")]
    #[test_case(|_| vec![config_dir_path().unwrap().join(TEMPLATES_SUBDIR)]; "document_templates")]
    #[test_case(|_| vec![PackageDirs::standard(&cache_dir_path().unwrap()).cache]; "typst_packages")]
    fn a_space_may_read_what_the_user_set_up_and_only_general_changes_it(
        folders: fn(&LibraryRoots) -> Vec<PathBuf>,
    ) {
        let fixture = Fixture::new();
        let [caudra, general] = [fixture.caudra, GENERAL].map(|space| fixture.walls(space));
        for folder in folders(&LibraryRoots::discover()) {
            let file = folder.join(NOTE);
            read(&caudra, &file).unwrap();
            assert!(matches!(write(&caudra, &file), Err(WallError::ReadOnly(_))));
            write(&general, &file).unwrap();
        }
    }

    #[test]
    fn a_project_that_holds_the_global_skills_changes_them_and_all_read_them() {
        let fixture = Fixture::new();
        let skills = fixture.base.join("ours/skills");
        let file = skills.join(NOTE);
        let offering = |walls| Walls {
            offered: vec![skills.clone()],
            ..walls
        };
        for walls in [
            fixture.walls(fixture.caudra),
            fixture.walls(GENERAL),
            fixture.in_projects("ours", fixture.caudra),
        ] {
            write(&offering(walls), &file).unwrap();
        }
        let client = offering(fixture.walls(fixture.client));
        read(&client, &file).unwrap();
        assert!(matches!(write(&client, &file), Err(WallError::ReadOnly(_))));
        assert!(matches!(
            read(&client, &fixture.base.join("ours").join(NOTE)),
            Err(WallError::Closed(_))
        ));
    }

    /// What `[Caudra, General]` may read.
    #[test_case(CONFIG_FILES[0].name => [false, true]; "a_configuration_file")]
    #[test_case(OTHER_CONFIGURATION[5] => [false, true]; "the_themes")]
    #[test_case("caudra.db" => [false, false]; "the_database")]
    #[test_case(SKILLS_SUBDIR => [true, true]; "a_skill")]
    #[test_case(WORKTREES_DIR => [true, true]; "a_worktree")]
    #[test_case("caudra.log" => [false, true]; "the_log")]
    fn one_directory_for_everything_opens_only_what_is_named(entry: &str) -> [bool; 2] {
        let fixture = Fixture::new();
        let root = fixture.base.join("AppData");
        [fixture.caudra, GENERAL].map(|space| {
            let walls = in_one_directory(fixture.walls(space), &root);
            read(&walls, &root.join(entry)).is_ok()
        })
    }

    /// Whether `[Caudra, General]` may read and write a setting by its own name
    /// and by the one it leads to. Where only commands that read may run, nobody
    /// writes it.
    #[cfg(unix)]
    #[test_case("mcp.toml"; "a_file")]
    #[test_case("providers/own.toml"; "a_file_in_a_folder")]
    fn a_setting_that_is_a_link_is_generals_by_either_name(file: &str) {
        let fixture = Fixture::new();
        let [config, dotfiles] = ["config", "dotfiles"].map(|folder| fixture.base.join(folder));
        fs::create_dir(&config).unwrap();
        fs::create_dir_all(dotfiles.join(file).parent().unwrap()).unwrap();
        fs::write(dotfiles.join(file), "").unwrap();
        let entry = Path::new(file).iter().next().unwrap();
        symlink(dotfiles.join(entry), config.join(entry)).unwrap();
        let open = |space| {
            let walls = in_one_directory(fixture.walls(space), &config);
            write(&walls, &dotfiles.join(NOTE)).unwrap();
            [&config, &dotfiles].map(|folder| {
                [read, write].map(|attempt| attempt(&walls, &folder.join(file)).is_ok())
            })
        };

        assert_eq!(
            [fixture.caudra, GENERAL].map(open),
            [[[false; 2]; 2], [[true; 2]; 2]]
        );
        let walls = fixture
            .limited_and_free()
            .map(|walls| in_one_directory(walls, &config));
        let kept_in = |folder: &Path| kept(&walls, &folder.join(file));
        assert_eq!(
            [&*config, &*dotfiles].map(kept_in),
            [Some(KEEPS_SETTINGS); 2]
        );
        for beside in [&dotfiles, &config.join(WORKTREES_DIR)] {
            assert_eq!(kept(&walls, &beside.join(NOTE)), None);
        }
    }

    #[cfg(unix)]
    #[test_case("ours", "theirs"; "where_the_link_leads")]
    #[test_case("theirs", "ours"; "where_the_text_leads")]
    fn a_path_behind_a_link_must_be_open(from: &str, to: &str) {
        let fixture = Fixture::new();
        let folder = fixture.base.join(to).join("folder");
        fs::create_dir(&folder).unwrap();
        let link = fixture.base.join(from).join("link");
        symlink(folder, &link).unwrap();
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

    #[test_case("ours/vendor", true; "a_folder_in_its_project")]
    #[test_case("ours", false; "its_project_with_another_in_it")]
    #[test_case("plain", true; "a_folder_that_holds_nothing")]
    #[test_case("linked", false; "a_folder_with_a_linked_checkout")]
    #[test_case("", false; "a_folder_above_everything")]
    fn a_search_stays_out_of_what_holds_something_closed(folder: &str, open: bool) {
        let fixture = Fixture::new();
        let caudra = fixture.walls(fixture.caudra);
        let folder = fixture.base.join(folder);
        assert_eq!(search(&caudra, &folder).is_ok(), open);
        let mut listing = resource(Directory, &folder, List);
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
        assert!(policy(&closed, Some(PlanAccess::Read)).is_err());
        let [plans, _] = project_document_dirs(&fixture.state, &fixture.base.join("theirs"));
        assert!(policy(&plans.join(NOTE), None).is_err());
        assert!(policy(&plans.join(NOTE), Some(PlanAccess::Read)).is_ok());

        fixture.share_theirs(Some(Access::Read));
        assert!(policy(&closed, None).unwrap().automatic);
        fixture.share_theirs(None);
        assert!(policy(&closed, None).is_err());
    }

    #[test_case("{}" => true; "without_limits")]
    #[test_case(r#"{"effort":"low"}"# => false; "with_any_limit")]
    fn general_alone_opens_caudras_own_files_until_it_has_limits(limits: &str) -> bool {
        let directory = TempDir::new().unwrap();
        let state = StateDir::from_path(directory.path().join("state"));
        let context = SpaceContext::enter(&state, None, GENERAL)
            .and_then(|context| context.with_limits(ACTOR, serde_json::from_str(limits).unwrap()))
            .unwrap();
        let walls = Walls::around(&context, directory.path()).unwrap();
        walls.is_none_or(|walls| read(&walls, &serve_record_path(&state)).is_ok())
    }
}
