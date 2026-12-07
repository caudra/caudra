//! Third-party services the web UI reads and acts on, such as a code host's
//! pull requests. The calls are blocking and run on the server that holds
//! the connection; a credential only ever goes to the API of the host its
//! connection names.

pub mod api;
pub mod cache;
pub mod change_requests;
pub mod connection;
pub mod cutoff;
mod error;
#[cfg(debug_assertions)]
pub mod fixture;
mod gitea;
mod github;
mod gitlab;
pub mod hub;
pub mod integration;
pub mod issues;
mod jira;
pub mod limits;
pub mod media;
pub mod model;
pub mod references;
pub mod registry;
pub mod repositories;
#[cfg(test)]
mod testing;
pub mod transport;
mod viewed_store;

use std::sync::Arc;

pub use error::{IntegrationError, Reason};
pub use hub::Hub;
use transport::{HttpTransport, Transport};

/// The real network, or in a debug build the canned answers that
/// [`fixture::FIXTURES_VAR`] names a directory of.
pub fn default_transport() -> Arc<dyn Transport> {
    #[cfg(debug_assertions)]
    if let Some(fixtures) = fixture::Fixtures::from_env() {
        tracing::warn!(directory = %fixtures.directory().display(), "integrations answer from fixtures");
        return Arc::new(fixtures);
    }
    Arc::new(HttpTransport::default())
}
