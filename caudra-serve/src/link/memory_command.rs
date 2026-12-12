//! What `caudra memory collections` prints: on a hub, the nodes each
//! collection is shared with; on a node, the collections it mirrors from
//! its hubs. It reads the state directory, so it works whether or not a
//! server or node runs.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use caudra_agent::memory::sync::{HubSync, SyncError};
use caudra_storage::StateDir;
use caudra_storage::memory_collections::CreateRefusal;
use caudra_storage::memory_journal::{MemoryJournal, MemoryJournalError};

use super::LinkStore;
use super::headless::NodeError;

const NOTHING_LINE: &str = "No memory collection is shared from this machine or with it.";
const SHARED_HEADING: &str = "Shared with nodes:";
const MIRRORED_HEADING: &str = "Mirrored from hubs:";
const NOT_CREATED_HEADING: &str = "Not created by the hub, kept on this machine only:";
const RETRY_HEADING: &str = "Waiting to retry on the hub:";
const INDENT: &str = "  ";

#[derive(Debug, thiserror::Error)]
pub enum CollectionsError {
    #[error(transparent)]
    Node(#[from] NodeError),
    #[error(transparent)]
    Sync(#[from] SyncError),
    #[error(transparent)]
    Journal(#[from] MemoryJournalError),
}

impl From<caudra_link::LinkError> for CollectionsError {
    fn from(error: caudra_link::LinkError) -> Self {
        Self::Node(error.into())
    }
}

/// Hub labels by id, as this machine paired them.
fn hub_labels(state: &StateDir) -> Result<BTreeMap<String, String>, CollectionsError> {
    Ok(LinkStore::open(state.persistent_path())?
        .pins()?
        .into_iter()
        .map(|pin| (pin.id, pin.label))
        .collect())
}

/// What `caudra memory collections` prints.
pub fn collection_lines(state: &StateDir) -> Result<String, CollectionsError> {
    let journal = MemoryJournal::open(state)?;
    let shared = HubSync::open(state.clone())?.collections()?;
    let labels = hub_labels(state)?;
    let label = |hub: &str| labels.get(hub).cloned().unwrap_or_else(|| hub.to_owned());
    let mut sections = Vec::new();
    let shared: Vec<String> = shared
        .into_iter()
        .filter(|(_, members)| !members.is_empty())
        .map(|(collection, members)| {
            let members: Vec<_> = members.into_iter().collect();
            format!("{collection}: {}", members.join(", "))
        })
        .collect();
    sections.push((SHARED_HEADING, shared));
    let mirrored = journal
        .accepted_collections()?
        .into_iter()
        .map(|(collection, hub)| format!("{collection} from {}", label(&hub)))
        .collect();
    sections.push((MIRRORED_HEADING, mirrored));
    let mut refused = Vec::new();
    let mut retry = Vec::new();
    for (collection, reason) in journal.refused_creates()? {
        let rows = if reason == CreateRefusal::UnknownProject.as_str() {
            &mut retry
        } else {
            &mut refused
        };
        rows.push(format!("{collection}: {reason}"));
    }
    sections.push((RETRY_HEADING, retry));
    sections.push((NOT_CREATED_HEADING, refused));
    let mut text = String::new();
    for (heading, rows) in sections {
        if rows.is_empty() {
            continue;
        }
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(heading);
        for row in rows {
            let _ = write!(text, "\n{INDENT}{row}");
        }
    }
    Ok(if text.is_empty() {
        NOTHING_LINE.to_owned()
    } else {
        text
    })
}
