use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use workcell_js_runtime::Limits;

use crate::meta::MAX_SOURCE_BYTES;

pub const MAX_PAUSE_KIND_BYTES: usize = 32;

pub const DEFAULT_MAX_ARGS_BYTES: usize = 1024 * 1024;
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
pub const DEFAULT_MAX_HOST_CALLS: u32 = 10_000;
pub const DEFAULT_MAX_LOG_ENTRIES: u64 = 10_000;
pub const DEFAULT_MAX_LOG_BYTES: usize = 4 * 1024 * 1024;
/// QuickJS interrupt polls, one per about 10,000 bytecode operations.
pub const DEFAULT_POLLS: u64 = 100_000;
/// Time inside the guest across an attempt; waiting on agents does not count.
pub const DEFAULT_GUEST_TIME: Duration = Duration::from_secs(10 * 60);
pub const DEFAULT_MEMORY_BYTES: usize = 256 * 1024 * 1024;

/// Why a workflow paused, as named by the script (for example `verification`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PauseKind(String);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PauseKindError {
    #[error("pause kind must not be empty")]
    Empty,
    #[error("pause kind must be at most {MAX_PAUSE_KIND_BYTES} bytes (got {0})")]
    TooLong(usize),
}

impl PauseKind {
    pub fn new(kind: impl Into<String>) -> Result<Self, PauseKindError> {
        let kind = kind.into();
        if kind.is_empty() {
            return Err(PauseKindError::Empty);
        }
        if kind.len() > MAX_PAUSE_KIND_BYTES {
            return Err(PauseKindError::TooLong(kind.len()));
        }
        Ok(Self(kind))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for PauseKind {
    type Error = PauseKindError;

    fn try_from(kind: String) -> Result<Self, Self::Error> {
        Self::new(kind)
    }
}

impl From<PauseKind> for String {
    fn from(kind: PauseKind) -> Self {
        kind.0
    }
}

impl std::fmt::Display for PauseKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// How a workflow run ended. `Paused` runs resume by re-running the script against the journal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome", content = "detail", rename_all = "snake_case")]
pub enum WorkflowOutcome {
    Completed(Value),
    Paused { kind: PauseKind, message: String },
    Failed(String),
    Cancelled,
    BudgetLimited,
}

/// Every bound the engine enforces on a single run. The runtime's share of them is part of the
/// fingerprint a resume must match, so they are fixed per build.
///
/// `max_host_calls` counts `agent`, `decide`, each `rerank` batch and `write_scratch_file`;
/// `max_log_entries` and `max_log_bytes` cover `phase` and `log` emissions together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineLimits {
    pub max_source_bytes: usize,
    pub max_args_bytes: usize,
    pub max_output_bytes: usize,
    pub max_host_calls: u32,
    pub max_log_entries: u64,
    pub max_log_bytes: usize,
    pub polls: u64,
    pub guest_time: Duration,
    pub memory_bytes: usize,
}

impl Default for EngineLimits {
    fn default() -> Self {
        Self {
            max_source_bytes: MAX_SOURCE_BYTES,
            max_args_bytes: DEFAULT_MAX_ARGS_BYTES,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            max_host_calls: DEFAULT_MAX_HOST_CALLS,
            max_log_entries: DEFAULT_MAX_LOG_ENTRIES,
            max_log_bytes: DEFAULT_MAX_LOG_BYTES,
            polls: DEFAULT_POLLS,
            guest_time: DEFAULT_GUEST_TIME,
            memory_bytes: DEFAULT_MEMORY_BYTES,
        }
    }
}

impl EngineLimits {
    pub(crate) fn runtime(&self) -> Limits {
        Limits {
            polls: self.polls,
            wall_time: self.guest_time,
            memory_bytes: self.memory_bytes,
            host_calls: self.max_host_calls,
            ..Limits::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    #[test_case("" => Err(PauseKindError::Empty); "empty")]
    #[test_case("verification" => Ok(()); "plain")]
    #[test_case("a" => Ok(()); "single_byte")]
    fn pause_kind_validation(kind: &str) -> Result<(), PauseKindError> {
        PauseKind::new(kind).map(|_| ())
    }

    #[test]
    fn pause_kind_rejects_oversized() {
        let kind = "k".repeat(MAX_PAUSE_KIND_BYTES + 1);
        assert_eq!(
            PauseKind::new(kind),
            Err(PauseKindError::TooLong(MAX_PAUSE_KIND_BYTES + 1))
        );
    }

    #[test]
    fn pause_kind_serde_round_trip_validates() {
        let kind: PauseKind = serde_json::from_str("\"user\"").expect("valid kind");
        assert_eq!(kind.as_str(), "user");
        assert!(serde_json::from_str::<PauseKind>("\"\"").is_err());
    }

    #[test]
    fn outcome_serializes_tagged() {
        let outcome = WorkflowOutcome::Paused {
            kind: PauseKind::new("user").expect("valid kind"),
            message: "waiting".into(),
        };
        let json = serde_json::to_value(&outcome).expect("serializable");
        assert_eq!(json["outcome"], "paused");
        assert_eq!(json["detail"]["kind"], "user");
        let back: WorkflowOutcome = serde_json::from_value(json).expect("round trip");
        assert_eq!(back, outcome);
    }
}
