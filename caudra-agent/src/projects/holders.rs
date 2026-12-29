//! Which project a folder of this machine belongs to, as every place judges it
//! that keeps spaces apart. The nearest folder bound to a project holds what is
//! in it. Where Caudra made that binding by itself, the next folder around it
//! that the user bound holds it too. Nothing further out counts.

use std::collections::{BTreeMap, HashMap};
use std::iter;
use std::path::{Path, PathBuf};

use caudra_config::spaces::{SpaceContext, SpaceView};
use caudra_storage::checkout;
use caudra_storage::id::SpaceId;
use caudra_storage::paths::{canonicalize_clean, home};
use caudra_storage::project_identity::ProjectId;
use caudra_storage::project_registry::{DecidedBy, ProjectRegistry, ProjectRegistryError};
use caudra_storage::projects::{local_project_id, state_root};
use caudra_storage::spaces::{Access, GENERAL, ItemKind, SpaceTree, Spaces};

use super::{GIT_MARKER, ProjectsError};

#[derive(Clone)]
pub(crate) struct BoundFolder {
    pub(crate) root: PathBuf,
    pub(crate) project: ProjectId,
    /// Whether the user bound it. Files that an agent can write bring about
    /// every other binding.
    pub(crate) confirmed: bool,
}

impl BoundFolder {
    /// Its root and that of every checkout of the repository there.
    pub(crate) fn places(&self) -> impl Iterator<Item = PathBuf> + use<> {
        let checkouts = checkout::discover(&self.root)
            .map(|checkout| checkout.repository)
            .or_else(|| checkout::bare_repository(&self.root))
            .map_or_else(Vec::new, |repository| checkout::members(&repository));
        iter::once(self.root.clone()).chain(checkouts.into_iter().map(|member| member.root))
    }
}

/// Every folder of this machine that Caudra knows, by its local id.
#[derive(Default)]
pub struct BoundFolders {
    /// Those bound to a project, also while they are absent.
    bound: BTreeMap<String, BoundFolder>,
    /// The roots of the others.
    unbound: HashMap<String, PathBuf>,
    home: Option<PathBuf>,
}

impl BoundFolders {
    /// The folders that `read` finds, and the spaces as they stand after it.
    /// No folders while General is the only space, as everything is General's
    /// then.
    pub fn with_spaces(
        spaces: &Spaces<'_>,
        read: impl FnOnce() -> Result<Self, ProjectRegistryError>,
    ) -> Result<(Self, SpaceTree), ProjectRegistryError> {
        let tree = spaces.tree()?;
        if !tree.is_divided() {
            return Ok((Self::default(), tree));
        }
        let folders = read()?;
        // Read again, or a project that another space makes in between counts as General's.
        Ok((folders, spaces.tree()?))
    }

    /// The folders as they are stored, without deciding anything.
    pub fn read(registry: &ProjectRegistry<'_>) -> Result<Self, ProjectRegistryError> {
        let aliases: HashMap<_, _> = registry.aliases()?.into_iter().collect();
        let mut folders = Self {
            home: home().map(|home| canonicalize_clean(&home)),
            ..Self::default()
        };
        for binding in registry.bindings()? {
            let root = binding.root.into();
            match binding.decision.project {
                Some(project) => {
                    let folder = BoundFolder {
                        root,
                        project: *aliases.get(&project).unwrap_or(&project),
                        confirmed: binding.decision.decided_by == Some(DecidedBy::Operator),
                    };
                    folders.bound.insert(binding.local_id, folder);
                }
                None => {
                    folders.unbound.insert(binding.local_id, root);
                }
            }
        }
        Ok(folders)
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &BoundFolder> {
        self.bound.values()
    }

    /// Takes the folder `local_id` for one that the user bound, as long as it
    /// is bound to `project`.
    pub(crate) fn confirm(&mut self, local_id: &str, project: ProjectId) {
        if let Some(folder) = self.bound.get_mut(local_id) {
            folder.confirmed |= folder.project == project;
        }
    }

    /// Whether the folder `local_id` is among them.
    pub(crate) fn knows(&self, local_id: &str) -> bool {
        self.bound.contains_key(local_id) || self.unbound.contains_key(local_id)
    }

    pub(crate) fn project_of(&self, local_id: &str) -> Option<ProjectId> {
        Some(self.bound.get(local_id)?.project)
    }

    /// The bound folders the canonical `path` is in, the nearest first. One
    /// that holds the user's home does not claim everything in it.
    pub(crate) fn around(&self, path: &Path) -> impl Iterator<Item = BoundFolder> {
        path.ancestors()
            .filter(|root| self.may_claim(root))
            .filter_map(|root| self.at(root))
    }

    /// Whether a project at `root` holds what is in it.
    pub(crate) fn may_claim(&self, root: &Path) -> bool {
        self.home
            .as_ref()
            .is_none_or(|home| !home.starts_with(root))
    }

    /// The nearest folder around the canonical `path` that the user bound.
    pub(crate) fn bound_by_user(&self, path: &Path) -> Option<BoundFolder> {
        self.around(path).find(|folder| folder.confirmed)
    }

    /// The bound folder at `root`. A checkout on disk wins over an older
    /// binding of its place. A linked one is not confirmed: an agent can write
    /// the records that link one to its own repository.
    fn at(&self, root: &Path) -> Option<BoundFolder> {
        let checkout = root
            .join(GIT_MARKER)
            .exists()
            .then(|| local_project_id(root));
        let folder = checkout
            .and_then(|local_id| self.bound.get(&local_id))
            .or_else(|| self.iter().find(|folder| folder.root == root))?;
        Some(BoundFolder {
            root: root.to_path_buf(),
            project: folder.project,
            confirmed: folder.confirmed && folder.root == root,
        })
    }

    /// The project that has what is kept for the folder `local_id`, such as its
    /// notes, its plans and its board. That is the folder's own, else that of
    /// the nearest folder around it that the user bound. What is kept for any
    /// other folder is General's. The canonical `place` is where the folder is,
    /// for one Caudra may not know.
    pub fn keeper(&self, local_id: &str, place: Option<&Path>) -> Option<ProjectId> {
        self.project_of(local_id).or_else(|| {
            let place = place.or_else(|| Some(self.unbound.get(local_id)?.as_path()))?;
            Some(self.bound_by_user(place)?.project)
        })
    }

    /// The project whose space a session at the canonical `cwd` works in, which is
    /// in the checkout `tree` of the folder `local_id`: that of this folder, unless
    /// the user bound one in `tree` that holds `cwd`, else that of the nearest one
    /// around it that the user bound.
    pub(crate) fn worked_on(&self, local_id: &str, tree: &Path, cwd: &Path) -> Option<ProjectId> {
        match self.bound_by_user(cwd) {
            Some(bound) if bound.root.starts_with(tree) => Some(bound.project),
            around => self.project_of(local_id).or_else(|| Some(around?.project)),
        }
    }

    /// The [`Self::keeper`] of the notes a session at `cwd` keeps under
    /// `local_id`. While that is not the id of `cwd`, the files there say
    /// nothing about these notes: an agent can write them.
    pub fn keeper_at(&self, cwd: &Path, local_id: &str) -> Option<ProjectId> {
        if self.bound.is_empty() {
            return None;
        }
        if local_project_id(cwd) != local_id {
            return self.keeper(local_id, None);
        }
        let cwd = canonicalize_clean(cwd);
        self.keeper(&local_project_id(&cwd), Some(&state_root(&cwd)))
    }
}

/// Those of the folders `around` a path, the nearest first, that hold it.
pub(crate) fn holding(
    mut around: impl Iterator<Item = BoundFolder>,
) -> impl Iterator<Item = BoundFolder> {
    let nearest = around.next();
    let bound_by_user = match &nearest {
        Some(folder) if !folder.confirmed => around.find(|folder| folder.confirmed),
        _ => None,
    };
    nearest.into_iter().chain(bound_by_user)
}

/// What the agents `view` holds for may do with what the project `keeper` has,
/// or General without one.
pub fn kept_access(view: &SpaceView, keeper: Option<ProjectId>) -> Option<Access> {
    match keeper {
        Some(project) => view.access(ItemKind::Project, &project.to_string()),
        None => (view.space() == GENERAL).then_some(Access::Home),
    }
}

/// What the agents `view` holds for may do with what all of `projects` hold:
/// the most that one of these allows, which [`Access`] sorts first.
pub(crate) fn held_access(
    view: &SpaceView,
    projects: impl Iterator<Item = ProjectId>,
) -> Option<Access> {
    projects
        .filter_map(|project| view.access(ItemKind::Project, &project.to_string()))
        .min()
}

/// The [`kept_access`] of the agents of `space` as it stands now. The `keeper`
/// is looked for only once there are other spaces.
pub(crate) fn current_access(
    space: &SpaceContext,
    keeper: impl FnOnce() -> Result<Option<ProjectId>, ProjectsError>,
) -> Result<Option<Access>, ProjectsError> {
    if !space.current()?.tree().is_divided() {
        return Ok(Some(Access::Home));
    }
    let keeper = keeper()?;
    // Read last: a project that another space makes in between counts as General's.
    Ok(kept_access(&*space.current()?, keeper))
}

/// The space whose agents work on what the project `keeper` has.
pub(crate) fn keeper_home(tree: &SpaceTree, keeper: Option<ProjectId>) -> SpaceId {
    keeper.map_or(GENERAL, |project| {
        tree.home(ItemKind::Project, &project.to_string())
    })
}
