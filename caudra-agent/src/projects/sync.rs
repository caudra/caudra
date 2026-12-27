//! A node's project registry merged into the one of the hub that manages
//! it, over a `projects` channel.
//!
//! The hub's registry is the authoritative one. A node keeps resolving its
//! folders on its own, offline too, and offers the hub each project it
//! issued that no hub holds yet, with the evidence that ties folders to it
//! and never a path. The hub matches each offer as a folder is matched: a
//! sole match in the same space makes the node's id an alias of the hub's
//! project, and so does one in another space while the node has its project
//! in General and both hold the same root commit. Anything else is adopted
//! under the node's id, which an operator merges later when
//! [`HubProjects::review`] names candidates. The node then reports every id
//! it holds and each of its folders, which the hub keeps to show, and the
//! hub answers the aliases of those ids and the projects they resolve to,
//! again whenever either side changes. An operator's binding of a node's
//! folder travels to the node as a frame of its own.
//!
//! A hub whose node knows spaces sends its own ahead of every answer that
//! names a project, which the node applies in one transaction with it. The
//! node says what became of them and which space each thing it made and each
//! conversation of an agent is in, which the agent follows on the hub. Both
//! tell each other what was spent.
//!
//! Every call blocks on the database, so callers keep them off async
//! executors.

use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};

use caudra_files::scm::fingerprint::{Fingerprint, FingerprintKind};
use caudra_storage::chains::day_of;
use caudra_storage::id::{SessionId, SpaceId};
use caudra_storage::project_identity::ProjectId;
use caudra_storage::project_registry::{
    Binding, BindingState, DecidedBy, Decision, Evidence, EvidenceKind, EvidenceRecord, LOCAL_NODE,
    Matches, NodeBinding, ProjectKind, ProjectRecord, ProjectRegistry, ProjectRegistryError,
};
use caudra_storage::sessions::{SessionDatabase, SessionError};
use caudra_storage::spaces::{
    Access, DaySpend, GENERAL, HubTree, ItemKind, SpaceError, SpaceTree, Spaces,
};
use caudra_storage::{StateClass, StateDir};
use event_listener::{Event, EventListener};
use futures_lite::io::{self, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::{debug, info, warn};

use super::matching::{Verdict, decide, evidence};
use super::operator::install_tree;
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
/// How far back each side says what was spent, which covers the longest period
/// of a budget.
const SPENT_DAYS: u64 = 32;
const LENGTH_BYTES: usize = 4;
const CLOSED_INSIDE: &str = "the projects channel closed inside a frame";
const TOO_MANY: &str = "a projects frame names more than the other side takes";
const OTHER_VERSION: &str = "the other side speaks another version of project sync";
const OUT_OF_TURN: &str = "a projects frame came out of turn";

/// Moves each time this process changes what its `projects` channels carry.
static CHANGED: Event = Event::new();

/// Resolves once this process next changes the registry or the spaces, as an
/// operator's merge or a session in a new folder does.
pub fn changed() -> EventListener {
    CHANGED.listen()
}

/// Wakes every `projects` channel of this process to tell the other side what
/// changed.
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
    Space(#[from] SpaceError),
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
    /// The folder's full path on the node.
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
            display_path: binding.root,
            local_id: binding.local_id,
            state: binding.decision.state,
            project: binding.decision.project,
            decided_by: binding.decision.decided_by,
            candidates,
        }
    }
}

/// What became of the hub's spaces on a node, and which space each thing the
/// node made is in.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpacesReport {
    /// The hub's revision that applied last since the channel opened.
    pub applied: Option<u64>,
    /// Why what the hub sent last does not apply.
    pub refused: Option<TreeRefusal>,
    /// The computers outside General.
    pub computers: BTreeMap<String, SpaceId>,
    /// The projects outside General.
    pub projects: BTreeMap<ProjectId, SpaceId>,
    /// The conversations of persistent agents.
    pub agents: BTreeMap<SessionId, SpaceId>,
}

/// Why a node does not apply the spaces of its hub.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TreeRefusal {
    /// It has spaces or limits that the hub does not know.
    OwnSpaces,
    /// Its log says what went wrong.
    Failed,
}

/// One frame of a `projects` channel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
    /// Hub: its spaces, in place of those it sent before.
    Spaces(HubTree),
    /// Node: what became of them, in place of what it said before.
    SpacesReport(SpacesReport),
    /// Either side: what was spent, without what the other side said itself.
    Spent { days: Vec<DaySpend> },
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

    /// Merges each project node `node` offered into the registry, in the space
    /// that `homes` says it has there, and answers for each the id it resolves
    /// to now.
    pub fn offer(
        &self,
        node: &str,
        offered: &[Offered],
        homes: &BTreeMap<ProjectId, SpaceId>,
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
                let home = homes.get(&offered.project.id).copied();
                registry.atomically(|registry| {
                    let space = database.spaces().resolve(home.unwrap_or(GENERAL))?;
                    merge_offered(registry, node, offered, space.unwrap_or(GENERAL), now)
                })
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

    /// The spaces node `node` has to apply and, while one is in use, what was
    /// spent in them, which counts double under spaces of another moment.
    pub fn spaces(
        &self,
        node: &str,
        now: u64,
    ) -> Result<(ProjectsFrame, Option<ProjectsFrame>), ProjectsSyncError> {
        Ok(self.database().spaces().at_once(|spaces| {
            let sent = spaces.tree_for(node)?;
            let spent = spent(spaces, &sent.tree, node, now)?;
            Ok((ProjectsFrame::Spaces(sent), spent))
        })?)
    }

    /// Gives what node `node` made the space it has there, unless this hub
    /// decided about it, and its agents the spaces of their conversations.
    pub fn take_homes(&self, node: &str, report: &SpacesReport) -> Result<(), ProjectsSyncError> {
        let database = self.database();
        let spaces = database.spaces();
        spaces.take_homes(ItemKind::Computer, &report.computers, node)?;
        take_projects(&database, node, &report.projects)?;
        Ok(spaces.follow_sessions(node, &report.agents)?)
    }

    /// Counts what node `node` says was spent there.
    pub fn take_spent(&self, node: &str, days: &[DaySpend]) -> Result<(), ProjectsSyncError> {
        Ok(self.database().spaces().take_spend(node, days)?)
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

/// Gives each project of `homes` the space it has on node `node`, which only
/// counts for a project that this node issued and that is still one of its own
/// here.
fn take_projects(
    database: &SessionDatabase,
    node: &str,
    homes: &BTreeMap<ProjectId, SpaceId>,
) -> Result<(), ProjectRegistryError> {
    let registry = database.project_registry();
    let mut issued = BTreeMap::new();
    for (id, space) in homes {
        if registry
            .get(*id)?
            .is_some_and(|known| known.id == *id && known.issued_by == node)
        {
            issued.insert(id.to_string(), *space);
        }
    }
    Ok(database
        .spaces()
        .take_homes(ItemKind::Project, &issued, node)?)
}

/// What was spent in the spaces of `tree`, for `peer`, `None` while none of
/// them is in use.
fn spent(
    spaces: &Spaces<'_>,
    tree: &SpaceTree,
    peer: &str,
    now: u64,
) -> Result<Option<ProjectsFrame>, SpaceError> {
    if !tree.is_used() {
        return Ok(None);
    }
    let days = spaces.spent_for(peer, day_of(now).saturating_sub(SPENT_DAYS))?;
    Ok(Some(ProjectsFrame::Spent { days }))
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

/// Merges one offered project, which `node` has in `space`: an id the
/// registry knows resolves as it does, a sole trusted match that it
/// [`may_join`] takes the id as its alias, and anything else is adopted under
/// it at its first revision. The evidence is recorded as `node`'s, for a known
/// id only when `node` issued it. One that it did not issue stays in its space
/// here, which `node` then hears of also when that is General.
fn merge_offered(
    registry: &ProjectRegistry<'_>,
    node: &str,
    offered: &Offered,
    space: SpaceId,
    now: u64,
) -> Result<ProjectsFrame, ProjectRegistryError> {
    let id = offered.project.id;
    let evidence: Vec<Evidence> = offered.evidence.iter().map(Evidence::from).collect();
    let (project, vouches) = match registry.get(id)? {
        Some(known) => {
            let vouches = known.issued_by == node;
            if !vouches && space != GENERAL && registry.home(known.id)? == GENERAL {
                registry.affirm_home(known.id)?;
            }
            (known.id, vouches)
        }
        None => {
            let fingerprint = fingerprint_of(offered.project.kind, &evidence, offered.trusted);
            let matches = registry.matches(&evidence)?;
            let project = match decide(&fingerprint, &matches, true) {
                Verdict::Bind(project)
                    if may_join(registry, id, space, project, &matches[&project])? =>
                {
                    registry.add_alias(id, project)?;
                    project
                }
                _ => {
                    registry.insert(&ProjectRecord {
                        revision: ADOPTED_REVISION,
                        ..offered.project.record(node, false)
                    })?;
                    registry.place(id, space)?;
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

/// Whether the project `id`, which its node has in `space`, becomes `project`,
/// its sole match here, whose evidence it `found`. Any agent can write the
/// remote of another repository into its own, so across spaces that takes a root
/// commit both hold, and a node where nobody chose a space. One that was here
/// before stays in the space it had, where other nodes may still work on it.
fn may_join(
    registry: &ProjectRegistry<'_>,
    id: ProjectId,
    space: SpaceId,
    project: ProjectId,
    found: &Matches,
) -> Result<bool, ProjectRegistryError> {
    let home = registry.home(project)?;
    Ok(match registry.last_home(id)? {
        Some(held) => held == home,
        None => space == home || space == GENERAL && !found.roots.is_empty(),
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
    /// The user's `caudra.toml`, which names the secrets of General.
    config: Option<PathBuf>,
    database: Mutex<SessionDatabase>,
}

impl NodeProjects {
    pub fn open(
        state: &StateDir,
        hub: String,
        config: Option<PathBuf>,
    ) -> Result<Self, ProjectsSyncError> {
        Ok(Self {
            hub,
            config,
            database: Mutex::new(open(state)?),
        })
    }

    pub fn hub(&self) -> &str {
        &self.hub
    }

    fn database(&self) -> MutexGuard<'_, SessionDatabase> {
        self.database.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// One offer's worth of the projects issued here that no hub holds yet,
    /// those in `skip` and those the hub is not [`told`] of left out, with
    /// only the evidence this machine saw, remotes and roots first. A project
    /// another node offered this machine stays here, with that node's
    /// evidence.
    pub fn offer(
        &self,
        skip: &BTreeSet<ProjectId>,
        applied: bool,
    ) -> Result<Vec<Offered>, ProjectsSyncError> {
        let database = self.database();
        let registry = database.project_registry();
        let unsynced = registry.unsynced()?;
        let told = told(&database, applied)?;
        let unsynced: Vec<ProjectRecord> = unsynced
            .into_iter()
            .filter(|record| awaits_answer(record) && !skip.contains(&record.id) && told(record.id))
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

    /// Every id held here and each folder, for the hub, but nothing of the
    /// projects it is not [`told`] of.
    pub fn report(&self, applied: bool) -> Result<ProjectsFrame, ProjectsSyncError> {
        let database = self.database();
        let registry = database.project_registry();
        let (projects, bindings) = (registry.list()?, registry.bindings()?);
        let told = told(&database, applied)?;
        Ok(ProjectsFrame::Report {
            held: projects
                .into_iter()
                .map(|record| record.id)
                .filter(|project| told(*project))
                .take(MAX_LISTED)
                .collect(),
            folders: bindings
                .into_iter()
                .filter(|binding| binding.decision.project.is_none_or(&told))
                .take(MAX_LISTED)
                .map(ReportedFolder::from)
                .collect(),
        })
    }

    /// Applies the spaces the hub sent, and then what it said was spent, and
    /// answers what became of them. `last` is the answer before. Fails when
    /// this machine could not store them, which says nothing about them.
    pub fn install(
        &self,
        sent: Option<&HubTree>,
        spent: &[DaySpend],
        last: &SpacesReport,
    ) -> Result<SpacesReport, ProjectsSyncError> {
        let database = self.database();
        let spaces = database.spaces();
        let installed = match sent {
            Some(sent) => self
                .with_tree(&database, sent, |_| Ok(()))
                .and_then(|()| Ok(spaces.take_spend(&self.hub, spent)?)),
            None => Ok(()),
        };
        let refused = match installed {
            Ok(()) => None,
            Err(ProjectsSyncError::Space(SpaceError::OwnSpaces)) => {
                debug!(hub = self.hub, "kept the spaces of this machine");
                Some(TreeRefusal::OwnSpaces)
            }
            Err(ProjectsSyncError::Space(error)) if !matches!(error, SpaceError::Storage(_)) => {
                if last.refused != Some(TreeRefusal::Failed) {
                    warn!(hub = self.hub, %error, "could not apply the spaces and limits of the hub");
                }
                Some(TreeRefusal::Failed)
            }
            Err(error) => {
                warn!(hub = self.hub, %error, "could not store the spaces and limits of the hub");
                return Err(error);
            }
        };
        let mut report = SpacesReport {
            applied: match (sent, refused) {
                (Some(sent), None) => Some(sent.tree.revision()),
                _ => last.applied,
            },
            refused,
            agents: spaces
                .agent_spaces()?
                .into_iter()
                .take(MAX_LISTED)
                .collect(),
            ..SpacesReport::default()
        };
        for held in spaces.tree()?.items() {
            match (held.access, held.kind) {
                (Access::Home, ItemKind::Computer) if report.computers.len() < MAX_LISTED => {
                    report.computers.insert(held.item, held.space);
                }
                (Access::Home, ItemKind::Project) if report.projects.len() < MAX_LISTED => {
                    if let Ok(project) = held.item.parse() {
                        report.projects.insert(project, held.space);
                    }
                }
                _ => {}
            }
        }
        Ok(report)
    }

    /// What was spent here, for the hub, `None` while no space is in use.
    pub fn spent(&self, now: u64) -> Result<Option<ProjectsFrame>, ProjectsSyncError> {
        let database = self.database();
        let spaces = database.spaces();
        Ok(spent(&spaces, &spaces.tree()?, &self.hub, now)?)
    }

    /// Applies a frame from the hub, answering the offered project it
    /// settled, if any. It takes the spaces the hub sent before it in the same
    /// transaction, so a project is never in another space than on the hub,
    /// unless this machine keeps spaces of its own. A frame whose spaces this
    /// machine refuses changes nothing. A merge that the user made here the other
    /// way round turns first, because those spaces name only the project that the
    /// hub kept. Without the spaces of the hub, two projects that are in
    /// different spaces here stay two, whatever the hub takes them for.
    pub fn take(
        &self,
        frame: &ProjectsFrame,
        sent: Option<&HubTree>,
        now: u64,
    ) -> Result<Option<ProjectId>, ProjectsSyncError> {
        let database = self.database();
        if let ProjectsFrame::Alias { from, project } = frame {
            // The hub answers for it only with this frame.
            let record = project.record(&self.hub, false);
            database.project_registry().turn_merge(*from, &record)?;
        }
        if let Some(sent) = sent {
            let taken = self.with_tree(&database, sent, |registry| {
                self.apply(registry, frame, false, now)
            });
            match taken {
                Err(ProjectsSyncError::Space(SpaceError::OwnSpaces))
                    if database.spaces().managed_by()?.as_ref() != Some(&self.hub) => {}
                Err(ProjectsSyncError::Space(error))
                    if !matches!(error, SpaceError::Storage(_)) =>
                {
                    debug!(hub = self.hub, %error, "took nothing from a hub whose spaces do not apply");
                    return Ok(None);
                }
                taken => return taken,
            }
        }
        database
            .project_registry()
            .atomically(|registry| self.apply(registry, frame, true, now))
    }

    fn with_tree<T>(
        &self,
        database: &SessionDatabase,
        sent: &HubTree,
        with: impl FnOnce(&ProjectRegistry<'_>) -> Result<T, ProjectsSyncError>,
    ) -> Result<T, ProjectsSyncError> {
        install_tree(database, self.config.as_deref(), &self.hub, sent, with)
    }

    fn apply(
        &self,
        registry: &ProjectRegistry<'_>,
        frame: &ProjectsFrame,
        own_spaces: bool,
        now: u64,
    ) -> Result<Option<ProjectId>, ProjectsSyncError> {
        match frame {
            ProjectsFrame::Alias { from, project } => {
                let apart = own_spaces && apart(registry, *from, project.id)?;
                keep(registry, &self.hub, project)?;
                if apart {
                    // Else this machine would offer it again at once.
                    registry.mark_synced(*from)?;
                } else {
                    registry.add_alias(*from, project.id)?;
                }
                Ok(Some(*from))
            }
            ProjectsFrame::Adopted { id } => {
                registry.mark_synced(*id)?;
                Ok(Some(*id))
            }
            ProjectsFrame::Registry { aliases, projects } => {
                if aliases.len() > MAX_LISTED || projects.len() > MAX_LISTED {
                    return Err(ProjectsSyncError::Protocol(TOO_MANY));
                }
                let mut merged = Vec::new();
                for (alias, project) in aliases {
                    if !own_spaces || !apart(registry, *alias, *project)? {
                        merged.push((alias, project));
                    }
                }
                for project in projects {
                    keep(registry, &self.hub, project)?;
                }
                for (alias, project) in merged {
                    if registry.get(*project)?.is_some()
                        && registry.canonical(*alias)? != registry.canonical(*project)?
                    {
                        registry.add_alias(*alias, *project)?;
                    }
                }
                Ok(None)
            }
            ProjectsFrame::Bind { local_id, project } => {
                let Some(binding) = registry.binding(local_id)? else {
                    debug!(local_id, "the hub bound a folder this node does not have");
                    return Ok(None);
                };
                keep(registry, &self.hub, project)?;
                let project = registry.canonical(project.id)?;
                if let Ok(fingerprint) = serde_json::from_str(&binding.fingerprint) {
                    registry.record_evidence(project, LOCAL_NODE, &evidence(&fingerprint), now)?;
                }
                registry.set_state(local_id, &bound(project, DecidedBy::Operator), now)?;
                Ok(None)
            }
            ProjectsFrame::Unbind { local_id } => {
                if !registry.set_state(local_id, &refused(), now)? {
                    debug!(local_id, "the hub unbound a folder this node does not have");
                }
                Ok(None)
            }
            _ => Err(ProjectsSyncError::Protocol(OUT_OF_TURN)),
        }
    }
}

/// Which projects a node tells its hub of: only those in General until the
/// spaces that the hub sent on this channel are `applied`, because it may not
/// know the space of another one and would put it in its own General. Call it
/// after reading the projects: one that the spaces do not list counts as
/// General's.
fn told(
    database: &SessionDatabase,
    applied: bool,
) -> Result<impl Fn(ProjectId) -> bool + use<>, ProjectsSyncError> {
    let own = match applied {
        true => None,
        false => Some(database.spaces().tree()?),
    };
    Ok(move |project: ProjectId| {
        own.as_ref()
            .is_none_or(|own| own.home(ItemKind::Project, &project.to_string()) == GENERAL)
    })
}

/// Whether both projects are here, each in a space of its own.
fn apart(
    registry: &ProjectRegistry<'_>,
    first: ProjectId,
    second: ProjectId,
) -> Result<bool, ProjectRegistryError> {
    let (Some(first), Some(second)) = (registry.get(first)?, registry.get(second)?) else {
        return Ok(false);
    };
    Ok(registry.home(first.id)? != registry.home(second.id)?)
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

/// Whether this machine issued `record`, itself or from a checkout's marker,
/// and no hub answered its offer yet.
fn awaits_answer(record: &ProjectRecord) -> bool {
    !record.synced && [LOCAL_NODE, MARKER_ISSUER].contains(&record.issued_by.as_str())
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
    use std::path::{Path, PathBuf};

    use caudra_storage::auth::now_millis;
    use caudra_storage::chains::DAY_MS;
    use caudra_storage::fault::{self, Fault};
    use caudra_storage::id::AgentId;
    use caudra_storage::mail_journal::{MailJournal, WokenAgent};
    use caudra_storage::memory_collections::Collection;
    use caudra_storage::project_identity::ProjectResolver;
    use caudra_storage::project_registry::ProjectEdit;
    use caudra_storage::projects::local_project_id;
    use caudra_storage::spaces::SpaceSpend;
    use caudra_storage::spaces::limits::{Budget, BudgetPeriod, Limits};
    use futures_lite::future::block_on;
    use futures_lite::io::Cursor;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::super::holders::{BoundFolders, keeper_home};
    use super::super::marker::write_marker;
    use super::super::operator::{SessionsByFolder, move_to_space};
    use super::super::resolve::Resolver;
    use super::*;
    use crate::StoredSession;
    use crate::engine::run_in_process;
    use crate::memory::collections::tests::shown_in;
    use crate::memory::sync::{HubSync, NodeSync};
    use crate::spaces::tests::space;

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
    const LONGEST_MONTH: u64 = 31;
    const NODE_NAME: &str = "renamed-on-the-node";
    const HUB_NAME: &str = "renamed-on-the-hub";
    const ISSUER_ONLY: &str = "the hub must take evidence for a known project only from its issuer";
    const FORGOTTEN: &str = "a forgotten node's evidence must leave the hub";
    const ISSUED_HERE: &str = "a node must offer only its own projects with its own evidence";
    const HUB_WINS: &str = "the hub's record must replace a node's edit of the hub's project";
    const ACTOR: &str = "test";
    const COMPUTER: &str = "pc_one";
    const SHARED_COMPUTER: &str = "pc_two";
    const SPACES_FIRST: &str = "a hub sends its spaces first";
    const DISK_FULL: &str = "disk full";
    const MODEL: &str = "test/model";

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
            NodeProjects::open(&self.state(node), HUB.to_owned(), None).unwrap()
        }

        /// A project with `remote` that `node` issued and the hub took.
        fn adopted(&self, node: &str, remote: &str) -> ProjectId {
            let project = self.node_project(node, FIRST, remote, true);
            link(&self.hub, node, &self.node(node));
            project
        }

        fn sent_to(&self, node: &str) -> (HubTree, Vec<DaySpend>) {
            sent_to(&self.hub, node)
        }

        fn folder(&self, node: &str, name: &str) -> PathBuf {
            let path = self.base.join(format!("{node}-{name}"));
            fs::create_dir_all(&path).unwrap();
            path
        }

        fn hub_project(&self, remote: &str) -> ProjectId {
            project_with(&self.hub_state, remote)
        }

        /// A project of the hub in `space` with [`REMOTE`], and with its root
        /// commit only of the `same_history`.
        fn hub_clone(&self, space: SpaceId, same_history: bool) -> ProjectId {
            let hub = open(&self.hub_state).unwrap();
            let registry = hub.project_registry();
            let project = registry
                .create(NAME, ProjectKind::Git, LOCAL_NODE, false)
                .unwrap()
                .id;
            let mut known = evidence(&fingerprint(REMOTE, true));
            known.retain(|item| same_history || item.kind == EvidenceKind::Remote);
            registry
                .record_evidence(project, LOCAL_NODE, &known, NOW)
                .unwrap();
            registry.place(project, space).unwrap();
            project
        }

        /// Opens a checkout on the hub in `space`, whose marker names `project`.
        fn marked_on_hub(&self, project: ProjectId, space: SpaceId) {
            let checkout = self.folder(HUB, SECOND);
            write_marker(&checkout, project, false).unwrap();
            Resolver::new(self.hub_state.clone(), true).project_at(&checkout, space, NOW);
            assert_eq!(home(&self.hub_state, project), space);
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

    fn sent_to(hub: &HubProjects, node: &str) -> (HubTree, Vec<DaySpend>) {
        match hub.spaces(node, NOW).unwrap() {
            (ProjectsFrame::Spaces(tree), Some(ProjectsFrame::Spent { days })) => (tree, days),
            (ProjectsFrame::Spaces(tree), None) => (tree, Vec::new()),
            _ => panic!("{SPACES_FIRST}"),
        }
    }

    /// Runs what a channel opening does, where the node wakes again once the
    /// spaces of the hub apply there.
    fn link(hub: &HubProjects, id: &str, node: &NodeProjects) -> SpacesReport {
        let opened = node.install(None, &[], &SpacesReport::default()).unwrap();
        let applied = wake(hub, id, node, &opened);
        wake(hub, id, node, &applied)
    }

    /// The node says which space its things are in, offers, takes each answer,
    /// reports, and takes the registry the hub answers.
    fn wake(
        hub: &HubProjects,
        id: &str,
        node: &NodeProjects,
        before: &SpacesReport,
    ) -> SpacesReport {
        let applied = before.applied.is_some();
        hub.take_homes(id, before).unwrap();
        let offered = node.offer(&BTreeSet::new(), applied).unwrap();
        let answers = hub.offer(id, &offered, &before.projects, NOW).unwrap();
        let (tree, spent) = sent_to(hub, id);
        for answer in answers {
            node.take(&answer, Some(&tree), NOW).unwrap();
        }
        let ProjectsFrame::Report { held, folders } = node.report(applied).unwrap() else {
            panic!("{NOT_A_REPORT}");
        };
        let registry = hub.report(id, &held, &folders, NOW).unwrap();
        node.take(&registry, Some(&tree), NOW).unwrap();
        node.install(Some(&tree), &spent, before).unwrap()
    }

    fn home(state: &StateDir, project: ProjectId) -> SpaceId {
        let tree = open(state).unwrap().spaces().tree().unwrap();
        tree.home(ItemKind::Project, &project.to_string())
    }

    /// Saves a session of `space` that works in `cwd`.
    fn session_in(state: &StateDir, cwd: &Path, space: SpaceId) -> SessionId {
        let mut session = StoredSession::new(MODEL, cwd.to_str().unwrap());
        session.set_space(Some(space));
        open(state).unwrap().save(&session, None).unwrap();
        session.id
    }

    fn space_of(state: &StateDir, session: SessionId) -> Option<SpaceId> {
        let database = open(state).unwrap();
        database.spaces().session_space(session).unwrap()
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
            (Some(hub_project), folder.to_string_lossy().into_owned())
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

        node.take(&fixture.hub.bind(&local_id, project).unwrap(), None, NOW)
            .unwrap();
        let bound = resolver.project_at(&folder, GENERAL, NOW).unwrap();
        node.take(&ProjectsFrame::Unbind { local_id }, None, NOW)
            .unwrap();
        let unbound = resolver.project_at(&folder, GENERAL, NOW);

        assert_eq!((bound.project, bound.confirmed), (project, true));
        assert_eq!(unbound, None);
        let decision = fixture.node(NODE_A).report(false).unwrap();
        let ProjectsFrame::Report { folders, .. } = decision else {
            panic!("{NOT_A_REPORT}");
        };
        assert_eq!(
            (folders[0].state, folders[0].decided_by),
            (BindingState::Refused, Some(DecidedBy::Operator))
        );
    }

    fn sole_offer(node: &NodeProjects) -> [Offered; 1] {
        let offered = node.offer(&BTreeSet::new(), false).unwrap();
        offered.try_into().unwrap()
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

        let answers = fixture
            .hub
            .offer(offerer, &[again], &BTreeMap::new(), NOW)
            .unwrap();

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

        fixture
            .hub
            .offer(NODE_A, &[far], &BTreeMap::new(), NOW)
            .unwrap();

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

        let offered = fixture.node(NODE_A).offer(&BTreeSet::new(), false).unwrap();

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
        let hello = ProjectsFrame::Hello {
            v: PROJECTS_SYNC_VERSION,
        };
        let out_of_turn = fixture.node(NODE_A).take(&hello, None, NOW);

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
        let [offered] = sole_offer(&fixture.node(NODE_A));

        let offered = vec![offered; MAX_OFFERED + 1];
        let refused = fixture.hub.offer(NODE_A, &offered, &BTreeMap::new(), NOW);

        assert!(matches!(refused, Err(ProjectsSyncError::Protocol(reason)) if reason == TOO_MANY));
    }

    #[test]
    fn what_a_node_makes_in_a_space_is_there_on_the_hub_too() {
        let fixture = Fixture::new();
        let node = fixture.node(NODE_A);
        let [first, second] = [FIRST, SECOND].map(|name| space(&fixture.hub_state, name));
        open(&fixture.hub_state)
            .unwrap()
            .spaces()
            .share(
                ItemKind::Computer,
                SHARED_COMPUTER,
                first,
                Some(Access::Use),
                ACTOR,
            )
            .unwrap();
        link(&fixture.hub, NODE_A, &node);
        let made = fixture.node_project(NODE_A, FIRST, REMOTE, true);
        let machine = open(&fixture.state(NODE_A)).unwrap();
        machine.project_registry().place(made, first).unwrap();
        let computers = BTreeMap::from([(COMPUTER.to_owned(), second)]);
        machine
            .spaces()
            .take_homes(ItemKind::Computer, &computers, ACTOR)
            .unwrap();

        let report = link(&fixture.hub, NODE_A, &node);

        assert_eq!(report.projects, [(made, first)].into());
        assert_eq!(report.computers, computers);
        assert_eq!(home(&fixture.hub_state, made), first);
        let tree = fixture.sent_to(NODE_A).0.tree;
        assert_eq!(tree.home(ItemKind::Computer, COMPUTER), second);
        assert_eq!(report.applied, Some(tree.revision()));
    }

    /// The hub's project holds the remote of the node's clone, and its root
    /// commit only with the `same_history`.
    #[test_case(|[_, other]| other, false, false ; "a_remote_for_a_clone_in_another_space")]
    #[test_case(|[_, other]| other, true, false ; "a_history_for_a_clone_in_another_space")]
    #[test_case(|_| GENERAL, false, false ; "a_remote_for_a_clone_in_general")]
    #[test_case(|_| GENERAL, true, true ; "a_history_for_a_clone_in_general")]
    #[test_case(|[theirs, _]| theirs, false, true ; "a_remote_for_a_clone_in_the_same_space")]
    fn a_match_in_another_space_takes_no_project_of_a_node(
        of: fn([SpaceId; 2]) -> SpaceId,
        same_history: bool,
        merged: bool,
    ) {
        let fixture = Fixture::new();
        let node = fixture.node(NODE_A);
        let spaces = [FIRST, SECOND].map(|name| space(&fixture.hub_state, name));
        let theirs = fixture.hub_clone(spaces[0], same_history);
        link(&fixture.hub, NODE_A, &node);
        let state = fixture.state(NODE_A);
        let own = fixture.node_project(NODE_A, FIRST, REMOTE, true);
        let machine = open(&state).unwrap();
        machine.project_registry().place(own, of(spaces)).unwrap();

        link(&fixture.hub, NODE_A, &node);

        let (project, space, candidates) = match merged {
            true => (theirs, spaces[0], Vec::new()),
            false => (own, of(spaces), vec![theirs]),
        };
        for state in [&fixture.hub_state, &state] {
            assert_eq!(canonical(state, own), project);
            assert_eq!(home(state, project), space);
        }
        assert_eq!(fixture.hub.review(own).unwrap(), candidates);
    }

    /// An agent can write a marker above its folder, or clone a repository that
    /// has one, with the id of a project the machine never held.
    #[test_case(|fixture, theirs| fixture.hub_clone(theirs, true) ; "of_another_space")]
    #[test_case(|fixture, _| fixture.hub_project(REMOTE) ; "that_never_left_general")]
    fn a_marker_with_a_project_of_the_hub_moves_neither_it_nor_a_session(
        project: fn(&Fixture, SpaceId) -> ProjectId,
    ) {
        run_in_process();
        let fixture = Fixture::new();
        let [ours, theirs] = [FIRST, SECOND].map(|name| space(&fixture.hub_state, name));
        let project = project(&fixture, theirs);
        let node = fixture.node(NODE_A);
        link(&fixture.hub, NODE_A, &node);
        let state = fixture.state(NODE_A);
        let marked = fixture.folder(NODE_A, FIRST);
        let cwd = marked.join(SECOND);
        fs::create_dir(&cwd).unwrap();
        let resolver = Resolver::new(state.clone(), true);
        assert_eq!(resolver.project_at(&cwd, ours, NOW), None);
        let session = session_in(&state, &cwd, ours);

        write_marker(&marked, project, false).unwrap();
        resolver.project_at(&cwd, ours, NOW);
        link(&fixture.hub, NODE_A, &node);

        assert_eq!(space_of(&state, session), Some(ours));
        assert_eq!(home(&state, project), home(&fixture.hub_state, project));
    }

    /// The hub answers for what the machine has, which refuses its spaces.
    fn link_refused(fixture: &Fixture) {
        let report = link(&fixture.hub, NODE_A, &fixture.node(NODE_A));
        assert_eq!(report.refused, Some(TreeRefusal::OwnSpaces));
    }

    fn link_with_a_space_of_its_own(fixture: &Fixture) {
        let machine = open(&fixture.state(NODE_A)).unwrap();
        let own = space(&fixture.state(NODE_A), SECOND);
        link_refused(fixture);
        machine.spaces().delete(own, GENERAL, ACTOR).unwrap();
    }

    fn link_with_general_paused(fixture: &Fixture) {
        let machine = open(&fixture.state(NODE_A)).unwrap();
        let pause = |paused| {
            machine
                .spaces()
                .changed(GENERAL, |general| general.paused = paused);
        };
        pause(true);
        link_refused(fixture);
        pause(false);
    }

    fn managed_once(fixture: &Fixture) {
        link(&fixture.hub, NODE_A, &fixture.node(NODE_A));
        let machine = open(&fixture.state(NODE_A)).unwrap();
        machine.spaces().release(None).unwrap();
    }

    /// The machine refuses the spaces of that hub too, because it keeps those of
    /// the one before.
    fn link_to_another_hub(fixture: &Fixture) {
        let other = HubProjects::open(&fixture.state(NODE_B)).unwrap();
        let node = NodeProjects::open(&fixture.state(NODE_A), NODE_B.to_owned(), None).unwrap();
        let report = link(&other, NODE_A, &node);
        assert_eq!(report.refused, Some(TreeRefusal::OwnSpaces));
    }

    /// Somebody opened a checkout with its marker on the hub before.
    #[test_case(|_| () ; "for_the_first_time")]
    #[test_case(|fixture| {
        let other = HubProjects::open(&fixture.state(NODE_B)).unwrap();
        let state = fixture.state(NODE_A);
        let node = NodeProjects::open(&state, NODE_B.to_owned(), None).unwrap();
        link(&other, NODE_A, &node);
        open(&state).unwrap().spaces().release(None).unwrap();
    } ; "after_another_hub_let_go")]
    #[test_case(link_with_a_space_of_its_own ; "after_it_had_spaces_of_its_own")]
    fn linking_moves_no_session_with_a_project_the_hub_has_already(before: fn(&Fixture)) {
        run_in_process();
        let fixture = Fixture::new();
        let theirs = space(&fixture.hub_state, FIRST);
        let state = fixture.state(NODE_A);
        let project = fixture.node_project(NODE_A, FIRST, REMOTE, true);
        let session = session_in(&state, &fixture.folder(NODE_A, FIRST), GENERAL);
        fixture.marked_on_hub(project, theirs);
        before(&fixture);

        link(&fixture.hub, NODE_A, &fixture.node(NODE_A));

        assert_eq!(home(&state, project), theirs);
        assert_eq!(space_of(&state, session), Some(GENERAL));
    }

    /// Somebody opened a checkout with its marker in General on the hub while
    /// the machine was away. A later move there takes along only what is in
    /// General.
    #[test]
    fn a_project_the_hub_has_in_general_goes_there_alone() {
        run_in_process();
        let fixture = Fixture::new();
        let [ours, theirs] = [FIRST, SECOND].map(|name| space(&fixture.hub_state, name));
        let node = fixture.node(NODE_A);
        link(&fixture.hub, NODE_A, &node);
        let state = fixture.state(NODE_A);
        let project = fixture.node_project(NODE_A, FIRST, REMOTE, true);
        let machine = open(&state).unwrap();
        machine.project_registry().place(project, ours).unwrap();
        let session = session_in(&state, &fixture.folder(NODE_A, FIRST), ours);
        fixture.marked_on_hub(project, GENERAL);

        link(&fixture.hub, NODE_A, &node);
        assert_eq!(home(&state, project), GENERAL);
        open(&fixture.hub_state)
            .unwrap()
            .spaces()
            .set_home(ItemKind::Project, &project.to_string(), theirs, ACTOR)
            .unwrap();
        link(&fixture.hub, NODE_A, &node);

        assert_eq!(home(&state, project), theirs);
        assert_eq!(space_of(&state, session), Some(ours));
    }

    /// Two spaces can have a clone of one repository with a marker. The hub may
    /// see the clone here last, as when this machine was away.
    #[test_case(|[_, theirs]| theirs ; "in_another_space")]
    #[test_case(|_| GENERAL ; "in_general")]
    fn a_marker_the_hub_saw_first_moves_no_session_of_a_node(of: fn([SpaceId; 2]) -> SpaceId) {
        run_in_process();
        let fixture = Fixture::new();
        let spaces = [FIRST, SECOND].map(|name| space(&fixture.hub_state, name));
        let [first, theirs] = [spaces[0], of(spaces)];
        let node = fixture.node(NODE_A);
        link(&fixture.hub, NODE_A, &node);
        let state = fixture.state(NODE_A);
        let project = ProjectId::generate();
        fixture.marked_on_hub(project, first);
        let clone = fixture.folder(NODE_A, SECOND);
        write_marker(&clone, project, false).unwrap();
        Resolver::new(state.clone(), true).project_at(&clone, theirs, NOW);
        let session = session_in(&state, &clone, theirs);

        link(&fixture.hub, NODE_A, &node);

        assert_eq!(home(&state, project), first);
        assert_eq!(space_of(&state, session), Some(theirs));
    }

    /// A machine keeps a project that the user deleted on the hub. A clone with
    /// its marker, there or on another machine, brings it back to the hub.
    #[test_case(HUB, |spaces| spaces ; "in_another_space")]
    #[test_case(HUB, |[ours, _]| [ours, GENERAL] ; "in_general")]
    #[test_case(HUB, |[_, theirs]| [GENERAL, theirs] ; "in_another_space_than_general")]
    #[test_case(NODE_B, |[ours, _]| [ours, ours] ; "in_its_space_on_another_node")]
    fn a_deleted_project_that_a_marker_brings_back_moves_no_session_of_a_node(
        machine: &str,
        of: fn([SpaceId; 2]) -> [SpaceId; 2],
    ) {
        run_in_process();
        let fixture = Fixture::new();
        let spaces = [FIRST, SECOND].map(|name| space(&fixture.hub_state, name));
        let [ours, theirs] = of(spaces);
        let project = fixture.hub_clone(ours, true);
        fixture.node_project(NODE_A, FIRST, REMOTE, true);
        let nodes = [NODE_B, NODE_A].map(|id| (id, fixture.node(id)));
        let sync = || {
            for (id, node) in &nodes {
                link(&fixture.hub, id, node);
            }
        };
        sync();
        let state = fixture.state(NODE_A);
        let session = session_in(&state, &fixture.folder(NODE_A, FIRST), ours);
        let hub = open(&fixture.hub_state).unwrap();
        assert!(hub.project_registry().delete(project).unwrap());
        sync();
        assert_eq!(home(&state, project), ours);

        let clone = fixture.folder(machine, SECOND);
        write_marker(&clone, project, false).unwrap();
        Resolver::new(fixture.state(machine), true).project_at(&clone, theirs, NOW);
        sync();

        assert_eq!(space_of(&state, session), Some(ours));
        for state in [&fixture.hub_state, &state] {
            assert_eq!(home(state, project), ours);
        }
    }

    /// The machine that issued the project is linked only after the user
    /// deleted it on the hub, which has another clone of the repository.
    #[test_case(|[ours, _]| [ours, GENERAL] ; "of_general")]
    #[test_case(|[_, theirs]| [GENERAL, theirs] ; "of_another_space")]
    fn a_deleted_project_that_joins_another_one_moves_no_session_of_a_node(
        of: fn([SpaceId; 2]) -> [SpaceId; 2],
    ) {
        run_in_process();
        let fixture = Fixture::new();
        let spaces = [FIRST, SECOND].map(|name| space(&fixture.hub_state, name));
        let [ours, theirs] = of(spaces);
        let project = fixture.node_project(NODE_B, SECOND, REMOTE, true);
        fixture.marked_on_hub(project, ours);
        let node = fixture.node(NODE_A);
        link(&fixture.hub, NODE_A, &node);
        let state = fixture.state(NODE_A);
        let clone = fixture.folder(NODE_A, FIRST);
        write_marker(&clone, project, false).unwrap();
        Resolver::new(state.clone(), true).project_at(&clone, ours, NOW);
        let session = session_in(&state, &clone, ours);
        link(&fixture.hub, NODE_A, &node);
        assert_eq!(home(&state, project), ours);

        fixture.hub_clone(theirs, true);
        let hub = open(&fixture.hub_state).unwrap();
        assert!(hub.project_registry().delete(project).unwrap());
        link(&fixture.hub, NODE_B, &fixture.node(NODE_B));
        link(&fixture.hub, NODE_A, &node);

        assert_eq!(space_of(&state, session), Some(ours));
        assert_eq!(home(&state, project), ours);
    }

    /// The hub of a machine can be managed by another hub itself, which never
    /// hears of a project that the machine made. Somebody opens a clone with its
    /// marker on the upper hub, or on the lower one after the user deleted the
    /// project there.
    #[test_case(HUB, |_| GENERAL ; "in_general")]
    #[test_case(HUB, |[ours, _]| ours ; "in_another_space")]
    #[test_case(NODE_A, |[ours, _]| ours ; "of_a_project_deleted_on_its_own_hub")]
    fn a_marker_on_the_hub_of_a_hub_moves_no_session_of_a_node(
        machine: &str,
        of: fn([SpaceId; 2]) -> SpaceId,
    ) {
        run_in_process();
        let fixture = Fixture::new();
        let spaces = [FIRST, SECOND].map(|name| space(&fixture.hub_state, name));
        let [ours, theirs] = [of(spaces), spaces[1]];
        let [between, state] = [NODE_A, NODE_B].map(|id| fixture.state(id));
        let below = HubProjects::open(&between).unwrap();
        let above = fixture.node(NODE_A);
        let node = NodeProjects::open(&state, NODE_A.to_owned(), None).unwrap();
        let sync = || {
            link(&fixture.hub, NODE_A, &above);
            link(&below, NODE_B, &node);
        };
        sync();
        let project = fixture.node_project(NODE_B, FIRST, REMOTE, true);
        let database = open(&state).unwrap();
        database.project_registry().place(project, ours).unwrap();
        let session = session_in(&state, &fixture.folder(NODE_B, FIRST), ours);
        sync();
        assert_eq!(home(&between, project), ours);

        if machine == NODE_A {
            let database = open(&between).unwrap();
            assert!(database.project_registry().delete(project).unwrap());
        }
        let clone = fixture.folder(machine, SECOND);
        write_marker(&clone, project, false).unwrap();
        Resolver::new(fixture.state(machine), true).project_at(&clone, theirs, NOW);
        sync();

        assert_eq!(space_of(&state, session), Some(ours));
    }

    /// The hub of a machine, which another hub begins to manage, has a clone of
    /// a repository that is in a space of that hub. The sessions of both stay
    /// in General, as with every folder that joins a project.
    #[test_case(|_, _| () ; "that_never_left_general")]
    #[test_case(|hub, project| {
        let own = space(hub, SECOND);
        let hub = open(hub).unwrap();
        hub.project_registry().place(project, own).unwrap();
        hub.spaces().delete(own, GENERAL, ACTOR).unwrap();
    } ; "that_came_back_to_general")]
    fn a_match_on_the_hub_of_a_hub_moves_no_session_of_a_node(before: fn(&StateDir, ProjectId)) {
        run_in_process();
        let fixture = Fixture::new();
        let theirs = space(&fixture.hub_state, FIRST);
        let above = fixture.hub_clone(theirs, true);
        let [between, state] = [NODE_A, NODE_B].map(|id| fixture.state(id));
        let project = fixture.node_project(NODE_A, FIRST, REMOTE, true);
        before(&between, project);
        fixture.node_project(NODE_B, FIRST, REMOTE, true);
        let below = HubProjects::open(&between).unwrap();
        let node = NodeProjects::open(&state, NODE_A.to_owned(), None).unwrap();
        link(&below, NODE_B, &node);
        let session = session_in(&state, &fixture.folder(NODE_B, FIRST), GENERAL);

        link(&fixture.hub, NODE_A, &fixture.node(NODE_A));
        link(&below, NODE_B, &node);

        assert_eq!(canonical(&state, project), above);
        assert_eq!(home(&state, above), theirs);
        assert_eq!(space_of(&state, session), Some(GENERAL));
    }

    /// While the hub of a machine was away from its own hub, the user merged the
    /// project of the machine into one of that hub, and moved another one on the
    /// upper hub. Their history joins the two only after that move.
    #[test]
    fn a_merge_before_a_match_on_the_hub_of_a_hub_moves_no_session_of_a_node() {
        run_in_process();
        let fixture = Fixture::new();
        let theirs = space(&fixture.hub_state, FIRST);
        let above = fixture.hub_project(REMOTE);
        let [between, state] = [NODE_A, NODE_B].map(|id| fixture.state(id));
        fixture.node_project(NODE_A, FIRST, REMOTE, true);
        let project = fixture.node_project(NODE_B, FIRST, OTHER_REMOTE, true);
        let below = HubProjects::open(&between).unwrap();
        let upper = fixture.node(NODE_A);
        let node = NodeProjects::open(&state, NODE_A.to_owned(), None).unwrap();
        let sync = || {
            link(&fixture.hub, NODE_A, &upper);
            link(&below, NODE_B, &node);
        };
        sync();
        let session = session_in(&state, &fixture.folder(NODE_B, FIRST), GENERAL);

        let own = fixture.node_project(NODE_A, SECOND, REMOTE, true);
        open(&between)
            .unwrap()
            .project_registry()
            .merge(project, own)
            .unwrap();
        open(&fixture.hub_state)
            .unwrap()
            .spaces()
            .set_home(ItemKind::Project, &above.to_string(), theirs, ACTOR)
            .unwrap();
        sync();

        assert_eq!(canonical(&state, project), above);
        assert_eq!(space_of(&state, session), Some(GENERAL));
    }

    /// While the machine was away, the user deleted the space of the project on
    /// its hub, and another hub, which has the project elsewhere, began to
    /// manage that one.
    #[test_case(|fixture, _, theirs| {
        fixture.hub_clone(theirs, true);
    } ; "with_a_match")]
    #[test_case(|fixture, project, theirs| {
        fixture.marked_on_hub(project, theirs);
    } ; "with_a_marker")]
    fn a_space_that_ended_on_the_hub_of_a_hub_leaves_no_session_to_another_one(
        above: fn(&Fixture, ProjectId, SpaceId),
    ) {
        run_in_process();
        let fixture = Fixture::new();
        let [between, state] = [NODE_A, NODE_B].map(|id| fixture.state(id));
        let own = space(&between, SECOND);
        let project = fixture.node_project(NODE_A, FIRST, REMOTE, true);
        let database = open(&between).unwrap();
        let spaces = database.spaces();
        spaces
            .set_home(ItemKind::Project, &project.to_string(), own, ACTOR)
            .unwrap();
        fixture.node_project(NODE_B, FIRST, REMOTE, true);
        let below = HubProjects::open(&between).unwrap();
        let node = NodeProjects::open(&state, NODE_A.to_owned(), None).unwrap();
        link(&below, NODE_B, &node);
        assert_eq!(home(&state, project), own);
        let session = session_in(&state, &fixture.folder(NODE_B, FIRST), own);

        spaces.delete(own, GENERAL, ACTOR).unwrap();
        let theirs = space(&fixture.hub_state, FIRST);
        above(&fixture, project, theirs);
        link(&fixture.hub, NODE_A, &fixture.node(NODE_A));
        link(&below, NODE_B, &node);

        assert_eq!(home(&state, canonical(&state, project)), theirs);
        assert_eq!(space_of(&state, session), Some(GENERAL));
    }

    /// The hub answers for what the machine `id` made, as one on a version
    /// without spaces does.
    fn answered_without_spaces(hub: &HubProjects, id: &str, node: &NodeProjects) {
        let offered = node.offer(&BTreeSet::new(), false).unwrap();
        for answer in hub.offer(id, &offered, &BTreeMap::new(), NOW).unwrap() {
            node.take(&answer, None, NOW).unwrap();
        }
    }

    /// The user moved the project on the hub before a clone brought it to the
    /// machine by its marker. A hub answered for it while none managed the
    /// machine.
    #[test_case(|_| (), link_with_a_space_of_its_own ; "with_a_space_of_its_own")]
    #[test_case(|_| (), link_with_general_paused ; "with_general_paused")]
    #[test_case(managed_once, link_to_another_hub ; "by_another_hub")]
    fn an_answer_without_its_spaces_moves_no_session(before: fn(&Fixture), answered: fn(&Fixture)) {
        run_in_process();
        let fixture = Fixture::new();
        let theirs = space(&fixture.hub_state, FIRST);
        let project = fixture.hub_project(REMOTE);
        before(&fixture);
        open(&fixture.hub_state)
            .unwrap()
            .spaces()
            .set_home(ItemKind::Project, &project.to_string(), theirs, ACTOR)
            .unwrap();
        let (state, clone) = (fixture.state(NODE_A), fixture.folder(NODE_A, FIRST));
        write_marker(&clone, project, false).unwrap();
        Resolver::new(state.clone(), true).project_at(&clone, GENERAL, NOW);
        let session = session_in(&state, &clone, GENERAL);
        answered(&fixture);

        link(&fixture.hub, NODE_A, &fixture.node(NODE_A));

        assert_eq!(home(&state, project), theirs);
        assert_eq!(space_of(&state, session), Some(GENERAL));
    }

    /// The machine cannot know that it had the project before that move.
    #[test]
    fn a_project_that_moved_while_no_hub_managed_its_node_comes_alone() {
        run_in_process();
        let fixture = Fixture::new();
        let project = fixture.node_project(NODE_A, FIRST, REMOTE, true);
        let state = fixture.state(NODE_A);
        let session = session_in(&state, &fixture.folder(NODE_A, FIRST), GENERAL);
        managed_once(&fixture);
        let theirs = space(&fixture.hub_state, FIRST);
        open(&fixture.hub_state)
            .unwrap()
            .spaces()
            .set_home(ItemKind::Project, &project.to_string(), theirs, ACTOR)
            .unwrap();

        link(&fixture.hub, NODE_A, &fixture.node(NODE_A));

        assert_eq!(home(&state, project), theirs);
        assert_eq!(space_of(&state, session), Some(GENERAL));
    }

    #[test]
    fn a_project_that_only_another_hub_answered_for_is_offered_again() {
        let fixture = Fixture::new();
        space(&fixture.hub_state, FIRST);
        managed_once(&fixture);
        let project = fixture.node_project(NODE_A, FIRST, REMOTE, true);
        link_to_another_hub(&fixture);

        link(&fixture.hub, NODE_A, &fixture.node(NODE_A));

        let hub = open(&fixture.hub_state).unwrap();
        assert!(hub.project_registry().get(project).unwrap().is_some());
    }

    /// Without that evidence a clone on another machine finds no project to join.
    /// A node offers what it has once the spaces of the hub apply.
    #[test]
    fn a_node_that_was_removed_and_linked_again_tells_its_evidence_again() {
        let fixture = Fixture::new();
        let project = fixture.adopted(NODE_A, REMOTE);
        forget_node(&fixture.hub_state, NODE_A).unwrap();
        let machine = open(&fixture.state(NODE_A)).unwrap();
        machine.spaces().release(None).unwrap();
        let (tree, _) = fixture.sent_to(NODE_A);
        machine.spaces().install(HUB, &tree).unwrap();
        link(&fixture.hub, NODE_A, &fixture.node(NODE_A));

        let clone = fixture.adopted(NODE_B, REMOTE);

        assert_eq!(canonical(&fixture.state(NODE_B), clone), project);
    }

    /// The hub always had the project in that space. The machine joined it by
    /// its history on a version without spaces.
    #[test]
    fn the_first_spaces_move_no_session_with_a_project_nobody_moved() {
        run_in_process();
        let fixture = Fixture::new();
        let theirs = space(&fixture.hub_state, FIRST);
        let project = fixture.hub_clone(theirs, true);
        let local = fixture.node_project(NODE_A, FIRST, REMOTE, true);
        let state = fixture.state(NODE_A);
        let session = session_in(&state, &fixture.folder(NODE_A, FIRST), GENERAL);
        answered_without_spaces(&fixture.hub, NODE_A, &fixture.node(NODE_A));
        assert_eq!(canonical(&state, local), project);

        link(&fixture.hub, NODE_A, &fixture.node(NODE_A));

        assert_eq!(home(&state, project), theirs);
        assert_eq!(space_of(&state, session), Some(GENERAL));
    }

    /// While the machine was away, a clone with another remote got a project of
    /// its own, and the user merged the one of the hub into it. The hub answers
    /// with a merge the other way round.
    fn merged_the_other_way_round(fixture: &Fixture) -> (ProjectId, NodeProjects) {
        let project = fixture.hub_project(REMOTE);
        fixture.node_project(NODE_A, FIRST, REMOTE, true);
        let node = fixture.node(NODE_A);
        link(&fixture.hub, NODE_A, &node);
        let own = fixture.node_project(NODE_A, SECOND, OTHER_REMOTE, true);
        open(&fixture.state(NODE_A))
            .unwrap()
            .project_registry()
            .merge(project, own)
            .unwrap();
        link(&fixture.hub, NODE_A, &node);
        (project, node)
    }

    /// A node offers again at once what is still open after an answer.
    #[test]
    fn a_project_merged_the_other_way_round_is_offered_once() {
        let fixture = Fixture::new();
        let (_, node) = merged_the_other_way_round(&fixture);

        assert!(node.offer(&BTreeSet::new(), true).unwrap().is_empty());
    }

    #[test]
    fn a_project_merged_the_other_way_round_takes_its_sessions_along() {
        run_in_process();
        let fixture = Fixture::new();
        let theirs = space(&fixture.hub_state, FIRST);
        let (project, node) = merged_the_other_way_round(&fixture);
        let state = fixture.state(NODE_A);
        let session = session_in(&state, &fixture.folder(NODE_A, FIRST), GENERAL);

        open(&fixture.hub_state)
            .unwrap()
            .spaces()
            .set_home(ItemKind::Project, &project.to_string(), theirs, ACTOR)
            .unwrap();
        link(&fixture.hub, NODE_A, &node);

        assert_eq!(space_of(&state, session), Some(theirs));
    }

    /// While the machine was away, the user moved the project on the hub. A clone
    /// brought it to the machine by its marker, and the user merged it there into
    /// the one of another clone, which the hub turns round.
    #[test]
    fn a_project_of_a_marker_that_was_merged_the_other_way_round_comes_alone() {
        run_in_process();
        let fixture = Fixture::new();
        let theirs = space(&fixture.hub_state, FIRST);
        let project = fixture.hub_project(REMOTE);
        let (state, node) = (fixture.state(NODE_A), fixture.node(NODE_A));
        link(&fixture.hub, NODE_A, &node);
        open(&fixture.hub_state)
            .unwrap()
            .spaces()
            .set_home(ItemKind::Project, &project.to_string(), theirs, ACTOR)
            .unwrap();
        let clone = fixture.folder(NODE_A, FIRST);
        write_marker(&clone, project, false).unwrap();
        Resolver::new(state.clone(), true).project_at(&clone, GENERAL, NOW);
        let session = session_in(&state, &clone, GENERAL);
        let own = fixture.node_project(NODE_A, SECOND, REMOTE, true);
        let machine = open(&state).unwrap();
        machine.project_registry().merge(project, own).unwrap();

        link(&fixture.hub, NODE_A, &node);

        assert_eq!(canonical(&state, own), project);
        assert_eq!(home(&state, project), theirs);
        assert_eq!(space_of(&state, session), Some(GENERAL));
    }

    /// While the machine was away, the user moved the project on the hub and
    /// then deleted the space it was in. The hub never heard of the notes.
    #[test]
    fn what_a_project_takes_along_does_not_go_to_the_heir_of_its_former_space() {
        run_in_process();
        let fixture = Fixture::new();
        let [ours, theirs] = [FIRST, SECOND].map(|name| space(&fixture.hub_state, name));
        let project = fixture.hub_clone(ours, true);
        fixture.node_project(NODE_A, FIRST, REMOTE, true);
        let node = fixture.node(NODE_A);
        link(&fixture.hub, NODE_A, &node);
        let state = fixture.state(NODE_A);
        let session = session_in(&state, &fixture.folder(NODE_A, FIRST), ours);
        shown_in(&state, FIRST, ours, &[project]);

        let hub = open(&fixture.hub_state).unwrap();
        hub.spaces()
            .set_home(ItemKind::Project, &project.to_string(), theirs, ACTOR)
            .unwrap();
        hub.spaces().delete(ours, GENERAL, ACTOR).unwrap();
        link(&fixture.hub, NODE_A, &node);

        assert_eq!(space_of(&state, session), Some(theirs));
        let tree = open(&state).unwrap().spaces().tree().unwrap();
        assert_eq!(tree.home(ItemKind::Memory, FIRST), theirs);
    }

    /// The hub of the machine learned at once that the project moved and that the
    /// space it was in is gone. It was never in General there, where the machine
    /// has it because it does not know the spaces yet.
    #[test]
    fn a_space_that_ended_after_a_move_takes_no_session_out_of_general() {
        run_in_process();
        let fixture = Fixture::new();
        let [ours, theirs] = [FIRST, SECOND].map(|name| space(&fixture.hub_state, name));
        let project = fixture.hub_clone(ours, true);
        let [between, state] = [NODE_A, NODE_B].map(|id| fixture.state(id));
        fixture.node_project(NODE_A, FIRST, REMOTE, true);
        let above = fixture.node(NODE_A);
        link(&fixture.hub, NODE_A, &above);
        let local = fixture.node_project(NODE_B, FIRST, REMOTE, true);
        let below = HubProjects::open(&between).unwrap();
        let node = NodeProjects::open(&state, NODE_A.to_owned(), None).unwrap();
        answered_without_spaces(&below, NODE_B, &node);
        assert_eq!(canonical(&state, local), project);
        let session = session_in(&state, &fixture.folder(NODE_B, FIRST), GENERAL);

        let hub = open(&fixture.hub_state).unwrap();
        hub.spaces()
            .set_home(ItemKind::Project, &project.to_string(), theirs, ACTOR)
            .unwrap();
        hub.spaces().delete(ours, GENERAL, ACTOR).unwrap();
        link(&fixture.hub, NODE_A, &above);
        link(&below, NODE_B, &node);

        assert_eq!(home(&state, project), theirs);
        assert_eq!(space_of(&state, session), Some(GENERAL));
    }

    /// The user ended the share of a project and then deleted it on the hub
    /// while the machine was away. Nobody can end the share on the machine.
    #[test]
    fn a_share_that_ended_before_its_project_was_deleted_ends_on_a_node_too() {
        let fixture = Fixture::new();
        let [ours, theirs] = [FIRST, SECOND].map(|name| space(&fixture.hub_state, name));
        let project = fixture.hub_clone(ours, true);
        let (hub, item) = (open(&fixture.hub_state).unwrap(), project.to_string());
        let shared = |access| {
            hub.spaces()
                .share(ItemKind::Project, &item, theirs, access, ACTOR)
                .unwrap();
        };
        shared(Some(Access::Use));
        fixture.node_project(NODE_A, FIRST, REMOTE, true);
        let node = fixture.node(NODE_A);
        link(&fixture.hub, NODE_A, &node);
        let access = || {
            let tree = open(&fixture.state(NODE_A)).unwrap().spaces().tree();
            tree.unwrap().access(theirs, ItemKind::Project, &item)
        };
        assert_eq!(access(), Some(Access::Use));

        shared(None);
        assert!(hub.project_registry().delete(project).unwrap());
        link(&fixture.hub, NODE_A, &node);

        assert_eq!(access(), None);
    }

    /// The user moved a project of the hub on this machine while no hub managed
    /// it. A later move on the hub takes along only what is in the space it had
    /// there, as with a project that the machine offers.
    #[test_case(|theirs| [GENERAL, theirs] ; "in_general")]
    #[test_case(|theirs| [theirs, GENERAL] ; "in_another_space")]
    fn a_project_of_the_hub_that_moved_on_the_machine_alone_goes_back_alone(
        of: fn(SpaceId) -> [SpaceId; 2],
    ) {
        run_in_process();
        let fixture = Fixture::new();
        let [ours, theirs] = [FIRST, SECOND].map(|name| space(&fixture.hub_state, name));
        let [former, later] = of(theirs);
        let project = fixture.hub_clone(former, true);
        fixture.node_project(NODE_A, FIRST, REMOTE, true);
        let node = fixture.node(NODE_A);
        link(&fixture.hub, NODE_A, &node);
        let state = fixture.state(NODE_A);
        let machine = open(&state).unwrap();
        machine.spaces().release(None).unwrap();
        machine
            .spaces()
            .set_home(ItemKind::Project, &project.to_string(), ours, ACTOR)
            .unwrap();
        let session = session_in(&state, &fixture.folder(NODE_A, FIRST), ours);
        link(&fixture.hub, NODE_A, &node);

        open(&fixture.hub_state)
            .unwrap()
            .spaces()
            .set_home(ItemKind::Project, &project.to_string(), later, ACTOR)
            .unwrap();
        link(&fixture.hub, NODE_A, &node);

        assert_eq!(home(&state, project), later);
        assert_eq!(space_of(&state, session), Some(ours));
    }

    /// The hub moved the project before it let go of the machine, and the user
    /// took it back there. That move says nothing about what came later.
    #[test_case(|spaces, project, former, _| {
        spaces.set_home(ItemKind::Project, project, former, ACTOR)
    } ; "by_a_move")]
    #[test_case(|spaces, _, _, moved| spaces.undo(moved, &BTreeMap::new(), ACTOR) ; "by_undo")]
    fn a_project_taken_back_on_the_machine_alone_goes_to_the_hubs_space_alone(
        take_back: fn(&Spaces<'_>, &str, SpaceId, u64) -> Result<(), SpaceError>,
    ) {
        run_in_process();
        let fixture = Fixture::new();
        let [ours, theirs] = [FIRST, SECOND].map(|name| space(&fixture.hub_state, name));
        let project = fixture.hub_clone(ours, true);
        let item = project.to_string();
        fixture.node_project(NODE_A, FIRST, REMOTE, true);
        let node = fixture.node(NODE_A);
        link(&fixture.hub, NODE_A, &node);
        open(&fixture.hub_state)
            .unwrap()
            .spaces()
            .set_home(ItemKind::Project, &item, theirs, ACTOR)
            .unwrap();
        link(&fixture.hub, NODE_A, &node);
        let state = fixture.state(NODE_A);
        assert_eq!(home(&state, project), theirs);

        let machine = open(&state).unwrap();
        let spaces = machine.spaces();
        let moved = spaces.history(None, None, 1).unwrap()[0].batch;
        spaces.release(None).unwrap();
        take_back(&spaces, &item, ours, moved).unwrap();
        let session = session_in(&state, &fixture.folder(NODE_A, FIRST), ours);
        link(&fixture.hub, NODE_A, &node);

        assert_eq!(home(&state, project), theirs);
        assert_eq!(space_of(&state, session), Some(ours));
    }

    #[test_case(false ; "moved_first")]
    #[test_case(true ; "merged_first")]
    fn a_project_that_moved_and_merged_while_its_node_was_away_takes_its_sessions_along(
        merged_first: bool,
    ) {
        run_in_process();
        let fixture = Fixture::new();
        let [ours, theirs] = [FIRST, SECOND].map(|name| space(&fixture.hub_state, name));
        let moved = fixture.hub_clone(ours, true);
        let kept = fixture.hub_project(OTHER_REMOTE);
        fixture.node_project(NODE_A, FIRST, REMOTE, true);
        let node = fixture.node(NODE_A);
        link(&fixture.hub, NODE_A, &node);
        let state = fixture.state(NODE_A);
        let session = session_in(&state, &fixture.folder(NODE_A, FIRST), ours);

        let hub = open(&fixture.hub_state).unwrap();
        let registry = hub.project_registry();
        registry.place(kept, ours).unwrap();
        let mut projects = vec![kept];
        match merged_first {
            true => registry.merge(moved, kept).unwrap(),
            false => projects.push(moved),
        }
        for project in projects {
            hub.spaces()
                .set_home(ItemKind::Project, &project.to_string(), theirs, ACTOR)
                .unwrap();
        }
        registry.merge(moved, kept).unwrap();
        link(&fixture.hub, NODE_A, &node);

        assert_eq!(canonical(&state, moved), kept);
        assert_eq!(space_of(&state, session), Some(theirs));
        let revision = open(&state).unwrap().spaces().revision().unwrap();
        link(&fixture.hub, NODE_A, &node);
        assert_eq!(open(&state).unwrap().spaces().revision().unwrap(), revision);
    }

    /// The rest may hold what only the space that shares the project knows.
    #[test]
    fn an_undone_move_takes_back_only_what_came_along() {
        run_in_process();
        let fixture = Fixture::new();
        let [ours, theirs] = [FIRST, SECOND].map(|name| space(&fixture.hub_state, name));
        let project = fixture.hub_clone(ours, true);
        let hub = open(&fixture.hub_state).unwrap();
        let (spaces, item) = (hub.spaces(), project.to_string());
        let shared = Some(Access::Use);
        spaces
            .share(ItemKind::Project, &item, theirs, shared, ACTOR)
            .unwrap();
        fixture.node_project(NODE_A, FIRST, REMOTE, true);
        let node = fixture.node(NODE_A);
        link(&fixture.hub, NODE_A, &node);
        let state = fixture.state(NODE_A);
        let cwd = fixture.folder(NODE_A, FIRST);
        let [along, by_hand, there] =
            [ours, ours, theirs].map(|space| session_in(&state, &cwd, space));
        let machine = open(&state).unwrap();
        machine
            .spaces()
            .move_sessions(&[by_hand], theirs, ACTOR)
            .unwrap();
        let notes = [(FIRST, ours), (SECOND, theirs)];
        for (name, space) in notes {
            shown_in(&state, name, space, &[project]);
        }
        let homes_of_notes = || {
            let tree = machine.spaces().tree().unwrap();
            notes.map(|(name, _)| tree.home(ItemKind::Memory, name))
        };

        let hand_over = || {
            spaces
                .set_home(ItemKind::Project, &item, theirs, ACTOR)
                .unwrap();
            link(&fixture.hub, NODE_A, &node);
            spaces.history(None, None, 1).unwrap()[0].batch
        };
        let take_back = |change| {
            spaces.undo(change, &BTreeMap::new(), ACTOR).unwrap();
            link(&fixture.hub, NODE_A, &node);
            assert_eq!(home(&state, project), ours);
        };

        let change = hand_over();
        assert_eq!(space_of(&state, along), Some(theirs));
        assert_eq!(homes_of_notes(), [theirs; 2]);
        let later = session_in(&state, &cwd, theirs);
        take_back(change);

        assert_eq!(space_of(&state, along), Some(ours));
        for session in [by_hand, there, later] {
            assert_eq!(space_of(&state, session), Some(theirs));
        }
        assert_eq!(homes_of_notes(), [ours, theirs]);

        machine
            .spaces()
            .move_sessions(&[along], theirs, ACTOR)
            .unwrap();
        take_back(hand_over());
        assert_eq!(space_of(&state, along), Some(theirs));
    }

    #[test]
    fn a_match_in_the_heir_of_a_deleted_space_takes_a_project_offered_in_it() {
        let fixture = Fixture::new();
        let [deleted, heir] = [FIRST, SECOND].map(|name| space(&fixture.hub_state, name));
        let theirs = fixture.hub_clone(heir, false);
        let own = fixture.node_project(NODE_A, FIRST, REMOTE, true);
        let offered = sole_offer(&fixture.node(NODE_A));
        let hub = open(&fixture.hub_state).unwrap();
        hub.spaces().delete(deleted, heir, ACTOR).unwrap();

        fixture
            .hub
            .offer(NODE_A, &offered, &[(own, deleted)].into(), NOW)
            .unwrap();

        assert_eq!(canonical(&fixture.hub_state, own), theirs);
    }

    #[test_case(|fixture| fixture.adopted(NODE_A, REMOTE), true ; "its_own")]
    #[test_case(|fixture| fixture.hub_project(REMOTE), false ; "one_of_the_hub")]
    #[test_case(|fixture| fixture.adopted(NODE_B, REMOTE), false ; "one_of_another_node")]
    #[test_case(|fixture| {
        let [merged, kept] = [REMOTE, OTHER_REMOTE].map(|remote| fixture.adopted(NODE_A, remote));
        open(&fixture.hub_state).unwrap().project_registry().merge(merged, kept).unwrap();
        merged
    }, false ; "one_the_hub_merged")]
    fn a_report_places_only_what_the_node_made(project: fn(&Fixture) -> ProjectId, placed: bool) {
        let fixture = Fixture::new();
        let project = project(&fixture);
        let space = space(&fixture.hub_state, FIRST);
        let report = SpacesReport {
            projects: [(project, space)].into(),
            ..SpacesReport::default()
        };

        fixture.hub.take_homes(NODE_A, &report).unwrap();

        assert_eq!(home(&fixture.hub_state, project) == space, placed);
    }

    #[test]
    fn a_node_with_spaces_of_its_own_still_merges_its_projects() {
        let fixture = Fixture::new();
        let theirs = fixture.hub_project(REMOTE);
        let local = fixture.node_project(NODE_A, FIRST, REMOTE, true);
        let state = fixture.state(NODE_A);
        space(&state, FIRST);

        let report = link(&fixture.hub, NODE_A, &fixture.node(NODE_A));

        assert_eq!(report.refused, Some(TreeRefusal::OwnSpaces));
        assert_eq!(report.applied, None);
        assert_eq!(canonical(&state, local), theirs);
    }

    /// The hub takes a second checkout for the project that this node moved to a
    /// space of its own.
    #[test]
    fn a_node_with_spaces_of_its_own_merges_none_across_them() {
        let fixture = Fixture::new();
        let theirs = fixture.hub_project(REMOTE);
        let first = fixture.node_project(NODE_A, FIRST, REMOTE, true);
        let state = fixture.state(NODE_A);
        let own = space(&state, FIRST);
        link_refused(&fixture);
        assert_eq!(canonical(&state, first), theirs);
        let machine = open(&state).unwrap();
        machine.project_registry().place(theirs, own).unwrap();
        let second = fixture.node_project(NODE_A, SECOND, REMOTE, true);

        link_refused(&fixture);

        assert_eq!(canonical(&fixture.hub_state, second), theirs);
        assert_eq!(canonical(&state, second), second);
        assert_eq!([theirs, second].map(|id| home(&state, id)), [own, GENERAL]);
        let again = fixture.node(NODE_A).offer(&BTreeSet::new(), false).unwrap();
        assert!(again.is_empty(), "{again:?}");
    }

    /// The user moved one of two projects to a space that only this machine has,
    /// so its hub knows both in General. Any agent can write the remote of the
    /// one into the repository of the other.
    #[test]
    fn a_remote_alone_brings_no_notes_to_a_space_the_hub_does_not_know() {
        run_in_process();
        let fixture = Fixture::new();
        let state = fixture.state(NODE_A);
        let own = space(&state, SECOND);
        let project = fixture.node_project(NODE_A, FIRST, REMOTE, true);
        link_refused(&fixture);
        let machine = open(&state).unwrap();
        machine
            .spaces()
            .set_home(ItemKind::Project, &project.to_string(), own, ACTOR)
            .unwrap();
        let registry = machine.project_registry();
        let clone = registry
            .create(NAME, ProjectKind::Git, LOCAL_NODE, false)
            .unwrap()
            .id;
        let mut known = evidence(&fingerprint(REMOTE, true));
        known.retain(|item| item.kind == EvidenceKind::Remote);
        registry
            .record_evidence(clone, LOCAL_NODE, &known, NOW)
            .unwrap();
        let folder = fixture.folder(NODE_A, SECOND);
        let decision = bound(clone, DecidedBy::Auto);
        store_binding(&state, &folder, REMOTE, true, decision);

        link_refused(&fixture);

        let folders = BoundFolders::read(&registry).unwrap();
        let keeper = folders.keeper(&local_project_id(&folder), None);
        let tree = machine.spaces().tree().unwrap();
        assert_eq!(keeper_home(&tree, keeper), GENERAL);
    }

    /// The collection also shows in a project of the hub that has no folder on
    /// this machine, so the hub never tells it of that one.
    #[test_case(false ; "with_spaces_of_its_own")]
    #[test_case(true ; "that_its_hub_let_go")]
    fn a_collection_of_a_hub_stays_with_a_project_unknown_to_a_machine(managed: bool) {
        run_in_process();
        let fixture = Fixture::new();
        let state = fixture.state(NODE_A);
        let owner = if managed { &fixture.hub_state } else { &state };
        let target = space(owner, SECOND);
        let [project, elsewhere] = [REMOTE, OTHER_REMOTE].map(|remote| fixture.hub_project(remote));
        shown_in(&fixture.hub_state, FIRST, GENERAL, &[project, elsewhere]);
        fixture.node_project(NODE_A, FIRST, REMOTE, true);
        link(&fixture.hub, NODE_A, &fixture.node(NODE_A));
        let hub = HubSync::open(fixture.hub_state.clone()).unwrap();
        hub.share(&Collection::new(FIRST).unwrap(), NODE_A).unwrap();
        let shared: Vec<_> = hub.shared_with(NODE_A).unwrap().into_values().collect();
        let mirror = NodeSync::open(state.clone(), HUB.to_owned()).unwrap();
        assert_eq!(mirror.welcomed(&shared).unwrap().len(), shared.len());
        let machine = open(&state).unwrap();
        machine.spaces().release(None).unwrap();

        let sessions = SessionsByFolder::new();
        move_to_space(&machine, &sessions, &[project], target, ACTOR).unwrap();

        assert_eq!(home(&state, project), target);
        let tree = machine.spaces().tree().unwrap();
        assert_eq!(tree.home(ItemKind::Memory, FIRST), GENERAL);
    }

    /// A hub restored from a backup may not know a space that it sent before.
    #[test_case(|fixture| space(&fixture.state(NODE_A), FIRST) ; "its_own")]
    #[test_case(|fixture| {
        let sent = space(&fixture.hub_state, FIRST);
        link(&fixture.hub, NODE_A, &fixture.node(NODE_A));
        sent
    } ; "one_from_an_earlier_channel")]
    fn a_hub_hears_nothing_of_a_space_it_may_not_know(space: fn(&Fixture) -> SpaceId) {
        let fixture = Fixture::new();
        let space = space(&fixture);
        let [kept, told] = [(FIRST, REMOTE), (SECOND, OTHER_REMOTE)]
            .map(|(folder, remote)| fixture.node_project(NODE_A, folder, remote, true));
        let machine = open(&fixture.state(NODE_A)).unwrap();
        machine.project_registry().place(kept, space).unwrap();
        let node = fixture.node(NODE_A);

        let offered = node.offer(&BTreeSet::new(), false).unwrap();
        let ProjectsFrame::Report { held, folders } = node.report(false).unwrap() else {
            panic!("{NOT_A_REPORT}");
        };

        let offered: Vec<_> = offered.iter().map(|offered| offered.project.id).collect();
        let folders: Vec<_> = folders.iter().map(|folder| folder.project).collect();
        assert_eq!((offered, held), (vec![told], vec![told]));
        assert_eq!(folders, [Some(told)]);
    }

    /// `sent` with a name that no space may have.
    fn damaged(sent: HubTree) -> HubTree {
        let mut sent = serde_json::to_value(sent).unwrap();
        for space in sent["tree"]["spaces"].as_array_mut().unwrap() {
            space["name"] = "".into();
        }
        serde_json::from_value(sent).unwrap()
    }

    /// The node has nowhere to put what it takes from its hub then. An error
    /// would end the channel, which then opens and fails again for ever.
    #[test_case(|backup, _| backup ; "of_a_hub_that_lost_a_space")]
    #[test_case(|_, sent| damaged(sent) ; "that_are_damaged")]
    fn a_node_ignores_an_answer_while_it_refuses_the_spaces(
        refused: fn(HubTree, HubTree) -> HubTree,
    ) {
        let fixture = Fixture::new();
        let node = fixture.node(NODE_A);
        let (backup, _) = fixture.sent_to(NODE_A);
        space(&fixture.hub_state, FIRST);
        link(&fixture.hub, NODE_A, &node);
        let theirs = fixture.hub_project(REMOTE);
        let local = fixture.node_project(NODE_A, FIRST, REMOTE, true);
        let offered = node.offer(&BTreeSet::new(), true).unwrap();
        let answers = fixture
            .hub
            .offer(NODE_A, &offered, &BTreeMap::new(), NOW)
            .unwrap();

        let (sent, _) = fixture.sent_to(NODE_A);
        let refused = refused(backup, sent.clone());

        assert_eq!(node.take(&answers[0], Some(&refused), NOW).unwrap(), None);

        let state = fixture.state(NODE_A);
        assert_eq!(canonical(&state, local), local);
        node.take(&answers[0], Some(&sent), NOW).unwrap();
        assert_eq!(canonical(&state, local), theirs);
    }

    #[test]
    fn an_answer_that_fails_takes_its_spaces_back() {
        let fixture = Fixture::new();
        let project = fixture.hub_project(REMOTE);
        let node = fixture.node(NODE_A);
        space(&fixture.hub_state, FIRST);
        let (tree, _) = fixture.sent_to(NODE_A);
        let too_many = ProjectsFrame::Registry {
            aliases: vec![(project, project); MAX_LISTED + 1],
            projects: Vec::new(),
        };

        assert!(node.take(&too_many, Some(&tree), NOW).is_err());

        let machine = open(&fixture.state(NODE_A)).unwrap();
        assert_eq!(machine.spaces().tree().unwrap(), SpaceTree::default());
    }

    /// One in General too: its agent may have to come back there.
    #[test]
    fn a_node_tells_the_space_of_each_conversation_of_an_agent() {
        let fixture = Fixture::new();
        let state = fixture.state(NODE_A);
        let agents = [GENERAL, space(&state, FIRST)].map(|space| {
            let session = session_in(&state, state.persistent_path(), space);
            let agent = WokenAgent {
                id: &AgentId::generate(),
                generation: 1,
                name: NAME,
                space,
                limits: &Limits::default(),
            };
            MailJournal::open(&state)
                .and_then(|mut journal| journal.bind_session(&agent, &session, NOW))
                .unwrap();
            (session, space)
        });

        let told = fixture
            .node(NODE_A)
            .install(None, &[], &SpacesReport::default())
            .unwrap();

        assert_eq!(told.agents, BTreeMap::from(agents));
    }

    /// The hub ends every session on a machine that refuses its spaces.
    #[test]
    fn spaces_that_could_not_be_stored_are_not_refused() {
        let fixture = Fixture::new();
        let node = fixture.node(NODE_A);
        let before = link(&fixture.hub, NODE_A, &node);
        let (tree, spent) = fixture.sent_to(NODE_A);
        fault::at(Fault::SpacesRead, || Err(io::Error::other(DISK_FULL)));

        let installed = node.install(Some(&tree), &spent, &before);

        assert!(matches!(
            installed,
            Err(ProjectsSyncError::Space(SpaceError::Storage(_)))
        ));
    }

    /// The heir's total holds what the deleted space spent already, and the
    /// node hands that over itself once it applies the deletion.
    #[test]
    fn what_was_spent_waits_for_its_spaces() {
        let fixture = Fixture::new();
        let [deleted, heir] = [FIRST, SECOND].map(|name| space(&fixture.hub_state, name));
        let hub = open(&fixture.hub_state).unwrap();
        let spend = SpaceSpend::new(1.0, 1);
        hub.spaces().charge(deleted, spend).unwrap();
        let node = fixture.node(NODE_A);
        let before = link(&fixture.hub, NODE_A, &node);
        hub.spaces().delete(deleted, heir, ACTOR).unwrap();
        let (tree, spent) = fixture.sent_to(NODE_A);
        let refused = HubTree {
            gone: BTreeMap::new(),
            ..tree.clone()
        };

        let after = node.install(Some(&refused), &spent, &before).unwrap();
        assert_eq!(after.refused, Some(TreeRefusal::OwnSpaces));
        assert_eq!(after.applied, before.applied);
        node.install(Some(&tree), &spent, &after).unwrap();

        let machine = open(&fixture.state(NODE_A)).unwrap();
        let counted = machine
            .spaces()
            .spend(&[heir].into(), 0..u32::MAX.into())
            .unwrap();
        assert_eq!(counted, spend);
    }

    #[test]
    fn spend_is_told_while_spaces_are_in_use_and_for_a_whole_month() {
        let fixture = Fixture::new();
        let hub = open(&fixture.hub_state).unwrap();
        hub.spaces()
            .charge(GENERAL, SpaceSpend::new(1.0, 1))
            .unwrap();
        let later = now_millis() + LONGEST_MONTH * DAY_MS;
        let told = || fixture.hub.spaces(NODE_A, later).unwrap().1;

        assert_eq!(told(), None);
        space(&fixture.hub_state, FIRST);
        assert!(matches!(told(), Some(ProjectsFrame::Spent { days }) if days.len() == 1));
    }

    #[test]
    fn spaces_arrive_as_they_were_sent() {
        let fixture = Fixture::new();
        let [deleted, heir] = [FIRST, SECOND].map(|name| space(&fixture.hub_state, name));
        let project = fixture.hub_project(REMOTE);
        let hub = open(&fixture.hub_state).unwrap();
        let spaces = hub.spaces();
        spaces.changed(heir, |space| {
            space.limits.budget = Some(Budget {
                usd: Some(0.1),
                tokens: Some(1),
                per: BudgetPeriod::Day,
            });
        });
        spaces.charge(heir, SpaceSpend::new(0.1, 1)).unwrap();
        spaces.delete(deleted, heir, ACTOR).unwrap();
        let (tree, days) = fixture.sent_to(NODE_A);
        let frames = [
            ProjectsFrame::Spaces(tree),
            ProjectsFrame::Spent { days },
            ProjectsFrame::SpacesReport(SpacesReport {
                applied: Some(1),
                refused: Some(TreeRefusal::Failed),
                computers: [(COMPUTER.to_owned(), heir)].into(),
                projects: [(project, heir)].into(),
                agents: [(SessionId::generate(), heir)].into(),
            }),
        ];

        let mut wire = Vec::new();
        for frame in &frames {
            block_on(write_frame(&mut wire, frame)).unwrap();
        }

        let mut reader = Cursor::new(wire);
        for frame in frames {
            assert_eq!(block_on(read_frame(&mut reader)).unwrap(), Some(frame));
        }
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
