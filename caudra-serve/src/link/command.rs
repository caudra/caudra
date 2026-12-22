//! What `caudra serve pair --node` and `caudra serve nodes` ask the running
//! server, and the lines they print.

use std::collections::BTreeSet;

use caudra_storage::id::{Node, canonical_id};
use http::StatusCode;
use jiff::Timestamp;

use super::api::{NodeChange, NodeView, SessionCounts};
use crate::ServeError;
use crate::access::Scope;
use crate::client::Client;
use crate::instance::{REQUEST_TIMEOUT, Running};

/// What `caudra serve pair --node` prints before a command for each address.
pub const NODE_PAIR_LINE: &str = "Run one of these commands where the Caudra process to link runs. A command links one node, once, within 5 minutes:";
/// What it prints after them.
pub const SHELL_HISTORY_LINE: &str = "Your shell's history may keep the command you run. Its secret pairs a node until it is used or expires.";
/// What `caudra serve pair --node` and `caudra serve nodes` print when no
/// server runs.
pub const NO_HUB_LINE: &str =
    "No Caudra server runs. Start one with caudra serve, then run this command again.";
pub const NO_NODES_LINE: &str =
    "No node is paired with this server. Pair one with: caudra serve pair --node";
const LINK_COMMAND: &str = "caudra link";
const LINKED: &str = "linked";
const OFFLINE: &str = "offline";
const OFFLINE_SINCE: &str = "offline since";
const REVOKED: &str = "revoked";
const GRANTS: &str = "grants:";
const NO_GRANTS: &str = "none";
const GRANT_SEPARATOR: &str = ", ";
const MILLISECONDS_PER_SECOND: u64 = 1000;

/// Mints an invitation on the running server and answers what `caudra serve
/// pair --node` prints: a `caudra link` command for each address the
/// server is reachable at, and a warning that the shell may keep it.
pub fn invite_node(running: &Running) -> Result<String, ServeError> {
    let invitation = Client::new()?
        .invite_node(&running.record, REQUEST_TIMEOUT)
        .map_err(unavailable)?;
    let mut lines = NODE_PAIR_LINE.to_owned();
    for url in &invitation.urls {
        lines.push_str(&format!("\n{LINK_COMMAND} '{url}'"));
    }
    lines.push('\n');
    lines.push_str(SHELL_HISTORY_LINE);
    Ok(lines)
}

/// What `caudra serve nodes list` prints: a line for each node the running
/// server paired or has linked now, with the scopes it grants each.
pub fn node_lines(running: &Running) -> Result<String, ServeError> {
    let nodes = Client::new()?
        .nodes(&running.record, REQUEST_TIMEOUT)
        .map_err(unavailable)?;
    if nodes.is_empty() {
        return Ok(NO_NODES_LINE.to_owned());
    }
    Ok(nodes.iter().map(node_line).collect::<Vec<_>>().join("\n"))
}

/// Revokes node `id` on the running server, and answers what `caudra serve
/// nodes revoke` prints.
pub fn revoke_node(running: &Running, id: &str) -> Result<String, ServeError> {
    let id = &canonical_id::<Node>(id);
    match Client::new()?.revoke_node(&running.record, id, REQUEST_TIMEOUT) {
        Ok(()) => Ok(format!(
            "Revoked node {id}. Its links closed, and it cannot link again."
        )),
        Err(ServeError::Refused { status, .. }) if status == StatusCode::NOT_FOUND => {
            Err(ServeError::NoSuchNode { id: id.to_owned() })
        }
        Err(error) => Err(unavailable(error)),
    }
}

/// Removes node `id` on the running server, and answers what `caudra serve
/// nodes remove` prints.
pub fn remove_node(running: &Running, id: &str) -> Result<String, ServeError> {
    let id = &canonical_id::<Node>(id);
    match Client::new()?.remove_node(&running.record, id, REQUEST_TIMEOUT) {
        Ok(()) => Ok(format!(
            "Removed node {id}. Its links closed. A new invitation pairs it again: caudra serve pair --node"
        )),
        Err(ServeError::Refused { status, .. }) if status == StatusCode::NOT_FOUND => {
            Err(ServeError::NoSuchNode { id: id.to_owned() })
        }
        Err(ServeError::Refused { status, .. }) if status == StatusCode::CONFLICT => {
            Err(ServeError::RevokedNode { id: id.to_owned() })
        }
        Err(error) => Err(unavailable(error)),
    }
}

/// Grants node `id` exactly `scopes` on the running server, and answers
/// what `caudra serve nodes grant` prints: the node's line as listed.
pub fn grant_node(running: &Running, id: &str, scopes: &[String]) -> Result<String, ServeError> {
    let id = &canonical_id::<Node>(id);
    let scopes = scopes
        .iter()
        .map(|name| {
            Scope::named(name).ok_or_else(|| ServeError::UnknownScope {
                name: name.clone(),
                known: grants(&Scope::all()),
            })
        })
        .collect::<Result<BTreeSet<_>, _>>()?;
    let change = NodeChange {
        label: None,
        scopes: Some(scopes),
    };
    match Client::new()?.change_node(&running.record, id, &change, REQUEST_TIMEOUT) {
        Ok(view) => Ok(node_line(&view)),
        Err(ServeError::Refused { status, .. }) if status == StatusCode::NOT_FOUND => {
            Err(ServeError::NoSuchNode { id: id.to_owned() })
        }
        Err(error) => Err(unavailable(error)),
    }
}

/// The error that names why, when the server answered that it links no
/// process.
pub(super) fn unavailable(error: ServeError) -> ServeError {
    match error {
        ServeError::Refused { status, said, .. } if status == StatusCode::SERVICE_UNAVAILABLE => {
            ServeError::LinkingUnavailable { reason: said }
        }
        error => error,
    }
}

fn node_line(node: &NodeView) -> String {
    let state = match (node.revoked_at, node.online, node.last_seen) {
        (Some(revoked), _, _) => format!("{REVOKED} {}", timestamp(revoked)),
        (None, true, _) => LINKED.to_owned(),
        (None, false, Some(seen)) => format!("{OFFLINE_SINCE} {}", timestamp(seen)),
        (None, false, None) => OFFLINE.to_owned(),
    };
    format!(
        "{}  {}  {state}, {}; {GRANTS} {}",
        node.id,
        node.label,
        sessions(&node.sessions),
        grants(&node.scopes)
    )
}

fn grants(scopes: &BTreeSet<Scope>) -> String {
    if scopes.is_empty() {
        return NO_GRANTS.to_owned();
    }
    scopes
        .iter()
        .map(|scope| scope.name())
        .collect::<Vec<_>>()
        .join(GRANT_SEPARATOR)
}

fn sessions(counts: &SessionCounts) -> String {
    let total = match counts.total {
        1 => "1 session".to_owned(),
        total => format!("{total} sessions"),
    };
    match counts.offline {
        0 => total,
        offline => format!("{total} ({offline} {OFFLINE})"),
    }
}

/// `milliseconds` since the epoch, to the second.
pub(super) fn timestamp(milliseconds: u64) -> String {
    i64::try_from(milliseconds / MILLISECONDS_PER_SECOND)
        .ok()
        .and_then(|seconds| Timestamp::from_second(seconds).ok())
        .map_or_else(|| milliseconds.to_string(), |at| at.to_string())
}
