use std::collections::HashSet;

use rusqlite::{Error as SqliteError, params};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::id::{ComputerId, ItemId, MessageId, NodeId, SessionId};
use crate::sessions::{MAX_TITLE_BYTES, SessionDatabase, SessionError, id_from_row};

mod archive;
mod guest;
mod transcript;
pub use archive::{
    Apply, Archive, ArchiveEntry, any_incomplete, apply, archive, archives, authorize_archive,
    authorized, delete, deleted, mark_complete, mark_incomplete, retract,
};
pub use guest::{acknowledge, is_pending, pending, retention, set_bookmarks, snapshot, withdraw};

pub const HISTORY_VERSION: u8 = 1;
pub const MAX_SNAPSHOT_BYTES: usize = 4 * 1024 * 1024;
const MAX_ITEMS: usize = 8192;
const MAX_BOOKMARKS: usize = 512;
const MAX_NAME: usize = 512;
const MAX_TEXT: usize = 1024 * 1024;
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
    payload BLOB,
    incomplete INTEGER NOT NULL DEFAULT 0 CHECK(incomplete IN (0, 1)),
    deleted INTEGER NOT NULL DEFAULT 0 CHECK(deleted IN (0, 1)),
    CHECK((revision = 0 AND payload IS NULL) OR (revision > 0 AND payload IS NOT NULL AND deleted = 0)),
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
    pub missing_media: bool,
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

fn name(value: &str) -> bool {
    !value.is_empty() && value.len() <= MAX_NAME && !value.chars().any(char::is_control)
}

impl Snapshot {
    pub fn decode(bytes: &[u8]) -> Result<Self, HistoryError> {
        if bytes.len() > MAX_SNAPSHOT_BYTES {
            return Err(HistoryError::Limit);
        }
        let snapshot: Self = serde_json::from_slice(bytes).map_err(|_| HistoryError::Invalid)?;
        snapshot.validate()?;
        Ok(snapshot)
    }

    pub fn encode(&self) -> Result<Vec<u8>, HistoryError> {
        self.validate()?;
        let bytes = serde_json::to_vec(self).map_err(|_| HistoryError::Invalid)?;
        if bytes.len() > MAX_SNAPSHOT_BYTES {
            return Err(HistoryError::Limit);
        }
        Ok(bytes)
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
            if stream.is_some_and(|s| !name(s))
                || [item.parent_id, item.supersedes]
                    .into_iter()
                    .flatten()
                    .any(|id| !ids.contains(&(stream, id)))
                || !ids.insert((stream, item.id))
            {
                return Err(HistoryError::Invalid);
            }
            let text = match &item.content {
                Content::User { text }
                | Content::Assistant { text, .. }
                | Content::Reasoning { text } => text,
                Content::ToolCall {
                    call_id,
                    name: tool,
                } if name(call_id) && name(tool) => continue,
                Content::ToolResult { call_id, text, .. } if name(call_id) => text,
                _ => return Err(HistoryError::Invalid),
            };
            total += text.len();
            if text.len() > MAX_TEXT || total > MAX_SNAPSHOT_BYTES {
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
