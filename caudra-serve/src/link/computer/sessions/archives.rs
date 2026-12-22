//! The hub's copies of the sessions that ran inside computers. They stay readable while the
//! computer is off, and after it was disabled or removed.

use std::mem::take;
use std::result::Result as StdResult;

use caudra_link::NodeId;
use caudra_storage::computer_history::{self, ArchiveEntry, Binding, HistoryError, Item};
use caudra_storage::id::{ComputerId, SessionId};
use caudra_storage::sessions::SessionDatabase;
use serde::{Deserialize, Serialize};

use super::history;
use super::live::SessionRefusal;
use crate::link::{LinkHub, blocking};

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ArchiveAction {
    /// The computer's archives, newest first, a page at a time.
    List {
        host: NodeId,
        id: ComputerId,
        before: Option<SessionId>,
    },
    Read {
        host: NodeId,
        id: ComputerId,
        enrollment: u64,
        session: SessionId,
        /// How many messages the reader has.
        #[serde(default)]
        after: usize,
    },
    /// Deletes the hub's copy. The computer keeps the session and stops sending it.
    Delete {
        host: NodeId,
        id: ComputerId,
        enrollment: u64,
        session: SessionId,
    },
}

#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum ArchiveView {
    List {
        sessions: Vec<ArchiveEntry>,
        /// The sessions that are answering now, listed above or not.
        answering: Vec<SessionId>,
    },
    Transcript {
        title: String,
        model: String,
        created_at: u64,
        updated_at: u64,
        /// The computer may hold newer messages.
        incomplete: bool,
        /// Grows with each change. A reader who sees another one between pages starts over.
        revision: u64,
        items: Vec<Item>,
        /// Where the next page starts, unless this is the last one.
        next: Option<usize>,
    },
    Deleted,
}

impl LinkHub {
    pub(crate) async fn computer_archive(
        &self,
        action: ArchiveAction,
    ) -> StdResult<ArchiveView, SessionRefusal> {
        let answering = match &action {
            ArchiveAction::List { host, id, .. }
            | ArchiveAction::Read { host, id, .. }
            | ArchiveAction::Delete { host, id, .. } => self.answering(*host, *id),
        };
        let deleting = match &action {
            ArchiveAction::Delete { session, .. } => Some(*session),
            _ => None,
        };
        if deleting.is_some_and(|session| answering.contains(&session)) {
            return Err(SessionRefusal::Busy);
        }
        let hub = self.own_id();
        let state = self.store.clone();
        let view = blocking(move || {
            let db = SessionDatabase::open_existing_state(&state).map_err(HistoryError::from)?;
            match action {
                ArchiveAction::List { host, id, before } => Ok(ArchiveView::List {
                    sessions: db.map_or_else(
                        || Ok(Vec::new()),
                        |db| computer_history::archives(&db, hub, host, id, before),
                    )?,
                    answering,
                }),
                ArchiveAction::Read {
                    host,
                    id,
                    enrollment,
                    session,
                    after,
                } => {
                    let db = db.ok_or(SessionRefusal::Unarchived)?;
                    let scope = binding(hub, host, id, enrollment);
                    let archive = computer_history::archive(&db, &scope, session)?
                        .ok_or(SessionRefusal::Unarchived)?;
                    let mut snapshot = archive.snapshot;
                    let (title, model) = (take(&mut snapshot.title), take(&mut snapshot.model));
                    let (created_at, updated_at) = (snapshot.created_at, snapshot.updated_at);
                    let revision = snapshot.revision;
                    let mut items = snapshot.transcript();
                    items.drain(..after.min(items.len()));
                    let shown = history::page(&items);
                    let next = (shown < items.len()).then_some(after + shown);
                    items.truncate(shown);
                    Ok(ArchiveView::Transcript {
                        title,
                        model,
                        created_at,
                        updated_at,
                        incomplete: archive.incomplete,
                        revision,
                        items,
                        next,
                    })
                }
                ArchiveAction::Delete {
                    host,
                    id,
                    enrollment,
                    session,
                } => {
                    if let Some(db) = db {
                        let scope = binding(hub, host, id, enrollment);
                        computer_history::delete(&db, &scope, session)?;
                    }
                    Ok(ArchiveView::Deleted)
                }
            }
        })
        .await?;
        if matches!(view, Ok(ArchiveView::Deleted)) {
            self.computer_changed();
        }
        view
    }
}

fn binding(hub: NodeId, host: NodeId, computer: ComputerId, enrollment: u64) -> Binding {
    Binding {
        hub,
        host,
        computer,
        enrollment,
    }
}
