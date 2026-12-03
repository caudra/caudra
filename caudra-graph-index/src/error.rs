use thiserror::Error;

use crate::{MAX_DEPTH, MAX_HOPS};

const TIMEOUT_CODE: &str = "GRAFEO-Q003";
const PERMISSION_CODE: &str = "GRAFEO-Q007";
const READ_ONLY_CODE: &str = "GRAFEO-T003";
const TRANSACTION_STATE_CODE: &str = "GRAFEO-T004";
const MEMORY_CODE: &str = "GRAFEO-S001";

#[derive(Debug, Error, PartialEq)]
pub enum IndexError {
    #[error("merge conflict {0} is unresolved. Resolve it before loading the graph")]
    Conflict(String),
    #[error("link {link} has no string `{field}`")]
    MissingField { link: String, field: &'static str },
    #[error("link {link}: `{field}` names {target}, which is not an object")]
    Dangling {
        link: String,
        field: &'static str,
        target: String,
    },
    #[error("object {object} still has link {link}. Remove the link first")]
    Attached { object: String, link: String },
    #[error("no object has the id {0}")]
    UnknownObject(String),
    #[error("depth {0} is out of range. Use 1 to {MAX_DEPTH}, then call again from the results")]
    Depth(usize),
    #[error("max hops {0} is out of range. Use 1 to {MAX_HOPS}")]
    Hops(usize),
    #[error("graph queries are read-only. Change the graph through a patch")]
    Write,
    #[error("graph queries run one statement each, without transactions")]
    Transaction,
    #[error("the query ran past its {0} ms limit. Narrow the match or add a LIMIT")]
    Timeout(u128),
    #[error("the query needed more memory than one statement may use. Aggregate or add a LIMIT")]
    Memory,
    #[error("{0}")]
    Query(String),
    #[error("graph index: {0}")]
    Engine(String),
}

impl IndexError {
    pub(crate) fn engine(error: grafeo::Error) -> Self {
        Self::Engine(error.to_string())
    }

    pub(crate) fn query(error: grafeo::Error, timeout_ms: u128) -> Self {
        match error.error_code().as_str() {
            TIMEOUT_CODE => Self::Timeout(timeout_ms),
            PERMISSION_CODE | READ_ONLY_CODE => Self::Write,
            TRANSACTION_STATE_CODE => Self::Transaction,
            MEMORY_CODE => Self::Memory,
            _ => Self::Query(error.to_string()),
        }
    }
}
