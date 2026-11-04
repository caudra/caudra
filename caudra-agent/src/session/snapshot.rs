use std::path::PathBuf;

use caudra_storage::id::CaudraId;

/// State at a subscription's publication boundary. The first stream item follows `sequence`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionSnapshot {
    pub session_id: Option<CaudraId>,
    pub sequence: u64,
    pub run_id: u64,
    pub first_run_id: u64,
    pub epoch: u64,
    pub history_revision: u64,
    pub queue_revision: Option<u64>,
    /// Where the last boundary moved the session to, when it moved it.
    pub cwd: Option<PathBuf>,
}
