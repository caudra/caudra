use std::collections::BTreeMap;
use std::path::Path;

use caudra_config::ProjectsConfig;
use caudra_storage::StateDir;
use caudra_storage::auth::now_millis;
use caudra_storage::project_identity::{ProjectId, ProjectMatch, Subpath};
use caudra_storage::project_registry::{
    Binding, BindingState, DecidedBy, ProjectEdit, ProjectKind, ProjectRecord, ProjectRegistry,
    ProjectRegistryError,
};
use caudra_storage::spaces::GENERAL;
use serde::Serialize;

use super::{Folder, ProjectsError, bind_with_marker, open, resolve::resolve, sweep_registry};

#[derive(Serialize)]
pub struct NamedProject {
    pub id: ProjectId,
    pub name: String,
}

impl From<ProjectRecord> for NamedProject {
    fn from(record: ProjectRecord) -> Self {
        Self {
            id: record.id,
            name: record.name,
        }
    }
}

#[derive(Serialize)]
pub struct FolderStatus {
    pub local_id: String,
    pub root: String,
    pub state: BindingState,
    pub decided_by: Option<DecidedBy>,
    pub candidates: Vec<NamedProject>,
}

impl FolderStatus {
    fn read(registry: &ProjectRegistry<'_>, binding: Binding) -> Result<Self, ProjectsError> {
        let decision = binding.decision;
        let candidates = decision
            .candidates
            .into_iter()
            .map(|id| record(registry, id).map(Into::into))
            .collect::<Result<_, _>>()?;
        Ok(Self {
            local_id: binding.local_id,
            root: binding.root,
            state: decision.state,
            decided_by: decision.decided_by,
            candidates,
        })
    }
}

#[derive(Serialize)]
pub struct ProjectStatus {
    #[serde(flatten)]
    pub folder: FolderStatus,
    pub project: Option<NamedProject>,
    pub subpath: Subpath,
    pub confirmed: bool,
}

pub fn show(
    state: &StateDir,
    cwd: &Path,
    config: &ProjectsConfig,
) -> Result<ProjectStatus, ProjectsError> {
    let database = open(state)?;
    let registry = database.project_registry();
    let folder = Folder::of(cwd);
    let now = now_millis();
    sweep_registry(&registry, now)?;
    resolve(&database, state, &folder, GENERAL, config.auto_bind, now)?;
    registry.atomically(|registry| {
        let binding = registry
            .binding(&folder.local_id)?
            .ok_or(ProjectsError::NoStatus)?;
        let matched = bound_id(&binding).map(|id| folder.matched(id, binding.decision.decided_by));
        let project = matched
            .as_ref()
            .map(|m| record(registry, m.project).map(Into::into))
            .transpose()?;
        Ok(ProjectStatus {
            folder: FolderStatus::read(registry, binding)?,
            subpath: folder.subpath,
            confirmed: matched.is_some_and(|m| m.confirmed),
            project,
        })
    })
}

fn bound_id(binding: &Binding) -> Option<ProjectId> {
    binding.decision.project.filter(|_| {
        matches!(
            binding.decision.state,
            BindingState::Bound | BindingState::Stale
        )
    })
}

#[derive(Serialize)]
pub struct ListedProject {
    #[serde(flatten)]
    pub project: NamedProject,
    pub kind: ProjectKind,
    pub synced: bool,
    pub folders: Vec<FolderStatus>,
}

#[derive(Serialize)]
pub struct ProjectList {
    pub projects: Vec<ListedProject>,
    pub unresolved: Vec<FolderStatus>,
}

pub fn list(state: &StateDir) -> Result<ProjectList, ProjectsError> {
    let database = open(state)?;
    let registry = database.project_registry();
    sweep_registry(&registry, now_millis())?;
    registry.atomically(|registry| {
        let mut bound = BTreeMap::<ProjectId, Vec<FolderStatus>>::new();
        let mut unresolved = Vec::new();
        for binding in registry.bindings()? {
            if let Some(id) = bound_id(&binding) {
                bound
                    .entry(id)
                    .or_default()
                    .push(FolderStatus::read(registry, binding)?);
            } else if matches!(
                binding.decision.state,
                BindingState::Suggested | BindingState::Pending
            ) {
                unresolved.push(FolderStatus::read(registry, binding)?);
            }
        }
        let projects = registry
            .list()?
            .into_iter()
            .map(|record| ListedProject {
                folders: bound.remove(&record.id).unwrap_or_default(),
                kind: record.kind,
                synced: record.synced,
                project: record.into(),
            })
            .collect();
        Ok(ProjectList {
            projects,
            unresolved,
        })
    })
}

fn record(registry: &ProjectRegistry<'_>, id: ProjectId) -> Result<ProjectRecord, ProjectsError> {
    Ok(registry
        .get(id)?
        .ok_or(ProjectRegistryError::NotFound(id))?)
}

/// A canonical id (including a merged alias) takes precedence over a name.
pub fn lookup(state: &StateDir, selector: &str) -> Result<ProjectRecord, ProjectsError> {
    let database = open(state)?;
    let registry = database.project_registry();
    if let Ok(id) = selector.parse() {
        return record(&registry, id);
    }
    let mut projects = registry
        .list()?
        .into_iter()
        .filter(|record| record.name == selector);
    let first = projects
        .next()
        .ok_or_else(|| ProjectsError::UnknownName(selector.to_owned()))?;
    if let Some(second) = projects.next() {
        let ids = [first, second]
            .into_iter()
            .chain(projects)
            .map(|record| record.id.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(ProjectsError::AmbiguousName {
            name: selector.to_owned(),
            ids,
        });
    }
    Ok(first)
}

pub fn bind_named(
    state: &StateDir,
    cwd: &Path,
    selector: &str,
    force_marker: Option<bool>,
) -> Result<ProjectMatch, ProjectsError> {
    let id = lookup(state, selector)?.id;
    bind_with_marker(state, cwd, id, DecidedBy::Operator, force_marker)
}

pub fn rename(
    state: &StateDir,
    cwd: &Path,
    edit: ProjectEdit<'_>,
) -> Result<ProjectRecord, ProjectsError> {
    let database = open(state)?;
    let local_id = Folder::of(cwd).local_id;
    database.project_registry().atomically(|registry| {
        let id = registry
            .binding(&local_id)?
            .as_ref()
            .and_then(bound_id)
            .ok_or(ProjectsError::NotBound)?;
        let project = record(registry, id)?;
        Ok(registry.update(id, edit, project.revision)?)
    })
}

pub fn merge(state: &StateDir, from: ProjectId, into: ProjectId) -> Result<(), ProjectsError> {
    Ok(open(state)?.project_registry().merge(from, into)?)
}
