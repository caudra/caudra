//! What a comment box suggests while the user types a reference or a
//! mention.

use crate::IntegrationError;
use crate::connection::Connection;
use crate::model::{Participant, Reference, RepoRef};

/// The most suggestions one keystroke shows.
pub const MAX_SUGGESTIONS: usize = 8;

pub trait References: Send + Sync {
    /// Issues and change requests of `repo` that `sigil` names, an exact
    /// number first, then titles that match `query`, at most
    /// [`MAX_SUGGESTIONS`].
    fn references(
        &self,
        connection: &Connection,
        repo: &RepoRef,
        sigil: &str,
        query: &str,
    ) -> Result<Vec<Reference>, IntegrationError>;

    /// People and teams who can be mentioned in `repo`, at most
    /// [`MAX_SUGGESTIONS`].
    fn mentions(
        &self,
        connection: &Connection,
        repo: &RepoRef,
        query: &str,
    ) -> Result<Vec<Participant>, IntegrationError>;
}
