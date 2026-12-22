use std::collections::{HashSet, VecDeque};
use std::io::Read;

use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde::de::IgnoredAny;

use super::{
    Binding, Content, HISTORY_VERSION, HistoryError, Item, MAX_BOOKMARKS, MAX_HISTORY_TEXT,
    MAX_ITEMS, MAX_TEXT, Retention, Snapshot, sessions,
};
use crate::history_search::strip_reminders;
use crate::id::{ItemId, MessageId, SessionId};
use crate::sessions::{
    MAX_DECOMPRESSED_PAYLOAD_BYTES, SessionDatabase, from_i64, payload_decoder, to_i64,
};

/// How much text goes at once when a session is too long. What stays does not change until the
/// session grew by as much again, so the hub can keep it.
const DROPPED_TEXT: usize = MAX_HISTORY_TEXT / 4;
const REVISION: &str = "computer_history.revision";
const MAIN: &str = "SELECT NULL, byte_count, payload FROM main_history_items WHERE session_id = ?1 ORDER BY ordinal";
const SUBAGENTS: &str = "SELECT subagent_id, byte_count, payload FROM subagent_history_items WHERE session_id = ?1 ORDER BY subagent_id, ordinal";

pub fn retention(
    db: &SessionDatabase,
    binding: &Binding,
    id: SessionId,
) -> Result<Option<Retention>, HistoryError> {
    Ok(db
        .connection()
        .query_row(
            "SELECT revision > 0 FROM computer_history WHERE scope = ?1 AND session_id = ?2",
            params![binding.scope(db)?, id.as_bytes()],
            |row| {
                Ok(if row.get(0)? {
                    Retention::Hub
                } else {
                    Retention::GuestOnly
                })
            },
        )
        .optional()?)
}

pub fn pending(
    db: &SessionDatabase,
    binding: &Binding,
    after: Option<SessionId>,
) -> Result<Vec<SessionId>, HistoryError> {
    sessions(
        db,
        binding,
        after,
        "SELECT session_id FROM computer_history WHERE scope = ?1 AND revision > acknowledged
         AND session_id > coalesce(?2, X'') ORDER BY session_id LIMIT ?3",
    )
}

pub fn is_pending(
    db: &SessionDatabase,
    binding: &Binding,
    id: SessionId,
) -> Result<bool, HistoryError> {
    Ok(db.connection().query_row(
        "SELECT EXISTS(SELECT 1 FROM computer_history WHERE scope = ?1 AND session_id = ?2 AND revision > acknowledged)",
        params![binding.scope(db)?, id.as_bytes()],
        |row| row.get(0),
    )?)
}

/// Keeps `id` inside the computer from now on, once the hub no longer holds an archive of it.
pub fn withdraw(
    db: &SessionDatabase,
    binding: &Binding,
    id: SessionId,
) -> Result<(), HistoryError> {
    db.connection().execute(
        "UPDATE computer_history SET revision = 0, acknowledged = 0 WHERE scope = ?1 AND session_id = ?2",
        params![binding.scope(db)?, id.as_bytes()],
    )?;
    Ok(())
}

pub fn acknowledge(
    db: &SessionDatabase,
    binding: &Binding,
    snapshot: &Snapshot,
) -> Result<(), HistoryError> {
    if binding != &snapshot.binding {
        return Err(HistoryError::Binding);
    }
    let changed = db.connection().execute(
        "UPDATE computer_history SET acknowledged = max(acknowledged, ?3)
         WHERE scope = ?1 AND session_id = ?2 AND ?3 BETWEEN 1 AND revision
         AND ?4 = (SELECT coalesce(json_extract(metadata, '$.rewrite_generation'), 0) FROM sessions WHERE id = ?2)",
        params![binding.scope(db)?, snapshot.session.as_bytes(), to_i64(snapshot.revision, REVISION)?, to_i64(snapshot.generation, "rewrite_generation")?],
    )?;
    if changed == 0 {
        return Err(HistoryError::Conflict);
    }
    Ok(())
}

pub fn set_bookmarks(
    db: &SessionDatabase,
    binding: &Binding,
    id: SessionId,
    bookmarks: &[ItemId],
) -> Result<(), HistoryError> {
    if bookmarks.len() > MAX_BOOKMARKS {
        return Err(HistoryError::Limit);
    }
    let mut bookmarks = bookmarks.to_vec();
    bookmarks.sort_unstable();
    bookmarks.dedup();
    let value = serde_json::to_string(&bookmarks).map_err(|_| HistoryError::Invalid)?;
    let changed = db.connection().execute(
        "UPDATE computer_history SET revision = revision + (revision > 0 AND bookmarks <> ?3), bookmarks = ?3
         WHERE scope = ?1 AND session_id = ?2",
        params![binding.scope(db)?, id.as_bytes(), value],
    )?;
    if changed == 0 {
        return Err(HistoryError::Binding);
    }
    Ok(())
}

pub fn snapshot(
    db: &SessionDatabase,
    binding: &Binding,
    id: SessionId,
) -> Result<Option<Snapshot>, HistoryError> {
    let scope = binding.scope(db)?;
    let transaction = db.connection().unchecked_transaction()?;
    let mut root = transaction.prepare(
        "SELECT h.revision, h.bookmarks, s.title, s.model, s.created_at, s.updated_at, s.pinned, s.archived_at IS NOT NULL,
                json_extract(s.metadata, '$.history_head'), coalesce(json_extract(s.metadata, '$.rewrite_generation'), 0),
                coalesce(json_extract(s.metadata, '$.turns'), 0)
         FROM computer_history h JOIN sessions s ON s.id = h.session_id
         WHERE h.scope = ?1 AND h.session_id = ?2 AND h.revision > 0")?;
    let mut rows = root.query(params![scope, id.as_bytes()])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let mut snapshot = Snapshot {
        version: HISTORY_VERSION,
        binding: binding.clone(),
        session: id,
        revision: from_i64(row.get(0)?, REVISION)?,
        bookmarks: serde_json::from_str(&row.get::<_, String>(1)?)
            .map_err(|_| HistoryError::Invalid)?,
        title: row.get(2)?,
        model: row.get(3)?,
        created_at: from_i64(row.get(4)?, "created_at")?,
        updated_at: from_i64(row.get(5)?, "updated_at")?,
        pinned: row.get(6)?,
        archived: row.get(7)?,
        head: row
            .get::<_, Option<String>>(8)?
            .map(|s| s.parse().map_err(|_| HistoryError::Invalid))
            .transpose()?,
        generation: from_i64(row.get(9)?, "rewrite_generation")?,
        turns: from_i64(row.get(10)?, "turns")?,
        items: Vec::new(),
    };
    let mut fit = Fit::default();
    let mut bytes = Vec::new();
    for query in [MAIN, SUBAGENTS] {
        let mut statement = transaction.prepare(query)?;
        let mut rows = statement.query([id.as_bytes()])?;
        while let Some(row) = rows.next()? {
            let count = from_i64(row.get(1)?, "byte_count")?;
            if snapshot.items.len() == MAX_ITEMS || count > MAX_DECOMPRESSED_PAYLOAD_BYTES as u64 {
                return Err(HistoryError::Limit);
            }
            bytes.clear();
            let stored = row
                .get_ref(2)?
                .as_blob()
                .map_err(|_| HistoryError::Invalid)?;
            payload_decoder(stored)
                .and_then(|decoder| decoder.take(count + 1).read_to_end(&mut bytes))
                .map_err(|_| HistoryError::Invalid)?;
            if bytes.len() as u64 != count {
                return Err(HistoryError::Invalid);
            }
            let item: StoredItem =
                serde_json::from_slice(&bytes).map_err(|_| HistoryError::Invalid)?;
            let subagent: Option<String> = row.get(0)?;
            if subagent.as_deref().is_some_and(|id| !super::name(id)) {
                return Err(HistoryError::Invalid);
            }
            snapshot.items.push(item.project(subagent)?);
            fit.last(&mut snapshot.items);
        }
    }
    let main = snapshot
        .items
        .iter()
        .filter(|item| item.subagent.is_none())
        .map(|item| item.id)
        .collect::<HashSet<_>>();
    snapshot.bookmarks.retain(|id| main.contains(id));
    snapshot.encode_items()?;
    Ok(Some(snapshot))
}

/// Keeps a session within what the hub stores.
#[derive(Default)]
struct Fit {
    text: usize,
    /// The messages whose text may go, oldest first.
    spare: VecDeque<usize>,
}

impl Fit {
    /// Makes room for the last of `items`.
    fn last(&mut self, items: &mut [Item]) {
        let Some((position, item)) = items.iter().enumerate().next_back() else {
            return;
        };
        self.text += item.content.text().len();
        if matches!(
            item.content,
            Content::Reasoning { .. } | Content::ToolResult { .. }
        ) {
            self.spare.push_back(position);
        }
        if self.text <= MAX_HISTORY_TEXT {
            return;
        }
        while self.text > MAX_HISTORY_TEXT - DROPPED_TEXT
            && let Some(position) = self.spare.pop_front()
        {
            let item = &mut items[position];
            if let Content::Reasoning { text } | Content::ToolResult { text, .. } =
                &mut item.content
            {
                self.text -= text.len();
                item.partial |= !text.is_empty();
                *text = String::new();
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    User,
    AssistantText,
    Reasoning,
    ToolCall,
    ToolResult,
}

#[derive(Deserialize)]
struct StoredItem {
    id: ItemId,
    parent_id: Option<ItemId>,
    supersedes: Option<ItemId>,
    group_id: MessageId,
    #[serde(rename = "type")]
    kind: Kind,
    text: Option<String>,
    display_text: Option<String>,
    call_id: Option<String>,
    name: Option<String>,
    content: Option<String>,
    is_error: Option<bool>,
    #[serde(default)]
    redacted: bool,
    #[serde(default)]
    is_compaction_summary: bool,
    output_ref: Option<IgnoredAny>,
    #[serde(default)]
    retained_output_refs: Vec<IgnoredAny>,
    #[serde(default)]
    images: Vec<IgnoredAny>,
    #[serde(default)]
    documents: Vec<IgnoredAny>,
}

impl StoredItem {
    fn project(self, subagent: Option<String>) -> Result<Item, HistoryError> {
        let mut content = match self.kind {
            Kind::User => Content::User {
                text: self
                    .display_text
                    .or_else(|| self.text.as_deref().map(strip_reminders))
                    .ok_or(HistoryError::Invalid)?,
            },
            Kind::AssistantText => Content::Assistant {
                text: self.text.ok_or(HistoryError::Invalid)?,
                summary: self.is_compaction_summary,
            },
            Kind::Reasoning => Content::Reasoning {
                text: if self.redacted {
                    String::new()
                } else {
                    self.text.ok_or(HistoryError::Invalid)?
                },
            },
            Kind::ToolCall => Content::ToolCall {
                call_id: self.call_id.ok_or(HistoryError::Invalid)?,
                name: self.name.ok_or(HistoryError::Invalid)?,
            },
            Kind::ToolResult => Content::ToolResult {
                call_id: self.call_id.ok_or(HistoryError::Invalid)?,
                text: self.content.ok_or(HistoryError::Invalid)?,
                is_error: self.is_error.ok_or(HistoryError::Invalid)?,
            },
        };
        let mut cut = false;
        if let Content::User { text }
        | Content::Assistant { text, .. }
        | Content::Reasoning { text }
        | Content::ToolResult { text, .. } = &mut content
        {
            cut = text.len() > MAX_TEXT;
            text.truncate(text.floor_char_boundary(MAX_TEXT));
        }
        Ok(Item {
            id: self.id,
            parent_id: self.parent_id,
            supersedes: self.supersedes,
            group_id: self.group_id,
            subagent,
            content,
            partial: cut
                || self.output_ref.is_some()
                || !self.images.is_empty()
                || !self.documents.is_empty()
                || !self.retained_output_refs.is_empty(),
        })
    }
}
