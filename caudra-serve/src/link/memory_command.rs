//! What `caudra memory collections` prints and changes: on a hub, the nodes
//! each collection is shared with; on a node, the collections it accepted
//! from its hubs and those they offer it. Both read and write the state
//! directory, so they work whether or not a server or node runs.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use caudra_agent::memory::sync::{self, HubSync, SyncError, tell_changed};
use caudra_storage::StateDir;
use caudra_storage::id::{Node, canonical_id};
use caudra_storage::memory_collections::{Collection, CollectionError};
use caudra_storage::memory_journal::{MemoryJournal, MemoryJournalError};
use caudra_storage::memory_sync::Membership;
use jiff::Timestamp;

use super::LinkStore;
use super::headless::{NodeError, named};
use super::registry::NodeRegistry;
use crate::instance::SERVE_DIRECTORY;

const NOTHING_LINE: &str = "No memory collection is shared from this machine or offered to it.";
const SHARED_HEADING: &str = "Shared with nodes:";
const ACCEPTED_HEADING: &str = "Accepted from hubs:";
const OFFERED_HEADING: &str = "Offered by hubs, not accepted:";
const INDENT: &str = "  ";

#[derive(Debug, thiserror::Error)]
pub enum CollectionsError {
    #[error(transparent)]
    Name(#[from] CollectionError),
    #[error(transparent)]
    Node(#[from] NodeError),
    #[error(transparent)]
    Sync(#[from] SyncError),
    #[error(transparent)]
    Journal(#[from] MemoryJournalError),
    #[error(
        "no node with id {0} is paired with this machine's server. caudra serve nodes list shows the ones that are"
    )]
    NoSuchNode(String),
    #[error("more than one hub could offer {0}. Name one with --hub")]
    WhichHub(String),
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
    let accepted = journal.accepted_collections()?;
    let offered: Vec<_> = journal
        .offers()?
        .into_iter()
        .filter(|(_, collection)| !accepted.iter().any(|(taken, _)| taken == collection))
        .collect();
    let mut text = String::new();
    let shared: Vec<_> = shared
        .into_iter()
        .filter(|(_, members)| !members.is_empty())
        .collect();
    if !shared.is_empty() {
        text.push_str(SHARED_HEADING);
        for (collection, members) in shared {
            let members: Vec<_> = members.into_iter().collect();
            let _ = write!(text, "\n{INDENT}{collection}: {}", members.join(", "));
        }
    }
    for (heading, rows) in [
        (ACCEPTED_HEADING, accepted),
        (
            OFFERED_HEADING,
            offered
                .into_iter()
                .map(|(hub, collection)| (collection, hub))
                .collect(),
        ),
    ] {
        if rows.is_empty() {
            continue;
        }
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(heading);
        for (collection, hub) in rows {
            let _ = write!(text, "\n{INDENT}{collection} from {}", label(&hub));
        }
    }
    Ok(if text.is_empty() {
        NOTHING_LINE.to_owned()
    } else {
        text
    })
}

/// Shares `collection` with paired node `node`, or stops when not
/// `member`, and answers what `caudra memory collections share` or
/// `unshare` prints. A running server picks the change up within half a minute.
pub fn share_collection(
    state: &StateDir,
    collection: &str,
    node: &str,
    member: bool,
) -> Result<String, CollectionsError> {
    let node = &canonical_id::<Node>(node);
    let collection = Collection::new(collection)?;
    let sync = HubSync::open(state.clone())?;
    if !member {
        return Ok(match sync.unshare(&collection, node)? {
            true => {
                format!("Stopped sharing {collection} with node {node}. The node keeps its copy.")
            }
            false => format!("{collection} was not shared with node {node}."),
        });
    }
    let root = state
        .persistent_path()
        .canonicalize()
        .map_err(SyncError::Io)?;
    let paired = NodeRegistry::open(&root.join(SERVE_DIRECTORY))?
        .list()?
        .into_iter()
        .any(|record| record.id == *node && record.revoked_at.is_none());
    if !paired {
        return Err(CollectionsError::NoSuchNode(node.to_owned()));
    }
    Ok(match sync.share(&collection, node)? {
        true => format!(
            "Shared {collection} with node {node}. It syncs once that machine runs caudra memory collections accept {collection}."
        ),
        false => format!("{collection} was already shared with node {node}."),
    })
}

/// Accepts `collection` from hub `hub`, by id or label, else from the one
/// hub that offers it or the only hub paired, and answers what `caudra
/// memory collections accept` prints. Refused off Linux and macOS.
pub fn accept_collection(
    state: &StateDir,
    collection: &str,
    hub: Option<&str>,
) -> Result<String, CollectionsError> {
    if !cfg!(unix) {
        return Err(SyncError::Unsupported.into());
    }
    let collection = Collection::new(collection)?;
    let store = LinkStore::open(state.persistent_path())?;
    let pins = store.pins()?;
    let journal = MemoryJournal::open(state)?;
    let pin = match hub {
        Some(name) => named(&pins, name)?,
        None => {
            let offering: Vec<_> = journal
                .offers()?
                .into_iter()
                .filter(|(_, offered)| offered == collection.as_str())
                .filter_map(|(hub, _)| pins.iter().find(|pin| pin.id == hub))
                .collect();
            match (offering.as_slice(), pins.as_slice()) {
                ([only], _) => *only,
                ([], [only]) => only,
                ([], []) => return Err(NodeError::NoHubs.into()),
                _ => return Err(CollectionsError::WhichHub(collection.to_string())),
            }
        }
    };
    let accepted = journal.accept_collection(
        collection.as_str(),
        &pin.id,
        Timestamp::now().as_millisecond(),
    )?;
    if accepted == Membership::OtherRole {
        return Err(SyncError::Shared(collection.to_string()).into());
    }
    tell_changed();
    Ok(format!(
        "Accepted {collection} from hub {}. While this machine links there and the hub shares {collection}, the hub's notes sync into this machine's {collection} collection, and the notes already in it go to the hub and its other nodes.",
        pin.label
    ))
}

/// Stops syncing `collection`, and answers what `caudra memory collections
/// leave` prints. Its notes stay.
pub fn leave_collection(state: &StateDir, collection: &str) -> Result<String, CollectionsError> {
    let collection = Collection::new(collection)?;
    Ok(match sync::leave(state, &collection)? {
        true => format!(
            "Left {collection}. Its notes stay on this machine and no longer sync until you accept it again."
        ),
        false => format!("{collection} was not accepted from any hub."),
    })
}
