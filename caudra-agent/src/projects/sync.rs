//! A node's project registry merged into the one of the hub that manages
//! it, over a `projects` channel.
//!
//! The hub's registry is the authoritative one. A node keeps resolving its
//! folders on its own, offline too, and offers the hub each project it
//! issued that no hub holds yet, with the evidence that ties folders to it
//! and never a path. The hub matches each offer as a folder is matched: a
//! sole match makes the node's id an alias of the hub's project, and
//! anything else is adopted under the node's id, which an operator merges
//! later when [`HubProjects::review`] names candidates. The node then
//! reports every id it holds and each of its folders, which the hub keeps
//! to show, and the hub answers the aliases of those ids and the projects
//! they resolve to, again whenever either side changes. An operator's
//! binding of a node's folder travels to the node as a frame of its own.
//!
//! Every call blocks on the database, so callers keep them off async
//! executors.

use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

use caudra_files::scm::fingerprint::{Fingerprint, FingerprintKind};
use caudra_storage::project_identity::ProjectId;
use caudra_storage::project_registry::{
    Binding, BindingState, DecidedBy, Decision, Evidence, EvidenceKind, EvidenceRecord, LOCAL_NODE,
    NodeBinding, ProjectKind, ProjectRecord, ProjectRegistry, ProjectRegistryError,
};
use caudra_storage::sessions::{SessionDatabase, SessionError};
use caudra_storage::{StateClass, StateDir};
use event_listener::{Event, EventListener};
use futures_lite::io::{self, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::{debug, info};

use super::matching::{Verdict, decide, evidence};
use super::{ADOPTED_REVISION, MARKER_ISSUER, bound, open, refused};

/// What a `projects` channel's frames speak. Either side closes a channel
/// whose hello or welcome names another.
pub const PROJECTS_SYNC_VERSION: u64 = 1;
/// The most bytes one frame carries.
pub const MAX_PROJECTS_FRAME: usize = 8 * 1024 * 1024;
/// How many projects one offer carries at most.
pub const MAX_OFFERED: usize = 256;
/// How many pieces of evidence one offered project carries at most.
pub const MAX_EVIDENCE: usize = 256;
/// How many ids, folders, aliases or projects one frame names at most.
pub const MAX_LISTED: usize = 10_000;
/// How many of a folder's candidates a report carries.
const MAX_CANDIDATES: usize = 16;
const LENGTH_BYTES: usize = 4;
const CLOSED_INSIDE: &str = "the projects channel closed inside a frame";
const TOO_MANY: &str = "a projects frame names more than the other side takes";
const OTHER_VERSION: &str = "the other side speaks another version of project sync";
const OUT_OF_TURN: &str = "a projects frame came out of turn";

/// Moves each time this process changes the hub's registry for its nodes.
static CHANGED: Event = Event::new();

/// Resolves once this process next changes the hub's registry, as an
/// operator's merge, rename or delete does.
pub fn changed() -> EventListener {
    CHANGED.listen()
}

/// Wakes every `projects` channel of this process to send its node what
/// changed in the hub's registry.
pub fn tell_changed() {
    CHANGED.notify(usize::MAX);
}

#[derive(Debug, Error)]
pub enum ProjectsSyncError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("projects frame is not valid: {0}")]
    Json(#[from] serde_json::Error),
    #[error("projects frame of {0} bytes is empty or too large")]
    Length(usize),
    #[error("{0}")]
    Protocol(&'static str),
    #[error(transparent)]
    Registry(#[from] ProjectRegistryError),
    #[error(transparent)]
    Storage(#[from] SessionError),
}

impl ProjectsSyncError {
    /// Whether the other side broke the channel's protocol, rather than
    /// the channel or this side's storage failing.
    pub fn broke_protocol(&self) -> bool {
        matches!(self, Self::Json(_) | Self::Length(_) | Self::Protocol(_))
    }
}

/// A project as a hub's registry holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncedProject {
    pub id: ProjectId,
    pub name: String,
    pub description: String,
    pub kind: ProjectKind,
    pub created_ms: u64,
    pub revision: u64,
}

impl SyncedProject {
    fn record(&self, issued_by: &str, synced: bool) -> ProjectRecord {
        ProjectRecord {
            id: self.id,
            name: self.name.clone(),
            description: self.description.clone(),
            kind: self.kind,
            issued_by: issued_by.to_owned(),
            created_ms: self.created_ms,
            revision: self.revision,
            synced,
        }
    }
}

impl From<ProjectRecord> for SyncedProject {
    fn from(record: ProjectRecord) -> Self {
        Self {
            id: record.id,
            name: record.name,
            description: record.description,
            kind: record.kind,
            created_ms: record.created_ms,
            revision: record.revision,
        }
    }
}

/// One piece of evidence as a frame carries it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Clue {
    pub kind: EvidenceKind,
    pub value: String,
}

impl From<&Clue> for Evidence {
    fn from(clue: &Clue) -> Self {
        Self {
            kind: clue.kind,
            value: clue.value.clone(),
        }
    }
}

/// A project a node issued, with what ties its folders to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Offered {
    pub project: SyncedProject,
    pub evidence: Vec<Clue>,
    /// Whether a folder of the node's own user is bound to it. The hub
    /// never merges an untrusted project on evidence alone.
    pub trusted: bool,
}

/// One of a node's folders, as the hub shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReportedFolder {
    pub local_id: String,
    pub state: BindingState,
    pub project: Option<ProjectId>,
    pub decided_by: Option<DecidedBy>,
    pub candidates: Vec<ProjectId>,
    /// The folder's name, never its path.
    pub display_path: String,
}

impl ReportedFolder {
    /// The folder as the hub stores it, `None` when its state and project
    /// contradict each other.
    fn node_binding(&self, node: &str, now: u64) -> Option<NodeBinding> {
        let valid = match self.state {
            BindingState::Bound => self.project.is_some() && self.decided_by.is_some(),
            BindingState::Stale => self.project.is_some(),
            BindingState::Suggested | BindingState::Pending => self.project.is_none(),
            BindingState::Refused | BindingState::Absent => true,
        };
        valid.then(|| NodeBinding {
            node: node.to_owned(),
            local_id: self.local_id.clone(),
            decision: Decision {
                state: self.state,
                project: self.project,
                decided_by: self.decided_by,
                candidates: self.candidates.clone(),
            },
            display_path: self.display_path.clone(),
            updated_ms: now,
        })
    }
}

impl From<Binding> for ReportedFolder {
    fn from(binding: Binding) -> Self {
        let mut candidates = binding.decision.candidates;
        candidates.truncate(MAX_CANDIDATES);
        Self {
            display_path: Path::new(&binding.root)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            local_id: binding.local_id,
            state: binding.decision.state,
            project: binding.decision.project,
            decided_by: binding.decision.decided_by,
            candidates,
        }
    }
}

/// One frame of a `projects` channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProjectsFrame {
    /// Node, first: the version of project sync it speaks.
    Hello { v: u64 },
    /// Hub: the version it speaks.
    Welcome { v: u64 },
    /// Node: projects it issued that no hub holds yet.
    Offer { projects: Vec<Offered> },
    /// Hub: offered project `from` is `project` in its registry, which the
    /// node merges it into.
    Alias {
        from: ProjectId,
        project: SyncedProject,
    },
    /// Hub: it took offered project `id` under that id.
    Adopted { id: ProjectId },
    /// Node: every id it holds and each of its folders, in place of what
    /// it reported before.
    Report {
        held: Vec<ProjectId>,
        folders: Vec<ReportedFolder>,
    },
    /// Hub: the aliases of the ids the node reported, and the projects
    /// they and its folders resolve to.
    Registry {
        aliases: Vec<(ProjectId, ProjectId)>,
        projects: Vec<SyncedProject>,
    },
    /// Hub: its operator bound the node's folder `local_id` to `project`.
    Bind {
        local_id: String,
        project: SyncedProject,
    },
    /// Hub: its operator refused every project for the node's folder.
    Unbind { local_id: String },
}

/// Refuses a hello or welcome that names another version.
pub fn same_version(v: u64) -> Result<(), ProjectsSyncError> {
    match v == PROJECTS_SYNC_VERSION {
        true => Ok(()),
        false => Err(ProjectsSyncError::Protocol(OTHER_VERSION)),
    }
}

/// Reads the next frame, `None` once the channel ends. A frame over
/// [`MAX_PROJECTS_FRAME`] is read past and answered as
/// [`ProjectsSyncError::Length`], so the next frame reads whole.
pub async fn read_frame(
    reader: &mut (impl AsyncRead + Unpin),
) -> Result<Option<ProjectsFrame>, ProjectsSyncError> {
    let mut length = [0; LENGTH_BYTES];
    if reader.read(&mut length[..1]).await? == 0 {
        return Ok(None);
    }
    reader.read_exact(&mut length[1..]).await?;
    let length = u32::from_be_bytes(length) as usize;
    if length == 0 || length > MAX_PROJECTS_FRAME {
        let skipped = io::copy(reader.take(length as u64), &mut io::sink()).await?;
        if skipped < length as u64 {
            return Err(ProjectsSyncError::Protocol(CLOSED_INSIDE));
        }
        return Err(ProjectsSyncError::Length(length));
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).await.map_err(|error| {
        if error.kind() == ErrorKind::UnexpectedEof {
            ProjectsSyncError::Protocol(CLOSED_INSIDE)
        } else {
            error.into()
        }
    })?;
    Ok(Some(serde_json::from_slice(&body)?))
}

/// Writes `frame`, refused as [`ProjectsSyncError::Length`] before anything
/// is written when it is over [`MAX_PROJECTS_FRAME`].
pub async fn write_frame(
    writer: &mut (impl AsyncWrite + Unpin),
    frame: &ProjectsFrame,
) -> Result<(), ProjectsSyncError> {
    let body = serde_json::to_vec(frame)?;
    let length = u32::try_from(body.len())
        .ok()
        .filter(|length| *length as usize <= MAX_PROJECTS_FRAME)
        .ok_or(ProjectsSyncError::Length(body.len()))?;
    let mut framed = Vec::with_capacity(LENGTH_BYTES + body.len());
    framed.extend_from_slice(&length.to_be_bytes());
    framed.extend_from_slice(&body);
    writer.write_all(&framed).await?;
    writer.flush().await?;
    Ok(())
}

/// The hub's registry, as its nodes' channels change and read it.
pub struct HubProjects {
    database: Mutex<SessionDatabase>,
}

impl HubProjects {
    pub fn open(state: &StateDir) -> Result<Self, ProjectsSyncError> {
        Ok(Self {
            database: Mutex::new(open(state)?),
        })
    }

    fn database(&self) -> MutexGuard<'_, SessionDatabase> {
        self.database.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Merges each project node `node` offered into the registry, and
    /// answers for each the id it resolves to now.
    pub fn offer(
        &self,
        node: &str,
        offered: &[Offered],
        now: u64,
    ) -> Result<Vec<ProjectsFrame>, ProjectsSyncError> {
        if offered.len() > MAX_OFFERED
            || offered
                .iter()
                .any(|offered| offered.evidence.len() > MAX_EVIDENCE)
        {
            return Err(ProjectsSyncError::Protocol(TOO_MANY));
        }
        let database = self.database();
        let registry = database.project_registry();
        Ok(offered
            .iter()
            .map(|offered| {
                registry.atomically(|registry| merge_offered(registry, node, offered, now))
            })
            .collect::<Result<_, ProjectRegistryError>>()?)
    }

    /// Keeps the folders node `node` reported in place of those before, and
    /// answers what it is sent of the registry.
    pub fn report(
        &self,
        node: &str,
        held: &[ProjectId],
        folders: &[ReportedFolder],
        now: u64,
    ) -> Result<ProjectsFrame, ProjectsSyncError> {
        if held.len() > MAX_LISTED || folders.len() > MAX_LISTED {
            return Err(ProjectsSyncError::Protocol(TOO_MANY));
        }
        let database = self.database();
        let registry = database.project_registry();
        registry.atomically(|registry| {
            registry.drop_node(node)?;
            for folder in folders {
                match folder.node_binding(node, now) {
                    Some(binding) => registry.upsert_node_binding(&binding)?,
                    None => debug!(
                        node,
                        local_id = folder.local_id,
                        state = folder.state.as_str(),
                        "skipped a reported folder whose state names no project"
                    ),
                }
            }
            Ok::<_, ProjectRegistryError>(())
        })?;
        registry_frame(&registry, held, folders)
    }

    /// What a node that reported `held` and `folders` is sent of the
    /// registry: the aliases of those ids, and the projects they resolve to.
    pub fn registry(
        &self,
        held: &[ProjectId],
        folders: &[ReportedFolder],
    ) -> Result<ProjectsFrame, ProjectsSyncError> {
        registry_frame(&self.database().project_registry(), held, folders)
    }

    /// The operator's binding of a node's folder `local_id` to `project`,
    /// for the node's channel to send.
    pub fn bind(
        &self,
        local_id: &str,
        project: ProjectId,
    ) -> Result<ProjectsFrame, ProjectsSyncError> {
        let record = self
            .database()
            .project_registry()
            .get(project)?
            .ok_or(ProjectRegistryError::NotFound(project))?;
        Ok(ProjectsFrame::Bind {
            local_id: local_id.to_owned(),
            project: record.into(),
        })
    }

    /// The projects an operator may merge `project` into: those its
    /// evidence binds or suggests, as it would a folder's.
    pub fn review(&self, project: ProjectId) -> Result<Vec<ProjectId>, ProjectsSyncError> {
        let database = self.database();
        let registry = database.project_registry();
        Ok(match registry.get(project)? {
            Some(record) => merge_candidates(&registry, &record)?,
            None => Vec::new(),
        })
    }
}

/// The projects `record`'s evidence binds or suggests, which an operator
/// may merge it into.
pub(super) fn merge_candidates(
    registry: &ProjectRegistry<'_>,
    record: &ProjectRecord,
) -> Result<Vec<ProjectId>, ProjectRegistryError> {
    let evidence = distinct(registry.evidence(record.id)?);
    let mut matches = registry.matches(&evidence)?;
    matches.remove(&record.id);
    Ok(
        match decide(
            &fingerprint_of(record.kind, &evidence, true),
            &matches,
            true,
        ) {
            Verdict::Bind(project) => vec![project],
            Verdict::Suggest(candidates) => candidates,
            Verdict::Create | Verdict::Unbound => Vec::new(),
        },
    )
}

/// Forgets every folder and every piece of evidence node `node` reported to
/// the hub at `state`, as its revocation or removal does, keeping the
/// projects, without creating a database where there is none.
pub fn forget_node(state: &StateDir, node: &str) -> Result<usize, ProjectsSyncError> {
    let state = state.for_class(StateClass::Persistent);
    match SessionDatabase::open_existing_state(&state)? {
        Some(database) => Ok(database.project_registry().atomically(|registry| {
            registry.drop_node_evidence(node)?;
            registry.drop_node(node)
        })?),
        None => Ok(0),
    }
}

/// Merges one offered project: an id the registry knows resolves as it
/// does, a sole trusted match takes the id as its alias, and anything else
/// is adopted under it at its first revision. The evidence is recorded as
/// `node`'s, for a known id only when `node` issued it.
fn merge_offered(
    registry: &ProjectRegistry<'_>,
    node: &str,
    offered: &Offered,
    now: u64,
) -> Result<ProjectsFrame, ProjectRegistryError> {
    let id = offered.project.id;
    let evidence: Vec<Evidence> = offered.evidence.iter().map(Evidence::from).collect();
    let (project, vouches) = match registry.get(id)? {
        Some(known) => (known.id, known.issued_by == node),
        None => {
            let fingerprint = fingerprint_of(offered.project.kind, &evidence, offered.trusted);
            let project = match decide(&fingerprint, &registry.matches(&evidence)?, true) {
                Verdict::Bind(project) => {
                    registry.add_alias(id, project)?;
                    project
                }
                _ => {
                    registry.insert(&ProjectRecord {
                        revision: ADOPTED_REVISION,
                        ..offered.project.record(node, false)
                    })?;
                    id
                }
            };
            (project, true)
        }
    };
    match vouches {
        true => registry.record_evidence(project, node, &evidence, now)?,
        false => debug!(
            node,
            offered = %id,
            %project,
            "ignored the evidence a node offered for a project it did not issue"
        ),
    }
    info!(node, offered = %id, %project, trusted = offered.trusted, "merged a node's project");
    if project == id {
        return Ok(ProjectsFrame::Adopted { id });
    }
    let record = registry
        .get(project)?
        .ok_or(ProjectRegistryError::NotFound(project))?;
    Ok(ProjectsFrame::Alias {
        from: id,
        project: record.into(),
    })
}

fn registry_frame(
    registry: &ProjectRegistry<'_>,
    held: &[ProjectId],
    folders: &[ReportedFolder],
) -> Result<ProjectsFrame, ProjectsSyncError> {
    let named: BTreeSet<ProjectId> = held
        .iter()
        .copied()
        .chain(folders.iter().flat_map(|folder| {
            folder
                .project
                .into_iter()
                .chain(folder.candidates.iter().copied())
        }))
        .collect();
    let mut projects = BTreeMap::new();
    for id in &named {
        if let Some(record) = registry.get(*id)? {
            projects
                .entry(record.id)
                .or_insert_with(|| SyncedProject::from(record));
        }
    }
    let aliases = registry
        .aliases()?
        .into_iter()
        .filter(|(alias, project)| named.contains(alias) || named.contains(project))
        .take(MAX_LISTED)
        .collect();
    Ok(ProjectsFrame::Registry {
        aliases,
        projects: projects.into_values().take(MAX_LISTED).collect(),
    })
}

/// The fingerprint a folder offering `evidence` would have, for matching.
fn fingerprint_of(kind: ProjectKind, evidence: &[Evidence], trusted: bool) -> Fingerprint {
    let of_kind = |kind: EvidenceKind| -> BTreeSet<String> {
        evidence
            .iter()
            .filter(|item| item.kind == kind)
            .map(|item| item.value.clone())
            .collect()
    };
    let roots = of_kind(EvidenceKind::Root);
    Fingerprint {
        kind: match kind {
            ProjectKind::Git => FingerprintKind::Git,
            ProjectKind::Folder => FingerprintKind::Folder,
        },
        remotes: of_kind(EvidenceKind::Remote),
        preferred_remote: None,
        roots: (!roots.is_empty()).then_some(roots),
        trusted,
        name: of_kind(EvidenceKind::Name)
            .into_iter()
            .next()
            .unwrap_or_default(),
        packages: of_kind(EvidenceKind::Package),
    }
}

/// Each piece of evidence once, whichever nodes reported it.
fn distinct(records: impl IntoIterator<Item = EvidenceRecord>) -> Vec<Evidence> {
    let mut evidence: Vec<Evidence> = records.into_iter().map(|record| record.evidence).collect();
    evidence.dedup();
    evidence
}

/// A node's registry, as its channel to the hub that manages it changes
/// and reads it.
pub struct NodeProjects {
    /// The managing hub's id, the issuer of every project taken from it.
    hub: String,
    database: Mutex<SessionDatabase>,
}

impl NodeProjects {
    pub fn open(state: &StateDir, hub: String) -> Result<Self, ProjectsSyncError> {
        Ok(Self {
            hub,
            database: Mutex::new(open(state)?),
        })
    }

    fn database(&self) -> MutexGuard<'_, SessionDatabase> {
        self.database.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// One offer's worth of the projects issued here that no hub holds yet,
    /// those in `skip` left out, with only the evidence this machine saw,
    /// remotes and roots first. A project another node offered this
    /// machine stays here, with that node's evidence.
    pub fn offer(&self, skip: &BTreeSet<ProjectId>) -> Result<Vec<Offered>, ProjectsSyncError> {
        let database = self.database();
        let registry = database.project_registry();
        let unsynced: Vec<ProjectRecord> = registry
            .unsynced()?
            .into_iter()
            .filter(|record| issued_here(record) && !skip.contains(&record.id))
            .take(MAX_OFFERED)
            .collect();
        if unsynced.is_empty() {
            return Ok(Vec::new());
        }
        let trusted = trusted_projects(&registry)?;
        unsynced
            .into_iter()
            .map(|record| {
                let mut evidence = distinct(
                    registry
                        .evidence(record.id)?
                        .into_iter()
                        .filter(|item| item.node == LOCAL_NODE),
                );
                evidence.sort_by_key(|item| {
                    !matches!(item.kind, EvidenceKind::Remote | EvidenceKind::Root)
                });
                evidence.truncate(MAX_EVIDENCE);
                Ok(Offered {
                    trusted: trusted.contains(&record.id),
                    evidence: evidence
                        .into_iter()
                        .map(|item| Clue {
                            kind: item.kind,
                            value: item.value,
                        })
                        .collect(),
                    project: record.into(),
                })
            })
            .collect()
    }

    /// Every id held here and each folder, for the hub.
    pub fn report(&self) -> Result<ProjectsFrame, ProjectsSyncError> {
        let database = self.database();
        let registry = database.project_registry();
        Ok(ProjectsFrame::Report {
            held: registry
                .list()?
                .into_iter()
                .map(|record| record.id)
                .take(MAX_LISTED)
                .collect(),
            folders: registry
                .bindings()?
                .into_iter()
                .take(MAX_LISTED)
                .map(ReportedFolder::from)
                .collect(),
        })
    }

    /// Applies a frame from the hub, answering the offered project it
    /// settled, if any.
    pub fn take(
        &self,
        frame: ProjectsFrame,
        now: u64,
    ) -> Result<Option<ProjectId>, ProjectsSyncError> {
        let database = self.database();
        let registry = database.project_registry();
        match frame {
            ProjectsFrame::Alias { from, project } => {
                registry.atomically(|registry| {
                    keep(registry, &self.hub, &project)?;
                    registry.add_alias(from, project.id)
                })?;
                Ok(Some(from))
            }
            ProjectsFrame::Adopted { id } => {
                registry.mark_synced(id)?;
                Ok(Some(id))
            }
            ProjectsFrame::Registry { aliases, projects } => {
                if aliases.len() > MAX_LISTED || projects.len() > MAX_LISTED {
                    return Err(ProjectsSyncError::Protocol(TOO_MANY));
                }
                registry.atomically(|registry| {
                    for project in &projects {
                        keep(registry, &self.hub, project)?;
                    }
                    for (alias, project) in aliases {
                        if registry.get(project)?.is_some()
                            && registry.canonical(alias)? != registry.canonical(project)?
                        {
                            registry.add_alias(alias, project)?;
                        }
                    }
                    Ok::<_, ProjectRegistryError>(())
                })?;
                Ok(None)
            }
            ProjectsFrame::Bind { local_id, project } => {
                let found = registry.atomically(|registry| {
                    let Some(binding) = registry.binding(&local_id)? else {
                        return Ok(false);
                    };
                    keep(registry, &self.hub, &project)?;
                    let project = registry.canonical(project.id)?;
                    if let Ok(fingerprint) = serde_json::from_str(&binding.fingerprint) {
                        registry.record_evidence(
                            project,
                            LOCAL_NODE,
                            &evidence(&fingerprint),
                            now,
                        )?;
                    }
                    registry.set_state(&local_id, &bound(project, DecidedBy::Operator), now)
                })?;
                if !found {
                    debug!(local_id, "the hub bound a folder this node does not have");
                }
                Ok(None)
            }
            ProjectsFrame::Unbind { local_id } => {
                if !registry.set_state(&local_id, &refused(), now)? {
                    debug!(local_id, "the hub unbound a folder this node does not have");
                }
                Ok(None)
            }
            _ => Err(ProjectsSyncError::Protocol(OUT_OF_TURN)),
        }
    }
}

/// Stores the hub's `project` as part of the hub's registry, its name,
/// description, kind and revision replacing any edit made here.
fn keep(
    registry: &ProjectRegistry<'_>,
    hub: &str,
    project: &SyncedProject,
) -> Result<(), ProjectRegistryError> {
    registry.take(&project.record(hub, true))?;
    if registry.canonical(project.id)? == project.id {
        registry.mark_synced(project.id)?;
    }
    Ok(())
}

/// Whether this machine issued `record`, itself or from a checkout's marker.
fn issued_here(record: &ProjectRecord) -> bool {
    [LOCAL_NODE, MARKER_ISSUER].contains(&record.issued_by.as_str())
}

/// The projects a folder of this machine's own user is bound to.
fn trusted_projects(
    registry: &ProjectRegistry<'_>,
) -> Result<BTreeSet<ProjectId>, ProjectRegistryError> {
    Ok(registry
        .bindings()?
        .into_iter()
        .filter(|binding| {
            serde_json::from_str::<Fingerprint>(&binding.fingerprint)
                .is_ok_and(|fingerprint| fingerprint.trusted)
        })
        .filter_map(|binding| match binding.decision.state {
            BindingState::Bound | BindingState::Stale => binding.decision.project,
            _ => None,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use caudra_storage::project_identity::ProjectResolver;
    use caudra_storage::project_registry::ProjectEdit;
    use caudra_storage::projects::local_project_id;
    use futures_lite::future::block_on;
    use futures_lite::io::Cursor;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::super::resolve::Resolver;
    use super::*;

    const HUB: &str = "hub";
    const NODE_A: &str = "node_a";
    const NODE_B: &str = "node_b";
    const FIRST: &str = "first";
    const SECOND: &str = "second";
    const REMOTE: &str = "github.com/owner/repo";
    const OTHER_REMOTE: &str = "github.com/owner/other";
    /// Each remote's history starts at a root commit of its own.
    const ROOT_PREFIX: &str = "root-of-";
    const NAME: &str = "repo";
    const NOW: u64 = 1_000_000;
    const NOT_A_REPORT: &str = "a node reports with a report frame";
    const PACKAGE: &str = "cargo:repo";
    const FAR_REVISION: u64 = i64::MAX as u64;
    const NODE_NAME: &str = "renamed-on-the-node";
    const HUB_NAME: &str = "renamed-on-the-hub";
    const ISSUER_ONLY: &str = "the hub must take evidence for a known project only from its issuer";
    const FORGOTTEN: &str = "a forgotten node's evidence must leave the hub";
    const ISSUED_HERE: &str = "a node must offer only its own projects with its own evidence";
    const HUB_WINS: &str = "the hub's record must replace a node's edit of the hub's project";

    struct Fixture {
        _temp: TempDir,
        base: PathBuf,
        hub_state: StateDir,
        hub: HubProjects,
    }

    impl Fixture {
        fn new() -> Self {
            let temp = TempDir::new().unwrap();
            let base = temp.path().canonicalize().unwrap();
            let hub_state = StateDir::from_path(base.join(HUB));
            Self {
                hub: HubProjects::open(&hub_state).unwrap(),
                hub_state,
                base,
                _temp: temp,
            }
        }

        fn state(&self, node: &str) -> StateDir {
            StateDir::from_path(self.base.join(node))
        }

        fn node(&self, node: &str) -> NodeProjects {
            NodeProjects::open(&self.state(node), HUB.to_owned()).unwrap()
        }

        fn folder(&self, node: &str, name: &str) -> PathBuf {
            let path = self.base.join(format!("{node}-{name}"));
            fs::create_dir_all(&path).unwrap();
            path
        }

        fn hub_project(&self, remote: &str) -> ProjectId {
            project_with(&self.hub_state, remote)
        }

        /// A project issued on `node` with `remote`, which its folder `name`
        /// is bound to.
        fn node_project(&self, node: &str, name: &str, remote: &str, trusted: bool) -> ProjectId {
            let project = project_with(&self.state(node), remote);
            let decision = bound(project, DecidedBy::Auto);
            store_binding(
                &self.state(node),
                &self.folder(node, name),
                remote,
                trusted,
                decision,
            );
            project
        }
    }

    fn fingerprint(remote: &str, trusted: bool) -> Fingerprint {
        Fingerprint {
            kind: FingerprintKind::Git,
            remotes: BTreeSet::from([remote.to_owned()]),
            preferred_remote: None,
            roots: Some(BTreeSet::from([format!("{ROOT_PREFIX}{remote}")])),
            trusted,
            name: NAME.to_owned(),
            packages: BTreeSet::new(),
        }
    }

    fn project_with(state: &StateDir, remote: &str) -> ProjectId {
        let database = open(state).unwrap();
        let registry = database.project_registry();
        let project = registry
            .create(NAME, ProjectKind::Git, LOCAL_NODE, false)
            .unwrap()
            .id;
        registry
            .record_evidence(
                project,
                LOCAL_NODE,
                &evidence(&fingerprint(remote, true)),
                NOW,
            )
            .unwrap();
        project
    }

    fn store_binding(
        state: &StateDir,
        folder: &Path,
        remote: &str,
        trusted: bool,
        decision: Decision,
    ) {
        open(state)
            .unwrap()
            .project_registry()
            .upsert_binding(&Binding {
                local_id: local_project_id(folder),
                decision,
                fingerprint: serde_json::to_string(&fingerprint(remote, trusted)).unwrap(),
                root: folder.to_string_lossy().into_owned(),
                fingerprinted_ms: NOW,
                bound_ms: Some(NOW),
                last_seen_ms: NOW,
            })
            .unwrap();
    }

    /// Runs what a channel opening does: the node offers, takes each
    /// answer, reports, and takes the registry the hub answers.
    fn link(hub: &HubProjects, id: &str, node: &NodeProjects) {
        let offered = node.offer(&BTreeSet::new()).unwrap();
        for answer in hub.offer(id, &offered, NOW).unwrap() {
            node.take(answer, NOW).unwrap();
        }
        let ProjectsFrame::Report { held, folders } = node.report().unwrap() else {
            panic!("{NOT_A_REPORT}");
        };
        node.take(hub.report(id, &held, &folders, NOW).unwrap(), NOW)
            .unwrap();
    }

    fn canonical(state: &StateDir, project: ProjectId) -> ProjectId {
        open(state)
            .unwrap()
            .project_registry()
            .canonical(project)
            .unwrap()
    }

    #[test]
    fn a_sole_match_on_the_hub_takes_the_nodes_project_and_its_folders() {
        let fixture = Fixture::new();
        let hub_project = fixture.hub_project(REMOTE);
        let local = fixture.node_project(NODE_A, FIRST, REMOTE, true);
        let folder = fixture.folder(NODE_A, FIRST);

        link(&fixture.hub, NODE_A, &fixture.node(NODE_A));

        let state = fixture.state(NODE_A);
        let database = open(&state).unwrap();
        let registry = database.project_registry();
        assert_eq!(registry.canonical(local).unwrap(), hub_project);
        assert!(Resolver::new(state.clone(), true).same_project(&local, &hub_project));
        assert_eq!(
            registry
                .binding(&local_project_id(&folder))
                .unwrap()
                .unwrap()
                .decision
                .project,
            Some(hub_project)
        );
        assert!(registry.unsynced().unwrap().is_empty());
        let hub_database = open(&fixture.hub_state).unwrap();
        let hub_registry = hub_database.project_registry();
        assert_eq!(hub_registry.canonical(local).unwrap(), hub_project);
        let [reported] = hub_registry
            .node_bindings(Some(NODE_A))
            .unwrap()
            .try_into()
            .unwrap();
        assert_eq!(
            (reported.decision.project, reported.display_path),
            (Some(hub_project), format!("{NODE_A}-{FIRST}"))
        );
    }

    #[test]
    fn an_unmatched_project_is_adopted_under_its_own_id() {
        let fixture = Fixture::new();
        fixture.hub_project(REMOTE);
        let local = fixture.node_project(NODE_A, FIRST, OTHER_REMOTE, true);

        link(&fixture.hub, NODE_A, &fixture.node(NODE_A));

        let adopted = open(&fixture.hub_state)
            .unwrap()
            .project_registry()
            .get(local)
            .unwrap()
            .unwrap();
        assert_eq!(adopted.issued_by, NODE_A);
        let node_database = open(&fixture.state(NODE_A)).unwrap();
        let node_registry = node_database.project_registry();
        assert_eq!(node_registry.canonical(local).unwrap(), local);
        assert!(node_registry.unsynced().unwrap().is_empty());
        assert!(fixture.hub.review(local).unwrap().is_empty());
    }

    /// A match the hub may not take alone, as several equal ones or one of
    /// a folder another user owns, is adopted and left to the operator.
    #[test_case(2, true ; "ambiguous")]
    #[test_case(1, false ; "untrusted")]
    fn an_uncertain_match_is_adopted_for_review(matching: usize, trusted: bool) {
        let fixture = Fixture::new();
        let mut candidates: Vec<ProjectId> =
            (0..matching).map(|_| fixture.hub_project(REMOTE)).collect();
        let local = fixture.node_project(NODE_A, FIRST, REMOTE, trusted);

        link(&fixture.hub, NODE_A, &fixture.node(NODE_A));

        candidates.sort();
        assert_eq!(canonical(&fixture.state(NODE_A), local), local);
        assert_eq!(canonical(&fixture.hub_state, local), local);
        assert_eq!(fixture.hub.review(local).unwrap(), candidates);
    }

    #[test]
    fn a_merge_on_the_hub_reaches_every_node_holding_the_project() {
        let fixture = Fixture::new();
        let (first, second) = (fixture.node(NODE_A), fixture.node(NODE_B));
        let first_local = fixture.node_project(NODE_A, FIRST, REMOTE, true);
        link(&fixture.hub, NODE_A, &first);
        let second_local = fixture.node_project(NODE_B, SECOND, REMOTE, true);
        link(&fixture.hub, NODE_B, &second);
        assert_eq!(canonical(&fixture.state(NODE_B), second_local), first_local);
        let kept = fixture.hub_project(OTHER_REMOTE);

        open(&fixture.hub_state)
            .unwrap()
            .project_registry()
            .merge(first_local, kept)
            .unwrap();
        link(&fixture.hub, NODE_A, &first);
        link(&fixture.hub, NODE_B, &second);

        for (node, local) in [(NODE_A, first_local), (NODE_B, second_local)] {
            let state = fixture.state(node);
            assert_eq!(canonical(&state, local), kept, "{node}");
            let record = open(&state)
                .unwrap()
                .project_registry()
                .get(kept)
                .unwrap()
                .unwrap();
            assert!(record.synced, "{node}");
        }
    }

    #[test]
    fn an_operators_binding_from_the_hub_is_confirmed_and_an_unbinding_refuses() {
        let fixture = Fixture::new();
        let project = fixture.hub_project(REMOTE);
        let folder = fixture.folder(NODE_A, FIRST);
        let pending = Decision {
            state: BindingState::Pending,
            project: None,
            decided_by: None,
            candidates: Vec::new(),
        };
        let state = fixture.state(NODE_A);
        store_binding(&state, &folder, REMOTE, true, pending);
        let node = fixture.node(NODE_A);
        let local_id = local_project_id(&folder);
        let resolver = Resolver::new(state.clone(), true);

        node.take(fixture.hub.bind(&local_id, project).unwrap(), NOW)
            .unwrap();
        let bound = resolver.project_at(&folder, NOW).unwrap();
        node.take(ProjectsFrame::Unbind { local_id }, NOW).unwrap();
        let unbound = resolver.project_at(&folder, NOW);

        assert_eq!((bound.project, bound.confirmed), (project, true));
        assert_eq!(unbound, None);
        let decision = fixture.node(NODE_A).report().unwrap();
        let ProjectsFrame::Report { folders, .. } = decision else {
            panic!("{NOT_A_REPORT}");
        };
        assert_eq!(
            (folders[0].state, folders[0].decided_by),
            (BindingState::Refused, Some(DecidedBy::Operator))
        );
    }

    fn sole_offer(node: &NodeProjects) -> [Offered; 1] {
        node.offer(&BTreeSet::new()).unwrap().try_into().unwrap()
    }

    #[test_case(NODE_A, true ; "issuer")]
    #[test_case(NODE_B, false ; "another_node")]
    fn evidence_for_a_known_project_counts_only_from_its_issuer(offerer: &str, counted: bool) {
        let fixture = Fixture::new();
        let local = fixture.node_project(NODE_A, FIRST, OTHER_REMOTE, true);
        let node = fixture.node(NODE_A);
        let [offered] = sole_offer(&node);
        link(&fixture.hub, NODE_A, &node);
        let again = Offered {
            evidence: vec![Clue {
                kind: EvidenceKind::Package,
                value: PACKAGE.to_owned(),
            }],
            ..offered
        };

        let answers = fixture.hub.offer(offerer, &[again], NOW).unwrap();

        assert_eq!(answers, [ProjectsFrame::Adopted { id: local }]);
        let recorded = open(&fixture.hub_state)
            .unwrap()
            .project_registry()
            .evidence(local)
            .unwrap()
            .iter()
            .any(|record| record.node == offerer && record.evidence.value == PACKAGE);
        assert_eq!(recorded, counted, "{ISSUER_ONLY}");
    }

    #[test]
    fn an_adopted_project_starts_at_its_first_revision() {
        let fixture = Fixture::new();
        let local = fixture.node_project(NODE_A, FIRST, OTHER_REMOTE, true);
        let [offered] = sole_offer(&fixture.node(NODE_A));
        let far = Offered {
            project: SyncedProject {
                revision: FAR_REVISION,
                ..offered.project.clone()
            },
            ..offered
        };

        fixture.hub.offer(NODE_A, &[far], NOW).unwrap();

        let adopted = open(&fixture.hub_state)
            .unwrap()
            .project_registry()
            .get(local)
            .unwrap()
            .unwrap();
        assert_eq!(adopted.revision, ADOPTED_REVISION);
    }

    #[test]
    fn forgetting_a_node_drops_its_evidence_and_keeps_its_projects() {
        let fixture = Fixture::new();
        let local = fixture.node_project(NODE_A, FIRST, OTHER_REMOTE, true);
        link(&fixture.hub, NODE_A, &fixture.node(NODE_A));

        forget_node(&fixture.hub_state, NODE_A).unwrap();

        let database = open(&fixture.hub_state).unwrap();
        let registry = database.project_registry();
        assert!(registry.evidence(local).unwrap().is_empty(), "{FORGOTTEN}");
        assert!(registry.get(local).unwrap().is_some());
    }

    #[test]
    fn a_node_offers_only_what_it_issued_with_its_own_evidence() {
        let fixture = Fixture::new();
        let own = fixture.node_project(NODE_A, FIRST, REMOTE, true);
        let state = fixture.state(NODE_A);
        let database = open(&state).unwrap();
        let registry = database.project_registry();
        let package = [Evidence {
            kind: EvidenceKind::Package,
            value: PACKAGE.to_owned(),
        }];
        registry
            .record_evidence(own, NODE_B, &package, NOW)
            .unwrap();
        let marked = registry
            .create(NAME, ProjectKind::Git, MARKER_ISSUER, false)
            .unwrap()
            .id;
        let foreign = registry
            .create(NAME, ProjectKind::Git, NODE_B, false)
            .unwrap()
            .id;
        registry
            .record_evidence(foreign, NODE_B, &package, NOW)
            .unwrap();

        let offered = fixture.node(NODE_A).offer(&BTreeSet::new()).unwrap();

        let mut ids: Vec<ProjectId> = offered.iter().map(|item| item.project.id).collect();
        ids.sort();
        let mut expected = vec![own, marked];
        expected.sort();
        assert_eq!(ids, expected, "{ISSUED_HERE}");
        assert!(
            offered
                .iter()
                .flat_map(|item| &item.evidence)
                .all(|clue| clue.value != PACKAGE),
            "{ISSUED_HERE}"
        );
    }

    #[test]
    fn the_hubs_rename_replaces_a_nodes_own() {
        let fixture = Fixture::new();
        let hub_project = fixture.hub_project(REMOTE);
        fixture.node_project(NODE_A, FIRST, REMOTE, true);
        let node = fixture.node(NODE_A);
        link(&fixture.hub, NODE_A, &node);
        for (state, name) in [
            (fixture.state(NODE_A), NODE_NAME),
            (fixture.hub_state.clone(), HUB_NAME),
        ] {
            let database = open(&state).unwrap();
            let registry = database.project_registry();
            let revision = registry.get(hub_project).unwrap().unwrap().revision;
            let edit = ProjectEdit {
                name: Some(name),
                description: None,
            };
            registry.update(hub_project, edit, revision).unwrap();
        }

        link(&fixture.hub, NODE_A, &node);

        let kept = open(&fixture.state(NODE_A))
            .unwrap()
            .project_registry()
            .get(hub_project)
            .unwrap()
            .unwrap();
        assert_eq!(kept.name, HUB_NAME, "{HUB_WINS}");
    }

    #[test]
    fn another_version_or_a_frame_out_of_turn_is_refused() {
        let fixture = Fixture::new();

        let version = same_version(PROJECTS_SYNC_VERSION + 1);
        let out_of_turn = fixture.node(NODE_A).take(
            ProjectsFrame::Hello {
                v: PROJECTS_SYNC_VERSION,
            },
            NOW,
        );

        assert!(same_version(PROJECTS_SYNC_VERSION).is_ok());
        assert!(
            matches!(version, Err(ProjectsSyncError::Protocol(reason)) if reason == OTHER_VERSION)
        );
        assert!(
            matches!(out_of_turn, Err(ProjectsSyncError::Protocol(reason)) if reason == OUT_OF_TURN)
        );
    }

    #[test]
    fn an_offer_of_more_projects_than_the_hub_takes_is_refused() {
        let fixture = Fixture::new();
        fixture.node_project(NODE_A, FIRST, REMOTE, true);
        let [offered] = fixture
            .node(NODE_A)
            .offer(&BTreeSet::new())
            .unwrap()
            .try_into()
            .unwrap();

        let refused = fixture
            .hub
            .offer(NODE_A, &vec![offered; MAX_OFFERED + 1], NOW);

        assert!(matches!(refused, Err(ProjectsSyncError::Protocol(reason)) if reason == TOO_MANY));
    }

    #[test]
    fn a_frame_too_large_is_never_written_and_read_past() {
        let oversized = ProjectsFrame::Unbind {
            local_id: "x".repeat(MAX_PROJECTS_FRAME),
        };
        let next = ProjectsFrame::Hello {
            v: PROJECTS_SYNC_VERSION,
        };
        let length = u32::try_from(MAX_PROJECTS_FRAME + 1).unwrap();
        let mut wire = length.to_be_bytes().to_vec();
        wire.resize(wire.len() + MAX_PROJECTS_FRAME + 1, 0);
        block_on(write_frame(&mut wire, &next)).unwrap();
        let mut reader = Cursor::new(wire);

        let written = block_on(write_frame(&mut Vec::new(), &oversized));
        let skipped = block_on(read_frame(&mut reader));
        let after = block_on(read_frame(&mut reader)).unwrap();

        assert!(matches!(written, Err(ProjectsSyncError::Length(_))));
        assert!(
            matches!(skipped, Err(ProjectsSyncError::Length(bytes)) if bytes == MAX_PROJECTS_FRAME + 1)
        );
        assert_eq!(after, Some(next));
    }
}
