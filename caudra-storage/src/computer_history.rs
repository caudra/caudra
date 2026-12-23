use std::collections::HashSet;

use rusqlite::{Error as SqliteError, params};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::id::{ComputerId, ItemId, MessageId, NodeId, SessionId};
use crate::sessions::{
    MAX_TITLE_BYTES, SessionDatabase, SessionError, compress_payload, decompress_payload,
    id_from_row,
};

mod archive;
mod guest;
mod transcript;
pub use archive::{
    Apply, Archive, ArchiveEntry, any_incomplete, apply, archive, archives, authorize_archive,
    authorized, delete, deleted, every_archive, kept_computers, mark_complete, mark_incomplete,
    retract,
};
pub use guest::{acknowledge, is_pending, pending, retention, set_bookmarks, snapshot, withdraw};

pub const HISTORY_VERSION: u8 = 1;
/// The most a session's messages take as JSON.
pub const MAX_HISTORY_BYTES: usize = 48 * 1024 * 1024;
/// The most text a session's messages hold. A computer drops its oldest tool output and
/// reasoning before a session grows past it.
pub const MAX_HISTORY_TEXT: usize = 16 * 1024 * 1024;
pub const MAX_ITEMS: usize = 65_536;
const MAX_BOOKMARKS: usize = 512;
const MAX_NAME: usize = 512;
/// The most text one message holds. Longer text is cut.
pub const MAX_TEXT: usize = 256 * 1024;
const ITEMS: &str = "computer_archives.items";
const PAGE: u32 = 128;
const SCOPE_BYTES: usize = 56;

pub(crate) const TABLES: &str = r#"
CREATE TABLE computer_history (
    session_id BLOB PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
    scope BLOB NOT NULL CHECK(length(scope) = 56),
    revision INTEGER NOT NULL CHECK(revision >= 0),
    acknowledged INTEGER NOT NULL DEFAULT 0 CHECK(acknowledged BETWEEN 0 AND revision),
    bookmarks TEXT NOT NULL DEFAULT '[]' CHECK(json_valid(bookmarks))
) STRICT, WITHOUT ROWID;
CREATE INDEX computer_history_pending ON computer_history(scope, session_id)
    WHERE revision > acknowledged;
CREATE TRIGGER computer_history_saved AFTER UPDATE OF write_version, title, metadata, model,
    pinned, pin_order, archived_at ON sessions BEGIN
    UPDATE computer_history SET revision = revision + 1 WHERE session_id = NEW.id AND revision > 0;
END;
CREATE TABLE computer_archives (
    scope BLOB NOT NULL CHECK(length(scope) = 56),
    session_id BLOB NOT NULL CHECK(length(session_id) = 16),
    revision INTEGER NOT NULL CHECK(revision >= 0),
    generation INTEGER NOT NULL CHECK(generation >= 0),
    summary TEXT CHECK(json_valid(summary)),
    items BLOB,
    incomplete INTEGER NOT NULL DEFAULT 0 CHECK(incomplete IN (0, 1)),
    deleted INTEGER NOT NULL DEFAULT 0 CHECK(deleted IN (0, 1)),
    CHECK((summary IS NULL) = (items IS NULL)),
    CHECK((revision = 0 AND items IS NULL) OR (revision > 0 AND items IS NOT NULL AND deleted = 0)),
    PRIMARY KEY (scope, session_id)
) STRICT, WITHOUT ROWID;
"#;

#[derive(Debug, Error)]
pub enum HistoryError {
    #[error("This session does not allow history on the hub")]
    Private,
    #[error("Choose where to keep history before saving the first message")]
    NotNew,
    #[error("Invalid computer history")]
    Invalid,
    #[error("Computer history exceeds the storage limit")]
    Limit,
    #[error("Computer history does not match this enrollment")]
    Binding,
    #[error("Computer history conflicts with a saved revision")]
    Conflict,
    #[error(transparent)]
    Database(#[from] SqliteError),
    #[error(transparent)]
    Session(#[from] SessionError),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub hub: NodeId,
    pub host: NodeId,
    pub computer: ComputerId,
    pub enrollment: u64,
}

impl Binding {
    fn validate(&self) -> Result<(), HistoryError> {
        if self.enrollment == 0 || self.enrollment > i64::MAX as u64 {
            return Err(HistoryError::Binding);
        }
        Ok(())
    }

    pub(crate) fn scope(&self, db: &SessionDatabase) -> Result<Vec<u8>, HistoryError> {
        if db.state_dir().is_ephemeral() {
            return Err(HistoryError::Private);
        }
        self.validate()?;
        Ok([
            self.hub.as_bytes().as_slice(),
            self.host.as_bytes(),
            self.computer.as_bytes(),
            &self.enrollment.to_be_bytes(),
        ]
        .concat())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Retention {
    Hub,
    GuestOnly,
    Incognito,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub version: u8,
    pub binding: Binding,
    pub session: SessionId,
    pub revision: u64,
    pub generation: u64,
    pub title: String,
    pub model: String,
    pub created_at: u64,
    pub updated_at: u64,
    pub turns: u64,
    pub pinned: bool,
    pub archived: bool,
    pub head: Option<ItemId>,
    pub bookmarks: Vec<ItemId>,
    pub items: Vec<Item>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    pub id: ItemId,
    pub parent_id: Option<ItemId>,
    pub supersedes: Option<ItemId>,
    pub group_id: MessageId,
    pub subagent: Option<String>,
    /// Whether part of it, such as an image or the rest of a long text, stayed in the computer.
    pub partial: bool,
    pub content: Content,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub enum Content {
    User {
        text: String,
    },
    Assistant {
        text: String,
        summary: bool,
    },
    Reasoning {
        text: String,
    },
    ToolCall {
        call_id: String,
        name: String,
    },
    ToolResult {
        call_id: String,
        text: String,
        is_error: bool,
    },
}

impl Content {
    pub fn text(&self) -> &str {
        match self {
            Self::User { text }
            | Self::Assistant { text, .. }
            | Self::Reasoning { text }
            | Self::ToolResult { text, .. } => text,
            Self::ToolCall { .. } => "",
        }
    }
}

impl Item {
    /// How many bytes of text and names it holds, unless one of them breaks its limits.
    pub fn size(&self) -> Result<usize, HistoryError> {
        let (call_id, tool) = match &self.content {
            Content::ToolCall { call_id, name } => (Some(call_id), Some(name)),
            Content::ToolResult { call_id, .. } => (Some(call_id), None),
            _ => (None, None),
        };
        let mut size = self.content.text().len();
        if size > MAX_TEXT {
            return Err(HistoryError::Limit);
        }
        for value in [self.subagent.as_ref(), call_id, tool]
            .into_iter()
            .flatten()
        {
            if !name(value) {
                return Err(HistoryError::Invalid);
            }
            size += value.len();
        }
        Ok(size)
    }
}

fn name(value: &str) -> bool {
    !value.is_empty() && value.len() <= MAX_NAME && !value.chars().any(char::is_control)
}

impl Snapshot {
    fn load(summary: &str, items: &[u8]) -> Result<Self, HistoryError> {
        let mut snapshot: Self =
            serde_json::from_str(summary).map_err(|_| HistoryError::Invalid)?;
        let items = decompress_payload(items, ITEMS)?;
        snapshot.items = serde_json::from_str(&items).map_err(|_| HistoryError::Invalid)?;
        snapshot.validate()?;
        Ok(snapshot)
    }

    /// The snapshot without its messages as JSON, and the messages compressed.
    fn store(&self) -> Result<(String, Vec<u8>), HistoryError> {
        let items = self.encode_items()?;
        let summary = Self {
            items: Vec::new(),
            bookmarks: self.bookmarks.clone(),
            binding: self.binding.clone(),
            title: self.title.clone(),
            model: self.model.clone(),
            ..*self
        };
        let summary = serde_json::to_string(&summary).map_err(|_| HistoryError::Invalid)?;
        Ok((summary, compress_payload(&items)?))
    }

    fn encode_items(&self) -> Result<String, HistoryError> {
        self.validate()?;
        let items = serde_json::to_string(&self.items).map_err(|_| HistoryError::Invalid)?;
        if items.len() > MAX_HISTORY_BYTES {
            return Err(HistoryError::Limit);
        }
        Ok(items)
    }

    fn validate(&self) -> Result<(), HistoryError> {
        self.binding.validate()?;
        if self.version != HISTORY_VERSION
            || self.revision == 0
            || self.revision > i64::MAX as u64
            || self.generation > i64::MAX as u64
            || self.created_at > i64::MAX as u64
            || self.updated_at > i64::MAX as u64
            || self.turns > i64::MAX as u64
            || !name(&self.model)
            || self.title.chars().any(char::is_control)
        {
            return Err(HistoryError::Invalid);
        }
        if self.title.len() > MAX_TITLE_BYTES
            || self.items.len() > MAX_ITEMS
            || self.bookmarks.len() > MAX_BOOKMARKS
        {
            return Err(HistoryError::Limit);
        }
        let mut ids = HashSet::new();
        let mut total = 0;
        for item in &self.items {
            let stream = item.subagent.as_deref();
            item.size()?;
            if [item.parent_id, item.supersedes]
                .into_iter()
                .flatten()
                .any(|id| !ids.contains(&(stream, id)))
                || !ids.insert((stream, item.id))
            {
                return Err(HistoryError::Invalid);
            }
            total += item.content.text().len();
            if total > MAX_HISTORY_TEXT {
                return Err(HistoryError::Limit);
            }
        }
        if self.head.is_some_and(|id| !ids.contains(&(None, id)))
            || !self.bookmarks.windows(2).all(|pair| pair[0] < pair[1])
            || self.bookmarks.iter().any(|id| !ids.contains(&(None, *id)))
        {
            return Err(HistoryError::Invalid);
        }
        Ok(())
    }
}

fn sessions(
    db: &SessionDatabase,
    binding: &Binding,
    after: Option<SessionId>,
    sql: &str,
) -> Result<Vec<SessionId>, HistoryError> {
    let scope = binding.scope(db)?;
    let mut statement = db.connection().prepare(sql)?;
    let mut rows = statement.query(params![
        scope,
        after.as_ref().map(SessionId::as_bytes),
        PAGE
    ])?;
    let mut ids = Vec::new();
    while let Some(row) = rows.next()? {
        ids.push(id_from_row(row, 0)?);
    }
    Ok(ids)
}

#[cfg(test)]
mod tests;
