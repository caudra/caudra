//! The space tree: which space each thing belongs to, whom it is shared with,
//! and the limits each space adds. A tree is read whole as a [`SpaceTree`],
//! which answers every question about it from memory, and every change to it
//! writes one row of `space_revisions`, so a reader can tell cheaply whether
//! its copy is current.

pub mod limits;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::iter::successors;
use std::ops::Range;
use std::str::FromStr;

use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json};

use crate::agents::{AGENT_LIMITS_FIELD, ConversationBinding, conversation_row};
use crate::auth::now_millis;
use crate::chains::day_of;
use crate::columns::{UnknownVariant, parse_column, text_enum};
use crate::fault::{self, Fault};
use crate::id::{AgentId, MAX_PEER_NAME_BODY, PeerName, SessionId, SpaceId, canonical_slug};
use crate::memory_collections::Collection;
use crate::project_identity::ProjectId;
use crate::project_registry::{DecidedBy, corrupt};
use crate::scope::Scope;
use crate::sessions::{
    ItemUse, PermissionMode, SessionDatabase, SessionError, UsedBySession, from_i64, id_from_row,
    query_uses, to_i64,
};
use crate::topics::{MAX_TOPIC_BYTES, parse_topic};
use crate::{StateClass, StateDir, StorageError};
use limits::{Limits, LimitsError, MICROS_PER_USD};

/// The baseline above every space. No work happens in it, and nothing lives
/// in it.
pub const ALL_SPACES: SpaceId = SpaceId::from_bytes(1_u128.to_be_bytes());
/// The space everything belongs to that no other space claims. Every machine
/// has it under the same id.
pub const GENERAL: SpaceId = SpaceId::from_bytes(2_u128.to_be_bytes());
const TOPIC_TABLES: &[(&str, &str)] = &[
    ("messages", "topic"),
    ("cursors", "topic"),
    ("message_topics", "name"),
    ("mail_events", "topic"),
];
const GROUP_TABLES: &[(&str, &str)] = &[("work_groups", "name")];
const ALL_SPACES_NAME: &str = "All spaces";
const GENERAL_NAME: &str = "General";
/// Between the names of a path such as `Caudra/Release`, so no name holds it.
pub const PATH_SEPARATOR: char = '/';
const AMONG_PATHS: &str = ", ";
/// How many levels deep a space may sit below [`ALL_SPACES`].
pub const MAX_DEPTH: usize = 8;
pub const MAX_NAME_CHARS: usize = 64;
/// The node name this machine's own spend is kept under.
pub const THIS_NODE: &str = "";
/// Who changed what a hub decided, in the history of a machine it manages.
pub const HUB_ACTOR: &str = "hub";
/// Who placed the copy that a transfer made, see [`Spaces::hand_on`].
const TRANSFER_ACTOR: &str = "transfer";
#[cfg(debug_assertions)]
const TEST_ACTOR: &str = "test";
const ID_FIELD: &str = "spaces.id";
const LIMITS_FIELD: &str = "spaces.limits";
/// Limits kept outside the tree: the field, how to read each with the two
/// columns of its key, and how to write it back.
const LIMITS_ELSEWHERE: [(&str, &str, &str); 2] = [
    (
        "subagent_streams.task_spec.limits",
        "SELECT session_id, subagent_id, json_extract(task_spec, '$.limits')
         FROM subagent_streams WHERE json_extract(task_spec, '$.limits') IS NOT NULL",
        "UPDATE subagent_streams SET task_spec = json_set(task_spec, '$.limits', json(?3))
         WHERE session_id = ?1 AND subagent_id = ?2",
    ),
    (
        AGENT_LIMITS_FIELD,
        "SELECT agent_id, revision, limits FROM agent_revisions WHERE limits IS NOT NULL",
        "UPDATE agent_revisions SET limits = ?3 WHERE agent_id = ?1 AND revision = ?2",
    ),
];
const MODE_FIELD: &str = "spaces.default_mode";
const REVISION_FIELD: &str = "spaces.revision";
const CREATED_FIELD: &str = "spaces.created_ms";
const SESSION_CREATED_FIELD: &str = "sessions.created_at";
const SESSION_UPDATED_FIELD: &str = "sessions.updated_at";
const SESSION_LIMITS_FIELD: &str = "agent_sessions.limits";
const ITEM_KIND_FIELD: &str = "space_items.kind";
const ITEM_FIELD: &str = "space_items.item";
const ITEM_ACCESS_FIELD: &str = "space_items.access";
const CHANGE_FIELD: &str = "space_revisions.change";
const DAY_FIELD: &str = "space_spend.day";
const MICROS_FIELD: &str = "space_spend.micros";
const TOKENS_FIELD: &str = "space_spend.tokens";
/// The fields of a [`Space`] that an undo puts back part by part.
const UNDONE_BY_PART: [&str; 2] = ["limits", "models"];
/// Reads the [`Spaces::history`] to its first edit.
const EVERY_EDIT: usize = u32::MAX as usize;

pub(crate) const TABLES: &str = r#"
CREATE TABLE spaces (
    id           TEXT PRIMARY KEY,
    parent       TEXT REFERENCES spaces(id),
    name         TEXT NOT NULL,
    limits       TEXT NOT NULL DEFAULT '{}' CHECK(json_valid(limits)),
    default_mode TEXT,
    paused       INTEGER NOT NULL DEFAULT 0 CHECK(paused IN (0, 1)),
    created_ms   INTEGER NOT NULL,
    revision     INTEGER NOT NULL DEFAULT 0 CHECK(revision >= 0),
    CHECK(parent IS NULL OR parent != id)
) STRICT, WITHOUT ROWID;
CREATE UNIQUE INDEX spaces_by_name ON spaces(parent, name COLLATE NOCASE);
CREATE TABLE space_items (
    kind   TEXT NOT NULL,
    item   TEXT NOT NULL,
    space  TEXT NOT NULL REFERENCES spaces(id),
    access TEXT NOT NULL CHECK(access IN ('home', 'use', 'read')),
    PRIMARY KEY(kind, item, space)
) STRICT, WITHOUT ROWID;
CREATE UNIQUE INDEX space_items_home ON space_items(kind, item) WHERE access = 'home';
CREATE TABLE space_revisions (
    revision INTEGER PRIMARY KEY,
    batch    INTEGER NOT NULL,
    space    TEXT NOT NULL,
    at_ms    INTEGER NOT NULL,
    actor    TEXT NOT NULL,
    change   TEXT NOT NULL CHECK(json_valid(change))
) STRICT;
CREATE TABLE space_spend (
    space  TEXT NOT NULL,
    node   TEXT NOT NULL,
    day    INTEGER NOT NULL,
    micros INTEGER NOT NULL CHECK(micros >= 0),
    tokens INTEGER NOT NULL CHECK(tokens >= 0),
    PRIMARY KEY(space, day, node)
) STRICT, WITHOUT ROWID;
CREATE TABLE session_uses (
    session_id BLOB NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    kind       TEXT NOT NULL,
    item       TEXT NOT NULL,
    blocked_by TEXT NOT NULL,
    PRIMARY KEY(session_id, kind, item, blocked_by)
) STRICT, WITHOUT ROWID;
INSERT INTO spaces (id, parent, name, created_ms) VALUES
    ('spc_00000000000000000000000001', NULL, 'All spaces', 0),
    ('spc_00000000000000000000000002', 'spc_00000000000000000000000001', 'General', 0);
ALTER TABLE sessions ADD COLUMN space_id TEXT;
UPDATE sessions SET space_id = 'spc_00000000000000000000000002';
CREATE INDEX sessions_by_space ON sessions(space_id, id);
ALTER TABLE messages ADD COLUMN space_id TEXT;
ALTER TABLE deliveries ADD COLUMN space_id TEXT;
ALTER TABLE agent_revisions ADD COLUMN limits TEXT CHECK(json_valid(limits));
ALTER TABLE agent_sessions ADD COLUMN limits TEXT CHECK(json_valid(limits));
ALTER TABLE agent_sessions ADD COLUMN name TEXT;
"#;

macro_rules! space_columns {
    () => {
        "id, parent, name, limits, default_mode, paused, created_ms, revision"
    };
}

macro_rules! revision_columns {
    () => {
        "revision, batch, space, at_ms, actor, change"
    };
}

const SELECT_SPACES: &str = concat!("SELECT ", space_columns!(), " FROM spaces");
const SELECT_SPACE: &str = concat!("SELECT ", space_columns!(), " FROM spaces WHERE id = ?1");
const UPSERT_SPACE: &str = concat!(
    "INSERT INTO spaces (",
    space_columns!(),
    ") VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) ON CONFLICT(id) DO UPDATE SET \
     parent = excluded.parent, name = excluded.name, limits = excluded.limits, \
     default_mode = excluded.default_mode, paused = excluded.paused, \
     revision = excluded.revision"
);
const SELECT_ITEMS: &str = "SELECT kind, item, space, access FROM space_items";
const SELECT_ITEM: &str =
    "SELECT kind, item, space, access FROM space_items WHERE kind = ?1 AND item = ?2";
const DELETE_ITEM: &str = "DELETE FROM space_items WHERE kind = ?1 AND item = ?2";
/// What the tree for a machine names, and what it is now, for a project that
/// became another one: each computer, and each project the registry still has,
/// whose home or shares ever changed, and each memory collection the machine
/// has.
const SELECT_NAMED: &str = "
    SELECT kind, item, coalesce(project_id, item) AS became
    FROM (SELECT change ->> '$.kind' AS kind, change ->> '$.item' AS item
          FROM space_revisions WHERE change ->> '$.on' = 'item')
    LEFT JOIN project_aliases ON kind = 'project' AND alias = item
    WHERE kind = 'computer' OR kind = 'project' AND became IN (SELECT id FROM projects)
    UNION SELECT 'memory', collection, collection FROM memory_sync_members WHERE node = ?1";
/// Each change of the home or the shares of a project, oldest first.
const SELECT_PROJECT_CHANGES: &str = "
    SELECT change FROM space_revisions
    WHERE change ->> '$.on' = 'item' AND change ->> '$.kind' = 'project'
    ORDER BY revision";
/// Makes every project wait for the answer of a hub again, unless no space,
/// limit or hub ever changed here.
const DROP_ANSWERS: &str = "
    UPDATE projects SET synced = 0 WHERE EXISTS (
        SELECT 1 FROM space_revisions WHERE change ->> '$.on' IN ('space', 'hub'))";
/// Each memory collection with targets, once for every project it shows in that
/// is still here.
const SELECT_SHOWN: &str = "
    SELECT scope, projects.id
    FROM memory_collections, json_each(targets) AS target
    LEFT JOIN project_aliases ON alias = target.value ->> '$.project'
    JOIN projects ON projects.id = coalesce(project_id, target.value ->> '$.project')";
/// Whether the hub `?2` shares the memory collection `?1` with this machine.
const SELECT_ACCEPTED: &str =
    "SELECT 1 FROM memory_sync_accepted WHERE collection = ?1 AND hub = ?2 AND active = 1";

/// Whether any hub shares the memory collection `?1` with this machine.
const SELECT_MIRRORED: &str =
    "SELECT 1 FROM memory_sync_accepted WHERE collection = ?1 AND active = 1";

/// The newest `?3` edits before the edit `?2` that name the space `?1`, each
/// one whole.
const SELECT_HISTORY: &str = concat!(
    "SELECT ",
    revision_columns!(),
    " FROM space_revisions WHERE batch IN (
         SELECT DISTINCT batch FROM space_revisions
         WHERE (?1 IS NULL OR space = ?1 OR instr(change, '\"space\":\"' || ?1 || '\"'))
           AND (?2 IS NULL OR batch < ?2)
         ORDER BY batch DESC LIMIT ?3)
     ORDER BY revision DESC"
);
const SELECT_BATCH: &str = concat!(
    "SELECT ",
    revision_columns!(),
    " FROM space_revisions WHERE batch = ?1 ORDER BY revision DESC"
);

#[derive(Debug, thiserror::Error)]
pub enum SpaceError {
    #[error(transparent)]
    Storage(#[from] SessionError),
    #[error(transparent)]
    Limits(#[from] LimitsError),
    #[error("no space {0}")]
    NotFound(SpaceId),
    #[error("no space is named {0:?}")]
    Unknown(String),
    #[error("more than one space is named {name:?}; name one by its path: {paths}")]
    Ambiguous { name: String, paths: String },
    #[error("the space changed since you read it; reload and try again")]
    Conflict,
    #[error("a space name needs 1 to {MAX_NAME_CHARS} characters on one line, without a slash")]
    Name,
    #[error("a space named {0:?} already exists there")]
    NameTaken(String),
    #[error("{0} cannot be moved, renamed or deleted")]
    Fixed(&'static str),
    #[error("a {0} stays in the space that named it")]
    Named(ItemKind),
    #[error(
        "Both {first} and {second} use @{alias}. Choose another name before moving them together."
    )]
    AliasConflict {
        alias: String,
        first: String,
        second: String,
    },
    #[error("Several agents are named @{alias}. Name one of them in full: {names}.")]
    AmbiguousAlias { alias: String, names: String },
    #[error("The destination already has a name {0:?}.")]
    Taken(String),
    #[error("Move this agent's project to move its conversation with it.")]
    Bound,
    #[error("There is no persistent agent with this ID.")]
    NoAgent,
    #[error("This topic name is invalid.")]
    Topic,
    #[error("a space cannot be moved into itself")]
    Cycle,
    #[error("spaces nest at most {MAX_DEPTH} deep")]
    TooDeep,
    #[error("{ALL_SPACES_NAME} only holds limits; pick a space inside it")]
    Baseline,
    #[error("Change spaces on the hub that manages this machine.")]
    Managed,
    #[error("this machine has spaces or limits of its own")]
    OwnSpaces,
    #[error("this changed again since, so it cannot be undone")]
    Changed,
    #[error("this change cannot be undone")]
    NoUndo,
}

impl From<rusqlite::Error> for SpaceError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Storage(error.into())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Space {
    pub id: SpaceId,
    pub parent: Option<SpaceId>,
    pub name: String,
    pub limits: Limits,
    /// The mode new sessions start in. `None` keeps the machine's own default.
    pub default_mode: Option<PermissionMode>,
    pub paused: bool,
    pub created_ms: u64,
    /// The revision of the tree that last changed this space.
    pub revision: u64,
}

text_enum!(ItemKind as "space item kind" {
    Project = "project",
    Memory = "memory",
    Computer = "computer",
    BrowserProfile = "browser_profile",
    Agent = "agent",
    Topic = "topic",
    App = "app",
    Secret = "secret",
});

impl ItemKind {
    /// Whether every space names its own things of this kind, so that two
    /// spaces may use one name. The key of such a thing is [`scoped`].
    pub fn is_named_per_space(self) -> bool {
        matches!(self, Self::Topic | Self::Secret)
    }

    /// Whether a hub decides about things of this kind for every machine it
    /// manages. The rest belongs to the machine that has it.
    pub fn travels(self) -> bool {
        matches!(self, Self::Project | Self::Memory | Self::Computer)
    }
}

/// The key of what `space` named `name`: the bare name in General, and
/// `spc_.../name` elsewhere.
pub fn scoped(space: SpaceId, name: &str) -> String {
    if space == GENERAL {
        return name.to_owned();
    }
    format!("{space}{PATH_SEPARATOR}{name}")
}

/// The space and the name in a [`scoped`] key. A name an agent gives is one of
/// its own space only when it comes back whole.
pub fn split_scoped(key: &str) -> (SpaceId, &str) {
    key.split_once(PATH_SEPARATOR)
        .and_then(|(space, name)| Some((space.parse().ok()?, name)))
        .unwrap_or((GENERAL, key))
}

/// The space of a session as clients are told it: left out for General, and
/// `null` while nobody decided it.
pub fn told_space(space: Option<SpaceId>) -> Option<Option<SpaceId>> {
    (space != Some(GENERAL)).then_some(space)
}

text_enum!(Access as "space item access" {
    Home = "home",
    Use = "use",
    Read = "read",
});

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpaceItem {
    pub kind: ItemKind,
    pub item: String,
    pub space: SpaceId,
    pub access: Access,
}

/// What one revision changed, with enough to put it back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "on")]
pub enum Change {
    Space {
        before: Option<Box<Space>>,
        after: Option<Box<Space>>,
        /// The space that took over what a removed one held.
        into: Option<SpaceId>,
    },
    /// Both sides name the home, also one the table leaves out. `before` is
    /// empty when nobody moved or shared the item, as when it was made there,
    /// and `after` once it is gone.
    Item {
        kind: ItemKind,
        item: String,
        before: Vec<SpaceItem>,
        after: Vec<SpaceItem>,
        /// What it was merged into, where that is why it is gone.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        became: Option<String>,
    },
    Sessions {
        sessions: Vec<SessionId>,
        /// `None` when no space was decided for them before.
        before: Option<SpaceId>,
        after: SpaceId,
    },
    /// Who decided that a folder of this machine, by its local id, belongs to
    /// `project`.
    Folder {
        folder: String,
        project: ProjectId,
        before: Option<DecidedBy>,
        after: Option<DecidedBy>,
    },
    /// The conversation of `agent` is held to other limits from then on.
    AgentLimits { agent: String },
    /// Whether `hub` decides about the spaces of this machine from then on.
    Hub { hub: String, managing: bool },
}

impl Change {
    /// Whether [`Spaces::undo`] can put back what this changed. On a `managed`
    /// machine only the hub may change the spaces and what travels with them.
    fn can_undo(&self, managed: bool) -> bool {
        match self {
            Self::Space { before, after, .. } => !managed && before.is_some() && after.is_some(),
            Self::Item {
                kind,
                before,
                after,
                ..
            } => {
                let own = !(managed && kind.travels());
                own && !kind.is_named_per_space() && !before.is_empty() && !after.is_empty()
            }
            Self::Sessions { before, .. } => before.is_some(),
            Self::Folder { .. } => true,
            Self::AgentLimits { .. } | Self::Hub { .. } => false,
        }
    }

    /// The item that somebody moved with this change, and the spaces it went
    /// from and to.
    pub fn moved(&self) -> Option<(ItemKind, &str, [SpaceId; 2])> {
        match self {
            Self::Item {
                kind,
                item,
                before,
                after,
                ..
            } if !before.is_empty() && !after.is_empty() => {
                let [from, to] = [before, after].map(|holders| home_in(holders));
                (from != to).then_some((*kind, item, [from, to]))
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Revision {
    pub revision: u64,
    /// The first revision of the edit that made this one, which all changes of
    /// that edit share.
    pub batch: u64,
    pub space: SpaceId,
    pub at_ms: u64,
    pub actor: String,
    pub change: Change,
}

/// Whether [`Spaces::undo`] can put back the edit that made `revisions`, on a
/// machine that a hub manages when `managed` says so.
pub fn can_undo(revisions: &[Revision], managed: bool) -> bool {
    let mut changes = revisions.iter().map(|revision| &revision.change);
    !revisions.is_empty() && changes.all(|change| change.can_undo(managed))
}

/// What a space spent, in millionths of a dollar at list price and in tokens.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpaceSpend {
    pub micros: u64,
    pub tokens: u64,
}

impl SpaceSpend {
    /// What a request that cost `usd` and used `tokens` adds, rounded up.
    pub fn new(usd: f64, tokens: u64) -> Self {
        Self {
            micros: (usd * MICROS_PER_USD).ceil() as u64,
            tokens,
        }
    }

    pub fn usd(&self) -> f64 {
        self.micros as f64 / MICROS_PER_USD
    }
}

/// What a space spent on one UTC day, as machines tell each other.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DaySpend {
    pub space: SpaceId,
    pub day: u64,
    pub micros: u64,
    pub tokens: u64,
}

/// A session of a space, with what it used and was refused.
#[derive(Debug, PartialEq, Eq)]
pub struct RecordedSession {
    pub id: SessionId,
    pub title: String,
    /// In seconds since the Unix epoch, as is `updated_at`.
    pub created_at: u64,
    pub updated_at: u64,
    pub used: UsedBySession,
    pub uses: BTreeSet<ItemUse>,
}

/// The work in some spaces, as far as this machine knows of it.
#[derive(Debug, PartialEq, Eq)]
pub struct SpaceRecords {
    /// The oldest first.
    pub sessions: Vec<RecordedSession>,
    /// The other machines that said they spent something there.
    pub nodes: BTreeSet<String>,
}

/// The whole tree as of one revision. The default is the one every machine
/// starts with.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(from = "TreeRecord", into = "TreeRecord")]
pub struct SpaceTree {
    revision: u64,
    spaces: BTreeMap<SpaceId, Space>,
    items: BTreeMap<(ItemKind, String), BTreeMap<SpaceId, Access>>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TreeRecord {
    revision: u64,
    spaces: Vec<Space>,
    items: Vec<SpaceItem>,
}

impl From<TreeRecord> for SpaceTree {
    fn from(record: TreeRecord) -> Self {
        let mut items: BTreeMap<_, BTreeMap<_, _>> = BTreeMap::new();
        for SpaceItem {
            kind,
            item,
            space,
            access,
        } in record.items
        {
            items.entry((kind, item)).or_default().insert(space, access);
        }
        Self {
            revision: record.revision,
            spaces: record
                .spaces
                .into_iter()
                .map(|space| (space.id, space))
                .collect(),
            items,
        }
    }
}

impl From<SpaceTree> for TreeRecord {
    fn from(tree: SpaceTree) -> Self {
        Self {
            revision: tree.revision,
            items: tree.items().collect(),
            spaces: tree.spaces.into_values().collect(),
        }
    }
}

impl Default for SpaceTree {
    fn default() -> Self {
        let fixed = |id, parent, name: &str| Space {
            id,
            parent,
            name: name.to_owned(),
            limits: Limits::default(),
            default_mode: None,
            paused: false,
            created_ms: 0,
            revision: 0,
        };
        TreeRecord {
            revision: 0,
            spaces: vec![
                fixed(ALL_SPACES, None, ALL_SPACES_NAME),
                fixed(GENERAL, Some(ALL_SPACES), GENERAL_NAME),
            ],
            items: Vec::new(),
        }
        .into()
    }
}

impl SpaceTree {
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn get(&self, id: SpaceId) -> Option<&Space> {
        self.spaces.get(&id)
    }

    pub fn spaces(&self) -> impl Iterator<Item = &Space> {
        self.spaces.values()
    }

    pub fn items(&self) -> impl Iterator<Item = SpaceItem> + '_ {
        self.items.iter().flat_map(|((kind, item), spaces)| {
            spaces.iter().map(|(space, access)| SpaceItem {
                kind: *kind,
                item: item.clone(),
                space: *space,
                access: *access,
            })
        })
    }

    /// Whether anything but the untouched General space exists, which is when
    /// spaces are worth showing.
    pub fn is_used(&self) -> bool {
        self.is_divided()
            || self
                .spaces
                .values()
                .any(|space| !space.limits.is_empty() || space.paused)
    }

    /// Whether a space besides General exists, which is when one can hold
    /// something the others must not see.
    pub fn is_divided(&self) -> bool {
        self.spaces
            .keys()
            .any(|id| ![GENERAL, ALL_SPACES].contains(id))
    }

    /// The name of `space`, once there is another to tell it from.
    pub fn distinct_name(&self, space: SpaceId) -> Option<&str> {
        self.get(space)
            .filter(|_| self.is_divided())
            .map(|space| space.name.as_str())
    }

    /// The levels above and including `id`, the baseline first. `None` when
    /// `id` or a level above it is missing.
    pub fn chain(&self, id: SpaceId) -> Option<Vec<&Space>> {
        let mut chain = Vec::new();
        let mut next = Some(id);
        while let Some(id) = next {
            if chain.len() > MAX_DEPTH {
                return None;
            }
            let space = self.spaces.get(&id)?;
            chain.push(space);
            next = space.parent;
        }
        chain.reverse();
        (chain.first()?.id == ALL_SPACES).then_some(chain)
    }

    /// Every space with how deep it sits, each one below the space that holds
    /// it and siblings by name, General first.
    pub fn outline(&self) -> Vec<(usize, &Space)> {
        let mut outline: Vec<_> = self
            .spaces()
            .filter_map(|space| {
                let chain = self.chain(space.id)?;
                let place: Vec<_> = chain
                    .iter()
                    .map(|level| (level.id != GENERAL, level.name.to_lowercase()))
                    .collect();
                Some((place, space))
            })
            .collect();
        outline.sort_by(|(first, _), (second, _)| first.cmp(second));
        outline
            .into_iter()
            .map(|(place, space)| (place.len() - 1, space))
            .collect()
    }

    /// The names from the outermost space down to `id`, such as
    /// `Caudra/Release`, or the id of a space that is gone.
    pub fn path(&self, id: SpaceId) -> String {
        let Some(chain) = self.chain(id) else {
            return id.to_string();
        };
        let named = if chain.len() > 1 { &chain[1..] } else { &chain };
        let names: Vec<&str> = named.iter().map(|space| space.name.as_str()).collect();
        names.join(&PATH_SEPARATOR.to_string())
    }

    /// How a [`scoped`] key reads where its space is not shown beside it:
    /// `Caudra/Release/name`, or the bare name in General.
    pub fn name(&self, key: &str) -> String {
        let (space, name) = split_scoped(key);
        if space == GENERAL {
            return name.to_owned();
        }
        format!("{}{PATH_SEPARATOR}{name}", self.path(space))
    }

    /// The key of a name written as [`SpaceTree::name`] shows it.
    pub fn key(&self, name: &str) -> Result<String, SpaceError> {
        let Some((space, name)) = name.rsplit_once(PATH_SEPARATOR) else {
            return Ok(name.to_owned());
        };
        let space = self.find(space)?;
        if space == ALL_SPACES {
            return Err(SpaceError::Baseline);
        }
        Ok(scoped(space, name))
    }

    /// The space at `path`, in any case.
    pub fn at(&self, path: &str) -> Option<SpaceId> {
        self.spaces()
            .find(|space| self.path(space.id).eq_ignore_ascii_case(path))
            .map(|space| space.id)
    }

    /// The space an id, a path or a name that only one space has means.
    pub fn find(&self, selector: &str) -> Result<SpaceId, SpaceError> {
        if let Some(space) = selector.parse().ok().and_then(|id| self.get(id)) {
            return Ok(space.id);
        }
        if let Some(space) = self.at(selector) {
            return Ok(space);
        }
        let named: Vec<SpaceId> = self
            .spaces()
            .filter(|space| space.name.eq_ignore_ascii_case(selector))
            .map(|space| space.id)
            .collect();
        match named.as_slice() {
            [] => Err(SpaceError::Unknown(selector.to_owned())),
            [space] => Ok(*space),
            several => {
                let paths: Vec<String> = several.iter().map(|id| self.path(*id)).collect();
                Err(SpaceError::Ambiguous {
                    name: selector.to_owned(),
                    paths: paths.join(AMONG_PATHS),
                })
            }
        }
    }

    /// `id` and every space inside it.
    pub fn within(&self, id: SpaceId) -> BTreeSet<SpaceId> {
        self.spaces
            .keys()
            .copied()
            .filter(|space| {
                self.chain(*space)
                    .is_some_and(|chain| chain.iter().any(|level| level.id == id))
            })
            .collect()
    }

    /// The space `item` belongs to: the one that named it, or for what no
    /// space names, General unless another one claims it.
    pub fn home(&self, kind: ItemKind, item: &str) -> SpaceId {
        if kind.is_named_per_space() {
            return split_scoped(item).0;
        }
        self.accesses(kind, item)
            .into_iter()
            .flatten()
            .find_map(|(space, access)| (*access == Access::Home).then_some(*space))
            .unwrap_or(GENERAL)
    }

    /// What `space` may do with `item`, or `None` when it cannot know of it.
    pub fn access(&self, space: SpaceId, kind: ItemKind, item: &str) -> Option<Access> {
        if self.home(kind, item) == space {
            return Some(Access::Home);
        }
        self.accesses(kind, item)?.get(&space).copied()
    }

    /// The spaces `item` is shared with, and what each may do with it.
    pub fn shares(&self, kind: ItemKind, item: &str) -> impl Iterator<Item = (SpaceId, Access)> {
        let held = self.accesses(kind, item).into_iter().flatten();
        held.map(|(space, access)| (*space, *access))
            .filter(|(_, access)| *access != Access::Home)
    }

    /// The topic reached by a plain name. A share reserves the name in the receiving space.
    pub fn topic(&self, space: SpaceId, name: &str) -> String {
        self.items
            .iter()
            .find_map(|((kind, key), shares)| {
                (*kind == ItemKind::Topic
                    && shares.contains_key(&space)
                    && split_scoped(key).1 == name)
                    .then(|| key.clone())
            })
            .unwrap_or_else(|| scoped(space, name))
    }

    fn accesses(&self, kind: ItemKind, item: &str) -> Option<&BTreeMap<SpaceId, Access>> {
        self.items.get(&(kind, item.to_owned()))
    }

    fn sibling_named(&self, space: &Space) -> bool {
        self.spaces.values().any(|other| {
            other.id != space.id
                && (other.parent == space.parent || other.id == ALL_SPACES)
                && other.name.eq_ignore_ascii_case(&space.name)
        })
    }

    /// Checks that `space` may stand in this tree as it is, in place of the
    /// space of the same id.
    fn check(&self, space: &Space) -> Result<(), SpaceError> {
        let name = &space.name;
        if name.trim() != name
            || name.is_empty()
            || name.chars().count() > MAX_NAME_CHARS
            || name
                .contains(|character: char| character.is_control() || character == PATH_SEPARATOR)
        {
            return Err(SpaceError::Name);
        }
        space.limits.validate()?;
        let Some(parent) = space.parent else {
            return if space.id == ALL_SPACES {
                Ok(())
            } else {
                Err(SpaceError::Fixed("A space without a parent"))
            };
        };
        let inside = self.within(space.id);
        if inside.contains(&parent) || parent == space.id {
            return Err(SpaceError::Cycle);
        }
        let above = self
            .chain(parent)
            .ok_or(SpaceError::NotFound(parent))?
            .len();
        let own_depth = self.chain(space.id).map_or(0, |chain| chain.len() - 1);
        let below = inside
            .iter()
            .filter_map(|id| self.chain(*id))
            .map(|chain| chain.len() - 1 - own_depth)
            .max()
            .unwrap_or_default();
        if above + below > MAX_DEPTH {
            return Err(SpaceError::TooDeep);
        }
        if self.sibling_named(space) {
            return Err(SpaceError::NameTaken(name.clone()));
        }
        Ok(())
    }
}

/// The spaces of a hub, as it sends them to a machine it manages.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HubTree {
    /// Every space, and the things the hub decided about. Here a thing that
    /// belongs to General has a row that says so.
    pub tree: SpaceTree,
    /// Each space that is gone, with the one that now has what it held.
    pub gone: BTreeMap<SpaceId, SpaceId>,
    /// The spaces that somebody moved each project out of on its way to where it
    /// is now. The way begins where nobody's move put it, as where it was made.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub moved: BTreeMap<ProjectId, BTreeSet<SpaceId>>,
}

impl HubTree {
    /// As [`Spaces::resolve`] answers it.
    pub fn resolve(&self, space: SpaceId) -> Option<SpaceId> {
        match self.tree.get(space) {
            Some(space) => Some(space.id),
            None => self.gone.get(&space).copied(),
        }
    }

    /// Whether somebody moved `project` out of the space it has in `own`, to the
    /// one it has here.
    pub fn moves(&self, project: ProjectId, own: &SpaceTree) -> bool {
        let item = project.to_string();
        let home = own.home(ItemKind::Project, &item);
        let left = self.moved.get(&project);
        home != self.tree.home(ItemKind::Project, &item)
            && left.is_some_and(|left| left.contains(&home))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct NewSpace {
    pub name: String,
    pub parent: SpaceId,
    pub limits: Limits,
    pub default_mode: Option<PermissionMode>,
}

/// The tree in a database. Every edit names the `actor` who made it.
pub struct Spaces<'a> {
    connection: &'a Connection,
}

/// Whether the machine of `state_dir` has a space besides General.
pub fn is_divided(state_dir: &StateDir) -> Result<bool, SpaceError> {
    match SessionDatabase::open_with_spaces(&state_dir.for_class(StateClass::Persistent))? {
        Some(database) => Ok(database.spaces().tree()?.is_divided()),
        None => Ok(false),
    }
}

impl SessionDatabase {
    pub fn spaces(&self) -> Spaces<'_> {
        Spaces {
            connection: self.connection(),
        }
    }

    /// What the sessions of `spaces` did, and who else worked there.
    pub fn space_records(&self, spaces: &BTreeSet<SpaceId>) -> Result<SpaceRecords, SpaceError> {
        self.spaces().at_once(|Spaces { connection }| {
            let spaces = encode(spaces)?;
            let mut stored = connection.prepare_cached(
                "SELECT id, title, created_at, updated_at FROM sessions
                 WHERE space_id IN (SELECT value FROM json_each(?1)) ORDER BY created_at, id",
            )?;
            let mut rows = stored.query([&spaces])?;
            let mut sessions = Vec::new();
            while let Some(row) = rows.next()? {
                let id = id_from_row(row, 0)?;
                sessions.push(RecordedSession {
                    id,
                    title: row.get(1)?,
                    created_at: from_i64(row.get(2)?, SESSION_CREATED_FIELD)?,
                    updated_at: from_i64(row.get(3)?, SESSION_UPDATED_FIELD)?,
                    used: self.used_by_session(id)?,
                    uses: query_uses(connection, id)?,
                });
            }
            let nodes = connection
                .prepare_cached(
                    "SELECT DISTINCT node FROM space_spend
                     WHERE space IN (SELECT value FROM json_each(?1)) AND node != ?2",
                )?
                .query_map([spaces.as_str(), THIS_NODE], |row| row.get(0))?
                .collect::<Result<_, _>>()?;
            Ok(SpaceRecords { sessions, nodes })
        })
    }
}

impl Spaces<'_> {
    /// The revision of the last change, which grows with every one.
    pub fn revision(&self) -> Result<u64, SpaceError> {
        Ok(revision(self.connection)?)
    }

    pub fn tree(&self) -> Result<SpaceTree, SpaceError> {
        let transaction = Scope::open(self.connection, TransactionBehavior::Deferred)?;
        Ok(tree(&transaction)?)
    }

    /// Checks that things may live in `space`.
    pub fn check_holder(&self, space: SpaceId) -> Result<(), SpaceError> {
        check_holder(self.connection, space)
    }

    /// The tree with what became of each deleted space. Unlike
    /// [`Self::tree_for`], it has no rows for what belongs to General and names
    /// no moves.
    pub fn tree_and_gone(&self) -> Result<HubTree, SpaceError> {
        let transaction = Scope::open(self.connection, TransactionBehavior::Deferred)?;
        let tree = tree(&transaction)?;
        let gone = gone(&transaction, &tree)?;
        Ok(HubTree {
            tree,
            gone,
            moved: BTreeMap::new(),
        })
    }

    /// The alias an owner means by `name`: that of the space it names, else
    /// General's, else that of the only space with an agent of this name.
    /// With `persistent`, the names of plain sessions do not count.
    pub fn owner_alias(&self, name: &str, persistent: bool) -> Result<String, SpaceError> {
        let tree = self.tree()?;
        if let Some((space, name)) = name.rsplit_once(PATH_SEPARATOR) {
            return Ok(scoped(tree.find(space)?, &canonical_slug::<PeerName>(name)));
        }
        let alias = canonical_slug::<PeerName>(name);
        let mut statement = self.connection.prepare_cached(
            "SELECT alias FROM agent_aliases JOIN agents USING(agent_id)
             WHERE retired_ms IS NULL AND persistent >= ?2
               AND substr(alias, instr(alias, '/') + 1) = ?1 ORDER BY alias",
        )?;
        let keys = statement
            .query_map(params![alias, persistent], |row| row.get(0))?
            .collect::<Result<Vec<String>, _>>()?;
        match keys.as_slice() {
            [key] => Ok(key.clone()),
            keys if keys.is_empty() || keys.contains(&alias) => Ok(alias),
            keys => {
                let names: Vec<String> = keys.iter().map(|key| tree.name(key)).collect();
                Err(SpaceError::AmbiguousAlias {
                    alias,
                    names: names.join(AMONG_PATHS),
                })
            }
        }
    }

    /// Runs `read` on the database as it stands now, whatever others write to
    /// it meanwhile.
    pub fn at_once<T>(
        &self,
        read: impl FnOnce(&Self) -> Result<T, SpaceError>,
    ) -> Result<T, SpaceError> {
        let _snapshot = Scope::open(self.connection, TransactionBehavior::Deferred)?;
        read(self)
    }

    /// Runs `work` in one transaction, which every edit in it joins. An error
    /// from `work` takes all of them back. The history shows what the outermost
    /// call changed as one edit.
    pub fn atomically<T, E: From<SpaceError>>(
        &self,
        work: impl FnOnce(&Self) -> Result<T, E>,
    ) -> Result<T, E> {
        let transaction = Scope::open(self.connection, TransactionBehavior::Immediate)
            .map_err(SpaceError::from)?;
        let first = self.revision()? + 1;
        let value = work(self)?;
        join_from(self.connection, first).map_err(SpaceError::from)?;
        transaction.commit().map_err(SpaceError::from)?;
        Ok(value)
    }

    pub fn create(&self, new: NewSpace, actor: &str) -> Result<Space, SpaceError> {
        self.write(|connection| {
            self.check_edit(None)?;
            let space = Space {
                id: SpaceId::generate(),
                parent: Some(new.parent),
                name: new.name,
                limits: new.limits,
                default_mode: new.default_mode,
                paused: false,
                created_ms: now_millis(),
                revision: 0,
            };
            tree(connection)?.check(&space)?;
            Ok(put(connection, None, space, actor)?)
        })
    }

    /// Applies `edit` to the space `id`, which must still be at `expected`
    /// when a reader's revision is given.
    pub fn update(
        &self,
        id: SpaceId,
        expected: Option<u64>,
        actor: &str,
        edit: impl FnOnce(&mut Space),
    ) -> Result<Space, SpaceError> {
        self.write(|connection| {
            self.check_edit(None)?;
            let tree = tree(connection)?;
            let before = tree.get(id).ok_or(SpaceError::NotFound(id))?.clone();
            if expected.is_some_and(|expected| expected != before.revision) {
                return Err(SpaceError::Conflict);
            }
            let mut after = before.clone();
            edit(&mut after);
            after.id = before.id;
            after.created_ms = before.created_ms;
            after.revision = before.revision;
            if after == before {
                return Ok(before);
            }
            let renamed = after.name != before.name;
            let moved = after.parent != before.parent;
            if id == ALL_SPACES && (renamed || moved || after.paused != before.paused) {
                return Err(SpaceError::Fixed("The baseline"));
            }
            if id == GENERAL && (renamed || moved) {
                return Err(SpaceError::Fixed("General"));
            }
            tree.check(&after)?;
            Ok(put(connection, Some(before), after, actor)?)
        })
    }

    /// Creates the space `name` next to General, for tests.
    #[cfg(debug_assertions)]
    pub fn made(&self, name: &str) -> SpaceId {
        let new = NewSpace {
            name: name.to_owned(),
            parent: ALL_SPACES,
            limits: Limits::default(),
            default_mode: None,
        };
        self.create(new, TEST_ACTOR).unwrap().id
    }

    /// Applies `edit` to the space `id`, for tests.
    #[cfg(debug_assertions)]
    pub fn changed(&self, id: SpaceId, edit: impl FnOnce(&mut Space)) {
        self.update(id, None, TEST_ACTOR, edit).unwrap();
    }

    /// Deletes the space `id`, handing what it holds, its inner spaces and its
    /// spend to `into`.
    pub fn delete(&self, id: SpaceId, into: SpaceId, actor: &str) -> Result<(), SpaceError> {
        self.write(|connection| {
            self.check_edit(None)?;
            let tree = tree(connection)?;
            let space = tree.get(id).ok_or(SpaceError::NotFound(id))?;
            self.remove(space.clone(), into, actor, NameClash::Refuse)
        })
    }

    /// Deletes `space`, also on a machine that a hub manages. The history
    /// keeps the space as it is given here.
    fn remove(
        &self,
        space: Space,
        into: SpaceId,
        actor: &str,
        clash: NameClash,
    ) -> Result<(), SpaceError> {
        self.write(|connection| {
            let tree = tree(connection)?;
            let id = space.id;
            if id == ALL_SPACES || id == GENERAL {
                return Err(SpaceError::Fixed("This space"));
            }
            if into == ALL_SPACES {
                return Err(SpaceError::Baseline);
            }
            if tree.get(into).is_none() {
                return Err(SpaceError::NotFound(into));
            }
            if tree.within(id).contains(&into) {
                return Err(SpaceError::Cycle);
            }
            let aliases = connection
                .prepare(
                    "SELECT agent_id FROM agent_aliases WHERE retired_ms IS NULL AND alias GLOB ?1",
                )?
                .query_map([scoped(id, "*")], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            for agent in aliases {
                move_alias(connection, &agent, into, clash)?;
            }
            // An inner space of the same name may take its place.
            connection.execute(
                "UPDATE spaces SET name = id WHERE id = ?1",
                params![id.to_string()],
            )?;
            let tree = self::tree(connection)?;
            for child in tree.spaces().filter(|child| child.parent == Some(id)) {
                let moved = Space {
                    parent: Some(into),
                    ..child.clone()
                };
                tree.check(&moved)?;
                put(connection, Some(child.clone()), moved, actor)?;
            }
            let held: Vec<SpaceItem> = tree.items().filter(|item| item.space == id).collect();
            for SpaceItem {
                kind, item, access, ..
            } in held
            {
                if access == Access::Home {
                    settle(connection, kind, &item, into, actor, Cause::Edit)?;
                } else {
                    change_item(connection, kind, &item, id, actor, Cause::Edit, |rows| {
                        rows.remove(&id);
                    })?;
                }
            }
            for key in named_keys(connection, Some(ItemKind::Topic), TOPIC_TABLES, id)? {
                move_named(
                    connection,
                    Some(ItemKind::Topic),
                    TOPIC_TABLES,
                    &key,
                    into,
                    actor,
                    clash,
                )?;
            }
            for key in named_keys(connection, None, GROUP_TABLES, id)? {
                move_named(connection, None, GROUP_TABLES, &key, into, actor, clash)?;
            }
            let named = tree
                .items
                .keys()
                .filter(|(kind, item)| *kind == ItemKind::Secret && tree.home(*kind, item) == id);
            for (kind, item) in named {
                forget(connection, *kind, item, actor)?;
            }
            let ids = params![id.to_string(), into.to_string()];
            for table in ["sessions", "messages", "deliveries"] {
                let sql = format!("UPDATE {table} SET space_id = ?2 WHERE space_id = ?1");
                connection.execute(&sql, ids)?;
            }
            // An open stream keeps reading the space it began in, so the
            // next generation ends it and its program opens another.
            connection.execute(
                "UPDATE mail_subscriptions SET generation = generation + 1 WHERE token_id IN
                 (SELECT token_id FROM mail_tokens WHERE scopes ->> '$.space' = ?1)",
                params![id.to_string()],
            )?;
            connection.execute(
                "UPDATE mail_tokens SET scopes = json_set(scopes, '$.space', ?2)
                 WHERE scopes ->> '$.space' = ?1",
                ids,
            )?;
            connection.execute(
                "INSERT INTO space_spend (space, node, day, micros, tokens)
                 SELECT ?2, node, day, micros, tokens FROM space_spend WHERE space = ?1
                 ON CONFLICT(space, node, day) DO UPDATE SET
                     micros = micros + excluded.micros, tokens = tokens + excluded.tokens",
                ids,
            )?;
            connection.execute(
                "DELETE FROM space_spend WHERE space = ?1",
                params![id.to_string()],
            )?;
            connection.execute("DELETE FROM spaces WHERE id = ?1", params![id.to_string()])?;
            record(
                connection,
                id,
                actor,
                &Change::Space {
                    before: Some(Box::new(space)),
                    after: None,
                    into: Some(into),
                },
            )?;
            Ok(())
        })
    }

    pub fn move_agent(&self, id: AgentId, into: SpaceId, actor: &str) -> Result<(), SpaceError> {
        self.write(|connection| {
            let agent = id.to_string();
            let mut active = connection.prepare_cached(
                "SELECT 1 FROM agents WHERE agent_id = ?1 AND persistent AND lifecycle != 'retired'",
            )?;
            if !active.exists([&agent])? {
                return Err(SpaceError::NoAgent);
            }
            if home(connection, ItemKind::Agent, &agent)? == into {
                return Ok(());
            }
            if has_conversation(connection, &agent)? {
                return Err(SpaceError::Bound);
            }
            move_agent(connection, &agent, into, actor, NameClash::Refuse)
        })
    }

    pub fn move_named(
        &self,
        kind: ItemKind,
        key: &str,
        into: SpaceId,
        actor: &str,
    ) -> Result<(), SpaceError> {
        self.write(|connection| {
            check_holder(connection, into)?;
            check_holder(connection, split_scoped(key).0)?;
            let tables = match kind {
                ItemKind::Topic => {
                    parse_topic(split_scoped(key).1).map_err(|_| SpaceError::Topic)?;
                    TOPIC_TABLES
                }
                ItemKind::Secret => &[],
                _ => return Err(SpaceError::Named(kind)),
            };
            let clash = NameClash::Refuse;
            move_named(connection, Some(kind), tables, key, into, actor, clash)
        })
    }

    /// Moves `item` to `space`. Whom it is shared with stays.
    pub fn set_home(
        &self,
        kind: ItemKind,
        item: &str,
        space: SpaceId,
        actor: &str,
    ) -> Result<(), SpaceError> {
        if kind == ItemKind::Agent {
            return self.move_agent(item.parse().map_err(|_| SpaceError::NoAgent)?, space, actor);
        }
        self.write(|connection| {
            self.check_edit(Some(kind))?;
            settle(connection, kind, item, space, actor, Cause::Edit)
        })
    }

    /// Shares `item` with `space`, or stops sharing it when `access` is
    /// `None`. The space it belongs to always keeps it.
    pub fn share(
        &self,
        kind: ItemKind,
        item: &str,
        space: SpaceId,
        access: Option<Access>,
        actor: &str,
    ) -> Result<(), SpaceError> {
        self.write(|connection| {
            self.check_edit(Some(kind))?;
            check_holder(connection, space)?;
            let current = tree(connection)?;
            if kind == ItemKind::Topic && access.is_some() {
                let (from, name) = split_scoped(item);
                check_holder(connection, from)?;
                parse_topic(name).map_err(|_| SpaceError::Topic)?;
                if current.topic(from, name) != item {
                    return Err(SpaceError::Taken(name.into()));
                }
                let target = scoped(space, name);
                if from != space && is_taken(connection, Some(kind), TOPIC_TABLES, item, &target)? {
                    return Err(SpaceError::Taken(name.into()));
                }
            }
            if current.home(kind, item) == space {
                return Ok(());
            }
            change_item(connection, kind, item, space, actor, Cause::Edit, |rows| {
                match access.filter(|access| *access != Access::Home) {
                    Some(access) => rows.insert(space, access),
                    None => rows.remove(&space),
                };
            })?;
            Ok(())
        })
    }

    /// Forgets `item`, which no longer exists.
    pub fn forget_item(&self, kind: ItemKind, item: &str, actor: &str) -> Result<(), SpaceError> {
        self.write(|connection| Ok(forget(connection, kind, item, actor)?))
    }

    /// The space `session` belongs to, `None` while none was decided or the
    /// session was never saved.
    pub fn session_space(&self, session: SessionId) -> Result<Option<SpaceId>, SpaceError> {
        Ok(session_space(self.connection, session)?)
    }

    /// The persistent agent whose conversation `session` is, by name, with the
    /// limits it is held to. `None` when nothing limits it.
    pub fn agent_limits(&self, session: SessionId) -> Result<Option<(String, Limits)>, SpaceError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT coalesce(name, agent_id), limits FROM agent_sessions
             WHERE session_id = ?1 AND limits IS NOT NULL",
        )?;
        let mut rows = statement.query([session.to_string()])?;
        Ok(match rows.next()? {
            Some(row) => Some((row.get(0)?, json(row, 1, SESSION_LIMITS_FIELD)?)),
            None => None,
        })
    }

    /// [`Self::session_space`], where an undecided or unsaved session is in
    /// General while there is no other space.
    pub fn settled_space(&self, session: SessionId) -> Result<Option<SpaceId>, SpaceError> {
        Ok(match self.session_space(session)? {
            None if !self.tree()?.is_divided() => Some(GENERAL),
            space => space,
        })
    }

    /// The space of a session of this machine: only one that is not saved may
    /// supply its own.
    pub fn reported(
        &self,
        session: SessionId,
        reported: SpaceId,
    ) -> Result<Option<SpaceId>, SpaceError> {
        let stored: Option<Option<String>> = self
            .connection
            .prepare_cached("SELECT space_id FROM sessions WHERE id = ?1")?
            .query_row([session.as_bytes().as_slice()], |row| row.get(0))
            .optional()?;
        match stored {
            Some(known) => Ok(known.map(|text| parse_space(&text)).transpose()?),
            None => Ok(Some(reported)),
        }
    }

    /// Moves saved sessions to `space` and returns how many were elsewhere.
    /// What a hub decided about its machine is never refused.
    pub fn move_sessions(
        &self,
        sessions: &[SessionId],
        space: SpaceId,
        actor: &str,
    ) -> Result<usize, SpaceError> {
        let clash = match actor {
            HUB_ACTOR => NameClash::Number,
            _ => NameClash::Refuse,
        };
        self.write(|connection| {
            check_holder(connection, space)?;
            let mut assign = connection.prepare_cached(
                "UPDATE sessions SET space_id = ?2 WHERE id = ?1 AND space_id IS NOT ?2",
            )?;
            // A machine set up from a copy of this one has sessions of the same ids.
            let mut holders = connection.prepare_cached(
                "SELECT agent_id, persistent FROM agents
                 WHERE node = origin_hub AND (holder_session = ?1 OR agent_id IN
                 (SELECT agent_id FROM agent_conversations WHERE session_id = ?1))",
            )?;
            let mut moved = BTreeMap::<_, Vec<SessionId>>::new();
            for session in sessions {
                let before = session_space(connection, *session)?;
                if assign.execute(params![session.as_bytes().as_slice(), space.to_string()])? > 0 {
                    let agents = holders.query_map([session.to_string()], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?))
                    })?;
                    for agent in agents {
                        let (agent, persistent) = agent?;
                        match persistent {
                            true => move_agent(connection, &agent, space, actor, clash)?,
                            false => move_alias(connection, &agent, space, clash)?,
                        }
                    }
                    moved.entry(before).or_default().push(*session);
                }
            }
            let count = moved.values().map(Vec::len).sum();
            for (before, sessions) in moved {
                let change = Change::Sessions {
                    sessions,
                    before,
                    after: space,
                };
                record(connection, space, actor, &change)?;
            }
            Ok(count)
        })
    }

    /// Moves `sessions`, which worked on `project` in the space it had `before`,
    /// along with it to the one where it is by now, and so the memory
    /// collections of the former space that show in it. A collection stays while
    /// it also shows in a project of another space, if the same edit took it out
    /// of the former space already, as an undo may, or while a hub shares it,
    /// because it may show in projects of that hub which this machine does not
    /// know. While the former space may still use the project, only what came
    /// there along with it goes back, because the rest may hold what only that
    /// space knows.
    pub fn follow_project(
        &self,
        project: ProjectId,
        mut sessions: Vec<SessionId>,
        before: &SpaceTree,
        actor: &str,
    ) -> Result<(), SpaceError> {
        self.write(|connection| {
            let tree = tree(connection)?;
            let project = project.to_string();
            let [former, space] =
                [before, &tree].map(|tree| tree.home(ItemKind::Project, &project));
            let came = match tree.access(former, ItemKind::Project, &project) {
                Some(_) => Some(self.came_with(&project, space, former)?),
                None => None,
            };
            if let Some((came, _)) = &came {
                sessions.retain(|session| came.contains(session));
            }
            self.move_sessions(&sessions, space, actor)?;
            let mut shown = BTreeMap::<String, BTreeSet<String>>::new();
            let mut statement = connection.prepare_cached(SELECT_SHOWN)?;
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                shown.entry(row.get(0)?).or_default().insert(row.get(1)?);
            }
            let left = resolve(connection, former)?;
            let mut mirrored = connection.prepare_cached(SELECT_MIRRORED)?;
            for (scope, projects) in shown {
                let Some(collection) = Collection::from_scope(&scope) else {
                    continue;
                };
                let name = collection.as_str();
                let there = |project: &String| tree.home(ItemKind::Project, project) == space;
                let goes = came.as_ref().is_none_or(|(_, came)| came.contains(name));
                if goes
                    && before.home(ItemKind::Memory, name) == former
                    && Some(tree.home(ItemKind::Memory, name)) == left
                    && projects.contains(&project)
                    && projects.iter().all(there)
                    && !mirrored.exists([name])?
                {
                    let kind = ItemKind::Memory;
                    settle(connection, kind, name, space, actor, Cause::Edit)?;
                }
            }
            Ok(())
        })
    }

    /// The sessions and the memory collections that came from `from` to `to`
    /// along with `project` the last time it did.
    fn came_with(
        &self,
        project: &str,
        from: SpaceId,
        to: SpaceId,
    ) -> Result<(BTreeSet<SessionId>, BTreeSet<String>), SpaceError> {
        let history = self.history(Some(to), None, EVERY_EDIT)?;
        let brought = |edit: &&[Revision]| {
            let wanted = Some((ItemKind::Project, project, [from, to]));
            edit.iter().any(|made| made.change.moved() == wanted)
        };
        let newest = history
            .chunk_by(|newer, older| newer.batch == older.batch)
            .find(brought);
        let (mut sessions, mut collections) = (BTreeSet::new(), BTreeSet::new());
        for made in newest.into_iter().flatten() {
            match &made.change {
                Change::Sessions {
                    sessions: along,
                    before,
                    after,
                } if (*before, *after) == (Some(from), to) => sessions.extend(along),
                change => {
                    if let Some((ItemKind::Memory, name, spaces)) = change.moved()
                        && spaces == [from, to]
                    {
                        collections.insert(name.to_owned());
                    }
                }
            }
        }
        Ok((sessions, collections))
    }

    /// Stores that `after` decided that `folder`, a local id of this machine,
    /// belongs to `project`. Does nothing once the folder belongs to another one
    /// or somebody else than `before` decided it.
    pub fn decide_folder(
        &self,
        folder: String,
        project: ProjectId,
        before: Option<DecidedBy>,
        after: Option<DecidedBy>,
        actor: &str,
    ) -> Result<(), SpaceError> {
        self.write(|connection| {
            let decided = connection
                .prepare_cached(
                    "UPDATE project_bindings SET decided_by = ?4
                     WHERE local_id = ?1 AND project_id = ?2 AND decided_by IS ?3",
                )?
                .execute(params![
                    folder,
                    project.to_string(),
                    before.map(DecidedBy::as_str),
                    after.map(DecidedBy::as_str),
                ])?;
            if decided > 0 {
                let space = tree(connection)?.home(ItemKind::Project, &project.to_string());
                let change = Change::Folder {
                    folder,
                    project,
                    before,
                    after,
                };
                record(connection, space, actor, &change)?;
            }
            Ok(())
        })
    }

    /// The space of each conversation that a persistent agent has on this
    /// machine, for [`Self::follow_sessions`] on its hub.
    pub fn agent_spaces(&self) -> Result<BTreeMap<SessionId, SpaceId>, SpaceError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT agent_id, session_id, generation, bound_ms FROM agent_sessions",
        )?;
        let mut rows = statement.query([])?;
        let mut spaces = BTreeMap::new();
        while let Some(row) = rows.next()? {
            let session = conversation_row(row)?.session;
            if let Some(space) = session_space(self.connection, session)? {
                spaces.insert(session, space);
            }
        }
        Ok(spaces)
    }

    /// Moves each agent pinned to the machine `node` to the space that its
    /// conversation has there by `spaces`.
    pub fn follow_sessions(
        &self,
        node: &str,
        spaces: &BTreeMap<SessionId, SpaceId>,
    ) -> Result<(), SpaceError> {
        if spaces.is_empty() {
            return Ok(());
        }
        self.write(|connection| {
            let tree = tree(connection)?;
            let holders = resolve_all(connection, &tree)?;
            let mut pinned = connection.prepare_cached(
                "SELECT agent_id, session_id, generation, bound_ms
                 FROM agent_conversations JOIN agents USING(agent_id)
                 WHERE node = ?1 AND persistent AND lifecycle != 'retired'",
            )?;
            let mut rows = pinned.query([node])?;
            while let Some(row) = rows.next()? {
                let ConversationBinding { agent, session, .. } = conversation_row(row)?;
                let agent = agent.to_string();
                let space = spaces.get(&session).and_then(|space| holders.get(space));
                if let Some(space) = space
                    && tree.home(ItemKind::Agent, &agent) != *space
                {
                    move_agent(connection, &agent, *space, node, NameClash::Number)?;
                }
            }
            Ok(())
        })
    }

    /// Moves the names that `session` holds on the machine `node` to `space`,
    /// where that machine has it now. A session of this machine that is saved
    /// takes them along in [`Self::move_sessions`], and the name of a persistent
    /// agent follows in [`Self::follow_sessions`].
    pub fn follow_session(
        &self,
        node: &str,
        session: SessionId,
        space: SpaceId,
    ) -> Result<(), SpaceError> {
        self.write(|connection| {
            check_holder(connection, space)?;
            let confirmed = self.reported(session, space)? == Some(space);
            let mut held = connection.prepare_cached(
                "SELECT agent_id FROM agents
                 WHERE node = ?1 AND holder_session = ?2 AND NOT persistent
                 AND (?3 OR node != origin_hub)",
            )?;
            let mut rows = held.query(params![node, session.to_string(), confirmed])?;
            while let Some(row) = rows.next()? {
                let agent: String = row.get(0)?;
                move_alias(connection, &agent, space, NameClash::Number)?;
            }
            Ok(())
        })
    }

    /// The newest `limit` edits, or those that came before the edit `before`,
    /// each with every revision it made, the newest first. With a `space`, only
    /// edits of it or of an item it has, had or shares.
    pub fn history(
        &self,
        space: Option<SpaceId>,
        before: Option<u64>,
        limit: usize,
    ) -> Result<Vec<Revision>, SpaceError> {
        let mut statement = self.connection.prepare_cached(SELECT_HISTORY)?;
        let rows = statement.query(params![
            space.map(|space| space.to_string()),
            before.map(batch_number),
            to_i64(limit, REVISION_FIELD)?
        ])?;
        Ok(revisions_from(rows)?)
    }

    /// Puts back what the edit `batch` changed, as an edit that can be undone
    /// as well. What already is as it was before stays as it is. A session it
    /// moved goes back only where `returning` names the space it came from.
    pub fn undo(
        &self,
        batch: u64,
        returning: &BTreeMap<SessionId, SpaceId>,
        actor: &str,
    ) -> Result<(), SpaceError> {
        self.write(|connection| {
            let mut statement = connection.prepare_cached(SELECT_BATCH)?;
            let revisions = revisions_from(statement.query([batch_number(batch)])?)?;
            if !can_undo(&revisions, false) {
                return Err(SpaceError::NoUndo);
            }
            let moves_sessions = revisions
                .iter()
                .any(|revision| matches!(revision.change, Change::Sessions { .. }));
            for revision in revisions {
                self.put_back(revision.change, returning, moves_sessions, actor)?;
            }
            Ok(())
        })
        .map_err(|error| match error {
            SpaceError::NotFound(_) | SpaceError::NoAgent => SpaceError::Changed,
            error => error,
        })
    }

    fn put_back(
        &self,
        change: Change,
        returning: &BTreeMap<SessionId, SpaceId>,
        moves_sessions: bool,
        actor: &str,
    ) -> Result<(), SpaceError> {
        let connection = self.connection;
        match change {
            Change::Space {
                before: Some(before),
                after: Some(after),
                ..
            } => {
                let tree = tree(connection)?;
                let now = tree.get(after.id).ok_or(SpaceError::NotFound(after.id))?;
                let back = reverted(&fields(&before)?, &fields(&after)?, &fields(now)?)?;
                let back =
                    serde_json::from_value(back).map_err(|error| corrupt(CHANGE_FIELD, error))?;
                self.update(after.id, None, actor, |space| *space = back)?;
            }
            Change::Item {
                kind,
                item,
                before,
                after,
                ..
            } => {
                self.check_edit(Some(kind))?;
                let now = with_home(kind, &item, item_rows(connection, kind, &item)?);
                if now == before {
                    return Ok(());
                }
                let home = home_in(&before);
                let mut expected = holders(&after);
                let away = home_in(&now) != home;
                if kind == ItemKind::Agent && has_conversation(connection, &item)? {
                    // It lives where its conversation does, which was put back first.
                    if away && home_in(&after) != home {
                        return match moves_sessions {
                            true => Ok(()),
                            false => Err(SpaceError::Changed),
                        };
                    }
                    rehome(&mut expected, home);
                }
                if holders(&now) != expected {
                    return Err(SpaceError::Changed);
                }
                for held in &before {
                    check_holder(connection, held.space)?;
                }
                if kind == ItemKind::Agent && away {
                    self.set_home(kind, &item, home, actor)?;
                }
                change_item(connection, kind, &item, home, actor, Cause::Edit, |rows| {
                    *rows = holders(&before);
                })?;
            }
            Change::Sessions {
                sessions,
                before: Some(before),
                after,
            } => {
                let mut still = Vec::new();
                for session in sessions {
                    if returning.get(&session) == Some(&before)
                        && session_space(connection, session)? == Some(after)
                    {
                        still.push(session);
                    }
                }
                self.move_sessions(&still, before, actor)?;
            }
            Change::Folder {
                folder,
                project,
                before,
                after,
            } => self.decide_folder(folder, project, after, before, actor)?,
            Change::Space { .. }
            | Change::Sessions { .. }
            | Change::AgentLimits { .. }
            | Change::Hub { .. } => {
                return Err(SpaceError::NoUndo);
            }
        }
        Ok(())
    }

    /// What `spaces` spent together on the UTC days in `days`, on every
    /// machine that reported.
    pub fn spend(
        &self,
        spaces: &BTreeSet<SpaceId>,
        days: Range<u64>,
    ) -> Result<SpaceSpend, SpaceError> {
        let (micros, tokens) = self
            .connection
            .prepare_cached(
                "SELECT coalesce(sum(micros), 0), coalesce(sum(tokens), 0) FROM space_spend
                 WHERE space IN (SELECT value FROM json_each(?1)) AND day >= ?2 AND day < ?3",
            )?
            .query_row(
                params![
                    encode(spaces)?,
                    to_i64(days.start, DAY_FIELD)?,
                    to_i64(days.end, DAY_FIELD)?
                ],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
        fault::reached(Fault::SpendRead)
            .map_err(StorageError::from)
            .map_err(SessionError::from)?;
        Ok(SpaceSpend {
            micros: from_i64(micros, MICROS_FIELD)?,
            tokens: from_i64(tokens, TOKENS_FIELD)?,
        })
    }

    /// Adds what this machine spent in `space` just now.
    pub fn charge(&self, space: SpaceId, spend: SpaceSpend) -> Result<(), SpaceError> {
        self.connection
            .prepare_cached(
                "INSERT INTO space_spend (space, node, day, micros, tokens)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(space, node, day) DO UPDATE SET
                     micros = micros + excluded.micros, tokens = tokens + excluded.tokens",
            )?
            .execute(params![
                space.to_string(),
                THIS_NODE,
                to_i64(day_of(now_millis()), DAY_FIELD)?,
                to_i64(spend.micros, MICROS_FIELD)?,
                to_i64(spend.tokens, TOKENS_FIELD)?,
            ])?;
        Ok(())
    }

    /// The hub that decides about the spaces of this machine.
    pub fn managed_by(&self) -> Result<Option<String>, SpaceError> {
        Ok(managed_by(self.connection)?)
    }

    /// Refuses an edit of the tree, or of a thing of `kind`, that is up to the
    /// hub that manages this machine.
    pub fn check_edit(&self, kind: Option<ItemKind>) -> Result<(), SpaceError> {
        if kind.is_none_or(ItemKind::travels) && self.managed_by()?.is_some() {
            return Err(SpaceError::Managed);
        }
        Ok(())
    }

    /// The tree for the machine `node`. It names each thing whose home or
    /// shares ever changed here, so that what went back to General or is no
    /// longer shared arrives too, and each project with the spaces it was moved
    /// out of on its way.
    pub fn tree_for(&self, node: &str) -> Result<HubTree, SpaceError> {
        let connection = Scope::open(self.connection, TransactionBehavior::Deferred)?;
        let HubTree {
            mut tree,
            gone,
            mut moved,
        } = self.tree_and_gone()?;
        let mut ways = ways(&connection)?;
        let mut statement = connection.prepare_cached(SELECT_NAMED)?;
        let mut named = statement.query(params![node])?;
        let mut items = BTreeMap::new();
        while let Some(row) = named.next()? {
            let kind = parse_column(row, 0, ITEM_KIND_FIELD)?;
            let item: String = row.get(1)?;
            let became: String = row.get(2)?;
            let home = tree.home(kind, &became);
            let mut holders = tree.accesses(kind, &became).cloned().unwrap_or_default();
            holders.insert(home, Access::Home);
            if kind == ItemKind::Project
                && let Some((last, left)) = ways.remove(&item)
                && last == home
                && !left.is_empty()
            {
                moved.insert(project_of(&item)?, left);
            }
            items.insert((kind, item), holders);
        }
        tree.items = items;
        Ok(HubTree { tree, gone, moved })
    }

    /// The space that has what `space` held: itself, or the one that took over
    /// when it was deleted.
    pub fn resolve(&self, space: SpaceId) -> Result<Option<SpaceId>, SpaceError> {
        let connection = Scope::open(self.connection, TransactionBehavior::Deferred)?;
        Ok(resolve(&connection, space)?)
    }

    /// This machine's own tree, unless `hub` may not put the one it `sent` in
    /// its place.
    pub fn replaceable(
        &self,
        hub: &str,
        HubTree {
            tree: sent, gone, ..
        }: &HubTree,
    ) -> Result<SpaceTree, SpaceError> {
        let connection = Scope::open(self.connection, TransactionBehavior::Deferred)?;
        let own = tree(&connection)?;
        let unknown = |space: &Space| sent.get(space.id).is_none() && !gone.contains_key(&space.id);
        let in_use = own.is_used() || own.spaces().any(|space| space.default_mode.is_some());
        // A space the hub knows came from it, maybe under another key.
        let managed_before =
            own.is_divided() || hubs(&connection)?.iter().any(|(known, _)| known == hub);
        if own.spaces().any(unknown) || in_use && !managed_before {
            return Err(SpaceError::OwnSpaces);
        }
        for space in sent.spaces() {
            sent.check(space)?;
        }
        Ok(own)
    }

    /// Puts the tree `hub` sent in place of this machine's own, and returns
    /// each project that takes what worked on it here along, as [`take_items`]
    /// decides. A tree that is refused changes nothing, and neither does the
    /// same one again. Once `hub` begins to manage this machine, no earlier
    /// answer for a project counts: another hub may have given it, or this one
    /// while its spaces were refused, and the user may have moved the project
    /// here since.
    pub fn install(&self, hub: &str, hub_tree: &HubTree) -> Result<Vec<ProjectId>, SpaceError> {
        let HubTree {
            tree: sent, gone, ..
        } = hub_tree;
        self.write(|connection| {
            let own = self.replaceable(hub, hub_tree)?;
            fault::reached(Fault::SpacesRead)
                .map_err(StorageError::from)
                .map_err(SessionError::from)?;
            if managed_by(connection)?.as_deref() != Some(hub) {
                connection.execute(DROP_ANSWERS, [])?;
                let change = Change::Hub {
                    hub: hub.to_owned(),
                    managing: true,
                };
                record(connection, ALL_SPACES, HUB_ACTOR, &change)?;
            }

            let unversioned = |space: &Space| Space {
                revision: 0,
                ..space.clone()
            };
            let changed: Vec<(Option<&Space>, &Space)> = sent
                .outline()
                .into_iter()
                .map(|(_, after)| (own.get(after.id), after))
                .filter(|(before, after)| before.map(unversioned) != Some(unversioned(after)))
                .collect();
            let removed: Vec<(&Space, SpaceId)> = own
                .outline()
                .into_iter()
                .rev()
                .filter_map(|(_, space)| Some((space, *gone.get(&space.id)?)))
                .collect();
            // Any name may go from one space to another.
            let mut unname =
                connection.prepare_cached("UPDATE spaces SET name = id WHERE id = ?1")?;
            let renamed = changed.iter().filter_map(|(before, _)| *before);
            for space in removed.iter().map(|(space, _)| *space).chain(renamed) {
                unname.execute(params![space.id.to_string()])?;
            }
            for (before, after) in changed {
                put(connection, before.cloned(), after.clone(), HUB_ACTOR)?;
            }
            // First, because a removal records a move to the heir of the space.
            let along = take_items(connection, hub, hub_tree, &own)?;
            for (space, into) in removed {
                self.remove(space.clone(), into, HUB_ACTOR, NameClash::Number)?;
            }
            Ok(along)
        })
    }

    /// Ends what a hub other than `managing` decided here. Its spaces stay as
    /// this machine's own, all but General paused, and what it said others
    /// spent no longer counts.
    pub fn release(&self, managing: Option<&str>) -> Result<(), SpaceError> {
        let managed_by = self.managed_by()?;
        let Some(hub) = managed_by.filter(|hub| Some(hub.as_str()) != managing) else {
            return Ok(());
        };
        self.write(|connection| {
            for space in tree(connection)?.spaces.into_values() {
                let below_fixed = [ALL_SPACES, GENERAL].map(Some).contains(&space.parent);
                if below_fixed && space.id != GENERAL && !space.paused {
                    let mut paused = space.clone();
                    paused.paused = true;
                    put(connection, Some(space), paused, HUB_ACTOR)?;
                }
            }
            connection.execute("DELETE FROM space_spend WHERE node = ?1", params![hub])?;
            let change = Change::Hub {
                hub,
                managing: false,
            };
            record(connection, ALL_SPACES, HUB_ACTOR, &change)?;
            Ok(())
        })
    }

    /// Gives each thing of `kind` a machine reports the home it has there,
    /// unless its home or shares ever changed here or it is a computer of this
    /// machine. The caller leaves out projects the machine did not issue,
    /// because they had a home here before.
    pub fn take_homes(
        &self,
        kind: ItemKind,
        homes: &BTreeMap<String, SpaceId>,
        actor: &str,
    ) -> Result<(), SpaceError> {
        if homes.is_empty() {
            return Ok(());
        }
        self.write(|connection| {
            let decided: BTreeSet<String> = connection
                .prepare_cached(
                    "SELECT change ->> '$.item' FROM space_revisions
                     WHERE change ->> '$.on' = 'item' AND change ->> '$.kind' = ?1
                     UNION SELECT computer_id FROM computers WHERE ?1 = 'computer'",
                )?
                .query_map(params![kind.as_str()], |row| row.get(0))?
                .collect::<Result<_, _>>()?;
            let mut undecided = homes
                .iter()
                .filter(|(item, _)| !decided.contains(*item))
                .peekable();
            if undecided.peek().is_none() {
                return Ok(());
            }
            let holders = resolve_all(connection, &tree(connection)?)?;
            for (item, space) in undecided {
                if let Some(space) = holders.get(space) {
                    place(connection, kind, item, *space, actor)?;
                }
            }
            Ok(())
        })
    }

    /// Gives `copy`, which a transfer made of `source`, the home that `source`
    /// has here now, and its shares too when it `moved`. This happens once, and
    /// not after somebody moved or shared the copy, so that a late call undoes
    /// no change. A source that nobody placed here tells nothing, and the copy
    /// stays where its own machine put it.
    pub fn hand_on(
        &self,
        kind: ItemKind,
        source: &str,
        copy: &str,
        moved: bool,
    ) -> Result<(), SpaceError> {
        self.write(|connection| {
            let mut changed = connection.prepare_cached(
                "SELECT 1 FROM space_revisions
                 WHERE change ->> '$.on' = 'item' AND change ->> '$.kind' = ?1
                     AND change ->> '$.item' = ?2
                     AND (actor = coalesce(?3, actor)
                          OR json_array_length(change, '$.before') > 0)",
            )?;
            let placed = changed.exists(params![kind.as_str(), source, None::<&str>])?;
            let decided = changed.exists(params![kind.as_str(), copy, TRANSFER_ACTOR])?;
            if !placed || decided {
                return Ok(());
            }
            let mut rows = item_rows(connection, kind, source)?;
            rows.retain(|held| moved || held.access == Access::Home);
            for held in &mut rows {
                copy.clone_into(&mut held.item);
            }
            let home = home_in(&rows);
            let before = Vec::new();
            Ok(replace_item(
                connection,
                kind,
                copy,
                home,
                TRANSFER_ACTOR,
                before,
                rows,
            )?)
        })
    }

    /// What was spent since the UTC day `from_day`, without what `peer` said
    /// itself, for [`Self::take_spend`] there.
    pub fn spent_for(&self, peer: &str, from_day: u64) -> Result<Vec<DaySpend>, SpaceError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT space, day, sum(micros), sum(tokens) FROM space_spend
             WHERE node != ?1 AND day >= ?2 GROUP BY space, day",
        )?;
        let mut rows = statement.query(params![peer, to_i64(from_day, DAY_FIELD)?])?;
        let mut days = Vec::new();
        while let Some(row) = rows.next()? {
            days.push(DaySpend {
                space: space_id(row, 0)?,
                day: from_i64(row.get(1)?, DAY_FIELD)?,
                micros: from_i64(row.get(2)?, MICROS_FIELD)?,
                tokens: from_i64(row.get(3)?, TOKENS_FIELD)?,
            });
        }
        Ok(days)
    }

    /// Counts what `peer` says was spent. A total only grows, so a report that
    /// comes twice or late changes nothing.
    pub fn take_spend(&self, peer: &str, days: &[DaySpend]) -> Result<(), SpaceError> {
        self.write(|connection| {
            let mut raise = connection.prepare_cached(
                "INSERT INTO space_spend (space, node, day, micros, tokens)
                 SELECT id, ?2, ?3, ?4, ?5 FROM spaces WHERE id = ?1
                 ON CONFLICT(space, node, day) DO UPDATE SET
                     micros = max(micros, excluded.micros), tokens = max(tokens, excluded.tokens)
                 WHERE excluded.micros > micros OR excluded.tokens > tokens",
            )?;
            for spent in days {
                raise.execute(params![
                    spent.space.to_string(),
                    peer,
                    to_i64(spent.day, DAY_FIELD)?,
                    to_i64(spent.micros, MICROS_FIELD)?,
                    to_i64(spent.tokens, TOKENS_FIELD)?,
                ])?;
            }
            Ok(())
        })
    }

    /// Runs `work` in one transaction, the open one when there is one, as in
    /// [`ProjectRegistry::atomically`](crate::project_registry::ProjectRegistry::atomically).
    fn write<T>(
        &self,
        work: impl FnOnce(&Connection) -> Result<T, SpaceError>,
    ) -> Result<T, SpaceError> {
        self.atomically(|spaces| work(spaces.connection))
    }
}

/// What becomes of a thing whose name is used where it moves to.
#[derive(Clone, Copy, PartialEq)]
enum NameClash {
    /// It stays, and so does all that moves along with it.
    Refuse,
    /// It gets a number there.
    Number,
}

/// Moves the persistent `agent` to `into` with its name, or neither.
fn move_agent(
    connection: &Connection,
    agent: &str,
    into: SpaceId,
    actor: &str,
    clash: NameClash,
) -> Result<(), SpaceError> {
    move_alias(connection, agent, into, clash)?;
    settle(connection, ItemKind::Agent, agent, into, actor, Cause::Edit)
}

/// Moves the name of `agent` to `into`. When the name is used there, that of
/// a session or of a retired agent steps aside. Between two persistent agents
/// `clash` decides.
fn move_alias(
    connection: &Connection,
    agent: &str,
    into: SpaceId,
    clash: NameClash,
) -> Result<(), SpaceError> {
    let binding = connection
        .prepare_cached(
            "SELECT alias, persistent FROM agent_aliases JOIN agents USING(agent_id)
             WHERE agent_id = ?1 AND retired_ms IS NULL",
        )?
        .query_row([agent], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?))
        })
        .optional()?;
    let Some((key, persistent)) = binding else {
        return Ok(());
    };
    let (from, alias) = split_scoped(&key);
    if from == into {
        return Ok(());
    }
    let target = scoped(into, alias);
    let persistent_there: Option<bool> = connection
        .prepare_cached(
            "SELECT max(persistent AND retired_ms IS NULL) FROM agent_aliases
             JOIN agents USING(agent_id) WHERE alias = ?1",
        )?
        .query_row([&target], |row| row.get(0))?;
    let mut used = connection.prepare_cached("SELECT 1 FROM agent_aliases WHERE alias = ?1")?;
    let mut aside = || {
        free_name(into, alias, MAX_PEER_NAME_BODY, |key| {
            Ok(used.exists([key])?)
        })
    };
    let name = match persistent_there {
        None => target,
        Some(false) if persistent => {
            // Every generation goes along, so none meets the one that moves in.
            connection.execute(
                "UPDATE agent_aliases SET alias = ?2 WHERE alias = ?1",
                params![target, aside()?],
            )?;
            target
        }
        Some(true) if persistent && clash == NameClash::Refuse => {
            let tree = tree(connection)?;
            let [first, second] =
                [from, into].map(|space| format!("{}{PATH_SEPARATOR}{alias}", tree.path(space)));
            return Err(SpaceError::AliasConflict {
                alias: alias.into(),
                first,
                second,
            });
        }
        Some(_) => aside()?,
    };
    connection.execute(
        "UPDATE agent_aliases SET alias = ?2 WHERE agent_id = ?1 AND retired_ms IS NULL",
        params![agent, name],
    )?;
    Ok(())
}

/// The first key of `name-2`, `name-3` and so on in `space` that is not
/// `used`, its name cut to `max_bytes`.
fn free_name(
    space: SpaceId,
    name: &str,
    max_bytes: usize,
    mut used: impl FnMut(&str) -> Result<bool, SpaceError>,
) -> Result<String, SpaceError> {
    let mut number = 2;
    loop {
        let key = scoped(space, &with_number(name, number, max_bytes));
        if !used(&key)? {
            return Ok(key);
        }
        number += 1;
    }
}

fn with_number(name: &str, number: u32, max_bytes: usize) -> String {
    let suffix = format!("-{number}");
    let end = name.floor_char_boundary(max_bytes - suffix.len());
    let name = name[..end].trim_end_matches(['-', '.']);
    format!("{name}{suffix}")
}

/// Whether `numbered` is what the messaging name `name` becomes in a space
/// where another has it.
pub fn is_numbered_name(numbered: &str, name: &str) -> bool {
    numbered
        .rsplit_once('-')
        .and_then(|(_, number)| number.parse().ok())
        .is_some_and(|number| with_number(name, number, MAX_PEER_NAME_BODY) == numbered)
}

fn named_keys(
    connection: &Connection,
    kind: Option<ItemKind>,
    tables: &[(&str, &str)],
    from: SpaceId,
) -> Result<BTreeSet<String>, SpaceError> {
    let mut keys = BTreeSet::new();
    for (table, field) in tables {
        let sql = format!("SELECT DISTINCT {field} FROM {table} WHERE {field} GLOB ?1");
        let mut statement = connection.prepare(&sql)?;
        for key in statement.query_map([scoped(from, "*")], |row| row.get::<_, String>(0))? {
            keys.insert(key?);
        }
    }
    if let Some(kind) = kind {
        keys.extend(
            tree(connection)?
                .items
                .into_keys()
                .filter_map(|(k, key)| (k == kind && split_scoped(&key).0 == from).then_some(key)),
        );
    }
    Ok(keys)
}

/// Whether something other than `key` has the name `target` already.
fn is_taken(
    connection: &Connection,
    kind: Option<ItemKind>,
    tables: &[(&str, &str)],
    key: &str,
    target: &str,
) -> Result<bool, SpaceError> {
    if let Some(kind) = kind {
        let tree = tree(connection)?;
        let (space, name) = split_scoped(target);
        if tree.accesses(kind, target).is_some()
            || (kind == ItemKind::Topic
                && ![key, target].contains(&tree.topic(space, name).as_str()))
        {
            return Ok(true);
        }
    }
    for (table, field) in tables {
        let sql = format!("SELECT 1 FROM {table} WHERE {field} = ?1");
        if connection.prepare_cached(&sql)?.exists([target])? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Moves what is named `key` to `into`, where `clash` decides about a name
/// that is used already.
fn move_named(
    connection: &Connection,
    kind: Option<ItemKind>,
    tables: &[(&str, &str)],
    key: &str,
    into: SpaceId,
    actor: &str,
    clash: NameClash,
) -> Result<(), SpaceError> {
    let (from, name) = split_scoped(key);
    if from == into {
        return Ok(());
    }
    let taken = |target: &str| is_taken(connection, kind, tables, key, target);
    let mut target = scoped(into, name);
    if taken(&target)? {
        if clash == NameClash::Refuse {
            return Err(SpaceError::Taken(name.into()));
        }
        let max_bytes = match kind {
            Some(ItemKind::Topic) => MAX_TOPIC_BYTES,
            _ => MAX_PEER_NAME_BODY,
        };
        target = free_name(into, name, max_bytes, taken)?;
    }
    for (table, field) in tables {
        let sql = format!("UPDATE {table} SET {field} = ?2 WHERE {field} = ?1");
        connection.execute(&sql, params![key, target])?;
    }
    if let Some(kind) = kind {
        change_item(connection, kind, key, from, actor, Cause::Edit, |rows| {
            rows.remove(&into);
        })?;
        rename(connection, kind, key, &target, actor)?;
    }
    Ok(())
}

fn revision(connection: &Connection) -> Result<u64, SessionError> {
    let revision = connection
        .prepare_cached("SELECT coalesce(max(revision), 0) FROM space_revisions")?
        .query_row([], |row| row.get(0))?;
    from_i64(revision, REVISION_FIELD)
}

pub(crate) fn tree(connection: &Connection) -> Result<SpaceTree, SessionError> {
    let mut spaces = Vec::new();
    let mut statement = connection.prepare_cached(SELECT_SPACES)?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        spaces.push(space_from_row(row)?);
    }
    let mut statement = connection.prepare_cached(SELECT_ITEMS)?;
    let items = items_from(statement.query([])?)?;
    Ok(TreeRecord {
        revision: revision(connection)?,
        spaces,
        items,
    }
    .into())
}

fn put(
    connection: &Connection,
    before: Option<Space>,
    mut after: Space,
    actor: &str,
) -> Result<Space, SessionError> {
    after.revision = revision(connection)? + 1;
    let mode = after.default_mode.as_ref().map(encode).transpose()?;
    connection.prepare_cached(UPSERT_SPACE)?.execute(params![
        after.id.to_string(),
        after.parent.map(|parent| parent.to_string()),
        after.name,
        encode(&after.limits)?,
        mode,
        after.paused,
        to_i64(after.created_ms, CREATED_FIELD)?,
        to_i64(after.revision, REVISION_FIELD)?,
    ])?;
    record(
        connection,
        after.id,
        actor,
        &Change::Space {
            before: before.map(Box::new),
            after: Some(Box::new(after.clone())),
            into: None,
        },
    )?;
    Ok(after)
}

/// Writes down `change` as an edit of its own, which [`Spaces::atomically`]
/// joins with the others made together with it.
fn record(
    connection: &Connection,
    space: SpaceId,
    actor: &str,
    change: &Change,
) -> Result<(), SessionError> {
    connection
        .prepare_cached(
            "INSERT INTO space_revisions (batch, space, at_ms, actor, change)
             SELECT coalesce(max(revision), 0) + 1, ?1, ?2, ?3, ?4 FROM space_revisions",
        )?
        .execute(params![
            space.to_string(),
            to_i64(now_millis(), CREATED_FIELD)?,
            actor,
            encode(change)?,
        ])?;
    Ok(())
}

/// Makes every revision from `first` on one edit of the history.
fn join_from(connection: &Connection, first: u64) -> Result<(), SessionError> {
    connection
        .prepare_cached("UPDATE space_revisions SET batch = ?1 WHERE revision > ?1")?
        .execute([to_i64(first, REVISION_FIELD)?])?;
    Ok(())
}

/// `batch` as the database counts. One too large becomes a number no edit has.
fn batch_number(batch: u64) -> i64 {
    i64::try_from(batch).unwrap_or(i64::MAX)
}

fn revisions_from(mut rows: rusqlite::Rows<'_>) -> Result<Vec<Revision>, SessionError> {
    let mut revisions = Vec::new();
    while let Some(row) = rows.next()? {
        revisions.push(Revision {
            revision: from_i64(row.get(0)?, REVISION_FIELD)?,
            batch: from_i64(row.get(1)?, REVISION_FIELD)?,
            space: space_id(row, 2)?,
            at_ms: from_i64(row.get(3)?, CREATED_FIELD)?,
            actor: row.get(4)?,
            change: json(row, 5, CHANGE_FIELD)?,
        });
    }
    Ok(revisions)
}

/// The fields of `space` but for its revision, which every edit changes.
fn fields(space: &Space) -> Result<Json, SessionError> {
    let unversioned = Space {
        revision: 0,
        ..space.clone()
    };
    Ok(serde_json::to_value(unversioned).map_err(StorageError::from)?)
}

/// `now` with each field that differs between `before` and `after` as it was
/// before. Fails when one of them changed again since.
fn reverted(before: &Json, after: &Json, now: &Json) -> Result<Json, SpaceError> {
    let mut back = now.as_object().cloned().unwrap_or_default();
    let named = [before, after].into_iter().filter_map(Json::as_object);
    for field in named.flat_map(Map::keys) {
        let (was, became, is) = (&before[field], &after[field], &now[field]);
        if was == became || is == was {
            continue;
        }
        let value = if UNDONE_BY_PART.contains(&field.as_str()) {
            reverted(was, became, is)?
        } else if is == became {
            was.clone()
        } else {
            return Err(SpaceError::Changed);
        };
        if value.is_null() {
            back.remove(field);
        } else {
            back.insert(field.clone(), value);
        }
    }
    Ok(Json::Object(back))
}

/// Applies `change` to the limits of every space, subagent and persistent
/// agent, and returns how many of them it changed. The spaces of a hub keep
/// theirs, which come with the names the hub uses.
pub(crate) fn rewrite_limits(
    connection: &Connection,
    actor: &str,
    change: impl Fn(&mut Limits) -> bool,
) -> Result<usize, SessionError> {
    let mut changed = 0;
    let own = match managed_by(connection)? {
        Some(_) => BTreeMap::new(),
        None => tree(connection)?.spaces,
    };
    for space in own.into_values() {
        let mut after = space.clone();
        if change(&mut after.limits) {
            put(connection, Some(space), after, actor)?;
            changed += 1;
        }
    }
    for (field, select, update) in LIMITS_ELSEWHERE {
        let held: Vec<(Value, Value, String)> = connection
            .prepare(select)?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<Result<_, _>>()?;
        let mut update = connection.prepare(update)?;
        for (owner, part, limits) in held {
            let mut limits =
                serde_json::from_str(&limits).map_err(|error| corrupt(field, error))?;
            if change(&mut limits) {
                update.execute(params![owner, part, encode(&limits)?])?;
                changed += 1;
            }
        }
    }
    for (conversation, mut limits) in limited_conversations(connection)? {
        if change(&mut limits) {
            let space = session_space(connection, conversation.session)?.unwrap_or(ALL_SPACES);
            limit_agent(connection, &conversation.agent, &limits, space, actor)?;
            changed += 1;
        }
    }
    Ok(changed)
}

/// The conversations of persistent agents on this machine that are held to
/// limits.
fn limited_conversations(
    connection: &Connection,
) -> Result<Vec<(ConversationBinding, Limits)>, SessionError> {
    let mut statement = connection.prepare_cached(
        "SELECT agent_id, session_id, generation, bound_ms, limits FROM agent_sessions
         WHERE limits IS NOT NULL",
    )?;
    let mut rows = statement.query([])?;
    let mut limited = Vec::new();
    while let Some(row) = rows.next()? {
        limited.push((conversation_row(row)?, json(row, 4, SESSION_LIMITS_FIELD)?));
    }
    Ok(limited)
}

/// Holds the conversation of `agent`, if this machine has it, to `limits` from
/// now on. The change is recorded under `space`, so the conversation learns of
/// it while it runs.
pub(crate) fn limit_agent(
    connection: &Connection,
    agent: &AgentId,
    limits: &Limits,
    space: SpaceId,
    actor: &str,
) -> Result<(), SessionError> {
    let limits = (!limits.is_empty()).then(|| encode(limits)).transpose()?;
    let changed = connection
        .prepare_cached(
            "UPDATE agent_sessions SET limits = ?2 WHERE agent_id = ?1 AND limits IS NOT ?2
             RETURNING coalesce(name, agent_id)",
        )?
        .query_row(params![agent.to_string(), limits], |row| row.get(0))
        .optional()?;
    match changed {
        Some(agent) => record(connection, space, actor, &Change::AgentLimits { agent }),
        None => Ok(()),
    }
}

/// Checks that things may live in `space`.
pub(crate) fn check_holder(connection: &Connection, space: SpaceId) -> Result<(), SpaceError> {
    if space == ALL_SPACES {
        return Err(SpaceError::Baseline);
    }
    connection
        .prepare_cached(SELECT_SPACE)?
        .exists(params![space.to_string()])?
        .then_some(())
        .ok_or(SpaceError::NotFound(space))
}

fn item_rows(
    connection: &Connection,
    kind: ItemKind,
    item: &str,
) -> Result<Vec<SpaceItem>, SessionError> {
    let mut statement = connection.prepare_cached(SELECT_ITEM)?;
    items_from(statement.query(params![kind.as_str(), item])?)
}

/// The `rows` of `item` with its home, which they leave out when it is General
/// or the space that named the item.
fn with_home(kind: ItemKind, item: &str, mut rows: Vec<SpaceItem>) -> Vec<SpaceItem> {
    if rows.iter().all(|held| held.access != Access::Home) {
        let space = match kind.is_named_per_space() {
            true => split_scoped(item).0,
            false => GENERAL,
        };
        let home = SpaceItem {
            kind,
            item: item.to_owned(),
            space,
            access: Access::Home,
        };
        rows.insert(0, home);
    }
    rows
}

fn home_in(holders: &[SpaceItem]) -> SpaceId {
    holders
        .iter()
        .find(|held| held.access == Access::Home)
        .map_or(GENERAL, |held| held.space)
}

/// The rows for `holders`, which leave out that something lives in General.
fn holders(holders: &[SpaceItem]) -> BTreeMap<SpaceId, Access> {
    holders
        .iter()
        .map(|held| (held.space, held.access))
        .filter(|held| *held != (GENERAL, Access::Home))
        .collect()
}

/// Gives the thing with these `rows` its home in `space`.
fn rehome(rows: &mut BTreeMap<SpaceId, Access>, space: SpaceId) {
    rows.retain(|holder, access| *holder != space && *access != Access::Home);
    if space != GENERAL {
        rows.insert(space, Access::Home);
    }
}

/// Whether `agent` ever held the conversation it is bound to, or this machine
/// stores it. A hub binds one before it asks a machine, which may refuse it.
fn has_conversation(connection: &Connection, agent: &str) -> Result<bool, SessionError> {
    let mut bound = connection.prepare_cached(
        "SELECT agent_id, session_id, generation, bound_ms, holder_session IS session_id
         FROM agent_conversations JOIN agents USING(agent_id) WHERE agent_id = ?1",
    )?;
    let mut rows = bound.query([agent])?;
    let Some(row) = rows.next()? else {
        return Ok(false);
    };
    let held: bool = row.get(4)?;
    let session = conversation_row(row)?.session;
    Ok(held
        || connection
            .prepare_cached("SELECT 1 FROM sessions WHERE id = ?1")?
            .exists([session.as_bytes().as_slice()])?)
}

/// Why somebody holds a thing from now on who did not before.
#[derive(Clone, Copy, PartialEq)]
enum Cause {
    /// Somebody moved it, or changed whom it is shared with.
    Edit,
    /// It was made there, or is only now known to be there.
    Placement,
}

/// Rewrites whom `item` belongs to and is shared with, recording the change
/// and its `cause` under `space` when there is one.
fn change_item(
    connection: &Connection,
    kind: ItemKind,
    item: &str,
    space: SpaceId,
    actor: &str,
    cause: Cause,
    edit: impl FnOnce(&mut BTreeMap<SpaceId, Access>),
) -> Result<(), SessionError> {
    let before = item_rows(connection, kind, item)?;
    let mut rows = before.iter().map(|row| (row.space, row.access)).collect();
    edit(&mut rows);
    let after: Vec<SpaceItem> = rows
        .into_iter()
        .map(|(space, access)| SpaceItem {
            kind,
            item: item.to_owned(),
            space,
            access,
        })
        .collect();
    if before == after {
        return Ok(());
    }
    let before = match cause {
        Cause::Edit => with_home(kind, item, before),
        Cause::Placement => Vec::new(),
    };
    replace_item(connection, kind, item, space, actor, before, after)
}

/// Gives `item` the rows `after`, and records that with what it had `before`,
/// also when it is the same.
fn replace_item(
    connection: &Connection,
    kind: ItemKind,
    item: &str,
    space: SpaceId,
    actor: &str,
    before: Vec<SpaceItem>,
    after: Vec<SpaceItem>,
) -> Result<(), SessionError> {
    connection.execute(DELETE_ITEM, params![kind.as_str(), item])?;
    let mut insert = connection.prepare_cached(
        "INSERT INTO space_items (kind, item, space, access) VALUES (?1, ?2, ?3, ?4)",
    )?;
    for row in &after {
        insert.execute(params![
            kind.as_str(),
            item,
            row.space.to_string(),
            row.access.as_str()
        ])?;
    }
    record(
        connection,
        space,
        actor,
        &Change::Item {
            kind,
            item: item.to_owned(),
            before,
            after: with_home(kind, item, after),
            became: None,
        },
    )
}

/// Gives `item` its home in `space`, in the transaction that makes it. What
/// belongs to General has no row of its own.
pub(crate) fn place(
    connection: &Connection,
    kind: ItemKind,
    item: &str,
    space: SpaceId,
    actor: &str,
) -> Result<(), SpaceError> {
    settle(connection, kind, item, space, actor, Cause::Placement)
}

fn settle(
    connection: &Connection,
    kind: ItemKind,
    item: &str,
    space: SpaceId,
    actor: &str,
    cause: Cause,
) -> Result<(), SpaceError> {
    if kind.is_named_per_space() {
        return Err(SpaceError::Named(kind));
    }
    check_holder(connection, space)?;
    change_item(connection, kind, item, space, actor, cause, |rows| {
        rehome(rows, space);
    })?;
    Ok(())
}

/// Records again whom `item` belongs to and is shared with, so that the tree
/// for a machine names it.
pub(crate) fn affirm(
    connection: &Connection,
    kind: ItemKind,
    item: &str,
    actor: &str,
) -> Result<(), SessionError> {
    let rows = item_rows(connection, kind, item)?;
    let home = home_in(&rows);
    replace_item(connection, kind, item, home, actor, Vec::new(), rows)
}

/// Forgets `item`, which `actor` removed.
pub(crate) fn forget(
    connection: &Connection,
    kind: ItemKind,
    item: &str,
    actor: &str,
) -> Result<(), SessionError> {
    forget_merged(connection, kind, item, None, actor)
}

/// Forgets `item` like [`forget`], and records what it `became`.
pub(crate) fn forget_merged(
    connection: &Connection,
    kind: ItemKind,
    item: &str,
    became: Option<&str>,
    actor: &str,
) -> Result<(), SessionError> {
    if item_rows(connection, kind, item)?.is_empty() {
        return Ok(());
    }
    retire(connection, kind, item, became, actor)
}

/// Forgets `item` like [`forget_merged`], and records where it was also when
/// that is General, for [`last_home`] and [`ways`].
pub(crate) fn retire(
    connection: &Connection,
    kind: ItemKind,
    item: &str,
    became: Option<&str>,
    actor: &str,
) -> Result<(), SessionError> {
    let before = with_home(kind, item, item_rows(connection, kind, item)?);
    connection.execute(DELETE_ITEM, params![kind.as_str(), item])?;
    let home = home_in(&before);
    let change = Change::Item {
        kind,
        item: item.to_owned(),
        before,
        after: Vec::new(),
        became: became.map(str::to_owned),
    };
    record(connection, home, actor, &change)
}

/// Hands the home and the shares of `from`, which became `into`, to `into`,
/// unless that has a home of its own.
pub(crate) fn rename(
    connection: &Connection,
    kind: ItemKind,
    from: &str,
    into: &str,
    actor: &str,
) -> Result<(), SpaceError> {
    let tree = tree(connection)?;
    if let Some(rows) = tree.accesses(kind, from)
        && tree.accesses(kind, into).is_none()
    {
        let rows = rows.clone();
        let home = tree.home(kind, from);
        let cause = Cause::Placement;
        change_item(connection, kind, into, home, actor, cause, |into| {
            *into = rows;
        })?;
    }
    Ok(forget_merged(connection, kind, from, Some(into), actor)?)
}

/// The space `item` belongs to.
pub(crate) fn home(
    connection: &Connection,
    kind: ItemKind,
    item: &str,
) -> Result<SpaceId, SessionError> {
    Ok(tree(connection)?.home(kind, item))
}

/// The space `item` was in when its home or shares changed last, or it was
/// removed, or the one that took over from that. `None` if none of that ever
/// happened.
pub(crate) fn last_home(
    connection: &Connection,
    kind: ItemKind,
    item: &str,
) -> Result<Option<SpaceId>, SessionError> {
    let mut statement = connection.prepare_cached(
        "SELECT change FROM space_revisions
         WHERE change ->> '$.on' = 'item' AND change ->> '$.kind' = ?1
             AND change ->> '$.item' = ?2
         ORDER BY revision DESC LIMIT 1",
    )?;
    let mut rows = statement.query(params![kind.as_str(), item])?;
    let Some(Change::Item { before, after, .. }) = rows
        .next()?
        .map(|row| json(row, 0, CHANGE_FIELD))
        .transpose()?
    else {
        return Ok(None);
    };
    let newest = if after.is_empty() { before } else { after };
    resolve(connection, home_in(&newest))
}

pub(crate) fn session_space(
    connection: &Connection,
    session: SessionId,
) -> Result<Option<SpaceId>, SessionError> {
    let space: Option<Option<String>> = connection
        .prepare_cached("SELECT space_id FROM sessions WHERE id = ?1")?
        .query_row(params![session.as_bytes().as_slice()], |row| row.get(0))
        .optional()?;
    space.flatten().map(|space| parse_space(&space)).transpose()
}

/// As [`Spaces::resolve`] answers it. General is never deleted, so it costs no
/// read.
pub(crate) fn resolve(
    connection: &Connection,
    space: SpaceId,
) -> Result<Option<SpaceId>, SessionError> {
    if space == GENERAL {
        return Ok(Some(space));
    }
    let tree = tree(connection)?;
    if tree.get(space).is_some() {
        return Ok(Some(space));
    }
    Ok(gone(connection, &tree)?.remove(&space))
}

/// Each hub that began or stopped managing this machine and which of the two,
/// the newest first.
fn hubs(connection: &Connection) -> Result<Vec<(String, bool)>, SessionError> {
    Ok(connection
        .prepare_cached(
            "SELECT change ->> '$.hub', change ->> '$.managing' FROM space_revisions
             WHERE change ->> '$.on' = 'hub' ORDER BY revision DESC",
        )?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<_, _>>()?)
}

pub(crate) fn managed_by(connection: &Connection) -> Result<Option<String>, SessionError> {
    let newest = hubs(connection)?.into_iter().next();
    Ok(newest.and_then(|(hub, managing)| managing.then_some(hub)))
}

/// Each space that `tree` no longer has, with the one that has what it held:
/// the first that still exists of those that took it over one after another.
fn gone(
    connection: &Connection,
    tree: &SpaceTree,
) -> Result<BTreeMap<SpaceId, SpaceId>, SessionError> {
    let mut statement = connection.prepare_cached(
        "SELECT space, change ->> '$.into' FROM space_revisions
         WHERE change ->> '$.into' IS NOT NULL ORDER BY revision",
    )?;
    let mut rows = statement.query([])?;
    let mut heirs = BTreeMap::new();
    while let Some(row) = rows.next()? {
        heirs.insert(space_id(row, 0)?, space_id(row, 1)?);
    }
    let exists = |space: &SpaceId| tree.get(*space).is_some();
    let gone = heirs.iter().filter(|(space, _)| !exists(space));
    Ok(gone
        .filter_map(|(space, heir)| {
            let last = successors(Some(heir), |heir| heirs.get(heir)).find(|heir| exists(heir))?;
            Some((*space, *last))
        })
        .collect())
}

/// What [`resolve`] answers for each space there is or was.
fn resolve_all(
    connection: &Connection,
    tree: &SpaceTree,
) -> Result<BTreeMap<SpaceId, SpaceId>, SessionError> {
    let mut holders = gone(connection, tree)?;
    holders.extend(tree.spaces().map(|space| (space.id, space.id)));
    Ok(holders)
}

/// Gives each thing `sent` names the home and the shares it has on `hub`, in
/// place of those in `own`. A project that is no longer named there is shared
/// with nobody here, where nobody could end that. One that became another
/// project here is left out.
///
/// Returns the projects that take along what worked on them here: those that
/// `hub` answered for and that somebody moved there out of the space they have
/// in `own`. Any other project comes to its space alone, because it may have
/// been put there without the user, as by an agent that opened a clone with its
/// marker.
fn take_items(
    connection: &Connection,
    hub: &str,
    hub_tree: &HubTree,
    own: &SpaceTree,
) -> Result<Vec<ProjectId>, SpaceError> {
    let sent = &hub_tree.tree;
    let mut accepted = connection.prepare_cached(SELECT_ACCEPTED)?;
    let mut merged = connection.prepare_cached("SELECT 1 FROM project_aliases WHERE alias = ?1")?;
    let mut answered =
        connection.prepare_cached("SELECT 1 FROM projects WHERE id = ?1 AND synced")?;
    let mut along = Vec::new();
    for ((kind, item), holders) in &sent.items {
        for space in holders.keys() {
            check_holder(connection, *space)?;
        }
        let taken = match kind {
            ItemKind::Memory => accepted.exists(params![item, hub])?,
            ItemKind::Project => !merged.exists([item])?,
            _ => kind.travels(),
        };
        if !taken {
            continue;
        }
        let home = sent.home(*kind, item);
        let mut cause = Cause::Edit;
        if *kind == ItemKind::Project && hub_tree.resolve(own.home(*kind, item)) != Some(home) {
            let project = project_of(item)?;
            if answered.exists([item])? && hub_tree.moves(project, own) {
                along.push(project);
            } else {
                cause = Cause::Placement;
            }
        }
        change_item(connection, *kind, item, home, HUB_ACTOR, cause, |rows| {
            rows.clone_from(holders);
            if home == GENERAL {
                rows.remove(&GENERAL);
            }
        })?;
    }
    let of_projects = |key: &&(ItemKind, String)| key.0 == ItemKind::Project;
    for (kind, item) in own.items.keys().filter(of_projects) {
        if sent.accesses(*kind, item).is_none() {
            let (home, cause) = (own.home(*kind, item), Cause::Edit);
            change_item(connection, *kind, item, home, HUB_ACTOR, cause, |rows| {
                rows.retain(|_, access| *access == Access::Home);
            })?;
        }
    }
    Ok(along)
}

/// The last home of each project, with the spaces that somebody moved it out of
/// on its way there. A project that was merged into another one goes the way of
/// that from then on. When nobody's move brought it to a space, as when it was
/// made there or a hub put it there, a new way begins.
fn ways(
    connection: &Connection,
) -> Result<BTreeMap<String, (SpaceId, BTreeSet<SpaceId>)>, SessionError> {
    let mut statement = connection.prepare_cached(SELECT_PROJECT_CHANGES)?;
    let mut changes = statement.query([])?;
    let mut together = BTreeMap::<String, BTreeSet<String>>::new();
    let mut ways = BTreeMap::<String, (SpaceId, BTreeSet<SpaceId>)>::new();
    while let Some(row) = changes.next()? {
        let change: Change = json(row, 0, CHANGE_FIELD)?;
        let Change::Item {
            item,
            after,
            became,
            ..
        } = &change
        else {
            continue;
        };
        let alone = |project: &String| BTreeSet::from([project.clone()]);
        if after.is_empty() {
            let gone = together.remove(item).unwrap_or_else(|| alone(item));
            if let Some(into) = became {
                let kept = together.entry(into.clone());
                kept.or_insert_with(|| alone(into)).extend(gone);
            }
            continue;
        }
        let home = home_in(after);
        let from = change.moved().map(|(_, _, [from, _])| from);
        let along = together.entry(item.clone());
        for project in along.or_insert_with(|| alone(item)).iter() {
            let (last, left) = ways
                .entry(project.clone())
                .or_insert((GENERAL, BTreeSet::new()));
            if *last != from.unwrap_or(home) {
                left.clear();
            }
            left.extend(from);
            *last = home;
        }
    }
    Ok(ways)
}

fn project_of(item: &str) -> Result<ProjectId, SessionError> {
    item.parse().map_err(|error| corrupt(ITEM_FIELD, error))
}

fn space_from_row(row: &Row<'_>) -> Result<Space, SessionError> {
    Ok(Space {
        id: space_id(row, 0)?,
        parent: row
            .get::<_, Option<String>>(1)?
            .map(|parent| parse_space(&parent))
            .transpose()?,
        name: row.get(2)?,
        limits: json(row, 3, LIMITS_FIELD)?,
        default_mode: row
            .get::<_, Option<String>>(4)?
            .map(|mode| serde_json::from_str(&mode).map_err(|error| corrupt(MODE_FIELD, error)))
            .transpose()?,
        paused: row.get(5)?,
        created_ms: from_i64(row.get(6)?, CREATED_FIELD)?,
        revision: from_i64(row.get(7)?, REVISION_FIELD)?,
    })
}

fn items_from(mut rows: rusqlite::Rows<'_>) -> Result<Vec<SpaceItem>, SessionError> {
    let mut items = Vec::new();
    while let Some(row) = rows.next()? {
        items.push(SpaceItem {
            kind: parse_column(row, 0, ITEM_KIND_FIELD)?,
            item: row.get(1)?,
            space: space_id(row, 2)?,
            access: parse_column(row, 3, ITEM_ACCESS_FIELD)?,
        });
    }
    Ok(items)
}

fn space_id(row: &Row<'_>, index: usize) -> Result<SpaceId, SessionError> {
    parse_space(&row.get::<_, String>(index)?)
}

pub(crate) fn parse_space(text: &str) -> Result<SpaceId, SessionError> {
    text.parse().map_err(|error| corrupt(ID_FIELD, error))
}

fn json<T: DeserializeOwned>(
    row: &Row<'_>,
    index: usize,
    field: &'static str,
) -> Result<T, SessionError> {
    serde_json::from_str(&row.get::<_, String>(index)?).map_err(|error| corrupt(field, error))
}

fn encode(value: &impl Serialize) -> Result<String, SessionError> {
    Ok(serde_json::to_string(value).map_err(StorageError::from)?)
}

#[cfg(test)]
mod tests {
    use rusqlite::StatementStatus;
    use serde_json::Value;
    use tempfile::{TempDir, tempdir};
    use test_case::test_case;

    use super::limits::ItemSet;
    use super::*;
    use crate::mail_ingress::{
        IngressTokens, NewIngressToken, SecretHash, TokenLimits, TokenPolicy, TokenScopes,
    };
    use crate::memory_collections::{CollectionDraft, CreatedBy};
    use crate::memory_journal::MemoryJournal;
    use crate::project_identity::Target;
    use crate::project_registry::{Binding, BindingState, Decision, LOCAL_NODE, ProjectKind};
    use crate::sessions::Session;
    use crate::tool_ledger::ToolOutcome;

    const ACTOR: &str = "test";
    const COMPUTER: &str = "pc_one";
    const OWN_COMPUTER: &str = "pc_two";
    const NAME: &str = "builds";
    const FOLDER: &str = "project-1";
    const HUB: &str = "node_hub";
    const OTHER_HUB: &str = "node_other_hub";
    const MACHINE: &str = "node_machine";
    const OTHER_MACHINE: &str = "node_other_machine";
    const UNKNOWN: SpaceId = SpaceId::from_bytes([7; 16]);
    const EVERY_DAY: Range<u64> = 0..1_000_000;
    const PAGE: usize = 50;

    fn database() -> (TempDir, SessionDatabase) {
        let directory = tempdir().unwrap();
        let state = StateDir::from_path(directory.path().to_path_buf());
        let database = SessionDatabase::open_state(&state).unwrap();
        (directory, database)
    }

    fn space(database: &SessionDatabase, name: &str, parent: SpaceId) -> SpaceId {
        database
            .spaces()
            .create(
                NewSpace {
                    name: name.into(),
                    parent,
                    limits: Limits::default(),
                    default_mode: Some(PermissionMode::Yolo),
                },
                ACTOR,
            )
            .unwrap()
            .id
    }

    fn manage(machine: &SessionDatabase) {
        let change = Change::Hub {
            hub: HUB.into(),
            managing: true,
        };
        record(machine.connection(), ALL_SPACES, HUB_ACTOR, &change).unwrap();
    }

    fn edit(database: &SessionDatabase, id: SpaceId, edit: impl FnOnce(&mut Space)) {
        database.spaces().update(id, None, ACTOR, edit).unwrap();
    }

    /// The number of the newest edit, or of the newest that shows for `space`.
    fn newest(database: &SessionDatabase, space: Option<SpaceId>) -> u64 {
        database.spaces().history(space, None, 1).unwrap()[0].batch
    }

    fn limits(text: &str) -> Limits {
        serde_json::from_str(text).unwrap()
    }

    /// Shares the topic or saved secret `NAME` of `space` with General.
    fn share_named(database: &SessionDatabase, kind: ItemKind, space: SpaceId) {
        let key = scoped(space, NAME);
        let spaces = database.spaces();
        spaces
            .share(kind, &key, GENERAL, Some(Access::Use), ACTOR)
            .unwrap();
    }

    fn sync(hub: &SessionDatabase, machine: &SessionDatabase) -> Vec<ProjectId> {
        let tree = hub.spaces().tree_for(MACHINE).unwrap();
        machine.spaces().install(HUB, &tree).unwrap()
    }

    /// Has a hub whose tree is what `decide` makes of it manage `machine`.
    fn managed_by_another(machine: &SessionDatabase, decide: impl FnOnce(&SessionDatabase)) {
        let (_directory, hub) = database();
        decide(&hub);
        let tree = hub.spaces().tree_for(MACHINE).unwrap();
        machine.spaces().install(OTHER_HUB, &tree).unwrap();
    }

    fn paths(database: &SessionDatabase) -> BTreeMap<SpaceId, String> {
        let tree = database.spaces().tree().unwrap();
        tree.spaces()
            .map(|space| (space.id, tree.path(space.id)))
            .collect()
    }

    /// Puts `COMPUTER`, as a thing of `kind`, in `space`.
    fn hold(tree: &mut SpaceTree, kind: ItemKind, space: SpaceId) {
        let holders = [(space, Access::Home)].into();
        tree.items.insert((kind, COMPUTER.to_owned()), holders);
    }

    fn add_topic(database: &SessionDatabase, name: &str) {
        let sql = "INSERT INTO message_topics VALUES (?1, '', 0, 1, 1, 1)";
        database.connection().execute(sql, [name]).unwrap();
    }

    fn add_group(database: &SessionDatabase, name: &str) {
        let sql = "INSERT INTO work_groups (name, patterns, concurrency, max_attempts, \
                   max_backlog, paused, created_ms, updated_ms) VALUES (?1, '[]', 1, 1, 1, 0, 0, 0)";
        database.connection().execute(sql, [name]).unwrap();
    }

    fn low_effort() -> Limits {
        Limits {
            effort: Some("low".into()),
            ..Limits::default()
        }
    }

    fn spend(amount: u64) -> SpaceSpend {
        SpaceSpend {
            micros: amount,
            tokens: amount,
        }
    }

    fn new(name: &str) -> NewSpace {
        NewSpace {
            name: name.to_owned(),
            parent: ALL_SPACES,
            limits: Limits::default(),
            default_mode: None,
        }
    }

    #[test]
    fn a_fresh_tree_holds_only_general_under_the_baseline() {
        let (_directory, database) = database();
        let tree = database.spaces().tree().unwrap();
        assert_eq!(tree, SpaceTree::default());
        let chain: Vec<SpaceId> = tree
            .chain(GENERAL)
            .unwrap()
            .iter()
            .map(|space| space.id)
            .collect();
        assert_eq!(chain, [ALL_SPACES, GENERAL]);
        assert!(!tree.is_used());
        assert_eq!(tree.home(ItemKind::Computer, COMPUTER), GENERAL);
    }

    #[test]
    fn a_session_without_a_row_is_in_general_until_there_is_another_space() {
        let directory = tempdir().unwrap();
        let state = StateDir::from_path(directory.path().to_path_buf());
        assert!(!is_divided(&state).unwrap());
        let database = SessionDatabase::open_state(&state).unwrap();
        let settled = || {
            database
                .spaces()
                .settled_space(SessionId::generate())
                .unwrap()
        };
        assert!(!is_divided(&state).unwrap());
        assert_eq!(settled(), Some(GENERAL));

        space(&database, NAME, GENERAL);

        let volatile = tempdir().unwrap();
        let ephemeral = StateDir::split(volatile.path().into(), directory.path().into());
        for state in [state, ephemeral] {
            assert!(is_divided(&state).unwrap());
        }
        assert_eq!(settled(), None);
    }

    #[test]
    fn a_tree_survives_being_sent() {
        let (_directory, database) = database();
        let outer = space(&database, "Caudra", ALL_SPACES);
        database
            .spaces()
            .set_home(ItemKind::Computer, COMPUTER, outer, ACTOR)
            .unwrap();
        let tree = database.spaces().tree().unwrap();
        let sent = serde_json::to_string(&tree).unwrap();
        assert_eq!(serde_json::from_str::<SpaceTree>(&sent).unwrap(), tree);
    }

    #[test]
    fn neither_an_inner_nor_an_outer_space_sees_the_others_things() {
        let (_directory, database) = database();
        let outer = space(&database, "Caudra", ALL_SPACES);
        let inner = space(&database, "Release", outer);
        let spaces = database.spaces();
        spaces
            .set_home(ItemKind::Computer, COMPUTER, outer, ACTOR)
            .unwrap();
        spaces
            .set_home(ItemKind::App, "ship", inner, ACTOR)
            .unwrap();
        let tree = spaces.tree().unwrap();
        assert_eq!(tree.access(inner, ItemKind::Computer, COMPUTER), None);
        assert_eq!(tree.access(GENERAL, ItemKind::Computer, COMPUTER), None);
        assert_eq!(tree.access(outer, ItemKind::App, "ship"), None);

        spaces
            .share(
                ItemKind::Computer,
                COMPUTER,
                inner,
                Some(Access::Use),
                ACTOR,
            )
            .unwrap();
        let shared = spaces.tree().unwrap();
        assert_eq!(
            shared.access(inner, ItemKind::Computer, COMPUTER),
            Some(Access::Use)
        );
        assert_eq!(
            shared.access(outer, ItemKind::Computer, COMPUTER),
            Some(Access::Home)
        );

        spaces
            .share(ItemKind::Computer, COMPUTER, inner, None, ACTOR)
            .unwrap();
        assert_eq!(
            spaces
                .tree()
                .unwrap()
                .access(inner, ItemKind::Computer, COMPUTER),
            None
        );
    }

    #[test_case(false, "low"; "of_its_own")]
    #[test_case(true, "high"; "of_a_hub")]
    fn a_change_of_limits_reaches_own_spaces_and_subagents(managed: bool, kept: &str) {
        let (_directory, mut database) = database();
        let limits = |effort: &str| Limits {
            effort: Some(effort.into()),
            ..Limits::default()
        };
        let session = Session::<Value, Value, Value>::new("test/model", "/project");
        database.save(&session, None).unwrap();
        database
            .connection()
            .execute(
                "INSERT INTO subagent_streams (session_id, subagent_id, task_spec)
                 VALUES (?1, 'scout', json_object('name', 'scout', 'limits', json(?2)))",
                params![
                    session.id.as_bytes().as_slice(),
                    encode(&limits("high")).unwrap()
                ],
            )
            .unwrap();
        let caudra = space(&database, "Caudra", ALL_SPACES);
        edit(&database, caudra, |space| space.limits = limits("high"));
        if managed {
            manage(&database);
        }
        let revision = database.spaces().revision().unwrap();

        let lower = |given: &mut Limits| {
            let lowered = given.effort.as_deref() == Some("high");
            if lowered {
                *given = limits("low");
            }
            lowered
        };
        let spaces = usize::from(!managed);
        assert_eq!(
            rewrite_limits(database.connection(), ACTOR, lower).unwrap(),
            spaces + 1
        );
        assert_eq!(
            rewrite_limits(database.connection(), ACTOR, lower).unwrap(),
            0
        );

        let tree = database.spaces().tree().unwrap();
        assert_eq!(tree.get(caudra).unwrap().limits, limits(kept));
        assert_eq!(tree.revision(), revision + spaces as u64);
        let task: String = database
            .connection()
            .query_row("SELECT task_spec FROM subagent_streams", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(task, r#"{"name":"scout","limits":{"effort":"low"}}"#);
    }

    #[test]
    fn what_moves_to_general_leaves_no_row() {
        let (_directory, database) = database();
        let caudra = space(&database, "Caudra", ALL_SPACES);
        let spaces = database.spaces();
        let before = spaces.revision().unwrap();
        spaces
            .set_home(ItemKind::Computer, COMPUTER, GENERAL, ACTOR)
            .unwrap();
        assert_eq!(spaces.revision().unwrap(), before);
        spaces
            .set_home(ItemKind::Computer, COMPUTER, caudra, ACTOR)
            .unwrap();
        spaces
            .share(
                ItemKind::Computer,
                COMPUTER,
                GENERAL,
                Some(Access::Read),
                ACTOR,
            )
            .unwrap();
        spaces
            .set_home(ItemKind::Computer, COMPUTER, GENERAL, ACTOR)
            .unwrap();
        assert_eq!(spaces.tree().unwrap().items().count(), 0);
    }

    #[test_case(ItemKind::Topic; "topic")]
    #[test_case(ItemKind::Secret; "secret")]
    fn two_spaces_may_use_one_name(kind: ItemKind) {
        let (_directory, database) = database();
        let [caudra, client] = ["Caudra", "Client"].map(|name| space(&database, name, ALL_SPACES));
        let key = scoped(caudra, NAME);
        let spaces = database.spaces();
        assert!(matches!(
            spaces.set_home(kind, &key, client, ACTOR),
            Err(SpaceError::Named(_))
        ));
        spaces
            .share(kind, &key, client, Some(Access::Read), ACTOR)
            .unwrap();
        let tree = spaces.tree().unwrap();
        let accesses =
            |item: &str| [caudra, client, GENERAL].map(|space| tree.access(space, kind, item));
        assert_eq!(
            accesses(&key),
            [Some(Access::Home), Some(Access::Read), None]
        );
        assert_eq!(accesses(NAME), [None, None, Some(Access::Home)]);

        spaces.delete(caudra, client, ACTOR).unwrap();
        assert_eq!(spaces.tree().unwrap().items().count(), 0);
    }

    #[test_case("builds", true ; "a_word")]
    #[test_case("builds/nightly", true ; "a_path")]
    #[test_case("spc_short/builds", true ; "no_space_id")]
    #[test_case("spc_00000000000000000000000002/builds", false ; "general_spelled_out")]
    #[test_case("spc_00000000000000000000000003/builds", false ; "another_space")]
    fn only_a_plain_name_comes_back_whole(name: &str, plain: bool) {
        assert_eq!(split_scoped(name).1 == name, plain);
        assert_eq!(split_scoped(&scoped(GENERAL, NAME)), (GENERAL, NAME));
    }

    #[test]
    fn a_reader_with_an_old_revision_cannot_overwrite() {
        let (_directory, database) = database();
        let id = space(&database, "Caudra", ALL_SPACES);
        let spaces = database.spaces();
        let read = spaces.tree().unwrap().get(id).unwrap().revision;
        let limits = Limits {
            tools: Some(ItemSet::Only(["read".to_owned()].into())),
            ..Limits::default()
        };
        let edited = spaces
            .update(id, Some(read), ACTOR, |space| space.limits = limits.clone())
            .unwrap();
        assert!(edited.revision > read);
        assert_eq!(spaces.revision().unwrap(), edited.revision);
        assert!(matches!(
            spaces.update(id, Some(read), ACTOR, |space| space.paused = true),
            Err(SpaceError::Conflict)
        ));
        assert_eq!(spaces.tree().unwrap().get(id).unwrap().limits, limits);
    }

    #[test]
    fn another_spaces_change_does_not_block_an_edit() {
        let (_directory, database) = database();
        let id = space(&database, "Caudra", ALL_SPACES);
        let read = database.spaces().tree().unwrap().get(id).unwrap().revision;
        space(&database, "Client", ALL_SPACES);
        database
            .spaces()
            .update(id, Some(read), ACTOR, |space| space.paused = true)
            .unwrap();
    }

    #[test]
    fn a_space_never_moves_into_itself() {
        let (_directory, database) = database();
        let outer = space(&database, "Caudra", ALL_SPACES);
        let inner = space(&database, "Release", outer);
        assert!(matches!(
            database
                .spaces()
                .update(outer, None, ACTOR, |space| space.parent = Some(inner)),
            Err(SpaceError::Cycle)
        ));
    }

    #[test]
    fn moving_a_subtree_counts_its_whole_depth() {
        let (_directory, database) = database();
        let mut deepest = ALL_SPACES;
        for level in 1..MAX_DEPTH {
            deepest = space(&database, &format!("Level {level}"), deepest);
        }
        let outer = space(&database, "Outer", ALL_SPACES);
        space(&database, "Inner", outer);
        assert!(matches!(
            database
                .spaces()
                .update(outer, None, ACTOR, |space| space.parent = Some(deepest)),
            Err(SpaceError::TooDeep)
        ));
        space(&database, "Last", deepest);
    }

    #[test_case(ALL_SPACES, |space| space.paused = true; "pausing_the_baseline")]
    #[test_case(GENERAL, |space| space.parent = None; "orphaning_general")]
    #[test_case(GENERAL, |space| space.name = NAME.into(); "renaming_general")]
    fn the_fixed_spaces_keep_their_place(id: SpaceId, edit: fn(&mut Space)) {
        let (_directory, database) = database();
        assert!(matches!(
            database.spaces().update(id, None, ACTOR, edit),
            Err(SpaceError::Fixed(_))
        ));
    }

    #[test_case("" ; "empty")]
    #[test_case(" Caudra" ; "padded")]
    #[test_case("two\nlines" ; "multiline")]
    #[test_case("Caudra/Release" ; "a_path")]
    fn an_unreadable_name_is_refused(name: &str) {
        let (_directory, database) = database();
        let id = space(&database, "Caudra", ALL_SPACES);
        assert!(matches!(
            database
                .spaces()
                .update(id, None, ACTOR, |space| space.name = name.into()),
            Err(SpaceError::Name)
        ));
    }

    #[test_case("Client", Some("Client") ; "a_path_before_a_name")]
    #[test_case("caudra/release", Some("Caudra/Release") ; "a_path_in_any_case")]
    #[test_case("Nightly", Some("Client/Nightly") ; "a_name_only_one_has")]
    #[test_case("All spaces", Some("All spaces") ; "the_baseline")]
    #[test_case("Release", None ; "a_name_two_have")]
    #[test_case("Caudra/Nightly", None ; "a_path_nobody_has")]
    fn a_space_is_found_by_its_path_or_its_name(selector: &str, path: Option<&str>) {
        let (_directory, database) = database();
        let [caudra, client] = ["Caudra", "Client"].map(|name| space(&database, name, ALL_SPACES));
        space(&database, "Release", caudra);
        for name in ["Release", "Nightly", "Client"] {
            space(&database, name, client);
        }
        let tree = database.spaces().tree().unwrap();
        let found = tree.find(selector);
        match path {
            Some(path) => assert_eq!(tree.path(found.unwrap()), path),
            None => assert!(matches!(
                found,
                Err(SpaceError::Ambiguous { .. } | SpaceError::Unknown(_))
            )),
        }
    }

    #[test]
    fn an_outline_puts_each_space_below_the_one_that_holds_it() {
        let (_directory, database) = database();
        let caudra = space(&database, "caudra", ALL_SPACES);
        space(&database, "Caudra 2", ALL_SPACES);
        space(&database, "Release", caudra);
        space(&database, "Beta", ALL_SPACES);
        let tree = database.spaces().tree().unwrap();
        let outline: Vec<(usize, &str)> = tree
            .outline()
            .into_iter()
            .map(|(depth, space)| (depth, space.name.as_str()))
            .collect();
        assert_eq!(
            outline,
            [
                (0, ALL_SPACES_NAME),
                (1, GENERAL_NAME),
                (1, "Beta"),
                (1, "caudra"),
                (2, "Release"),
                (1, "Caudra 2"),
            ]
        );
    }

    #[test]
    fn edits_made_together_fail_together() {
        let (_directory, database) = database();
        let spaces = database.spaces();
        let refused: Result<(), SpaceError> = spaces.atomically(|spaces| {
            let created = spaces.create(new("Caudra"), ACTOR)?;
            assert!(spaces.tree()?.get(created.id).is_some());
            spaces.create(new("Caudra"), ACTOR).map(|_| ())
        });
        assert!(matches!(refused, Err(SpaceError::NameTaken(_))));
        assert_eq!(spaces.tree().unwrap(), SpaceTree::default());
    }

    #[test]
    fn siblings_need_different_names() {
        let (_directory, database) = database();
        let outer = space(&database, "Caudra", ALL_SPACES);
        space(&database, "caudra", outer);
        assert!(matches!(
            database.spaces().create(new("CAUDRA"), ACTOR),
            Err(SpaceError::NameTaken(_))
        ));
    }

    #[test]
    fn a_save_never_writes_over_the_space_a_session_was_moved_to() {
        let (_directory, mut database) = database();
        let first = space(&database, "Caudra", ALL_SPACES);
        let moved = space(&database, "Client", ALL_SPACES);
        let mut session = Session::<Value, Value, Value>::new("test/model", "/project");
        let id = session.id;
        let saved = database.save(&session, None).unwrap();
        assert_eq!(database.spaces().session_space(id).unwrap(), None);

        session.set_space(Some(first));
        let saved = database.save(&session, Some(&saved)).unwrap();
        assert_eq!(database.spaces().session_space(id).unwrap(), Some(first));

        let spaces = database.spaces();
        assert_eq!(spaces.move_sessions(&[id], moved, ACTOR).unwrap(), 1);
        assert_eq!(spaces.move_sessions(&[id], moved, ACTOR).unwrap(), 0);
        session.set_title("Renamed".into());
        database.save(&session, Some(&saved)).unwrap();
        assert_eq!(database.spaces().session_space(id).unwrap(), Some(moved));
        let loaded: Session<Value, Value, Value> = database.load(id).unwrap();
        assert_eq!(loaded.space(), Some(moved));
    }

    #[test_case(false ; "by_its_first_save")]
    #[test_case(true ; "by_a_save_after_one_without_a_space")]
    fn a_session_is_stored_in_the_space_that_took_over(saved_before: bool) {
        let (_directory, mut database) = database();
        let doomed = space(&database, "Caudra", ALL_SPACES);
        let heir = space(&database, "Client", ALL_SPACES);
        database.spaces().delete(doomed, heir, ACTOR).unwrap();
        for (space, stored) in [(doomed, Some(heir)), (UNKNOWN, None)] {
            let mut session = Session::<Value, Value, Value>::new("test/model", "/project");
            let saved = saved_before.then(|| database.save(&session, None).unwrap());
            session.set_space(Some(space));
            database.save(&session, saved.as_ref()).unwrap();
            let spaces = database.spaces();
            assert_eq!(spaces.session_space(session.id).unwrap(), stored);
        }
    }

    #[test]
    fn an_ephemeral_database_stores_a_space_it_does_not_have() {
        let [volatile, persistent] = [(); 2].map(|()| tempdir().unwrap());
        let state = StateDir::split(volatile.path().into(), persistent.path().into());
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let mut session = Session::<Value, Value, Value>::new("test/model", "/project");
        session.set_space(Some(UNKNOWN));
        database.save(&session, None).unwrap();
        let stored = database.spaces().session_space(session.id).unwrap();
        assert_eq!(stored, Some(UNKNOWN));
    }

    #[test]
    fn deleting_a_space_hands_over_everything_it_held() {
        let (_directory, database) = database();
        let doomed = space(&database, "Caudra", ALL_SPACES);
        let inner = space(&database, "Release", doomed);
        let heir = space(&database, "Client", ALL_SPACES);
        let spaces = database.spaces();
        spaces
            .set_home(ItemKind::Computer, COMPUTER, doomed, ACTOR)
            .unwrap();
        spaces
            .share(
                ItemKind::Computer,
                COMPUTER,
                heir,
                Some(Access::Read),
                ACTOR,
            )
            .unwrap();
        let spend = SpaceSpend {
            micros: 5,
            tokens: 7,
        };
        for space in [doomed, heir] {
            spaces.charge(space, spend).unwrap();
        }

        spaces.delete(doomed, heir, ACTOR).unwrap();

        let tree = spaces.tree().unwrap();
        assert!(tree.get(doomed).is_none());
        assert_eq!(tree.get(inner).unwrap().parent, Some(heir));
        assert_eq!(tree.home(ItemKind::Computer, COMPUTER), heir);
        assert_eq!(
            spaces.spend(&tree.within(heir), EVERY_DAY).unwrap(),
            SpaceSpend {
                micros: 10,
                tokens: 14
            }
        );
    }

    #[test]
    fn delete_rekeys_topic_state() {
        let (_directory, database) = database();
        let owner = space(&database, "Owner", ALL_SPACES);
        let reader = space(&database, "Reader", ALL_SPACES);
        let topics = database.spaces();
        let old = scoped(owner, NAME);
        topics
            .share(ItemKind::Topic, &old, reader, Some(Access::Read), ACTOR)
            .unwrap();
        assert!(matches!(
            topics.share(ItemKind::Topic, NAME, reader, Some(Access::Use), ACTOR),
            Err(SpaceError::Taken(_))
        ));
        let db = database.connection();
        db.execute("INSERT INTO cursors VALUES ('session', ?1, 23)", [&old])
            .unwrap();
        add_topic(&database, &old);
        db.execute(
            "INSERT INTO mail_events(kind,topic,body,created_ms) VALUES ('topic', ?1, '{}', 0)",
            [&old],
        )
        .unwrap();
        db.execute("INSERT INTO messages(sender_route,message_id,kind,topic,sender_session,sender_name,sender_mode,sender_permission,external,text,created_ms,space_id) VALUES ('a','m','topic',?1,'s','n','build','ask',0,'hello',0,NULL), ('a','b','broadcast',NULL,'s','n','build','ask',0,'hello',0,?2)", params![old, owner.to_string()]).unwrap();
        add_group(&database, &old);
        db.execute("INSERT INTO cursors VALUES ('session', ?1, 24)", [NAME])
            .unwrap();
        assert!(matches!(
            topics.delete(owner, GENERAL, ACTOR),
            Err(SpaceError::Taken(_))
        ));
        db.execute("DELETE FROM cursors WHERE topic = ?1", [NAME])
            .unwrap();
        topics.delete(owner, GENERAL, ACTOR).unwrap();
        for (table, field) in TOPIC_TABLES.iter().chain(GROUP_TABLES) {
            assert!(
                db.prepare(&format!("SELECT 1 FROM {table} WHERE {field} = ?1"))
                    .unwrap()
                    .exists([NAME])
                    .unwrap()
            );
        }
        assert!(
            db.prepare("SELECT 1 FROM messages WHERE kind='broadcast' AND space_id=?1")
                .unwrap()
                .exists([GENERAL.to_string()])
                .unwrap()
        );
        assert_eq!(
            topics.tree().unwrap().access(reader, ItemKind::Topic, NAME),
            Some(Access::Read)
        );
    }

    #[test]
    fn a_topic_or_group_of_a_used_name_never_refuses_the_tree_of_a_hub() {
        let (_hub_directory, hub) = database();
        let (_directory, machine) = database();
        let doomed = space(&hub, "Caudra", ALL_SPACES);
        sync(&hub, &machine);
        for key in [NAME.to_owned(), scoped(doomed, NAME)] {
            add_topic(&machine, &key);
            add_group(&machine, &key);
        }

        hub.spaces().delete(doomed, GENERAL, ACTOR).unwrap();
        sync(&hub, &machine);

        assert_eq!(paths(&machine), paths(&hub));
        for table in ["message_topics", "work_groups"] {
            let names: Vec<String> = machine
                .connection()
                .prepare(&format!(
                    "SELECT name FROM {table} WHERE name GLOB ?1 ORDER BY name"
                ))
                .unwrap()
                .query_map([format!("{NAME}*")], |row| row.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            assert_eq!(names, [NAME.to_owned(), format!("{NAME}-2")]);
        }
    }

    #[test]
    fn the_tokens_of_a_deleted_space_work_in_the_one_that_takes_over() {
        let (directory, database) = database();
        let [doomed, heir, other] =
            ["Caudra", "Client", "Other"].map(|name| space(&database, name, ALL_SPACES));
        let tokens =
            IngressTokens::open(&StateDir::from_path(directory.path().to_owned())).unwrap();
        for space in [None, Some(doomed), Some(other)] {
            let new = NewIngressToken {
                signed: false,
                label: NAME.into(),
                scopes: TokenScopes {
                    space,
                    ..TokenScopes::default()
                },
                policy: TokenPolicy::Hold,
                limits: TokenLimits {
                    rate_per_minute: 1,
                    daily_messages: 1,
                    daily_bytes: 1,
                    daily_micros: None,
                },
            };
            let secret = SecretHash::of(&format!("{space:?}"));
            tokens.create(&new, &secret, 0).unwrap();
        }

        database.spaces().delete(doomed, heir, ACTOR).unwrap();

        let spaces: BTreeSet<_> = tokens
            .list()
            .unwrap()
            .into_iter()
            .map(|token| token.scopes.space)
            .collect();
        assert_eq!(spaces, [None, Some(heir), Some(other)].into());
    }

    #[test]
    fn an_inner_space_may_have_the_name_of_the_deleted_one() {
        let (_directory, database) = database();
        let doomed = space(&database, "Caudra", ALL_SPACES);
        let inner = space(&database, "caudra", doomed);
        let heir = space(&database, "Client", ALL_SPACES);
        let spaces = database.spaces();
        edit(&database, doomed, |space| space.parent = Some(heir));

        spaces.delete(doomed, heir, ACTOR).unwrap();

        assert_eq!(spaces.tree().unwrap().path(inner), "Client/caudra");
        let Change::Space { before, .. } =
            &spaces.history(Some(doomed), None, 1).unwrap()[0].change
        else {
            panic!("the last change of a deleted space is its deletion");
        };
        assert_eq!(before.as_ref().unwrap().name, "Caudra");
    }

    #[test]
    fn a_space_cannot_hand_over_to_one_inside_it() {
        let (_directory, database) = database();
        let doomed = space(&database, "Caudra", ALL_SPACES);
        let inner = space(&database, "Release", doomed);
        assert!(matches!(
            database.spaces().delete(doomed, inner, ACTOR),
            Err(SpaceError::Cycle)
        ));
    }

    #[test]
    fn history_tells_who_changed_what() {
        let (_directory, database) = database();
        let id = space(&database, "Caudra", ALL_SPACES);
        database
            .spaces()
            .update(id, None, "phone", |space| space.paused = true)
            .unwrap();
        let history = database.spaces().history(Some(id), None, 1).unwrap();
        assert_eq!(history[0].actor, "phone");
        let Change::Space {
            before: Some(before),
            after: Some(after),
            ..
        } = &history[0].change
        else {
            panic!("an edit keeps both sides");
        };
        assert!(!before.paused && after.paused);
    }

    #[test]
    fn one_edit_is_one_batch() {
        let (_directory, database) = database();
        let caudra = space(&database, "Caudra", ALL_SPACES);
        let release = space(&database, "Release", caudra);
        let spaces = database.spaces();
        spaces
            .atomically(|spaces| {
                spaces.set_home(ItemKind::App, NAME, release, ACTOR)?;
                spaces.delete(release, caudra, ACTOR)
            })
            .unwrap();
        let numbers: Vec<(u64, u64)> = spaces
            .history(None, None, PAGE)
            .unwrap()
            .iter()
            .map(|revision| (revision.revision, revision.batch))
            .collect();
        assert_eq!(numbers, [(5, 3), (4, 3), (3, 3), (2, 2), (1, 1)]);
    }

    #[test]
    fn history_pages_by_whole_batches() {
        let (_directory, database) = database();
        let [caudra, client, doomed] =
            ["Caudra", "Client", "Old"].map(|name| space(&database, name, ALL_SPACES));
        let spaces = database.spaces();
        spaces.set_home(ItemKind::App, NAME, doomed, ACTOR).unwrap();
        spaces.delete(doomed, client, ACTOR).unwrap();
        edit(&database, caudra, |space| space.paused = true);

        let page = |space, before| -> Vec<u64> {
            let revisions = spaces.history(space, before, 2).unwrap();
            revisions.iter().map(|revision| revision.batch).collect()
        };
        assert_eq!(page(None, None), [7, 5, 5]);
        assert_eq!(page(None, Some(5)), [4, 3]);
        assert_eq!(page(Some(client), None), [5, 5, 2]);
        assert!(page(Some(client), Some(2)).is_empty());
    }

    #[test]
    fn what_left_a_space_shows_in_its_history() {
        let (_directory, database) = database();
        let [caudra, client] = ["Caudra", "Client"].map(|name| space(&database, name, ALL_SPACES));
        let spaces = database.spaces();
        let shown_last = || [GENERAL, caudra, client].map(|space| newest(&database, Some(space)));

        spaces.set_home(ItemKind::App, NAME, client, ACTOR).unwrap();
        spaces.set_home(ItemKind::App, NAME, caudra, ACTOR).unwrap();
        assert_eq!(shown_last(), [3, 4, 4]);
        let topic = scoped(caudra, NAME);
        spaces
            .share(ItemKind::Topic, &topic, GENERAL, Some(Access::Read), ACTOR)
            .unwrap();
        assert_eq!(shown_last(), [5, 5, 4]);
    }

    #[test]
    fn undo_returns_one_field_and_keeps_later_changes_to_others() {
        let (_directory, database) = database();
        let id = space(&database, "Caudra", ALL_SPACES);
        edit(&database, id, |space| {
            space.limits = limits(r#"{"effort":"high","models":{"chat":{"only":["lab/*"]}}}"#);
        });
        edit(&database, id, |space| {
            space.name = "Client".into();
            space.limits = limits(r#"{"effort":"low","tools":{"except":["shell"]}}"#);
        });
        let changed = newest(&database, None);
        edit(&database, id, |space| {
            space.paused = true;
            space.limits = limits(
                r#"{"effort":"low","tools":{"except":["shell"]},"skills":{"only":[]},"models":{"images":{"only":[]}}}"#,
            );
        });

        let spaces = database.spaces();
        spaces.undo(changed, &BTreeMap::new(), "phone").unwrap();

        let tree = spaces.tree().unwrap();
        let undone = tree.get(id).unwrap();
        assert_eq!((undone.name.as_str(), undone.paused), ("Caudra", true));
        assert_eq!(
            undone.limits,
            limits(
                r#"{"effort":"high","skills":{"only":[]},"models":{"chat":{"only":["lab/*"]},"images":{"only":[]}}}"#
            )
        );
        assert_eq!(spaces.history(None, None, 1).unwrap()[0].actor, "phone");
    }

    #[test_case(
        |database, id| edit(database, id, |space| space.name = "Client".into()),
        |database, id| edit(database, id, |space| space.name = "Release".into());
        "a_name"
    )]
    #[test_case(
        |database, id| edit(database, id, |space| space.limits = limits(r#"{"effort":"high","tools":{"only":["read"]}}"#)),
        |database, id| edit(database, id, |space| space.limits = limits(r#"{"effort":"high","tools":{"only":["grep"]}}"#));
        "one_part_of_the_limits"
    )]
    #[test_case(
        |database, id| edit(database, id, |space| space.limits = limits(r#"{"budget":{"usd":1.0,"per":"day"}}"#)),
        |database, id| edit(database, id, |space| space.limits = limits(r#"{"budget":{"usd":1.0,"tokens":9,"per":"day"}}"#));
        "a_budget"
    )]
    #[test_case(
        |database, id| database.spaces().set_home(ItemKind::App, NAME, id, ACTOR).unwrap(),
        |database, _| database.spaces().share(ItemKind::App, NAME, GENERAL, Some(Access::Use), ACTOR).unwrap();
        "an_item"
    )]
    #[test_case(
        |database, id| edit(database, id, |space| space.paused = true),
        |database, id| database.spaces().delete(id, GENERAL, ACTOR).unwrap();
        "a_space_that_is_gone"
    )]
    #[test_case(
        |database, id| for home in [id, GENERAL] {
            database.spaces().set_home(ItemKind::App, NAME, home, ACTOR).unwrap();
        },
        |database, id| database.spaces().delete(id, GENERAL, ACTOR).unwrap();
        "an_item_whose_former_space_is_gone"
    )]
    fn undo_is_refused_after_a_newer_change(
        change: fn(&SessionDatabase, SpaceId),
        change_again: fn(&SessionDatabase, SpaceId),
    ) {
        let (_directory, database) = database();
        let id = space(&database, "Caudra", ALL_SPACES);
        change(&database, id);
        let changed = newest(&database, None);
        change_again(&database, id);
        let spaces = database.spaces();
        let before = spaces.tree().unwrap();
        assert!(matches!(
            spaces.undo(changed, &BTreeMap::new(), ACTOR),
            Err(SpaceError::Changed)
        ));
        assert_eq!(spaces.tree().unwrap(), before);
    }

    #[test]
    fn undoing_a_move_returns_only_its_own_sessions() {
        let (_directory, mut database) = database();
        let [caudra, client, release] =
            ["Caudra", "Client", "Release"].map(|name| space(&database, name, ALL_SPACES));
        let sessions = [caudra, client, caudra, caudra, release].map(|space| {
            let mut session = Session::<Value, Value, Value>::new("test/model", "/project");
            session.set_space(Some(space));
            database.save(&session, None).unwrap();
            session.id
        });
        let spaces = database.spaces();
        assert_eq!(spaces.move_sessions(&sessions, release, ACTOR).unwrap(), 4);
        let moved = newest(&database, None);
        spaces
            .move_sessions(&sessions[2..3], client, ACTOR)
            .unwrap();
        let mut returning = BTreeMap::from([(sessions[1], client)]);
        returning.extend([sessions[0], sessions[2]].map(|session| (session, caudra)));
        returning.insert(sessions[3], client);

        spaces.undo(moved, &returning, ACTOR).unwrap();

        assert_eq!(
            sessions.map(|session| spaces.session_space(session).unwrap()),
            [caudra, client, client, release, release].map(Some)
        );
    }

    #[test_case(|database, _| { space(database, "Client", ALL_SPACES); }; "a_creation")]
    #[test_case(|database, id| database.spaces().delete(id, GENERAL, ACTOR).unwrap(); "a_deletion")]
    #[test_case(|database, id| share_named(database, ItemKind::Topic, id); "a_topic")]
    #[test_case(|database, id| share_named(database, ItemKind::Secret, id); "a_saved_secret")]
    #[test_case(
        |database, id| {
            database.spaces().set_home(ItemKind::App, NAME, id, ACTOR).unwrap();
            database.spaces().forget_item(ItemKind::App, NAME, ACTOR).unwrap();
        };
        "an_item_that_is_gone"
    )]
    #[test_case(|database, _| manage(database); "a_hub")]
    fn creations_deletions_and_topics_have_no_undo(change: fn(&SessionDatabase, SpaceId)) {
        let (_directory, database) = database();
        let id = space(&database, "Caudra", ALL_SPACES);
        change(&database, id);
        let spaces = database.spaces();
        let changed = newest(&database, None);
        assert!(!can_undo(&spaces.history(None, None, 1).unwrap(), false));
        for number in [changed, changed + 1, u64::MAX] {
            assert!(matches!(
                spaces.undo(number, &BTreeMap::new(), ACTOR),
                Err(SpaceError::NoUndo)
            ));
        }
    }

    #[test]
    fn undoing_an_undo_brings_the_change_back() {
        let (_directory, database) = database();
        let id = space(&database, "Caudra", ALL_SPACES);
        let spaces = database.spaces();
        let registry = database.project_registry();
        let project = registry.create(NAME, ProjectKind::Folder, LOCAL_NODE, false);
        let project = project.unwrap().id;
        let [matched, confirmed] = [DecidedBy::Auto, DecidedBy::Operator].map(Some);
        registry
            .upsert_binding(&Binding {
                local_id: FOLDER.into(),
                decision: Decision {
                    state: BindingState::Bound,
                    project: Some(project),
                    decided_by: matched,
                    candidates: Vec::new(),
                },
                fingerprint: String::new(),
                root: "/project".into(),
                fingerprinted_ms: 0,
                bound_ms: None,
                last_seen_ms: 0,
            })
            .unwrap();
        let state = || {
            let tree = spaces.tree().unwrap();
            let name = tree.get(id).unwrap().name.clone();
            let folder = registry.binding(FOLDER).unwrap().unwrap();
            let decided_by = folder.decision.decided_by;
            (name, tree.items().collect::<Vec<_>>(), decided_by)
        };
        let before = state();
        spaces
            .atomically(|spaces| {
                spaces.update(id, None, ACTOR, |space| space.name = "Client".into())?;
                spaces.decide_folder(FOLDER.into(), project, matched, confirmed, ACTOR)?;
                spaces.set_home(ItemKind::App, NAME, id, ACTOR)
            })
            .unwrap();
        let after = state();
        assert_eq!(after.2, confirmed);

        for expected in [&before, &after, &before] {
            spaces
                .undo(newest(&database, None), &BTreeMap::new(), ACTOR)
                .unwrap();
            assert_eq!(state(), *expected);
        }
    }

    #[test]
    fn installing_twice_writes_nothing() {
        let (_hub_directory, hub) = database();
        let (_directory, machine) = database();
        let caudra = space(&hub, "Caudra", ALL_SPACES);
        space(&hub, "Release", caudra);
        edit(&hub, GENERAL, |space| space.limits = low_effort());
        let spaces = hub.spaces();
        spaces
            .set_home(ItemKind::Computer, COMPUTER, caudra, ACTOR)
            .unwrap();
        let access = Some(Access::Use);
        spaces
            .share(ItemKind::Computer, OWN_COMPUTER, caudra, access, ACTOR)
            .unwrap();

        sync(&hub, &machine);
        let installed = machine.spaces().tree().unwrap();
        assert_eq!(paths(&machine), paths(&hub));
        assert_eq!(installed.get(GENERAL).unwrap().limits, low_effort());
        assert!(installed.items().eq(spaces.tree().unwrap().items()));

        sync(&hub, &machine);
        assert_eq!(machine.spaces().tree().unwrap(), installed);
    }

    #[test]
    fn a_tree_names_what_the_hub_decided_on_and_the_machine_has() {
        let (_directory, hub) = database();
        let caudra = space(&hub, "Caudra", ALL_SPACES);
        let spaces = hub.spaces();
        let registry = hub.project_registry();
        let [back, deleted, _untouched] = [(); 3].map(|()| {
            let project = registry.create(NAME, ProjectKind::Folder, LOCAL_NODE, false);
            project.unwrap().id
        });
        for (project, space) in [(back, caudra), (back, GENERAL), (deleted, caudra)] {
            spaces
                .set_home(ItemKind::Project, &project.to_string(), space, ACTOR)
                .unwrap();
        }
        registry.delete(deleted).unwrap();
        spaces.set_home(ItemKind::App, NAME, caudra, ACTOR).unwrap();
        hub.connection()
            .execute(
                "INSERT INTO memory_sync_members (collection, node)
                 VALUES ('plans', ?1), ('private', ?2)",
                [MACHINE, OTHER_MACHINE],
            )
            .unwrap();

        let named: Vec<SpaceItem> = spaces.tree_for(MACHINE).unwrap().tree.items().collect();
        let in_general = |kind, item: &str| SpaceItem {
            kind,
            item: item.to_owned(),
            space: GENERAL,
            access: Access::Home,
        };
        assert_eq!(
            named,
            [
                in_general(ItemKind::Project, &back.to_string()),
                in_general(ItemKind::Memory, "plans"),
            ]
        );
    }

    #[test]
    fn names_may_swap_and_be_reused() {
        let (_hub_directory, hub) = database();
        let (_directory, machine) = database();
        let [caudra, client, old] =
            ["Caudra", "Client", "Old"].map(|name| space(&hub, name, ALL_SPACES));
        let [first, second] = [caudra, client].map(|parent| space(&hub, NAME, parent));
        sync(&hub, &machine);

        for (id, name) in [(caudra, "Between"), (client, "Caudra"), (caudra, "Client")] {
            edit(&hub, id, |space| space.name = name.into());
        }
        for (id, parent) in [(first, ALL_SPACES), (second, caudra), (first, client)] {
            edit(&hub, id, |space| space.parent = Some(parent));
        }
        hub.spaces().delete(old, GENERAL, ACTOR).unwrap();
        space(&hub, "Old", ALL_SPACES);
        sync(&hub, &machine);

        assert_eq!(paths(&machine), paths(&hub));
        let Change::Space { before, .. } =
            &machine.spaces().history(Some(old), None, 1).unwrap()[0].change
        else {
            panic!("the last change of a deleted space is its deletion");
        };
        assert_eq!(before.as_ref().unwrap().name, "Old");
    }

    #[test]
    fn a_removed_space_hands_over_along_the_chain() {
        let (_hub_directory, hub) = database();
        let (_directory, mut machine) = database();
        let [first, second, back] =
            ["First", "Second", "Back"].map(|name| space(&hub, name, ALL_SPACES));
        let inner = space(&hub, "Inner", first);
        let last = (0..MAX_DEPTH).fold(ALL_SPACES, |parent, level| {
            space(&hub, &format!("Level {level}"), parent)
        });
        sync(&hub, &machine);
        let mut session = Session::<Value, Value, Value>::new("test/model", "/project");
        session.set_space(Some(first));
        machine.save(&session, None).unwrap();
        let spaces = machine.spaces();
        spaces.set_home(ItemKind::App, NAME, inner, ACTOR).unwrap();
        spaces.charge(first, spend(5)).unwrap();

        let undone = hub.spaces().tree().unwrap().get(back).unwrap().clone();
        for (id, into) in [
            (inner, first),
            (first, second),
            (second, last),
            (back, last),
        ] {
            hub.spaces().delete(id, into, ACTOR).unwrap();
        }
        put(hub.connection(), None, undone, ACTOR).unwrap();
        let tree = hub.spaces().tree_for(MACHINE).unwrap();
        assert_eq!(
            tree.gone,
            [first, second, inner].map(|id| (id, last)).into()
        );
        spaces.install(HUB, &tree).unwrap();

        assert_eq!(paths(&machine), paths(&hub));
        assert_eq!(spaces.session_space(session.id).unwrap(), Some(last));
        assert_eq!(spaces.tree().unwrap().home(ItemKind::App, NAME), last);
        assert_eq!(spaces.spend(&[last].into(), EVERY_DAY).unwrap(), spend(5));
    }

    #[test_case(|machine, _| { space(machine, NAME, ALL_SPACES); }; "a_space_of_its_own")]
    #[test_case(|machine, _| edit(machine, GENERAL, |space| space.limits = low_effort()); "limits_on_general")]
    #[test_case(|machine, _| edit(machine, ALL_SPACES, |space| space.limits = low_effort()); "limits_on_all_spaces")]
    #[test_case(|machine, _| edit(machine, GENERAL, |space| space.paused = true); "a_pause")]
    #[test_case(|machine, _| edit(machine, GENERAL, |space| space.default_mode = Some(PermissionMode::Yolo)); "a_default_mode")]
    #[test_case(|machine, _| managed_by_another(machine, |hub| { space(hub, NAME, ALL_SPACES); }); "the_spaces_of_another_hub")]
    #[test_case(|machine, _| managed_by_another(machine, |hub| edit(hub, GENERAL, |space| space.limits = low_effort())); "what_another_hub_set_on_general")]
    #[test_case(|machine, hub| { space(hub, NAME, ALL_SPACES); sync(hub, machine); }; "a_space_the_hub_lost")]
    fn a_refused_tree_changes_nothing(prepare: fn(&SessionDatabase, &SessionDatabase)) {
        let (_hub_directory, hub) = database();
        let (_directory, machine) = database();
        space(&hub, "Caudra", ALL_SPACES);
        let tree = hub.spaces().tree_for(MACHINE).unwrap();
        prepare(&machine, &hub);
        let before = machine.spaces().tree().unwrap();
        assert!(matches!(
            machine.spaces().install(HUB, &tree),
            Err(SpaceError::OwnSpaces)
        ));
        assert_eq!(machine.spaces().tree().unwrap(), before);
    }

    #[test_case(|tree, id| tree.spaces.get_mut(&id).unwrap().name = "Caudra/Release".into(); "a_name_that_is_a_path")]
    #[test_case(|tree, _| { tree.spaces.remove(&GENERAL); }; "general_missing")]
    #[test_case(|tree, _| hold(tree, ItemKind::Computer, ALL_SPACES); "a_computer_in_all_spaces")]
    #[test_case(|tree, _| hold(tree, ItemKind::Computer, UNKNOWN); "a_computer_in_an_unknown_space")]
    fn a_damaged_tree_changes_nothing(damage: fn(&mut SpaceTree, SpaceId)) {
        let (_hub_directory, hub) = database();
        let (_directory, machine) = database();
        let caudra = space(&hub, "Caudra", ALL_SPACES);
        let mut tree = hub.spaces().tree_for(MACHINE).unwrap();
        damage(&mut tree.tree, caudra);
        assert!(machine.spaces().install(HUB, &tree).is_err());
        assert_eq!(machine.spaces().tree().unwrap(), SpaceTree::default());
    }

    #[test]
    fn a_lower_revision_is_installed() {
        let (_hub_directory, hub) = database();
        let (_directory, machine) = database();
        let caudra = space(&hub, "Caudra", ALL_SPACES);
        let backup = hub.spaces().tree_for(MACHINE).unwrap();
        edit(&hub, caudra, |space| space.paused = true);
        sync(&hub, &machine);
        machine.spaces().install(HUB, &backup).unwrap();
        let tree = machine.spaces().tree().unwrap();
        assert!(!tree.get(caudra).unwrap().paused);
    }

    /// Without a space only the history tells whose limits General has.
    #[test]
    fn a_hub_may_change_the_limits_it_set_on_general() {
        let (_hub_directory, hub) = database();
        let (_directory, machine) = database();
        for limits in [low_effort(), Limits::default()] {
            edit(&hub, GENERAL, |space| space.limits = limits.clone());
            sync(&hub, &machine);
            let tree = machine.spaces().tree().unwrap();
            assert_eq!(tree.get(GENERAL).unwrap().limits, limits);
        }
    }

    #[test]
    fn a_hub_with_a_new_key_takes_its_spaces_back() {
        let (_hub_directory, hub) = database();
        let (_directory, machine) = database();
        let caudra = space(&hub, "Caudra", ALL_SPACES);
        sync(&hub, &machine);
        let spaces = machine.spaces();
        spaces.release(None).unwrap();
        assert!(spaces.tree().unwrap().get(caudra).unwrap().paused);

        let tree = hub.spaces().tree_for(MACHINE).unwrap();
        spaces.install(OTHER_HUB, &tree).unwrap();
        assert!(!spaces.tree().unwrap().get(caudra).unwrap().paused);
    }

    #[test]
    fn a_withdrawn_share_arrives_and_unknown_computers_stay() {
        let (_hub_directory, hub) = database();
        let (_directory, machine) = database();
        let caudra = space(&hub, "Caudra", ALL_SPACES);
        sync(&hub, &machine);
        let connection = machine.connection();
        place(connection, ItemKind::Computer, OWN_COMPUTER, caudra, ACTOR).unwrap();
        for access in [Some(Access::Use), None] {
            hub.spaces()
                .share(ItemKind::Computer, COMPUTER, caudra, access, ACTOR)
                .unwrap();
            sync(&hub, &machine);
            let tree = machine.spaces().tree().unwrap();
            assert_eq!(tree.access(caudra, ItemKind::Computer, COMPUTER), access);
            assert_eq!(tree.home(ItemKind::Computer, OWN_COMPUTER), caudra);
        }
    }

    #[test_case(true; "that_the_hub_answered_for")]
    #[test_case(false; "that_it_did_not_answer_for")]
    fn a_moved_project_takes_its_work_along_once(answered: bool) {
        let (_hub_directory, hub) = database();
        let (_directory, machine) = database();
        let caudra = space(&hub, "Caudra", ALL_SPACES);
        let project = hub
            .project_registry()
            .create(NAME, ProjectKind::Folder, LOCAL_NODE, answered)
            .unwrap();
        machine.project_registry().take(&project).unwrap();
        let item = project.id.to_string();
        for space in [caudra, GENERAL] {
            hub.spaces()
                .set_home(ItemKind::Project, &item, space, ACTOR)
                .unwrap();
            assert_eq!(sync(&hub, &machine) == [project.id], answered);
            let tree = machine.spaces().tree().unwrap();
            assert_eq!(tree.home(ItemKind::Project, &item), space);
            assert_eq!(sync(&hub, &machine), []);
        }
    }

    #[test]
    fn only_a_move_has_an_undo_and_reaches_the_machines() {
        let (_directory, hub) = database();
        let [caudra, client] = ["Caudra", "Client"].map(|name| space(&hub, name, ALL_SPACES));
        let registry = hub.project_registry();
        let project = registry
            .create(NAME, ProjectKind::Folder, LOCAL_NODE, false)
            .unwrap()
            .id;
        let spaces = hub.spaces();
        let told = || {
            let newest = spaces.history(None, None, 1).unwrap();
            let moved = spaces.tree_for(MACHINE).unwrap().moved;
            (can_undo(&newest, false), moved)
        };

        registry.place(project, caudra).unwrap();
        assert_eq!(told(), (false, BTreeMap::new()));
        registry.affirm_home(project).unwrap();
        assert_eq!(told(), (false, BTreeMap::new()));
        spaces
            .set_home(ItemKind::Project, &project.to_string(), client, ACTOR)
            .unwrap();
        assert_eq!(told(), (true, [(project, [caudra].into())].into()));
    }

    #[test]
    fn a_tree_names_the_spaces_on_the_way_of_a_project() {
        let (_directory, hub) = database();
        let [caudra, client, shop] =
            ["Caudra", "Client", "Shop"].map(|name| space(&hub, name, ALL_SPACES));
        let registry = hub.project_registry();
        let [kept, merged] = [(); 2].map(|()| {
            registry
                .create(NAME, ProjectKind::Folder, LOCAL_NODE, false)
                .unwrap()
                .id
        });
        let spaces = hub.spaces();
        let moves = |project: ProjectId, space| {
            spaces
                .set_home(ItemKind::Project, &project.to_string(), space, ACTOR)
                .unwrap();
        };
        let left = || {
            let moved = spaces.tree_for(MACHINE).unwrap().moved;
            [kept, merged].map(|project| moved.get(&project).cloned().unwrap_or_default())
        };

        moves(kept, caudra);
        moves(kept, client);
        moves(merged, client);
        assert_eq!(left(), [[GENERAL, caudra].into(), [GENERAL].into()]);
        registry.merge(merged, kept).unwrap();
        moves(kept, shop);
        assert_eq!(
            left(),
            [[GENERAL, caudra, client].into(), [GENERAL, client].into()]
        );
        let item = kept.to_string();
        place(hub.connection(), ItemKind::Project, &item, GENERAL, ACTOR).unwrap();
        assert_eq!(left(), [BTreeSet::new(), BTreeSet::new()]);
    }

    #[test]
    fn a_project_merged_twice_goes_no_way_of_the_last_one_before_it() {
        let (_directory, hub) = database();
        let [caudra, client, shop] =
            ["Caudra", "Client", "Shop"].map(|name| space(&hub, name, ALL_SPACES));
        let registry = hub.project_registry();
        let project_in = |space| {
            let project = registry.create(NAME, ProjectKind::Folder, LOCAL_NODE, false);
            let project = project.unwrap().id;
            registry.place(project, space).unwrap();
            project
        };
        let [first, second] = [(); 2].map(|()| project_in(caudra));
        let last = project_in(shop);
        registry.merge(first, second).unwrap();
        for project in [last, second] {
            hub.spaces()
                .set_home(ItemKind::Project, &project.to_string(), client, ACTOR)
                .unwrap();
        }
        registry.merge(second, last).unwrap();

        let moved = hub.spaces().tree_for(MACHINE).unwrap().moved;
        let ways = [(first, caudra), (second, caudra), (last, shop)];
        let expected = ways.map(|(project, space)| (project, [space].into()));
        assert_eq!(moved, expected.into());
    }

    #[test_case(ItemKind::Memory, Some((HUB, true)), true; "a_collection_from_this_hub")]
    #[test_case(ItemKind::Memory, Some((OTHER_HUB, true)), false; "a_collection_from_another_hub")]
    #[test_case(ItemKind::Memory, Some((HUB, false)), false; "a_collection_that_was_withdrawn")]
    #[test_case(ItemKind::Memory, None, false; "a_collection_of_its_own")]
    #[test_case(ItemKind::App, None, false; "an_app")]
    fn a_machine_takes_only_what_the_hub_decides(
        kind: ItemKind,
        accepted: Option<(&str, bool)>,
        taken: bool,
    ) {
        let (_hub_directory, hub) = database();
        let (_directory, machine) = database();
        let caudra = space(&hub, "Caudra", ALL_SPACES);
        if let Some((from, active)) = accepted {
            machine
                .connection()
                .execute(
                    "INSERT INTO memory_sync_accepted (collection, hub, accepted_ms, active)
                     VALUES (?1, ?2, 0, ?3)",
                    params![COMPUTER, from, active],
                )
                .unwrap();
        }
        let mut tree = hub.spaces().tree_for(MACHINE).unwrap();
        hold(&mut tree.tree, kind, caudra);
        machine.spaces().install(HUB, &tree).unwrap();
        let home = machine.spaces().tree().unwrap().home(kind, COMPUTER);
        assert_eq!(home == caudra, taken);
    }

    #[test]
    fn a_collection_follows_when_it_shows_in_no_project_elsewhere() {
        let (directory, database) = database();
        let registry = database.project_registry();
        let project = || {
            let project = registry.create(NAME, ProjectKind::Folder, LOCAL_NODE, false);
            project.unwrap().id
        };
        let [moved, staying, gone] = [project(), project(), project()];
        let former_id = ProjectId::generate();
        registry.add_alias(former_id, moved).unwrap();
        registry.delete(gone).unwrap();
        let [caudra, client] = ["Caudra", "Client"].map(|name| space(&database, name, ALL_SPACES));
        let state = StateDir::from_path(directory.path().to_path_buf());
        let journal = MemoryJournal::open(&state).unwrap();
        for (name, shows_in, space) in [
            ("alone", vec![moved], GENERAL),
            ("by-former-id", vec![former_id], GENERAL),
            ("with-deleted", vec![moved, gone], GENERAL),
            ("with-staying", vec![moved, staying], GENERAL),
            ("only-staying", vec![staying], GENERAL),
            ("everywhere", vec![], GENERAL),
            ("of-client", vec![moved], client),
            ("of-hub", vec![moved], GENERAL),
        ] {
            let targets = shows_in.into_iter().map(|project| Target {
                project,
                subpath: None,
            });
            let targets: Vec<_> = targets.collect();
            let draft = CollectionDraft {
                everywhere: targets.is_empty(),
                targets,
                ..CollectionDraft::default()
            };
            let collection = Collection::new(name).unwrap();
            let collections = journal.collections();
            collections
                .create(&collection, &draft, CreatedBy::Operator, space)
                .unwrap();
        }
        let sql = "INSERT INTO memory_sync_accepted (collection, hub, accepted_ms, active)
                   VALUES ('of-hub', ?1, 0, 1)";
        database.connection().execute(sql, [HUB]).unwrap();
        let spaces = database.spaces();
        let before = spaces.tree().unwrap();
        spaces
            .set_home(ItemKind::Project, &moved.to_string(), caudra, ACTOR)
            .unwrap();
        manage(&database);

        spaces
            .follow_project(moved, Vec::new(), &before, HUB_ACTOR)
            .unwrap();

        let tree = spaces.tree().unwrap();
        let there = tree.items().filter(|held| held.space == caudra);
        let followed = there.filter(|held| held.kind == ItemKind::Memory);
        let followed: Vec<_> = followed.map(|held| held.item).collect();
        assert_eq!(followed, ["alone", "by-former-id", "with-deleted"]);
    }

    #[test_case(|spaces, _| spaces.create(new("Client"), ACTOR).map(drop); "create")]
    #[test_case(|spaces, id| spaces.update(id, None, ACTOR, |space| space.paused = false).map(drop); "update")]
    #[test_case(|spaces, id| spaces.delete(id, GENERAL, ACTOR); "delete")]
    #[test_case(|spaces, id| spaces.set_home(ItemKind::Project, NAME, id, ACTOR); "move_a_project")]
    #[test_case(|spaces, id| spaces.set_home(ItemKind::Memory, NAME, id, ACTOR); "move_a_collection")]
    #[test_case(|spaces, id| spaces.share(ItemKind::Computer, NAME, id, Some(Access::Use), ACTOR); "share_a_computer")]
    fn a_managed_machine_refuses_every_edit_of_what_travels(
        change: fn(&Spaces<'_>, SpaceId) -> Result<(), SpaceError>,
    ) {
        let (_directory, machine) = database();
        let caudra = space(&machine, "Caudra", ALL_SPACES);
        manage(&machine);
        let spaces = machine.spaces();
        assert!(matches!(change(&spaces, caudra), Err(SpaceError::Managed)));
        spaces.set_home(ItemKind::App, NAME, caudra, ACTOR).unwrap();
        let access = Some(Access::Use);
        spaces
            .share(ItemKind::BrowserProfile, NAME, caudra, access, ACTOR)
            .unwrap();
        spaces.release(None).unwrap();
        change(&spaces, caudra).unwrap();
    }

    #[test_case(ItemKind::Computer; "computer")]
    #[test_case(ItemKind::Project; "project")]
    fn a_home_is_taken_once(kind: ItemKind) {
        let (_directory, hub) = database();
        let [caudra, deleted] = ["Caudra", "Client"].map(|name| space(&hub, name, ALL_SPACES));
        let spaces = hub.spaces();
        spaces.delete(deleted, caudra, ACTOR).unwrap();
        let home_after = |reported| {
            let homes = [(NAME.to_owned(), reported)].into();
            spaces.take_homes(kind, &homes, ACTOR).unwrap();
            spaces.tree().unwrap().home(kind, NAME)
        };
        assert_eq!(home_after(UNKNOWN), GENERAL);
        assert_eq!(home_after(deleted), caudra);
        spaces.set_home(kind, NAME, GENERAL, ACTOR).unwrap();
        assert_eq!(home_after(caudra), GENERAL);
    }

    #[test]
    fn homes_take_one_look_at_the_tree_until_all_are_decided() {
        let (_directory, hub) = database();
        let caudra = space(&hub, "Caudra", ALL_SPACES);
        let looks = || {
            let statement = hub.connection().prepare_cached(SELECT_SPACES).unwrap();
            statement.get_status(StatementStatus::Run)
        };
        let looks_for = |homes: &[&str]| {
            let before = looks();
            let homes = homes.iter().map(|item| ((*item).to_owned(), caudra));
            hub.spaces()
                .take_homes(ItemKind::Computer, &homes.collect(), MACHINE)
                .unwrap();
            looks() - before
        };
        let for_one = looks_for(&[NAME]);
        assert!(for_one > 0);
        assert_eq!(looks_for(&[COMPUTER, OWN_COMPUTER]), for_one);
        assert_eq!(looks_for(&[NAME, COMPUTER]), 0);
    }

    #[test]
    fn a_machine_places_no_computer_of_this_one() {
        let (_directory, hub) = database();
        let caudra = space(&hub, "Caudra", ALL_SPACES);
        hub.connection()
            .execute(
                "INSERT INTO computers (computer_id, name, backend, image_ref, created_by,
                                        created_ms, used_ms, settings)
                 VALUES (?1, 'own', 'fake', 'image', 'user', 1, 1, '{}')",
                [OWN_COMPUTER],
            )
            .unwrap();
        let homes = [COMPUTER, OWN_COMPUTER].map(|computer| (computer.to_owned(), caudra));
        hub.spaces()
            .take_homes(ItemKind::Computer, &homes.into(), MACHINE)
            .unwrap();
        let tree = hub.spaces().tree().unwrap();
        assert_eq!(
            [COMPUTER, OWN_COMPUTER].map(|computer| tree.home(ItemKind::Computer, computer)),
            [caudra, GENERAL]
        );
    }

    #[test_case(true, Some(Access::Use); "moved")]
    #[test_case(false, None; "copied")]
    fn a_transfer_hands_on_the_home_and_a_move_the_shares_too(moved: bool, shared: Option<Access>) {
        let (_directory, hub) = database();
        let [caudra, client] = ["Caudra", "Client"].map(|name| space(&hub, name, ALL_SPACES));
        let spaces = hub.spaces();
        spaces
            .set_home(ItemKind::Computer, COMPUTER, caudra, ACTOR)
            .unwrap();
        spaces
            .share(
                ItemKind::Computer,
                COMPUTER,
                client,
                Some(Access::Use),
                ACTOR,
            )
            .unwrap();

        spaces
            .hand_on(ItemKind::Computer, COMPUTER, OWN_COMPUTER, moved)
            .unwrap();

        let tree = spaces.tree().unwrap();
        let access = |computer| tree.access(client, ItemKind::Computer, computer);
        assert_eq!(tree.home(ItemKind::Computer, OWN_COMPUTER), caudra);
        assert_eq!(access(OWN_COMPUTER), shared);
        assert_eq!(access(COMPUTER), Some(Access::Use));
    }

    #[test_case(true; "by_a_repeat")]
    #[test_case(false; "by_a_late_first_time")]
    fn handing_on_a_home_undoes_no_later_move(handed_on_before: bool) {
        let (_directory, hub) = database();
        let [caudra, client] = ["Caudra", "Client"].map(|name| space(&hub, name, ALL_SPACES));
        let spaces = hub.spaces();
        let place = |computer, space| {
            spaces
                .set_home(ItemKind::Computer, computer, space, ACTOR)
                .unwrap();
        };
        let hand_on = || {
            spaces
                .hand_on(ItemKind::Computer, COMPUTER, OWN_COMPUTER, true)
                .unwrap();
        };
        place(COMPUTER, caudra);
        spaces
            .take_homes(
                ItemKind::Computer,
                &[(OWN_COMPUTER.to_owned(), caudra)].into(),
                MACHINE,
            )
            .unwrap();
        if handed_on_before {
            hand_on();
        }
        place(OWN_COMPUTER, client);

        hand_on();

        let tree = spaces.tree().unwrap();
        assert_eq!(tree.home(ItemKind::Computer, OWN_COMPUTER), client);
    }

    #[test]
    fn a_source_that_nobody_placed_hands_nothing_on() {
        let (_directory, hub) = database();
        let caudra = space(&hub, "Caudra", ALL_SPACES);
        let spaces = hub.spaces();
        let homes = [(OWN_COMPUTER.to_owned(), caudra)].into();
        spaces
            .take_homes(ItemKind::Computer, &homes, MACHINE)
            .unwrap();

        spaces
            .hand_on(ItemKind::Computer, COMPUTER, OWN_COMPUTER, true)
            .unwrap();

        let tree = spaces.tree().unwrap();
        assert_eq!(tree.home(ItemKind::Computer, OWN_COMPUTER), caudra);
    }

    #[test]
    fn spend_counts_once() {
        let (_hub_directory, hub) = database();
        let (_directory, machine) = database();
        let (_other_directory, other) = database();
        let caudra = space(&hub, "Caudra", ALL_SPACES);
        let charge = |database: &SessionDatabase, micros| {
            database.spaces().charge(caudra, spend(micros)).unwrap();
            database.spaces().spent_for(HUB, 0).unwrap()
        };
        let machines = [(MACHINE, &machine), (OTHER_MACHINE, &other)];
        for (_, machine) in machines {
            sync(&hub, machine);
        }
        charge(&hub, 1);
        let early = charge(&machine, 10);
        let unknown = DaySpend {
            space: UNKNOWN,
            ..early[0].clone()
        };
        let late = charge(&machine, 100);
        let from_other = charge(&other, 1000);
        let revision = hub.spaces().revision().unwrap();
        for (node, days) in [
            (MACHINE, &late),
            (MACHINE, &late),
            (MACHINE, &early),
            (MACHINE, &vec![unknown]),
            (OTHER_MACHINE, &from_other),
        ] {
            hub.spaces().take_spend(node, days).unwrap();
        }
        assert_eq!(hub.spaces().revision().unwrap(), revision);
        let written = hub.connection().total_changes();
        hub.spaces().take_spend(MACHINE, &late).unwrap();
        assert_eq!(hub.connection().total_changes(), written);

        for (node, machine) in machines {
            let told = hub.spaces().spent_for(node, 0).unwrap();
            machine.spaces().take_spend(HUB, &told).unwrap();
        }
        for database in [&hub, &machine, &other] {
            let spaces = database.spaces();
            let spent = spaces.spend(&[caudra].into(), EVERY_DAY).unwrap();
            assert_eq!(spent, spend(1111));
            let everywhere = spaces.spent_for(NAME, 0).unwrap();
            assert_eq!(everywhere.iter().map(|day| day.micros).sum::<u64>(), 1111);
        }
        assert_eq!(
            machine.spaces().spent_for(HUB, early[0].day + 2).unwrap(),
            []
        );
    }

    #[test]
    fn records_hold_only_the_sessions_of_these_spaces() {
        let (_directory, mut database) = database();
        let [outer, beside] = ["Caudra", "Client"].map(|name| space(&database, name, ALL_SPACES));
        let inner = space(&database, "Release", outer);
        let website = |host: &str| ItemUse {
            kind: "websites".to_owned(),
            item: host.to_owned(),
            blocked_by: None,
        };
        let [_, second, first, _] = [
            (None, "crates.io"),
            (Some(inner), "docs.rs"),
            (Some(outer), "serde.rs"),
            (Some(beside), "tokio.rs"),
        ]
        .map(|(space, host)| {
            let mut session = Session::<Value, Value, Value>::new("test/model", "/project");
            session.set_space(space);
            session.set_title(NAME.to_owned());
            session.add_tool_usage("shell", "native:workcell", ToolOutcome::Ok, 1, 1);
            session.add_use(website(host));
            session.created_at = if space == Some(outer) { 1 } else { 2 };
            session.updated_at = 3;
            database.save(&session, None).unwrap();
            session.id
        });
        let spaces = database.spaces();
        spaces.charge(outer, spend(1)).unwrap();
        for (peer, space) in [(MACHINE, inner), (OTHER_MACHINE, beside)] {
            let day = DaySpend {
                space,
                day: 0,
                micros: 1,
                tokens: 1,
            };
            spaces.take_spend(peer, &[day]).unwrap();
        }

        let records = database.space_records(&[outer, inner].into()).unwrap();

        let recorded = |(id, created_at, host)| RecordedSession {
            id,
            title: NAME.to_owned(),
            created_at,
            updated_at: 3,
            used: UsedBySession {
                tools: vec![("shell".to_owned(), "native:workcell".to_owned())],
                models: Vec::new(),
            },
            uses: [website(host)].into(),
        };
        let expected = SpaceRecords {
            sessions: [(first, 1, "serde.rs"), (second, 2, "docs.rs")]
                .map(recorded)
                .into(),
            nodes: [MACHINE.to_owned()].into(),
        };
        assert_eq!(records, expected);
    }

    #[test]
    fn a_period_counts_its_own_days() {
        let (_directory, database) = database();
        let spaces = database.spaces();
        let period = 10..20;
        for (day, amount) in [(9, 1), (10, 10), (19, 100), (20, 1000)] {
            let day = DaySpend {
                space: GENERAL,
                day,
                micros: amount,
                tokens: amount,
            };
            spaces.take_spend(MACHINE, &[day]).unwrap();
        }
        let spent = spaces.spend(&[GENERAL].into(), period).unwrap();
        assert_eq!(spent, spend(110));
    }

    #[test]
    fn a_machine_without_a_hub_has_nothing_to_release() {
        let (directory, machine) = database();
        let state = StateDir::from_path(directory.path().to_path_buf());
        let writer = SessionDatabase::open_state(&state).unwrap();
        let _writing = Scope::open(writer.connection(), TransactionBehavior::Immediate).unwrap();
        machine.spaces().release(None).unwrap();
    }

    #[test]
    fn release_pauses_all_but_general() {
        let (_hub_directory, hub) = database();
        let (_directory, machine) = database();
        let [caudra, held] = ["Caudra", "Client"].map(|name| space(&hub, name, ALL_SPACES));
        space(&hub, "Release", caudra);
        let in_general = space(&hub, "Notes", GENERAL);
        edit(&hub, GENERAL, |space| space.limits = low_effort());
        edit(&hub, held, |space| space.paused = true);
        sync(&hub, &machine);
        let spaces = machine.spaces();
        spaces.charge(GENERAL, spend(1)).unwrap();
        for (peer, micros) in [(HUB, 10), (OTHER_MACHINE, 100)] {
            let day = DaySpend {
                space: GENERAL,
                day: 0,
                micros,
                tokens: micros,
            };
            spaces.take_spend(peer, &[day]).unwrap();
        }

        let managed = spaces.tree().unwrap();
        spaces.release(Some(HUB)).unwrap();
        assert_eq!(spaces.tree().unwrap(), managed);

        spaces.release(None).unwrap();
        let released = spaces.tree().unwrap();
        let paused = released.spaces().filter(|space| space.paused);
        let paused: BTreeSet<SpaceId> = paused.map(|space| space.id).collect();
        assert_eq!(paused, [caudra, held, in_general].into());
        assert_eq!(released.get(GENERAL).unwrap().limits, low_effort());
        assert_eq!(released.get(held), managed.get(held));
        assert_eq!(
            spaces.spend(&[GENERAL].into(), EVERY_DAY).unwrap(),
            spend(101)
        );

        spaces.release(None).unwrap();
        assert_eq!(spaces.tree().unwrap(), released);
    }
}
