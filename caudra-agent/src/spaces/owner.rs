//! What the owner reads and changes of the spaces. The web, the command line
//! and the terminal all change them through [`edit`], which needs no server.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;
use std::path::Path;
use std::sync::Arc;

use caudra_config::limits::{
    Allowance, Blocked, Level, LevelError, LevelOwner, LimitPart, ModelUse, Refusal, allow, block,
};
use caudra_config::spaces::{Price, SpaceView};
use caudra_providers::provider_accounts::check_provider;
use caudra_providers::spending::price;
use caudra_providers::{Model, format_integer};
use caudra_storage::agents::AgentRegistry;
use caudra_storage::auth::now_millis;
use caudra_storage::chains::day_of;
use caudra_storage::computers::ComputerStore;
use caudra_storage::endpoint_usage::UsageClass;
use caudra_storage::id::{ComputerId, SessionId, SpaceId};
use caudra_storage::memory_collections::Collection;
use caudra_storage::messages::MessageLog;
use caudra_storage::paths::canonicalize_clean;
use caudra_storage::project_identity::ProjectId;
use caudra_storage::project_registry::{Binding, DecidedBy, ProjectRegistryError};
use caudra_storage::secrets::list_remembered_secrets;
use caudra_storage::sessions::{PermissionMode, SessionDatabase, SessionError, open_instances};
use caudra_storage::spaces::limits::{BLOCKED, Budget, BudgetPeriod, Limits, READ_ONLY_COMMANDS};
use caudra_storage::spaces::{
    ALL_SPACES, Access, Change, ItemKind, NewSpace, PATH_SEPARATOR, Revision, Space, SpaceError,
    SpaceSpend, SpaceTree, Spaces, can_undo, scoped, split_scoped,
};
use caudra_storage::{StateClass, StateDir, present};
use color_eyre::eyre;
use serde::{Deserialize, Serialize, Serializer};
use thiserror::Error;

use super::{InstalledNames, open, tool_warnings, used_tool};
use crate::memory::visibility::shared_rows;
use crate::permissions::SpaceBlock;
use crate::projects::operator::{SessionsByFolder, by_folder, move_to_space, working_on};
use crate::projects::{BoundFolders, held_access, holding};
use crate::secrets::scope::{
    DroppedSecret, hand_over_leftovers, hand_over_remembered, stays_behind,
};
use crate::tools::SHELL_TOOL_NAME;

/// How many changes [`history`] answers at once.
const HISTORY_PAGE: usize = 50;
const SENTENCE_ENDS: [char; 3] = ['.', '?', '!'];
const CENTS: u64 = 100;
const MICROS_PER_CENT: u64 = 10_000;
const NO_CENTS: &str = ".00";
const SPACE_COMMAND: [&str; 2] = ["caudra", "space"];
const ALLOW_ACTION: &str = "allow";
const BLOCK_ACTION: &str = "block";
/// What a session loses that used the shell, once only commands that read run.
const MORE_THAN_READ: &str = "commands that do more than read";
/// What one outside the projects loses, once agents change files only in them.
const WRITES_IN_FOLDER: &str = "write access to its folder";

#[derive(Debug, Error)]
pub enum OwnerError {
    #[error("this space changed. Review it again before saving")]
    Stale,
    #[error(transparent)]
    Space(#[from] SpaceError),
    #[error(transparent)]
    Limits(#[from] LevelError),
    #[error("there is no {} {item:?}", words(*.kind))]
    Unknown { kind: ItemKind, item: String },
    /// What the spaces hold, or what a change needs besides them, cannot be
    /// read.
    #[error("{0}")]
    Unreadable(String),
}

impl From<SessionError> for OwnerError {
    fn from(error: SessionError) -> Self {
        Self::Space(error.into())
    }
}

impl From<ProjectRegistryError> for OwnerError {
    fn from(error: ProjectRegistryError) -> Self {
        match error {
            ProjectRegistryError::Space(error) => Self::Space(error),
            ProjectRegistryError::NotFound(project) => Self::Unknown {
                kind: ItemKind::Project,
                item: project.to_string(),
            },
            error => unreadable(error),
        }
    }
}

pub(super) fn unreadable(error: impl Display) -> OwnerError {
    OwnerError::Unreadable(error.to_string())
}

/// `text` as a sentence, with an initial capital and a final period.
pub fn sentence(text: &impl Display) -> String {
    let mut sentence = text.to_string();
    if let Some(initial) = sentence.get_mut(..1) {
        initial.make_ascii_uppercase();
    }
    if !sentence.ends_with(SENTENCE_ENDS) {
        sentence.push('.');
    }
    sentence
}

/// `kind` as people write it.
pub fn words(kind: ItemKind) -> String {
    kind.as_str().replace('_', " ")
}

#[derive(Debug, Clone)]
pub enum Edit {
    Create {
        name: String,
        parent: SpaceId,
        limits: Limits,
        default_mode: Option<PermissionMode>,
        /// These move into the new space, as in [`move_to_space`].
        projects: Vec<ProjectId>,
        /// Whether its agents may read the collection every machine starts
        /// with, which holds what Caudra knows about the user.
        preferences: bool,
    },
    Change {
        space: SpaceId,
        change: SpaceChange,
    },
    /// Deletes `space` and hands what it holds to `into`.
    Delete {
        space: SpaceId,
        into: SpaceId,
    },
    /// Gives `space` this `access` to `items`: [`Access::Home`] moves them
    /// there, `None` stops sharing them with it.
    Hold {
        space: SpaceId,
        items: Vec<(ItemKind, String)>,
        access: Option<Access>,
    },
    /// Allows again what the limits of `space` itself block.
    Allow {
        space: SpaceId,
        what: Allowance,
    },
    /// Blocks `item` in the limits of `space`.
    Block {
        space: SpaceId,
        part: LimitPart,
        item: String,
    },
    /// Takes back the change of this number in the history.
    Undo {
        change: u64,
    },
}

/// What to change about a space. `None` keeps a field as it is.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SpaceChange {
    pub name: Option<String>,
    pub parent: Option<SpaceId>,
    pub limits: Option<Limits>,
    /// `Some(None)` leaves the mode to the machine.
    #[serde(deserialize_with = "present")]
    pub default_mode: Option<Option<PermissionMode>>,
    pub paused: Option<bool>,
}

/// What an [`edit`] did, or would do.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Written {
    /// The revision to make the next change from.
    pub revision: u64,
    /// The number of the change in the history, `None` when nothing was
    /// written.
    pub change: Option<u64>,
    /// The space that was created, or the one the edit named.
    pub space: Option<SpaceId>,
    /// The entries that left the limits so that they allow something again.
    pub removed: Vec<String>,
    pub warnings: Vec<String>,
    /// The open sessions of this machine that stop or lose something.
    pub affected: Vec<Affected>,
    /// Whether spaces are in use from this change on.
    #[serde(skip)]
    pub first_use: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Affected {
    pub session: SessionId,
    pub name: String,
    /// The space it works in afterwards.
    pub space: SpaceId,
    pub stops: bool,
    /// What it used, or could reach, and no longer may.
    pub loses: Vec<String>,
}

/// Makes one change of the spaces and answers what it did. The change was made
/// from the tree at the revision `expected` and fails once that is no longer
/// the current one. Without `save` it only says what would happen. `config` is
/// the global configuration file. Blocks on storage, and on git when projects
/// move.
pub fn edit(
    state: &StateDir,
    config: &Path,
    expected: u64,
    edit: Edit,
    actor: &str,
    save: bool,
) -> Result<Written, OwnerError> {
    let database = open(state)?;
    let spaces = database.spaces();
    let editor = Editor::new(state, config, &database, &edit, actor, save)?;
    let done = spaces.atomically(|spaces| {
        let done = editor.run(spaces, expected, edit)?;
        if save {
            Ok(done)
        } else {
            Err(Halt::Preview(done))
        }
    });
    let (mut written, before) = match done {
        Ok(done) | Err(Halt::Preview(done)) => *done,
        Err(Halt::Failed(error)) => return Err(error),
    };
    if let Some((space, into)) = editor.deleted {
        if save {
            let told = hand_over(state, config, &before, space, into);
            written.warnings.extend(told);
            hand_over_leftovers(&database, config);
        } else {
            let told = names_in_both(state, config, &before, space, into)?;
            written.warnings.extend(told);
        }
    }
    Ok(written)
}

/// An edit that is done, and the tree before it.
type Done = Box<(Written, Arc<SpaceTree>)>;

/// Why the transaction of an edit is taken back.
enum Halt {
    Preview(Done),
    Failed(OwnerError),
}

impl From<SpaceError> for Halt {
    fn from(error: SpaceError) -> Self {
        Self::Failed(error.into())
    }
}

impl From<OwnerError> for Halt {
    fn from(error: OwnerError) -> Self {
        Self::Failed(error)
    }
}

/// Moves the saved secrets of the deleted `space` to `into` and says which of
/// them are gone. The files move after the deletion is committed, because they
/// cannot join its transaction. [`hand_over_leftovers`] tries what fails here
/// again.
fn hand_over(
    state: &StateDir,
    config: &Path,
    before: &SpaceTree,
    space: SpaceId,
    into: SpaceId,
) -> Vec<String> {
    match hand_over_remembered(state, config, space, into) {
        Ok(dropped) => dropped
            .iter()
            .map(|secret| dropped_warning(before, secret))
            .collect(),
        Err(error) => vec![format!(
            "Not all saved secrets of {} moved to {}: {error}. Caudra tries again when `caudra serve` starts.",
            before.path(space),
            before.path(into)
        )],
    }
}

/// What [`hand_over`] is going to say about the secrets of `space`.
fn names_in_both(
    state: &StateDir,
    config: &Path,
    before: &SpaceTree,
    space: SpaceId,
    into: SpaceId,
) -> Result<Vec<String>, OwnerError> {
    let mut warnings = Vec::new();
    for name in list_remembered_secrets(state, space).map_err(unreadable)? {
        let key = scoped(space, &name);
        if stays_behind(state, config, &key, into).map_err(unreadable)? {
            let secret = DroppedSecret {
                name,
                space,
                heir: into,
            };
            warnings.push(dropped_warning(before, &secret));
        }
    }
    Ok(warnings)
}

fn dropped_warning(before: &SpaceTree, secret: &DroppedSecret) -> String {
    format!(
        "{} already has its own {}, so the one of {} is deleted.",
        before.path(secret.heir),
        secret.name,
        before.path(secret.space)
    )
}

/// What an edit needs besides the tree, read before its transaction so that
/// nobody waits for it meanwhile.
struct Editor<'a> {
    database: &'a SessionDatabase,
    actor: &'a str,
    save: bool,
    /// Left empty for an edit that changes nobody's access to an item.
    items: Vec<Item>,
    installed: InstalledNames,
    open: BTreeMap<SessionId, Open>,
    /// The space that goes and the one that has its things afterwards.
    deleted: Option<(SpaceId, SpaceId)>,
    /// The change that is taken back.
    undone: Vec<Revision>,
    /// Left empty when no project moves. A preview needs those that are open,
    /// and those of agents, whose name can be taken where a project goes.
    sessions: SessionsByFolder,
}

/// What tells how an edit affects an open session.
struct Open {
    model: String,
    price: Price,
    /// Those that hold its folder.
    projects: Vec<ProjectId>,
}

/// What an open session may do as of one tree.
struct Standing {
    view: SpaceView,
    stopped: bool,
    /// Whether no limit keeps changes out of its folder.
    writes: bool,
}

impl<'a> Editor<'a> {
    fn new(
        state: &StateDir,
        config: &Path,
        database: &'a SessionDatabase,
        edit: &Edit,
        actor: &'a str,
        save: bool,
    ) -> Result<Self, OwnerError> {
        let undone = match edit {
            Edit::Undo { change } => revisions_of(&database.spaces(), *change)?,
            _ => Vec::new(),
        };
        let moves_projects = match edit {
            Edit::Create { projects, .. } => !projects.is_empty(),
            Edit::Hold {
                items,
                access: Some(Access::Home),
                ..
            } => items.iter().any(|(kind, _)| *kind == ItemKind::Project),
            _ => undone.iter().any(|made| project_in(made).is_some()),
        };
        let folders = BoundFolders::read(&database.project_registry())?;
        let mut open = BTreeMap::new();
        for session in open_instances(state) {
            if let Some(model) = database.session_model(session)?
                && let Some(cwd) = database.local_session_cwd(session)?
            {
                let price = Model::from_spec(&model).map_or(Price::Known, |model| price(&model));
                let cwd = canonicalize_clean(Path::new(&cwd));
                let projects = holding(folders.around(&cwd)).map(|folder| folder.project);
                open.insert(
                    session,
                    Open {
                        model,
                        price,
                        projects: projects.collect(),
                    },
                );
            }
        }
        Ok(Self {
            items: match edit {
                Edit::Change { .. } | Edit::Allow { .. } | Edit::Block { .. } => Vec::new(),
                _ => items(state)?,
            },
            installed: InstalledNames::read(database, config).map_err(unreadable)?,
            sessions: match moves_projects {
                true => {
                    let agents = database.spaces().agent_spaces()?;
                    by_folder(database, |session| {
                        save || open.contains_key(&session) || agents.contains_key(&session)
                    })?
                }
                false => SessionsByFolder::new(),
            },
            deleted: match edit {
                Edit::Delete { space, into } => Some((*space, *into)),
                _ => None,
            },
            database,
            actor,
            save,
            open,
            undone,
        })
    }

    fn run(&self, spaces: &Spaces<'_>, expected: u64, edit: Edit) -> Result<Done, OwnerError> {
        if spaces.revision()? != expected {
            return Err(OwnerError::Stale);
        }
        let before = Arc::new(spaces.tree()?);
        let standing = self.standing(spaces, &before)?;
        let (space, removed) = self.apply(spaces, &before, edit)?;
        let after = Arc::new(spaces.tree()?);
        let revision = if self.save {
            after.revision()
        } else {
            expected
        };
        let mut warnings = new_warnings(space, &before, &after);
        warnings.extend(self.left_behind(&before, &after));
        let written = Written {
            revision,
            change: (revision > expected).then_some(expected + 1),
            space,
            removed,
            warnings,
            affected: self.affected(&standing, &self.standing(spaces, &after)?)?,
            first_use: after.is_used() && !before.is_used(),
        };
        Ok(Box::new((written, before)))
    }

    /// Makes `edit` in the tree that is `before` now. Answers the space to name
    /// in [`Written`] and the entries that left its limits.
    fn apply(
        &self,
        spaces: &Spaces<'_>,
        before: &SpaceTree,
        edit: Edit,
    ) -> Result<(Option<SpaceId>, Vec<String>), OwnerError> {
        let mut removed = Vec::new();
        let space = match edit {
            Edit::Create {
                name,
                parent,
                limits,
                default_mode,
                projects,
                preferences,
            } => {
                Level::check(&limits)?;
                let new = NewSpace {
                    name,
                    parent,
                    limits,
                    default_mode,
                };
                let space = spaces.create(new, self.actor)?.id;
                self.move_projects(&projects, space)?;
                if preferences {
                    let known = Collection::fallback();
                    let read = Some(Access::Read);
                    spaces.share(ItemKind::Memory, known.as_str(), space, read, self.actor)?;
                }
                space
            }
            Edit::Change { space, change } => {
                if let Some(limits) = &change.limits {
                    Level::check(limits)?;
                }
                spaces.update(space, None, self.actor, |space| {
                    if let Some(name) = change.name {
                        space.name = name;
                    }
                    if change.parent.is_some() {
                        space.parent = change.parent;
                    }
                    if let Some(limits) = change.limits {
                        space.limits = limits;
                    }
                    if let Some(mode) = change.default_mode {
                        space.default_mode = mode;
                    }
                    if let Some(paused) = change.paused {
                        space.paused = paused;
                    }
                })?;
                space
            }
            Edit::Delete { space, into } => {
                spaces.delete(space, into, self.actor)?;
                space
            }
            Edit::Hold {
                space,
                items,
                access,
            } => {
                let mut projects = Vec::new();
                for (kind, item) in &items {
                    // Only its own machine lists a computer that never left General.
                    let elsewhere =
                        *kind == ItemKind::Computer && item.parse::<ComputerId>().is_ok();
                    if self.known(*kind, item).is_none() && !elsewhere {
                        return Err(OwnerError::Unknown {
                            kind: *kind,
                            item: before.name(item),
                        });
                    }
                    if *kind == ItemKind::Project && access == Some(Access::Home) {
                        projects.push(item.parse().map_err(unreadable)?);
                    }
                }
                self.move_projects(&projects, space)?;
                for (kind, item) in &items {
                    match access {
                        Some(Access::Home) if *kind == ItemKind::Project => {}
                        Some(Access::Home) => spaces.set_home(*kind, item, space, self.actor)?,
                        _ => spaces.share(*kind, item, space, access, self.actor)?,
                    }
                }
                space
            }
            Edit::Allow { space, what } => {
                let held = before.get(space).ok_or(SpaceError::NotFound(space))?;
                let (limits, entries) = allow(&held.limits, &what)?;
                Level::check(&limits)?;
                spaces.update(space, None, self.actor, |space| space.limits = limits)?;
                removed = entries;
                space
            }
            Edit::Block { space, part, item } => {
                let held = before.get(space).ok_or(SpaceError::NotFound(space))?;
                let limits = block(&held.limits, part, &item)?;
                Level::check(&limits)?;
                spaces.update(space, None, self.actor, |space| space.limits = limits)?;
                space
            }
            Edit::Undo { change } => {
                if !self.undone.iter().all(|made| self.remains(made)) {
                    return Err(SpaceError::Changed.into());
                }
                let folders = self.folders_of_undone()?;
                let mut returning = BTreeMap::new();
                for made in &self.undone {
                    if let (Some(project), Some((_, _, [former, _]))) =
                        (project_in(made), made.change.moved())
                    {
                        let sessions = working_on(&[&folders], &self.sessions, project, None);
                        returning.extend(sessions.into_iter().map(|session| (session, former)));
                    }
                }
                spaces.undo(change, &returning, self.actor)?;
                self.bring_later_work(spaces, before, &folders)?;
                return Ok((None, removed));
            }
        };
        Ok((Some(space), removed))
    }

    fn known(&self, kind: ItemKind, item: &str) -> Option<&Item> {
        self.items
            .iter()
            .find(|held| held.kind == kind && held.item == item)
    }

    /// Whether the thing that `made` was about is still here. Another one may
    /// have its name since. A computer may be on a linked machine, and an agent
    /// may have come along with its project.
    fn remains(&self, made: &Revision) -> bool {
        match &made.change {
            Change::Item {
                kind: ItemKind::Computer | ItemKind::Agent,
                ..
            } => true,
            Change::Item { kind, item, .. } => self
                .known(*kind, item)
                .is_some_and(|held| held.made_ms <= made.at_ms),
            _ => true,
        }
    }

    fn move_projects(&self, projects: &[ProjectId], space: SpaceId) -> Result<(), OwnerError> {
        move_to_space(self.database, &self.sessions, projects, space, self.actor)?;
        Ok(())
    }

    /// The folders of this machine. One that counted as confirmed before or
    /// after the change that is taken back does so here, because what is inside
    /// it went along with its project.
    fn folders_of_undone(&self) -> Result<BoundFolders, OwnerError> {
        let mut folders = BoundFolders::read(&self.database.project_registry())?;
        for made in &self.undone {
            if let Change::Folder {
                folder, project, ..
            } = &made.change
            {
                folders.confirm(folder, *project);
            }
        }
        Ok(folders)
    }

    /// After an undo, moves what came to a project in the space it leaves, while
    /// it was there, along with it as in [`Spaces::follow_project`]: the sessions
    /// that started on it, and the memory collections.
    fn bring_later_work(
        &self,
        spaces: &Spaces<'_>,
        before: &SpaceTree,
        folders: &BoundFolders,
    ) -> Result<(), OwnerError> {
        for made in &self.undone {
            let Some(project) = project_in(made) else {
                continue;
            };
            let left = before.home(ItemKind::Project, &project.to_string());
            let mut later = working_on(&[folders], &self.sessions, project, Some(left));
            let started_there = |started| started > made.at_ms;
            later.retain(|session| session.created_ms().is_some_and(started_there));
            spaces.follow_project(project, later, before, self.actor)?;
        }
        Ok(())
    }

    /// What to say of the memory collections that a project showed `before` and
    /// not `after`, because it went to another space without them.
    fn left_behind(&self, before: &SpaceTree, after: &SpaceTree) -> Vec<String> {
        let mut left = BTreeMap::<_, Vec<&str>>::new();
        for project in &self.items {
            let former = before.home(project.kind, &project.item);
            let space = after.home(project.kind, &project.item);
            if project.kind != ItemKind::Project || former == space {
                continue;
            }
            for shown in self.items.iter().filter(|held| held.shows_in(project)) {
                let sees = |tree: &SpaceTree, space| {
                    let access = tree.access(space, shown.kind, &shown.item);
                    access.is_some()
                };
                if sees(before, former) && !sees(after, space) {
                    let projects = left.entry((&shown.item, space)).or_default();
                    projects.push(project.label());
                }
            }
        }
        let warnings = left.into_iter().map(|((collection, space), projects)| {
            format!(
                "The memory collection {collection} stays in {}, so agents in {} no longer see it. Share it with {} if they need it.",
                after.path(after.home(ItemKind::Memory, collection)),
                projects.join(", "),
                after.path(space),
            )
        });
        warnings.collect()
    }

    /// Every open session whose space is decided. One whose limits cannot be
    /// read is left out, so that it holds up no edit.
    fn standing(
        &self,
        spaces: &Spaces<'_>,
        tree: &Arc<SpaceTree>,
    ) -> Result<BTreeMap<SessionId, Standing>, SpaceError> {
        let mut standing = BTreeMap::new();
        for (session, open) in &self.open {
            let Some(space) = spaces.session_space(*session)? else {
                continue;
            };
            let Ok(view) = SpaceView::of(space, Arc::clone(tree)) else {
                continue;
            };
            let provider = open
                .model
                .split_once('/')
                .map_or("", |(provider, _)| provider);
            let stopped = view.check_running().is_err()
                || view.check_budgets(spaces, &open.model, open.price).is_err()
                || check_provider(provider, view.limits()).is_err();
            let access = held_access(&view, open.projects.iter().copied());
            let writes = view.limits().changes_only_in_projects().is_none()
                || matches!(access, Some(Access::Home | Access::Use));
            standing.insert(
                *session,
                Standing {
                    view,
                    stopped,
                    writes,
                },
            );
        }
        Ok(standing)
    }

    fn affected(
        &self,
        before: &BTreeMap<SessionId, Standing>,
        after: &BTreeMap<SessionId, Standing>,
    ) -> Result<Vec<Affected>, OwnerError> {
        let mut affected = Vec::new();
        for (session, now) in after {
            let Some(was) = before.get(session) else {
                continue;
            };
            let stops = now.stopped && !was.stopped;
            let mut loses = self.lost(*session, &was.view, &now.view)?;
            if was.writes && !now.writes {
                loses.push(WRITES_IN_FOLDER.to_owned());
            }
            if stops || !loses.is_empty() {
                let title = self.database.session_title(*session)?;
                affected.push(Affected {
                    session: *session,
                    name: title.unwrap_or_default(),
                    space: now.view.space(),
                    stops,
                    loses,
                });
            }
        }
        Ok(affected)
    }

    /// The tools and models `session` used that were allowed `before` and are
    /// refused `after`, and the items its space no longer reaches.
    fn lost(
        &self,
        session: SessionId,
        before: &SpaceView,
        after: &SpaceView,
    ) -> Result<Vec<String>, OwnerError> {
        let refused = |part, item: &str| {
            before.limits().allows(part, item) && !after.limits().allows(part, item)
        };
        let uses = self.database.used_by_session(session)?;
        let mut lost = BTreeSet::new();
        for (tool, source) in &uses.tools {
            let names = used_tool(tool, source, &self.installed);
            let names = names.iter().filter(|name| refused(LimitPart::Tool, name));
            lost.extend(names.map(|name| format!("the tool {name}")));
        }
        let only_reads = |view: &SpaceView| {
            let limits = view.limits();
            let shell = limits.allows(LimitPart::Tool, SHELL_TOOL_NAME);
            shell.then(|| limits.read_only_commands().is_some())
        };
        if (only_reads(before), only_reads(after)) == (Some(false), Some(true))
            && uses.tools.iter().any(|(tool, _)| tool == SHELL_TOOL_NAME)
        {
            lost.insert(MORE_THAN_READ.to_owned());
        }
        for key in &uses.models {
            let (kind, model) = model_of(key);
            if refused(LimitPart::Model(kind), model) {
                lost.insert(format!("the model {model}"));
            }
        }
        let gone = self.items.iter().filter(|held| {
            before.sees(held.kind, &held.item) && !after.sees(held.kind, &self.key_after(held))
        });
        lost.extend(gone.map(|held| format!("the {} {}", words(held.kind), held.label())));
        Ok(lost.into_iter().collect())
    }

    /// What the tree calls `held` after the edit. Only a deletion renames
    /// things: the topics and secrets of the space take the name of its heir.
    fn key_after<'i>(&self, held: &'i Item) -> Cow<'i, str> {
        match self.deleted {
            Some((space, into)) if held.kind.is_named_per_space() && held.home == space => {
                scoped(into, &held.name).into()
            }
            _ => held.item.as_str().into(),
        }
    }
}

/// The kind and the name of the model whose spend a session files under `key`.
pub(super) fn model_of(key: &str) -> (ModelUse, &str) {
    match UsageClass::of(key) {
        Some((UsageClass::Decisions, model)) => (ModelUse::Decision, model),
        Some((UsageClass::Embeddings, model)) => (ModelUse::Embedding, model),
        Some((UsageClass::Images, model)) => (ModelUse::Image, model),
        None => (ModelUse::Chat, key),
    }
}

/// The warnings about the limits of `space` that did not hold `before`.
fn new_warnings(space: Option<SpaceId>, before: &SpaceTree, after: &SpaceTree) -> Vec<String> {
    let warnings = |tree: &SpaceTree| {
        let space = space.and_then(|space| tree.get(space));
        space.map_or_else(Vec::new, |space| tool_warnings(&space.limits))
    };
    let known = warnings(before);
    let new = warnings(after).into_iter();
    new.filter(|warning| !known.contains(warning))
        .map(|warning| sentence(&warning))
        .collect()
}

/// What the edit `change` did, nothing when there was no such edit.
fn revisions_of(spaces: &Spaces<'_>, change: u64) -> Result<Vec<Revision>, SpaceError> {
    let mut revisions = spaces.history(None, Some(change.saturating_add(1)), 1)?;
    revisions.retain(|made| made.batch == change);
    Ok(revisions)
}

/// The project whose home or shares changed.
fn project_in(made: &Revision) -> Option<ProjectId> {
    match &made.change {
        Change::Item {
            kind: ItemKind::Project,
            item,
            ..
        } => item.parse().ok(),
        _ => None,
    }
}

/// A thing on this machine that a space can hold.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Item {
    pub kind: ItemKind,
    /// What the tree calls it.
    pub item: String,
    /// Empty for a computer that only another machine knows.
    pub name: String,
    /// The folder of a project, the description of a collection or the alias
    /// of an agent, else empty.
    pub detail: String,
    pub home: SpaceId,
    pub shared: Vec<Share>,
    /// When it was made, 0 unless its name can be in use again for another.
    #[serde(skip)]
    made_ms: u64,
    /// The projects a memory collection shows in, `None` when it shows in every
    /// one.
    #[serde(skip)]
    targets: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Share {
    pub space: SpaceId,
    pub access: Access,
}

impl Item {
    /// Its name, or its key when it has none.
    pub fn label(&self) -> &str {
        match self.name.as_str() {
            "" => &self.item,
            name => name,
        }
    }

    /// What `space` may do with it by a row of its own, `None` without one.
    pub fn access(&self, space: SpaceId) -> Option<Access> {
        if self.home == space {
            return Some(Access::Home);
        }
        let share = self.shared.iter().find(|share| share.space == space);
        share.map(|share| share.access)
    }

    /// Whether this is a memory collection that shows in `project`, as long as
    /// the project's space sees both.
    fn shows_in(&self, project: &Self) -> bool {
        let shown = |targets: &Vec<String>| targets.contains(&project.item);
        self.kind == ItemKind::Memory && self.targets.as_ref().is_none_or(shown)
    }
}

/// Everything on this machine that a space can hold, by kind. What the tree
/// has no row for lives in General.
pub fn items(state: &StateDir) -> Result<Vec<Item>, OwnerError> {
    let state = state.for_class(StateClass::Persistent);
    let database = open(&state)?;
    let tree = database.spaces().tree()?;
    let named = named_items(&state, &database, &tree).map_err(unreadable)?;
    let items = named.into_iter().map(|((kind, item), named)| {
        let shares = tree.shares(kind, &item);
        Item {
            kind,
            home: tree.home(kind, &item),
            shared: shares
                .map(|(space, access)| Share { space, access })
                .collect(),
            item,
            name: named.name,
            detail: named.detail,
            made_ms: named.made_ms,
            targets: named.targets,
        }
    });
    Ok(items.collect())
}

/// What [`Item`] says about a thing besides whom it belongs to.
#[derive(Default)]
struct Named {
    name: String,
    detail: String,
    made_ms: u64,
    targets: Option<Vec<String>>,
}

/// Every item by its kind and key.
fn named_items(
    state: &StateDir,
    database: &SessionDatabase,
    tree: &SpaceTree,
) -> eyre::Result<BTreeMap<(ItemKind, String), Named>> {
    let mut named = BTreeMap::new();
    let mut add = |kind: ItemKind, item: String, about: Named| {
        named.entry((kind, item)).or_insert(about);
    };
    let registry = database.project_registry();
    let folders = registry.bindings()?;
    for project in registry.list()? {
        let folder = folders
            .iter()
            .find(|folder| folder.decision.project == Some(project.id));
        let about = Named {
            name: project.name,
            detail: folder.map_or_else(String::new, |folder| folder.root.clone()),
            ..Named::default()
        };
        add(ItemKind::Project, project.id.to_string(), about);
    }
    let (collections, _) = shared_rows(state)?;
    for meta in collections {
        if let Some(collection) = Collection::from_scope(&meta.scope) {
            let mut targets = Vec::new();
            for target in meta.targets {
                targets.push(registry.canonical(target.project)?.to_string());
            }
            let about = Named {
                name: collection.to_string(),
                detail: meta.description,
                made_ms: meta.created_ms.try_into()?,
                targets: (!meta.everywhere).then_some(targets),
            };
            add(ItemKind::Memory, collection.to_string(), about);
        }
    }
    for computer in ComputerStore::open(state)?.list()? {
        let about = Named {
            name: computer.name,
            ..Named::default()
        };
        add(ItemKind::Computer, computer.id.to_string(), about);
    }
    for profile in database.browser_profiles()? {
        let about = Named {
            name: profile.name.clone(),
            made_ms: profile.created_ms,
            ..Named::default()
        };
        add(ItemKind::BrowserProfile, profile.name, about);
    }
    let agents = AgentRegistry::open(state)?;
    for agent in agents.persistent_agents()? {
        let id = agent.id.to_string();
        let (name, detail) = match agents.alias_of(&agent.id)? {
            Some(bound) => {
                let alias = split_scoped(&bound.alias).1;
                (alias.to_owned(), format!("@{alias}"))
            }
            None => (id.clone(), String::new()),
        };
        let about = Named {
            name,
            detail,
            ..Named::default()
        };
        add(ItemKind::Agent, id, about);
    }
    for app in database.app_installations()? {
        let about = Named {
            name: app.name.clone(),
            made_ms: app.created_at,
            ..Named::default()
        };
        add(ItemKind::App, app.name, about);
    }
    for space in tree.spaces() {
        for name in list_remembered_secrets(state, space.id)? {
            let key = scoped(space.id, &name);
            let about = Named {
                name,
                ..Named::default()
            };
            add(ItemKind::Secret, key, about);
        }
    }
    let posted = MessageLog::open_existing(state)?.topics()?;
    let only_shared = tree
        .items()
        .filter(|held| held.kind == ItemKind::Topic)
        .map(|held| held.item);
    for key in posted
        .into_iter()
        .map(|topic| topic.name)
        .chain(only_shared)
    {
        let about = Named {
            name: split_scoped(&key).1.to_owned(),
            ..Named::default()
        };
        add(ItemKind::Topic, key, about);
    }
    for held in tree.items().filter(|held| held.kind == ItemKind::Computer) {
        add(held.kind, held.item, Named::default());
    }
    Ok(named)
}

/// What a space spent, with everything inside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "SpentFields", into = "SpentFields")]
pub struct Spent {
    pub amount: SpaceSpend,
    /// The period it counts, up to now.
    pub per: BudgetPeriod,
}

impl Spent {
    /// Says it against the space's own `budget`, as in `$12.30 of $20 this
    /// week`. Without one it is in dollars or, if that is zero, in tokens.
    pub fn of(&self, budget: Option<&Budget>) -> String {
        let spent = dollars(self.amount.micros);
        let tokens = format_integer(self.amount.tokens);
        let amount = match budget {
            None if self.amount.micros == 0 && self.amount.tokens > 0 => {
                format!("{tokens} tokens")
            }
            None => spent,
            Some(budget) => {
                let usd = budget
                    .micros()
                    .map(|usd| format!("{spent} of {}", dollars(usd).trim_end_matches(NO_CENTS)));
                let tokens = budget
                    .tokens
                    .map(|most| format!("{tokens} of {} tokens", format_integer(most)));
                usd.into_iter().chain(tokens).collect::<Vec<_>>().join(", ")
            }
        };
        format!("{amount} {}", self.per.current())
    }
}

/// [`Spent`] as clients read it.
#[derive(Serialize, Deserialize)]
struct SpentFields {
    usd: f64,
    tokens: u64,
    per: BudgetPeriod,
}

impl From<Spent> for SpentFields {
    fn from(Spent { amount, per }: Spent) -> Self {
        Self {
            usd: amount.usd(),
            tokens: amount.tokens,
            per,
        }
    }
}

impl From<SpentFields> for Spent {
    fn from(SpentFields { usd, tokens, per }: SpentFields) -> Self {
        Self {
            amount: SpaceSpend::new(usd, tokens),
            per,
        }
    }
}

fn dollars(micros: u64) -> String {
    let cents = micros.saturating_add(MICROS_PER_CENT / 2) / MICROS_PER_CENT;
    format!("${}.{:02}", format_integer(cents / CENTS), cents % CENTS)
}

/// What `space` spent in the current period of its own budget, or this month
/// when it has none.
pub fn spent(spaces: &Spaces<'_>, tree: &SpaceTree, space: SpaceId) -> Result<Spent, OwnerError> {
    let budget = tree
        .get(space)
        .and_then(|space| space.limits.budget.as_ref());
    Ok(spent_in(spaces, tree, space, day_of(now_millis()))?.against(budget))
}

/// What a space spent, with everything inside it, in each period of a budget.
#[derive(Debug, Serialize)]
pub struct SpentIn {
    #[serde(serialize_with = "amount")]
    pub day: SpaceSpend,
    #[serde(serialize_with = "amount")]
    pub week: SpaceSpend,
    #[serde(serialize_with = "amount")]
    pub month: SpaceSpend,
}

impl SpentIn {
    /// The one of these that counts for `budget`, the month's without one.
    pub fn against(&self, budget: Option<&Budget>) -> Spent {
        let per = budget.map_or(BudgetPeriod::Month, |budget| budget.per);
        let amount = match per {
            BudgetPeriod::Day => self.day,
            BudgetPeriod::Week => self.week,
            BudgetPeriod::Month => self.month,
        };
        Spent { amount, per }
    }
}

/// Writes [`SpaceSpend`] as clients read it.
fn amount<S: Serializer>(spent: &SpaceSpend, serializer: S) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    struct Amount {
        usd: f64,
        tokens: u64,
    }
    Amount {
        usd: spent.usd(),
        tokens: spent.tokens,
    }
    .serialize(serializer)
}

/// What `space` spent on the day `today`, in its week and in its month.
pub fn spent_in(
    spaces: &Spaces<'_>,
    tree: &SpaceTree,
    space: SpaceId,
    today: u64,
) -> Result<SpentIn, SpaceError> {
    let within = tree.within(space);
    let spent = |per: BudgetPeriod| spaces.spend(&within, per.around(today));
    Ok(SpentIn {
        day: spent(BudgetPeriod::Day)?,
        week: spent(BudgetPeriod::Week)?,
        month: spent(BudgetPeriod::Month)?,
    })
}

/// The command that lifts what `refusal` names, `None` unless the limits of a
/// space block it. A budget or a pause is not lifted by allowing an item. For a
/// command that reads it allows only those.
pub fn allow_command(refusal: &Refusal) -> Option<String> {
    let (by, words): (_, &[&str]) = match refusal {
        Refusal::Blocked(Blocked {
            reads: true, by, ..
        }) => (by, &[READ_ONLY_COMMANDS]),
        Refusal::Blocked(Blocked { part, item, by, .. }) => (by, &[part.path(), item]),
        Refusal::BlockedCall { call, by } => (by, &[BLOCKED, &call.to_string()]),
        _ => return None,
    };
    let LevelOwner::Space { id, .. } = by else {
        return None;
    };
    space_command(ALLOW_ACTION, *id, words)
}

/// The command that blocks what a prompt offers to block.
pub fn block_command(block: &SpaceBlock) -> Option<String> {
    let words = [LimitPart::Tool.path(), &block.tool];
    space_command(BLOCK_ACTION, block.space, &words)
}

/// The command that does `action` with what `words` name in the limits of
/// `space`, whose id it uses, because another space may have the same name.
/// `None` when control characters in them could run something else once pasted.
fn space_command(action: &str, space: SpaceId, words: &[&str]) -> Option<String> {
    if words.iter().any(|word| word.contains(char::is_control)) {
        return None;
    }
    let space = space.to_string();
    let command = SPACE_COMMAND.into_iter().chain([action, &space]);
    Some(shell_words::join(command.chain(words.iter().copied())))
}

/// A page of what changed, the newest first.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct History {
    pub changes: Vec<HistoryChange>,
    /// Whether older changes exist.
    pub more: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HistoryChange {
    pub change: u64,
    pub at_ms: u64,
    pub actor: String,
    pub lines: Vec<String>,
    /// Whether [`Edit::Undo`] can take it back, unless something changed again
    /// since.
    pub undo: bool,
}

/// What changed about `space`, or about all of them, older than the change
/// `before` when one is given.
pub fn history(
    state: &StateDir,
    space: Option<SpaceId>,
    before: Option<u64>,
) -> Result<History, OwnerError> {
    let database = open(state)?;
    let names = Names {
        tree: database.spaces().tree()?,
        spaces: database.spaces(),
        items: items(state)?,
        folders: database.project_registry().bindings()?,
    };
    let managed = names.spaces.managed_by()?.is_some();
    let revisions = names.spaces.history(space, before, HISTORY_PAGE + 1)?;
    let mut changes: Vec<HistoryChange> = revisions
        .chunk_by(|revision, next| revision.batch == next.batch)
        .map(|rows| HistoryChange {
            change: rows[0].batch,
            at_ms: rows[0].at_ms,
            actor: rows[0].actor.clone(),
            lines: names.lines(rows),
            undo: can_undo(rows, managed),
        })
        .collect();
    let more = changes.len() > HISTORY_PAGE;
    changes.truncate(HISTORY_PAGE);
    Ok(History { changes, more })
}

/// What the lines of the history call things.
struct Names<'a> {
    spaces: Spaces<'a>,
    tree: SpaceTree,
    items: Vec<Item>,
    folders: Vec<Binding>,
}

impl Names<'_> {
    /// What the edit that made `rows`, the newest first, did. A space that it
    /// created or deleted comes before what that brought along.
    fn lines(&self, rows: &[Revision]) -> Vec<String> {
        let mut rows: Vec<&Revision> = rows.iter().rev().collect();
        rows.sort_by_key(|row| match &row.change {
            Change::Space { before, after, .. } => before.is_some() && after.is_some(),
            _ => true,
        });
        rows.into_iter().map(|row| self.line(&row.change)).collect()
    }

    fn line(&self, change: &Change) -> String {
        match change {
            Change::Space {
                before: Some(before),
                after: Some(after),
                ..
            } => {
                let changes = [
                    (before.name != after.name).then(|| format!("renamed to {}", after.name)),
                    (before.parent != after.parent).then(|| {
                        let parent = after.parent.unwrap_or(ALL_SPACES);
                        format!("moved into {}", self.space(parent))
                    }),
                    (before.default_mode != after.default_mode).then(|| "mode changed".to_owned()),
                    (before.limits != after.limits).then(|| "limits changed".to_owned()),
                    (before.paused != after.paused).then(|| {
                        let now = if after.paused { "paused" } else { "resumed" };
                        now.to_owned()
                    }),
                ];
                let changes: Vec<String> = changes.into_iter().flatten().collect();
                format!("{} {}", self.placed(before), changes.join(", "))
            }
            Change::Space {
                before: Some(before),
                after: None,
                ..
            } => format!("{} deleted", self.placed(before)),
            Change::Space { after, .. } => {
                let space = after.as_ref().map(|space| self.placed(space));
                format!("{} created", space.unwrap_or_default())
            }
            Change::Item {
                kind, item, after, ..
            } => {
                let thing = format!("{} {}", words(*kind), self.item(*kind, item));
                let mut home = None;
                let mut shares = String::new();
                for held in after {
                    let space = self.space(held.space);
                    if held.access == Access::Home {
                        home = Some(space);
                    } else {
                        shares.push_str(&format!(", shared with {space} ({})", held.access));
                    }
                }
                if kind.is_named_per_space() && shares.is_empty() {
                    let home = self.space(split_scoped(item).0);
                    return format!("{thing} of {home} is no longer shared");
                }
                match home {
                    Some(home) => format!("{thing} belongs to {home}{shares}"),
                    None => format!("{thing} deleted"),
                }
            }
            Change::Sessions {
                sessions, after, ..
            } => {
                let sessions = match sessions.len() {
                    1 => "1 session".to_owned(),
                    count => format!("{count} sessions"),
                };
                format!("{sessions} moved to {}", self.space(*after))
            }
            Change::Folder {
                folder,
                project,
                after,
                ..
            } => {
                let confirmed = match after {
                    Some(DecidedBy::Operator) => "confirmed",
                    _ => "no longer confirmed",
                };
                let project = project.to_string();
                let project = self.item(ItemKind::Project, &project);
                let bound = self.folders.iter().find(|held| held.local_id == *folder);
                let folder = bound.map_or(folder, |held| &held.root);
                format!("folder {folder} {confirmed} for project {project}")
            }
            Change::AgentLimits { agent } => format!("agent {agent} limits changed"),
            Change::Hub { hub, managing } => {
                let manages = if *managing { "now" } else { "no longer" };
                format!("the hub {hub} {manages} manages this machine")
            }
        }
    }

    /// The name a change gives a space, after the path of the space it was in.
    fn placed(&self, space: &Space) -> String {
        match space.parent {
            Some(parent) if parent != ALL_SPACES => {
                format!("{}{PATH_SEPARATOR}{}", self.space(parent), space.name)
            }
            _ => space.name.clone(),
        }
    }

    /// The path of a space, the last name of one that was deleted, or the id of
    /// one that nothing here knows.
    fn space(&self, id: SpaceId) -> String {
        if self.tree.get(id).is_some() {
            return self.tree.path(id);
        }
        let last = self.spaces.history(Some(id), None, 1).unwrap_or_default();
        last.into_iter()
            .find_map(|revision| match revision.change {
                Change::Space {
                    before: Some(before),
                    after: None,
                    ..
                } if before.id == id => Some(before.name),
                _ => None,
            })
            .unwrap_or_else(|| id.to_string())
    }

    /// The name of an item, or the key of one that is gone.
    fn item<'a>(&'a self, kind: ItemKind, key: &'a str) -> &'a str {
        if kind.is_named_per_space() {
            return split_scoped(key).1;
        }
        self.items
            .iter()
            .find(|held| held.kind == kind && held.item == key)
            .map_or(key, Item::label)
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Debug;
    use std::fs;
    use std::path::PathBuf;

    use caudra_config::config_file::{CONFIG_FILE, CONFIG_VERSION};
    use caudra_storage::agents::{AgentDefinition, AgentSubscriptions, NewAgent, WakeLimits};
    use caudra_storage::id::AgentId;
    use caudra_storage::mail_journal::{MailJournal, WokenAgent};
    use caudra_storage::memory_collections::DEFAULT_COLLECTION;
    use caudra_storage::memory_journal::MemoryJournal;
    use caudra_storage::messages::{MessageLog, Retention};
    use caudra_storage::secrets::{
        load_remembered_secret, remembered_path, save_remembered_secret,
    };
    use caudra_storage::sessions::{SessionLease, StoredTokenUsage};
    use caudra_storage::spaces::limits::CHANGES_ONLY_IN_PROJECTS;
    use caudra_storage::spaces::{DaySpend, GENERAL};
    use caudra_storage::tool_ledger::ToolOutcome;
    use caudra_storage::usage_ledger::LedgerPurpose;
    use serde_json::{Value, from_value, json};
    use test_case::test_case;

    use super::*;
    use crate::StoredSession;
    use crate::code::output::CALL_SOURCE;
    use crate::memory::collections::tests::{everywhere_in, shown_in};
    use crate::projects;
    use crate::secrets::scope::delete_remembered;
    use crate::spaces::tests::{self, Fixture, OTHER, OUTER, PROJECT, settle};

    const ACTOR: &str = "test";
    const HUB: &str = "hub";
    const MACHINE: &str = "machine";
    const NEW: &str = "Release";
    const TITLE: &str = "Fix the build";
    const NATIVE: &str = "native:workcell";
    const CHAT_MODEL: &str = "openai/gpt-5.6-sol";
    const IMAGE_MODEL_KEY: &str = "images:openai/gpt-image-2";
    const APP: &str = "builds";
    const TOPIC: &str = "releases";
    const GENERALS_TOPIC: &str = "announcements";
    const PROFILE: &str = "work";
    const NOTES: &str = "notes";
    const TEAM: &str = "team";
    const COMPUTER: &str = "pc_elsewhere";
    const UNPRICED_MODEL: &str = "anthropic/claude-nobody-knows";
    const FREE_MODEL: &str = "ollama/llama3";
    const ALIAS: &str = "reviewer";
    const SECRET: &str = "GH_TOKEN";
    const OTHER_SECRET: &str = "NPM_TOKEN";
    const SAME_SECRET: &str = "HCLOUD_TOKEN";
    const VALUE: &str = "secret-canary-4711";
    const OTHER_VALUE: &str = "secret-canary-0815";
    const DROPPED: &str = "Client already has its own GH_TOKEN, so the one of Caudra is deleted.";
    const DROPPED_IN_GENERAL: &str =
        "General already has its own GH_TOKEN, so the one of Caudra is deleted.";
    const NOT_MOVED: &str = "Not all saved secrets of Caudra moved to General";
    const NOTES_STAY: &str = "The memory collection notes stays in Caudra, so agents in api no \
         longer see it. Share it with Client if they need it.";
    const TEAM_STAYS: &str = "The memory collection team stays in Caudra, so agents in api no \
         longer see it. Share it with Client if they need it.";
    const NO_BASH: &str =
        "Caudra has no tool named \"bash\"; naming it does nothing unless a plugin adds it.";
    /// A change of [`Fixture`], and one a machine made before a hub managed it.
    const SECOND_CHANGE: u64 = 2;
    const DAYS_A_WEEK: u64 = 7;
    const LONGEST_MONTH: u64 = 31;

    fn config(state: &StateDir) -> PathBuf {
        state.path().with_file_name(CONFIG_FILE)
    }

    fn made_from(
        state: &StateDir,
        expected: u64,
        made: Edit,
        save: bool,
    ) -> Result<Written, OwnerError> {
        edit(state, &config(state), expected, made, ACTOR, save)
    }

    /// Makes an edit from the tree as it is now.
    fn made(state: &StateDir, edit: Edit, save: bool) -> Result<Written, OwnerError> {
        let expected = open(state).unwrap().spaces().revision().unwrap();
        made_from(state, expected, edit, save)
    }

    fn change(space: SpaceId, change: Value) -> Edit {
        let change = from_value(change).unwrap();
        Edit::Change { space, change }
    }

    /// Moves `item` to `space`.
    fn take(space: SpaceId, kind: ItemKind, item: &str) -> Edit {
        Edit::Hold {
            space,
            items: vec![(kind, item.to_owned())],
            access: Some(Access::Home),
        }
    }

    fn every_edit(fixture: &Fixture) -> [Edit; 7] {
        let space = fixture.home;
        [
            Edit::Create {
                name: NEW.to_owned(),
                parent: ALL_SPACES,
                limits: Limits::default(),
                default_mode: None,
                projects: Vec::new(),
                preferences: false,
            },
            change(space, json!({"paused": true})),
            Edit::Delete {
                space,
                into: fixture.other,
            },
            take(space, ItemKind::Memory, DEFAULT_COLLECTION),
            Edit::Allow {
                space,
                what: Allowance::Item {
                    part: LimitPart::Tool,
                    item: "shell".to_owned(),
                },
            },
            Edit::Block {
                space,
                part: LimitPart::Tool,
                item: "shell".to_owned(),
            },
            Edit::Undo {
                change: SECOND_CHANGE,
            },
        ]
    }

    /// Stores a session of `space` that worked in the folder of the project and
    /// used tools and models of every origin.
    fn store_session(fixture: &Fixture, space: SpaceId) -> SessionId {
        let mut session = StoredSession::new(CHAT_MODEL, fixture.cwd.to_str().unwrap());
        session.set_space(Some(space));
        session.set_title(TITLE.to_owned());
        for (tool, source, outcome) in [
            ("shell", NATIVE, ToolOutcome::Ok),
            ("image_generate", NATIVE, ToolOutcome::Ok),
            ("history.search", CALL_SOURCE, ToolOutcome::Ok),
            ("github.list_issues", CALL_SOURCE, ToolOutcome::Ok),
            ("builds.status", CALL_SOURCE, ToolOutcome::Ok),
            ("file_write", NATIVE, ToolOutcome::Denied),
        ] {
            session.add_tool_usage(tool, source, outcome, 1, 1);
        }
        for (model, purpose) in [
            (CHAT_MODEL, LedgerPurpose::Chat),
            (IMAGE_MODEL_KEY, LedgerPurpose::Image),
        ] {
            let usage = StoredTokenUsage {
                input: 1,
                ..StoredTokenUsage::default()
            };
            session.add_model_usage(model, purpose, usage);
        }
        let mut database = open(&fixture.state).unwrap();
        database.save(&session, None).unwrap();
        session.id
    }

    /// A session as in [`store_session`], which is open while the lease lives.
    fn open_session(fixture: &Fixture, space: SpaceId) -> (SessionId, SessionLease) {
        let session = store_session(fixture, space);
        let lease = SessionLease::acquire(&fixture.state, session).unwrap();
        (session, lease)
    }

    fn change_session(
        state: &StateDir,
        session: SessionId,
        change: impl FnOnce(&mut StoredSession),
    ) {
        let mut database = open(state).unwrap();
        let mut stored: StoredSession = database.load(session).unwrap();
        change(&mut stored);
        database.save(&stored, None).unwrap();
    }

    /// Waits for a later time than that of the newest change.
    fn outwait_newest_change(state: &StateDir) {
        let newest = history(state, None, None).unwrap().changes[0].at_ms;
        while now_millis() <= newest {}
    }

    /// What an edit says about a session of [`store_session`] that goes on in
    /// `space`, which is nothing when it loses nothing.
    fn losing(session: SessionId, space: SpaceId, loses: &[&str]) -> Vec<Affected> {
        let affected = Affected {
            session,
            name: TITLE.to_owned(),
            space,
            stops: false,
            loses: loses.iter().map(|&lost| lost.to_owned()).collect(),
        };
        let affected = (!loses.is_empty()).then_some(affected);
        affected.into_iter().collect()
    }

    #[test]
    fn only_a_space_that_blocks_names_a_command() {
        let blocks = |item: &str, by: &LevelOwner| {
            Refusal::from(Blocked {
                part: LimitPart::Tool,
                item: item.to_owned(),
                by: by.clone(),
                reads: false,
            })
        };
        let space = LevelOwner::Space {
            id: GENERAL,
            name: NEW.to_owned(),
        };
        assert_eq!(
            allow_command(&blocks(SHELL_TOOL_NAME, &space)),
            Some(format!("caudra space allow {GENERAL} tools shell"))
        );
        let reads = Refusal::from(Blocked {
            part: LimitPart::Tool,
            item: SHELL_TOOL_NAME.to_owned(),
            by: space.clone(),
            reads: true,
        });
        assert_eq!(
            allow_command(&reads),
            Some(format!("caudra space allow {GENERAL} read_only_commands"))
        );
        for refusal in [
            blocks("shell\u{15}reboot\r", &space),
            blocks(SHELL_TOOL_NAME, &LevelOwner::Task(TITLE.to_owned())),
            blocks(SHELL_TOOL_NAME, &LevelOwner::Agent(ALIAS.to_owned())),
            Refusal::NotReadOnly { by: space.clone() },
            Refusal::OutsideProjects { by: space.clone() },
            Refusal::Paused { by: space },
        ] {
            assert_eq!(allow_command(&refusal), None, "{refusal}");
        }
    }

    fn remember(fixture: &Fixture, space: SpaceId, name: &str, value: &str) {
        save_remembered_secret(&fixture.state, &scoped(space, name), value).unwrap();
    }

    fn remembered(fixture: &Fixture, space: SpaceId, name: &str) -> Option<String> {
        load_remembered_secret(&fixture.state, &scoped(space, name)).unwrap()
    }

    /// Everything an edit may write.
    fn stored(state: &StateDir) -> impl PartialEq + Debug {
        let database = open(state).unwrap();
        let spaces = database.spaces();
        let tree = spaces.tree().unwrap();
        let sessions = database.local_session_locations().unwrap();
        let sessions: Vec<_> = sessions
            .iter()
            .map(|session| spaces.session_space(session.id).unwrap())
            .collect();
        let secrets: Vec<_> = tree
            .spaces()
            .map(|space| list_remembered_secrets(state, space.id).unwrap())
            .collect();
        let folders = database.project_registry().bindings().unwrap();
        let history = spaces.history(None, None, HISTORY_PAGE).unwrap();
        (tree, history, sessions, secrets, folders)
    }

    #[test_case(|fixture| Edit::Delete { space: fixture.home, into: fixture.other }, &[]; "a_deletion")]
    #[test_case(|fixture| take(fixture.other, ItemKind::Project, &fixture.project.to_string()), &["the app builds", "the secret GH_TOKEN"]; "a_move_of_a_project")]
    fn a_preview_writes_nothing(edit: fn(&Fixture) -> Edit, loses: &[&str]) {
        let fixture = Fixture::new(DecidedBy::Auto);
        let (session, _lease) = open_session(&fixture, fixture.home);
        open(&fixture.state).unwrap().install_app(APP).unwrap();
        made(&fixture.state, take(fixture.home, ItemKind::App, APP), true).unwrap();
        for (space, value) in [(fixture.home, VALUE), (fixture.other, OTHER_VALUE)] {
            remember(&fixture, space, SECRET, value);
        }
        let edit = edit(&fixture);
        let before = stored(&fixture.state);

        let preview = made(&fixture.state, edit.clone(), false).unwrap();
        assert_eq!(stored(&fixture.state), before);
        assert_eq!(preview.change, None);

        let saved = made_from(&fixture.state, preview.revision, edit, true).unwrap();
        assert_ne!(stored(&fixture.state), before);
        assert_eq!(saved.change, Some(preview.revision + 1));
        assert_eq!(preview.warnings, saved.warnings);
        let expected = losing(session, fixture.other, loses);
        assert_eq!(preview.affected, expected);
        assert_eq!(saved.affected, expected);
    }

    /// The project takes the conversation of one agent to the space of another
    /// with the same name.
    #[test]
    fn a_preview_refuses_what_saving_refuses() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let session = store_session(&fixture, fixture.home);
        let [agent, _] =
            [fixture.home, fixture.other].map(|space| made_agent(&fixture.state, space));
        AgentRegistry::open(&fixture.state)
            .unwrap()
            .bind_conversation(&agent, &session, None, 0)
            .unwrap();
        let woken = WokenAgent {
            id: &agent,
            generation: 1,
            name: ALIAS,
            space: fixture.home,
            limits: &Limits::default(),
        };
        MailJournal::open(&fixture.state)
            .unwrap()
            .bind_session(&woken, &session, 0)
            .unwrap();

        let project = fixture.project.to_string();
        for save in [false, true] {
            let there = take(fixture.other, ItemKind::Project, &project);
            let refused = made(&fixture.state, there, save);
            assert!(
                matches!(
                    refused,
                    Err(OwnerError::Space(SpaceError::AliasConflict { .. }))
                ),
                "{refused:?}"
            );
        }
    }

    #[test]
    fn an_old_revision_is_refused() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let before = stored(&fixture.state);
        let revision = open(&fixture.state).unwrap().spaces().revision().unwrap();
        for edit in every_edit(&fixture) {
            for save in [true, false] {
                let refused = made_from(&fixture.state, revision - 1, edit.clone(), save);
                assert!(matches!(refused, Err(OwnerError::Stale)), "{edit:?}");
            }
        }
        assert_eq!(stored(&fixture.state), before);
    }

    /// Gives `machine` the tree of `hub`.
    fn follow(hub: &Fixture, machine: &StateDir) {
        let database = open(&hub.state).unwrap();
        let tree = database.spaces().tree_for(MACHINE).unwrap();
        let machine = open(machine).unwrap();
        machine.spaces().install(HUB, &tree).unwrap();
    }

    /// A machine that `hub` manages, with changes of its own from before.
    fn managed(hub: &Fixture) -> StateDir {
        let machine = StateDir::from_path(hub.state.path().with_file_name(MACHINE));
        let database = open(&machine).unwrap();
        let spaces = database.spaces();
        for mode in [Some(PermissionMode::Ask), None] {
            spaces.changed(GENERAL, |space| space.default_mode = mode);
        }
        follow(hub, &machine);
        machine
    }

    #[test]
    fn a_managed_machine_refuses_every_edit() {
        let hub = Fixture::new(DecidedBy::Operator);
        let machine = managed(&hub);
        let before = stored(&machine);

        for edit in every_edit(&hub) {
            for save in [true, false] {
                let refused = made(&machine, edit.clone(), save);
                assert!(
                    matches!(refused, Err(OwnerError::Space(SpaceError::Managed))),
                    "{edit:?}"
                );
            }
        }
        assert_eq!(stored(&machine), before);
    }

    #[test]
    fn a_managed_machine_offers_to_undo_only_what_is_up_to_it() {
        let hub = Fixture::new(DecidedBy::Operator);
        let machine = managed(&hub);
        open(&machine)
            .unwrap()
            .spaces()
            .set_home(ItemKind::App, APP, hub.home, ACTOR)
            .unwrap();
        let there = take(hub.other, ItemKind::Project, &hub.project.to_string());
        made(&hub.state, there, true).unwrap();
        follow(&hub, &machine);

        let changes = history(&machine, None, None).unwrap().changes;
        let undo: Vec<_> = changes.iter().map(|change| change.undo).collect();
        assert_eq!(undo, [false, true, false, false, false]);
    }

    #[test]
    fn a_new_space_takes_projects_with_their_work_and_preferences_in_one_change() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let session = store_session(&fixture, fixture.home);
        shown_in(&fixture.state, NOTES, fixture.home, &[fixture.project]);
        let create = Edit::Create {
            name: NEW.to_owned(),
            parent: fixture.home,
            limits: Limits::default(),
            default_mode: Some(PermissionMode::Ask),
            projects: vec![fixture.project],
            preferences: true,
        };
        let written = made(&fixture.state, create, true).unwrap();

        let database = open(&fixture.state).unwrap();
        let space = database.spaces().session_space(session).unwrap();
        assert_eq!(space, written.space);
        let tree = database.spaces().tree().unwrap();
        let mode = &tree.get(space.unwrap()).unwrap().default_mode;
        assert_eq!(*mode, Some(PermissionMode::Ask));
        let newest = &history(&fixture.state, None, None).unwrap().changes[0];
        assert_eq!(Some(newest.change), written.change);
        assert_eq!(
            newest.lines,
            [
                "Caudra/Release created",
                "project api belongs to Caudra/Release",
                "1 session moved to Caudra/Release",
                "memory notes belongs to Caudra/Release",
                "memory default belongs to General, shared with Caudra/Release (read)",
            ]
        );
    }

    #[test]
    fn a_deletion_moves_saved_secrets_and_names_the_ones_it_drops() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let (space, into) = (fixture.home, fixture.other);
        for name in [SECRET, OTHER_SECRET, SAME_SECRET] {
            remember(&fixture, space, name, VALUE);
        }
        remember(&fixture, into, SECRET, OTHER_VALUE);
        remember(&fixture, into, SAME_SECRET, VALUE);
        for save in [false, true] {
            let deleted = made(&fixture.state, Edit::Delete { space, into }, save).unwrap();
            assert_eq!(deleted.warnings, [DROPPED]);
        }
        let kept = [SECRET, OTHER_SECRET].map(|name| remembered(&fixture, into, name).unwrap());
        assert_eq!(kept, [OTHER_VALUE, VALUE]);
        let left =
            [SECRET, OTHER_SECRET, SAME_SECRET].map(|name| remembered(&fixture, space, name));
        assert_eq!(left, [None, None, None]);
    }

    #[test]
    fn secrets_that_could_not_move_go_with_a_later_deletion() {
        let fixture = Fixture::new(DecidedBy::Operator);
        for name in [SECRET, SAME_SECRET] {
            remember(&fixture, fixture.home, name, VALUE);
        }
        remember(&fixture, fixture.other, OTHER_SECRET, OTHER_VALUE);
        let in_the_way = remembered_path(&fixture.state, SECRET).unwrap();
        fs::create_dir_all(&in_the_way).unwrap();
        let delete = |space| {
            let delete = Edit::Delete {
                space,
                into: GENERAL,
            };
            made(&fixture.state, delete, true).unwrap().warnings
        };

        let told = delete(fixture.home);
        assert!(
            matches!(&told[..], [told] if told.starts_with(NOT_MOVED)),
            "{told:?}"
        );
        let moved = remembered(&fixture, GENERAL, SAME_SECRET);
        assert_eq!(moved.as_deref(), Some(VALUE));
        delete_remembered(&fixture.state, &config(&fixture.state), SAME_SECRET).unwrap();
        assert!(delete(fixture.other).is_empty());
        let moved = remembered(&fixture, GENERAL, OTHER_SECRET);
        assert_eq!(moved.as_deref(), Some(OTHER_VALUE));
        let waiting = remembered(&fixture, fixture.home, SECRET);
        assert_eq!(waiting.as_deref(), Some(VALUE));

        fs::remove_dir(in_the_way).unwrap();
        assert!(delete(tests::space(&fixture.state, NEW)).is_empty());
        let moved = remembered(&fixture, GENERAL, SECRET);
        assert_eq!(moved.as_deref(), Some(VALUE));
        assert_eq!(remembered(&fixture, fixture.home, SECRET), None);
        assert_eq!(remembered(&fixture, GENERAL, SAME_SECRET), None);
    }

    #[test]
    fn a_deletion_into_general_keeps_what_the_user_wrote_there() {
        let fixture = Fixture::new(DecidedBy::Operator);
        remember(&fixture, fixture.home, SECRET, VALUE);
        let written = format!(
            "version = {CONFIG_VERSION}\n[agent.shell_env]\nset = {{ {SECRET} = \"written\" }}\n"
        );
        fs::write(config(&fixture.state), &written).unwrap();
        for save in [false, true] {
            let delete = Edit::Delete {
                space: fixture.home,
                into: GENERAL,
            };
            let deleted = made(&fixture.state, delete, save).unwrap();
            assert_eq!(deleted.warnings, [DROPPED_IN_GENERAL]);
        }
        let kept = fs::read_to_string(config(&fixture.state)).unwrap();
        assert_eq!(kept, written);
        for space in [fixture.home, GENERAL] {
            assert_eq!(remembered(&fixture, space, SECRET), None);
        }
    }

    #[test]
    fn open_sessions_lose_only_what_a_deletion_does_not_rename() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let (space, into) = (fixture.home, fixture.other);
        remember(&fixture, space, SECRET, VALUE);
        let topic = scoped(space, TOPIC);
        fixture.share(ItemKind::Topic, &topic, Some(Access::Use));
        open(&fixture.state)
            .unwrap()
            .spaces()
            .share(
                ItemKind::Topic,
                GENERALS_TOPIC,
                space,
                Some(Access::Use),
                ACTOR,
            )
            .unwrap();
        let [(session, _lease), _elsewhere] =
            [space, into].map(|space| open_session(&fixture, space));

        let deleted = made(&fixture.state, Edit::Delete { space, into }, true).unwrap();
        let expected = losing(session, into, &["the topic announcements"]);
        assert_eq!(deleted.affected, expected);
    }

    #[test]
    fn a_collection_moves_with_the_last_project_it_shows_in() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let (state, home) = (&fixture.state, fixture.home);
        let beside = fixture.cwd.with_file_name("beside");
        fs::create_dir(&beside).unwrap();
        let last = settle(state, &beside, home, DecidedBy::Operator);
        shown_in(state, NOTES, home, &[fixture.project, last]);
        everywhere_in(state, TEAM, home);
        let moved = |project: ProjectId| {
            let there = take(fixture.other, ItemKind::Project, &project.to_string());
            let warnings = made(state, there, true).unwrap().warnings;
            let tree = open(state).unwrap().spaces().tree().unwrap();
            (warnings, tree.path(tree.home(ItemKind::Memory, NOTES)))
        };

        let (warnings, notes) = moved(fixture.project);
        assert_eq!(warnings, [NOTES_STAY, TEAM_STAYS]);
        assert_eq!(notes, OUTER);
        let (warnings, notes) = moved(last);
        assert_eq!(warnings, [TEAM_STAYS]);
        assert_eq!(notes, OTHER);
    }

    /// Moves the project to another space, which it was `shared` with before,
    /// and back. Answers where a session from before the move is then, one in a
    /// folder inside the project's, a session and a memory collection that came
    /// to the project after the move, a session of the other space from before
    /// it, and one that left the project for another folder.
    fn places_after_an_undone_move(shared: Option<Access>) -> [String; 6] {
        let fixture = Fixture::new(DecidedBy::Operator);
        let project = fixture.project.to_string();
        fixture.share(ItemKind::Project, &project, shared);
        let [first, inside, left] = [(); 3].map(|()| store_session(&fixture, fixture.home));
        let work_in = |session, folder: PathBuf| {
            fs::create_dir(&folder).unwrap();
            change_session(&fixture.state, session, |session| {
                session.cwd = folder.to_str().unwrap().to_owned();
            });
        };
        work_in(inside, fixture.cwd.join("src"));
        let older = store_session(&fixture, fixture.other);
        let there = take(fixture.other, ItemKind::Project, &project);
        let moved = made(&fixture.state, there, true).unwrap().change.unwrap();
        outwait_newest_change(&fixture.state);
        let later = store_session(&fixture, fixture.other);
        shown_in(&fixture.state, NOTES, fixture.other, &[fixture.project]);
        work_in(left, fixture.cwd.with_file_name("elsewhere"));

        made(&fixture.state, Edit::Undo { change: moved }, true).unwrap();

        let database = open(&fixture.state).unwrap();
        let tree = database.spaces().tree().unwrap();
        assert_eq!(tree.home(ItemKind::Project, &project), fixture.home);
        let [first, inside, later, older, left] =
            [first, inside, later, older, left].map(|session| {
                let space = database.spaces().session_space(session).unwrap();
                tree.path(space.unwrap())
            });
        let notes = tree.path(tree.home(ItemKind::Memory, NOTES));
        [first, inside, later, notes, older, left]
    }

    #[test]
    fn undoing_a_project_move_takes_later_work_along() {
        let places = places_after_an_undone_move(None);
        assert_eq!(places, [OUTER, OUTER, OUTER, OUTER, OTHER, OTHER]);
    }

    #[test]
    fn later_work_stays_where_the_project_is_shared() {
        let places = places_after_an_undone_move(Some(Access::Use));
        assert_eq!(places, [OUTER, OUTER, OTHER, OTHER, OTHER, OTHER]);
    }

    /// Two projects came from different spaces, and the session went from one to
    /// the other since.
    #[test]
    fn a_session_with_work_of_two_projects_stays_when_both_go_back() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let beside = fixture.cwd.with_file_name("beside");
        fs::create_dir(&beside).unwrap();
        let from_general = settle(&fixture.state, &beside, GENERAL, DecidedBy::Operator);
        let [stays, between] = [(); 2].map(|()| store_session(&fixture, fixture.home));
        let projects = [fixture.project, from_general];
        let together = Edit::Hold {
            space: fixture.other,
            items: projects
                .map(|project| (ItemKind::Project, project.to_string()))
                .to_vec(),
            access: Some(Access::Home),
        };
        let moved = made(&fixture.state, together, true).unwrap();
        change_session(&fixture.state, between, |session| {
            session.cwd = beside.to_str().unwrap().to_owned();
        });

        let undo = Edit::Undo {
            change: moved.change.unwrap(),
        };
        made(&fixture.state, undo, true).unwrap();

        let database = open(&fixture.state).unwrap();
        let spaces = [stays, between]
            .map(|session| database.spaces().session_space(session).unwrap().unwrap());
        assert_eq!(spaces, [fixture.home, fixture.other]);
    }

    /// One edit took them out of General and the project out of its own space.
    #[test]
    fn undoing_a_move_gives_back_notes_that_came_from_another_space() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let project = fixture.project.to_string();
        shown_in(&fixture.state, NOTES, GENERAL, &[fixture.project]);
        let together = Edit::Hold {
            space: fixture.other,
            items: vec![
                (ItemKind::Project, project.clone()),
                (ItemKind::Memory, NOTES.to_owned()),
            ],
            access: Some(Access::Home),
        };
        let moved = made(&fixture.state, together, true).unwrap();
        let undo = Edit::Undo {
            change: moved.change.unwrap(),
        };

        made(&fixture.state, undo, true).unwrap();

        let tree = open(&fixture.state).unwrap().spaces().tree().unwrap();
        assert_eq!(tree.home(ItemKind::Project, &project), fixture.home);
        assert_eq!(tree.home(ItemKind::Memory, NOTES), GENERAL);
    }

    /// Nothing binds the folder `src` in the matched one.
    #[test]
    fn a_session_inside_a_matched_folder_follows_a_move_and_every_undo() {
        let fixture = Fixture::new(DecidedBy::Auto);
        let inside = fixture.cwd.join("src");
        fs::create_dir(&inside).unwrap();
        let database = open(&fixture.state).unwrap();
        let project = fixture.project.to_string();
        let mut edit = take(fixture.other, ItemKind::Project, &project);
        let mut sessions = Vec::new();
        let (home, other) = (fixture.home, fixture.other);
        for (from, to) in [(home, other), (other, home), (home, other)] {
            let session = store_session(&fixture, from);
            change_session(&fixture.state, session, |session| {
                session.cwd = inside.to_str().unwrap().to_owned();
            });
            sessions.push(session);

            let change = made(&fixture.state, edit, true).unwrap().change.unwrap();

            for session in &sessions {
                let space = database.spaces().session_space(*session).unwrap();
                assert_eq!(space, Some(to));
            }
            outwait_newest_change(&fixture.state);
            edit = Edit::Undo { change };
        }
    }

    #[test]
    fn undoing_a_move_gives_a_folder_back_to_who_matched_it() {
        let fixture = Fixture::new(DecidedBy::Auto);
        let folder = || {
            projects::status(&fixture.state, &fixture.cwd)
                .unwrap()
                .unwrap()
        };
        let there = take(
            fixture.other,
            ItemKind::Project,
            &fixture.project.to_string(),
        );
        let mut change = made(&fixture.state, there, true).unwrap().change.unwrap();
        for (decided_by, told) in [
            (DecidedBy::Operator, "confirmed"),
            (DecidedBy::Auto, "no longer confirmed"),
            (DecidedBy::Operator, "confirmed"),
        ] {
            let folder = folder();
            assert_eq!(folder.decision.decided_by, Some(decided_by));
            let newest = history(&fixture.state, None, None).unwrap().changes;
            let line = format!("folder {} {told} for project {PROJECT}", folder.root);
            assert!(newest[0].lines.contains(&line), "{:?}", newest[0].lines);
            let undo = Edit::Undo { change };
            change = made(&fixture.state, undo, true).unwrap().change.unwrap();
        }
    }

    #[test_case(false, false; "the_outer_one_first")]
    #[test_case(true, false; "the_inner_one_first")]
    #[test_case(false, true; "the_outer_one_first_to_a_new_space")]
    #[test_case(true, true; "the_inner_one_first_to_a_new_space")]
    fn a_folder_that_moves_with_the_one_around_it_is_confirmed(reversed: bool, created: bool) {
        let fixture = Fixture::new(DecidedBy::Auto);
        let inner = fixture.cwd.join("src");
        fs::create_dir(&inner).unwrap();
        let inside = settle(&fixture.state, &inner, fixture.home, DecidedBy::Auto);
        let mut projects = vec![fixture.project, inside];
        if reversed {
            projects.reverse();
        }
        let edit = match created {
            true => Edit::Create {
                name: NEW.to_owned(),
                parent: ALL_SPACES,
                limits: Limits::default(),
                default_mode: None,
                projects,
                preferences: false,
            },
            false => Edit::Hold {
                space: fixture.other,
                items: projects
                    .iter()
                    .map(|project| (ItemKind::Project, project.to_string()))
                    .collect(),
                access: Some(Access::Home),
            },
        };
        made(&fixture.state, edit, true).unwrap();

        for folder in [&fixture.cwd, &inner] {
            let folder = projects::status(&fixture.state, folder).unwrap().unwrap();
            assert_eq!(folder.decision.decided_by, Some(DecidedBy::Operator));
        }
    }

    fn create_item(state: &StateDir, kind: ItemKind) {
        let database = open(state).unwrap();
        match kind {
            ItemKind::App => drop(database.install_app(APP).unwrap()),
            ItemKind::Memory => drop(everywhere_in(state, APP, GENERAL)),
            ItemKind::BrowserProfile => {
                let made = database.create_browser_profile(APP, now_millis(), &[], &[], GENERAL);
                assert!(made.unwrap());
            }
            _ => unreachable!("{kind:?}"),
        }
    }

    fn delete_item(state: &StateDir, kind: ItemKind) {
        let database = open(state).unwrap();
        match kind {
            ItemKind::App => {
                let app = database.app_installations().unwrap().remove(0);
                database.uninstall_app(app.id).unwrap();
            }
            ItemKind::Memory => {
                let journal = MemoryJournal::open(state).unwrap();
                let rows = journal.collections();
                let scope = Collection::new(APP).unwrap().scope();
                let revision = rows.get(&scope).unwrap().unwrap().revision;
                rows.retire(&scope, revision, || Ok(())).unwrap();
            }
            ItemKind::BrowserProfile => drop(database.delete_browser_profile(APP).unwrap()),
            _ => unreachable!("{kind:?}"),
        }
    }

    #[test_case(ItemKind::App, false; "is_gone")]
    #[test_case(ItemKind::App, true; "gave_its_name_to_another_app")]
    #[test_case(ItemKind::Memory, false; "is_a_retired_collection")]
    #[test_case(ItemKind::BrowserProfile, true; "gave_its_name_to_another_profile")]
    fn nothing_moves_back_once_it(kind: ItemKind, another: bool) {
        let fixture = Fixture::new(DecidedBy::Operator);
        create_item(&fixture.state, kind);
        let [_, back] = [fixture.home, GENERAL].map(|space| {
            let moved = made(&fixture.state, take(space, kind, APP), true).unwrap();
            moved.change.unwrap()
        });
        delete_item(&fixture.state, kind);
        if another {
            outwait_newest_change(&fixture.state);
            create_item(&fixture.state, kind);
        }
        let undone = made(&fixture.state, Edit::Undo { change: back }, true);
        assert!(
            matches!(undone, Err(OwnerError::Space(SpaceError::Changed))),
            "{undone:?}"
        );
    }

    #[test_case(|space| change(space, json!({"limits": {"tools": {"except": ["shell"]}}})), &["the tool shell"]; "a_tool")]
    #[test_case(|space| change(space, json!({"limits": {"tools": {"except": ["history"]}}})), &["the tool history:search"]; "a_module_call")]
    #[test_case(|space| change(space, json!({"limits": {"tools": {"except": ["image"]}}})), &["the tool image"]; "a_hosted_call")]
    #[test_case(|space| change(space, json!({"limits": {"tools": {"except": ["apps:builds.status"]}}})), &["the tool apps:builds.status"]; "an_app_tool")]
    #[test_case(|space| change(space, json!({"limits": {"mcp_servers": {"only": []}}})), &["the tool mcp:github.list_issues"]; "an_mcp_tool")]
    #[test_case(|space| change(space, json!({"limits": {"models": {"chat": {"only": []}}}})), &["the model openai/gpt-5.6-sol"]; "a_model")]
    #[test_case(|space| change(space, json!({"limits": {"models": {"images": {"only": []}}}})), &["the model openai/gpt-image-2"]; "an_image_model")]
    #[test_case(|_| take(GENERAL, ItemKind::App, APP), &["the app builds"]; "an_item_out_of_reach")]
    #[test_case(|space| change(space, json!({"limits": {"tools": {"except": ["file_write"]}}})), &[]; "a_tool_that_never_answered")]
    #[test_case(|space| change(space, json!({"limits": {"read_only_commands": true}})), &[MORE_THAN_READ]; "what_the_shell_does_besides_reading")]
    #[test_case(|space| change(space, json!({"limits": {"tools": {"except": ["shell"]}, "read_only_commands": true}})), &["the tool shell"]; "the_whole_shell_once")]
    fn affected_names_who_used_what_is_blocked(edit: fn(SpaceId) -> Edit, loses: &[&str]) {
        let fixture = Fixture::new(DecidedBy::Operator);
        open(&fixture.state).unwrap().install_app(APP).unwrap();
        made(&fixture.state, take(fixture.home, ItemKind::App, APP), true).unwrap();
        let (session, _lease) = open_session(&fixture, fixture.home);
        let _elsewhere = open_session(&fixture, fixture.other);
        store_session(&fixture, fixture.home);

        let expected = losing(session, fixture.home, loses);
        for save in [false, true] {
            let written = made(&fixture.state, edit(fixture.home), save).unwrap();
            assert_eq!(written.affected, expected);
        }
        let rename = change(fixture.home, json!({"name": NEW}));
        let renamed = made(&fixture.state, rename, true).unwrap();
        assert_eq!(renamed.affected, []);
    }

    #[test_case(|fixture| fixture.cwd.clone(), &[]; "a_session_in_a_project_keeps_it")]
    #[test_case(Fixture::beside, &[WRITES_IN_FOLDER]; "one_beside_the_projects_loses_it")]
    fn changes_only_in_projects_take_a_folder_that_is_none(
        folder: fn(&Fixture) -> PathBuf,
        loses: &[&str],
    ) {
        let fixture = Fixture::new(DecidedBy::Operator);
        let (session, _lease) = open_session(&fixture, fixture.home);
        let folder = folder(&fixture);
        change_session(&fixture.state, session, |session| {
            session.cwd = folder.to_str().unwrap().to_owned();
        });
        let limits = json!({"limits": {CHANGES_ONLY_IN_PROJECTS: true}});
        let limited = made(&fixture.state, change(fixture.home, limits), true).unwrap();
        assert_eq!(limited.affected, losing(session, fixture.home, loses));
    }

    #[test_case(json!({"paused": true}), FREE_MODEL, true; "a_pause")]
    #[test_case(json!({"limits": {"budget": {"usd": 2.0, "per": "day"}}}), CHAT_MODEL, true; "a_spent_budget")]
    #[test_case(json!({"limits": {"budget": {"usd": 3.0, "per": "day"}}}), CHAT_MODEL, false; "a_budget_with_something_left")]
    #[test_case(json!({"limits": {"budget": {"usd": 3.0, "per": "day"}}}), UNPRICED_MODEL, true; "dollars_for_a_model_without_a_price")]
    #[test_case(json!({"limits": {"budget": {"usd": 2.0, "per": "day"}}}), FREE_MODEL, false; "spent_dollars_for_a_free_model")]
    fn a_pause_and_a_budget_stop_open_sessions(edit: Value, model: &str, stops: bool) {
        let fixture = Fixture::new(DecidedBy::Operator);
        let (session, _lease) = open_session(&fixture, fixture.home);
        change_session(&fixture.state, session, |session| {
            session.model = model.to_owned();
        });
        let database = open(&fixture.state).unwrap();
        let spend = SpaceSpend::new(2.0, 1);
        database.spaces().charge(fixture.home, spend).unwrap();
        let edit = change(fixture.home, edit);
        let stopped = |save| {
            let written = made(&fixture.state, edit.clone(), save).unwrap();
            written.affected.iter().any(|affected| affected.stops)
        };
        assert_eq!([stopped(false), stopped(true)], [stops; 2]);
        assert!(!stopped(false));
    }

    #[test]
    fn allowing_what_is_allowed_already_writes_nothing() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let blocks = json!({"limits": {"tools": {"except": ["browser:*"]}}});
        made(&fixture.state, change(fixture.home, blocks), true).unwrap();
        let allow = Edit::Allow {
            space: fixture.home,
            what: Allowance::Item {
                part: LimitPart::Tool,
                item: "browser:open".to_owned(),
            },
        };
        let allowed = made(&fixture.state, allow.clone(), true).unwrap();
        assert_eq!(allowed.removed, ["browser:*"]);
        assert_eq!(allowed.change, Some(allowed.revision));

        let again = made(&fixture.state, allow, true).unwrap();
        assert!(again.removed.is_empty());
        assert_eq!((again.change, again.revision), (None, allowed.revision));
    }

    #[test]
    fn a_session_that_never_ran_a_command_loses_none() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let mut session = StoredSession::new(CHAT_MODEL, fixture.cwd.to_str().unwrap());
        session.set_space(Some(fixture.home));
        let mut database = open(&fixture.state).unwrap();
        database.save(&session, None).unwrap();
        let _lease = SessionLease::acquire(&fixture.state, session.id).unwrap();
        let limits = json!({"limits": {"read_only_commands": true}});
        let limited = made(&fixture.state, change(fixture.home, limits), true).unwrap();
        assert_eq!(limited.affected, []);
    }

    #[test]
    fn allowing_commands_that_read_takes_nothing_from_an_open_session() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let (_session, _lease) = open_session(&fixture, fixture.home);
        let blocks = json!({"limits": {"tools": {"except": ["shell"]}}});
        made(&fixture.state, change(fixture.home, blocks), true).unwrap();
        let allow = Edit::Allow {
            space: fixture.home,
            what: Allowance::ReadOnlyCommands,
        };
        let allowed = made(&fixture.state, allow, true).unwrap();
        assert_eq!(allowed.change, Some(allowed.revision));
        assert_eq!(allowed.affected, []);
        assert_eq!(allowed.removed, Vec::<String>::new());
    }

    #[test]
    fn a_tool_named_in_vain_is_told_once() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let warnings = |limits| {
            let edit = change(fixture.home, json!({ "limits": limits }));
            made(&fixture.state, edit, true).unwrap().warnings
        };
        assert_eq!(warnings(json!({"tools": {"except": ["bash"]}})), [NO_BASH]);
        let later = json!({"tools": {"except": ["bash"]}, "effort": "low"});
        assert!(warnings(later).is_empty());
    }

    #[test_case(ItemKind::App, "beacons", "There is no app \"beacons\"."; "one_word")]
    #[test_case(ItemKind::BrowserProfile, "work", "There is no browser profile \"work\"."; "two_words")]
    #[test_case(ItemKind::Computer, "work", "There is no computer \"work\"."; "a_name_of_a_computer")]
    fn an_unknown_item_is_refused(kind: ItemKind, item: &str, expected: &str) {
        let fixture = Fixture::new(DecidedBy::Operator);
        let refused = made(&fixture.state, take(fixture.home, kind, item), true).unwrap_err();
        assert_eq!(sentence(&refused), expected);
    }

    #[test]
    fn a_computer_of_a_linked_machine_moves_by_its_id() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let computer = ComputerId::generate().to_string();
        let there = take(fixture.home, ItemKind::Computer, &computer);
        made(&fixture.state, there, true).unwrap();
        let tree = open(&fixture.state).unwrap().spaces().tree().unwrap();
        assert_eq!(tree.home(ItemKind::Computer, &computer), fixture.home);
    }

    #[test_case("no space is named", "No space is named."; "a_start_and_an_end")]
    #[test_case("Choose another name.", "Choose another name."; "a_sentence")]
    #[test_case("Really?", "Really?"; "a_question")]
    fn a_text_becomes_a_sentence(text: &str, expected: &str) {
        assert_eq!(sentence(&text), expected);
    }

    #[test]
    fn items_name_what_no_space_claimed_and_what_only_the_tree_knows() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let database = open(&fixture.state).unwrap();
        database.install_app(APP).unwrap();
        remember(&fixture, fixture.home, SECRET, VALUE);
        let topic = scoped(fixture.home, TOPIC);
        fixture.share(ItemKind::Topic, &topic, Some(Access::Read));
        let retention = Retention {
            days: 1,
            max_messages: 1,
        };
        MessageLog::open(&fixture.state, &retention, 0)
            .unwrap()
            .save_topic(GENERALS_TOPIC, "", false, 0, 0)
            .unwrap();
        assert!(
            database
                .create_browser_profile(PROFILE, 0, &[], &[], GENERAL)
                .unwrap()
        );
        made_agent(&fixture.state, fixture.other);
        let spaces = database.spaces();
        let home = fixture.home;
        spaces
            .set_home(ItemKind::Computer, COMPUTER, home, ACTOR)
            .unwrap();

        let tree = spaces.tree().unwrap();
        let mut found = items(&fixture.state).unwrap();
        found.retain(|item| item.kind != ItemKind::Memory);
        let found: Vec<_> = found
            .iter()
            .map(|item| {
                (
                    item.kind,
                    item.name.as_str(),
                    item.detail.as_str(),
                    tree.path(item.home),
                )
            })
            .collect();
        let folder = projects::Folder::of(&fixture.cwd).tree;
        let expected = [
            (ItemKind::Project, PROJECT, folder.to_str().unwrap(), OUTER),
            (ItemKind::Computer, "", "", OUTER),
            (ItemKind::BrowserProfile, PROFILE, "", "General"),
            (ItemKind::Agent, ALIAS, "@reviewer", OTHER),
            (ItemKind::Topic, GENERALS_TOPIC, "", "General"),
            (ItemKind::Topic, TOPIC, "", OUTER),
            (ItemKind::App, APP, "", "General"),
            (ItemKind::Secret, SECRET, "", OUTER),
        ];
        let expected =
            expected.map(|(kind, name, detail, home)| (kind, name, detail, home.to_owned()));
        assert_eq!(found, expected);
        let shared = items(&fixture.state)
            .unwrap()
            .into_iter()
            .filter(|item| !item.shared.is_empty());
        let share = Share {
            space: fixture.other,
            access: Access::Read,
        };
        assert_eq!(
            shared
                .map(|item| (item.item, item.shared))
                .collect::<Vec<_>>(),
            [(topic, vec![share])]
        );
    }

    fn made_agent(state: &StateDir, space: SpaceId) -> AgentId {
        let agent = NewAgent {
            id: AgentId::generate(),
            node: HUB.to_owned(),
            origin_hub: HUB.to_owned(),
            generated: false,
            created_ms: 0,
        };
        let definition = AgentDefinition {
            cwd: "/".to_owned(),
            model: None,
            profile: None,
            mode: "build".to_owned(),
            inbound_policy: "ask".to_owned(),
            permission_ceiling: "ask".to_owned(),
            enabled: true,
            wake: WakeLimits {
                max_concurrent: 1.try_into().unwrap(),
                per_hour: 1.try_into().unwrap(),
            },
            budget: None,
            limits: Limits::default(),
            subscriptions: AgentSubscriptions::default(),
        };
        let mut agents = AgentRegistry::open(state).unwrap();
        agents
            .create(space, &agent, Some(ALIAS), &definition, 0)
            .unwrap();
        agent.id
    }

    #[test]
    fn history_says_everything_one_edit_changed() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let everything = json!({
            "name": NEW,
            "parent": fixture.other,
            "default_mode": "ask",
            "paused": true,
        });
        for edit in [everything, json!({"paused": false})] {
            made(&fixture.state, change(fixture.home, edit), true).unwrap();
        }
        let changes = history(&fixture.state, None, None).unwrap().changes;
        assert_eq!(changes[0].lines, ["Client/Release resumed"]);
        assert_eq!(
            changes[1].lines,
            ["Caudra renamed to Release, moved into Client, mode changed, paused"]
        );
    }

    #[test]
    fn history_tells_every_change_in_words() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let database = open(&fixture.state).unwrap();
        database.install_app(APP).unwrap();
        made(&fixture.state, take(fixture.home, ItemKind::App, APP), true).unwrap();
        let topic = scoped(fixture.home, TOPIC);
        fixture.share(ItemKind::Topic, &topic, Some(Access::Use));
        fixture.share(ItemKind::Topic, &topic, None);
        made(
            &fixture.state,
            change(
                fixture.home,
                json!({"paused": true, "limits": {"effort": "low"}}),
            ),
            true,
        )
        .unwrap();
        let woken = WokenAgent {
            id: &AgentId::generate(),
            generation: 1,
            name: ALIAS,
            space: fixture.home,
            limits: &from_value(json!({"effort": "low"})).unwrap(),
        };
        MailJournal::open(&fixture.state)
            .unwrap()
            .bind_session(&woken, &SessionId::generate(), 0)
            .unwrap();
        made(
            &fixture.state,
            Edit::Delete {
                space: fixture.home,
                into: fixture.other,
            },
            true,
        )
        .unwrap();

        let told = history(&fixture.state, Some(fixture.home), None).unwrap();
        let lines: Vec<_> = told
            .changes
            .iter()
            .map(|change| change.lines.as_slice())
            .collect();
        let expected: [&[&str]; 8] = [
            &[
                "Caudra deleted",
                "project api belongs to Client",
                "app builds belongs to Client",
            ],
            &["agent reviewer limits changed"],
            &["Caudra limits changed, paused"],
            &["topic releases of Caudra is no longer shared"],
            &["topic releases belongs to Caudra, shared with Client (use)"],
            &["app builds belongs to Caudra"],
            &["project api belongs to Caudra"],
            &["Caudra created"],
        ];
        assert_eq!(lines, expected);
        let undo = told.changes.iter().map(|change| change.undo);
        assert_eq!(
            undo.collect::<Vec<_>>(),
            [false, false, true, false, false, true, false, false]
        );
    }

    #[test]
    fn history_ends_with_the_page_that_has_the_first_change() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let database = open(&fixture.state).unwrap();
        let spaces = database.spaces();
        for number in 0..HISTORY_PAGE {
            spaces.changed(fixture.home, |space| space.paused = number % 2 == 0);
        }
        let first = history(&fixture.state, None, None).unwrap();
        assert_eq!((first.changes.len(), first.more), (HISTORY_PAGE, true));
        let last = first.changes.last().unwrap().change;
        let second = history(&fixture.state, None, Some(last)).unwrap();
        assert!(!second.more);
        assert_eq!(second.changes.last().unwrap().change, 1);
        assert_eq!(second.changes[0].change, last - 1);

        let exact = history(&fixture.state, None, Some(HISTORY_PAGE as u64 + 1)).unwrap();
        assert_eq!((exact.changes.len(), exact.more), (HISTORY_PAGE, false));
    }

    #[test_case(12.299, 1_830_000, None, "$12.30 this month" ; "without_one")]
    #[test_case(0.0, 1_830_000, None, "1,830,000 tokens this month" ; "without_one_or_a_price")]
    #[test_case(0.0, 0, None, "$0.00 this month" ; "nothing")]
    #[test_case(12.299, 0, Some(json!({"usd": 20, "per": "week"})), "$12.30 of $20 this week" ; "in_dollars")]
    #[test_case(12.299, 0, Some(json!({"usd": 1234.5, "per": "day"})), "$12.30 of $1,234.50 today" ; "with_cents")]
    #[test_case(0.0, 1_830_000, Some(json!({"tokens": 5_000_000, "per": "week"})), "1,830,000 of 5,000,000 tokens this week" ; "in_tokens")]
    #[test_case(12.299, 1_830_000, Some(json!({"usd": 20, "tokens": 5_000_000, "per": "month"})), "$12.30 of $20, 1,830,000 of 5,000,000 tokens this month" ; "in_both")]
    fn spending_is_said_against_the_budget(
        usd: f64,
        tokens: u64,
        budget: Option<Value>,
        expected: &str,
    ) {
        let budget: Option<Budget> = budget.map(|budget| from_value(budget).unwrap());
        let spent = Spent {
            amount: SpaceSpend::new(usd, tokens),
            per: budget
                .as_ref()
                .map_or(BudgetPeriod::Month, |budget| budget.per),
        };
        assert_eq!(spent.of(budget.as_ref()), expected);
    }

    #[test]
    fn spending_counts_inner_spaces_in_the_period_of_the_budget() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let database = open(&fixture.state).unwrap();
        let spaces = database.spaces();
        spaces.changed(fixture.other, |space| space.parent = Some(fixture.home));
        for space in [fixture.home, fixture.other] {
            spaces.charge(space, SpaceSpend::new(1.5, 10)).unwrap();
        }
        let last_week = DaySpend {
            space: fixture.home,
            day: day_of(now_millis()) - DAYS_A_WEEK,
            micros: 1_000_000,
            tokens: 5,
        };
        spaces.take_spend(MACHINE, &[last_week]).unwrap();
        spaces.changed(fixture.home, |space| {
            space.limits = from_value(json!({"budget": {"tokens": 100, "per": "week"}})).unwrap()
        });

        let tree = spaces.tree().unwrap();
        let spent = [fixture.home, fixture.other].map(|space| {
            let Spent { amount, per } = spent(&spaces, &tree, space).unwrap();
            (amount.usd(), amount.tokens, per)
        });
        assert_eq!(
            spent,
            [
                (3.0, 20, BudgetPeriod::Week),
                (1.5, 10, BudgetPeriod::Month)
            ]
        );
    }

    #[test]
    fn spending_counts_inner_spaces_in_every_period() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let database = open(&fixture.state).unwrap();
        let spaces = database.spaces();
        spaces.changed(fixture.other, |space| space.parent = Some(fixture.home));
        let today = day_of(now_millis());
        let every_day: Vec<DaySpend> = (today - LONGEST_MONTH..=today + LONGEST_MONTH)
            .flat_map(|day| {
                [(fixture.home, 1), (fixture.other, 10)].map(|(space, tokens)| DaySpend {
                    space,
                    day,
                    micros: 0,
                    tokens,
                })
            })
            .collect();
        spaces.take_spend(MACHINE, &every_day).unwrap();

        let tree = spaces.tree().unwrap();
        let spent = [fixture.home, fixture.other].map(|space| {
            let SpentIn { day, week, month } = spent_in(&spaces, &tree, space, today).unwrap();
            [day, week, month].map(|amount| amount.tokens)
        });
        let month = BudgetPeriod::Month.around(today);
        let days = [1, DAYS_A_WEEK, month.end - month.start];
        assert_eq!(spent, [11, 10].map(|a_day| days.map(|days| days * a_day)));
    }
}
