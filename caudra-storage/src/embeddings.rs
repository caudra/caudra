//! The embedding endpoint features that embed text use, a global state row.

use crate::active_endpoint::ActiveEndpoint;

/// An absent row means no embedding endpoint is active.
pub const ACTIVE_EMBEDDING_ENDPOINT: ActiveEndpoint =
    ActiveEndpoint::new("embeddings.active", "embedding");
