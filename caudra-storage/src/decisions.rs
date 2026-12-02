//! The decision endpoint every new session screens with, a global state row.

use crate::active_endpoint::ActiveEndpoint;
use crate::{StateDir, StorageError};

pub const ACTIVE_DECISION_ENDPOINT: ActiveEndpoint =
    ActiveEndpoint::new("decisions.active", "decision");

/// The active endpoint's name. An absent or unreadable row means decisions are off.
pub fn read_active_decision_endpoint(dir: &StateDir) -> Option<String> {
    ACTIVE_DECISION_ENDPOINT.read(dir)
}

/// `None` turns decisions off.
pub fn persist_active_decision_endpoint(
    dir: &StateDir,
    name: Option<&str>,
) -> Result<(), StorageError> {
    ACTIVE_DECISION_ENDPOINT.persist(dir, name)
}
