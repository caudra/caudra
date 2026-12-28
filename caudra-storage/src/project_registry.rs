//! The registry behind project identity: the projects this machine knows, the
//! ids merged into others, the evidence that ties folders to projects, and
//! which project each folder is bound to, on this machine and, on a hub, on
//! each linked node. Matching evidence to projects happens above storage.
//!
//! Every id the registry hands out is canonical: reads and writes follow
//! aliases, and a merge rewrites every row that named the merged id, so no
//! alias ever points at another alias.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::auth::now_millis;
use crate::columns::{UnknownVariant, parse_column, text_enum};
use crate::id::SpaceId;
use crate::project_identity::ProjectId;
use crate::scope::Scope;
use crate::sessions::{SessionDatabase, SessionError, from_i64, to_i64};
use crate::spaces::{self, ItemKind, SpaceError};

/// The node an issuer or reporter is when it is this machine.
pub const LOCAL_NODE: &str = "self";
const FIRST_REVISION: u64 = 1;
/// Who the history of a space names when a project was created, deleted or
/// became another one.
const SPACE_ACTOR: &str = "projects";
const PROJECT_ID_FIELD: &str = "projects.id";
const PROJECT_KIND_FIELD: &str = "projects.kind";
const CREATED_FIELD: &str = "projects.created_ms";
const REVISION_FIELD: &str = "projects.revision";
const ALIAS_FIELD: &str = "project_aliases.alias";
const ALIAS_TARGET_FIELD: &str = "project_aliases.project_id";
const EVIDENCE_PROJECT_FIELD: &str = "project_evidence.project_id";
const EVIDENCE_KIND_FIELD: &str = "project_evidence.kind";
const FIRST_SEEN_FIELD: &str = "project_evidence.first_seen_ms";
const LAST_SEEN_FIELD: &str = "project_evidence.last_seen_ms";
const BINDING_PROJECT_FIELD: &str = "project binding project_id";
const BINDING_STATE_FIELD: &str = "project binding state";
const DECIDED_BY_FIELD: &str = "project binding decided_by";
const CANDIDATES_FIELD: &str = "project binding candidates";
const FINGERPRINTED_FIELD: &str = "project_bindings.fingerprinted_ms";
const BOUND_FIELD: &str = "project_bindings.bound_ms";
const BINDING_SEEN_FIELD: &str = "project_bindings.last_seen_ms";
const ABSENT_FIELD: &str = "project_bindings.absent_ms";
const NODE_UPDATED_FIELD: &str = "project_node_bindings.updated_ms";

pub(crate) const TABLES: &str = r#"
CREATE TABLE projects (
    id          TEXT PRIMARY KEY,
    name        TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    kind        TEXT NOT NULL CHECK(kind IN ('git', 'folder')),
    issued_by   TEXT NOT NULL,
    created_ms  INTEGER NOT NULL,
    revision    INTEGER NOT NULL DEFAULT 1 CHECK(revision >= 1),
    synced      INTEGER NOT NULL DEFAULT 0 CHECK(synced IN (0, 1))
) STRICT, WITHOUT ROWID;
CREATE TABLE project_aliases (
    alias      TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    CHECK(alias != project_id)
) STRICT, WITHOUT ROWID;
CREATE TABLE project_evidence (
    project_id    TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    kind          TEXT NOT NULL CHECK(kind IN ('remote', 'root', 'name', 'package')),
    value         TEXT NOT NULL,
    node          TEXT NOT NULL,
    first_seen_ms INTEGER NOT NULL,
    last_seen_ms  INTEGER NOT NULL,
    PRIMARY KEY(project_id, kind, value, node)
) STRICT, WITHOUT ROWID;
CREATE INDEX project_evidence_by_value ON project_evidence(kind, value);
CREATE TABLE project_bindings (
    local_id         TEXT PRIMARY KEY,
    project_id       TEXT,
    state            TEXT NOT NULL CHECK(state IN ('bound', 'suggested', 'pending', 'refused', 'stale', 'absent')),
    decided_by       TEXT CHECK(decided_by IN ('auto', 'operator', 'marker')),
    candidates       TEXT NOT NULL DEFAULT '[]',
    fingerprint      TEXT NOT NULL,
    root             TEXT NOT NULL,
    fingerprinted_ms INTEGER NOT NULL,
    bound_ms         INTEGER,
    last_seen_ms     INTEGER NOT NULL,
    absent_ms        INTEGER,
    CHECK(state NOT IN ('bound', 'stale') OR project_id IS NOT NULL),
    CHECK(state NOT IN ('suggested', 'pending') OR project_id IS NULL),
    CHECK(state != 'bound' OR decided_by IS NOT NULL),
    CHECK((state = 'absent') = (absent_ms IS NOT NULL))
) STRICT, WITHOUT ROWID;
CREATE TABLE project_node_bindings (
    node         TEXT NOT NULL,
    local_id     TEXT NOT NULL,
    project_id   TEXT,
    state        TEXT NOT NULL CHECK(state IN ('bound', 'suggested', 'pending', 'refused', 'stale', 'absent')),
    decided_by   TEXT CHECK(decided_by IN ('auto', 'operator', 'marker')),
    candidates   TEXT NOT NULL DEFAULT '[]',
    display_path TEXT NOT NULL,
    updated_ms   INTEGER NOT NULL,
    PRIMARY KEY(node, local_id),
    CHECK(state NOT IN ('bound', 'stale') OR project_id IS NOT NULL),
    CHECK(state NOT IN ('suggested', 'pending') OR project_id IS NULL),
    CHECK(state != 'bound' OR decided_by IS NOT NULL)
) STRICT, WITHOUT ROWID;
"#;

macro_rules! project_columns {
    () => {
        "id, name, description, kind, issued_by, created_ms, revision, synced"
    };
}

macro_rules! binding_columns {
    () => {
        "local_id, project_id, state, decided_by, candidates, fingerprint, root, fingerprinted_ms, \
         bound_ms, last_seen_ms"
    };
}

macro_rules! node_binding_columns {
    () => {
        "node, local_id, project_id, state, decided_by, candidates, display_path, updated_ms"
    };
}

/// Replaces `?1` with `?2` in every candidate list of `$table` that names it,
/// keeping each candidate once at its first position, or drops `?1` when `?2`
/// is NULL.
macro_rules! rewrite_candidates {
    ($table:literal) => {
        concat!(
            "UPDATE ",
            $table,
            " SET candidates = (SELECT json_group_array(candidate ORDER BY position) FROM \
             (SELECT CASE value WHEN ?1 THEN ?2 ELSE value END AS candidate, min(key) AS position \
             FROM json_each(",
            $table,
            ".candidates) WHERE ?2 IS NOT NULL OR value != ?1 GROUP BY candidate)) \
             WHERE EXISTS (SELECT 1 FROM json_each(",
            $table,
            ".candidates) WHERE value = ?1)"
        )
    };
}

/// Inserts the project, or replaces the row of the same id when it holds an
/// older revision. An id merged into another is never inserted again.
const ADOPT_PROJECT: &str = concat!(
    "INSERT INTO projects (",
    project_columns!(),
    ") SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8 \
     WHERE NOT EXISTS (SELECT 1 FROM project_aliases WHERE alias = ?1) \
     ON CONFLICT(id) DO UPDATE SET name = excluded.name, description = excluded.description, \
     kind = excluded.kind, issued_by = excluded.issued_by, created_ms = excluded.created_ms, \
     revision = excluded.revision, synced = excluded.synced \
     WHERE excluded.revision > projects.revision"
);
/// Inserts the project, or replaces the row of the same id whatever revision
/// it holds, keeping its issuer and creation time. An id merged into another
/// is never inserted again.
const TAKE_PROJECT: &str = concat!(
    "INSERT INTO projects (",
    project_columns!(),
    ") SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8 \
     WHERE NOT EXISTS (SELECT 1 FROM project_aliases WHERE alias = ?1) \
     ON CONFLICT(id) DO UPDATE SET name = excluded.name, description = excluded.description, \
     kind = excluded.kind, revision = excluded.revision, synced = excluded.synced"
);
const SELECT_PROJECT: &str = concat!(
    "SELECT ",
    project_columns!(),
    " FROM projects WHERE id = ?1"
);
const SELECT_PROJECTS: &str = concat!(
    "SELECT ",
    project_columns!(),
    " FROM projects ORDER BY created_ms, id"
);
const SELECT_UNSYNCED: &str = concat!(
    "SELECT ",
    project_columns!(),
    " FROM projects WHERE synced = 0 ORDER BY created_ms, id"
);
const EDIT_PROJECT: &str = concat!(
    "UPDATE projects SET name = coalesce(?2, name), description = coalesce(?3, description), \
     revision = revision + 1 WHERE id = ?1 AND revision = ?4 RETURNING ",
    project_columns!()
);
const SELECT_REVISION: &str = "SELECT revision FROM projects WHERE id = ?1";
const MARK_SYNCED: &str = "UPDATE projects SET synced = 1 WHERE id = ?1";
const PROJECT_EXISTS: &str = "SELECT EXISTS(SELECT 1 FROM projects WHERE id = ?1)";
const DELETE_PROJECT: &str = "DELETE FROM projects WHERE id = ?1";
const DELETE_ALIASES_TO: &str = "DELETE FROM project_aliases WHERE project_id = ?1";
const DELETE_ALIAS: &str = "DELETE FROM project_aliases WHERE alias = ?1 AND project_id = ?2";
const REFUSE_BINDINGS: &str = "UPDATE project_bindings SET project_id = NULL, state = 'refused', \
     decided_by = 'operator', absent_ms = NULL WHERE project_id = ?1";
const REFUSE_NODE_BINDINGS: &str = "UPDATE project_node_bindings SET project_id = NULL, \
     state = 'refused', decided_by = 'operator' WHERE project_id = ?1";

const CANONICAL: &str = "SELECT project_id FROM project_aliases WHERE alias = ?1";
const SELECT_ALIASES: &str = "SELECT alias, project_id FROM project_aliases ORDER BY alias";
const RECORD_ALIAS: &str = "INSERT INTO project_aliases (alias, project_id) VALUES (?1, ?2) \
     ON CONFLICT(alias) DO UPDATE SET project_id = excluded.project_id";
const REPOINT_ALIASES: &str = "UPDATE project_aliases SET project_id = ?2 WHERE project_id = ?1";
const MOVE_EVIDENCE: &str = "INSERT INTO project_evidence \
     (project_id, kind, value, node, first_seen_ms, last_seen_ms) \
     SELECT ?2, kind, value, node, first_seen_ms, last_seen_ms FROM project_evidence \
     WHERE project_id = ?1 \
     ON CONFLICT(project_id, kind, value, node) DO UPDATE SET \
     first_seen_ms = min(first_seen_ms, excluded.first_seen_ms), \
     last_seen_ms = max(last_seen_ms, excluded.last_seen_ms)";
const REPOINT_BINDINGS: &str = "UPDATE project_bindings SET project_id = ?2 WHERE project_id = ?1";
const REPOINT_NODE_BINDINGS: &str =
    "UPDATE project_node_bindings SET project_id = ?2 WHERE project_id = ?1";
const REWRITE_CANDIDATES: &str = rewrite_candidates!("project_bindings");
const REWRITE_NODE_CANDIDATES: &str = rewrite_candidates!("project_node_bindings");

const RECORD_EVIDENCE: &str = "INSERT INTO project_evidence \
     (project_id, kind, value, node, first_seen_ms, last_seen_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?5) \
     ON CONFLICT(project_id, kind, value, node) DO UPDATE SET \
     last_seen_ms = max(last_seen_ms, excluded.last_seen_ms)";
const SELECT_EVIDENCE: &str = "SELECT kind, value, node, first_seen_ms, last_seen_ms \
     FROM project_evidence WHERE project_id = ?1 ORDER BY kind, value, node";
const PROJECTS_WITH: &str = "SELECT DISTINCT project_id FROM project_evidence \
     WHERE kind = ?1 AND value = ?2 ORDER BY project_id";
const ROOTS_KNOWN: &str =
    "SELECT EXISTS(SELECT 1 FROM project_evidence WHERE project_id = ?1 AND kind = 'root')";
const DROP_NODE_EVIDENCE: &str = "DELETE FROM project_evidence WHERE node = ?1";

/// An absent folder keeps the time it turned absent, else the time it was
/// last seen; any other state clears it.
const UPSERT_BINDING: &str = concat!(
    "INSERT OR REPLACE INTO project_bindings (",
    binding_columns!(),
    ", absent_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, CASE WHEN ?3 = 'absent' THEN \
     coalesce((SELECT absent_ms FROM project_bindings WHERE local_id = ?1), ?10) END)"
);
const SELECT_BINDING: &str = concat!(
    "SELECT ",
    binding_columns!(),
    " FROM project_bindings WHERE local_id = ?1"
);
const SELECT_BINDINGS: &str = concat!(
    "SELECT ",
    binding_columns!(),
    " FROM project_bindings ORDER BY local_id"
);
const SET_STATE: &str = "UPDATE project_bindings SET \
     bound_ms = CASE WHEN ?2 = 'bound' AND (state != 'bound' OR project_id IS NOT ?3) \
     THEN ?6 ELSE bound_ms END, \
     absent_ms = CASE WHEN ?2 = 'absent' THEN coalesce(absent_ms, ?6) END, \
     state = ?2, project_id = ?3, decided_by = ?4, candidates = ?5 WHERE local_id = ?1";
const TOUCH_BINDING: &str =
    "UPDATE project_bindings SET last_seen_ms = max(last_seen_ms, ?2) WHERE local_id = ?1";
const MARK_ONE_ABSENT: &str = "UPDATE project_bindings SET state = 'absent', absent_ms = ?2 \
     WHERE local_id = ?1 AND state != 'absent'";
/// Forgetting a folder would hand what is kept for it to the folder around it
/// that the user bound, else to General. That may be another space once one
/// other than General has a project.
const PRUNE_ABSENT: &str = "DELETE FROM project_bindings WHERE state = 'absent' AND absent_ms < ?1 \
     AND NOT EXISTS (SELECT 1 FROM space_items WHERE kind = 'project' AND access = 'home')";
const FORGET_BINDING: &str = "DELETE FROM project_bindings WHERE local_id = ?1";

const UPSERT_NODE_BINDING: &str = concat!(
    "INSERT OR REPLACE INTO project_node_bindings (",
    node_binding_columns!(),
    ") VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)"
);
const SELECT_NODE_BINDINGS: &str = concat!(
    "SELECT ",
    node_binding_columns!(),
    " FROM project_node_bindings WHERE ?1 IS NULL OR node = ?1 ORDER BY node, local_id"
);
const DROP_NODE: &str = "DELETE FROM project_node_bindings WHERE node = ?1";

text_enum!(ProjectKind as "project kind" {
    Git = "git",
    Folder = "folder",
});

text_enum!(EvidenceKind as "project evidence kind" {
    Remote = "remote",
    Root = "root",
    Name = "name",
    Package = "package",
});

// Bound and stale bindings name their project, suggested and pending ones
// name none yet, and refused and absent ones may name either.
text_enum!(BindingState as "project binding state" {
    Bound = "bound",
    Suggested = "suggested",
    Pending = "pending",
    Refused = "refused",
    Stale = "stale",
    Absent = "absent",
});

text_enum!(DecidedBy as "project binding decider" {
    Auto = "auto",
    Operator = "operator",
    Marker = "marker",
});

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRecord {
    pub id: ProjectId,
    pub name: String,
    pub description: String,
    pub kind: ProjectKind,
    /// The node that issued the id, or [`LOCAL_NODE`].
    pub issued_by: String,
    /// Unix milliseconds.
    pub created_ms: u64,
    /// Raised by every edit, so an edit made from a stale read conflicts.
    pub revision: u64,
    /// Whether the project belongs to a hub's registry, rather than issued
    /// here and not yet merged into one.
    pub synced: bool,
}

/// The fields an edit changes; `None` keeps the stored value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectEdit<'a> {
    pub name: Option<&'a str>,
    pub description: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evidence {
    pub kind: EvidenceKind,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceRecord {
    pub evidence: Evidence,
    /// The node that reported it, or [`LOCAL_NODE`].
    pub node: String,
    pub first_seen_ms: u64,
    pub last_seen_ms: u64,
}

/// Which of the asked-about evidence one project holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Matches {
    pub remotes: BTreeSet<String>,
    pub roots: BTreeSet<String>,
    /// Whether the project holds any root evidence, matched or not, so a
    /// matcher can tell a different root from an unknown one.
    pub roots_known: bool,
    pub names: BTreeSet<String>,
    pub packages: BTreeSet<String>,
}

impl Matches {
    fn of_kind(&mut self, kind: EvidenceKind) -> &mut BTreeSet<String> {
        match kind {
            EvidenceKind::Remote => &mut self.remotes,
            EvidenceKind::Root => &mut self.roots,
            EvidenceKind::Name => &mut self.names,
            EvidenceKind::Package => &mut self.packages,
        }
    }
}

/// Where a folder stands with its project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub state: BindingState,
    pub project: Option<ProjectId>,
    pub decided_by: Option<DecidedBy>,
    /// The projects suggested for the folder, best first.
    pub candidates: Vec<ProjectId>,
}

/// A folder on this machine, keyed by its path-keyed local project id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    pub local_id: String,
    pub decision: Decision,
    /// JSON the identity layer reads; storage keeps it as given.
    pub fingerprint: String,
    /// The checkout root, for display and for noticing the folder is gone.
    pub root: String,
    pub fingerprinted_ms: u64,
    /// When the folder was last bound to a project other than the one before.
    pub bound_ms: Option<u64>,
    pub last_seen_ms: u64,
}

/// A folder on a linked node, as the hub knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeBinding {
    pub node: String,
    pub local_id: String,
    pub decision: Decision,
    /// The folder's full path on the node.
    pub display_path: String,
    pub updated_ms: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum ProjectRegistryError {
    #[error(transparent)]
    Storage(#[from] SessionError),
    #[error("project candidates could not be encoded: {0}")]
    Encode(#[from] serde_json::Error),
    #[error("project {0} is not in the registry")]
    NotFound(ProjectId),
    #[error(
        "project {project} is at revision {found}, not {expected}: read it again and redo the edit"
    )]
    Conflict {
        project: ProjectId,
        expected: u64,
        found: u64,
    },
    #[error(
        "projects {from} and {into} belong to different spaces; move one of them to the other's space first"
    )]
    Apart { from: ProjectId, into: ProjectId },
    #[error(transparent)]
    Space(#[from] SpaceError),
}

impl From<rusqlite::Error> for ProjectRegistryError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Storage(error.into())
    }
}

/// Typed access to the project registry tables of one database.
pub struct ProjectRegistry<'a> {
    connection: &'a Connection,
}

impl SessionDatabase {
    pub fn project_registry(&self) -> ProjectRegistry<'_> {
        ProjectRegistry {
            connection: self.connection(),
        }
    }
}

impl ProjectRegistry<'_> {
    /// Issues a new project id here.
    pub fn create(
        &self,
        name: &str,
        kind: ProjectKind,
        issued_by: &str,
        synced: bool,
    ) -> Result<ProjectRecord, ProjectRegistryError> {
        let record = ProjectRecord {
            id: ProjectId::generate(),
            name: name.to_owned(),
            description: String::new(),
            kind,
            issued_by: issued_by.to_owned(),
            created_ms: now_millis(),
            revision: FIRST_REVISION,
            synced,
        };
        self.insert(&record)?;
        Ok(record)
    }

    /// Stores a project issued elsewhere under its own id, replacing the
    /// stored row only when `record` holds a newer revision. Returns whether
    /// anything was written; an id merged into another is never stored again.
    pub fn insert(&self, record: &ProjectRecord) -> Result<bool, ProjectRegistryError> {
        self.store(ADOPT_PROJECT, record)
    }

    /// Makes `project`, which was just stored here, belong to `space`, or, if
    /// it was here before, to the space it had then. Else whoever brings its id
    /// back would move what is left of it to their own space.
    pub fn place(&self, project: ProjectId, space: SpaceId) -> Result<(), ProjectRegistryError> {
        let space = self.last_home(project)?.unwrap_or(space);
        Ok(spaces::place(
            self.connection,
            ItemKind::Project,
            &project.to_string(),
            space,
            SPACE_ACTOR,
        )?)
    }

    /// The space `project` was in last, also when it is no longer here, or the
    /// one that took over from that. `None` if nobody ever placed it.
    pub fn last_home(&self, project: ProjectId) -> Result<Option<SpaceId>, ProjectRegistryError> {
        Ok(spaces::last_home(
            self.connection,
            ItemKind::Project,
            &project.to_string(),
        )?)
    }

    /// Records again where `project` belongs, so that the tree for each machine
    /// names it, also one that never left General.
    pub fn affirm_home(&self, project: ProjectId) -> Result<(), ProjectRegistryError> {
        Ok(spaces::affirm(
            self.connection,
            ItemKind::Project,
            &project.to_string(),
            SPACE_ACTOR,
        )?)
    }

    pub fn home(&self, project: ProjectId) -> Result<SpaceId, ProjectRegistryError> {
        Ok(spaces::home(
            self.connection,
            ItemKind::Project,
            &project.to_string(),
        )?)
    }

    /// Stores a project as the registry that owns it holds it: its name,
    /// description, kind and revision replace the stored ones whatever
    /// revision those are at. An id merged into another is never stored
    /// again.
    pub fn take(&self, record: &ProjectRecord) -> Result<bool, ProjectRegistryError> {
        self.store(TAKE_PROJECT, record)
    }

    fn store(&self, query: &str, record: &ProjectRecord) -> Result<bool, ProjectRegistryError> {
        let written = self.connection.prepare_cached(query)?.execute(params![
            record.id.to_string(),
            record.name,
            record.description,
            record.kind.as_str(),
            record.issued_by,
            to_i64(record.created_ms, CREATED_FIELD)?,
            to_i64(record.revision, REVISION_FIELD)?,
            record.synced
        ])?;
        Ok(written > 0)
    }

    /// The project `id` names, following a merge.
    pub fn get(&self, id: ProjectId) -> Result<Option<ProjectRecord>, ProjectRegistryError> {
        Ok(project(self.connection, canonical(self.connection, id)?)?)
    }

    pub fn list(&self) -> Result<Vec<ProjectRecord>, ProjectRegistryError> {
        projects(self.connection, SELECT_PROJECTS)
    }

    /// Edits the project if it is still at `expected_revision`, raising its
    /// revision.
    pub fn update(
        &self,
        id: ProjectId,
        edit: ProjectEdit<'_>,
        expected_revision: u64,
    ) -> Result<ProjectRecord, ProjectRegistryError> {
        let transaction = self.transaction()?;
        let id = canonical(&transaction, id)?;
        let edited = transaction
            .prepare_cached(EDIT_PROJECT)?
            .query_row(
                params![
                    id.to_string(),
                    edit.name,
                    edit.description,
                    to_i64(expected_revision, REVISION_FIELD)?
                ],
                |row| Ok(project_from_row(row)),
            )
            .optional()?;
        let Some(edited) = edited else {
            let found: Option<i64> = transaction
                .prepare_cached(SELECT_REVISION)?
                .query_row([id.to_string()], |row| row.get(0))
                .optional()?;
            return Err(match found {
                Some(found) => ProjectRegistryError::Conflict {
                    project: id,
                    expected: expected_revision,
                    found: from_i64(found, REVISION_FIELD)?,
                },
                None => ProjectRegistryError::NotFound(id),
            });
        };
        let edited = edited?;
        transaction.commit()?;
        Ok(edited)
    }

    /// Deletes the project with its evidence and the aliases that named it.
    /// The folders bound to it become refused, so nothing binds them again
    /// on its own, and it leaves every candidate list.
    pub fn delete(&self, id: ProjectId) -> Result<bool, ProjectRegistryError> {
        let transaction = self.transaction()?;
        let id = canonical(&transaction, id)?.to_string();
        transaction
            .prepare_cached(DELETE_ALIASES_TO)?
            .execute([&id])?;
        transaction
            .prepare_cached(REFUSE_BINDINGS)?
            .execute([&id])?;
        transaction
            .prepare_cached(REFUSE_NODE_BINDINGS)?
            .execute([&id])?;
        for rewrite in [REWRITE_CANDIDATES, REWRITE_NODE_CANDIDATES] {
            transaction
                .prepare_cached(rewrite)?
                .execute(params![id, None::<String>])?;
        }
        let deleted = transaction.prepare_cached(DELETE_PROJECT)?.execute([&id])? > 0;
        if deleted {
            spaces::retire(&transaction, ItemKind::Project, &id, None, SPACE_ACTOR)?;
        }
        transaction.commit()?;
        Ok(deleted)
    }

    /// Marks the project as part of a hub's registry.
    pub fn mark_synced(&self, id: ProjectId) -> Result<bool, ProjectRegistryError> {
        let transaction = self.transaction()?;
        let id = canonical(&transaction, id)?;
        let marked = transaction
            .prepare_cached(MARK_SYNCED)?
            .execute([id.to_string()])?;
        transaction.commit()?;
        Ok(marked > 0)
    }

    /// The projects issued here that no hub's registry holds yet.
    pub fn unsynced(&self) -> Result<Vec<ProjectRecord>, ProjectRegistryError> {
        projects(self.connection, SELECT_UNSYNCED)
    }

    /// The id `id` resolves to: the project it was merged into, or itself.
    pub fn canonical(&self, id: ProjectId) -> Result<ProjectId, ProjectRegistryError> {
        Ok(canonical(self.connection, id)?)
    }

    /// Merges `from` into `into`: `into` takes its evidence, bindings and
    /// candidacies, and `from` becomes an alias of it. `into` stays shared with
    /// the spaces it was shared with before.
    pub fn merge(&self, from: ProjectId, into: ProjectId) -> Result<(), ProjectRegistryError> {
        let transaction = self.transaction()?;
        let from = canonical(&transaction, from)?;
        let into = canonical(&transaction, into)?;
        if from == into {
            return Ok(());
        }
        for id in [from, into] {
            if !exists(&transaction, id)? {
                return Err(ProjectRegistryError::NotFound(id));
            }
        }
        if self.home(from)? != self.home(into)? {
            return Err(ProjectRegistryError::Apart { from, into });
        }
        spaces::retire(
            &transaction,
            ItemKind::Project,
            &from.to_string(),
            Some(&into.to_string()),
            SPACE_ACTOR,
        )?;
        fold(&transaction, from, into)?;
        transaction.commit()?;
        Ok(())
    }

    /// Records that `alias` now resolves to `project`, as when this machine
    /// adopts a hub's id. A project stored under `alias` merges into it and
    /// hands over its space, unless a hub manages this machine. Then only the
    /// hub says where `project` belongs.
    pub fn add_alias(
        &self,
        alias: ProjectId,
        project: ProjectId,
    ) -> Result<(), ProjectRegistryError> {
        let transaction = self.transaction()?;
        let project = canonical(&transaction, project)?;
        if alias == project {
            return Ok(());
        }
        if exists(&transaction, alias)? && !exists(&transaction, project)? {
            return Err(ProjectRegistryError::NotFound(project));
        }
        if spaces::managed_by(&transaction)?.is_some() {
            spaces::forget_merged(
                &transaction,
                ItemKind::Project,
                &alias.to_string(),
                Some(&project.to_string()),
                SPACE_ACTOR,
            )?;
        }
        fold(&transaction, alias, project)?;
        transaction.commit()?;
        Ok(())
    }

    /// Turns round a merge made here of the project of `record` into `alias`:
    /// `record` is stored as in [`Self::take`] and gets all that `alias` has,
    /// which becomes an alias of it. Changes nothing without such a merge.
    pub fn turn_merge(
        &self,
        alias: ProjectId,
        record: &ProjectRecord,
    ) -> Result<(), ProjectRegistryError> {
        let transaction = self.transaction()?;
        let turned = transaction
            .prepare_cached(DELETE_ALIAS)?
            .execute([record.id.to_string(), alias.to_string()])?;
        if turned > 0 {
            self.take(record)?;
            fold(&transaction, alias, record.id)?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// Every alias with the project it resolves to.
    pub fn aliases(&self) -> Result<Vec<(ProjectId, ProjectId)>, ProjectRegistryError> {
        let mut statement = self.connection.prepare_cached(SELECT_ALIASES)?;
        let mut rows = statement.query([])?;
        let mut aliases = Vec::new();
        while let Some(row) = rows.next()? {
            aliases.push((
                project_id(row, 0, ALIAS_FIELD)?,
                project_id(row, 1, ALIAS_TARGET_FIELD)?,
            ));
        }
        Ok(aliases)
    }

    /// Records what `node` saw of `project` at `now`.
    pub fn record_evidence(
        &self,
        project: ProjectId,
        node: &str,
        evidence: &[Evidence],
        now: u64,
    ) -> Result<(), ProjectRegistryError> {
        let transaction = self.transaction()?;
        let project = canonical(&transaction, project)?;
        if !exists(&transaction, project)? {
            return Err(ProjectRegistryError::NotFound(project));
        }
        let project = project.to_string();
        let now = to_i64(now, LAST_SEEN_FIELD)?;
        {
            let mut statement = transaction.prepare_cached(RECORD_EVIDENCE)?;
            for item in evidence {
                statement.execute(params![project, item.kind.as_str(), item.value, node, now])?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    pub fn evidence(
        &self,
        project: ProjectId,
    ) -> Result<Vec<EvidenceRecord>, ProjectRegistryError> {
        let project = canonical(self.connection, project)?;
        let mut statement = self.connection.prepare_cached(SELECT_EVIDENCE)?;
        let mut rows = statement.query([project.to_string()])?;
        let mut records = Vec::new();
        while let Some(row) = rows.next()? {
            records.push(EvidenceRecord {
                evidence: Evidence {
                    kind: parse_column(row, 0, EVIDENCE_KIND_FIELD)?,
                    value: row.get(1)?,
                },
                node: row.get(2)?,
                first_seen_ms: from_i64(row.get(3)?, FIRST_SEEN_FIELD)?,
                last_seen_ms: from_i64(row.get(4)?, LAST_SEEN_FIELD)?,
            });
        }
        Ok(records)
    }

    /// The projects holding `value` as evidence of `kind`, from any node.
    pub fn projects_with(
        &self,
        kind: EvidenceKind,
        value: &str,
    ) -> Result<Vec<ProjectId>, ProjectRegistryError> {
        let mut statement = self.connection.prepare_cached(PROJECTS_WITH)?;
        let mut rows = statement.query([kind.as_str(), value])?;
        let mut projects = Vec::new();
        while let Some(row) = rows.next()? {
            projects.push(project_id(row, 0, EVIDENCE_PROJECT_FIELD)?);
        }
        Ok(projects)
    }

    /// Each project holding any of `evidence`, with what it holds of it.
    pub fn matches(
        &self,
        evidence: &[Evidence],
    ) -> Result<BTreeMap<ProjectId, Matches>, ProjectRegistryError> {
        let mut matches = BTreeMap::<ProjectId, Matches>::new();
        for item in evidence {
            for project in self.projects_with(item.kind, &item.value)? {
                matches
                    .entry(project)
                    .or_default()
                    .of_kind(item.kind)
                    .insert(item.value.clone());
            }
        }
        let mut statement = self.connection.prepare_cached(ROOTS_KNOWN)?;
        for (project, found) in &mut matches {
            found.roots_known = !found.roots.is_empty()
                || statement.query_row([project.to_string()], |row| row.get(0))?;
        }
        Ok(matches)
    }

    pub fn binding(&self, local_id: &str) -> Result<Option<Binding>, ProjectRegistryError> {
        let mut statement = self.connection.prepare_cached(SELECT_BINDING)?;
        let mut rows = statement.query([local_id])?;
        Ok(rows.next()?.map(binding_from_row).transpose()?)
    }

    pub fn bindings(&self) -> Result<Vec<Binding>, ProjectRegistryError> {
        let mut statement = self.connection.prepare_cached(SELECT_BINDINGS)?;
        let mut rows = statement.query([])?;
        let mut bindings = Vec::new();
        while let Some(row) = rows.next()? {
            bindings.push(binding_from_row(row)?);
        }
        Ok(bindings)
    }

    /// Stores the folder's binding as given, with its project ids resolved.
    pub fn upsert_binding(&self, binding: &Binding) -> Result<(), ProjectRegistryError> {
        let transaction = self.transaction()?;
        let decision = StoredDecision::resolve(&transaction, &binding.decision)?;
        transaction
            .prepare_cached(UPSERT_BINDING)?
            .execute(params![
                binding.local_id,
                decision.project,
                decision.state,
                decision.decided_by,
                decision.candidates,
                binding.fingerprint,
                binding.root,
                to_i64(binding.fingerprinted_ms, FINGERPRINTED_FIELD)?,
                binding
                    .bound_ms
                    .map(|bound| to_i64(bound, BOUND_FIELD))
                    .transpose()?,
                to_i64(binding.last_seen_ms, BINDING_SEEN_FIELD)?
            ])?;
        transaction.commit()?;
        Ok(())
    }

    /// Decides the folder's binding, stamping `now` as its bound time when it
    /// becomes bound to a project it was not bound to. Returns whether the
    /// folder has a binding.
    pub fn set_state(
        &self,
        local_id: &str,
        decision: &Decision,
        now: u64,
    ) -> Result<bool, ProjectRegistryError> {
        let transaction = self.transaction()?;
        let decision = StoredDecision::resolve(&transaction, decision)?;
        let updated = transaction.prepare_cached(SET_STATE)?.execute(params![
            local_id,
            decision.state,
            decision.project,
            decision.decided_by,
            decision.candidates,
            to_i64(now, BOUND_FIELD)?
        ])?;
        transaction.commit()?;
        Ok(updated > 0)
    }

    /// Records that the folder was seen at `now`.
    pub fn touch(&self, local_id: &str, now: u64) -> Result<bool, ProjectRegistryError> {
        let touched = self
            .connection
            .prepare_cached(TOUCH_BINDING)?
            .execute(params![local_id, to_i64(now, BINDING_SEEN_FIELD)?])?;
        Ok(touched > 0)
    }

    /// Forgets the folders absent since before `cutoff`, unless a project
    /// belongs to another space than General.
    pub fn prune_absent_before(&self, cutoff: u64) -> Result<usize, ProjectRegistryError> {
        Ok(self
            .connection
            .prepare_cached(PRUNE_ABSENT)?
            .execute([to_i64(cutoff, ABSENT_FIELD)?])?)
    }

    pub fn forget_binding(&self, local_id: &str) -> Result<bool, ProjectRegistryError> {
        let forgotten = self
            .connection
            .prepare_cached(FORGET_BINDING)?
            .execute([local_id])?;
        Ok(forgotten > 0)
    }

    /// Stores a linked node's folder as the node reported it, with its
    /// project ids resolved.
    pub fn upsert_node_binding(&self, binding: &NodeBinding) -> Result<(), ProjectRegistryError> {
        let transaction = self.transaction()?;
        let decision = StoredDecision::resolve(&transaction, &binding.decision)?;
        transaction
            .prepare_cached(UPSERT_NODE_BINDING)?
            .execute(params![
                binding.node,
                binding.local_id,
                decision.project,
                decision.state,
                decision.decided_by,
                decision.candidates,
                binding.display_path,
                to_i64(binding.updated_ms, NODE_UPDATED_FIELD)?
            ])?;
        transaction.commit()?;
        Ok(())
    }

    /// The folders of `node`, or of every node.
    pub fn node_bindings(
        &self,
        node: Option<&str>,
    ) -> Result<Vec<NodeBinding>, ProjectRegistryError> {
        let mut statement = self.connection.prepare_cached(SELECT_NODE_BINDINGS)?;
        let mut rows = statement.query([node])?;
        let mut bindings = Vec::new();
        while let Some(row) = rows.next()? {
            bindings.push(NodeBinding {
                node: row.get(0)?,
                local_id: row.get(1)?,
                decision: decision_from_row(row, 2)?,
                display_path: row.get(6)?,
                updated_ms: from_i64(row.get(7)?, NODE_UPDATED_FIELD)?,
            });
        }
        Ok(bindings)
    }

    /// Forgets every folder of `node`.
    pub fn drop_node(&self, node: &str) -> Result<usize, ProjectRegistryError> {
        Ok(self.connection.prepare_cached(DROP_NODE)?.execute([node])?)
    }

    /// Forgets every piece of evidence `node` reported, keeping the projects.
    pub fn drop_node_evidence(&self, node: &str) -> Result<usize, ProjectRegistryError> {
        Ok(self
            .connection
            .prepare_cached(DROP_NODE_EVIDENCE)?
            .execute([node])?)
    }

    /// Runs `work` in one immediate transaction, so what it reads still holds
    /// when what it writes commits: two processes deciding for one folder at
    /// once decide one after the other. Registry calls inside `work` join the
    /// transaction, and an error from `work` rolls all of it back.
    pub fn atomically<T, E>(&self, work: impl FnOnce(&Self) -> Result<T, E>) -> Result<T, E>
    where
        E: From<ProjectRegistryError>,
    {
        let transaction = self.transaction().map_err(ProjectRegistryError::from)?;
        let value = work(self)?;
        transaction.commit().map_err(ProjectRegistryError::from)?;
        Ok(value)
    }

    /// Marks the folder absent since `now`, keeping its project. Returns
    /// whether it was present before.
    pub fn mark_absent(&self, local_id: &str, now: u64) -> Result<bool, ProjectRegistryError> {
        let marked = self
            .connection
            .prepare_cached(MARK_ONE_ABSENT)?
            .execute(params![local_id, to_i64(now, ABSENT_FIELD)?])?;
        Ok(marked > 0)
    }

    fn transaction(&self) -> Result<Scope<'_>, rusqlite::Error> {
        Scope::open(self.connection, TransactionBehavior::Immediate)
    }
}

/// A decision as its columns store it.
struct StoredDecision {
    state: &'static str,
    project: Option<String>,
    decided_by: Option<&'static str>,
    candidates: String,
}

impl StoredDecision {
    fn resolve(connection: &Connection, decision: &Decision) -> Result<Self, ProjectRegistryError> {
        let mut candidates = Vec::with_capacity(decision.candidates.len());
        for candidate in &decision.candidates {
            let candidate = canonical(connection, *candidate)?;
            if !candidates.contains(&candidate) {
                candidates.push(candidate);
            }
        }
        Ok(Self {
            state: decision.state.as_str(),
            project: decision
                .project
                .map(|project| canonical(connection, project).map(|id| id.to_string()))
                .transpose()?,
            decided_by: decision.decided_by.map(DecidedBy::as_str),
            candidates: serde_json::to_string(&candidates)?,
        })
    }
}

/// Moves everything naming `from` to `into` and leaves `from` an alias of it.
fn fold(
    connection: &Connection,
    from: ProjectId,
    into: ProjectId,
) -> Result<(), ProjectRegistryError> {
    let from = from.to_string();
    let into = into.to_string();
    for statement in [
        MOVE_EVIDENCE,
        REPOINT_BINDINGS,
        REPOINT_NODE_BINDINGS,
        REWRITE_CANDIDATES,
        REWRITE_NODE_CANDIDATES,
        REPOINT_ALIASES,
        RECORD_ALIAS,
    ] {
        connection
            .prepare_cached(statement)?
            .execute(params![from, into])?;
    }
    connection
        .prepare_cached(DELETE_PROJECT)?
        .execute([&from])?;
    Ok(spaces::rename(
        connection,
        ItemKind::Project,
        &from,
        &into,
        SPACE_ACTOR,
    )?)
}

fn canonical(connection: &Connection, id: ProjectId) -> Result<ProjectId, SessionError> {
    let target: Option<String> = connection
        .prepare_cached(CANONICAL)?
        .query_row([id.to_string()], |row| row.get(0))
        .optional()?;
    target.map_or(Ok(id), |target| parse_project(&target, ALIAS_TARGET_FIELD))
}

fn exists(connection: &Connection, id: ProjectId) -> Result<bool, SessionError> {
    Ok(connection
        .prepare_cached(PROJECT_EXISTS)?
        .query_row([id.to_string()], |row| row.get(0))?)
}

fn project(connection: &Connection, id: ProjectId) -> Result<Option<ProjectRecord>, SessionError> {
    let mut statement = connection.prepare_cached(SELECT_PROJECT)?;
    let mut rows = statement.query([id.to_string()])?;
    rows.next()?.map(project_from_row).transpose()
}

fn projects(
    connection: &Connection,
    query: &str,
) -> Result<Vec<ProjectRecord>, ProjectRegistryError> {
    let mut statement = connection.prepare_cached(query)?;
    let mut rows = statement.query([])?;
    let mut records = Vec::new();
    while let Some(row) = rows.next()? {
        records.push(project_from_row(row)?);
    }
    Ok(records)
}

fn project_from_row(row: &Row<'_>) -> Result<ProjectRecord, SessionError> {
    Ok(ProjectRecord {
        id: project_id(row, 0, PROJECT_ID_FIELD)?,
        name: row.get(1)?,
        description: row.get(2)?,
        kind: parse_column(row, 3, PROJECT_KIND_FIELD)?,
        issued_by: row.get(4)?,
        created_ms: from_i64(row.get(5)?, CREATED_FIELD)?,
        revision: from_i64(row.get(6)?, REVISION_FIELD)?,
        synced: row.get(7)?,
    })
}

fn binding_from_row(row: &Row<'_>) -> Result<Binding, SessionError> {
    Ok(Binding {
        local_id: row.get(0)?,
        decision: decision_from_row(row, 1)?,
        fingerprint: row.get(5)?,
        root: row.get(6)?,
        fingerprinted_ms: from_i64(row.get(7)?, FINGERPRINTED_FIELD)?,
        bound_ms: row
            .get::<_, Option<i64>>(8)?
            .map(|bound| from_i64(bound, BOUND_FIELD))
            .transpose()?,
        last_seen_ms: from_i64(row.get(9)?, BINDING_SEEN_FIELD)?,
    })
}

/// Reads `project_id, state, decided_by, candidates` from `first` on.
fn decision_from_row(row: &Row<'_>, first: usize) -> Result<Decision, SessionError> {
    let candidates: String = row.get(first + 3)?;
    Ok(Decision {
        project: row
            .get::<_, Option<String>>(first)?
            .map(|project| parse_project(&project, BINDING_PROJECT_FIELD))
            .transpose()?,
        state: parse_column(row, first + 1, BINDING_STATE_FIELD)?,
        decided_by: row
            .get::<_, Option<String>>(first + 2)?
            .map(|decider| decider.parse())
            .transpose()
            .map_err(|error: UnknownVariant| corrupt(DECIDED_BY_FIELD, error))?,
        candidates: serde_json::from_str(&candidates)
            .map_err(|error| corrupt(CANDIDATES_FIELD, error))?,
    })
}

fn project_id(row: &Row<'_>, index: usize, field: &'static str) -> Result<ProjectId, SessionError> {
    parse_project(&row.get::<_, String>(index)?, field)
}

fn parse_project(text: &str, field: &'static str) -> Result<ProjectId, SessionError> {
    text.parse().map_err(|error| corrupt(field, error))
}

pub(crate) fn corrupt(field: &'static str, error: impl fmt::Display) -> SessionError {
    SessionError::CorruptDatabaseValue {
        field,
        reason: error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::slice;

    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::StateDir;
    use crate::spaces::{Access, GENERAL};

    const NAME: &str = "caudra";
    const OTHER_NAME: &str = "workcell";
    const DESCRIPTION: &str = "the coding agent";
    const HUB_NODE: &str = "node_38phrs88j1p40fz73ewyzqpehv";
    const OTHER_NODE: &str = "node_38phrs88j1p40fz73ewyzqpehw";
    const REMOTE: &str = "github.com/caudra/caudra";
    const OTHER_REMOTE: &str = "gitlab.com/caudra/caudra";
    const ROOT: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
    const OTHER_ROOT: &str = "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391";
    const PACKAGE: &str = "cargo:caudra";
    const LOCAL_ID: &str = "caudra-66e7394ca3a458f0";
    const OTHER_LOCAL_ID: &str = "workcell-0123456789abcdef";
    const FINGERPRINT: &str = r#"{"remotes":["github.com/caudra/caudra"]}"#;
    const CHECKOUT_ROOT: &str = "/home/user/caudra";
    const DISPLAY_PATH: &str = "caudra";
    const EARLY: u64 = 1_000;
    const LATER: u64 = 2_000;
    const LATEST: u64 = 3_000;
    const CREATED_READS_BACK: &str = "a created project must read back as created";
    const CONFLICTS: &str = "an edit from a stale revision must conflict and change nothing";
    const UNIONED: &str =
        "a merge must keep one row per evidence, first seen earliest and last seen latest";
    const REPOINTED: &str = "a merge must move bindings and candidacies to the surviving project";
    const FLATTENED: &str = "an alias must resolve to the surviving project in one step";
    const FOLLOWS_MERGE: &str = "evidence must name the project it was merged into";
    const CHECK_ENFORCED: &str = "a binding must name a project exactly when its state requires";
    const ABSENT_KEPT: &str = "a folder marked absent must keep its project until pruned";
    const DELETE_REFUSES: &str =
        "deleting a project must refuse its folders and drop it from candidacies";
    const NEWER_ONLY: &str = "an adopted project must replace only an older revision";
    const BOUND_STAMPED: &str = "binding to another project must stamp the bound time";
    const ATOMIC: &str = "writes inside atomically must commit or roll back together";

    fn open() -> (TempDir, SessionDatabase) {
        let temp = TempDir::new().unwrap();
        let database =
            SessionDatabase::open(&StateDir::from_path(temp.path().to_path_buf())).unwrap();
        (temp, database)
    }

    fn evidence(kind: EvidenceKind, value: &str) -> Evidence {
        Evidence {
            kind,
            value: value.to_owned(),
        }
    }

    fn decision(state: BindingState, project: Option<ProjectId>) -> Decision {
        Decision {
            state,
            project,
            decided_by: Some(DecidedBy::Auto),
            candidates: Vec::new(),
        }
    }

    fn binding(local_id: &str, decision: Decision) -> Binding {
        Binding {
            local_id: local_id.to_owned(),
            decision,
            fingerprint: FINGERPRINT.to_owned(),
            root: CHECKOUT_ROOT.to_owned(),
            fingerprinted_ms: EARLY,
            bound_ms: None,
            last_seen_ms: EARLY,
        }
    }

    fn node_binding(decision: Decision) -> NodeBinding {
        NodeBinding {
            node: HUB_NODE.to_owned(),
            local_id: LOCAL_ID.to_owned(),
            decision,
            display_path: DISPLAY_PATH.to_owned(),
            updated_ms: EARLY,
        }
    }

    #[test]
    fn created_projects_read_back_and_list_unsynced() {
        let (_temp, database) = open();
        let registry = database.project_registry();
        let local = registry
            .create(NAME, ProjectKind::Git, LOCAL_NODE, false)
            .unwrap();
        let hub = registry
            .create(OTHER_NAME, ProjectKind::Folder, HUB_NODE, true)
            .unwrap();

        assert_eq!(
            registry.get(local.id).unwrap().as_ref(),
            Some(&local),
            "{CREATED_READS_BACK}"
        );
        assert_eq!(registry.list().unwrap(), [local.clone(), hub]);
        assert_eq!(registry.unsynced().unwrap(), slice::from_ref(&local));
        assert!(registry.mark_synced(local.id).unwrap());
        assert!(registry.unsynced().unwrap().is_empty());
    }

    #[test]
    fn an_edit_raises_the_revision_and_a_stale_one_conflicts() {
        let (_temp, database) = open();
        let registry = database.project_registry();
        let project = registry
            .create(NAME, ProjectKind::Git, LOCAL_NODE, false)
            .unwrap();
        let edit = ProjectEdit {
            name: None,
            description: Some(DESCRIPTION),
        };

        let edited = registry
            .update(project.id, edit.clone(), project.revision)
            .unwrap();
        let stale = registry.update(project.id, edit, project.revision);

        assert_eq!(
            (edited.name.as_str(), edited.description.as_str()),
            (NAME, DESCRIPTION)
        );
        assert_eq!(edited.revision, project.revision + 1);
        assert!(
            matches!(
                stale,
                Err(ProjectRegistryError::Conflict { expected, found, .. })
                    if expected == project.revision && found == edited.revision
            ),
            "{CONFLICTS}"
        );
        assert_eq!(
            registry.get(project.id).unwrap(),
            Some(edited),
            "{CONFLICTS}"
        );
    }

    #[test]
    fn editing_an_unknown_project_is_not_found() {
        let (_temp, database) = open();
        let missing = ProjectId::generate();

        let result =
            database
                .project_registry()
                .update(missing, ProjectEdit::default(), FIRST_REVISION);

        assert!(matches!(result, Err(ProjectRegistryError::NotFound(id)) if id == missing));
    }

    #[test]
    fn insert_adopts_a_foreign_id_and_replaces_only_older_revisions() {
        let (_temp, database) = open();
        let registry = database.project_registry();
        let adopted = ProjectRecord {
            id: ProjectId::generate(),
            name: NAME.to_owned(),
            description: String::new(),
            kind: ProjectKind::Git,
            issued_by: HUB_NODE.to_owned(),
            created_ms: EARLY,
            revision: FIRST_REVISION + 1,
            synced: true,
        };
        let older = ProjectRecord {
            name: OTHER_NAME.to_owned(),
            revision: FIRST_REVISION,
            ..adopted.clone()
        };
        let newer = ProjectRecord {
            name: OTHER_NAME.to_owned(),
            revision: FIRST_REVISION + 2,
            ..adopted.clone()
        };

        assert!(registry.insert(&adopted).unwrap());
        assert!(!registry.insert(&older).unwrap(), "{NEWER_ONLY}");
        assert_eq!(
            registry.get(adopted.id).unwrap(),
            Some(adopted),
            "{NEWER_ONLY}"
        );
        assert!(registry.insert(&newer).unwrap());
        assert_eq!(registry.get(newer.id).unwrap(), Some(newer), "{NEWER_ONLY}");
    }

    #[test]
    fn merge_unions_evidence_and_repoints_bindings_and_candidates() {
        let (_temp, database) = open();
        let registry = database.project_registry();
        let from = registry
            .create(NAME, ProjectKind::Git, LOCAL_NODE, false)
            .unwrap()
            .id;
        let into = registry
            .create(NAME, ProjectKind::Git, HUB_NODE, true)
            .unwrap()
            .id;
        let remote = [evidence(EvidenceKind::Remote, REMOTE)];
        registry
            .record_evidence(from, LOCAL_NODE, &remote, EARLY)
            .unwrap();
        registry
            .record_evidence(from, LOCAL_NODE, &remote, LATEST)
            .unwrap();
        registry
            .record_evidence(into, LOCAL_NODE, &remote, LATER)
            .unwrap();
        registry
            .record_evidence(
                from,
                LOCAL_NODE,
                &[evidence(EvidenceKind::Root, ROOT)],
                EARLY,
            )
            .unwrap();
        registry
            .upsert_binding(&binding(
                LOCAL_ID,
                decision(BindingState::Bound, Some(from)),
            ))
            .unwrap();
        registry
            .upsert_binding(&binding(
                OTHER_LOCAL_ID,
                Decision {
                    candidates: vec![from, into],
                    ..decision(BindingState::Suggested, None)
                },
            ))
            .unwrap();
        registry
            .upsert_node_binding(&node_binding(decision(BindingState::Stale, Some(from))))
            .unwrap();

        registry.merge(from, into).unwrap();

        assert_eq!(
            registry.get(from).unwrap().map(|project| project.id),
            Some(into)
        );
        assert_eq!(
            registry
                .evidence(into)
                .unwrap()
                .into_iter()
                .map(|record| (
                    record.evidence.kind,
                    record.first_seen_ms,
                    record.last_seen_ms
                ))
                .collect::<Vec<_>>(),
            [
                (EvidenceKind::Remote, EARLY, LATEST),
                (EvidenceKind::Root, EARLY, EARLY)
            ],
            "{UNIONED}"
        );
        assert_eq!(
            registry
                .binding(LOCAL_ID)
                .unwrap()
                .unwrap()
                .decision
                .project,
            Some(into),
            "{REPOINTED}"
        );
        assert_eq!(
            registry
                .binding(OTHER_LOCAL_ID)
                .unwrap()
                .unwrap()
                .decision
                .candidates,
            [into],
            "{REPOINTED}"
        );
        assert_eq!(
            registry.node_bindings(Some(HUB_NODE)).unwrap()[0]
                .decision
                .project,
            Some(into),
            "{REPOINTED}"
        );
        assert!(
            registry
                .list()
                .unwrap()
                .iter()
                .all(|project| project.id != from)
        );
    }

    #[test]
    fn merging_into_a_merged_project_flattens_alias_chains() {
        let (_temp, database) = open();
        let registry = database.project_registry();
        let [first, second, third] = [NAME; 3].map(|name| {
            registry
                .create(name, ProjectKind::Folder, LOCAL_NODE, false)
                .unwrap()
                .id
        });

        registry.merge(first, second).unwrap();
        registry.merge(second, third).unwrap();

        assert_eq!(registry.canonical(first).unwrap(), third, "{FLATTENED}");
        let mut aliases = registry.aliases().unwrap();
        aliases.sort();
        let mut expected = vec![(first, third), (second, third)];
        expected.sort();
        assert_eq!(aliases, expected, "{FLATTENED}");
    }

    #[test]
    fn canonical_returns_an_unaliased_id_unchanged() {
        let (_temp, database) = open();
        let id = ProjectId::generate();

        assert_eq!(database.project_registry().canonical(id).unwrap(), id);
    }

    #[test]
    fn an_adopted_alias_resolves_and_merges_a_project_stored_under_it() {
        let (_temp, database) = open();
        let registry = database.project_registry();
        let local = registry
            .create(NAME, ProjectKind::Git, LOCAL_NODE, false)
            .unwrap()
            .id;
        let hub = registry
            .create(NAME, ProjectKind::Git, HUB_NODE, true)
            .unwrap()
            .id;
        let unknown = ProjectId::generate();

        registry.add_alias(unknown, hub).unwrap();
        registry.add_alias(local, hub).unwrap();

        assert_eq!(registry.canonical(unknown).unwrap(), hub);
        assert_eq!(registry.canonical(local).unwrap(), hub);
        assert_eq!(
            registry
                .list()
                .unwrap()
                .into_iter()
                .map(|project| project.id)
                .collect::<Vec<_>>(),
            [hub]
        );
    }

    /// Two projects of this machine, the first of them in a space of its own.
    fn apart(database: &SessionDatabase) -> ([ProjectId; 2], SpaceId) {
        let projects = [NAME, OTHER_NAME].map(|name| {
            database
                .project_registry()
                .create(name, ProjectKind::Git, LOCAL_NODE, false)
                .unwrap()
                .id
        });
        let spaces = database.spaces();
        let space = spaces.made(NAME);
        spaces
            .set_home(
                ItemKind::Project,
                &projects[0].to_string(),
                space,
                SPACE_ACTOR,
            )
            .unwrap();
        (projects, space)
    }

    fn home_of(database: &SessionDatabase, project: ProjectId) -> SpaceId {
        let tree = database.spaces().tree().unwrap();
        tree.home(ItemKind::Project, &project.to_string())
    }

    #[test]
    fn projects_of_different_spaces_do_not_merge() {
        let (_temp, database) = open();
        let ([caudra, workcell], space) = apart(&database);
        let registry = database.project_registry();
        for (from, into) in [(caudra, workcell), (workcell, caudra)] {
            assert!(matches!(
                registry.merge(from, into),
                Err(ProjectRegistryError::Apart { .. })
            ));
        }
        assert_eq!(registry.list().unwrap().len(), 2);

        database
            .spaces()
            .set_home(ItemKind::Project, &workcell.to_string(), space, SPACE_ACTOR)
            .unwrap();
        registry.merge(caudra, workcell).unwrap();
        assert_eq!(home_of(&database, workcell), space);
        assert_eq!(home_of(&database, caudra), GENERAL);
    }

    #[test]
    fn a_merge_shares_the_project_with_no_further_space() {
        let (_temp, database) = open();
        let ([_, from], space) = apart(&database);
        let registry = database.project_registry();
        let into = registry
            .create(NAME, ProjectKind::Git, HUB_NODE, false)
            .unwrap()
            .id;
        database
            .spaces()
            .share(
                ItemKind::Project,
                &from.to_string(),
                space,
                Some(Access::Use),
                SPACE_ACTOR,
            )
            .unwrap();
        registry.merge(from, into).unwrap();
        let tree = database.spaces().tree().unwrap();
        for project in [from, into] {
            assert_eq!(
                tree.access(space, ItemKind::Project, &project.to_string()),
                None
            );
        }
    }

    #[test]
    fn a_project_keeps_its_space_under_the_id_it_adopts() {
        let (_temp, database) = open();
        let ([local, hub], space) = apart(&database);
        database.project_registry().add_alias(local, hub).unwrap();
        assert_eq!(home_of(&database, hub), space);
    }

    #[test]
    fn a_managed_machine_leaves_the_space_of_an_adopted_id_to_its_hub() {
        let (_hub_temp, hub) = open();
        let ([local, _], space) = apart(&hub);
        let (_temp, machine) = open();
        let tree = hub.spaces().tree_for(LOCAL_NODE).unwrap();
        machine.spaces().install(HUB_NODE, &tree).unwrap();
        assert_eq!(home_of(&machine, local), space);

        let registry = machine.project_registry();
        let adopted = registry.create(NAME, ProjectKind::Git, HUB_NODE, true);
        registry.add_alias(local, adopted.unwrap().id).unwrap();
        assert_eq!(machine.spaces().tree().unwrap().items().count(), 0);
    }

    #[test]
    fn a_deleted_project_leaves_its_space() {
        let (_temp, database) = open();
        let ([project, _], _) = apart(&database);
        assert!(database.project_registry().delete(project).unwrap());
        assert_eq!(database.spaces().tree().unwrap().items().count(), 0);
    }

    /// A checkout with its marker can bring it back in any space.
    #[test]
    fn a_project_that_comes_back_is_where_it_was() {
        let (_temp, database) = open();
        let ([held, in_general], space) = apart(&database);
        let (registry, spaces) = (database.project_registry(), database.spaces());
        let asked = spaces.made(OTHER_NAME);
        let create = || registry.create(NAME, ProjectKind::Git, LOCAL_NODE, false);
        let [merged, new] = [create(), create()].map(|project| project.unwrap().id);
        let known = |project| registry.get(project).unwrap().unwrap();
        let [held, in_general, merged, new] = [held, in_general, merged, new].map(known);
        let back = |project: &ProjectRecord| {
            registry.insert(project).unwrap();
            registry.place(project.id, asked).unwrap();
            home_of(&database, project.id)
        };

        registry.merge(merged.id, in_general.id).unwrap();
        for project in [&held, &in_general] {
            assert!(registry.delete(project.id).unwrap());
        }
        assert_eq!(
            [&held, &in_general, &merged, &new].map(back),
            [space, GENERAL, GENERAL, asked]
        );

        registry.delete(held.id).unwrap();
        spaces.delete(space, GENERAL, SPACE_ACTOR).unwrap();
        assert_eq!(back(&held), GENERAL);
    }

    #[test]
    fn projects_with_and_matches_follow_merges() {
        let (_temp, database) = open();
        let registry = database.project_registry();
        let from = registry
            .create(NAME, ProjectKind::Git, LOCAL_NODE, false)
            .unwrap()
            .id;
        let into = registry
            .create(NAME, ProjectKind::Git, HUB_NODE, true)
            .unwrap()
            .id;
        let other = registry
            .create(OTHER_NAME, ProjectKind::Git, LOCAL_NODE, false)
            .unwrap()
            .id;
        registry
            .record_evidence(
                from,
                LOCAL_NODE,
                &[evidence(EvidenceKind::Remote, REMOTE)],
                EARLY,
            )
            .unwrap();
        registry.merge(from, into).unwrap();
        registry
            .record_evidence(
                from,
                OTHER_NODE,
                &[
                    evidence(EvidenceKind::Remote, REMOTE),
                    evidence(EvidenceKind::Package, PACKAGE),
                ],
                LATER,
            )
            .unwrap();
        registry
            .record_evidence(
                other,
                LOCAL_NODE,
                &[
                    evidence(EvidenceKind::Remote, OTHER_REMOTE),
                    evidence(EvidenceKind::Root, OTHER_ROOT),
                ],
                EARLY,
            )
            .unwrap();

        let with_remote = registry
            .projects_with(EvidenceKind::Remote, REMOTE)
            .unwrap();
        let matches = registry
            .matches(&[
                evidence(EvidenceKind::Remote, REMOTE),
                evidence(EvidenceKind::Remote, OTHER_REMOTE),
                evidence(EvidenceKind::Root, ROOT),
                evidence(EvidenceKind::Package, PACKAGE),
            ])
            .unwrap();

        assert_eq!(with_remote, [into], "{FOLLOWS_MERGE}");
        assert_eq!(
            matches,
            BTreeMap::from([
                (
                    into,
                    Matches {
                        remotes: BTreeSet::from([REMOTE.to_owned()]),
                        packages: BTreeSet::from([PACKAGE.to_owned()]),
                        ..Matches::default()
                    }
                ),
                (
                    other,
                    Matches {
                        remotes: BTreeSet::from([OTHER_REMOTE.to_owned()]),
                        roots_known: true,
                        ..Matches::default()
                    }
                ),
            ])
        );
    }

    #[test_case(BindingState::Bound, false, Some(DecidedBy::Auto), true; "bound_with_project")]
    #[test_case(BindingState::Bound, false, None, false; "bound_without_decider")]
    #[test_case(BindingState::Bound, true, Some(DecidedBy::Auto), false; "bound_without_project")]
    #[test_case(BindingState::Stale, true, Some(DecidedBy::Auto), false; "stale_without_project")]
    #[test_case(BindingState::Suggested, false, None, false; "suggested_with_project")]
    #[test_case(BindingState::Pending, false, None, false; "pending_with_project")]
    #[test_case(BindingState::Pending, true, None, true; "pending_without_project")]
    #[test_case(BindingState::Refused, true, Some(DecidedBy::Operator), true; "refused_without_project")]
    #[test_case(BindingState::Refused, false, Some(DecidedBy::Operator), true; "refused_with_project")]
    #[test_case(BindingState::Absent, false, None, true; "absent_with_project")]
    #[test_case(BindingState::Absent, true, None, true; "absent_without_project")]
    fn binding_states_require_their_project(
        state: BindingState,
        without_project: bool,
        decided_by: Option<DecidedBy>,
        accepted: bool,
    ) {
        let (_temp, database) = open();
        let registry = database.project_registry();
        let project = registry
            .create(NAME, ProjectKind::Git, LOCAL_NODE, false)
            .unwrap()
            .id;
        let decision = Decision {
            state,
            project: (!without_project).then_some(project),
            decided_by,
            candidates: Vec::new(),
        };

        let local = registry.upsert_binding(&binding(LOCAL_ID, decision.clone()));
        let node = registry.upsert_node_binding(&node_binding(decision));

        assert_eq!(
            (local.is_ok(), node.is_ok()),
            (accepted, accepted),
            "{CHECK_ENFORCED}"
        );
    }

    #[test]
    fn set_state_stamps_the_bound_time_only_when_the_project_changes() {
        let (_temp, database) = open();
        let registry = database.project_registry();
        let project = registry
            .create(NAME, ProjectKind::Git, LOCAL_NODE, false)
            .unwrap()
            .id;
        registry
            .upsert_binding(&binding(LOCAL_ID, decision(BindingState::Pending, None)))
            .unwrap();
        let bound = decision(BindingState::Bound, Some(project));

        assert!(registry.set_state(LOCAL_ID, &bound, LATER).unwrap());
        assert!(registry.set_state(LOCAL_ID, &bound, LATEST).unwrap());
        assert!(!registry.set_state(OTHER_LOCAL_ID, &bound, LATEST).unwrap());

        let stored = registry.binding(LOCAL_ID).unwrap().unwrap();
        assert_eq!(stored.decision, bound);
        assert_eq!(stored.bound_ms, Some(LATER), "{BOUND_STAMPED}");
    }

    #[test]
    fn absent_folders_are_pruned_by_when_they_turned_absent() {
        let (_temp, database) = open();
        let registry = database.project_registry();
        let project = registry
            .create(NAME, ProjectKind::Git, LOCAL_NODE, false)
            .unwrap()
            .id;
        let bound = decision(BindingState::Bound, Some(project));
        registry
            .upsert_binding(&binding(LOCAL_ID, bound.clone()))
            .unwrap();
        registry
            .upsert_binding(&binding(OTHER_LOCAL_ID, bound.clone()))
            .unwrap();

        assert!(registry.mark_absent(LOCAL_ID, LATER).unwrap());
        assert!(registry.mark_absent(OTHER_LOCAL_ID, LATER).unwrap());
        assert!(registry.set_state(OTHER_LOCAL_ID, &bound, LATEST).unwrap());
        let absent = registry.binding(LOCAL_ID).unwrap().unwrap().decision;
        assert_eq!(
            (absent.state, absent.project),
            (BindingState::Absent, Some(project)),
            "{ABSENT_KEPT}"
        );
        assert_eq!(
            registry.prune_absent_before(LATER).unwrap(),
            0,
            "{ABSENT_KEPT}"
        );
        assert!(registry.mark_absent(OTHER_LOCAL_ID, LATEST).unwrap());
        assert_eq!(registry.prune_absent_before(LATEST).unwrap(), 1);
        assert_eq!(
            registry
                .bindings()
                .unwrap()
                .into_iter()
                .map(|binding| binding.local_id)
                .collect::<Vec<_>>(),
            [OTHER_LOCAL_ID]
        );
        assert!(registry.forget_binding(OTHER_LOCAL_ID).unwrap());
        assert!(registry.bindings().unwrap().is_empty());
    }

    #[test]
    fn what_is_kept_for_an_absent_folder_stays_with_it_while_another_space_has_a_project() {
        let (_temp, database) = open();
        let (projects, _) = apart(&database);
        let registry = database.project_registry();
        let folders = [LOCAL_ID, OTHER_LOCAL_ID];
        for (folder, project) in folders.into_iter().zip(projects) {
            let bound = decision(BindingState::Bound, Some(project));
            registry.upsert_binding(&binding(folder, bound)).unwrap();
            registry.mark_absent(folder, EARLY).unwrap();
        }

        assert_eq!(registry.prune_absent_before(LATEST).unwrap(), 0);

        let kept = folders.map(|folder| registry.binding(folder).unwrap().unwrap());
        assert_eq!(kept.map(|kept| kept.decision.project), projects.map(Some));
    }

    #[test]
    fn deleting_a_project_refuses_its_folders_and_drops_its_rows() {
        let (_temp, database) = open();
        let registry = database.project_registry();
        let merged = registry
            .create(NAME, ProjectKind::Git, LOCAL_NODE, false)
            .unwrap()
            .id;
        let project = registry
            .create(NAME, ProjectKind::Git, LOCAL_NODE, false)
            .unwrap()
            .id;
        let other = registry
            .create(OTHER_NAME, ProjectKind::Git, LOCAL_NODE, false)
            .unwrap()
            .id;
        registry.merge(merged, project).unwrap();
        registry
            .record_evidence(
                project,
                LOCAL_NODE,
                &[evidence(EvidenceKind::Remote, REMOTE)],
                EARLY,
            )
            .unwrap();
        registry
            .upsert_binding(&binding(
                LOCAL_ID,
                decision(BindingState::Bound, Some(project)),
            ))
            .unwrap();
        registry
            .upsert_binding(&binding(
                OTHER_LOCAL_ID,
                Decision {
                    candidates: vec![project, other],
                    ..decision(BindingState::Suggested, None)
                },
            ))
            .unwrap();
        registry
            .upsert_node_binding(&node_binding(decision(BindingState::Bound, Some(project))))
            .unwrap();

        assert!(registry.delete(project).unwrap());

        let refused = Decision {
            decided_by: Some(DecidedBy::Operator),
            ..decision(BindingState::Refused, None)
        };
        assert_eq!(
            registry.binding(LOCAL_ID).unwrap().unwrap().decision,
            refused,
            "{DELETE_REFUSES}"
        );
        assert_eq!(
            registry.node_bindings(None).unwrap()[0].decision,
            refused,
            "{DELETE_REFUSES}"
        );
        assert_eq!(
            registry
                .binding(OTHER_LOCAL_ID)
                .unwrap()
                .unwrap()
                .decision
                .candidates,
            [other],
            "{DELETE_REFUSES}"
        );
        assert!(registry.aliases().unwrap().is_empty(), "{DELETE_REFUSES}");
        assert!(
            registry
                .projects_with(EvidenceKind::Remote, REMOTE)
                .unwrap()
                .is_empty(),
            "{DELETE_REFUSES}"
        );
        assert_eq!(registry.get(merged).unwrap(), None);
    }

    #[test]
    fn dropping_a_node_forgets_only_its_folders() {
        let (_temp, database) = open();
        let registry = database.project_registry();
        let pending = decision(BindingState::Pending, None);
        registry
            .upsert_node_binding(&node_binding(pending.clone()))
            .unwrap();
        registry
            .upsert_node_binding(&NodeBinding {
                node: OTHER_NODE.to_owned(),
                ..node_binding(pending)
            })
            .unwrap();

        assert_eq!(registry.drop_node(HUB_NODE).unwrap(), 1);

        assert_eq!(
            registry
                .node_bindings(None)
                .unwrap()
                .into_iter()
                .map(|binding| binding.node)
                .collect::<Vec<_>>(),
            [OTHER_NODE]
        );
    }

    #[test]
    fn an_unparseable_stored_id_is_an_error() {
        let (_temp, database) = open();
        database
            .connection()
            .execute(
                "INSERT INTO projects (id, name, kind, issued_by, created_ms) \
                 VALUES (?1, ?2, 'git', 'self', 0)",
                [LOCAL_ID, NAME],
            )
            .unwrap();

        assert!(database.project_registry().list().is_err());
    }

    #[test_case(true ; "commits")]
    #[test_case(false ; "rolls_back")]
    fn calls_inside_atomically_join_its_transaction(succeeds: bool) {
        let (_temp, database) = open();
        let registry = database.project_registry();

        let outcome = registry.atomically(|registry| {
            let project = registry.create(NAME, ProjectKind::Git, LOCAL_NODE, false)?;
            registry.record_evidence(
                project.id,
                LOCAL_NODE,
                &[evidence(EvidenceKind::Remote, REMOTE)],
                EARLY,
            )?;
            match succeeds {
                true => Ok(project.id),
                false => Err(ProjectRegistryError::NotFound(project.id)),
            }
        });

        assert_eq!(outcome.is_ok(), succeeds);
        assert_eq!(
            registry.list().unwrap().len(),
            usize::from(succeeds),
            "{ATOMIC}"
        );
        assert_eq!(
            registry
                .projects_with(EvidenceKind::Remote, REMOTE)
                .unwrap()
                .len(),
            usize::from(succeeds),
            "{ATOMIC}"
        );
    }

    #[test]
    fn marking_one_folder_absent_keeps_its_project() {
        let (_temp, database) = open();
        let registry = database.project_registry();
        let project = registry
            .create(NAME, ProjectKind::Git, LOCAL_NODE, false)
            .unwrap();
        registry
            .upsert_binding(&binding(
                LOCAL_ID,
                decision(BindingState::Bound, Some(project.id)),
            ))
            .unwrap();

        assert!(registry.mark_absent(LOCAL_ID, LATER).unwrap());
        assert!(!registry.mark_absent(LOCAL_ID, LATER).unwrap());
        let absent = registry.binding(LOCAL_ID).unwrap().unwrap().decision;
        assert_eq!(
            (absent.state, absent.project),
            (BindingState::Absent, Some(project.id)),
            "{ABSENT_KEPT}"
        );
    }
}
